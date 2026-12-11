;;; romacs-agent-log-links.el --- Inspect and follow Markdown links in chats -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Companion module to `romacs-agent-log': resolves Markdown links in
;; agent chat replies (including links inside rendered table grids,
;; incoming message previews, and subagent replies), follows them on
;; RET, and inspects or picks links on `C-c C-l' / `l'
;; (`romacs-agent-log-link').

;;; Code:

(require 'cl-lib)
(require 'seq)
(require 'subr-x)
(require 'romacs-agent-core)
(require 'romacs-agent-log-core)
(require 'romacs-markdown)
(require 'romacs-markdown-links)

(defvar romacs-agent-log-links--open-command nil
  "Command symbol used to open items at point in chats, for key hints.")

(defconst romacs-agent-log-links--text-entries '(text user thinking nil)
  "Transcript entry kinds whose raw text is parsed as Markdown for links.")

(defun romacs-agent-log-links--norm (text)
  "Collapse runs of whitespace in TEXT to single spaces."
  (string-join (split-string text) " "))

(defun romacs-agent-log-links--target-at (pos)
  "Return (START END LABEL DEST) from `romacs-markdown-link-target' at POS."
  (when-let* ((target (get-text-property pos 'romacs-markdown-link-target)))
    (let ((beg (if (and (> pos (point-min))
                        (eq target (get-text-property (1- pos) 'romacs-markdown-link-target)))
                   (previous-single-property-change pos 'romacs-markdown-link-target nil (point-min))
                 pos))
          (end (next-single-property-change pos 'romacs-markdown-link-target nil (point-max))))
      (list beg end (car target) (cdr target)))))

(defun romacs-agent-log-links--mapped-source (beg end &optional restore-tables)
  "Extract Markdown text from BEG..END, stripping decor and handling tables.
When RESTORE-TABLES is non-nil, replace rendered tables with their original
Markdown source; otherwise mask them with spaces.  Return (TEXT . PIECES)
where each piece is (CLEAN-BEG CLEAN-END BUF-BEG BUF-END)."
  (let ((at beg) (clean-pos 0) (parts nil) (pieces nil))
    (while (< at end)
      (cond
       ((get-text-property at 'romacs-agent-decor)
        (setq at (next-single-property-change at 'romacs-agent-decor nil end)))
       ((get-text-property at 'romacs-agent-log-table)
        (let* ((table (get-text-property at 'romacs-agent-log-table))
               (next (next-single-property-change at 'romacs-agent-log-table nil end))
               (chunk (if (and restore-tables (= (- next at) (nth 2 table)))
                          (car table)
                        (make-string (- next at) ?\s)))
               (len (length chunk)))
          (push chunk parts)
          (when restore-tables
            (push (list clean-pos (+ clean-pos len) at next) pieces))
          (setq clean-pos (+ clean-pos len) at next)))
       (t
        (let* ((next-d (or (text-property-not-all at end 'romacs-agent-decor nil) end))
               (next-t (or (text-property-not-all at end 'romacs-agent-log-table nil) end))
               (next (min next-d next-t))
               (chunk (buffer-substring-no-properties at next))
               (len (length chunk)))
          (push chunk parts)
          (push (list clean-pos (+ clean-pos len) at next) pieces)
          (setq clean-pos (+ clean-pos len) at next)))))
    (cons (apply #'concat (nreverse parts)) (nreverse pieces))))

(defun romacs-agent-log-links--buf-to-clean (pos pieces)
  "Map buffer position POS to its clean offset via PIECES, or nil."
  (when-let* ((piece (seq-find (pcase-lambda (`(,_ ,_ ,bbeg ,bend))
                                 (and (<= bbeg pos) (< pos bend)))
                               pieces)))
    (+ (nth 0 piece) (- pos (nth 2 piece)))))

(defun romacs-agent-log-links--clean-to-buf (offset pieces &optional end-p)
  "Map clean OFFSET back to a buffer position via PIECES."
  (if-let* ((piece (seq-find (pcase-lambda (`(,cbeg ,cend . ,_))
                               (if end-p (and (< cbeg offset) (<= offset cend))
                                 (and (<= cbeg offset) (< offset cend))))
                             pieces)))
      (if (= (- (nth 3 piece) (nth 2 piece)) (- (nth 1 piece) (nth 0 piece)))
          (+ (nth 2 piece) (- offset (nth 0 piece)))
        (if end-p (nth 3 piece) (nth 2 piece)))
    (when pieces (nth 3 (car (last pieces))))))

(defun romacs-agent-log-links--span-link-at (pos beg end)
  "Find the Markdown link at POS within buffer span BEG..END."
  (pcase-let* ((`(,text . ,pieces) (romacs-agent-log-links--mapped-source beg end))
               (cpos (romacs-agent-log-links--buf-to-clean pos pieces)))
    (when cpos
      (when-let* ((link (seq-find (pcase-lambda (`(,lbeg ,lend . ,_))
                                    (and (<= lbeg cpos) (< cpos lend)))
                                  (romacs-markdown-links-in-string text))))
        (list (romacs-agent-log-links--clean-to-buf (nth 0 link) pieces)
              (romacs-agent-log-links--clean-to-buf (nth 1 link) pieces t)
              (nth 2 link)
              (nth 3 link))))))

(defun romacs-agent-log-links--sync-live (beg end)
  "Sync dirty in-progress subagent messages intersecting BEG..END."
  (when (and romacs-agent-log--subagent-msgs
             (> (hash-table-count romacs-agent-log--subagent-msgs) 0)
             romacs-agent-log--subagent-sync-function)
    (funcall romacs-agent-log--subagent-sync-function beg end)))

(defun romacs-agent-log-links-at (pos)
  "Return (START END LABEL DEST) for the Markdown link at POS in a chat, or nil."
  (when (and romacs-agent-log--end
             (<= (point-min) pos)
             (< pos (min (point-max) romacs-agent-log--end)))
    (romacs-agent-log-links--sync-live pos (1+ pos))
    (or (romacs-agent-log-links--target-at pos)
        (save-restriction
          (widen)
          (cond
           ((get-text-property pos 'romacs-agent-log-table) nil)
           ((get-text-property pos 'romacs-agent-log-rounds-quote) nil)
           (t
            (pcase-let* ((`(,start . ,end) (romacs-agent-log--entry-at pos))
                         (kind (get-text-property start 'romacs-agent-log-entry)))
              (when (memq kind romacs-agent-log-links--text-entries)
                (romacs-agent-log-links--span-link-at pos start end)))))))))

(defun romacs-agent-log-links--record (links seen acc)
  "Add non-empty deduplicated (LABEL . DEST) pairs from LINKS onto ACC."
  (pcase-dolist (`(,_ ,_ ,label ,dest) links)
    (let ((clean (romacs-agent-log-links--norm label)))
      (when (and (not (string-empty-p dest))
                 (not (gethash (cons clean dest) seen)))
        (puthash (cons clean dest) t seen)
        (push (cons clean dest) acc))))
  acc)

(defun romacs-agent-log-links--collect-targets (beg end seen acc)
  "Collect deduplicated links from `romacs-markdown-link-target' in BEG..END."
  (let ((at beg))
    (while (and (< at end) (setq at (text-property-not-all at end 'romacs-markdown-link-target nil)))
      (let* ((target (get-text-property at 'romacs-markdown-link-target))
             (next (next-single-property-change at 'romacs-markdown-link-target nil end))
             (clean (romacs-agent-log-links--norm (car target)))
             (dest (cdr target)))
        (when (and (not (string-empty-p dest))
                   (not (gethash (cons clean dest) seen)))
          (puthash (cons clean dest) t seen)
          (push (cons clean dest) acc))
        (setq at next))))
  acc)

(defun romacs-agent-log-links--collect-text-entry (start end seen acc vis-beg vis-end)
  "Collect links from Markdown entry START..END within VIS-BEG..VIS-END."
  (let ((narrowed (and vis-beg vis-end (or (> vis-beg start) (< vis-end end)))))
    (if (not narrowed)
        (pcase-let ((`(,text . ,_) (romacs-agent-log-links--mapped-source start end t)))
          (romacs-agent-log-links--record (romacs-markdown-links-in-string text) seen acc))
      ;; When narrowed, parse non-table Markdown with full-entry context and
      ;; collect rendered table links from their per-character target spans.
      (pcase-let* ((`(,text . ,pieces) (romacs-agent-log-links--mapped-source start end nil))
                   (links (romacs-markdown-links-in-string text))
                   (items nil)
                   (at (max start vis-beg))
                   (stop (min end vis-end)))
        (pcase-dolist (`(,lbeg ,lend ,label ,dest) links)
          (let ((b1 (romacs-agent-log-links--clean-to-buf lbeg pieces))
                (b2 (romacs-agent-log-links--clean-to-buf lend pieces t)))
            (when (and b1 b2 (< b1 vis-end) (> b2 vis-beg))
              (push (list b1 label dest) items))))
        (while (and (< at stop) (setq at (text-property-not-all at stop 'romacs-markdown-link-target nil)))
          (let* ((target (get-text-property at 'romacs-markdown-link-target))
                 (next (next-single-property-change at 'romacs-markdown-link-target nil stop)))
            (push (list at (car target) (cdr target)) items)
            (setq at next)))
        (setq items (sort items (lambda (a b) (< (car a) (car b)))))
        (romacs-agent-log-links--record
         (mapcar (pcase-lambda (`(,_ ,label ,dest)) (list 0 0 label dest)) items)
         seen acc)))))

(defun romacs-agent-log-links--collect-entry (start end seen vis-beg vis-end)
  "Collect deduplicated links in entry START..END within VIS-BEG..VIS-END."
  (let ((kind (get-text-property start 'romacs-agent-log-entry))
        (acc nil))
    (if (memq kind romacs-agent-log-links--text-entries)
        (setq acc (romacs-agent-log-links--collect-text-entry start end seen acc vis-beg vis-end))
      ;; Non-text entries: incoming preview quotes and subagent replies.
      (let ((at start))
        (while (< at end)
          (if-let* ((info (get-text-property at 'romacs-agent-log-rounds-quote)))
              (let ((next (next-single-property-change at 'romacs-agent-log-rounds-quote nil end)))
                (when (or (not vis-beg) (and (< at vis-end) (> next vis-beg)))
                  (if (and vis-beg vis-end (or (> vis-beg at) (< vis-end next)))
                      (setq acc (romacs-agent-log-links--collect-targets
                                 (max at vis-beg) (min next vis-end) seen acc))
                    (setq acc (romacs-agent-log-links--record
                               (romacs-markdown-links-in-string (car info)) seen acc))))
                (setq at next))
            (let ((next (or (text-property-not-all at end 'romacs-agent-log-rounds-quote nil) end)))
              (let ((s (if vis-beg (max at vis-beg) at))
                    (e (if vis-end (min next vis-end) next)))
                (when (< s e)
                  (setq acc (romacs-agent-log-links--collect-targets s e seen acc))))
              (setq at next))))))
    (nreverse acc)))

(defun romacs-agent-log-links--collect-span (start end &optional vis-beg vis-end)
  "Collect deduplicated (LABEL . DEST) links in START..END within VIS-BEG..VIS-END."
  (romacs-agent-log-links--sync-live (if vis-beg (max start vis-beg) start)
                                     (if vis-end (min end vis-end) end))
  (save-restriction
    (widen)
    (let ((seen (make-hash-table :test #'equal))
          (out nil)
          (at start))
      (while (< at end)
        (let ((next (or (text-property-not-all (min (1+ at) end) end 'romacs-agent-log-entry nil) end)))
          (when (or (not vis-beg) (and (< at vis-end) (> next vis-beg)))
            (setq out (nconc out (romacs-agent-log-links--collect-entry at next seen vis-beg vis-end))))
          (setq at next)))
      out)))

(defun romacs-agent-log-links--base-dir ()
  "Return the chat session's local working directory, or `default-directory'."
  (let ((cwd (and romacs-agent-log--session (romacs-agent-cwd romacs-agent-log--session))))
    (if (and cwd (not (file-remote-p cwd)) (file-directory-p cwd))
        cwd
      default-directory)))

(defun romacs-agent-log-links-open-at (pos)
  "Open the Markdown link at POS in another window; return non-nil if opened."
  (when-let* ((link (romacs-agent-log-links-at pos))
              (dest (nth 3 link))
              ((not (string-empty-p dest))))
    (romacs-markdown-open-link dest (romacs-agent-log-links--base-dir) t)
    t))

(defun romacs-agent-log-links--inspect-message (dest copy)
  "Format the echo message inspecting or copying link DEST in a chat."
  (if copy
      (concat (propertize "Copied link: " 'face 'shadow)
              (propertize dest 'face 'romacs-markdown-url))
    (concat (propertize "Link: " 'face 'shadow)
            (propertize dest 'face 'romacs-markdown-url)
            (propertize "  " 'face 'shadow)
            (if romacs-agent-log-links--open-command
                (concat (propertize (romacs-agent-log--key romacs-agent-log-links--open-command) 'face 'help-key-binding)
                        (propertize " open · " 'face 'shadow))
              "")
            (propertize (romacs-agent-log--key 'romacs-markdown-toggle-link-display) 'face 'help-key-binding)
            (propertize " toggle" 'face 'shadow))))

(defun romacs-agent-log-links--candidate (label dest)
  "Format a `completing-read' candidate string for LABEL and DEST."
  (if (or (string-empty-p label) (equal label dest))
      (propertize dest 'face 'romacs-markdown-url)
    (concat (propertize label 'face 'romacs-markdown-link)
            (propertize "  →  " 'face 'shadow)
            (propertize dest 'face 'romacs-markdown-url))))

(defun romacs-agent-log-links--pick (links copy)
  "Prompt the user to choose among LINKS ((LABEL . DEST) ...) and open or COPY it."
  (let* ((candidates (mapcar (pcase-lambda (`(,label . ,dest))
                               (cons (romacs-agent-log-links--candidate label dest) dest))
                             links))
         (keys (mapcar #'car candidates))
         (table (lambda (string pred action)
                  (if (eq action 'metadata)
                      '(metadata (display-sort-function . identity))
                    (complete-with-action action keys string pred))))
         (choice (completing-read (if copy "Copy link: " "Open link: ") table nil t))
         (dest (cdr (assoc choice candidates))))
    (if copy
        (progn
          (kill-new dest)
          (message "%s" (romacs-agent-log-links--inspect-message dest t)))
      (romacs-markdown-open-link dest (romacs-agent-log-links--base-dir) t))
    dest))

(defun romacs-agent-log-link (&optional copy)
  "Inspect the Markdown link at point, or pick a link from this reply or chat.
When point is on a link, show its destination in the echo area (with
prefix argument COPY, copy the destination to the kill ring).  When
point is not on a link, offer completion over all links in the current
entry (or the chat) showing each label and destination, and open the
chosen link (or copy it with COPY)."
  (interactive "P")
  (if-let* ((link (romacs-agent-log-links-at (point)))
            (dest (nth 3 link))
            ((not (string-empty-p dest))))
      (progn
        (when copy (kill-new dest))
        (message "%s" (romacs-agent-log-links--inspect-message dest copy))
        dest)
    (let* ((pos (point))
           (vis-beg (point-min))
           (vis-end (and romacs-agent-log--end (min (point-max) romacs-agent-log--end)))
           (entry (save-restriction
                    (widen)
                    (and romacs-agent-log--end (< pos romacs-agent-log--end)
                         (romacs-agent-log--entry-at pos))))
           (links (or (and entry vis-end
                           (romacs-agent-log-links--collect-span (car entry) (cdr entry) vis-beg vis-end))
                      (and romacs-agent-log--end vis-end
                           (romacs-agent-log-links--collect-span (save-restriction (widen) (point-min))
                                                                 romacs-agent-log--end vis-beg vis-end))
                      (user-error "No links in this chat"))))
      (romacs-agent-log-links--pick links copy))))

(put 'romacs-agent-log-link 'completion-predicate #'romacs-agent-log--buffer-p)

(provide 'romacs-agent-log-links)
;;; romacs-agent-log-links.el ends here
