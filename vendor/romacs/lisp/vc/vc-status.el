;;; vc-status.el --- A repository's status: what to stage, commit and review  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; `vc-status' shows a repository's state in one buffer per root: a
;; compact persistent header line (no key hints), a Magit-style header
;; block with ref chips, then foldable sections of conflicts, untracked,
;; unstaged and staged files (with per-file diffstat bars), linked and
;; agent-owned worktrees, stashes, unpushed/unpulled commits and recent
;; commits.  Rendering lives in `vc-status-render.el' and worktree
;; queries and review actions in `vc-status-worktrees.el'.

;;; Code:

(require 'cl-lib)
(require 'keymap-popup)
(require 'vc-change)
(require 'vc-ops)
(require 'vc-status-commit)
(require 'vc-status-render)
(require 'vc-status-worktrees)

(declare-function vc-log-graph-show "vc-log-graph" (root scope &optional title))
(declare-function vc-log-graph-range "vc-log-graph" (base target))
(declare-function vc-log-graph-search "vc-log-filter" (pattern &optional all))
(declare-function vc-reflog "vc-reflog" ())
(defvar vc-review-owner-functions)

(defcustom vc-status-slow-after 5
  "Seconds a status read may take before the buffer says what it waits on."
  :type 'number
  :group 'vc-status)

(defconst vc-status--sections
  '((conflict "Conflicts" vc-conflict)
    (untracked "Untracked" vc-untracked)
    (unstaged "Unstaged" vc-edited)
    (staged "Staged" check)
    (worktrees "Worktrees" worktree)
    (stashes "Stashes" vc-stash)
    (unpushed "Unpushed" vc-push)
    (unpulled "Unpulled" vc-pull)
    (recent "Recent commits" commit))
  "The status sections in order: (KIND TITLE ICON).")

(defvar vc-status--buffers nil "The live status buffers.")

(defvar-local vc-status--data nil "The status the buffer shows: the backend's plist.")
(defvar-local vc-status--error nil "Why the status could not be read, or nil.")
(defvar-local vc-status--stale nil "Non-nil when a file of the repository was saved while hidden.")
(defvar-local vc-status--waiting nil "The backend's queries the read under way still waits on.")
(defvar-local vc-status--slow nil "Non-nil once the read under way took `vc-status-slow-after'.")
(defvar-local vc-status--slow-timer nil "The timer telling the read under way is slow.")
(defvar-local vc-status--reading nil "Non-nil while the main status query is in flight.")
(defvar-local vc-status--header-end nil "Where the text above the sections ends.")
(defvar-local vc-status--goal nil "(KEY . INDEX): the hunk to put point on once file KEY's patch comes.")

;;;; Layout

(defun vc-status--root ()
  "This status buffer's repository root."
  (vc-change-root vc-change--change))

(defun vc-status--window-width ()
  "Target column width for rendering rows in this status buffer."
  (let ((win (get-buffer-window (current-buffer) t)))
    (max 60 (if win (- (window-body-width win) 2) 100))))

(defun vc-status--change (kind)
  "The change KIND's files are of, its endpoints resolved."
  (let ((head (plist-get vc-status--data :oid)))
    (pcase-let ((`(,base ,target) (pcase kind
                                    ('staged (list head :index))
                                    ('conflict (list head :worktree))
                                    (_ (list :index :worktree)))))
      (vc-change--make :root (vc-status--root) :backend (vc-change-backend vc-change--change)
                       :base base :target target))))

(defun vc-status--files (kind)
  "The files of section KIND in this buffer's status."
  (seq-filter (lambda (f) (eq (plist-get f :section) kind)) (plist-get vc-status--data :files)))

(defun vc-status--commits (kind)
  "The commits of section KIND: stashes, unpushed, unpulled or recent.
Recent commits exclude commits already listed in Unpushed."
  (pcase kind
    ('stashes (plist-get vc-status--data :stashes))
    ('unpushed (plist-get vc-status--data :unpushed))
    ('unpulled (plist-get vc-status--data :unpulled))
    ('recent (let ((unpushed (mapcar (lambda (c) (plist-get c :id))
                                     (plist-get vc-status--data :unpushed))))
               (seq-remove (lambda (c) (member (plist-get c :id) unpushed))
                           (plist-get vc-status--data :recent))))))

(defun vc-status--owner ()
  "Return the live agent owning this worktree, or nil."
  (when (and vc-status--data (boundp 'vc-review-owner-functions))
    (run-hook-with-args-until-success 'vc-review-owner-functions (vc-status--root))))

(defun vc-status--header-line ()
  "Compute the persistent status header line without key hints."
  (vc-status-render-header-line (vc-status--root) vc-status--data
                                (vc-status-worktrees-summary)
                                (or (vc-change-busy-p) (vc-status-worktrees-busy-p))))

(defun vc-status--header ()
  "Render the header block above the sections."
  (vc-status-render-header (vc-status--root) vc-status--data vc-status--error
                           vc-status--slow vc-status--waiting (vc-status--owner)
                           (float-time) (vc-status--window-width)))

(defun vc-status--insert-worktrees (spec now width)
  "Insert the Worktrees section using SPEC at NOW within WIDTH columns."
  (when-let* ((wt (vc-status-worktrees-summary))
              (shown (plist-get wt :shown)))
    (let* ((total (plist-get wt :total))
           (agents (plist-get wt :agents))
           (more (plist-get wt :more))
           (extra (string-join
                   (delq nil
                         (list (when (> more 0)
                                 (propertize (format "of %d" total) 'face 'vc-status-label))
                               (when (> agents 0)
                                 (propertize (format "· %d %s" agents (if (= agents 1) "agent" "agents"))
                                             'face 'vc-status-worktree-owner))))
                   " "))
           (cols (vc-status-render-worktree-widths shown width)))
      (romacs-sections-insert
       (vc-status-render-heading (nth 1 spec) (nth 2 spec) (length shown) extra)
       :data (list :kind 'worktrees :total total :agents agents :more more)
       :body (lambda ()
               (dolist (row shown)
                 (romacs-sections-insert
                  (vc-status-render-worktree row now width cols)
                  :data (list :worktree row)))
               (when (> more 0)
                 (romacs-sections-insert
                  (propertize (format "  +%d more %s" more (if (= more 1) "worktree" "worktrees"))
                              'face 'vc-status-label)
                  :data (list :worktrees-more t)))
               (insert "\n"))))))

(defun vc-status--insert-commits (spec kind commits now width)
  "Insert a commit or stash section of KIND using SPEC for COMMITS."
  (romacs-sections-insert
   (vc-status-render-heading (nth 1 spec) (nth 2 spec) (length commits))
   :data (list :kind kind)
   :body (lambda ()
           (dolist (commit commits)
             (romacs-sections-insert
              (if (eq kind 'stashes)
                  (vc-status-render-stash commit now width)
                (vc-status-render-commit commit now width))
              :data (list :commit commit)))
           (insert "\n"))))

(defun vc-status--insert-section (kind now width)
  "Insert section KIND at NOW within WIDTH columns, unless empty."
  (let ((spec (assq kind vc-status--sections)))
    (cond
     ((eq kind 'worktrees)
      (vc-status--insert-worktrees spec now width))
     ((memq kind '(conflict untracked unstaged staged))
      (when-let* ((files (vc-status--files kind)))
        (let ((largest (vc-change--largest (plist-get vc-status--data :files))))
          (romacs-sections-insert
           (vc-status-render-heading (nth 1 spec) (nth 2 spec) (length files)
                                     (vc-status-render-file-totals files))
           :data (list :kind kind)
           :body (lambda ()
                   (vc-change-insert-files (vc-status--change kind) files largest)
                   (insert "\n"))))))
     (t
      (when-let* ((commits (vc-status--commits kind)))
        (vc-status--insert-commits spec kind commits now width))))))

(defun vc-status--render ()
  "Lay the buffer out again from its status."
  (let ((inhibit-read-only t)
        (now (float-time))
        (width (vc-status--window-width)))
    (erase-buffer)
    (romacs-sections-reset)
    (insert (vc-status--header))
    (setq vc-status--header-end (copy-marker (point)))
    (when vc-status--data
      (dolist (spec vc-status--sections)
        (vc-status--insert-section (car spec) now width)))
    (force-mode-line-update)))

;;;; Keeping state over a refresh

(defun vc-status--kind (section)
  "The kind of the top section SECTION is in."
  (plist-get (romacs-section-data (romacs-sections-top section)) :kind))

(defun vc-status--key (section)
  "What names SECTION over a refresh."
  (let ((data (romacs-section-data section)))
    (cons (vc-status--kind section)
          (or (plist-get data :file)
              (plist-get (plist-get data :commit) :id)
              (plist-get (plist-get data :worktree) :path)
              (and (plist-get data :worktrees-more) 'more)))))

(defun vc-status--state ()
  "What a refresh keeps: (FOLDED OPEN AT SLOT HUNK)."
  (let* ((roots (romacs-sections-roots))
         (at (romacs-sections-at))
         (item (and at (or (vc-change-file-section at) at)))
         (hunk (and at (let ((s at)) (while (and s (not (vc-change-hunk-p s))) (setq s (romacs-section-parent s))) s))))
    (list (mapcar #'vc-status--kind (seq-filter #'romacs-section-hidden roots))
          (mapcar #'vc-status--key
                  (seq-remove #'romacs-section-hidden
                              (mapcan (lambda (r) (copy-sequence (romacs-section-children r))) roots)))
          (and item (vc-status--key item))
          (and item (romacs-section-parent item)
               (seq-position (romacs-section-children (romacs-section-parent item)) item))
          (and hunk (seq-position (romacs-section-children item) hunk)))))

(defun vc-status--find (kind)
  "The top section of KIND, or nil."
  (seq-find (lambda (s) (eq (plist-get (romacs-section-data s) :kind) kind)) (romacs-sections-roots)))

(defun vc-status--restore (state)
  "Fold and unfold sections as STATE had them, and put point back."
  (pcase-let ((`(,folded ,open ,at ,slot ,hunk) state))
    (dolist (kind folded) (when-let* ((s (vc-status--find kind))) (romacs-sections-collapse s)))
    (when-let* ((reopen (seq-filter (lambda (s) (member (vc-status--key s) open))
                                    (mapcan (lambda (r) (copy-sequence (romacs-section-children r)))
                                            (romacs-sections-roots)))))
      (romacs-sections-expand-all reopen))
    (let* ((top (and at (vc-status--find (car at))))
           (children (and top (romacs-section-children top)))
           (target (or (and (cdr at) (seq-find (lambda (s) (equal (vc-status--key s) at)) children))
                       (and slot children (nth (min slot (1- (length children))) children))
                       top
                       (car (romacs-sections-roots)))))
      (setq vc-status--goal (and hunk target (equal (vc-status--key target) at) (cons at hunk)))
      (goto-char (if target (romacs-section-start target) (point-min))))))

(defun vc-status--patch-came (file)
  "FILE's patch came: put point on the hunk `vc-status--goal' names in it."
  (when (and vc-status--goal (equal (vc-status--key file) (car vc-status--goal)))
    (when-let* ((hunks (romacs-section-children file)))
      (goto-char (romacs-section-start (nth (min (cdr vc-status--goal) (1- (length hunks))) hunks)))
      (when-let* ((window (get-buffer-window (current-buffer)))) (set-window-point window (point))))
    (setq vc-status--goal nil)))

;;;; Refreshing

(defun vc-status--update-worktrees-in-place ()
  "Update existing worktree rows in place when paths and counts are unchanged.
Return non-nil if updated in place, nil when a full render is needed."
  (when-let* ((section (vc-status--find 'worktrees))
              (sdata (romacs-section-data section))
              (wt (vc-status-worktrees-summary))
              (shown (plist-get wt :shown))
              ((equal (list (plist-get sdata :total) (plist-get sdata :agents) (plist-get sdata :more))
                      (list (plist-get wt :total) (plist-get wt :agents) (plist-get wt :more))))
              (children (seq-filter (lambda (c) (plist-get (romacs-section-data c) :worktree))
                                    (romacs-section-children section)))
              ((equal (mapcar (lambda (c) (plist-get (plist-get (romacs-section-data c) :worktree) :path)) children)
                      (mapcar (lambda (r) (plist-get r :path)) shown))))
    (let ((now (float-time))
          (width (vc-status--window-width))
          (cols (vc-status-render-worktree-widths shown (vc-status--window-width))))
      (cl-mapc (lambda (child row)
                 (setf (romacs-section-data child) (list :worktree row))
                 (romacs-sections-set-heading child (vc-status-render-worktree row now width cols)))
               children shown)
      (when (romacs-section-hidden section)
        (romacs-sections-collapse section)))
    (force-mode-line-update)
    t))

(defun vc-status--worktrees-changed ()
  "Reflect updated worktree data without discarding expanded file patches."
  (when (and vc-status--data (not vc-change--writing))
    (let ((has-section (vc-status--find 'worktrees))
          (shown (plist-get (vc-status-worktrees-summary) :shown)))
      (cond
       ((and (not has-section) (not shown))
        (force-mode-line-update))
       ((vc-status--update-worktrees-in-place))
       ((not vc-status--reading)
        (let ((state (vc-status--state))
              (goal vc-status--goal))
          (vc-status--render)
          (vc-status--restore state)
          (unless vc-status--goal (setq vc-status--goal goal))))))))

(defun vc-status--fingerprint (data)
  "DATA, a status, its files on disk fingerprinted (`vc-change-fingerprint')."
  (let ((root (vc-status--root)))
    (plist-put data :files
               (mapcar (lambda (entry)
                         (if (eq (plist-get entry :section) 'staged) entry (vc-change-fingerprint entry root)))
                       (plist-get data :files)))))

(defun vc-status--arrived (state data error)
  "Show DATA, the backend's status, or ERROR, keeping STATE."
  (setq vc-status--reading nil)
  (vc-change-end-write)
  (vc-status--settled)
  (setq vc-status--data (if data (vc-status--fingerprint data) vc-status--data) vc-status--error error)
  (vc-status--render)
  (vc-status--restore state))

(defun vc-status-refresh ()
  "Read the status again; the buffer keeps showing the last one until the
new one comes, folds and point kept."
  (interactive nil vc-status-mode)
  (when (called-interactively-p 'any) (vc-change-release-write))
  (let ((state (vc-status--state)) (slow vc-status--slow))
    (vc-change-stop)
    (vc-status--settled)
    (when slow (vc-status--show-header))
    (setq vc-status--reading nil vc-status--stale nil vc-change--refine-queue nil
          vc-change--refined (make-hash-table :test #'eq :weakness 'key))
    (let ((buffer (current-buffer)) (generation vc-change--generation))
      (cl-flet ((current (fn) (when (buffer-live-p buffer)
                                (with-current-buffer buffer
                                  (when (= generation vc-change--generation) (funcall fn))))))
        (vc-change-call vc-change--change 'status
                        (list (lambda (names)
                                (current (lambda ()
                                           (setq vc-status--waiting names)
                                           (when vc-status--slow (vc-status--show-header))))))
                        (lambda (data error) (vc-status--arrived state data error)))
        (when (vc-change-busy-p)
          (setq vc-status--reading t
                vc-status--slow-timer
                (run-at-time vc-status-slow-after nil
                             (lambda () (current (lambda () (when (vc-change-busy-p)
                                                              (setq vc-status--slow t)
                                                              (vc-status--show-header))))))))
        (vc-status-worktrees-refresh #'vc-status--worktrees-changed)))))

(defun vc-status--settled ()
  "No read is under way to call slow."
  (when vc-status--slow-timer (cancel-timer vc-status--slow-timer))
  (setq vc-status--slow-timer nil vc-status--slow nil vc-status--waiting nil))

(defun vc-status--show-header ()
  "Make the text above the sections say the buffer's state again, in place."
  (if (not (markerp vc-status--header-end)) (vc-status--render)
    (let ((inhibit-read-only t) (end (marker-position vc-status--header-end)))
      (save-excursion
        (goto-char (point-min))
        (insert (vc-status--header))
        (delete-region (point) (+ (point) (- end (point-min)))))
      (force-mode-line-update))))

(defun vc-status-stop ()
  "Stop reading the status; the buffer keeps showing the last one read.
A write under way is never stopped; the read after one is, ending it."
  (interactive nil vc-status-mode)
  (cond ((eq vc-change--writing t) (user-error "Busy with the last change; it is not stopped"))
        ((not (or (vc-change-busy-p) (vc-status-worktrees-busy-p))) (user-error "Not reading the status")))
  (setq vc-status--reading nil)
  (vc-change-stop)
  (vc-status-worktrees-stop)
  (vc-change-end-write)
  (vc-status--settled)
  (unless vc-status--data (setq vc-status--error "Stopped reading the status"))
  (vc-status--show-header)
  (message "Stopped reading the status"))

(defun vc-status--saved ()
  "A file was saved: refresh the status buffers of its repository."
  (when-let* ((file (and buffer-file-name (expand-file-name buffer-file-name))))
    (dolist (buffer vc-status--buffers)
      (when (and (buffer-live-p buffer)
                 (string-prefix-p (buffer-local-value 'default-directory buffer) file))
        (if (get-buffer-window buffer 'visible)
            (with-current-buffer buffer (vc-status-refresh))
          (with-current-buffer buffer (setq vc-status--stale t)))))))

(defun vc-status--shown (window)
  "WINDOW shows a status buffer again: refresh it if a save made it stale."
  (with-current-buffer (window-buffer window)
    (when (and (derived-mode-p 'vc-status-mode) vc-status--stale) (vc-status-refresh))))

(defun vc-status--repository-changed (key)
  "An operation ended in repository KEY: refresh its status buffers."
  (dolist (buffer vc-status--buffers)
    (when (and (buffer-live-p buffer)
               (equal (vc-ops-repository (buffer-local-value 'default-directory buffer)) key))
      (if (get-buffer-window buffer 'visible)
          (with-current-buffer buffer (vc-status-refresh))
        (with-current-buffer buffer (setq vc-status--stale t))))))

(add-hook 'vc-ops-changed-functions #'vc-status--repository-changed)

(defun vc-status--marks-changed (_file)
  "Reviewed marks changed: refresh worktree progress in live status buffers."
  (dolist (buffer vc-status--buffers)
    (when (buffer-live-p buffer)
      (with-current-buffer buffer
        (when (vc-status-worktrees-summary)
          (vc-status-worktrees--recompute)
          (vc-status--worktrees-changed))))))

(add-hook 'vc-change-marks-changed-functions #'vc-status--marks-changed)

(defun vc-status--forget ()
  "Drop this buffer from the live status buffers."
  (vc-status--settled)
  (vc-status-worktrees-stop)
  (setq vc-status--buffers (delq (current-buffer) vc-status--buffers))
  (unless vc-status--buffers (remove-hook 'after-save-hook #'vc-status--saved)))

;;;; What point is on

(defun vc-status--at ()
  "What point is on: (KIND FILE-SECTION HUNK)."
  (let* ((section (or (vc-change-section-at-point) (user-error "Nothing here")))
         (file (vc-change-file-section section)))
    (list (vc-status--kind section) file (and (vc-change-hunk-p section) section))))

(defun vc-status--entry (file)
  "The entry of FILE, a file section."
  (romacs-section-data file))

(defun vc-status--paths (entry)
  "ENTRY's paths: its file, and the one it was renamed from."
  (delq nil (list (plist-get entry :old) (plist-get entry :file))))

(defun vc-status--backend (fn verb &rest args)
  "Call backend FN on this repository with ARGS and refresh."
  (let ((view (current-buffer)) (change vc-change--change))
    (vc-change-write
     verb (lambda ()
            (apply #'vc-call-backend (vc-change-backend change) fn (vc-change-root change)
                   (append args (list (vc-change-write-callback
                                       view (lambda (error) (vc-change-applied view change verb error))))))))))

(defun vc-status--commit-at-point ()
  "The commit point is on, or nil; a stash is none."
  (when-let* ((section (romacs-sections-at))
              (commit (plist-get (romacs-section-data section) :commit)))
    (unless (plist-get commit :name) (plist-get commit :id))))

(defun vc-status--stash-at-point ()
  "The stash point is on, a plist of its :name :id and :subject, or nil."
  (when-let* ((section (romacs-sections-at))
              (commit (plist-get (romacs-section-data section) :commit))
              (name (plist-get commit :name)))
    (list :name name :id (plist-get commit :id) :subject (plist-get commit :subject))))

(defun vc-status--shows-p (id)
  "Whether a row of this status shows commit ID."
  (cl-labels ((in (sections)
                (seq-some (lambda (section)
                            (or (equal id (plist-get (plist-get (romacs-section-data section) :commit) :id))
                                (in (romacs-section-children section))))
                          sections)))
    (in (romacs-sections-roots))))

;;;; Staging and discarding

(defun vc-status--section-paths (kind)
  "The paths of section KIND's files, both sides of a rename."
  (mapcan #'vc-status--paths (vc-status--files kind)))

(defun vc-status--stage-paths (paths)
  "Stage PATHS, refusing when there are none."
  (if paths (vc-status--backend 'stage "staged" paths) (user-error "Nothing to stage")))

(defun vc-status-stage ()
  "Stage what point is on: the region's lines in a hunk, a hunk, a file,
or the files of the section on its heading, only those."
  (interactive nil vc-status-mode)
  (pcase-let ((`(,kind ,file ,hunk) (vc-status--at)))
    (cond ((eq kind 'staged) (user-error "Already staged"))
          ((not (memq kind '(untracked unstaged conflict))) (user-error "Nothing to stage here"))
          ((and hunk (eq kind 'unstaged))
           (vc-change-apply-hunk (vc-status--entry file) hunk "staged" :cached t))
          (file (vc-status--stage-paths (vc-status--paths (vc-status--entry file))))
          (t (vc-status--stage-paths (vc-status--section-paths kind))))))

(defun vc-status-unstage ()
  "Unstage what point is on: the region's lines in a staged hunk, a hunk, a
file, or the staged files on the section's heading, only those."
  (interactive nil vc-status-mode)
  (pcase-let ((`(,kind ,file ,hunk) (vc-status--at)))
    (cond ((not (eq kind 'staged)) (user-error "Nothing staged here"))
          (hunk (vc-change-apply-hunk (vc-status--entry file) hunk "unstaged" :cached t :reverse t))
          (file (vc-status--backend 'unstage "unstaged" (vc-status--paths (vc-status--entry file))))
          (t (vc-status-unstage-all)))))

(defun vc-status-stage-all (&optional untracked)
  "Stage the files the Unstaged section lists; with UNTRACKED (the prefix
argument), the Untracked section's too.  Conflicts are left alone."
  (interactive "P" vc-status-mode)
  (vc-status--stage-paths (append (vc-status--section-paths 'unstaged)
                                  (and untracked (vc-status--section-paths 'untracked)))))

(defun vc-status-unstage-all ()
  "Unstage the files the Staged section lists, only those."
  (interactive nil vc-status-mode)
  (let ((paths (vc-status--section-paths 'staged)))
    (if paths (vc-status--backend 'unstage "unstaged" paths) (user-error "Nothing staged"))))

(defun vc-status--remove-empty-directories (directory)
  "Remove DIRECTORY and the directories in it that are empty, deepest first."
  (dolist (dir (sort (seq-filter #'file-directory-p (directory-files-recursively directory "" t))
                     (lambda (a b) (> (length a) (length b)))))
    (ignore-errors (delete-directory dir)))
  (ignore-errors (delete-directory directory)))

(defun vc-status--delete (status change files &optional directory)
  "Delete FILES, untracked paths of STATUS's repository, then refresh STATUS."
  (with-current-buffer status
    (vc-change-write
     "discarded"
     (lambda ()
       (let ((root (vc-status--root)))
         (dolist (file files)
           (let ((path (expand-file-name file root)))
             (when (or (file-symlink-p path) (file-regular-p path))
               (delete-file path delete-by-moving-to-trash))))
         (when directory (vc-status--remove-empty-directories (expand-file-name directory root))))
       (vc-change-applied status change "discarded" nil)))))

(defun vc-status--confirm-delete (status change directory files error)
  "Ask to delete FILES in DIRECTORY, then do; ERROR says why listing failed."
  (cond (error (message "Not discarded: %s" error))
        ((not (vc-change--current-p status change)))
        ((null files) (message "No untracked file in %s" directory))
        ((y-or-n-p (format "Delete the %d untracked %s in %s? " (length files)
                           (if (cdr files) "files" "file") directory))
         (vc-status--delete status change files directory))))

(defun vc-status--discard-untracked (entry)
  "Delete ENTRY's untracked file or directory after asking."
  (let ((file (plist-get entry :file))
        (status (current-buffer))
        (change vc-change--change))
    (cond ((not (string-suffix-p "/" file))
           (when (y-or-n-p (format "Delete %s? " file)) (vc-status--delete status change (list file))))
          (t (message "Listing the untracked files in %s..." file)
             (vc-call-backend (vc-change-backend change) 'untracked-files (vc-status--root) file
                              (lambda (files error)
                                (run-at-time 0 nil #'vc-status--confirm-delete status change file files error)))))))

(defun vc-status-discard ()
  "Discard what point is on: lines in a hunk, a hunk, a file, an untracked
path, or a worktree and its branch."
  (interactive nil vc-status-mode)
  (if (vc-status-worktrees-at-point)
      (vc-status-worktrees-drop)
    (pcase-let* ((`(,kind ,file ,hunk) (vc-status--at))
                 (entry (and file (vc-status--entry file)))
                 (keys (if (eq kind 'staged) '(:reverse t :index t) '(:reverse t))))
      (cond ((not entry) (user-error "Not on a file"))
            ((eq kind 'conflict) (user-error "Resolve the conflict, then stage it"))
            ((eq kind 'untracked) (vc-status--discard-untracked entry))
            ((not (y-or-n-p (format (if hunk "Discard this hunk of %s? " "Discard the changes of %s? ")
                                    (plist-get entry :file)))))
            (t (vc-change-check-disk entry hunk)
               (if hunk (apply #'vc-change-apply-hunk entry hunk "discarded" keys)
                 (apply #'vc-change-apply-file entry "discarded" keys)))))))

;;;; Visiting, diffs, logs and copy

(defun vc-status-visit ()
  "Visit what point is on: a worktree's review change, a commit's change,
a file's line, the full review dashboard, or toggle a section."
  (interactive nil vc-status-mode)
  (let* ((section (or (romacs-sections-at) (user-error "Nothing here")))
         (data (romacs-section-data section)))
    (cond ((plist-get data :worktree) (vc-status-worktrees-review))
          ((plist-get data :worktrees-more) (vc-status-worktrees-all))
          ((plist-get data :commit) (vc-change-show-revision (plist-get (plist-get data :commit) :id)))
          ((vc-change-file-section section) (vc-change-visit))
          (t (romacs-sections-toggle)))))

(defun vc-status-diff-unstaged ()
  "Show all unstaged changes (index to working tree) in a change view."
  (interactive nil vc-status-mode)
  (vc-change-show (vc-status--root) :index :worktree "unstaged"))

(defun vc-status-diff-staged ()
  "Show all staged changes (HEAD to index) in a change view."
  (interactive nil vc-status-mode)
  (vc-change-show (vc-status--root) (plist-get vc-status--data :oid) :index "staged"))

(defun vc-status-diff-worktree ()
  "Show all uncommitted changes (HEAD to working tree) in a change view."
  (interactive nil vc-status-mode)
  (vc-change-show (vc-status--root) (plist-get vc-status--data :oid) :worktree "uncommitted"))

(defun vc-status-diff-at-point ()
  "Show the most relevant diff for what point is on."
  (interactive nil vc-status-mode)
  (let* ((section (romacs-sections-at))
         (data (and section (romacs-section-data section))))
    (cond ((plist-get data :worktree) (vc-status-worktrees-uncommitted))
          ((plist-get data :commit) (vc-change-show-revision (plist-get (plist-get data :commit) :id)))
          ((and section (eq (vc-status--kind section) 'staged)) (vc-status-diff-staged))
          (t (vc-status-diff-unstaged)))))

(defun vc-status-open-other ()
  "Open the worktree at point in `vc-status', or visit the file in another window."
  (interactive nil vc-status-mode)
  (if (vc-status-worktrees-at-point)
      (vc-status-worktrees-status)
    (let ((file (or (vc-change-file-section) (user-error "Not on a file or worktree"))))
      (find-file-other-window (expand-file-name (plist-get (romacs-section-data file) :file) (vc-status--root))))))

(defun vc-status-copy ()
  "Copy the identifier at point: worktree branch, commit id, file or branch."
  (interactive nil vc-status-mode)
  (let* ((section (romacs-sections-at))
         (data (and section (romacs-section-data section)))
         (text (cond ((plist-get data :worktree) (plist-get (plist-get data :worktree) :target))
                     ((plist-get data :commit) (or (plist-get (plist-get data :commit) :name)
                                                   (plist-get (plist-get data :commit) :id)))
                     ((vc-change-file-section section)
                      (plist-get (romacs-section-data (vc-change-file-section section)) :file))
                     (t (or (plist-get vc-status--data :branch) (plist-get vc-status--data :oid))))))
    (unless text (user-error "Nothing to copy here"))
    (kill-new text)
    (message "Copied %s" text)))

(defun vc-status-log-head ()
  "Show the commit log graph for this repository's HEAD."
  (interactive nil vc-status-mode)
  (vc-log-graph-show (vc-status--root) nil "head"))

(defun vc-status-log-all ()
  "Show the commit log graph for every ref in this repository."
  (interactive nil vc-status-mode)
  (vc-log-graph-show (vc-status--root) '(:all t) "all refs"))

(keymap-popup-define vc-status-log-map
  "Log"
  :group "Log"
  "l" ("Head log" vc-status-log-head)
  "a" ("All refs" vc-status-log-all)
  "r" ("Revision range" vc-log-graph-range)
  "f" ("Reflog" vc-reflog)
  "s" ("Search messages" vc-log-graph-search)
  :group ("Worktree" :if #'vc-status-worktrees-at-point)
  "w" ("Worktree branch log" vc-status-worktrees-log))

(keymap-popup-define vc-status-diff-map
  "Diff"
  :group "Working tree"
  "d" ("Unstaged" vc-status-diff-unstaged)
  "s" ("Staged" vc-status-diff-staged)
  "w" ("HEAD to working tree" vc-status-diff-worktree)
  :group ("Worktree" :if #'vc-status-worktrees-at-point)
  "r" ("Review worktree branch" vc-status-worktrees-review)
  "=" ("Worktree uncommitted" vc-status-worktrees-uncommitted))

;;;; The mode

(keymap-popup-define vc-status-mode-map
  "Status"
  :parent vc-change-files-mode-map
  :group "Stage"
  "s" ("Stage" vc-status-stage)
  "u" ("Unstage" vc-status-unstage)
  "k" ("Discard / drop" vc-status-discard)
  "S" ("Stage all" vc-status-stage-all)
  "U" ("Unstage all" vc-status-unstage-all)
  :group "Commit"
  "c" ("Commit" :keymap vc-status-commit-map)
  "z" ("Stash" :keymap vc-ops-stash-map)
  :group "Inspect"
  "l" ("Log" :keymap vc-status-log-map)
  "d" ("Diff" :keymap vc-status-diff-map)
  "W" ("Worktrees" :keymap vc-status-worktree-map)
  "=" ("Diff at point" vc-status-diff-at-point)
  "o" ("Open status / other window" vc-status-open-other)
  "w" ("Copy" vc-status-copy)
  :group "History"
  "b" ("Branch" :keymap vc-ops-branch-map)
  "m" ("Merge" :keymap vc-ops-merge-map)
  "r" ("Rebase" :keymap vc-ops-rebase-map)
  "A" ("Cherry-pick" :keymap vc-ops-cherry-pick-map)
  "V" ("Revert" :keymap vc-ops-revert-map)
  "X" ("Reset" :keymap vc-ops-reset-map)
  "t" ("Tag" :keymap vc-ops-tag-map)
  "B" ("Bisect" :keymap vc-ops-bisect-map)
  :group "Remotes"
  "f" ("Fetch" :keymap vc-ops-fetch-map)
  "F" ("Pull" :keymap vc-ops-pull-map)
  "P" ("Push" :keymap vc-ops-push-map)
  :group "View"
  "RET" ("Visit / review" vc-status-visit)
  "g" ("Refresh" vc-status-refresh)
  "C-c C-k" ("Stop reading" vc-status-stop)
  "q" ("Quit" quit-window))

(define-derived-mode vc-status-mode vc-change-files-mode "Status"
  "A repository's status: branch, files, worktrees, stashes and recent commits.
\\{vc-status-mode-map}"
  (setq-local truncate-lines t
              revert-buffer-function (lambda (&rest _) (vc-status-refresh)))
  (setq header-line-format '(:eval (vc-status--header-line))
        vc-ops-revision-function #'vc-status--commit-at-point
        vc-ops-stash-function #'vc-status--stash-at-point
        vc-ops-shows-function #'vc-status--shows-p)
  (push (current-buffer) vc-status--buffers)
  (add-hook 'after-save-hook #'vc-status--saved)
  (add-hook 'window-buffer-change-functions #'vc-status--shown nil t)
  (add-hook 'vc-change-patch-functions #'vc-status--patch-came nil t)
  (add-hook 'kill-buffer-hook #'vc-status--forget nil t)
  (add-hook 'change-major-mode-hook #'vc-status--forget nil t))

;;;; Entry points

(defun vc-status--repository (directory)
  "DIRECTORY's repository as (ROOT . BACKEND), or a user error."
  (let* ((backend (or (vc-responsible-backend directory t) (user-error "%s is under no version control" directory)))
         (root (vc-call-backend backend 'root directory)))
    (cons (file-name-as-directory (expand-file-name root)) backend)))

;;;###autoload
(defun vc-status (&optional directory)
  "Show the status of DIRECTORY's repository, by default `default-directory''s.
One buffer per repository root; showing it again reads the status again."
  (interactive)
  (pcase-let* ((`(,root . ,backend) (vc-status--repository (or directory default-directory)))
               (buffer (get-buffer-create (format "*status: %s*" (abbreviate-file-name (directory-file-name root))))))
    (with-current-buffer buffer
      (unless (derived-mode-p 'vc-status-mode)
        (vc-status-mode)
        (setq vc-change--change (vc-change--make :root root :backend backend) default-directory root)
        (hack-dir-local-variables-non-file-buffer)
        (vc-status--render))
      (vc-status-refresh))
    (pop-to-buffer-same-window buffer)
    buffer))

;;;###autoload
(defun vc-status-or-dir (&optional directory)
  "Show the status of DIRECTORY's repository (default `default-directory')
where its backend reads one (`vc-status'; with a prefix argument and no
DIRECTORY, of a directory read), else run `vc-dir' as a command."
  (interactive)
  (let* ((dir (or directory
                  (if current-prefix-arg
                      (read-directory-name "Status of directory: ")
                    default-directory)))
         (backend (vc-responsible-backend dir t)))
    (if (and backend (vc-find-backend-function backend 'status))
        (vc-status dir)
      (if directory (vc-dir directory) (call-interactively #'vc-dir)))))

(provide 'vc-status)
;;; vc-status.el ends here
