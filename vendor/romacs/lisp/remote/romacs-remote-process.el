;;; romacs-remote-process.el --- Multiplexed remote processes and file watches -*- lexical-binding: t -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Bridges `process-file', `make-process', `start-file-process',
;; `shell-command', and `file-notify-*' over the single multiplexed
;; `romacs-remote' connection (zero extra SSH handshakes per subprocess).

;;; Code:

(require 'cl-lib)
(require 'subr-x)

(declare-function romacs--remote-exec "remote.rs" (dir program args &optional env stdin capture-stdout capture-stderr))
(declare-function romacs--remote-proc-spawn "remote.rs" (proc dir argv &optional env pty-cols pty-rows stderrproc))
(declare-function romacs--remote-watch-add "remote.rs" (filename &optional watch-attributes))
(declare-function romacs--remote-watch-rm "remote.rs" (conn-key watch-id))
(declare-function romacs--remote-drain-watches "remote.rs" ())
(declare-function romacs--proc-make "process.rs" (name))
(declare-function romacs--proc-set "process.rs" (proc slot value))

(defun romacs-remote--read-infile (infile)
  "Read local or remote INFILE as raw unibyte string, or return nil."
  (when infile
    (with-temp-buffer
      (set-buffer-multibyte nil)
      (insert-file-contents-literally infile)
      (buffer-string))))

(defun romacs-remote--insert-output (dest bytes)
  "Insert decoded BYTES into `process-file' destination DEST."
  (when (and dest (not (zerop (length bytes))))
    (let ((text (decode-coding-string bytes (or coding-system-for-read 'utf-8-unix))))
      (cond
       ((eq dest t) (insert text))
       ((or (bufferp dest) (stringp dest))
        (with-current-buffer (get-buffer-create dest) (insert text)))
       ((consp dest)
        (romacs-remote--insert-output (car dest) bytes))))))

(defun romacs-remote--write-stderr-dest (dest bytes)
  "Deliver stderr BYTES according to `process-file' BUFFER spec DEST."
  (when (and (consp dest) (cdr dest) (not (zerop (length bytes))))
    (let ((err-dest (cadr dest)))
      (cond
       ((eq err-dest t) (romacs-remote--insert-output (car dest) bytes))
       ((stringp err-dest)
        (let ((coding-system-for-write 'no-conversion))
          (write-region bytes nil err-dest nil 'silent)))))))

(defun romacs-remote--process-file (program &optional infile buffer display &rest args)
  "Handle `process-file' in a single multiplexed RPC without spawning SSH."
  (let* ((dir (expand-file-name default-directory))
         (stdin (romacs-remote--read-infile infile))
         (want-out (not (or (null buffer) (eql buffer 0))))
         (want-err (or (eq buffer t) (bufferp buffer) (stringp buffer)
                       (and (consp buffer) (not (null (cadr buffer))))))
         (res (romacs--remote-exec dir program args nil stdin want-out want-err))
         (status (nth 0 res))
         (stdout (nth 1 res))
         (stderr (nth 2 res)))
    (when want-out
      (romacs-remote--insert-output buffer stdout)
      (if (consp buffer)
          (romacs-remote--write-stderr-dest buffer stderr)
        (romacs-remote--insert-output buffer stderr)))
    (when display (redisplay))
    status))

(defun romacs-remote--setup-stderr-proc (name xstderr query-on-exit)
  "Build or validate `:stderr' pipe process XSTDERR for remote process NAME."
  (cond
   ((processp xstderr) xstderr)
   (xstderr
    (make-pipe-process :name (concat name " stderr")
                       :buffer (get-buffer-create xstderr)
                       :noquery (not query-on-exit)))))

(defun romacs-remote--make-process (&rest contact)
  "Handle `make-process' with `:file-handler' over the multiplexed remote link."
  (let* ((name (or (plist-get contact :name) "remote"))
         (buffer (plist-get contact :buffer))
         (buffer (and buffer (get-buffer-create buffer)))
         (command (plist-get contact :command))
         (noquery (plist-get contact :noquery))
         (conn-type (plist-get contact :connection-type))
         (use-pty (or (eq conn-type 'pty) (and (consp conn-type) (eq (car conn-type) 'pty))))
         (stderrproc (romacs-remote--setup-stderr-proc name (plist-get contact :stderr) (not noquery)))
         (proc (romacs--proc-make name)))
    (romacs--proc-set proc 'childp t)
    (romacs--proc-set proc 'type 'real)
    (romacs--proc-set proc 'buffer buffer)
    (romacs--proc-set proc 'sentinel (or (plist-get contact :sentinel) #'internal-default-process-sentinel))
    (romacs--proc-set proc 'filter (or (plist-get contact :filter) #'internal-default-process-filter))
    (romacs--proc-set proc 'command (copy-sequence command))
    (when noquery (romacs--proc-set proc 'kill-without-query t))
    (when stderrproc (romacs--proc-set proc 'stderrproc stderrproc))
    (when buffer
      (with-current-buffer buffer
        (set-marker (process-mark proc) (point-max))))
    (let ((coding (plist-get contact :coding)))
      (romacs--proc-set proc 'decode (if (consp coding) (car coding) (or coding coding-system-for-read 'utf-8-unix)))
      (romacs--proc-set proc 'encode (if (consp coding) (cdr coding) (or coding coding-system-for-write 'utf-8-unix))))
    (romacs--remote-proc-spawn proc (expand-file-name default-directory) command nil
                               (and use-pty 80) (and use-pty 24) stderrproc)
    proc))

(defun romacs-remote--start-file-process (name buffer program &rest program-args)
  "Handle `start-file-process' via `romacs-remote--make-process'."
  (romacs-remote--make-process
   :name name
   :buffer buffer
   :command (cons program program-args)
   :connection-type (if process-connection-type 'pty 'pipe)
   :file-handler t))

(defun romacs-remote--shell-command (command &optional output-buffer error-buffer)
  "Handle `shell-command' on a remote host via `romacs-remote--process-file'."
  (let* ((buf (or output-buffer (get-buffer-create "*Shell Command Output*")))
         (err-file (and error-buffer (make-temp-file "romacs-remote-err-"))))
    (unwind-protect
        (let ((status (with-current-buffer (get-buffer-create buf)
                        (erase-buffer)
                        (romacs-remote--process-file
                         "/bin/sh" nil (if err-file (list t err-file) t) nil "-c" command))))
          (when (and err-file (file-exists-p err-file) (> (file-attribute-size (file-attributes err-file)) 0))
            (with-current-buffer (get-buffer-create error-buffer)
              (erase-buffer)
              (insert-file-contents err-file)))
          (unless output-buffer (display-buffer buf))
          status)
      (when err-file (ignore-errors (delete-file err-file))))))

;;;; Remote file-notify bridge

(defvar romacs-remote--watches (make-hash-table :test #'equal)
  "Map from `(CONN-KEY . WATCH-ID)' to `(PREFIX . CALLBACK)'.")

(defvar romacs-remote--watch-timer nil
  "Idle/periodic timer draining remote inotify watch events.")

(defun romacs-remote--drain-watches ()
  "Dispatch queued remote `inotify' events to their Lisp callbacks."
  (dolist (ev (romacs--remote-drain-watches))
    (pcase-let* ((`(,key ,id ,local-path ,kind ,renamed-to) ev)
                 (desc (cons key id))
                 (entry (gethash desc romacs-remote--watches)))
      (when entry
        (let* ((prefix (car entry))
               (cb (cdr entry))
               (full (concat prefix local-path))
               (payload (if renamed-to
                            (list desc kind full (concat prefix renamed-to))
                          (list desc kind full))))
          (condition-case nil (funcall cb payload) (error nil)))))))

(defun romacs-remote--ensure-watch-timer ()
  "Ensure the remote file-watch drain timer is running."
  (unless (timerp romacs-remote--watch-timer)
    (setq romacs-remote--watch-timer
          (run-with-timer 0.15 0.15 #'romacs-remote--drain-watches))))

(defun romacs-remote--watch-add (file flags callback)
  "Register a remote `inotify' watch on FILE with FLAGS invoking CALLBACK."
  (let* ((expanded (expand-file-name file))
         (prefix (file-remote-p expanded))
         (desc (romacs--remote-watch-add expanded (memq 'attribute-change flags))))
    (puthash desc (cons prefix callback) romacs-remote--watches)
    (romacs-remote--ensure-watch-timer)
    desc))

(defun romacs-remote--watch-rm (descriptor)
  "Remove remote file watch DESCRIPTOR."
  (when (consp descriptor)
    (remhash descriptor romacs-remote--watches)
    (romacs--remote-watch-rm (car descriptor) (cdr descriptor))
    (when (and (zerop (hash-table-count romacs-remote--watches))
               (timerp romacs-remote--watch-timer))
      (cancel-timer romacs-remote--watch-timer)
      (setq romacs-remote--watch-timer nil))))

(defun romacs-remote--watch-valid-p (descriptor)
  "Return non-nil while remote file watch DESCRIPTOR is active."
  (not (null (gethash descriptor romacs-remote--watches))))

(provide 'romacs-remote-process)
;;; romacs-remote-process.el ends here
