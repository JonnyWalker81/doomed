;;; vc-ops.el --- Operations on a repository's history and remotes  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The popups of a repository's operations, each in its topic's file:
;; branches and worktrees (vc-ops-branch.el); merge, rebase, cherry-pick,
;; revert, reset and tags (vc-ops-history.el); stashes (vc-ops-stash.el);
;; fetch, pull and push (vc-ops-remote.el); bisect (vc-ops-bisect.el); an
;; interactive rebase's plan (vc-rebase.el).  They run one at a time per
;; repository and refresh its views when done (vc-ops-core.el).  The
;; status and log buffers bind each popup; `vc-ops-dispatch' opens them
;; from anywhere in a repository.

;;; Code:

(require 'vc-ops-core)
(require 'vc-ops-branch)
(require 'vc-ops-history)
(require 'vc-ops-stash)
(require 'vc-ops-remote)
(require 'vc-ops-bisect)
(require 'vc-rebase)

(keymap-popup-define vc-ops-dispatch-map
  "Repository"
  :group "History"
  "b" ("Branch" :keymap vc-ops-branch-map)
  "m" ("Merge" :keymap vc-ops-merge-map)
  "r" ("Rebase" :keymap vc-ops-rebase-map)
  "A" ("Cherry-pick" :keymap vc-ops-cherry-pick-map)
  "V" ("Revert" :keymap vc-ops-revert-map)
  "X" ("Reset" :keymap vc-ops-reset-map)
  "t" ("Tag" :keymap vc-ops-tag-map)
  "B" ("Bisect" :keymap vc-ops-bisect-map)
  :group "Changes"
  "z" ("Stash" :keymap vc-ops-stash-map)
  :group "Remotes"
  "f" ("Fetch" :keymap vc-ops-fetch-map)
  "F" ("Pull" :keymap vc-ops-pull-map)
  "P" ("Push" :keymap vc-ops-push-map)
  :group ("Running" :if #'vc-ops-running-p)
  "k" ("Stop it" vc-ops-cancel))

;;;###autoload
(defun vc-ops-dispatch ()
  "Show the popup of the current repository's operations: branches,
merges, rebases, picks, resets, tags, bisects, stashes and remotes."
  (interactive)
  (vc-ops-root)
  (keymap-popup vc-ops-dispatch-map))

(provide 'vc-ops)
;;; vc-ops.el ends here
