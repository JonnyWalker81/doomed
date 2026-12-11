;;; vc-blame.el --- Who changed each line, in the file's own buffer  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; `vc-blame' shows, in a file's own buffer, which commit last changed each
;; line: a heading over each stretch of lines one commit gave (its short
;; id, author, age and summary), the stretches on alternating backgrounds,
;; the heading's bar and age hotter the newer the commit.  The buffer is
;; read-only while it shows; quitting gives it back as it was.
;;
;; The backend's `blame' streams the stretches as it finds them, in no
;; order; each becomes an overlay as it comes, so a long file shows its
;; first headings before the rest are found.  A modified buffer is blamed
;; as it is, its new lines not committed yet.  From a stretch: its
;; commit's change, the line blamed as it was before that commit (in a
;; buffer of that revision), the next or previous stretch, its id copied.

;;; Code:

(require 'cl-lib)
(require 'hl-line)
(require 'vc-change)
(require 'romacs-key-hint)
(require 'romacs-truncate)

(defgroup vc-blame nil
  "Who changed each line of a file, shown in its buffer."
  :group 'vc
  :prefix "vc-blame-")

(defcustom vc-blame-author-width 18
  "The columns an author's name takes in a blame heading."
  :type 'natnum)

(defface vc-blame-heading '((t :inherit vc-change-hunk-heading :extend t))
  "A blame heading's line, over the stretch of lines it names the commit of.")

(defface vc-blame-id '((t :inherit vc-change-id))
  "A commit's short id in a blame heading.")

(defface vc-blame-author '((t :inherit font-lock-variable-name-face))
  "The author in a blame heading.")

(defface vc-blame-summary '((t nil))
  "The commit's summary in a blame heading.")

(defface vc-blame-stripe '((t :inherit hl-line :extend t))
  "Every other stretch of lines from one commit: only a background.")

(defface vc-blame-hot '((t :inherit (bold warning)))
  "A blame heading's bar and age, for a commit of the last week.")

(defface vc-blame-warm '((t :inherit warning))
  "A blame heading's bar and age, for a commit of the last two months.")

(defface vc-blame-cool '((t :inherit font-lock-comment-face))
  "A blame heading's bar and age, for a commit of the last year.")

(defface vc-blame-cold '((t :inherit shadow))
  "A blame heading's bar and age, for an older commit.")

(defvar-local vc-blame--root nil "The worktree the blamed file is in.")
(defvar-local vc-blame--backend nil "The backend blaming the file.")
(defvar-local vc-blame--file nil "The blamed file, relative to its root.")
(defvar-local vc-blame--revision nil "The revision the buffer is the file at, or nil: on disk.")
(defvar-local vc-blame--own nil "Non-nil in a buffer made to show a revision: quitting kills it.")
(defvar-local vc-blame--stop nil "What stops the backend's blame.")
(defvar-local vc-blame--reading nil "What stops the read of a revision to blame from here.")
(defvar-local vc-blame--generation nil "The blame under way: what came for another is dropped.")
(defvar-local vc-blame--starts nil "Each line's start, then the end, as the blame began.")
(defvar-local vc-blame--overlays nil "The stretches' overlays.")
(defvar-local vc-blame--state nil "Nil while the blame runs, else `done' or its error.")
(defvar-local vc-blame--kept nil "What the buffer had before: (READ-ONLY HEADER-LINE).")
(defvar-local vc-blame--times nil "When the blame began, its first stretch came and it ended.")
(defvar-local vc-blame--headings nil "Each commit's heading made so far, by id: one a commit.")

;;;; Headings: pure

(defun vc-blame-heat (time now)
  "The face of a commit made at TIME (seconds) read at NOW: hotter the newer."
  (let ((days (/ (- now (or time now)) 86400.0)))
    (cond ((< days 7) 'vc-blame-hot) ((< days 60) 'vc-blame-warm) ((< days 365) 'vc-blame-cool)
          (t 'vc-blame-cold))))

(defun vc-blame-heading (chunk now)
  "CHUNK's heading line, read at NOW (seconds): the heat bar, short id,
author, age and summary, on the heading's background."
  (let* ((id (plist-get chunk :id))
         (time (plist-get chunk :time))
         (heat (if id (vc-blame-heat time now) 'vc-blame-hot))
         (line (concat (propertize "▎" 'face heat) " "
                       (if id (propertize (vc-change-short id) 'face 'vc-blame-id)
                         (propertize "not committed yet" 'face 'warning))
                       (if id
                           (concat "  " (propertize (romacs-truncate (or (plist-get chunk :author) "") vc-blame-author-width ?\s)
                                                    'face 'vc-blame-author)
                                   " " (propertize (string-pad (vc-change-age time now) 4 nil t) 'face heat)
                                   "  " (propertize (or (plist-get chunk :summary) "") 'face 'vc-blame-summary))
                         "")
                       "\n")))
    ;; Whatever the heading leaves unspecified comes from `default', never
    ;; from the buffer text the heading shows over.
    (add-face-text-property 0 (length line) 'vc-blame-heading t line)
    (add-face-text-property 0 (length line) 'default t line)
    line))

;;;; Stretches as they come

(defun vc-blame--line-starts ()
  "A vector of each line's start in the buffer, then its end."
  (save-excursion
    (save-restriction
      (widen)
      (goto-char (point-min))
      (let ((starts (list (point))))
        (while (and (zerop (forward-line 1)) (not (eobp)))
          (push (point) starts))
        (vconcat (nreverse (cons (point-max) starts)))))))

(defun vc-blame--neighbour (position id edge at)
  "The stretch's overlay over POSITION, of commit ID, whose EDGE is AT, or nil."
  (and (<= (point-min) position) (< position (point-max))
       (seq-find (lambda (overlay)
                   (and (overlay-get overlay 'vc-blame) (= (funcall edge overlay) at)
                        (equal (plist-get (car (overlay-get overlay 'vc-blame)) :id) id)))
                 (overlays-at position))))

(defun vc-blame--place (chunk start end now)
  "Show CHUNK over START..END, read at NOW: one heading over it and the
stretches of the same commit just before and after it."
  (let* ((id (plist-get chunk :id))
         (before (vc-blame--neighbour (1- start) id #'overlay-end start))
         (after (vc-blame--neighbour end id #'overlay-start end)))
    (cond (before
           (overlay-put before 'vc-blame (cons chunk (overlay-get before 'vc-blame)))
           (move-overlay before (overlay-start before) (if after (overlay-end after) end))
           (when after
             (overlay-put before 'vc-blame (append (overlay-get before 'vc-blame) (overlay-get after 'vc-blame)))
             (delete-overlay after)))
          (after
           (overlay-put after 'vc-blame (cons chunk (overlay-get after 'vc-blame)))
           (move-overlay after start (overlay-end after)))
          (t (let ((overlay (make-overlay start end nil t nil)))
               (overlay-put overlay 'vc-blame (list chunk))
               (overlay-put overlay 'before-string
                            (with-memoization (gethash id vc-blame--headings) (vc-blame-heading chunk now)))
               (push overlay vc-blame--overlays))))))

(defun vc-blame--came (chunks)
  "CHUNKS of the blame came: show each over its lines."
  (let ((starts vc-blame--starts) (now (float-time)) (last (1- (length vc-blame--starts))))
    (unless (cadr vc-blame--times) (setcar (cdr vc-blame--times) (float-time)))
    (dolist (chunk chunks)
      (let ((from (1- (plist-get chunk :line))))
        (when (< from last)
          (vc-blame--place chunk (aref starts from) (aref starts (min last (+ from (plist-get chunk :count)))) now))))))

(defun vc-blame--stripe ()
  "Lay every other stretch, in the buffer's order, on its background."
  (let ((odd nil)
        (starts (sort (delq nil (mapcar (lambda (o) (and (overlay-buffer o) (cons (overlay-start o) o)))
                                        vc-blame--overlays))
                      #'car-less-than-car)))
    (setq vc-blame--overlays (mapcar #'cdr starts))
    (dolist (overlay vc-blame--overlays)
      (when odd (overlay-put overlay 'face 'vc-blame-stripe))
      (setq odd (not odd)))))

(defun vc-blame--ended (error)
  "The blame ended, all its stretches shown, or failed with ERROR."
  (setq vc-blame--state (or error 'done) vc-blame--stop nil)
  (setcar (cddr vc-blame--times) (float-time))
  (vc-blame--stripe)
  (when error (message "Blame: %s" error))
  (force-mode-line-update))

(defun vc-blame--current (function)
  "FUNCTION, called in this buffer with what comes, while this blame is
the one under way."
  (let ((buffer (current-buffer)) (generation vc-blame--generation))
    (lambda (&rest args)
      (when (buffer-live-p buffer)
        (with-current-buffer buffer
          (when (eq generation vc-blame--generation) (apply function args)))))))

;;;; Turning it on and off

(defun vc-blame--find-file ()
  "Set what this buffer's file is to the blame: its root, backend and path."
  (let* ((file (or buffer-file-name (user-error "This buffer visits no file")))
         (backend (or (vc-responsible-backend file t) (user-error "%s is under no version control" file)))
         (root (file-name-as-directory (expand-file-name (vc-call-backend backend 'root file)))))
    (unless (vc-find-backend-function backend 'blame)
      (user-error "%s blames no files: use `vc-annotate'" backend))
    (setq vc-blame--root root vc-blame--backend backend
          vc-blame--file (file-relative-name (file-truename file) (file-truename root)))))

(defun vc-blame--start ()
  "Begin blaming the buffer: its file as on disk, or its whole text when
modified or its file changed on disk since visited, or the file at the
buffer's revision."
  (setq vc-blame--generation (list 'blame) vc-blame--state nil vc-blame--starts (vc-blame--line-starts)
        vc-blame--times (list (float-time) nil nil) vc-blame--headings (make-hash-table :test #'equal))
  (setq vc-blame--stop
        (apply #'vc-call-backend vc-blame--backend 'blame vc-blame--root vc-blame--file
               (vc-blame--current #'vc-blame--came) (vc-blame--current #'vc-blame--ended)
               (cond (vc-blame--revision (list :revision vc-blame--revision))
                     ((or (buffer-modified-p) (not (verify-visited-file-modtime)))
                      (list :contents (current-buffer)))))))

(defun vc-blame--on ()
  "Show the buffer's blame, the buffer read-only meanwhile."
  (condition-case err
      (progn
        (unless vc-blame--file (vc-blame--find-file))
        (setq vc-blame--kept (list buffer-read-only header-line-format)
              buffer-read-only t
              header-line-format '(:eval (vc-blame--header)))
        (add-hook 'kill-buffer-hook #'vc-blame--stop-blame nil t)
        (add-hook 'change-major-mode-hook #'vc-blame--off nil t)
        (add-hook 'before-revert-hook #'vc-blame--off nil t)
        (add-hook 'before-change-functions #'vc-blame--changed nil t)
        (add-hook 'read-only-mode-hook #'vc-blame--writable nil t)
        (vc-blame--start))
    (t (vc-blame--off)
       (signal (car err) (cdr err)))))

(defun vc-blame--changed (&rest _)
  "The buffer's text is about to change: the blame no longer fits it."
  (vc-blame--off))

(defun vc-blame--writable ()
  "The buffer was made writable: show the blame no more, the buffer left
writable."
  (unless buffer-read-only
    (vc-blame--off)
    (setq buffer-read-only nil)))

(defun vc-blame--stop-blame ()
  "Stop the backend's blame under way, what it says after dropped."
  (setq vc-blame--generation nil)
  (vc-change-cancel (prog1 vc-blame--reading (setq vc-blame--reading nil)))
  (vc-change-cancel (prog1 vc-blame--stop (setq vc-blame--stop nil))))

(defun vc-blame--off ()
  "Show the blame no more: the buffer as it was before."
  (vc-blame--stop-blame)
  (mapc #'delete-overlay vc-blame--overlays)
  (setq vc-blame--overlays nil vc-blame--starts nil)
  (when vc-blame--kept
    (pcase-let ((`(,read-only ,header) vc-blame--kept))
      (setq buffer-read-only read-only header-line-format header vc-blame--kept nil)))
  (remove-hook 'kill-buffer-hook #'vc-blame--stop-blame t)
  (remove-hook 'change-major-mode-hook #'vc-blame--off t)
  (remove-hook 'before-revert-hook #'vc-blame--off t)
  (remove-hook 'before-change-functions #'vc-blame--changed t)
  (remove-hook 'read-only-mode-hook #'vc-blame--writable t)
  (unless vc-blame--own (setq vc-blame--file nil vc-blame--root nil vc-blame--backend nil))
  (setq vc-blame-mode nil))

;;;; What is at point

(defun vc-blame--overlay ()
  "The overlay of the stretch point is in, or a `user-error'."
  (let ((at (if (and (eobp) (> (point) (point-min)) (bolp)) (1- (point)) (point))))
    (or (seq-find (lambda (overlay) (overlay-get overlay 'vc-blame)) (overlays-at at))
        (user-error (if vc-blame--state "No commit on this line" "This line is not blamed yet")))))

(defun vc-blame--chunk ()
  "The chunk of point's line, or a `user-error'."
  (let ((chunks (overlay-get (vc-blame--overlay) 'vc-blame))
        (line (line-number-at-pos nil t)))
    (or (seq-find (lambda (chunk) (<= (plist-get chunk :line) line (+ (plist-get chunk :line) (plist-get chunk :count) -1)))
                  chunks)
        (car chunks))))

(defun vc-blame--committed (chunk)
  "CHUNK's commit id, or a `user-error' for lines not committed yet."
  (or (plist-get chunk :id) (user-error "This line is not committed yet")))

;;;; Commands

(defun vc-blame-show-commit ()
  "Show the change of the commit that gave point's line; for a line not
committed yet, the working tree's change."
  (interactive nil vc-blame-mode)
  (let ((chunk (vc-blame--chunk)) (root vc-blame--root))
    (if-let* ((id (plist-get chunk :id)))
        (let ((default-directory root))
          (vc-change-show-revision id (format "%s %s" (vc-change-short id) (plist-get chunk :summary))))
      (vc-change-show root (vc-call-backend vc-blame--backend 'change-head-revision) :worktree))))

(defun vc-blame-before ()
  "Blame point's line as it was before the commit that gave it: the file
at that commit's parent, in a buffer of its own, on that line or near."
  (interactive nil vc-blame-mode)
  (let* ((chunk (vc-blame--chunk))
         (offset (- (line-number-at-pos nil t) (plist-get chunk :line))))
    (if (plist-get chunk :id)
        (vc-blame--read-before (or (plist-get chunk :previous)
                                   (user-error "%s begins at %s" (plist-get chunk :file)
                                               (vc-change-short (plist-get chunk :id))))
                               (plist-get chunk :previous-file) (+ (plist-get chunk :orig-line) offset))
      (vc-blame--read-before (vc-call-backend vc-blame--backend 'change-head-revision)
                             vc-blame--file (line-number-at-pos nil t)))))

(defun vc-blame--read-before (revision file line)
  "Read FILE at REVISION to blame it on LINE, as part of this buffer's
blame: quitting it stops the read, and what comes after is dropped."
  (vc-change-cancel vc-blame--reading)
  (let ((came (vc-blame--revision-came vc-blame--root revision file line)))
    (setq vc-blame--reading
          (vc-call-backend vc-blame--backend 'change-file-content vc-blame--root revision file
                           (vc-blame--current (lambda (buffer error)
                                                (setq vc-blame--reading nil)
                                                (funcall came buffer error)))))))

(defun vc-blame-next ()
  "Move to the start of the next stretch from one commit."
  (interactive nil vc-blame-mode)
  (let ((pos (point)) (found nil))
    (while (and (not found) (< pos (point-max)))
      (setq pos (next-single-char-property-change pos 'vc-blame))
      (when (and (< pos (point-max)) (get-char-property pos 'vc-blame)) (setq found pos)))
    (goto-char (or found (user-error "No stretch after this one")))))

(defun vc-blame-previous ()
  "Move to the start of the stretch before the one point is in."
  (interactive nil vc-blame-mode)
  (let* ((here (seq-find (lambda (overlay) (overlay-get overlay 'vc-blame)) (overlays-at (point))))
         (pos (if here (overlay-start here) (point)))
         (found nil))
    (while (and (not found) (> pos (point-min)))
      (setq pos (previous-single-char-property-change pos 'vc-blame))
      (when (get-char-property pos 'vc-blame) (setq found pos)))
    (goto-char (or found (user-error "No stretch before this one")))))

(defun vc-blame-copy-id ()
  "Copy the full id of the commit that gave point's line."
  (interactive nil vc-blame-mode)
  (let ((id (vc-blame--committed (vc-blame--chunk))))
    (kill-new id)
    (message "Copied %s" id)))

(defun vc-blame-quit ()
  "Show the blame no more; a buffer made for a revision's blame goes."
  (interactive nil vc-blame-mode)
  (if vc-blame--own (kill-buffer) (vc-blame-mode -1)))

;;;; The mode

(defconst vc-blame--hints
  '((vc-blame-show-commit . "commit") (vc-blame-before . "before it") (vc-blame-next . "next")
    (vc-blame-previous . "previous") (vc-blame-copy-id . "copy id") (vc-blame-quit . "quit"))
  "The commands the header hints at.")

(defun vc-blame--header ()
  "The header line: what is blamed, how it goes, and the keys."
  (let ((title (concat " " (propertize (concat (string-replace "%" "%%" (or vc-blame--file ""))
                                               (if vc-blame--revision (concat " @ " (vc-change-short vc-blame--revision)) ""))
                                       'face 'vc-change-title)
                       (cond ((null vc-blame--state) (propertize "  blaming..." 'face 'shadow))
                             ((stringp vc-blame--state) (propertize "  failed" 'face 'error))
                             (t ""))
                       "   ")))
    (romacs-key-hints-after title vc-blame--hints 'shadow)))

(defvar-keymap vc-blame-mode-map
  :doc "Keys of a buffer showing its blame."
  "RET" #'vc-blame-show-commit
  "b" #'vc-blame-before
  "n" #'vc-blame-next
  "p" #'vc-blame-previous
  "w" #'vc-blame-copy-id
  "q" #'vc-blame-quit)

(define-minor-mode vc-blame-mode
  "Show who last changed each line of the buffer's file: a heading over
each stretch of lines from one commit.  The buffer is read-only while
it shows.
\\{vc-blame-mode-map}"
  :lighter " Blame"
  (if vc-blame-mode (vc-blame--on) (vc-blame--off)))

;;;; Entry points

(defun vc-blame--revision-buffer (root revision file text line)
  "A buffer of FILE of ROOT at REVISION, TEXT, blamed, on LINE."
  (let ((buffer (generate-new-buffer (format "%s @ %s" (file-name-nondirectory file) (vc-change-short revision)))))
    (with-current-buffer buffer
      (insert text)
      (let ((buffer-file-name (expand-file-name file root))) (set-auto-mode))
      (set-buffer-modified-p nil)
      (setq default-directory (file-name-directory (expand-file-name file root))
            vc-blame--root root vc-blame--backend (vc-responsible-backend root) vc-blame--file file
            vc-blame--revision revision vc-blame--own t)
      (vc-blame-mode 1)
      (goto-char (point-min))
      (forward-line (max 0 (1- line))))
    buffer))

(defun vc-blame--revision-came (root revision file line)
  "A callback of the backend's `change-file-content' of (BUFFER ERROR):
FILE of ROOT at REVISION, BUFFER's text, shown blamed on LINE."
  (lambda (buffer error)
    (if error (message "Blame: %s" error)
      (pop-to-buffer (vc-blame--revision-buffer root revision file (with-current-buffer buffer (buffer-string)) line)))))

(defun vc-blame-revision (root revision file &optional line)
  "Show FILE of ROOT, relative to it, as at REVISION, blamed, point on LINE.
The file's text is read without waiting; its buffer shows once it came."
  (vc-call-backend (vc-responsible-backend root) 'change-file-content root revision file
                   (vc-blame--revision-came root revision file (or line 1))))

;;;###autoload
(defun vc-blame ()
  "Show who last changed each line of this buffer's file, in the buffer
\(`vc-blame-mode'); turn it off when it shows.  Where the file's backend
blames no files, annotate it (`vc-annotate')."
  (interactive)
  (let ((backend (and buffer-file-name (vc-responsible-backend buffer-file-name t))))
    (cond (vc-blame-mode (vc-blame-quit))
          ((and backend (vc-find-backend-function backend 'blame)) (vc-blame-mode 1))
          (t (call-interactively #'vc-annotate)))))

(provide 'vc-blame)
;;; vc-blame.el ends here
