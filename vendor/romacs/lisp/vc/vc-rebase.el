;;; vc-rebase.el --- Rewriting HEAD's commits, planned in a buffer  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; `vc-rebase-interactive' plans a rewrite of the commits after a base
;; up to HEAD: a buffer with a row per commit, oldest first, each with
;; what becomes of it (pick, reword, edit, squash, fixup, drop), moved up
;; and down by command, never by editing text.  Fixup and squash commits
;; made for an earlier one (their subjects say so) start folded into it
;; (`vc-rebase-autosquash').
;;
;; A squash or fixup folds a commit into the one above it; a reworded
;; commit, and one others are squashed into, take a message written in
;; a buffer of its own before the rewrite starts, so nothing waits on an
;; editor once it runs.  Submitting hands the plan to the backend's
;; `ops-rebase-interactive' as one operation (vc-ops-core.el): a conflict
;; or an edit stops it, the status buffer offering to continue, skip or
;; abort.  The backend lists the commits through `rebase-commits'.

;;; Code:

(require 'cl-lib)
(require 'log-edit)
(require 'vc-ops-core)
(require 'romacs-key-hint)


(defgroup vc-rebase nil
  "Rewriting HEAD's commits, planned in a buffer."
  :group 'vc
  :prefix "vc-rebase-")

(defcustom vc-rebase-autosquash t
  "Non-nil to start fixup and squash commits folded into the commits
their subjects name."
  :type 'boolean)

(defface vc-rebase-pick '((t :inherit font-lock-keyword-face))
  "The action of a commit kept as it is.")
(defface vc-rebase-reword '((t :inherit font-lock-string-face))
  "The action of a commit given a new message, and that message.")
(defface vc-rebase-edit '((t :inherit warning))
  "The action of a commit the rewrite stops at.")
(defface vc-rebase-fold '((t :inherit font-lock-type-face))
  "The action of a commit folded into the one above it.")
(defface vc-rebase-drop '((t :inherit shadow :strike-through t))
  "A dropped commit's line.")
(defface vc-rebase-id '((t :inherit shadow))
  "A commit's short id.")

(defconst vc-rebase-actions '(pick reword edit squash fixup drop)
  "What a commit of the plan may become.")

;;;; The plan: pure

(defun vc-rebase--fold-of (subject)
  "(ACTION . NAME) when SUBJECT is a fixup's or a squash's of the commit
NAME names, ACTION `fixup' or `squash'; else nil."
  (when (string-match "\\`\\(fixup\\|squash\\)! \\(.*\\)" subject)
    (let ((action (intern (match-string 1 subject))) (name (match-string 2 subject)))
      (while (string-match "\\`\\(?:fixup\\|squash\\)! \\(.*\\)" name)
        (setq name (match-string 1 name)))
      (cons action name))))

(defun vc-rebase--fold-target (name rows)
  "The row of ROWS NAME names: its subject, else its id's start, else its
subject's start."
  (or (seq-find (lambda (r) (equal (plist-get r :subject) name)) rows)
      (and (string-match-p "\\`[0-9a-f]\\{4,\\}\\'" name)
           (seq-find (lambda (r) (string-prefix-p name (plist-get r :id))) rows))
      (seq-find (lambda (r) (string-prefix-p name (plist-get r :subject))) rows)))

(defun vc-rebase-arrange (rows)
  "ROWS, oldest first, each fixup and squash commit moved below the commit
it names, after the others folded into it, its action set; one naming
none of the commits above it stays where it is."
  (let ((placed nil))
    (dolist (row rows)
      (let* ((fold (vc-rebase--fold-of (plist-get row :subject)))
             (target (and fold (vc-rebase--fold-target (cdr fold) placed))))
        (if (not target)
            (setq placed (append placed (list row)))
          (let* ((tail (memq target placed))
                 (after (seq-take-while (lambda (r) (memq (plist-get r :action) '(squash fixup))) (cdr tail)))
                 (cut (nthcdr (length after) tail)))
            (setcdr cut (cons (plist-put (copy-sequence row) :action (car fold)) (cdr cut)))))))
    placed))

(defun vc-rebase--folded-p (row)
  "Whether ROW folds into the commit above it."
  (memq (plist-get row :action) '(squash fixup)))

(defun vc-rebase-groups (rows)
  "ROWS as the commits they make, each (HEAD FOLDED...), dropped rows left
out; a user error when a commit folds with none above it."
  (let ((groups nil))
    (dolist (row (seq-remove (lambda (r) (eq (plist-get r :action) 'drop)) rows))
      (cond ((not (vc-rebase--folded-p row)) (push (list row) groups))
            (groups (setcar groups (append (car groups) (list row))))
            (t (user-error "%s folds into no commit: the first kept one cannot be a squash or fixup"
                           (vc-change-short (plist-get row :id))))))
    (nreverse groups)))

(defun vc-rebase--needs-message-p (group)
  "Whether GROUP's commit takes a new message: reworded, or squashed into."
  (or (eq (plist-get (car group) :action) 'reword)
      (seq-some (lambda (r) (eq (plist-get r :action) 'squash)) (cdr group))))

(defun vc-rebase-missing-message (rows)
  "The first row of ROWS heading a commit that takes a new message not
written yet, or nil."
  (car (seq-find (lambda (group) (and (vc-rebase--needs-message-p group) (not (plist-get (car group) :text))))
                 (vc-rebase-groups rows))))

(defun vc-rebase--message-body (row)
  "ROW's message, a squash commit's own subject line left out."
  (let ((message (plist-get row :message)))
    (if (and (eq (plist-get row :action) 'squash) (string-prefix-p "squash! " message))
        (string-trim-left (replace-regexp-in-string "\\`.*\n?" "" message))
      message)))

(defun vc-rebase-draft (rows head)
  "The message HEAD's commit starts from: its own and those of the commits
squashed into it among ROWS, a blank line between."
  (let ((group (seq-find (lambda (g) (eq (car g) head)) (vc-rebase-groups rows))))
    (mapconcat #'identity
               (seq-remove #'string-empty-p
                           (mapcar #'vc-rebase--message-body
                                   (cons head (seq-filter (lambda (r) (eq (plist-get r :action) 'squash)) (cdr group)))))
               "\n\n")))

(defun vc-rebase-todo (rows)
  "ROWS as the backend's plan: (pick ID), (edit ID), (fixup ID), (drop ID)
and (message TEXT ID), the commit before it, ID's rewrite, given TEXT; a
reword is a pick and a squash a fixup, the last commit folded into one
followed by the new message it takes."
  (let ((ends (mapcan (lambda (g) (and (vc-rebase--needs-message-p g) (list (cons (car (last g)) (car g)))))
                      (vc-rebase-groups rows)))
        (todo nil))
    (dolist (row rows)
      (push (list (pcase (plist-get row :action) ('drop 'drop) ('edit 'edit) ((or 'squash 'fixup) 'fixup) (_ 'pick))
                  (plist-get row :id))
            todo)
      (when-let* ((head (cdr (assq row ends))))
        (push (list 'message (or (plist-get head :text) (error "No message for %s" (plist-get head :id)))
                    (plist-get head :id))
              todo)))
    (nreverse todo)))

(defun vc-rebase-move (rows index delta)
  "ROWS with the row at INDEX moved DELTA places, within bounds."
  (let* ((rows (copy-sequence rows))
         (to (max 0 (min (1- (length rows)) (+ index delta))))
         (row (nth index rows)))
    (setq rows (append (seq-take rows index) (nthcdr (1+ index) rows)))
    (append (seq-take rows to) (list row) (nthcdr to rows))))

;;;; The buffer

(defvar-local vc-rebase--root nil "The worktree whose HEAD the plan rewrites.")
(defvar-local vc-rebase--base nil "The commit the rewritten commits follow.")
(defvar-local vc-rebase--head nil "HEAD's commit as the plan was made: it runs only while HEAD is still it.")
(defvar-local vc-rebase--branch nil "HEAD's branch as the plan was made, or nil when detached: it runs only on it.")
(defvar-local vc-rebase--rows nil
  "The plan, oldest first: each commit's (:id :subject :message :action
:text), :text its new message once written.")

(defun vc-rebase--action-face (action)
  "The face ACTION shows in."
  (pcase action
    ('pick 'vc-rebase-pick) ('reword 'vc-rebase-reword) ('edit 'vc-rebase-edit)
    ('drop 'vc-rebase-drop) (_ 'vc-rebase-fold)))

(defun vc-rebase--taken-text (rows row)
  "ROW's new message when its commit takes one in ROWS' plan, else nil."
  (and (plist-get row :text)
       (seq-some (lambda (g) (and (eq (car g) row) (vc-rebase--needs-message-p g))) (vc-rebase-groups rows))
       (plist-get row :text)))

(defun vc-rebase-line (row &optional text)
  "ROW's line: its action, short id, and subject, or TEXT's first line,
its new message, in its place; a folded commit indented under the one it
joins."
  (let* ((action (plist-get row :action))
         (line (concat (propertize (format "%-6s" action) 'face (vc-rebase--action-face action)) " "
                       (propertize (vc-change-short (plist-get row :id)) 'face 'vc-rebase-id) " "
                       (if (vc-rebase--folded-p row) (propertize "↳ " 'face 'shadow) "")
                       (if text
                           (propertize (car (split-string text "\n")) 'face 'vc-rebase-reword)
                         (plist-get row :subject)))))
    (when (eq action 'drop) (add-face-text-property 0 (length line) 'vc-rebase-drop t line))
    line))

(defun vc-rebase--title ()
  "The buffer's first line: how many commits after which are rewritten."
  (concat (propertize (format "Rewrite %d commits after " (length vc-rebase--rows)) 'face 'bold)
          (propertize (vc-change-short vc-rebase--base) 'face 'vc-rebase-id)
          (propertize ", oldest first" 'face 'shadow)))

(defun vc-rebase--render (&optional at)
  "Draw the plan again, point on row AT (default the one it is on)."
  (let ((at (or at (vc-rebase--index)))
        (inhibit-read-only t))
    (erase-buffer)
    (insert (vc-rebase--title) "\n\n")
    (cl-loop for row in vc-rebase--rows for index from 0
             do (insert (propertize (concat "  " (vc-rebase-line row (vc-rebase--taken-text vc-rebase--rows row)) "\n")
                                    'vc-rebase-index index)))
    (vc-rebase--goto (or at 0))))

(defun vc-rebase--goto (index)
  "Put point on row INDEX."
  (goto-char (point-min))
  (when-let* ((pos (text-property-any (point-min) (point-max) 'vc-rebase-index
                                      (max 0 (min index (1- (length vc-rebase--rows)))))))
    (goto-char pos)))

(defun vc-rebase--index ()
  "The index of the row at point, or nil."
  (get-text-property (line-beginning-position) 'vc-rebase-index))

(defun vc-rebase--row ()
  "The row at point, or a user error."
  (nth (or (vc-rebase--index) (user-error "No commit on this line")) vc-rebase--rows))

;;;; Commands

(defun vc-rebase--set-action (action)
  "Make the commit at point ACTION, then go to the next one."
  (let ((index (or (vc-rebase--index) (user-error "No commit on this line"))))
    (setf (nth index vc-rebase--rows) (plist-put (copy-sequence (nth index vc-rebase--rows)) :action action))
    (vc-rebase--render (1+ index))))

(defun vc-rebase-pick ()
  "Keep the commit at point as it is."
  (interactive nil vc-rebase-mode)
  (vc-rebase--set-action 'pick))

(defun vc-rebase-reword ()
  "Keep the commit at point with a new message, written before the
rewrite starts."
  (interactive nil vc-rebase-mode)
  (vc-rebase--set-action 'reword))

(defun vc-rebase-edit ()
  "Stop the rewrite at the commit at point, to amend it."
  (interactive nil vc-rebase-mode)
  (vc-rebase--set-action 'edit))

(defun vc-rebase-squash ()
  "Fold the commit at point into the one above it, the messages joined
in one written before the rewrite starts."
  (interactive nil vc-rebase-mode)
  (vc-rebase--set-action 'squash))

(defun vc-rebase-fixup ()
  "Fold the commit at point into the one above it, its message dropped."
  (interactive nil vc-rebase-mode)
  (vc-rebase--set-action 'fixup))

(defun vc-rebase-drop ()
  "Leave the commit at point out."
  (interactive nil vc-rebase-mode)
  (vc-rebase--set-action 'drop))

(defun vc-rebase-move-up ()
  "Move the commit at point up: earlier in the rewritten history."
  (interactive nil vc-rebase-mode)
  (let ((index (or (vc-rebase--index) (user-error "No commit on this line"))))
    (setq vc-rebase--rows (vc-rebase-move vc-rebase--rows index -1))
    (vc-rebase--render (max 0 (1- index)))))

(defun vc-rebase-move-down ()
  "Move the commit at point down: later in the rewritten history."
  (interactive nil vc-rebase-mode)
  (let ((index (or (vc-rebase--index) (user-error "No commit on this line"))))
    (setq vc-rebase--rows (vc-rebase-move vc-rebase--rows index 1))
    (vc-rebase--render (min (1- (length vc-rebase--rows)) (1+ index)))))

(defun vc-rebase--show-commit (root row)
  "Show what ROW's commit in ROOT changed from its parent: every commit of
a plan has one, the base before them."
  (let ((id (plist-get row :id)))
    (vc-change-show root (concat id "^") id (format "%s %s" (vc-change-short id) (plist-get row :subject)))))

(defun vc-rebase-show ()
  "Show what the commit at point changed."
  (interactive nil vc-rebase-mode)
  (vc-rebase--show-commit vc-rebase--root (vc-rebase--row)))

(defun vc-rebase-quit ()
  "Give up the plan: nothing is rewritten."
  (interactive nil vc-rebase-mode)
  (quit-window t))

;;;; Messages

(defvar-local vc-rebase--message-of nil
  "In a message buffer: (PLAN ID SUBMIT), the plan's buffer, the commit
whose new message it is, and whether the plan is submitted after.")

(defun vc-rebase--message-hints ()
  "A message buffer's header line: how to keep the message or give up."
  (romacs-key-hints-after " " '((log-edit-done . "keep message") (log-edit-kill-buffer . "cancel")
                                (log-edit-show-diff . "the commit's change"))
                          'shadow))

(defun vc-rebase--compose (row submit)
  "Write the new message of ROW's commit in a buffer of its own, from its
draft (`vc-rebase-draft'); with SUBMIT, the plan is submitted once it
is kept."
  (let* ((plan (current-buffer))
         (root vc-rebase--root)
         (id (plist-get row :id))
         (name (format "*rebase message: %s*" (vc-change-short id))))
    (when (get-buffer name) (kill-buffer name))
    (log-edit #'vc-rebase--message-done nil nil (get-buffer-create name) 'log-edit-mode)
    (with-current-buffer name
      (insert (or (plist-get row :text) (vc-rebase-draft (buffer-local-value 'vc-rebase--rows plan) row)))
      (goto-char (point-min))
      (setq default-directory root
            header-line-format '(:eval (vc-rebase--message-hints))
            log-edit-diff-function (lambda () (vc-rebase--show-commit root row))
            vc-rebase--message-of (list plan id submit)))
    (message "%s" (romacs-key-hint (format "Message of %s: keep it with \\[log-edit-done]" (vc-change-short id))))))

(defun vc-rebase--message-done ()
  "Keep the message buffer's text as its commit's new message, then go
back to the plan, submitting it when it was being submitted."
  (interactive nil log-edit-mode)
  (pcase-let ((`(,plan ,id ,submit) vc-rebase--message-of)
              (text (string-trim (buffer-string))))
    (when (string-empty-p text) (user-error "The message is empty"))
    (unless (buffer-live-p plan) (user-error "The plan is gone"))
    (kill-buffer (current-buffer))
    (pop-to-buffer plan)
    (setq vc-rebase--rows (mapcar (lambda (r) (if (equal (plist-get r :id) id) (plist-put (copy-sequence r) :text text) r))
                                  vc-rebase--rows))
    (vc-rebase--render)
    (when submit (vc-rebase-submit))))

(defun vc-rebase-message ()
  "Write the new message of the commit at point, or of the commit it is
folded into; a commit that would keep its message is reworded."
  (interactive nil vc-rebase-mode)
  (let* ((row (vc-rebase--row))
         (group (seq-find (lambda (g) (memq row g)) (vc-rebase-groups vc-rebase--rows)))
         (head (car group)))
    (unless group (user-error "A dropped commit has no message"))
    (unless (vc-rebase--needs-message-p group)
      (let ((reworded (plist-put (copy-sequence head) :action 'reword)))
        (setq vc-rebase--rows (mapcar (lambda (r) (if (eq r head) reworded r)) vc-rebase--rows)
              head reworded)
        (vc-rebase--render)))
    (vc-rebase--compose head nil)))

;;;; Running

(defun vc-rebase--done-text ()
  "What the operation says once it ended well."
  (if (seq-some (lambda (r) (eq (plist-get r :action) 'edit)) vc-rebase--rows)
      "rebased up to the commit to edit: amend it, then continue"
    "rebased"))

(defun vc-rebase-submit ()
  "Rewrite the commits as planned.  A commit taking a new message not
written yet has it written first, then this goes on."
  (interactive nil vc-rebase-mode)
  (if-let* ((row (vc-rebase-missing-message vc-rebase--rows)))
      (vc-rebase--compose row t)
    (let ((todo (vc-rebase-todo vc-rebase--rows))
          (plan (current-buffer))
          (root vc-rebase--root) (base vc-rebase--base) (head vc-rebase--head) (branch vc-rebase--branch))
      (vc-ops-run root "Rebasing" (vc-rebase--done-text)
                  (lambda (finish)
                    (vc-ops-step finish root 'ops-rebase-interactive base head branch todo
                                 (lambda (error)
                                   (unless (or error (not (buffer-live-p plan))) (kill-buffer plan))
                                   (funcall finish error))))
                  t))))

(defun vc-rebase--hints ()
  "The plan's header line: its commands and the keys running them."
  (romacs-key-hints-after " " '((vc-rebase-submit . "rewrite") (vc-rebase-quit . "cancel")
                                (vc-rebase-pick . "pick") (vc-rebase-reword . "reword") (vc-rebase-squash . "squash")
                                (vc-rebase-fixup . "fixup") (vc-rebase-drop . "drop") (vc-rebase-edit . "edit")
                                (vc-rebase-move-up . "up") (vc-rebase-move-down . "down")
                                (vc-rebase-show . "show") (vc-rebase-message . "message"))
                          'shadow))

(defvar-keymap vc-rebase-mode-map
  :doc "Keys of an interactive rebase's plan."
  :parent special-mode-map
  "c" #'vc-rebase-pick
  "r" #'vc-rebase-reword
  "e" #'vc-rebase-edit
  "s" #'vc-rebase-squash
  "f" #'vc-rebase-fixup
  "k" #'vc-rebase-drop
  "M-p" #'vc-rebase-move-up
  "M-<up>" #'vc-rebase-move-up
  "M-n" #'vc-rebase-move-down
  "M-<down>" #'vc-rebase-move-down
  "n" #'next-line
  "p" #'previous-line
  "RET" #'vc-rebase-show
  "m" #'vc-rebase-message
  "C-c C-c" #'vc-rebase-submit
  "C-c C-k" #'vc-rebase-quit
  "q" #'vc-rebase-quit)

(define-derived-mode vc-rebase-mode special-mode "Rebase"
  "An interactive rebase's plan: a commit a line, oldest first, each with
what becomes of it.
\\{vc-rebase-mode-map}"
  :interactive nil
  (setq-local header-line-format '(:eval (vc-rebase--hints))
              truncate-lines t))

;;;; Opening a plan

(defun vc-rebase--open (root value)
  "Show the plan of ROOT's commits VALUE lists (the backend's
`rebase-commits'), after its base, by id."
  (let ((commits (plist-get value :commits))
        (base (plist-get value :base)))
    (unless commits (user-error "No commit after %s to rewrite" (vc-change-short base)))
    (with-current-buffer (get-buffer-create (format "*rebase: %s*" (abbreviate-file-name (directory-file-name root))))
      (vc-rebase-mode)
      (let ((rows (mapcar (lambda (c) (append (list :action 'pick) c)) commits)))
        (setq default-directory root
              vc-rebase--root root vc-rebase--base base vc-rebase--head (plist-get value :head)
              vc-rebase--branch (plist-get value :branch)
              vc-rebase--rows (if vc-rebase-autosquash (vc-rebase-arrange rows) rows)))
      (vc-rebase--render 0)
      (pop-to-buffer (current-buffer)))))

(defun vc-rebase--read ()
  "The base to rewrite after, and the commit a marked range ends at: the
marked range's ends, else the commit at point and nil, else one read."
  (if-let* ((range (vc-ops-range-at-point)))
      (list (car range) (cdr range))
    (list (vc-ops-read-revision "Rewrite the commits after: ") nil)))

;;;###autoload
(defun vc-rebase-interactive (base &optional target)
  "Plan a rewrite of HEAD's commits after BASE in a buffer of its own:
reorder, reword, edit, squash, fix up or drop each, then rewrite.  With
TARGET, the newer end of a marked range, refused unless it is HEAD.
Interactively, the marked range in a log, else the commit at point, else
one read."
  (interactive (vc-rebase--read))
  (let ((root (vc-ops-root)))
    (when-let* ((operation (vc-ops-operation root)))
      (user-error "A %s is in progress here: continue or abort it first" operation))
    (vc-ops-call root 'rebase-commits base
                 (lambda (value error)
                   (if error (message "%s" error)
                     (condition-case err (vc-rebase--open root value)
                       (user-error (message "%s" (error-message-string err))))))
                 :target target)))

(provide 'vc-rebase)
;;; vc-rebase.el ends here
