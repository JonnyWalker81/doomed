;;; vc-status-render.el --- Pure rendering of VC status buffers  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Pure formatting of a repository's status buffer (`vc-status.el'):
;; the persistent header line (no key hints), the aligned Magit-style
;; header block with ref chips, section headings with diffstat totals,
;; log-style commit and stash rows, and worktree rows.  Faces inherit
;; theme faces and icons flow through `romacs-icon' on the `vc' surface;
;; chips, their fitting and the rule under the header are lisp/ui/romacs-ui.el's.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-icons)
(require 'romacs-truncate)
(require 'romacs-ui)
(require 'vc-change)

(defgroup vc-status nil
  "A repository's status: what to stage and commit."
  :group 'vc
  :prefix "vc-status-")

;;;; Faces

(defface vc-status-label '((t :inherit romacs-ui-kv-label))
  "A header block label such as Head, Upstream, Tag or Worktree.")

(defface vc-status-banner '((t :inherit (bold warning)))
  "The operation in progress, under the header block.")

(defface vc-status-clean '((t :inherit romacs-ui-success))
  "The indicator that the working tree has no uncommitted changes.")

(defface vc-status-pill-head '((t :inherit (bold font-lock-constant-face romacs-ui-pill)))
  "The header pill of the checked-out branch.")

(defface vc-status-pill-remote '((t :inherit (font-lock-type-face romacs-ui-pill)))
  "The header pill of the upstream branch.")

(defface vc-status-pill-tag '((t :inherit (font-lock-string-face romacs-ui-pill)))
  "The header pill of the nearest tag.")

(defface vc-status-pill-detached '((t :inherit (bold warning romacs-ui-pill)))
  "The header pill of a detached HEAD.")

(defface vc-status-pill-ref '((t :inherit (shadow romacs-ui-pill)))
  "A muted header pill.")

(defface vc-status-chip-head '((t :inherit (bold font-lock-constant-face) :box (:line-width (-1 . -1))))
  "The chip of the checked-out branch in commit rows.")

(defface vc-status-chip-branch '((t :inherit font-lock-constant-face :box (:line-width (-1 . -1))))
  "A local branch's chip in commit rows.")

(defface vc-status-chip-remote '((t :inherit font-lock-type-face :box (:line-width (-1 . -1))))
  "A remote branch's chip in commit rows.")

(defface vc-status-chip-tag '((t :inherit font-lock-string-face :box (:line-width (-1 . -1))))
  "A tag's chip in commit rows.")

(defface vc-status-chip-ref '((t :inherit shadow :box (:line-width (-1 . -1))))
  "Any other ref's chip in commit rows.")

(defface vc-status-chip-detached '((t :inherit (bold warning) :box (:line-width (-1 . -1))))
  "The chip of a detached HEAD in commit rows.")

(defface vc-status-ahead '((t :inherit romacs-ui-success))
  "Commits ahead of upstream or trunk.")

(defface vc-status-behind '((t :inherit romacs-ui-warning))
  "Commits behind upstream or trunk.")

(defface vc-status-author '((t :inherit romacs-ui-muted))
  "A commit author in a status commit row.")

(defface vc-status-age '((t :inherit romacs-ui-muted))
  "A commit or stash age in a status row.")

(defface vc-status-stash '((t :inherit font-lock-type-face))
  "A stash reference name such as stash@{0}.")

(defface vc-status-worktree-path '((t :inherit font-lock-type-face :weight semi-bold))
  "A worktree directory name in a status buffer.")

(defface vc-status-worktree-branch '((t :inherit font-lock-constant-face))
  "A worktree's branch name in the worktrees section.")

(defface vc-status-worktree-owner '((t :inherit font-lock-variable-name-face))
  "An agent owning a worktree in a status buffer.")

(defface vc-status-worktree-dirty '((t :inherit vc-edited-state))
  "The mark of a worktree with modified tracked files.")

(defface vc-status-worktree-untracked '((t :inherit vc-locally-added-state))
  "The mark of a worktree whose only uncommitted files are untracked.")

(defface vc-status-worktree-settled '((t :inherit shadow))
  "A settled worktree row.")

;;;; Helpers

(defconst vc-status-render--label-width 10
  "Column width of header block labels.")

(defconst vc-status-render--chip-specs
  '((current vc-status-chip-head vc-branch)
    (head vc-status-chip-detached commit)
    (branch vc-status-chip-branch vc-branch)
    (remote vc-status-chip-remote vc-branch)
    (tag vc-status-chip-tag tag)
    (other vc-status-chip-ref nil))
  "Ref chip styles in display order: (KIND FACE ICON-ROLE).")

(defun vc-status-render--icon (role &optional face)
  "Return ROLE's icon in FACE when VC icons are enabled, else nil."
  (and role (romacs-icons-p 'vc) (romacs-icon role face)))

(defun vc-status-render--icon-space (role &optional face)
  "Return ROLE's icon in FACE followed by a space, or the empty string."
  (if-let* ((glyph (vc-status-render--icon role face)))
      (concat glyph " ")
    ""))

(defun vc-status-render--truncate (text width)
  "Truncate TEXT to at most WIDTH display columns with a 1-cell ellipsis."
  (if (<= width 0) ""
    (let ((truncate-string-ellipsis "…"))
      (romacs-truncate text width))))

(defun vc-status-render--pad (text width &optional align)
  "Fit TEXT into WIDTH display columns, ALIGN `left' (default) or `right'."
  (let* ((cut (vc-status-render--truncate text width))
         (gap (make-string (max 0 (- width (string-width cut))) ?\s)))
    (if (eq align 'right) (concat gap cut) (concat cut gap))))

(defun vc-status-render--chip (name face &optional role)
  "Format NAME as a ref chip or pill in FACE with optional ROLE icon."
  (romacs-ui-chip name :face face :icon (vc-status-render--icon role)))

(defun vc-status-render--chips (refs &optional exclude)
  "Format REFS, each (KIND . NAME), as a list of chips skipping EXCLUDE."
  (mapcan (pcase-lambda (`(,kind ,face ,role))
            (mapcan (lambda (ref)
                      (when (and (eq (car ref) kind)
                                 (not (and (eq kind 'remote) (string-suffix-p "/HEAD" (cdr ref))))
                                 (not (member (cdr ref) exclude)))
                        (list (concat (vc-status-render--chip (cdr ref) face role) " "))))
                    refs))
          vc-status-render--chip-specs))

(defun vc-status-render--ab (ahead behind)
  "Format AHEAD and BEHIND counts as colored arrow badges, or empty string."
  (let ((parts (delq nil
                     (list (and (numberp ahead) (> ahead 0)
                                (propertize (format "↑%d" ahead) 'face 'vc-status-ahead))
                           (and (numberp behind) (> behind 0)
                                (propertize (format "↓%d" behind) 'face 'vc-status-behind))))))
    (if parts (string-join parts " ") "")))

(defun vc-status-render--label (name)
  "Format header label NAME padded to `vc-status-render--label-width'."
  (propertize (vc-status-render--pad name vc-status-render--label-width) 'face 'vc-status-label))

(defun vc-status-render--escape-ml (text)
  "Escape percent signs in TEXT for `header-line-format'."
  (string-replace "%" "%%" text))

;;;; Header line (persistent, zero key hints)

(defun vc-status-render--tree-summary (data)
  "Return the compact working-tree summary of DATA for the header line."
  (let* ((files (plist-get data :files))
         (conflicts (seq-count (lambda (f) (eq (plist-get f :section) 'conflict)) files))
         (totals (vc-change--totals files))
         (count (length (seq-uniq (mapcar (lambda (f) (plist-get f :file)) files)))))
    (cond
     ((null data) "")
     ((zerop count)
      (concat "  " (vc-status-render--icon-space 'check 'vc-status-clean)
              (propertize "clean" 'face 'vc-status-clean)))
     (t
      (string-join
       (delq nil
             (list (when (or (> (car totals) 0) (> (cdr totals) 0))
                     (vc-change--counts (car totals) (cdr totals)))
                   (propertize (format "%d %s" count (if (= count 1) "file" "files")) 'face 'vc-status-label)
                   (when (> conflicts 0)
                     (propertize (format "%d %s" conflicts (if (= conflicts 1) "conflict" "conflicts"))
                                 'face 'error))))
       "  ")))))

(defun vc-status-render--worktrees-summary (worktrees)
  "Return the compact worktree badge of WORKTREES for the header line."
  (let ((total (or (plist-get worktrees :total) 0))
        (agents (or (plist-get worktrees :agents) 0)))
    (when (> total 0)
      (string-join
       (delq nil
             (list (when (> agents 0)
                     (concat (vc-status-render--icon-space 'vc-agent 'vc-status-worktree-owner)
                             (propertize (format "%d %s" agents (if (= agents 1) "agent" "agents"))
                                         'face 'vc-status-worktree-owner)))
                   (propertize (format "%d %s" total (if (= total 1) "worktree" "worktrees"))
                               'face 'vc-status-label)))
       " · "))))

(defun vc-status-render-header-line (root data worktrees busy-p)
  "Render the status buffer's persistent header line without key hints.
ROOT is the repository root, DATA the status plist, WORKTREES the
worktree summary plist, and BUSY-P non-nil while reading."
  (let* ((branch (plist-get data :branch))
         (ab (vc-status-render--ab (plist-get data :ahead) (plist-get data :behind)))
         (tree (vc-status-render--tree-summary data))
         (wt (vc-status-render--worktrees-summary worktrees))
         (parts (delq nil
                      (list (concat (vc-status-render--icon-space 'worktree 'vc-status-worktree-path)
                                    (propertize (abbreviate-file-name (directory-file-name (or root "")))
                                                'face 'vc-status-worktree-path))
                            (when data
                              (concat (vc-status-render--icon-space 'vc-branch (if branch 'vc-change-ref 'warning))
                                      (propertize (or branch "detached") 'face (if branch 'vc-change-ref 'warning))
                                      (unless (string-empty-p ab) (concat " " ab))))
                            (unless (string-empty-p tree) (string-trim-left tree))
                            wt
                            (when busy-p (propertize "..." 'face 'vc-status-label))))))
    (vc-status-render--escape-ml (concat " " (string-join parts "   ")))))

;;;; Header block (Magit-style, zero key hints)

(defun vc-status-render--tag-visible-p (data)
  "Return non-nil when DATA's nearest tag should get its own header row."
  (when-let* ((tag (plist-get data :tag))
              (name (plist-get tag :name)))
    (not (and (zerop (or (plist-get tag :distance) 0))
              (seq-some (lambda (r) (and (eq (car r) 'tag) (equal (cdr r) name)))
                        (plist-get (plist-get data :head) :refs))))))

(defun vc-status-render--align (col)
  "Return a 1-space string displaying as whitespace aligned to column COL."
  (propertize " " 'display `(space :align-to ,col)))

(defun vc-status-render--linked-main (root data)
  "Return DATA's main worktree root when ROOT is a linked worktree, else nil."
  (when-let* ((main (plist-get data :main-root)))
    (unless (equal (file-name-as-directory (file-truename (expand-file-name main)))
                   (file-name-as-directory (file-truename (expand-file-name root))))
      main)))

(defun vc-status-render--header-cols (root data)
  "Compute shared (:pill :dist) column widths for header rows of ROOT and DATA."
  (let* ((branch (plist-get data :branch))
         (head-pill (if branch
                        (vc-status-render--chip branch 'vc-status-pill-head 'vc-branch)
                      (vc-status-render--chip "detached" 'vc-status-pill-detached 'commit)))
         (up (plist-get data :upstream))
         (up-pill (and up (vc-status-render--chip up 'vc-status-pill-remote 'vc-branch)))
         (tag-pill (and (vc-status-render--tag-visible-p data) (vc-status-render--tag-pill data)))
         (linked (and (vc-status-render--linked-main root data)
                      (vc-status-render--chip "linked" 'vc-status-pill-ref 'worktree)))
         (ab (and up (vc-status-render--ab (plist-get data :ahead) (plist-get data :behind)))))
    (list :pill (+ 1 (apply #'max 0 (mapcar #'string-width (delq nil (list head-pill up-pill tag-pill linked)))))
          :dist (if ab (string-width ab) 0))))

(defun vc-status-render--head-row (data cols now width)
  "Render the Head row of DATA aligned to COLS at NOW within WIDTH columns."
  (let* ((branch (plist-get data :branch))
         (oid (plist-get data :oid))
         (head (plist-get data :head))
         (chip (if branch
                   (vc-status-render--chip branch 'vc-status-pill-head 'vc-branch)
                 (vc-status-render--chip "detached" 'vc-status-pill-detached 'commit)))
         (extra (vc-status-render--chips
                 (plist-get head :refs)
                 (delq nil (list branch "HEAD" (plist-get data :upstream)))))
         (short (and oid (propertize (or (plist-get head :short) (vc-change-short oid)) 'face 'vc-change-id)))
         (age (vc-change-age (plist-get head :time) now))
         (subject (or (plist-get data :subject) ""))
         (dist-w (plist-get cols :dist))
         (hash-col (+ vc-status-render--label-width (plist-get cols :pill) (if (> dist-w 0) (+ 2 dist-w) 0) 2))
         (prefix (concat (vc-status-render--label "Head") chip
                         (vc-status-render--align hash-col)
                         (if short (concat short "  ") "")))
         (used (+ hash-col (if short (+ (string-width short) 2) 0)))
         (age-w (if (string-empty-p age) 0 6))
         (body-w (max 16 (- width used age-w)))
         (chips-text (romacs-ui-fit-chips extra (max 0 (- body-w (min (string-width subject) 24)))))
         (body (if oid
                   (vc-status-render--pad
                    (concat chips-text (vc-status-render--truncate subject (max 12 (- body-w (string-width chips-text)))))
                    body-w)
                 (propertize "no commit yet" 'face 'vc-status-label))))
    (concat prefix body
            (unless (string-empty-p age)
              (concat "  " (propertize (vc-status-render--pad age 4 'right) 'face 'vc-status-age)))
            "\n")))

(defun vc-status-render--upstream-row (data cols width)
  "Render the Upstream row of DATA aligned to COLS within WIDTH columns, or nil."
  (when-let* ((upstream (plist-get data :upstream)))
    (let* ((ab (vc-status-render--ab (plist-get data :ahead) (plist-get data :behind)))
           (commit (plist-get data :upstream-commit))
           (short (and commit (propertize (or (plist-get commit :short)
                                              (vc-change-short (plist-get commit :id)))
                                          'face 'vc-change-id)))
           (dist-col (+ vc-status-render--label-width (plist-get cols :pill) 2))
           (dist-w (plist-get cols :dist))
           (hash-col (+ dist-col (if (> dist-w 0) (+ dist-w 2) 0)))
           (prefix (concat (vc-status-render--label "Upstream")
                           (vc-status-render--chip upstream 'vc-status-pill-remote 'vc-branch)
                           (unless (string-empty-p ab)
                             (concat (vc-status-render--align dist-col) ab))
                           (when short
                             (concat (vc-status-render--align hash-col) short "  "))))
           (used (+ hash-col (if short (+ (string-width short) 2) 0)))
           (subject (and commit (plist-get commit :subject))))
      (concat prefix
              (if subject (vc-status-render--truncate subject (max 16 (- width used))) "")
              "\n"))))

(defun vc-status-render--tag-pill (data)
  "DATA's nearest tag as a pill, then its distance `+N' when HEAD is past it."
  (let* ((tag (plist-get data :tag))
         (distance (or (plist-get tag :distance) 0)))
    (concat (vc-status-render--chip (plist-get tag :name) 'vc-status-pill-tag 'tag)
            (if (> distance 0) (propertize (format " +%d" distance) 'face 'vc-status-age) ""))))

(defun vc-status-render--tag-row (data)
  "Render the Tag row of DATA when a reachable tag exists."
  (when (vc-status-render--tag-visible-p data)
    (concat (vc-status-render--label "Tag") (vc-status-render--tag-pill data) "\n")))

(defun vc-status-render--linked-row (root data cols owner)
  "Render the Worktree row when ROOT is a linked worktree of DATA's main root."
  (when-let* ((main (vc-status-render--linked-main root data)))
    (let* ((dist-w (plist-get cols :dist))
           (info-col (+ vc-status-render--label-width (plist-get cols :pill)
                        (if (> dist-w 0) (+ 2 dist-w) 0) 2)))
      (concat (vc-status-render--label "Worktree")
              (vc-status-render--chip "linked" 'vc-status-pill-ref 'worktree)
              (vc-status-render--align info-col)
              (when owner
                (concat (vc-status-render--icon-space 'vc-agent 'vc-status-worktree-owner)
                        (propertize owner 'face 'vc-status-worktree-owner) "  "))
              (propertize "→ " 'face 'vc-status-label)
              (propertize (abbreviate-file-name (directory-file-name main)) 'face 'vc-status-worktree-path)
              "\n"))))

(defun vc-status-render--bisect-state (state head)
  "Format bisect STATE against HEAD for the status banner."
  (let ((commit (lambda (c) (concat (propertize (vc-change-short (car c)) 'face 'vc-change-id) " " (cdr c))))
        (expected (plist-get state :expected)))
    (if-let* ((found (plist-get state :first-bad)))
        (concat (propertize "  first bad: " 'face 'shadow) (funcall commit found))
      (concat (propertize (format "  %d good · %d bad · %d skipped" (length (plist-get state :good))
                                  (if (plist-get state :bad) 1 0) (length (plist-get state :skip)))
                          'face 'shadow)
              (if head
                  (concat (propertize " · testing " 'face 'shadow) (propertize (vc-change-short head) 'face 'vc-change-id))
                "")
              (if (and head expected (not (equal head expected)))
                  (propertize (format " (bisect picked %s)" (vc-change-short expected)) 'face 'warning)
                "")))))

(defun vc-status-render--banner (operation &optional state)
  "Format an in-progress OPERATION banner with optional STATE, without hints."
  (concat (vc-status-render--icon-space 'warning 'vc-status-banner)
          (propertize (format "%s in progress" (capitalize (symbol-name operation))) 'face 'vc-status-banner)
          (or state "")
          "\n"))

(defun vc-status-render-header (root data err slow waiting owner now width)
  "Render the status buffer's top header block without key hints.
ROOT is the repository root, DATA the status plist, ERR any error
string, SLOW and WAITING describe a slow read, OWNER is any live agent
in ROOT, NOW is unix time and WIDTH is window width in columns."
  (let ((operation (plist-get data :operation))
        (bisect (plist-get data :bisect)))
    (concat
     (when slow
       (concat (vc-status-render--icon-space 'warning 'vc-status-banner)
               (propertize (format "Slow: still waiting on %s" (string-join waiting ", "))
                           'face 'vc-status-banner)
               "\n"))
     (cond (err (concat (propertize err 'face 'error) "\n"))
           ((null data) (concat (propertize "Reading the status..." 'face 'vc-status-label) "\n"))
           (t (let ((cols (vc-status-render--header-cols root data)))
                (concat (vc-status-render--head-row data cols now width)
                        (or (vc-status-render--upstream-row data cols width) "")
                        (or (vc-status-render--tag-row data) "")
                        (or (vc-status-render--linked-row root data cols owner) "")))))
     (and operation (not (eq operation 'bisect)) (vc-status-render--banner operation))
     (and bisect (vc-status-render--banner 'bisect (vc-status-render--bisect-state bisect (plist-get data :oid))))
     (when (and data (not err) (null (plist-get data :files)))
       (concat "\n" (vc-status-render--icon-space 'check 'vc-status-clean)
               (propertize "Working tree clean" 'face 'vc-status-clean) "\n"))
     (romacs-ui-rule) "\n")))

;;;; Section headings

(defun vc-status-render-heading (title icon count &optional extra)
  "A section heading with TITLE, ICON, COUNT and optional EXTRA text after
it, ruled to the edge: a function of whether the section is open, for
`romacs-sections-insert'."
  (let ((icon (vc-status-render--icon icon 'romacs-ui-section-heading))
        (meta (and extra (not (string-empty-p extra)) extra)))
    (lambda (open)
      (romacs-ui-section-heading title :icon icon :count count :open open :meta meta :rule t))))

(defun vc-status-render-file-totals (files)
  "Return `+N −M' for FILES when any line counts are known, else nil."
  (let ((totals (vc-change--totals files)))
    (when (or (> (car totals) 0) (> (cdr totals) 0))
      (vc-change--counts (car totals) (cdr totals)))))

;;;; Commit and stash rows

(defun vc-status-render-commit (commit now width)
  "Render COMMIT, a rich commit plist, at NOW within WIDTH columns."
  (let* ((short (or (plist-get commit :short) (vc-change-short (or (plist-get commit :id) ""))))
         (author (or (plist-get commit :author) ""))
         (age (vc-change-age (plist-get commit :time) now))
         (subject (or (plist-get commit :subject) ""))
         (show-author (and (>= width 68) (not (string-empty-p author))))
         (author-w (if show-author (min 15 (max 10 (/ width 7))) 0))
         (age-w (if (string-empty-p age) 0 4))
         (tail-w (+ (if show-author (+ 2 author-w) 0) (if (> age-w 0) (+ 2 age-w) 0)))
         (id-w (max 7 (string-width short)))
         (body-w (max 16 (- width 2 id-w 2 tail-w)))
         (chips (vc-status-render--chips (plist-get commit :refs)))
         (chips-text (romacs-ui-fit-chips chips (max 0 (- body-w (min (string-width subject) 24)))))
         (subj-w (max 8 (- body-w (string-width chips-text)))))
    (concat "  "
            (propertize (vc-status-render--pad short id-w) 'face 'vc-change-id)
            "  "
            (vc-status-render--pad (concat chips-text (vc-status-render--truncate subject subj-w)) body-w)
            (when show-author
              (concat "  " (propertize (vc-status-render--pad author author-w) 'face 'vc-status-author)))
            (when (> age-w 0)
              (concat "  " (propertize (vc-status-render--pad age age-w 'right) 'face 'vc-status-age))))))

(defun vc-status-render-stash (stash now width)
  "Render STASH, a (:name :id :time :subject) plist, at NOW within WIDTH columns."
  (let* ((name (or (plist-get stash :name) ""))
         (age (vc-change-age (plist-get stash :time) now))
         (age-w (if (string-empty-p age) 0 4))
         (name-w (max 9 (string-width name)))
         (subj-w (max 16 (- width 2 name-w 2 (if (> age-w 0) (+ 2 age-w) 0)))))
    (concat "  "
            (propertize (vc-status-render--pad name name-w) 'face 'vc-status-stash)
            "  "
            (vc-status-render--pad (or (plist-get stash :subject) "") subj-w)
            (when (> age-w 0)
              (concat "  " (propertize (vc-status-render--pad age age-w 'right) 'face 'vc-status-age))))))

;;;; Worktree rows

(defun vc-status-render--wt-dirty (row)
  "Return the 1-cell dirty indicator of worktree ROW."
  (pcase (plist-get row :dirty)
    ('modified (propertize (or (vc-status-render--icon 'vc-modified 'vc-status-worktree-dirty)
                               (propertize "*" 'face 'vc-status-worktree-dirty))
                           'help-echo "Modified tracked files"))
    ('untracked (propertize "+" 'face 'vc-status-worktree-untracked 'help-echo "Untracked files"))
    ('unknown (propertize "?" 'face 'vc-status-age 'help-echo "Worktree state unknown"))
    (_ " ")))

(defun vc-status-render--wt-where (row settled)
  "Return the branch or detached commit label of worktree ROW."
  (if-let* ((branch (plist-get row :branch)))
      (let ((face (if settled 'vc-status-worktree-settled 'vc-status-worktree-branch)))
        (concat (vc-status-render--icon-space 'vc-branch face)
                (propertize branch 'face face)))
    (let ((head (vc-change-short (or (plist-get row :head) ""))))
      (propertize (if (string-empty-p head) "detached" head) 'face 'warning))))

(defun vc-status-render--wt-counts (row)
  "Return the ahead/behind badge of worktree ROW, or `≡' when even."
  (let ((ahead (plist-get row :ahead))
        (behind (plist-get row :behind)))
    (cond ((not (numberp ahead)) "")
          ((and (zerop ahead) (zerop (or behind 0)))
           (propertize "≡" 'face 'vc-status-age))
          (t (vc-status-render--ab ahead behind)))))

(defun vc-status-render--wt-progress (row)
  "Return the review progress badge of worktree ROW, or nil."
  (when-let* ((prog (plist-get row :progress)))
    (let ((face (if (= (car prog) (cdr prog)) 'vc-status-ahead 'vc-status-age)))
      (concat (vc-status-render--icon-space 'check face)
              (propertize (format "%d/%d" (car prog) (cdr prog)) 'face face)))))

(defun vc-status-render-worktree-widths (rows width)
  "Compute aligned column widths (:name :branch :counts :owner) for ROWS in WIDTH."
  (let* ((has-owner (and (>= width 76) (seq-some (lambda (r) (plist-get r :owner)) rows)))
         (max-name (apply #'max 8 (mapcar (lambda (r)
                                            (string-width (file-name-nondirectory
                                                           (directory-file-name (or (plist-get r :path) "")))))
                                          rows)))
         (max-branch (apply #'max 8 (mapcar (lambda (r)
                                              (string-width (vc-status-render--wt-where r (plist-get r :settled))))
                                            rows)))
         (max-counts (apply #'max 1 (mapcar (lambda (r) (string-width (vc-status-render--wt-counts r))) rows)))
         (name-w (min max-name (max 10 (/ width 6))))
         (branch-w (min max-branch (max 12 (/ width 4))))
         (owner-w (if has-owner (min 22 (max 12 (/ width 5))) 0)))
    (list :name name-w :branch branch-w :counts max-counts :owner owner-w)))

(defun vc-status-render--wt-chip-cell (row settled width)
  "Format ROW's branch label padded to WIDTH columns."
  (vc-status-render--pad (vc-status-render--wt-where row settled) width))

(defun vc-status-render-worktree (row now width &optional col-widths)
  "Render worktree ROW at NOW within WIDTH columns using COL-WIDTHS."
  (let* ((cols (or col-widths (vc-status-render-worktree-widths (list row) width)))
         (settled (plist-get row :settled))
         (owner (plist-get row :owner))
         (path (plist-get row :path))
         (name (file-name-nondirectory (directory-file-name (or path ""))))
         (icon (vc-status-render--icon-space 'worktree
                                             (if settled 'vc-status-worktree-settled 'vc-status-worktree-path)))
         (dirty (vc-status-render--wt-dirty row))
         (where (vc-status-render--wt-chip-cell row settled (plist-get cols :branch)))
         (counts (vc-status-render--pad (vc-status-render--wt-counts row) (plist-get cols :counts) 'right))
         (prog (vc-status-render--wt-progress row))
         (age (vc-change-age (plist-get row :time) now))
         (owner-w (if owner (plist-get cols :owner) 0))
         (owner-tag (when (> owner-w 0)
                      (let ((badge (concat (vc-status-render--icon-space 'vc-agent 'vc-status-worktree-owner)
                                           (propertize owner 'face 'vc-status-worktree-owner))))
                        (propertize (vc-status-render--pad badge owner-w)
                                    'help-echo (format "Agent: %s" owner)))))
         (left (concat "  " icon dirty " "
                       (propertize (vc-status-render--pad name (plist-get cols :name))
                                   'face (if settled 'vc-status-worktree-settled 'vc-status-worktree-path)
                                   'help-echo (abbreviate-file-name (or path "")))
                       "  " where "  " counts
                       (when prog (concat "  " prog))))
         (tail-w (+ (if owner-tag (+ 2 owner-w) 0) (if (string-empty-p age) 0 6)))
         (subj-w (max 12 (- width (string-width left) 2 tail-w)))
         (subject (propertize (vc-status-render--pad (or (plist-get row :subject) "") subj-w)
                              'face (if settled 'vc-status-worktree-settled 'default))))
    (concat left "  " subject
            (when owner-tag (concat "  " owner-tag))
            (unless (string-empty-p age)
              (concat "  " (propertize (vc-status-render--pad age 4 'right) 'face 'vc-status-age))))))

(provide 'vc-status-render)
;;; vc-status-render.el ends here
