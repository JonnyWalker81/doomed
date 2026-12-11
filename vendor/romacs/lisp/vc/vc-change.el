;;; vc-change.el --- What changed between two states of a repository  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; A change is a worktree ROOT and two endpoints, BASE and TARGET, each a
;; revision, `:index' (the staging area) or `:worktree' (the files on
;; disk); a BASE of nil is the empty tree.  `vc-change-show' shows one:
;; a header of what is compared and the totals, then a folded section per
;; file.  Unfolding a file fetches its patch, its hunks sections under
;; it; unfolding them all fetches every patch in one go.
;;
;; The backend does the work, without waiting for it, through
;; `vc-call-backend': `change-files', `change-patch', `change-patches',
;; `change-resolve', `change-parent', `change-merge-base',
;; `change-file-content' and `change-head-revision', under each
;; backend's ";;; Changes" heading.  Each call returns a function that
;; stops it; its result comes to a callback, dropped when the view was
;; refreshed since.
;;
;; Patch lines get their faces, and the hunks their word refinement, as
;; they show, so a large change costs what its window shows.
;;
;; `vc-change-files-mode' is what every buffer of file sections shares:
;; `vc-change-insert-files' lays out a change's files in it, each file's
;; entry naming its change, so one buffer may hold files of several, as
;; a status buffer does.  Hunks and the region's lines in them become
;; patches `vc-change-apply-hunk' applies.
;;
;; A change view's reviewed marks are kept in the file the backend's
;; `change-state-file' names for the repository (vc-change-marks.el),
;; read as the files come, written as a mark changes; a backend naming
;; none keeps them in the view.

;;; Code:

(require 'cl-lib)
(require 'vc)
(require 'diff-mode)
(require 'romacs-sections)
(require 'romacs-ui-faces)
(require 'romacs-icons)
(require 'romacs-key-hint)
(require 'vc-change-marks)
(require 'vc-change-syntax)
(require 'vc-commit)

(declare-function log-view-current-tag "log-view" (&optional pos))

(defgroup vc-change nil
  "Views of what changed between two states of a repository."
  :group 'vc
  :prefix "vc-change-")

(defcustom vc-change-status-glyphs
  '((added "A" vc-change-added) (modified "M" vc-change-modified)
    (deleted "D" vc-change-removed) (renamed "R" vc-change-moved)
    (copied "C" vc-change-moved) (typechange "T" vc-change-modified)
    (unmerged "U" error) (untracked "?" shadow))
  "Each file status's glyph in a change view: (STATUS GLYPH FACE)."
  :type '(repeat (list symbol string face)))

(defcustom vc-change-bar-glyph "■"
  "The glyph diffstat bars are drawn with."
  :type 'string)

(defcustom vc-change-hunk-indent 4
  "How many columns hunks show indented under their file's line."
  :type 'natnum)

(defcustom vc-change-syntax t
  "Non-nil to color each hunk's code as its file's mode does, as it shows."
  :type 'boolean)

(defcustom vc-change-refine t
  "Non-nil to refine each hunk word by word as it shows (`diff-refine-hunk')."
  :type 'boolean)

(defface vc-change-title '((t :inherit bold))
  "A change view's title.")

(defface vc-change-ref '((t :inherit font-lock-constant-face))
  "A revision's name in a change view's header.")

(defface vc-change-id '((t :inherit romacs-ui-muted))
  "A revision's short object name in a change view.")

(defface vc-change-reviewed '((t :inherit shadow))
  "The line of a file marked reviewed.")

(defface vc-change-added '((t :inherit success :weight normal))
  "Added: a status glyph, a count, a bar's part.")

(defface vc-change-removed '((t :inherit error :weight normal))
  "Removed: a status glyph, a count, a bar's part.")

(defface vc-change-modified '((t :inherit warning :weight normal))
  "A modified file's status glyph.")

(defface vc-change-moved '((t :inherit font-lock-keyword-face))
  "A renamed or copied file's status glyph.")

(defface vc-change-hunk-heading '((t :inherit diff-hunk-header :extend t))
  "A hunk's @@ line, across the window.")

(defface vc-change-hunk-context '((t :inherit (font-lock-function-name-face vc-change-hunk-heading)))
  "The function or section a hunk's @@ line names.")

(cl-defstruct (vc-change (:constructor vc-change--make) (:copier nil))
  "What a change view compares: BASE with TARGET in ROOT, through BACKEND."
  root backend base target title)

(defvar-local vc-change--change nil "This view's change.")
(defvar-local vc-change--files nil "This view's files: the backend's plists.")
(defvar-local vc-change--commit nil "Commit-info plist when viewing a single commit, or nil.")
(defvar-local vc-change--message-hidden nil "Non-nil when the commit message body is collapsed.")
(defvar-local vc-change--ids nil "Revision names to their full object names.")
(defvar-local vc-change--error nil "Why the files could not be listed, or nil.")
(defvar vc-change--generations 0
  "The last generation a change view took; no two refreshes share one.")
(defvar-local vc-change--generation 0 "This refresh's generation; others' results are dropped.")
(defvar-local vc-change--pending 0 "Backend calls of this generation not answered yet.")
(defvar-local vc-change--stops nil "Functions stopping the backend calls under way.")
(defvar-local vc-change--reviewed nil "Files marked reviewed: `vc-change--review-key' keys to t.")
(defvar-local vc-change-progress-name nil
  "Nil, or the name of the review list's row this view shows the change
of: its files are recorded under it, for the row to count them.")
(defvar-local vc-change-extra-hints nil
  "More commands for the view's header line, as `romacs-key-hints' takes them.
They lead the line: the view's own hints drop first in a narrow window.")
(defvar-local vc-change--refined nil "Hunks refined, or `queued' for refining.")
(defvar-local vc-change--refine-timer nil "The idle timer refining the queued hunks.")
(defvar-local vc-change--refine-queue nil
  "Hunks waiting to be refined, and slices of their code to color, oldest last.")
(defvar-local vc-change-patch-functions nil
  "Functions called with a file section once its patch is its body.")
(defvar-local vc-change--writing nil
  "Non-nil while a write to the repository runs from this buffer: t, then
`done' once it ended and the refresh it asked for is under way.")
(defvar-local vc-change--write-calls 0
  "The backend calls of the write under way not answered yet
\(`vc-change-write-callback').")
(defvar-local vc-change-unfold-limit nil
  "Nil, or a number: as the files come, unfold them all when at most that
many, as a commit message's staged change does.")
(defvar-local vc-change--keep nil
  "(OPEN . AT) to restore when the files come: the files unfolded and
the one at point.")

;;;; Backend calls

(defun vc-change-cancel (handle)
  "Stop HANDLE, a backend call's stopper; a call already over is left alone."
  (when (functionp handle) (funcall handle)))

(defun vc-change-call (change fn args callback)
  "Call backend FN on CHANGE's root and ARGS, then CALLBACK with its result.
CALLBACK runs in this buffer, unless it died or was refreshed since."
  (let ((buffer (current-buffer))
        (generation vc-change--generation))
    (cl-incf vc-change--pending)
    (push (condition-case failure
              (apply #'vc-call-backend (vc-change-backend change) fn
                     (vc-change-root change)
                     (append args
                             (list (lambda (&rest result)
                                     (when (buffer-live-p buffer)
                                       (with-current-buffer buffer
                                         (when (= generation vc-change--generation)
                                           (cl-decf vc-change--pending)
                                           (apply callback result))))))))
            ;; A call that never started leaves nothing to wait for.
            (t (cl-decf vc-change--pending)
               (signal (car failure) (cdr failure))))
          vc-change--stops)))

(defun vc-change-stop ()
  "Stop this view's backend calls and drop the results still to come."
  (let ((stops vc-change--stops))
    ;; A new generation first: a call stopped answers at once, from inside
    ;; its stopper, and that answer is dropped too.
    (setq vc-change--stops nil vc-change--pending 0
          vc-change--generation (cl-incf vc-change--generations))
    (mapc #'vc-change-cancel stops)))

(defun vc-change--resolved (endpoint)
  "ENDPOINT as this refresh resolved it: a revision by its object name."
  (if (stringp endpoint) (or (cdr (assoc endpoint vc-change--ids)) endpoint) endpoint))

(defun vc-change--ends ()
  "This refresh's base and target, resolved, as a list."
  (list (vc-change--resolved (vc-change-base vc-change--change))
        (vc-change--resolved (vc-change-target vc-change--change))))

(defun vc-change--change-ends (change)
  "CHANGE's base and target, as a list."
  (list (vc-change-base change) (vc-change-target change)))

(defun vc-change--resolved-change ()
  "This view's change, its endpoints as this refresh resolved them."
  (pcase-let ((`(,base ,target) (vc-change--ends))
              (change vc-change--change))
    (vc-change--make :root (vc-change-root change) :backend (vc-change-backend change)
                     :base base :target target :title (vc-change-title change))))

(defun vc-change--entry-change (entry)
  "The change ENTRY, a file section's data, is of, its endpoints resolved."
  (plist-get entry :change))

(defun vc-change-file-section (&optional section)
  "SECTION (default the one at point), or the file section holding it, or nil."
  (let ((s (or section (romacs-sections-at))))
    (while (and s (not (plist-get (romacs-section-data s) :file)))
      (setq s (romacs-section-parent s)))
    s))

(defun vc-change-busy-p (&optional buffer)
  "Whether the change view BUFFER (default this one) waits for its backend."
  (with-current-buffer (or buffer (current-buffer)) (> vc-change--pending 0)))

;;;; Layout

(defun vc-change-short (id)
  "ID, a full object name, shortened for showing."
  (if (> (length id) 12) (substring id 0 7) id))

(defun vc-change-age (time now)
  "How long before NOW (seconds) TIME is, compactly: 5m, 3h, 2d, 6w, 4mo, 2y."
  (if (not (numberp time)) ""
    (let ((s (max 0 (- now time))))
      (cond ((< s 60) "now")
            ((< s 3600) (format "%dm" (/ s 60)))
            ((< s 86400) (format "%dh" (/ s 3600)))
            ((< s (* 14 86400)) (format "%dd" (/ s 86400)))
            ((< s (* 60 86400)) (format "%dw" (/ s (* 7 86400))))
            ((< s (* 365 86400)) (format "%dmo" (/ s (* 30 86400))))
            (t (format "%dy" (/ s (* 365 86400))))))))

(defun vc-change--endpoint-label (endpoint id)
  "ENDPOINT as the header shows it, ID its full object name if known."
  (pcase endpoint
    ('nil "empty tree")
    (:index "index")
    (:worktree "working tree")
    (_ (let ((short (and id (propertize (vc-change-short id) 'face 'vc-change-id))))
         (cond ((null id) (propertize endpoint 'face 'vc-change-ref))
               ((string-prefix-p endpoint id) short)
               (t (concat (propertize endpoint 'face 'vc-change-ref) " " short)))))))

(defun vc-change--bar (added deleted width)
  "A bar of WIDTH glyphs, as much added as ADDED is of ADDED and DELETED."
  (let* ((total (+ added deleted))
         (plus (if (zerop total) 0 (round (* width (/ added (float total)))))))
    (concat (propertize (apply #'concat (make-list plus vc-change-bar-glyph)) 'face 'vc-change-added)
            (propertize (apply #'concat (make-list (- width plus) vc-change-bar-glyph)) 'face 'vc-change-removed))))

(defun vc-change--counts (added deleted)
  "ADDED and DELETED as `+N −M' in diff faces."
  (concat (propertize (format "+%d" added) 'face 'vc-change-added) " "
          (propertize (format "−%d" deleted) 'face 'vc-change-removed)))

(defun vc-change--totals (files)
  "The added and deleted lines of FILES, as (ADDED . DELETED)."
  (cons (apply #'+ (mapcar (lambda (f) (or (plist-get f :added) 0)) files))
        (apply #'+ (mapcar (lambda (f) (or (plist-get f :deleted) 0)) files))))

(defun vc-change--review-key (entry)
  "The key ENTRY's reviewed mark is kept under: its file and its new content,
by object name or, for a file on disk, by fingerprint; a deletion by the
object name of the content it deletes."
  (cons (plist-get entry :file)
        (if (and (eq (plist-get entry :status) 'deleted) (plist-get entry :old-oid))
            (list 'deleted (plist-get entry :old-oid))
          (or (plist-get entry :new-oid) (plist-get entry :fingerprint)))))

(defun vc-change--reviewed-p (entry)
  "Whether ENTRY is marked reviewed."
  (and vc-change--reviewed (gethash (vc-change--review-key entry) vc-change--reviewed)))

(defun vc-change--header ()
  "This view's header: what is compared, then the totals, then a blank line."
  (let* ((change vc-change--change)
         (files vc-change--files)
         (totals (vc-change--totals files))
         (reviewed (seq-count #'vc-change--reviewed-p files)))
    (concat
     (when-let* ((title (vc-change-title change))) (concat (propertize title 'face 'vc-change-title) "\n"))
     (or (romacs-icon 'branch 'shadow) "") " "
     (vc-change--endpoint-label (vc-change-base change) (cdr (assoc (vc-change-base change) vc-change--ids)))
     (propertize " → " 'face 'shadow)
     (vc-change--endpoint-label (vc-change-target change) (cdr (assoc (vc-change-target change) vc-change--ids)))
     "\n"
     (when vc-change--commit
       (vc-commit-format-change-header vc-change--commit (float-time) nil vc-change--message-hidden))
     (cond (vc-change--error (propertize vc-change--error 'face 'error))
           ((and (null files) (vc-change-busy-p)) (propertize "Listing the files..." 'face 'shadow))
           ((null files) (propertize "No change" 'face 'shadow))
           (t (concat (format "%d %s  " (length files) (if (cdr files) "files" "file"))
                      (vc-change--counts (car totals) (cdr totals)) "  "
                      (vc-change--bar (car totals) (cdr totals) 20) "  "
                      (or (romacs-icon 'check 'shadow) "") (propertize (format " %d/%d" reviewed (length files)) 'face 'shadow))))
     "\n\n")))

(defun vc-change--path (entry)
  "ENTRY's path as its line shows it, its old one first when it moved."
  (if-let* ((old (plist-get entry :old)))
      (concat (propertize old 'face 'shadow) (propertize " → " 'face 'shadow) (plist-get entry :file))
    (plist-get entry :file)))

(defun vc-change--file-stats (entry largest)
  "ENTRY's counts and a bar scaled against at least 10 lines or LARGEST."
  (let ((added (plist-get entry :added)) (deleted (plist-get entry :deleted)))
    (cond ((plist-get entry :binary) (propertize "binary" 'face 'shadow))
          (added (let* ((total (+ added deleted))
                        (scale (max 10 largest))
                        (len (if (zerop total) 0
                               (max 1 (round (* 10 (/ total (float scale))))))))
                   (concat (vc-change--counts added deleted) " "
                           (vc-change--bar added deleted len)))))))

(defun vc-change--file-heading (entry width largest)
  "ENTRY's heading line: mark, icon, status, path padded to WIDTH, then its
counts and bar (`vc-change--file-stats'); dimmed when marked reviewed."
  (let* ((status (assq (plist-get entry :status) vc-change-status-glyphs))
         (reviewed (vc-change--reviewed-p entry))
         (file (plist-get entry :file))
         (icon (and (romacs-icons-p 'vc)
                    (if (string-suffix-p "/" file) (romacs-icons-for-directory file) (romacs-icons-for-file file))))
         (path (vc-change--path entry))
         (line (concat (if reviewed (or (romacs-icon 'check) "+") " ") " "
                       (and icon (concat icon " "))
                       (propertize (or (nth 1 status) " ") 'face (nth 2 status)) " "
                       path (make-string (max 1 (- width (string-width path))) ?\s)
                       (vc-change--file-stats entry largest))))
    (when reviewed (add-face-text-property 0 (length line) 'vc-change-reviewed t line))
    line))

(defun vc-change--width (files)
  "The column FILES' counts align to: past the longest path, within reason."
  (min 72 (+ 2 (apply #'max 0 (mapcar (lambda (f) (string-width (vc-change--path f))) files)))))

(defun vc-change--largest (files)
  "The most lines any of FILES changed."
  (apply #'max 1 (mapcar (lambda (f) (+ (or (plist-get f :added) 0) (or (plist-get f :deleted) 0))) files)))

(defun vc-change--replace-header ()
  "Draw the header again, above the file sections."
  (let ((inhibit-read-only t)
        (end (if-let* ((first (car (romacs-sections-roots)))) (marker-position (romacs-section-start first)) (point-max))))
    (save-excursion
      (goto-char (point-min))
      (insert (vc-change--header))
      (delete-region (point) (+ (point) (- end (point-min)))))))

(defun vc-change-insert-files (change files &optional largest)
  "Insert at point a folded section per entry of FILES, CHANGE's files with
its endpoints resolved; each section's patch is fetched as it unfolds.
With LARGEST, scale diffstat bars against it across sections.
Return the sections."
  (let ((width (vc-change--width files))
        (largest (or largest (vc-change--largest files))))
    (mapcar (lambda (entry)
              (let ((entry (append entry (list :change change))))
                (romacs-sections-insert (vc-change--file-heading entry width largest)
                                        :data entry :fill #'vc-change--fetch-patch)))
            files)))

(defun vc-change--render ()
  "Lay the view out again: the header and a folded section per file."
  (let ((inhibit-read-only t))
    (erase-buffer)
    (romacs-sections-reset)
    (insert (vc-change--header))
    (when vc-change--files
      (vc-change-insert-files (vc-change--resolved-change) vc-change--files))
    (goto-char (point-min))))

;;;; Patches

(defun vc-change--hunk-data (header)
  "HEADER, a hunk's @@ line, as (:hunk t :old LINE :new LINE)."
  (if (string-match "\\`@@ -\\([0-9]+\\)\\(?:,[0-9]+\\)? \\+\\([0-9]+\\)" header)
      (list :hunk t :old (string-to-number (match-string 1 header)) :new (string-to-number (match-string 2 header)))
    (list :hunk t :old 1 :new 1)))

(defun vc-change--hunks (start end)
  "The hunks of the patch between START and END in this buffer:
each (HEADER BODY-START . BODY-END), HEADER its @@ line."
  (save-excursion
    (goto-char start)
    (let ((hunks nil))
      (while (re-search-forward "^@@ .*$" end t)
        (let ((header (match-string-no-properties 0))
              (body (min end (1+ (match-end 0)))))
          (when hunks (setcdr (cdar hunks) (match-beginning 0)))
          (push (cons header (cons body end)) hunks)))
      (nreverse hunks))))

(defun vc-change--patch-notes (start end)
  "The lines of a patch with no hunk between START and END, as a binary
file's or a mode change's, its diff, index and file name lines left out."
  (save-excursion
    (goto-char start)
    (let ((notes nil))
      (while (< (point) end)
        (unless (looking-at-p "\\(?:diff\\|index\\|---\\|\\+\\+\\+\\) ")
          (push (buffer-substring-no-properties (point) (min end (line-end-position))) notes))
        (forward-line 1))
      (nreverse notes))))

(defun vc-change--hunk-heading (header)
  "HEADER, a hunk's @@ line, in its faces: the function it names apart."
  (let ((heading (propertize header 'face 'vc-change-hunk-heading)))
    (when (string-match "\\`@@ [^@]* @@ ?" heading)
      (put-text-property (match-end 0) (length heading) 'face 'vc-change-hunk-context heading))
    heading))

(defun vc-change--indent (start end)
  "Show the text between START and END indented under its file's line: a
prefix that is display only, so the text and its patch stay exact."
  (let ((prefix (make-string vc-change-hunk-indent ?\s)))
    (add-text-properties start end (list 'line-prefix prefix 'wrap-prefix prefix))))

(defun vc-change--insert-hunk (out hunk)
  "Insert HUNK, (HEADER BODY-START . BODY-END) of buffer OUT, as a section."
  (let ((start (point)))
    (romacs-sections-insert
     (vc-change--hunk-heading (car hunk))
     :data (vc-change--hunk-data (car hunk))
     :body (lambda ()
             (insert-buffer-substring out (cadr hunk) (cddr hunk))
             (unless (bolp) (insert "\n"))))
    ;; The @@ line's newline too, for its shade to reach across the window.
    (let ((eol (save-excursion (goto-char start) (line-end-position))))
      (put-text-property eol (1+ eol) 'face 'vc-change-hunk-heading))
    (vc-change--indent start (point))))

(defun vc-change--insert-patch (section out start end)
  "Make SECTION's body the patch between START and END of buffer OUT, and a
blank line after it, which folds with it, outside every hunk."
  (let* ((hunks (with-current-buffer out (vc-change--hunks start end)))
         (notes (unless hunks (with-current-buffer out (vc-change--patch-notes start end)))))
    (romacs-sections-fill
     section
     (lambda ()
       (let ((start (point)))
         (dolist (note notes) (insert (propertize note 'face 'shadow) "\n"))
         (vc-change--indent start (point)))
       (dolist (hunk hunks) (vc-change--insert-hunk out hunk))
       (insert "\n"))))
  (run-hook-with-args 'vc-change-patch-functions section))

(defun vc-change--insert-error (section error)
  "Make SECTION's body ERROR."
  (romacs-sections-fill section (lambda () (insert (propertize error 'face 'error) "\n"))))

(defun vc-change--fetch-patch (section)
  "Fetch the patch of SECTION's file and make it SECTION's body."
  (let* ((entry (romacs-section-data section))
         (change (vc-change--entry-change entry)))
    (vc-change-call change 'change-patch (append (vc-change--change-ends change) (list entry))
                   (lambda (out error)
                     (if error (vc-change--insert-error section error)
                       (let ((start (with-current-buffer out (point-min)))
                             (end (with-current-buffer out (point-max))))
                         (vc-change--insert-patch section out start end)))))))

(defun vc-change--fetch-patches (sections)
  "Fetch every patch of SECTIONS in one backend call per change they are of,
and give each its own.  A file a call has no patch of, as an untracked
one, is fetched alone."
  (pcase-dolist (`(,change . ,sections)
                 (seq-group-by (lambda (s) (vc-change--entry-change (romacs-section-data s))) sections))
    (vc-change-call change 'change-patches (vc-change--change-ends change)
                     (lambda (out spans error)
                       (dolist (section sections)
                         (let ((span (and out (assoc (plist-get (romacs-section-data section) :file) spans))))
                           (cond (span (vc-change--insert-patch section out (cadr span) (cddr span)))
                                 (error (vc-change--insert-error section error))
                                 (t (vc-change--fetch-patch section)))))))))

;;;; Visiting

(defun vc-change--hunk-line (hunk pos)
  "Where POS in HUNK is: (base . LINE) on a removed line, else (target . LINE)."
  (let ((old (plist-get (romacs-section-data hunk) :old))
        (new (plist-get (romacs-section-data hunk) :new)))
    (if (romacs-sections-heading-p hunk pos)
        (cons 'target new)
      (save-excursion
        (let ((line (progn (goto-char pos) (line-beginning-position))))
          (goto-char (romacs-section-body hunk))
          (while (< (point) line)
            (pcase (char-after)
              (?+ (cl-incf new)) (?- (cl-incf old)) (?\\ nil)
              (_ (cl-incf old) (cl-incf new)))
            (forward-line 1))
          (if (eq (char-after) ?-) (cons 'base old) (cons 'target new)))))))

(defun vc-change--goto (buffer line)
  "Show BUFFER at LINE."
  (pop-to-buffer buffer)
  (goto-char (point-min))
  (forward-line (1- line))
  (set-window-point (selected-window) (point)))

(defun vc-change--show-content (out name path line)
  "Show OUT's text in buffer NAME, as file PATH would be, at LINE."
  (let ((buffer (get-buffer-create name)))
    (with-current-buffer buffer
      (let ((inhibit-read-only t))
        (erase-buffer)
        (insert-buffer-substring out))
      (setq default-directory (file-name-directory path))
      (let ((buffer-file-name path)) (set-auto-mode))
      (set-buffer-modified-p nil)
      (setq buffer-read-only t))
    (vc-change--goto buffer line)))

(defun vc-change--visit-revision (change endpoint file line)
  "Show FILE as ENDPOINT of CHANGE, a resolved revision or the index, has it,
at LINE."
  (let* ((root (vc-change-root change))
         (label (if (eq endpoint :index) "index" (vc-change-short endpoint)))
         (name (format "%s.~%s~" file label)))
    ;; Fetched each time: the index changes, and a name may outlive its text.
    (vc-change-call change 'change-file-content (list endpoint file)
                     (lambda (out error)
                       (if error (message "%s" error)
                         (vc-change--show-content out name (expand-file-name file root) line))))))

(defun vc-change--visit (entry side line)
  "Show ENTRY's file on SIDE, `base' or `target', of the change, at LINE."
  (let* ((change (vc-change--entry-change entry))
         (endpoint (if (eq side 'base) (vc-change-base change) (vc-change-target change)))
         (file (if (eq side 'base) (or (plist-get entry :old) (plist-get entry :file)) (plist-get entry :file))))
    (pcase endpoint
      (:worktree (vc-change--goto (find-file-noselect (expand-file-name file (vc-change-root change))) line))
      ('nil (user-error "%s is not in the empty tree" file))
      (_ (vc-change--visit-revision change endpoint file line)))))

;;;; Applying hunks and files

(defun vc-change--patch-header (entry &optional partial)
  "The unified diff header of ENTRY's file: its path on the sides it is on,
the null device on the other; on both with PARTIAL, a patch of part of
a file's lines, which neither creates nor deletes it."
  (let* ((file (plist-get entry :file))
         ;; A path with a space ends at a tab, as diff writes it.
         (tail (if (string-search " " file) "\t" ""))
         (status (and (not partial) (plist-get entry :status))))
    (concat "--- " (if (memq status '(added untracked)) "/dev/null" (concat "a/" file tail)) "\n"
            "+++ " (if (eq status 'deleted) "/dev/null" (concat "b/" file tail)) "\n")))

(defun vc-change--subset-lines (lines from to reverse)
  "LINES, a hunk's body lines, with only the changes of those between indices
FROM and TO: applied forward, or with REVERSE backward, a change left out
that would take a line out keeps it as context, one that would bring a
line in is dropped.  A `\\' line goes with the line before it."
  (let ((index 0) (dropped nil) (out nil))
    (dolist (line lines)
      (let ((char (and (> (length line) 0) (aref line 0))))
        (cond ((eq char ?\\) (unless dropped (push line out)))
              ((or (<= from index to) (not (memq char '(?+ ?-))))
               (setq dropped nil) (push line out))
              ((eq char (if reverse ?- ?+)) (setq dropped t))
              (t (setq dropped nil) (push (concat " " (substring line 1)) out))))
      (cl-incf index))
    (nreverse out)))

(defun vc-change--subset-start (start before after)
  "A hunk side's START line, the side BEFORE lines long then AFTER lines:
an empty side names the line before it, a side with lines its first."
  (cond ((and (> after 0) (= start 0)) 1)
        ((and (= after 0) (> before 0)) (max 0 (1- start)))
        (t start)))

(defun vc-change-hunk-subset (header lines from to reverse)
  "The hunk of HEADER, its @@ line, and LINES, its body lines, cut to the
changes of lines FROM to TO (`vc-change--subset-lines'), its line counts
made the cut's, as text; nil when no change is in it."
  (cl-loop for (line next) on lines for index from 0
           when (and next (string-prefix-p "\\" next) (string-match-p "\\`[-+]" line)
                     (not (<= from index to)))
           do (user-error "Select through the end of the file: its last line's newline changes"))
  (let ((cut (vc-change--subset-lines lines from to reverse)))
    (when (and (seq-some (lambda (l) (string-match-p "\\`[-+]" l)) cut)
               (string-match "\\`@@ -\\([0-9]+\\)\\(?:,\\([0-9]+\\)\\)? \\+\\([0-9]+\\)\\(?:,\\([0-9]+\\)\\)? @@\\(.*\\)" header))
      (let ((old (seq-count (lambda (l) (string-match-p "\\`[- ]" l)) cut))
            (new (seq-count (lambda (l) (string-match-p "\\`[+ ]" l)) cut))
            (count (lambda (n) (if (match-beginning n) (string-to-number (match-string n header)) 1))))
        (concat (format "@@ -%d,%d +%d,%d @@%s\n"
                        (vc-change--subset-start (string-to-number (match-string 1 header)) (funcall count 2) old) old
                        (vc-change--subset-start (string-to-number (match-string 3 header)) (funcall count 4) new) new
                        (match-string 5 header))
                (mapconcat (lambda (l) (concat l "\n")) cut ""))))))

(defun vc-change-section-at-point ()
  "The section an operation at point works on: where the active region
starts, else where point is; nil where there is none."
  (romacs-sections-at (if (use-region-p) (region-beginning) (point))))

(defun vc-change--line-index (hunk pos)
  "The index of the body line of HUNK POS is on, 0 the first."
  (count-lines (romacs-section-body hunk) (save-excursion (goto-char pos) (line-beginning-position))))

(defun vc-change--region-lines (hunk)
  "(FROM . TO), the indices of HUNK's body lines the active region covers,
or nil when the region is not active; a region with none of them is
refused, never widened to the whole hunk."
  (when (use-region-p)
    (let ((beg (max (region-beginning) (romacs-section-body hunk)))
          (end (min (region-end) (romacs-section-end hunk))))
      (if (>= beg end) (user-error "No change in the region")
        (cons (vc-change--line-index hunk beg)
              (vc-change--line-index hunk (if (= end (save-excursion (goto-char end) (line-beginning-position)))
                                              (max beg (1- end))
                                            end)))))))

(defun vc-change--patch-of (entry hunk &optional lines reverse)
  "A new buffer holding the patch of HUNK, a section of ENTRY's in this view;
with LINES, (FROM . TO), only the changes of those body lines, to apply
forward or with REVERSE backward (`vc-change-hunk-subset')."
  (let* ((view (current-buffer))
         (cut (and lines
                   (or (vc-change-hunk-subset
                        (buffer-substring-no-properties (romacs-section-start hunk) (1- (romacs-section-body hunk)))
                        (split-string (buffer-substring-no-properties (romacs-section-body hunk) (romacs-section-end hunk))
                                      "\n" t)
                        (car lines) (cdr lines) reverse)
                       (user-error "No change in the region"))))
         (patch (generate-new-buffer " *vc-change-patch*" t)))
    (with-current-buffer patch
      (insert (vc-change--patch-header entry cut))
      (if cut (insert cut)
        (insert-buffer-substring-no-properties view (romacs-section-start hunk) (romacs-section-end hunk))))
    patch))

(defun vc-change--hunk-new-lines (hunk)
  "The lines HUNK's target side has: its context and added lines."
  (save-excursion
    (goto-char (romacs-section-body hunk))
    (let ((lines nil))
      (while (< (point) (romacs-section-end hunk))
        (when (memq (char-after) '(?\s ?+))
          (push (buffer-substring-no-properties (1+ (point)) (line-end-position)) lines))
        (forward-line 1))
      (nreverse lines))))

(defun vc-change--lines-at-p (path start lines)
  "Whether file PATH's lines from line START on are LINES."
  (or (null lines)
      (and (file-readable-p path)
           (with-temp-buffer
             ;; Decoded as patches are: a CR stays at a CRLF line's end.
             (let ((coding-system-for-read 'utf-8-unix)) (insert-file-contents path))
             (forward-line (1- start))
             (cl-every (lambda (line)
                         (prog1 (and (not (eobp))
                                     (string= line (buffer-substring-no-properties (point) (line-end-position))))
                           (forward-line 1)))
                       lines)))))

(defun vc-change-check-disk (entry &optional hunk)
  "Refuse to change ENTRY's file on disk unless it is as the view listed it
\(when the view took its fingerprint) and, with HUNK, has HUNK's target
lines where HUNK says: elsewhere, the backend may take an identical block
out instead."
  (let* ((root (vc-change-root (vc-change--entry-change entry)))
         (path (expand-file-name (plist-get entry :file) root)))
    (unless (and (or (not (plist-member entry :fingerprint))
                     (equal (plist-get entry :fingerprint) (vc-change--disk-print entry root)))
                 (or (null hunk)
                     (vc-change--lines-at-p path (plist-get (romacs-section-data hunk) :new)
                                            (vc-change--hunk-new-lines hunk))))
      (user-error "%s changed since; refresh the view" (plist-get entry :file)))))

(defun vc-change--current-p (view change)
  "Whether VIEW still shows CHANGE, not made again for another since."
  (and (buffer-live-p view) (eq (buffer-local-value 'vc-change--change view) change)))

(defun vc-change-begin-write ()
  "Refuse while a write from this buffer, or the refresh after it, runs;
else mark one running.  Every write ends in `vc-change-applied'."
  (when vc-change--writing (user-error "Busy with the last change; try again when it shows"))
  (setq vc-change--writing t))

(defun vc-change-write (verb start)
  "Hold this buffer for a write (`vc-change-begin-write') and call START,
a function starting it, which ends it through `vc-change-applied'.
Anything START signals, a quit too, ends the write as a failure VERB
names, so the buffer is never left busy."
  (let ((view (current-buffer)) (change vc-change--change))
    (vc-change-begin-write)
    (condition-case err (funcall start)
      (t (vc-change-applied view change verb (error-message-string err))))))

(defun vc-change-end-write ()
  "The refresh a write asked for came: writes may start again."
  (when (eq vc-change--writing 'done) (setq vc-change--writing nil)))

(defun vc-change-write-callback (view callback)
  "CALLBACK for a backend call of VIEW's write, counted as running until
it is called (`vc-change--write-calls')."
  (with-current-buffer view (cl-incf vc-change--write-calls))
  (lambda (&rest result)
    (when (buffer-live-p view)
      (with-current-buffer view (setq vc-change--write-calls (max 0 (1- vc-change--write-calls)))))
    (apply callback result)))

(defun vc-change-release-write ()
  "A refresh asked for by hand: end a write that holds this buffer with
none of its backend calls running, its git over or never started; one
whose git still runs keeps the buffer."
  (when (and (eq vc-change--writing t) (zerop vc-change--write-calls))
    (setq vc-change--writing 'done)))

(defun vc-change-applied (view change verb error)
  "An operation VERB names, as `reverted', ended with ERROR, or nil: say so,
and refresh VIEW if it still shows CHANGE, its write over once that
refresh comes (`vc-change-end-write')."
  (if error
      (message "%s" (format "Not %s: %s" verb error))
    (message "%s" (capitalize verb)))
  (when (buffer-live-p view)
    (with-current-buffer view
      ;; The write is over: a call it started and never heard from is not its.
      (setq vc-change--write-calls 0)
      (if (not (vc-change--current-p view change))
          (setq vc-change--writing nil)
        (setq vc-change--writing 'done)
        (funcall revert-buffer-function nil t)))))

(defun vc-change--apply (view change entry patch verb keys)
  "Apply PATCH, a buffer, in ENTRY's repository, KEYS the keys of the
backend's `apply-patch' (:reverse, :cached); then `vc-change-applied'."
  (let ((target (vc-change--entry-change entry)))
    (apply #'vc-call-backend (vc-change-backend target) 'apply-patch (vc-change-root target) patch
           (vc-change-write-callback view (lambda (error) (vc-change-applied view change verb error)))
           keys)))

(defun vc-change-apply-file (entry verb &rest keys)
  "Apply ENTRY's whole patch, renames, modes and binary contents included,
with KEYS (`vc-change--apply'), then refresh the view.  The patch is
dropped if the view was made again for another change meanwhile."
  (let ((target (vc-change--entry-change entry))
        (view (current-buffer))
        (change vc-change--change))
    (vc-change-write
     verb
     (lambda ()
       (apply #'vc-call-backend (vc-change-backend target) 'change-patch (vc-change-root target)
              (append (vc-change--change-ends target)
                      (list entry
                            (vc-change-write-callback
                             view
                             (lambda (out error)
                               (let ((error (or error (vc-change--moved-on entry out))))
                                 (if (or error (not (vc-change--current-p view change)))
                                     (vc-change-applied view change verb error)
                                   (condition-case err (vc-change--apply view change entry out verb keys)
                                     (t (vc-change-applied view change verb (error-message-string err))))))))
                            t)))))))

(defun vc-change--oid-like-p (listed seen)
  "Whether SEEN, an object name maybe shortened, names LISTED; a LISTED
of nil is not known, and matches."
  (or (null listed) (string-prefix-p seen listed)))

(defun vc-change--moved-on (entry patch)
  "Why ENTRY's file moved on from what the view listed, PATCH (a buffer)
its patch fetched now, or nil: the file on disk changed, or the patch's
object names are not ENTRY's."
  (or (and (plist-member entry :fingerprint)
           (not (equal (plist-get entry :fingerprint)
                       (vc-change--disk-print entry (vc-change-root (vc-change--entry-change entry)))))
           (format "%s changed on disk since; refresh" (plist-get entry :file)))
      (with-current-buffer patch
        (save-excursion
          (goto-char (point-min))
          (and (re-search-forward "^index \\([0-9a-f]+\\)\\.\\.\\([0-9a-f]+\\)" nil t)
               (not (and (vc-change--oid-like-p (plist-get entry :old-oid) (match-string 1))
                         (vc-change--oid-like-p (plist-get entry :new-oid) (match-string 2))))
               (format "%s changed since it was listed; refresh" (plist-get entry :file)))))))

(defun vc-change-apply-hunk (entry hunk verb &rest keys)
  "Apply HUNK of ENTRY's, or the changes of its lines the region covers,
with KEYS (`vc-change--apply'), then refresh the view."
  (let ((patch (vc-change--patch-of entry hunk (vc-change--region-lines hunk) (plist-get keys :reverse))))
    (deactivate-mark)
    (unwind-protect
        (vc-change-write verb (lambda () (vc-change--apply (current-buffer) vc-change--change entry patch verb keys)))
      (kill-buffer patch))))

(defun vc-change-revert ()
  "Take the hunk at point out of the working tree, the changes of its lines
in the region when it is active, or on a file's line its whole change,
after asking; then refresh the view.  It reverts only a file still as
the view listed it, a hunk only where its lines are."
  (interactive nil vc-change-files-mode)
  (let* ((section (or (vc-change-section-at-point) (user-error "No file here")))
         (hunk (and (vc-change-hunk-p section) section))
         (entry (romacs-section-data (or (vc-change-file-section section) (user-error "No file here")))))
    (when (y-or-n-p (format (if hunk "Revert this hunk of %s in the working tree? "
                              "Revert %s in the working tree? ")
                            (plist-get entry :file)))
      (vc-change-check-disk entry hunk)
      (if hunk (vc-change-apply-hunk entry hunk "reverted" :reverse t)
        (vc-change-apply-file entry "reverted" :reverse t)))))

;;;; Commands

(defun vc-change-visit ()
  "Show the source of the line at point: on a removed line, as the base has
it; else as the target has it, the file itself for the working tree.  On
a file's line, its first line."
  (interactive nil vc-change-files-mode)
  (let* ((section (or (romacs-sections-at) (user-error "No file here")))
         (entry (romacs-section-data (or (vc-change-file-section section) (user-error "No file here"))))
         (deleted (eq (plist-get entry :status) 'deleted)))
    (pcase-let ((`(,side . ,line) (if (vc-change-hunk-p section)
                                      (vc-change--hunk-line section (point))
                                    (cons 'target 1))))
      (vc-change--visit entry (if deleted 'base side) line))))

(defun vc-change--entry-at-point ()
  "The file section at point, or a user error."
  (or (vc-change-file-section) (user-error "No file here")))

(defun vc-change--next-unreviewed (from)
  "The first file section after FROM not marked reviewed, wrapping round."
  (let* ((roots (romacs-sections-roots))
         (after (cdr (memq from roots))))
    (seq-find (lambda (s) (not (vc-change--reviewed-p (romacs-section-data s))))
              (append after (seq-take-while (lambda (s) (not (eq s from))) roots)))))

(defun vc-change-next-unreviewed ()
  "Go to the next file not marked reviewed, wrapping round."
  (interactive nil vc-change-mode)
  (let* ((at (and (romacs-sections-at) (vc-change--entry-at-point)))
         (next (if at (vc-change--next-unreviewed at)
                 (seq-find (lambda (s) (not (vc-change--reviewed-p (romacs-section-data s)))) (romacs-sections-roots)))))
    (if next (goto-char (romacs-section-start next)) (message "Every file is reviewed"))))

(defun vc-change-toggle-reviewed ()
  "Mark the file at point reviewed, folding it and going to the next one not
reviewed; on a file marked reviewed, take the mark away."
  (interactive nil vc-change-mode)
  (let* ((section (vc-change--entry-at-point))
         (entry (romacs-section-data section))
         (key (vc-change--review-key entry)))
    (vc-change--mark key (not (gethash key vc-change--reviewed)))
    (romacs-sections-set-heading section (vc-change--file-heading entry (vc-change--width vc-change--files) (vc-change--largest vc-change--files)))
    (vc-change--replace-header)
    (when (gethash key vc-change--reviewed)
      (romacs-sections-collapse section)
      (if-let* ((next (vc-change--next-unreviewed section)))
          (goto-char (romacs-section-start next))
        (goto-char (romacs-section-start section))))))

(defun vc-change--marks-file ()
  "The file this view's repository keeps its reviewed marks in, or nil
when its backend names none."
  (vc-change-marks-file (vc-change-backend vc-change--change) (vc-change-root vc-change--change)))

(defun vc-change--mark (key reviewed)
  "Mark KEY reviewed, or with REVIEWED nil take its mark away: in the
repository's marks file, read anew first, else in this view."
  (if-let* ((file (vc-change--marks-file)))
      (setq vc-change--reviewed
            (plist-get (vc-change-marks-update file (lambda (marks) (vc-change-marks-set marks key reviewed)))
                       :reviewed))
    (if reviewed (puthash key t vc-change--reviewed) (remhash key vc-change--reviewed))))

(defun vc-change--read-marks ()
  "Take this view's reviewed marks from its repository's marks file."
  (when-let* ((file (vc-change--marks-file)))
    (setq vc-change--reviewed (plist-get (vc-change-marks-read file) :reviewed))))

(defun vc-change-target-id ()
  "This view's target as this refresh resolved it: an object name, or the
endpoint itself when it is no revision."
  (vc-change--resolved (vc-change-target vc-change--change)))

(defun vc-change-review-counts ()
  "(REVIEWED . TOTAL): how many of this view's files are marked reviewed."
  (cons (seq-count #'vc-change--reviewed-p vc-change--files) (length vc-change--files)))

(defun vc-change-record-progress ()
  "Record this view's files under `vc-change-progress-name' in the marks
file, for the review list's row to count; a record that holds them
already is left as it is."
  (when-let* ((name vc-change-progress-name)
              ((and vc-change--files (not vc-change--error) (not (vc-change-busy-p))))
              (file (vc-change--marks-file))
              (id (vc-change-target-id))
              ((stringp id))
              (keys (mapcar #'vc-change--review-key vc-change--files)))
    (unless (equal (assoc name (plist-get (vc-change-marks-read file) :changes)) (cons name (cons id keys)))
      (vc-change-marks-update file (lambda (marks) (vc-change-marks-record marks name id keys))))))

(defun vc-change--open-files ()
  "The files whose sections are unfolded."
  (mapcar (lambda (s) (plist-get (romacs-section-data s) :file))
          (seq-remove #'romacs-section-hidden (romacs-sections-roots))))

(defun vc-change--disk-print (entry root)
  "ENTRY's file in ROOT as it is on disk now: its size and time, and
ENTRY's counts."
  (let ((attributes (file-attributes (expand-file-name (plist-get entry :file) root))))
    (list (file-attribute-size attributes) (file-attribute-modification-time attributes)
          (plist-get entry :added) (plist-get entry :deleted))))

(defun vc-change-fingerprint (entry root)
  "ENTRY with a :fingerprint, its file on disk now (`vc-change--disk-print'):
what a revert checks, and a working-tree file's reviewed mark is kept by."
  (append entry (list :fingerprint (vc-change--disk-print entry root))))

(defun vc-change--files-arrived (files error)
  "Show FILES, or ERROR; unfold the files kept open and go back to the one
point was on (`vc-change--keep')."
  (vc-change-end-write)
  (let ((root (vc-change-root vc-change--change)))
    (setq vc-change--files (mapcar (lambda (entry) (vc-change-fingerprint entry root)) files)
          vc-change--error error))
  (when (derived-mode-p 'vc-change-mode)
    (vc-change--read-marks)
    (with-demoted-errors "Recording the change's files: %S" (vc-change-record-progress)))
  (vc-change--render)
  (pcase-let ((`(,open . ,at) vc-change--keep)
              (sections (romacs-sections-roots)))
    (when-let* ((reopen (if (and vc-change-unfold-limit (<= (length sections) vc-change-unfold-limit))
                            sections
                          (seq-filter (lambda (s) (member (plist-get (romacs-section-data s) :file) open)) sections))))
      (romacs-sections-expand-all reopen))
    (when-let* ((back (seq-find (lambda (s) (equal (plist-get (romacs-section-data s) :file) at)) sections)))
      (goto-char (romacs-section-start back)))))

(defun vc-change--list-files ()
  "List the files between this refresh's resolved endpoints."
  (vc-change-call vc-change--change 'change-files (vc-change--ends) #'vc-change--files-arrived))

(defun vc-change--fetch-commit ()
  "Fetch commit metadata and message when viewing a single commit."
  (let* ((change vc-change--change)
         (target (vc-change-target change))
         (backend (vc-change-backend change)))
    (when (and (stringp target) (vc-find-backend-function backend 'commit-info))
      (pcase-let ((`(,resolved-base ,resolved-target) (vc-change--ends)))
        (vc-change-call
         change 'commit-info (list resolved-target)
         (lambda (info error)
           (when (and (not error) info (equal resolved-base (car (plist-get info :parents))))
             (setq vc-change--commit info)
             (vc-change--replace-header))
           (when (derived-mode-p 'vc-change-mode)
             (with-demoted-errors "Recording the change's files: %S" (vc-change-record-progress)))))))))

(defun vc-change-toggle-message ()
  "Toggle showing the commit message body in a single-commit change view."
  (interactive nil vc-change-mode)
  (unless vc-change--commit (user-error "No commit message in this view"))
  (setq vc-change--message-hidden (not vc-change--message-hidden))
  (vc-change--replace-header))

(defun vc-change--resolve (revisions)
  "Name REVISIONS by their object names, then list the files between them:
the whole refresh sees one state of the repository, however its refs move."
  (vc-change-call vc-change--change 'change-resolve (list revisions)
                   (lambda (ids error)
                     (let ((missing (cl-loop for rev in revisions for id in ids unless id return rev)))
                       (setq vc-change--ids (cl-mapcar #'cons revisions ids))
                       (cond (error (vc-change--files-arrived nil error))
                             ((or missing (< (length ids) (length revisions)))
                              (vc-change--files-arrived nil (format "No revision %s" (or missing ""))))
                             (t (vc-change--replace-header)
                                (vc-change--list-files)
                                (vc-change--fetch-commit)))))))

(defun vc-change-refresh ()
  "List the change's files again, keeping the unfolded ones unfolded."
  (interactive nil vc-change-mode)
  ;; Asked for by hand: a write held with nothing of it running ends.
  (when (called-interactively-p 'any) (vc-change-release-write))
  (let* ((change vc-change--change)
         (revisions (seq-filter #'stringp (list (vc-change-base change) (vc-change-target change)))))
    ;; While the files are still coming, what to restore is the last one.
    (when (romacs-sections-roots)
      (setq vc-change--keep
            (cons (vc-change--open-files)
                  (and (romacs-sections-at) (plist-get (romacs-section-data (vc-change--entry-at-point)) :file)))))
    (vc-change-stop)
    (setq vc-change--files nil vc-change--commit nil vc-change--error nil vc-change--ids nil vc-change--refine-queue nil
          vc-change--refined (make-hash-table :test #'eq :weakness 'key))
    (if revisions (vc-change--resolve revisions) (vc-change--list-files))
    (vc-change--render)))

(defun vc-change--filter-substring (beg end &optional delete)
  "The text between BEG and END, as copying takes it: without the view's
display-only indentation (`buffer-substring--filter' with DELETE)."
  (let ((text (buffer-substring--filter beg end delete)))
    (remove-list-of-text-properties 0 (length text) '(line-prefix wrap-prefix) text)
    text))

(defun vc-change--hints ()
  "The header line: the view's commands and the keys running them."
  (romacs-key-hints-after " " `(,@vc-change-extra-hints
                                ,@(when vc-change--commit '((vc-change-toggle-message . "message")))
                                (vc-change-toggle-reviewed . "reviewed") (vc-change-next-unreviewed . "next unreviewed")
                                (vc-change-visit . "visit") (romacs-sections-toggle . "fold")
                                (vc-change-revert . "revert") (romacs-sections-toggle-all . "fold all")
                                (vc-change-refresh . "refresh"))
                          'shadow))

(defvar-keymap vc-change-files-mode-map
  :doc "Keys of `vc-change-files-mode': fold, move and visit."
  :parent romacs-sections-mode-map
  "RET" #'vc-change-visit)

(define-derived-mode vc-change-files-mode romacs-sections-mode "Change files"
  "A buffer of the files of changes, a folded section each, their patches
fetched as they unfold and faced as they show; the base of change views
and status buffers.
\\{vc-change-files-mode-map}"
  (setq-local romacs-sections-fill-many-function #'vc-change--fetch-patches)
  (setq-local filter-buffer-substring-function #'vc-change--filter-substring)
  (setq vc-change--refined (make-hash-table :test #'eq :weakness 'key))
  (jit-lock-register #'vc-change--fontify)
  (add-hook 'kill-buffer-hook #'vc-change-stop nil t)
  ;; The buffer made again for another change or mode.
  (add-hook 'change-major-mode-hook #'vc-change-stop nil t))

(defvar-keymap vc-change-mode-map
  :doc "Keys of `vc-change-mode': visit, mark reviewed, refresh."
  :parent vc-change-files-mode-map
  "g" #'vc-change-refresh
  "k" #'vc-change-revert
  "m" #'vc-change-toggle-message
  "v" #'vc-change-toggle-reviewed
  "N" #'vc-change-next-unreviewed)

(define-derived-mode vc-change-mode vc-change-files-mode "Change"
  "A change between two states of a repository: a folded section per file.
\\{vc-change-mode-map}"
  (setq-local revert-buffer-function (lambda (&rest _) (vc-change-refresh)))
  (setq vc-change--reviewed (make-hash-table :test #'equal))
  (setq header-line-format '(:eval (vc-change--hints))))

;;;; Entry points

(defun vc-change--buffer-name (change)
  "The name of CHANGE's view: its title or endpoints, and its root."
  (format "*change: %s %s*"
          (or (vc-change-title change)
              (format "%s..%s"
                      (vc-change--name-endpoint (vc-change-base change))
                      (vc-change--name-endpoint (vc-change-target change))))
          (abbreviate-file-name (directory-file-name (vc-change-root change)))))

(defun vc-change--name-endpoint (endpoint)
  "ENDPOINT, short, for a buffer name."
  (pcase endpoint
    ('nil "empty") (:index "index") (:worktree "worktree")
    (_ (if (string-match-p "\\`[0-9a-f]\\{13,\\}\\'" endpoint) (vc-change-short endpoint) endpoint))))

(defun vc-change--same-p (a b)
  "Whether changes A and B compare the same endpoints in the same root."
  (and a (equal (list (vc-change-root a) (vc-change-base a) (vc-change-target a))
                (list (vc-change-root b) (vc-change-base b) (vc-change-target b)))))

;;;###autoload
(defun vc-change-show (root base target &optional title)
  "Show the change from BASE to TARGET in the worktree ROOT and return its view.
BASE and TARGET are each a revision, `:index' or `:worktree'; BASE nil
is the empty tree.  TITLE names the view.  A view of the same change is
shown as it is; `vc-change-refresh' lists its files again."
  (let* ((root (file-name-as-directory (expand-file-name root)))
         (change (vc-change--make :root root :base base :target target :title title
                                  :backend (or (vc-responsible-backend root t)
                                               (user-error "%s is under no version control" root))))
         (buffer (get-buffer-create (vc-change--buffer-name change))))
    (with-current-buffer buffer
      (unless (and (derived-mode-p 'vc-change-mode) (vc-change--same-p vc-change--change change))
        (vc-change-mode)
        (setq vc-change--change change default-directory root)
        (vc-change-refresh)))
    (pop-to-buffer buffer)
    buffer))

(defun vc-change--root ()
  "The repository root of `default-directory', or a user error."
  (let ((backend (vc-responsible-backend default-directory t)))
    (or (and backend (vc-call-backend backend 'root default-directory))
        (user-error "Not in a version-controlled directory"))))

(defvar vc-change-revision-history nil
  "Revisions read for change views.")

(defun vc-change-read-revision (prompt root)
  "Read a revision of ROOT with PROMPT, completing its names.
The names come from the backend as the prompt shows, without waiting."
  (let* ((names nil)
         (stop (vc-call-backend (vc-responsible-backend root) 'change-revisions root
                                (lambda (list _error) (setq names list)))))
    (unwind-protect
        (completing-read prompt (lambda (string predicate action)
                                  (complete-with-action action names string predicate))
                         nil nil nil 'vc-change-revision-history)
      (vc-change-cancel stop))))

;;;###autoload
(defun vc-change-show-revision (revision &optional title)
  "Show what REVISION changed from its first parent, the view called TITLE
\(by default REVISION and its short id).
Interactively, the revision at point in a log, else one read."
  (interactive (list (or (and (derived-mode-p 'log-view-mode) (log-view-current-tag))
                         (vc-change-read-revision "Show revision: " (vc-change--root)))))
  (let* ((root (vc-change--root))
         (backend (vc-responsible-backend root)))
    (vc-call-backend backend 'change-parent root revision
                     (lambda (ids error)
                       (cond (error (message "%s" error))
                             ((null (car ids)) (message "No revision %s" revision))
                             (t (vc-change-show root (cadr ids) (car ids)
                                                (or title (format "%s %s" revision (vc-change-short (car ids)))))))))))

;;;###autoload
(defun vc-change-show-range (base target)
  "Show the change from revision BASE to revision TARGET."
  (interactive (let* ((root (vc-change--root))
                      (base (vc-change-read-revision "Show change from revision: " root)))
                 (list base (vc-change-read-revision (format "Show change from %s to revision: " base) root))))
  (vc-change-show (vc-change--root) base target))

;;;###autoload
(defun vc-change-show-worktree ()
  "Show the working tree's change from the revision it was checked out from."
  (interactive)
  (let ((root (vc-change--root)))
    (vc-change-show root (vc-call-backend (vc-responsible-backend root) 'change-head-revision) :worktree)))

(provide 'vc-change)
;;; vc-change.el ends here
