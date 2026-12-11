;;; romacs-mail-home.el --- Mail home dashboard view -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:
;; The `romacs-mail' home buffer: saved searches with semantic icons,
;; key pills, live async thread counts updated in place, every tag with
;; its thread count (RET searches it), per-account
;; `romacs-working' sync indicators, and a `keymap-popup' help menu.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'keymap-popup)
(require 'romacs-key-hint)
(require 'romacs-mail)
(require 'romacs-mail-commands)
(require 'romacs-working)
(require 'romacs-ui)

(declare-function romacs-mail-search "romacs-mail-search" (query))
(declare-function romacs-mail-compose "romacs-mail-send" (&optional to subject other-headers continue switch-function yank-action send-actions return-action))
(declare-function hl-line-highlight "hl-line" ())

(defconst romacs-mail-home-buffer-name "*romacs-mail*"
  "Name of the `romacs-mail' home buffer.")

(defconst romacs-mail-home--hints
  '(romacs-mail-search romacs-mail-jump romacs-mail-compose romacs-mail-home-refresh
    romacs-mail-sync romacs-mail-home-help quit-window)
  "Commands the home view's hint line names, in order.")

(defconst romacs-mail-home--working-cols 6
  "Width in columns of each syncing account's `romacs-working' indicator.")

(defconst romacs-mail-home--header-cols 8
  "Width in columns of the header indexing `romacs-working' indicator.")

(defvar-local romacs-mail-home--counts nil
  "Hash table mapping saved-search query strings to integer counts or nil.")

(defvar-local romacs-mail-home--generation 0
  "Monotonic generation token guarding async replies for this buffer.")

(defvar-local romacs-mail-home--working-ids nil
  "List of `romacs-working' ids owned by this home buffer.")

(defvar-local romacs-mail-home--account-states nil
  "Ordered alist of (NAME . STATE) currently rendered in this home buffer.")

(defvar-local romacs-mail-home--indexing nil
  "Non-nil when the rendered home buffer is showing active indexing.")

(defvar-local romacs-mail-home--index-done nil
  "Last `indexing.done' value observed, for advancing the header bead.")

(defun romacs-mail-home--stop-working ()
  "Stop all `romacs-working' indicators owned by the current home buffer."
  (dolist (id romacs-mail-home--working-ids)
    (romacs-working-stop id))
  (setq romacs-mail-home--working-ids nil))

(defun romacs-mail-home--indexing-p (status)
  "Return non-nil when daemon STATUS reports active indexing."
  (let ((index (and (hash-table-p status) (gethash "index" status))))
    (and (hash-table-p index) (hash-table-p (gethash "indexing" index)))))

(defun romacs-mail-home--format-summary (status)
  "Format the index summary string from daemon STATUS hash table."
  (let* ((index (and (hash-table-p status) (gethash "index" status)))
         (msgs (and (hash-table-p index) (gethash "messages" index)))
         (threads (and (hash-table-p index) (gethash "threads" index)))
         (indexing (and (hash-table-p index) (gethash "indexing" index))))
    (cond
     ((hash-table-p indexing)
      (format "indexing %s/%s files" (or (gethash "done" indexing) 0)
              (or (gethash "total" indexing) 0)))
     ((and (integerp threads) (integerp msgs))
      (format "%d threads · %d messages" threads msgs))
     (t "connecting..."))))

(defun romacs-mail-home--account-entries (status)
  "Return a list of account status hash tables from STATUS or configured accounts."
  (let ((from-status (and (hash-table-p status) (gethash "accounts" status))))
    (if (and (vectorp from-status) (> (length from-status) 0))
        (append from-status nil)
      (mapcar (lambda (entry)
                (romacs-agent-rpc-object "name" (car entry) "state" "idle"
                                         "error" :null "last" :null))
              romacs-mail-accounts))))

(defun romacs-mail-home--format-account-state (acc)
  "Format state, relative last sync time, or error for account hash table ACC."
  (let ((state (or (gethash "state" acc) "idle"))
        (err (gethash "error" acc))
        (last (gethash "last" acc)))
    (pcase state
      ("syncing" (propertize "syncing" 'face 'romacs-working-running))
      ("failed"
       (concat (propertize "failed" 'face 'error)
               (if (and (stringp err) (not (string-empty-p err)))
                   (concat "  " (propertize err 'face 'error))
                 "")))
      (_ (propertize (romacs-mail-relative-ago (and (numberp last) last))
                     'face 'romacs-mail-muted)))))

(defun romacs-mail-home--format-count (count indexing-p)
  "Format saved-search COUNT string, using a dim dash while INDEXING-P.
A count of mail waiting is in `romacs-mail-count'; nothing waiting (zero,
a dash, a count still coming) is quiet, in `romacs-ui-muted'."
  (let ((txt (cond (indexing-p "–")
                   ((integerp count) (number-to-string count))
                   (t "..."))))
    (propertize (format "%8s" txt) 'face (if (and (integerp count) (> count 0) (not indexing-p))
                                            'romacs-mail-count
                                          'romacs-ui-muted))))

(defun romacs-mail-home--search-key (entry)
  "The keys that open saved search ENTRY here: the jump's, then its own."
  (let ((jump (romacs-key-hint-key #'romacs-mail-jump))
        (key (romacs-mail-saved-search-key entry)))
    (if (and jump key)
        (propertize (concat (key-description jump) " " key) 'face 'help-key-binding)
      "")))

(defun romacs-mail-home--insert-search-row (entry count indexing-p)
  "Insert one saved-search row for ENTRY with integer COUNT or INDEXING-P."
  (let* ((name (plist-get entry :name))
         (query (plist-get entry :query))
         (key (romacs-mail-home--search-key entry))
         (icon-face (or (plist-get entry :face) 'romacs-icons-blue))
         (icon (romacs-mail-icon (or (plist-get entry :icon) 'mail) icon-face))
         (name-face (if (and (not indexing-p) (integerp count) (> count 0))
                        'romacs-mail-subject-unread
                      'romacs-mail-subject))
         (start (point)))
    (insert "  "
            key (make-string (max 1 (- 6 (string-width key))) ?\s)
            (if (string-empty-p icon) " " icon)
            " "
            (propertize (format "%-18s" name)
                        'face name-face
                        'romacs-mail-home-name query)
            " "
            (propertize (romacs-mail-home--format-count count indexing-p)
                        'romacs-mail-home-count query)
            "\n")
    (add-text-properties start (point)
                         (list 'romacs-mail-search-query query
                               'mouse-face 'highlight))))

(defun romacs-mail-home--short-count (n)
  "Return N in at most four columns: `987', `5.9k', `54k'."
  (cond ((< n 1000) (number-to-string n))
        ((< n 10000) (format "%.1fk" (/ n 1000.0)))
        (t (format "%dk" (round n 1000)))))

(defun romacs-mail-home--tags-section (counts width)
  "Return the Tags section's lines for COUNTS, ((TAG . THREADS) ...), WIDTH wide.
Each tag is a chip and its count; RET on one searches `tag:TAG'."
  (let ((lines nil) (line nil) (col 0))
    (pcase-dolist (`(,tag . ,threads) counts)
      (when (and (integerp threads) (> threads 0))
        (let* ((item (propertize (concat (romacs-mail-format-tag
                                          tag (if (<= (+ 2 (string-width tag)) (- width 8)) t (max 6 (- width 8))))
                                         (propertize (concat " " (romacs-mail-home--short-count threads))
                                                     'face 'romacs-mail-count))
                                 'romacs-mail-search-query (concat "tag:" tag)
                                 'mouse-face 'highlight
                                 'help-echo (format "%s: %d threads" tag threads)))
               (w (+ 2 (string-width item))))
          (when (and line (> (+ col w) width))
            (push (apply #'concat (nreverse line)) lines)
            (setq line nil col 0))
          (push (concat "  " item) line)
          (setq col (+ col w)))))
    (when line (push (apply #'concat (nreverse line)) lines))
    (mapconcat (lambda (l) (concat l "\n")) (nreverse lines) "")))

(defun romacs-mail-home--section (title)
  "TITLE as a section heading line: its name, then a hairline to the edge."
  (concat (propertize title 'face 'romacs-mail-section) " " (romacs-ui-rule :align-to 'right) "\n"))

(defun romacs-mail-home--insert-tags ()
  "Insert the Tags section, marked so it is redrawn in place: `...' while
the index is built, a quiet `No tags' when none has a thread."
  (let* ((start (point))
         (win (get-buffer-window (current-buffer)))
         (tags (romacs-mail-home--tags-section romacs-mail--tag-counts
                                               (- (if win (window-body-width win) (frame-width)) 2))))
    (insert (romacs-mail-home--section "Tags")
            (if (string-empty-p tags)
                (concat "  " (propertize (if romacs-mail-home--indexing "..." "No tags") 'face 'romacs-ui-muted) "\n")
              tags))
    (put-text-property start (point) 'romacs-mail-home-tags t)))

(defun romacs-mail-home--update-tags ()
  "Redraw the Tags section of a live home buffer in place."
  (when-let* ((buf (get-buffer romacs-mail-home-buffer-name)))
    (with-current-buffer buf
      (when (derived-mode-p 'romacs-mail-home-mode)
        (when-let* ((span (romacs-mail-home--find-span 'romacs-mail-home-tags t)))
          (let ((inhibit-read-only t)
                (keep (get-text-property (point) 'romacs-mail-search-query))
                (line (line-number-at-pos)))
            (with-silent-modifications
              (save-excursion
                (delete-region (car span) (cdr span))
                (goto-char (car span))
                (romacs-mail-home--insert-tags)))
            (if-let* ((at (and keep (romacs-mail-home--find-span 'romacs-mail-search-query keep))))
                (goto-char (car at))
              (goto-char (point-min))
              (forward-line (1- line)))
            (romacs-mail-home--sync-highlight)))))))

(add-hook 'romacs-mail-tags-functions #'romacs-mail-home--update-tags)

(defun romacs-mail-home--insert-account-row (acc)
  "Insert one account status row for ACC.
Syncing accounts place `romacs-working' at column 0; idle and failed accounts
show a steady check or error glyph without dotted braille cells."
  (let* ((name (or (gethash "name" acc) ""))
         (state (or (gethash "state" acc) "idle"))
         (start (point)))
    (cond
     ((equal state "syncing")
      (let ((wid (list 'romacs-mail-home (current-buffer) name)))
        (insert (romacs-working-still romacs-mail-home--working-cols 'running)
                "  "
                (propertize (format "%-16s" name) 'face 'romacs-mail-header-value)
                " "
                (propertize (romacs-mail-home--format-account-state acc)
                            'romacs-mail-home-account-state name)
                "\n")
        (push wid romacs-mail-home--working-ids)
        (romacs-working-show wid (current-buffer) start
                             romacs-mail-home--working-cols 'running)))
     (t
      (let ((glyph (if (equal state "failed")
                       (let ((ic (romacs-mail-icon 'error 'error)))
                         (if (string-empty-p ic) (propertize "⊘" 'face 'error) ic))
                     (propertize "✓" 'face 'romacs-mail-muted))))
        (insert "  "
                glyph
                "  "
                (propertize (format "%-16s" name) 'face 'romacs-mail-header-value)
                " "
                (propertize (romacs-mail-home--format-account-state acc)
                            'romacs-mail-home-account-state name)
                "\n"))))))

(defun romacs-mail-home--goto-first-search ()
  "Place point on the first saved-search line, if present."
  (when-let* ((pos (text-property-not-all (point-min) (point-max) 'romacs-mail-search-query nil)))
    (goto-char pos)))

(defun romacs-mail-home--insert-header (indexing-p)
  "Insert the fixed title banner and 1-line working slot below it.
Icon and \"Mail\" stay fixed on line 1; while INDEXING-P, line 2 hosts the
column-0 `romacs-working' indicator so layout never jumps when indexing ends."
  (let ((icon (romacs-mail-icon 'mail 'romacs-mail-section))
        (summary (propertize (romacs-mail-home--format-summary romacs-mail--status)
                             'face 'romacs-mail-muted
                             'romacs-mail-home-summary t)))
    (insert (if (string-empty-p icon) "" (concat icon " "))
            (propertize "Mail" 'face 'romacs-mail-header-subject)
            "   "
            summary
            "\n")
    (if indexing-p
        (let ((hdr-wid (list 'romacs-mail-home-header (current-buffer)))
              (start (point)))
          (insert (romacs-working-still romacs-mail-home--header-cols 'running) "\n")
          (push hdr-wid romacs-mail-home--working-ids)
          (romacs-working-show hdr-wid (current-buffer) start
                               romacs-mail-home--header-cols 'running))
      (insert "\n"))))

(defun romacs-mail-home--sync-highlight ()
  "Keep window point and `hl-line' highlight synced after async redraws."
  (let ((pt (point)))
    (dolist (win (get-buffer-window-list (current-buffer) nil t))
      (set-window-point win pt)))
  (when (bound-and-true-p hl-line-mode)
    (hl-line-highlight)))

(defun romacs-mail-home--build (&optional keep-query)
  "Build the `romacs-mail' home buffer layout from scratch.
Preserves point on KEEP-QUERY when given, else starts on the first search."
  (let* ((inhibit-read-only t)
         (indexing-p (romacs-mail-home--indexing-p romacs-mail--status))
         (accounts (romacs-mail-home--account-entries romacs-mail--status)))
    (romacs-mail-home--stop-working)
    (setq romacs-mail-home--indexing indexing-p
          romacs-mail-home--account-states
          (mapcar (lambda (a) (cons (or (gethash "name" a) "")
                                    (or (gethash "state" a) "idle")))
                  accounts))
    (with-silent-modifications
      (erase-buffer)
      (romacs-mail-home--insert-header indexing-p)
      (insert (romacs-mail-home--section "Saved searches"))
      (dolist (entry romacs-mail-saved-searches)
        (romacs-mail-home--insert-search-row
         entry
         (and romacs-mail-home--counts
              (gethash (plist-get entry :query) romacs-mail-home--counts))
         indexing-p))
      (insert "\n")
      (romacs-mail-home--insert-tags)
      (insert "\n" (romacs-mail-home--section "Accounts"))
      (if accounts
          (dolist (acc accounts) (romacs-mail-home--insert-account-row acc))
        (insert "  " (propertize "No accounts configured: add one with" 'face 'romacs-mail-muted)
                " " (romacs-ui-chip "romacs-mail-account" :tone 'muted) "\n"))
      (insert "\n"
              (romacs-key-hints romacs-mail-home--hints 'romacs-mail-muted)
              "\n"))
    (if-let* ((span (and keep-query (romacs-mail-home--find-span 'romacs-mail-search-query keep-query))))
        (goto-char (car span))
      (romacs-mail-home--goto-first-search))
    (romacs-mail-home--sync-highlight)))

;;; In-place updates

(defun romacs-mail-home--find-span (prop value)
  "Find (START . END) of the first span where PROP equals VALUE, or nil."
  (let ((pos (point-min)) (found nil))
    (while (and (< pos (point-max)) (not found))
      (if (equal (get-text-property pos prop) value)
          (setq found (cons pos (or (next-single-property-change pos prop) (point-max))))
        (setq pos (or (next-single-property-change pos prop) (point-max)))))
    found))

(defun romacs-mail-home--replace-span (prop value new-text)
  "Replace the text of the span where PROP equals VALUE with NEW-TEXT in place."
  (when-let* ((span (romacs-mail-home--find-span prop value)))
    (let ((inhibit-read-only t)
          (keep (text-properties-at (car span))))
      (with-silent-modifications
        (save-excursion
          (goto-char (car span))
          (delete-region (car span) (cdr span))
          (let ((s (point)))
            (insert new-text)
            (put-text-property s (point) prop value)
            (when-let* ((q (plist-get keep 'romacs-mail-search-query)))
              (add-text-properties s (point) (list 'romacs-mail-search-query q 'mouse-face 'highlight))))))
      (romacs-mail-home--sync-highlight))))

(defun romacs-mail-home--update-count (query count)
  "Update saved-search QUERY's displayed COUNT and name weight in place."
  (let ((indexing-p romacs-mail-home--indexing))
    (romacs-mail-home--replace-span
     'romacs-mail-home-count query
     (romacs-mail-home--format-count count indexing-p))
    (when-let* ((span (romacs-mail-home--find-span 'romacs-mail-home-name query)))
      (let ((inhibit-read-only t))
        (with-silent-modifications
          (put-text-property (car span) (cdr span) 'face
                             (if (and (not indexing-p) (integerp count) (> count 0))
                                 'romacs-mail-subject-unread
                               'romacs-mail-subject)))))))

(defun romacs-mail-home--update-status (status)
  "Update header and account indicators in place from STATUS."
  (let* ((accounts (romacs-mail-home--account-entries status))
         (states (mapcar (lambda (a) (cons (or (gethash "name" a) "")
                                           (or (gethash "state" a) "idle")))
                         accounts))
         (now-indexing (romacs-mail-home--indexing-p status))
         (was-indexing romacs-mail-home--indexing))
    (if (or (not (equal states romacs-mail-home--account-states))
            (not (eq (not (null now-indexing)) (not (null was-indexing)))))
        (progn
          (romacs-mail-home--build (get-text-property (pos-bol) 'romacs-mail-search-query))
          (when (and was-indexing (not now-indexing))
            (romacs-mail-home--fetch-counts)))
      (when now-indexing
        (let* ((hdr-wid (list 'romacs-mail-home-header (current-buffer)))
               (index (gethash "index" status))
               (done (gethash "done" (gethash "indexing" index))))
          (when (and (integerp done) (not (eql done romacs-mail-home--index-done)))
            (setq romacs-mail-home--index-done done)
            (romacs-working-advance hdr-wid))))
      (romacs-mail-home--replace-span
       'romacs-mail-home-summary t
       (propertize (romacs-mail-home--format-summary status) 'face 'romacs-mail-muted))
      (dolist (acc accounts)
        (let ((name (or (gethash "name" acc) ""))
              (state (or (gethash "state" acc) "idle")))
          (when (equal state "syncing")
            (romacs-working-advance (list 'romacs-mail-home (current-buffer) name)))
          (romacs-mail-home--replace-span
           'romacs-mail-home-account-state name
           (romacs-mail-home--format-account-state acc)))))))

;;; Async requests and hooks

(defun romacs-mail-home--fetch-counts ()
  "Request live thread counts asynchronously for every saved search."
  (unless (romacs-mail-home--indexing-p romacs-mail--status)
    (let ((buf (current-buffer))
          (gen (cl-incf romacs-mail-home--generation)))
      (dolist (entry romacs-mail-saved-searches)
        (let ((query (plist-get entry :query)))
          (romacs-mail-request
           "count" (romacs-agent-rpc-object "query" query
                                            "utc_offset" (or (car (current-time-zone)) 0))
           (lambda (result err)
             (when (and (not err) (hash-table-p result) (buffer-live-p buf))
               (with-current-buffer buf
                 (when (= romacs-mail-home--generation gen)
                   (let ((n (gethash "count" result)))
                     (puthash query n romacs-mail-home--counts)
                     (romacs-mail-home--update-count query n))))))))))))

(defun romacs-mail-home--fetch-status ()
  "Request current daemon status asynchronously."
  (let ((buf (current-buffer)))
    (romacs-mail-request
     "status" (romacs-agent-rpc-object)
     (lambda (result err)
       (when (and (not err) (hash-table-p result) (buffer-live-p buf))
         (setq romacs-mail--status result)
         (with-current-buffer buf
           (romacs-mail-home--update-status result)))))))

(defun romacs-mail-home--on-status (params)
  "Update any live home buffer in place when a `status' event arrives."
  (when-let* ((buf (get-buffer romacs-mail-home-buffer-name)))
    (when (buffer-live-p buf)
      (with-current-buffer buf
        (when (derived-mode-p 'romacs-mail-home-mode)
          (romacs-mail-home--update-status params))))))

(defun romacs-mail-home--on-changed (_params)
  "Refresh saved-search counts when the home buffer is visible."
  (when-let* ((buf (get-buffer romacs-mail-home-buffer-name)))
    (when (and (buffer-live-p buf) (get-buffer-window buf 'visible))
      (with-current-buffer buf
        (when (derived-mode-p 'romacs-mail-home-mode)
          (romacs-mail-home--fetch-counts)
          (romacs-mail-tags-refresh))))))

(defun romacs-mail-home--on-reconnect ()
  "Refresh any live home buffer after the daemon reconnects."
  (when-let* ((buf (get-buffer romacs-mail-home-buffer-name)))
    (when (buffer-live-p buf)
      (with-current-buffer buf
        (when (derived-mode-p 'romacs-mail-home-mode)
          (romacs-mail-home-refresh))))))

(add-hook 'romacs-mail-status-functions #'romacs-mail-home--on-status)
(add-hook 'romacs-mail-changed-functions #'romacs-mail-home--on-changed)
(add-hook 'romacs-mail-reconnect-functions #'romacs-mail-home--on-reconnect)

;;; Commands

(defun romacs-mail-home-open-at-point ()
  "Open the saved search on the current line."
  (interactive nil romacs-mail-home-mode)
  (if-let* ((query (or (get-text-property (point) 'romacs-mail-search-query)
                       (get-text-property (pos-bol) 'romacs-mail-search-query)
                       (let ((at (next-single-property-change (pos-bol) 'romacs-mail-search-query nil (pos-eol))))
                         (and (< at (pos-eol)) (get-text-property at 'romacs-mail-search-query))))))
      (romacs-mail-search query)
    (user-error "No saved search or tag on this line")))

(defun romacs-mail-home--item-on-line ()
  "Return where the line's first saved search or tag starts, or nil."
  (text-property-not-all (pos-bol) (pos-eol) 'romacs-mail-search-query nil))

(defun romacs-mail-home--line-step (step)
  "Move STEP lines at a time to the next line with a saved search or tag."
  (let ((start (point)) (found nil))
    (while (and (not found) (= (forward-line step) 0) (not (eobp)))
      (setq found (romacs-mail-home--item-on-line)))
    (goto-char (or found start))))

(defun romacs-mail-home-next ()
  "Move to the next line with a saved search or tag."
  (interactive nil romacs-mail-home-mode)
  (romacs-mail-home--line-step 1))

(defun romacs-mail-home-previous ()
  "Move to the previous line with a saved search or tag."
  (interactive nil romacs-mail-home-mode)
  (romacs-mail-home--line-step -1))

(defun romacs-mail-home-refresh ()
  "Refresh saved-search counts, the tags and daemon sync status."
  (interactive nil romacs-mail-home-mode)
  (romacs-mail-home--fetch-status)
  (romacs-mail-home--fetch-counts)
  (romacs-mail-tags-refresh))

(defun romacs-mail-home-next-item ()
  "Move to the next saved search or tag."
  (interactive nil romacs-mail-home-mode)
  (let* ((here (or (and (get-text-property (point) 'romacs-mail-search-query)
                        (next-single-property-change (point) 'romacs-mail-search-query))
                   (point)))
         (next (text-property-not-all here (point-max) 'romacs-mail-search-query nil)))
    (if next (goto-char next) (romacs-mail-home--goto-first-search))))

(defun romacs-mail-home-previous-item ()
  "Move to the start of the saved search or tag before point."
  (interactive nil romacs-mail-home-mode)
  (let ((pos (point-min)) (found nil))
    (while (< pos (point))
      (when (and (get-text-property pos 'romacs-mail-search-query)
                 (or (= pos (point-min))
                     (not (equal (get-text-property (1- pos) 'romacs-mail-search-query)
                                 (get-text-property pos 'romacs-mail-search-query)))))
        (setq found pos))
      (setq pos (next-single-property-change pos 'romacs-mail-search-query nil (point-max))))
    (when found (goto-char found))))

(keymap-popup-define romacs-mail-home-mode-map
  "Mail"
  :parent special-mode-map
  :group "Navigate"
  "RET" ("Open search or tag" romacs-mail-home-open-at-point)
  "TAB" ("Next search or tag" romacs-mail-home-next-item)
  "<backtab>" ("Previous search or tag" romacs-mail-home-previous-item)
  "n" ("Next line" romacs-mail-home-next)
  "p" ("Previous line" romacs-mail-home-previous)
  :group "Search"
  "s" ("New search" romacs-mail-search)
  "j" ("Saved search" romacs-mail-jump)
  "t" ("Search by tag" romacs-mail-search-by-tag)
  :group "Actions"
  "m" ("Compose" romacs-mail-compose)
  "=" ("Refresh" romacs-mail-home-refresh)
  "G" ("Sync" romacs-mail-sync)
  "?" ("Help" romacs-mail-home-help)
  "q" ("Quit" quit-window))
;; Keys that repeat another's command: bound, not listed in the menu.
(keymap-set romacs-mail-home-mode-map "g" #'romacs-mail-home-refresh)
(keymap-set romacs-mail-home-mode-map "U" #'romacs-mail-sync)

(defun romacs-mail-home-help ()
  "Open the floating glass command menu for `romacs-mail-home-mode'."
  (interactive nil romacs-mail-home-mode)
  (keymap-popup romacs-mail-home-mode-map))

(define-derived-mode romacs-mail-home-mode special-mode "Mail"
  "Major mode for the `romacs-mail' home dashboard.
\\{romacs-mail-home-mode-map}"
  :interactive nil
  (setq-local romacs-mail-home--counts (make-hash-table :test #'equal)
              truncate-lines t
              hl-line-face 'romacs-list-row
              revert-buffer-function (lambda (&rest _) (romacs-mail-home-refresh)))
  (hl-line-mode 1)
  (add-hook 'kill-buffer-hook #'romacs-mail-home--stop-working nil t)
  (add-hook 'change-major-mode-hook #'romacs-mail-home--stop-working nil t))

;;;###autoload
(defun romacs-mail ()
  "Open the built-in Romacs mail home dashboard."
  (interactive)
  (let ((buf (get-buffer-create romacs-mail-home-buffer-name)))
    (with-current-buffer buf
      (unless (derived-mode-p 'romacs-mail-home-mode)
        (romacs-mail-home-mode))
      (romacs-mail-home--build)
      (romacs-mail-home-refresh))
    (pop-to-buffer-same-window buf)))

(provide 'romacs-mail-home)
;;; romacs-mail-home.el ends here
