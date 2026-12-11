;;; romacs-agent-log-tables.el --- A chat reply's pipe tables as grids -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; A reply's top-level pipe tables are drawn as grids as soon as they are
;; final while it streams (romacs-agent-log-faces.el), the rest once it ends.
;; Their source, width state and grid length are in `romacs-agent-log-table'.
;; On a width change the windows' spans refit first, then the rest at idle.

;;; Code:

(require 'cl-lib)
(require 'romacs-agent-log)
(require 'romacs-markdown)
(require 'romacs-markdown-links)

(defvar-local romacs-agent-log-tables--target nil
  "The chat's last width requested for refitting.")
(defvar-local romacs-agent-log-tables--next nil
  "Where the idle table pass resumes, nil when it has finished.")
(defvar-local romacs-agent-log-tables--timer nil
  "The idle timer for the next slice.")

(defun romacs-agent-log-tables--window-width ()
  "The narrowest window body width, or the last layout width when hidden."
  (if-let* ((windows (get-buffer-window-list nil nil t)))
      (apply #'min (mapcar #'window-body-width windows))
    (+ 2 (or romacs-agent-log-tables--target 78))))

(defun romacs-agent-log-tables--width ()
  "The columns a table may take: the narrowest window showing the chat,
less a margin."
  (max 20 (- (romacs-agent-log-tables--window-width) 2)))

(defun romacs-agent-log-tables--grid (source width &optional labels links)
  "Draw SOURCE at WIDTH with external reference LABELS and resolved LINKS.
Keeps source, (NATURAL . SQUEEZED), length, descriptive-link mode,
LABELS, and LINKS on `romacs-agent-log-table'."
  (when-let* ((rendered (romacs-markdown-table-grid source width t labels))
              (grid (car rendered))
              (natural (cdr rendered)))
    (unless (string-suffix-p "\n" source) (setq grid (string-remove-suffix "\n" grid)))
    (when links
      (setq grid (romacs-markdown-annotate-table-links grid source links width labels)))
    (propertize grid 'romacs-agent-log-table
                (list source (cons natural (and (< width natural) width))
                      (length grid) romacs-markdown-link-descriptive labels links))))

(defconst romacs-agent-log-tables--drawn
  '(face invisible display fontified composition romacs-agent-log-table romacs-markdown-link-target)
  "What a table's text carries of its drawing, not of the transcript.")

(defun romacs-agent-log-tables--put (beg end grid)
  "Put GRID, or the source it is drawn from, in place of BEG..END, with
what the transcript marks there:
its entry and round on the first character, the rest throughout."
  (let* ((marks (cl-loop for (key value) on (text-properties-at beg) by #'cddr
                         unless (memq key romacs-agent-log-tables--drawn) append (list key value)))
         (firsts (cl-loop for key in '(romacs-agent-log-entry romacs-agent-log-round)
                          when (plist-member marks key) append (list key (plist-get marks key))))
         (grid (copy-sequence grid)))
    (dolist (key '(romacs-agent-log-entry romacs-agent-log-round)) (cl-remf marks key))
    (add-text-properties 0 (length grid) marks grid)
    (when firsts (add-text-properties 0 1 firsts grid))
    (when (plist-get marks 'romacs-agent-log-dimmed)
      (add-face-text-property 0 (length grid) 'romacs-agent-log-note nil grid))
    (setq grid (romacs-agent-log--sealed grid))
    (romacs-agent-log--writing
      (let ((inhibit-quit t))
        ;; Diff the text so point, mark, and narrowing follow the surviving cells.
        (replace-region-contents beg end grid)
        ;; Matching characters keep old properties in `replace-region-contents'.
        (let ((at 0))
          (while (< at (length grid))
            (let ((next (next-property-change at grid (length grid))))
              (set-text-properties (+ beg at) (+ beg next) (text-properties-at at grid))
              (setq at next))))))
    (length grid)))

(defun romacs-agent-log-tables--ended-p (stop end)
  "Whether a table that stops at STOP, a line's start, has ended in the
text up to END: a whole line follows, blank or no row, and then text.
A line still coming may yet become a row."
  (save-excursion
    (goto-char stop)
    (and (search-forward "\n" end t)
         (progn (goto-char stop) (re-search-forward "[^ \t\n]" end t)))))

(defun romacs-agent-log-tables--entry-links (start end)
  "Return Markdown links in START..END with already-drawn tables masked out."
  (when (save-excursion (goto-char start) (re-search-forward "[\\[<]" end t))
    (let ((at start) (parts nil))
      (while (< at end)
        (if (get-text-property at 'romacs-agent-log-table)
            (let ((next (next-single-property-change at 'romacs-agent-log-table nil end)))
              (push (make-string (- next at) ?\s) parts)
              (setq at next))
          (let ((next (or (text-property-not-all at end 'romacs-agent-log-table nil) end)))
            (push (buffer-substring-no-properties at next) parts)
            (setq at next))))
      (romacs-markdown-links-in-string (apply #'concat (nreverse parts))))))

(defun romacs-agent-log-tables--slice-links (links start beg stop)
  "Return LINKS inside BEG..STOP with offsets relative to BEG (origin START)."
  (let ((lo (- beg start)) (hi (- stop start)) (out nil))
    (pcase-dolist (`(,lbeg ,lend ,label ,dest) links)
      (when (and (<= lo lbeg) (<= lend hi))
        (push (list (- lbeg lo) (- lend lo) label dest) out)))
    (nreverse out)))

(defun romacs-agent-log-tables-draw (start end &optional closed)
  "Draw each top-level pipe table of the reply START..END as a grid at
the chat's width, but for one drawn already; with CLOSED, only those
that have ended, as a reply streams.  Return where the last one
drawn ends, if any."
  (when-let* (((save-excursion (goto-char start) (search-forward "|" end t)))
              (tables (cl-remove-if-not (lambda (block)
                                          (and (eq (car block) 'table) (eql (plist-get (nthcdr 3 block) :depth) 0)
                                               (or (not closed) (romacs-agent-log-tables--ended-p (nth 2 block) end))))
                                        (romacs-markdown-blocks start end))))
    (let ((width (romacs-agent-log-tables--width))
          (labels (and (save-excursion (goto-char start) (search-forward "]:" end t))
                       (romacs-markdown-labels start end)))
          (entry-links (romacs-agent-log-tables--entry-links start end))
          last)
      ;; From the last, so the places of those before stay.
      (pcase-dolist (`(,_ ,beg ,stop . ,_) (reverse tables))
        (when-let* (((not (get-text-property beg 'romacs-agent-log-table)))
                    (grid (romacs-agent-log-tables--grid
                           (buffer-substring-no-properties beg stop) width labels
                           (and entry-links (romacs-agent-log-tables--slice-links entry-links start beg stop)))))
          (let ((length (romacs-agent-log-tables--put beg stop grid)))
            (setq last (or last (+ beg length))))))
      last)))

(defun romacs-agent-log-tables--refit-next (from to width)
  "Check the first table in FROM..TO at WIDTH and return its new end."
  (when-let* (((< from to))
              (at (text-property-not-all from to 'romacs-agent-log-table nil))
              (table (get-text-property at 'romacs-agent-log-table)))
    (let* ((beg (if (and (> at (point-min))
                         (eq table (get-text-property (1- at) 'romacs-agent-log-table)))
                    (previous-single-property-change at 'romacs-agent-log-table nil (point-min))
                  at))
           (end (next-single-property-change at 'romacs-agent-log-table nil romacs-agent-log--end))
           (state (nth 1 table))
           (needs (or (not (eq (nth 3 table) romacs-markdown-link-descriptive))
                      (if (consp state)
                          (if (cdr state) (/= width (cdr state)) (< width (car state)))
                        (/= width state)))))
      (if-let* ((needs) (grid (romacs-agent-log-tables--grid (car table) width (nth 4 table) (nth 5 table))))
          (+ beg (romacs-agent-log-tables--put beg end grid))
        end))))

(defun romacs-agent-log-tables--refit-range (span width)
  "Refit every table intersecting SPAN at WIDTH, following its moving end."
  (let ((at (car span)) (end (copy-marker (min (cdr span) romacs-agent-log--end) t)))
    (unwind-protect
        (while (setq at (romacs-agent-log-tables--refit-next at end width)))
      (set-marker end nil))))

(defun romacs-agent-log-tables--span (from above below)
  "The logical lines from ABOVE before FROM through BELOW after it."
  (save-excursion
    (goto-char from)
    (forward-line (- above))
    (cons (point) (progn (goto-char from) (forward-line below) (point)))))

(defun romacs-agent-log-tables--shown (window width)
  "Refit the lines WINDOW could show at WIDTH, also around its point."
  (save-restriction
    (widen)
    (let* ((height (window-body-height window))
           (start (romacs-agent-log-tables--span (window-start window) height (* 2 height)))
           (point (romacs-agent-log-tables--span (window-point window) height height)))
      (if (and (<= (car start) (cdr point)) (<= (car point) (cdr start)))
          (romacs-agent-log-tables--refit-range
           (cons (min (car start) (car point)) (max (cdr start) (cdr point))) width)
        ;; A replacement later in the buffer leaves the earlier span's positions.
        (when (< (car start) (car point))
          (cl-rotatef start point))
        (romacs-agent-log-tables--refit-range start width)
        (romacs-agent-log-tables--refit-range point width)))))

(defun romacs-agent-log-tables--before-redisplay (window)
  "Refit tables reached while the pass at the current width is pending."
  ;; A start moved beyond the span or a deferred tree-sitter frame can draw an old grid until redisplay or idle.
  (when (and romacs-agent-log-tables--next
             (= romacs-agent-log-tables--target (romacs-agent-log-tables--width)))
    (romacs-agent-log-tables--shown window romacs-agent-log-tables--target)))

(defun romacs-agent-log-tables--cancel ()
  "Stop this chat's pending pass and remove its redisplay hook."
  (when romacs-agent-log-tables--timer (cancel-timer romacs-agent-log-tables--timer))
  (when romacs-agent-log-tables--next (set-marker romacs-agent-log-tables--next nil))
  (setq romacs-agent-log-tables--timer nil romacs-agent-log-tables--next nil)
  (remove-hook 'pre-redisplay-functions #'romacs-agent-log-tables--before-redisplay t))

(defun romacs-agent-log-tables--schedule ()
  (setq romacs-agent-log-tables--timer
        (run-with-idle-timer (time-add (or (current-idle-time) 0) 0.01) nil
                             #'romacs-agent-log-tables--slice (current-buffer))))

(defun romacs-agent-log-tables--slice (buffer)
  "Refit another short slice in BUFFER, stopping for pending input."
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (setq romacs-agent-log-tables--timer nil)
      (if (not (get-buffer-window buffer 'visible))
          (progn
            (setq romacs-agent-log-tables--target nil)
            (romacs-agent-log-tables--cancel))
        (save-restriction
          (widen)
          (let ((deadline (+ (float-time) 0.002)))
            (while (and romacs-agent-log-tables--next (not (input-pending-p))
                        (< (float-time) deadline))
              (if-let* ((next (romacs-agent-log-tables--refit-next
                               romacs-agent-log-tables--next romacs-agent-log--end
                               romacs-agent-log-tables--target)))
                  (set-marker romacs-agent-log-tables--next next)
                (romacs-agent-log-tables--cancel)))))
        (when romacs-agent-log-tables--next (romacs-agent-log-tables--schedule))))))

(defun romacs-agent-log-tables-refit (&rest _)
  "At a new width refit the shown spans, then schedule a pass at idle."
  (when romacs-agent-log--end
    (let ((width (romacs-agent-log-tables--width)))
      (unless (eql width romacs-agent-log-tables--target)
        (romacs-agent-log-tables--cancel)
        (setq romacs-agent-log-tables--target nil)
        (dolist (window (get-buffer-window-list nil nil 'visible))
          (romacs-agent-log-tables--shown window width))
        (let ((inhibit-quit t))
          (save-restriction
            (widen)
            (setq romacs-agent-log-tables--next (copy-marker (point-min) t)))
          (add-hook 'pre-redisplay-functions #'romacs-agent-log-tables--before-redisplay nil t)
          (romacs-agent-log-tables--schedule)
          (setq romacs-agent-log-tables--target width))))))

(defun romacs-agent-log-tables-refresh ()
  "Redraw rendered tables in the current chat after link display changes."
  (when romacs-agent-log--end
    (romacs-agent-log-tables--cancel)
    (setq romacs-agent-log-tables--target nil)
    (if (get-buffer-window-list nil nil 'visible)
        (romacs-agent-log-tables-refit)
      (save-restriction
        (widen)
        (romacs-agent-log-tables--refit-range
         (cons (point-min) romacs-agent-log--end)
         (romacs-agent-log-tables--width))))))

(defun romacs-agent-log-tables-source (text)
  "Restore complete grids in TEXT to their original Markdown.
A selection covering only part of a grid keeps the selected characters."
  (let ((at 0) (start 0) pieces)
    (while (setq at (text-property-not-all start (length text) 'romacs-agent-log-table nil text))
      (let ((end (next-single-property-change at 'romacs-agent-log-table text (length text))))
        (pcase-let ((`(,source ,_ ,length . ,_) (get-text-property at 'romacs-agent-log-table text)))
          (push (substring text start at) pieces)
          (push (if (= (- end at) length) source (substring text at end)) pieces))
        (setq start end)))
    (if pieces (apply #'concat (nreverse (cons (substring text start) pieces))) text)))

(defun romacs-agent-log-tables-restore (start end)
  "Put back each whole grid drawn in START..END as the Markdown it was
drawn from, with what the transcript marks there, and return where END
has moved to.  A reply about to be read whole is read as Markdown only."
  (let ((end (copy-marker end t)) (at start))
    (unwind-protect
        (while (and (< at end) (setq at (text-property-not-all at end 'romacs-agent-log-table nil)))
          (pcase-let* ((`(,source ,_ ,length . ,_) (get-text-property at 'romacs-agent-log-table))
                       (stop (next-single-property-change at 'romacs-agent-log-table nil end)))
            (setq at (if (= (- stop at) length) (+ at (romacs-agent-log-tables--put at stop source)) stop))))
      (setq at (marker-position end))
      (set-marker end nil))
    at))

(provide 'romacs-agent-log-tables)
;;; romacs-agent-log-tables.el ends here
