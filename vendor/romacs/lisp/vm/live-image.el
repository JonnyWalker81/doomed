;;; live-image.el --- the session's live image  -*- lexical-binding: t -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Not in GNU (lane live-image).  A live image is this session's state,
;; copied at idle and written as an image (crates/romacs-vm/src/world/save.rs):
;; a worker adopts it in place of the world the session booted from, so
;; what the session loaded and set up, its children have too.
;;
;; When one is due is native (`Vm::live_image_due'): the session restored
;; from a world, idle for `romacs-live-image-idle-delay' seconds, and a
;; feature loaded since the last image.  The GUI's wait then waits for a
;; quiet moment, asks here where the image goes (`romacs--live-image-ask'),
;; and steps its pass; input, process output or a timer due abandons it.
;; A worker starts from the image unless what it requires names a feature
;; the image lacks (`romacs--live-image-for'); one that adopts it drops
;; what the session's process held (`romacs--live-image-adopted').
;;
;; A worker of the image has no compiled tree-sitter query: the copy keeps
;; a query's source and drops what it compiled to, so a tree-sitter mode's
;; first use there compiles its queries again.  Its parsers are deleted
;; ones, whose runtime parsers stayed in the session's process.

;;; Code:

(defvar romacs-live-image-idle-delay 5
  "Seconds of idleness after which the session copies itself into a live
image, when it loaded a feature since its last one; nil never does.  A copy
reads the whole heap, in steps short enough that a key is read at once,
and writes it to `romacs-live-image-directory' from another thread.")

(defvar romacs-live-image-directory nil
  "Where the session's live image is written, one at a time; nil for
\"romacs-UID/live-images\" in /dev/shm, which is in memory, else
\"romacs/live-images\" in the user's state directory (XDG_STATE_HOME, else
~/.local/state).  An image serves only the session that wrote it: it is
never synced, and the session removes it as it ends.  The directory is
made private (0700), and one that another user could change is refused.")

(defvar romacs--live-image-asked-features nil
  "The features when the last pass was asked for: the next image's.")

(defvar romacs--live-image-features nil
  "The last live image's generation and its features, (GENERATION . FEATURES).")

(defvar romacs--live-image-refused nil
  "The generation of a live image a worker could not adopt
\(`romacs--isolate-forget-world'): no worker starts from it again.")

(defun romacs--live-image-directory ()
  "Where live images go: `romacs-live-image-directory', or its default."
  (cond (romacs-live-image-directory)
        ((file-directory-p "/dev/shm") (format "/dev/shm/romacs-%d/live-images" (user-uid)))
        (t (expand-file-name "romacs/live-images"
                             (or (getenv "XDG_STATE_HOME") (expand-file-name "~/.local/state"))))))

(defun romacs--live-image-last ()
  "The session's last live image, as `romacs--live-image-state' says it
under :last: its :file, :at, :generation and :pass; nil before the
first.  Its features are noted in `romacs--live-image-features': those of
the pass asked for last, as no pass is asked for while one runs."
  (let ((last (plist-get (romacs--live-image-state) :last)))
    (when (and last (not (eql (car romacs--live-image-features) (plist-get last :generation))))
      (setq romacs--live-image-features (cons (plist-get last :generation) romacs--live-image-asked-features)))
    last))

(defun romacs--live-image-ask ()
  "Ask for the session's next live image, of `features' as they are now,
written to `romacs--live-image-directory' and derived from the world the
session restored.  The GUI's wait calls it once an image is due
\(`Vm::live_image_due') and the session is quiet, and begins its pass at
once.  The last image's features are noted first (`romacs--live-image-last')."
  (romacs--live-image-last)
  (setq romacs--live-image-asked-features (copy-sequence features))
  (romacs--live-image-start (romacs--live-image-directory) (cdr isolate-world))
  t)

(defun romacs--live-image-for (require)
  "Whether a worker for REQUIRE's features may start from the session's
last live image: the session booted from a world, an image was written
\(`romacs--live-image-generation'), no worker refused it, and it holds
every feature REQUIRE names.  Nil otherwise: the worker starts from the
world.  Every spawn asks, so it reads no file and makes no list but once
an image, its features noted (`romacs--live-image-features')."
  (let ((generation (and (eq isolate-boot 'world) isolate-world (romacs--live-image-generation))))
    (when (and generation (not (eql generation romacs--live-image-refused)))
      (unless (eql generation (car romacs--live-image-features))
        (setq romacs--live-image-features (cons generation romacs--live-image-asked-features)))
      (let ((held (cdr romacs--live-image-features)))
        (catch 'lacks
          (dolist (feature require t)
            (unless (memq feature held) (throw 'lacks nil))))))))

(declare-function auto-revert-notify-rm-watch "autorevert" ())

(defun romacs--live-image-adopted ()
  "In a worker restored from a live image: drop what the session's
process held and this one does not, once.  Its timers, which would run
here again; its exit hooks, which would save the session's files and stop
its servers from here; its buffers' auto-save files, which `kill-emacs'
or `do-auto-save' here would write over with the image's text; its
workers; its file watches; and its agent service, whose
sockets are the session's.  Its processes left the process list as the
image was restored, no sentinel run (`Vm::live_reinit')."
  (setq timer-list nil timer-idle-list nil kill-emacs-hook nil)
  (dolist (buffer (buffer-list))
    (with-current-buffer buffer
      (setq buffer-auto-save-file-name nil)
      (when (and (boundp 'auto-revert-notify-watch-descriptor)
                 (symbol-value 'auto-revert-notify-watch-descriptor))
        (set 'auto-revert-notify-watch-descriptor nil)
        (when (boundp 'auto-revert-notify-modified-p)
          (set 'auto-revert-notify-modified-p nil))
        (when (boundp 'auto-revert--lockout-timer)
          (set 'auto-revert--lockout-timer nil))
        (remove-hook 'kill-buffer-hook #'auto-revert-notify-rm-watch t))))
  (setq romacs--isolates nil romacs--isolate-inbox nil romacs--isolate-waiting nil
        romacs--isolate-deferred nil romacs--isolate-forks nil)
  (clrhash romacs--isolate-zygotes)
  (clrhash romacs--isolate-zygote-images)
  (setq romacs--inotify-watch-list nil)
  (when (boundp 'romacs--special-events)
    (set 'romacs--special-events
         (delq nil (mapcar (lambda (ev)
                             (unless (eq (car-safe ev) 'file-notify) ev))
                           (symbol-value 'romacs--special-events)))))
  (dolist (table '(file-notify-descriptors auto-revert--buffer-by-watch-descriptor))
    (when (and (boundp table) (hash-table-p (symbol-value table)))
      (clrhash (symbol-value table))))
  (dolist (variable '(file-notify--pending-rename auto-revert--polled
                      romacs-agent-service--listeners romacs-agent-service--peers))
    (when (boundp variable) (set variable nil))))

(provide 'live-image)

;;; live-image.el ends here
