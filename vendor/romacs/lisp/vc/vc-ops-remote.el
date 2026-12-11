;;; vc-ops-remote.el --- Fetching, pulling and pushing  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The fetch, pull and push popups.  A branch with no upstream yet is
;; pushed to a remote (the only one, else one read) and made to track it.
;; A push names the remote and its branch outright, the upstream's,
;; whatever the repository's push settings say.  A force push only ever
;; replaces the remote branch as last fetched, and its switch turns
;; itself off once used.  The backend never waits on a
;; password prompt: a remote asking for one fails and says so, its whole
;; output shown.

;;; Code:

(require 'vc-ops-core)

;;;; Fetch and pull

(keymap-popup-define vc-ops-fetch-map
  "Fetch"
  :group "Fetch"
  "f" ("From the upstream's remote" vc-ops-fetch)
  "a" ("From every remote" vc-ops-fetch-all)
  "p" ("Prune gone branches" :switch vc-ops-fetch-prune)
  :group ("Running" :if #'vc-ops-running-p)
  "k" ("Stop it" vc-ops-cancel))

(defun vc-ops-fetch ()
  "Fetch from the remote of the current branch's upstream, else the
default one; pruning gone branches when the popup's switch says so."
  (interactive)
  (vc-ops-act (vc-ops-root) "Fetching" "fetched" 'ops-fetch '(nil) (and vc-ops-fetch-prune '(:prune t)) t))

(defun vc-ops-fetch-all ()
  "Fetch from every remote; pruning gone branches when the popup's switch
says so."
  (interactive)
  (vc-ops-act (vc-ops-root) "Fetching every remote" "fetched every remote" 'ops-fetch '(nil)
              (append '(:all t) (and vc-ops-fetch-prune '(:prune t))) t))

(keymap-popup-define vc-ops-pull-map
  "Pull"
  :group "Pull"
  "F" ("From the upstream" vc-ops-pull)
  :group ("Running" :if #'vc-ops-running-p)
  "k" ("Stop it" vc-ops-cancel))

(defun vc-ops-pull ()
  "Pull the upstream into the current branch, rebasing or merging as the
repository is configured to."
  (interactive)
  (vc-ops-act (vc-ops-root) "Pulling" "pulled" 'ops-pull nil nil t))

;;;; Push

(keymap-popup-define vc-ops-push-map
  "Push"
  :group "Push"
  "P" ("To the upstream, set on first push" vc-ops-push)
  "t" ("Tags" vc-ops-push-tags)
  "f" ("Force with lease" :switch vc-ops-push-force)
  :group ("Running" :if #'vc-ops-running-p)
  "k" ("Stop it" vc-ops-cancel))

(defun vc-ops--push-remote (remotes)
  "The remote a branch with no upstream goes to: the only one of REMOTES,
else one read; nil when there are none."
  (if (cdr remotes) (completing-read "Push to remote: " remotes nil t nil nil (car (member "origin" remotes)))
    (car remotes)))

(defun vc-ops--push-step (root force finish)
  "Push ROOT's branch: to its upstream, else to a remote it then tracks;
with FORCE, only over the upstream as last fetched.  Then FINISH."
  (vc-ops-step
   finish root 'ops-branches
   (vc-ops-then
    finish
    (lambda (value)
      (let* ((branch (vc-ops-current-branch value)) (name (plist-get branch :name)))
        (cond ((not branch) (funcall finish "Not on a branch"))
              ((plist-get branch :upstream) (vc-ops-step finish root 'ops-push name finish :force force))
              ((null (plist-get value :remotes)) (funcall finish "No remote to push to"))
              (force (funcall finish (format "%s has no upstream to force over; push it plainly first" name)))
              (t (run-at-time 0 nil
                              (lambda ()
                                (vc-ops-guard finish
                                  (vc-ops-step finish root 'ops-push name finish
                                               :remote (vc-ops--push-remote (plist-get value :remotes)))))))))))))

(defun vc-ops-push ()
  "Push the current branch to its upstream; a branch with none yet goes
to a remote of the same name and tracks it from then on.  With the
popup's force switch, the remote branch is replaced only if it is as
last fetched; the switch then turns off."
  (interactive)
  (let ((root (vc-ops-root)) (force vc-ops-push-force))
    (setq vc-ops-push-force nil)
    (vc-ops-run root (if force "Force pushing" "Pushing") (if force "force pushed" "pushed")
                (lambda (finish) (vc-ops--push-step root force finish))
                t)))

(defun vc-ops-push-tags (remote)
  "Push every tag to REMOTE."
  (interactive (list (vc-ops-read "Push tags to remote: " 'ops-branches
                                  (lambda (value) (plist-get value :remotes)) "origin")))
  (vc-ops-act (vc-ops-root) (format "Pushing tags to %s" remote) (format "pushed tags to %s" remote)
              'ops-push-tags (list remote) nil t))

(provide 'vc-ops-remote)
;;; vc-ops-remote.el ends here
