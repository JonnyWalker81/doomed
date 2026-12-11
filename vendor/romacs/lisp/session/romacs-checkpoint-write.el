;;; romacs-checkpoint-write.el --- Unsaved buffers written to a checkpoint  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; While `romacs-checkpoint-mode' (romacs-checkpoint.el) is on, an idle
;; session writes the buffers holding unsaved typed text to a checkpoint
;; of its own: a schema-1 session image (warm-restart.el's records,
;; written by `romacs--session-image-write', whole or not at all), with a
;; `:checkpoint' plist naming the process that wrote it.  It replaces
;; auto-save files: one private file per session, under the warm-restart
;; directory's checkpoints/, rewritten only when a buffer's text changed,
;; and deleted when no unsaved text is left, when the mode is turned off,
;; and when the session ends with its text saved, let go when asked, or
;; carried by a planned restart.  An end nobody confirmed (a signal, a
;; logout) writes it afresh and keeps it, as GNU auto-saves then.
;;
;; What warm restart leaves out never reaches a checkpoint: decrypted and
;; memory-only text (warm-restart-kept-out.el), buffers a
;; `warm-restart-blocker-functions' entry blocks (an unsaved
;; password-store entry), and secrets, which are starred.  The scan asks
;; no file name handler (a remote file's) anything; warm-restart.el loads
;; only once a buffer may hold unsaved text.  A checkpoint is written only
;; into a private directory of this user's.
;; ledger/divergences VM2-SESSION-IMAGE.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'warm-restart-kept-out)

(declare-function romacs--session-image-write "session_image.rs" (file form buffers))
(declare-function warm-restart-unsaved-p "warm-restart" ())
(declare-function warm-restart--blocker "warm-restart" ())
(declare-function warm-restart--classify "warm-restart" ())
(declare-function warm-restart--buffer-id "warm-restart" ())
(declare-function warm-restart--record-or-companion "warm-restart" (entry blobs))
(declare-function warm-restart--name-companions "warm-restart" (records))
(declare-function warm-restart--based "warm-restart" (records))
(declare-function warm-restart--print "warm-restart" (form))
(defvar warm-restart-directory)
(defvar warm-restart-exclude-reason)
(defvar warm-restart-blocker-functions)
(defvar warm-restart--schema)
(defvar warm-restart--staging)
(defvar warm-restart--libraries)
(defvar romacs-server-name)
(defvar romacs-keeper-restarting)

;;;; Options

(defgroup romacs-checkpoint nil
  "Unsaved buffers checkpointed while idle, and recovered after a crash."
  :group 'environment)

(defcustom romacs-checkpoint-idle-delay 15
  "Seconds of idleness after which the unsaved buffers are checkpointed.
Takes effect when `romacs-checkpoint-mode' is next turned on."
  :type 'number)

(defcustom romacs-checkpoint-directory nil
  "Directory of checkpoints; nil means checkpoints/ in the warm-restart directory."
  :type '(choice (const nil) directory))

(defcustom romacs-checkpoint-auto-recover t
  "Non-nil means a starting session recovers stale checkpoints itself.
nil means it only says that there are some, and which commands recover
or discard them."
  :type 'boolean)

(defcustom romacs-checkpoint-undo-limit 2000
  "Undo entries a checkpoint keeps of each buffer, the newest; nil keeps all."
  :type '(choice (const :tag "Unlimited" nil) natnum))

;;;; State

(defvar romacs-checkpoint--owner-pid nil
  "The process the state below belongs to: a child forked from this one,
or a session adopting its image, starts afresh (`romacs-checkpoint--own').")

(defvar romacs-checkpoint--token nil
  "What tells this process from an earlier one with its pid: its start time.")

(defvar romacs-checkpoint--file nil
  "This session's checkpoint, while it has one on disk.")

(defvar romacs-checkpoint--last-signature nil
  "The signature (`romacs-checkpoint--signature') of the last checkpoint.")

(defvar romacs-checkpoint--last-ids nil
  "The ids of the buffers the last checkpoint holds, as written.")

(defvar romacs-checkpoint--timer nil "The idle timer writing checkpoints.")

(defvar romacs-checkpoint--exit-confirmed nil
  "Non-nil when the user confirmed the session's end, letting its unsaved
text go: bound around `kill-emacs' by `save-buffers-kill-emacs' once
every question was answered, and by the server's stop.  The GUI's quit,
which runs no `kill-emacs-hook', deletes the checkpoint itself
\(`romacs-gui-quit-confirmed').")

;;;; Pure decisions

(defun romacs-checkpoint--signature (keys)
  "KEYS, each (ID TICK FILE NAME) of a buffer, sorted by ID."
  (sort (copy-sequence keys) (lambda (a b) (string< (car a) (car b)))))

(defun romacs-checkpoint--decide (entries last-signature file-exists)
  "What a checkpoint of ENTRIES, a signature, should do: `skip', `clear' or
`write'.  LAST-SIGNATURE is the last checkpoint's; FILE-EXISTS non-nil
when this session has a checkpoint on disk."
  (cond ((null entries) (if (or last-signature file-exists) 'clear 'skip))
        ((and file-exists (equal entries last-signature)) 'skip)
        (t 'write)))

(defun romacs-checkpoint--exit-action (unsaved confirmed restarting)
  "What a session's end does with its checkpoint: `clear' when no UNSAVED
text is left, the user CONFIRMED the exit, or a planned restart
\(RESTARTING) carries the text in its image; else `keep', as after a
signal, a logout or a bare `kill-emacs'."
  (if (or (not unsaved) confirmed restarting) 'clear 'keep))

(defun romacs-checkpoint--bounded-undo (list limit)
  "LIST's first LIMIT entries, as (ENTRIES . CUT), CUT non-nil when some
were left: an undo list kept to LIMIT.  A nil LIMIT keeps all."
  (if (and limit (consp list) (consp (nthcdr limit list)))
      (cons (take limit list) t)
    (cons list nil)))

(defun romacs-checkpoint--private-attrs-p (attrs modes uid expect-dir)
  "Non-nil when ATTRS, `file-attributes' of a path not followed through a
symlink, and MODES, its permission bits, say a private one of user UID:
a directory when EXPECT-DIR, else a regular file, owned by UID, with no
permission for group or others."
  (and attrs (integerp modes)
       (eq (file-attribute-type attrs) (and expect-dir t))
       (eql (file-attribute-user-id attrs) uid)
       (zerop (logand modes #o077))))

(defun romacs-checkpoint--parse-stat (text)
  "The state and start time in TEXT, a /proc/PID/stat line, as
\(:state STATE :start TICKS), or nil."
  (when-let* ((close (and (stringp text) (cl-position ?\) text :from-end t)))
              (fields (split-string (substring text (1+ close)))))
    (list :state (nth 0 fields) :start (nth 19 fields))))

;;;; This process

(defun romacs-checkpoint--read-file (file)
  "FILE's text, or nil when it cannot be read."
  (ignore-errors (with-temp-buffer (insert-file-contents file) (buffer-string))))

(defun romacs-checkpoint--proc-start (pid)
  "PID's start time in clock ticks since boot, as a string, or nil."
  (plist-get (romacs-checkpoint--parse-stat (romacs-checkpoint--read-file (format "/proc/%d/stat" pid))) :start))

(defun romacs-checkpoint--boot-id ()
  "This boot's id, or nil."
  (when-let* ((id (romacs-checkpoint--read-file "/proc/sys/kernel/random/boot_id"))) (string-trim id)))

(defun romacs-checkpoint--own ()
  "Make the state this process's: a process other than the one that wrote
it (a fork, an adopted image) forgets the other's checkpoint, never
writing or deleting it, and takes a token of its own."
  (unless (eql romacs-checkpoint--owner-pid (emacs-pid))
    (setq romacs-checkpoint--owner-pid (emacs-pid)
          romacs-checkpoint--token (or (romacs-checkpoint--proc-start (emacs-pid))
                                       (format "t%sr%d" (format-time-string "%s") (random 1000000)))
          romacs-checkpoint--file nil
          romacs-checkpoint--last-signature nil
          romacs-checkpoint--last-ids nil)))

(defun romacs-checkpoint--meta ()
  "The `:checkpoint' plist naming this process."
  (list :version 1 :pid (emacs-pid) :proc-start (romacs-checkpoint--proc-start (emacs-pid))
        :boot-id (romacs-checkpoint--boot-id) :host (system-name)
        :server (bound-and-true-p romacs-server-name) :created-at (float-time)))

(defun romacs-checkpoint--base-directory ()
  "The warm-restart directory, computed without loading warm-restart.el."
  (file-name-as-directory
   (expand-file-name (or (bound-and-true-p warm-restart-directory)
                         (expand-file-name "romacs/warm-restart/" (or (getenv "XDG_STATE_HOME") "~/.local/state"))))))

(defun romacs-checkpoint--directory ()
  "The checkpoint directory (`romacs-checkpoint-directory')."
  (file-name-as-directory
   (expand-file-name (or romacs-checkpoint-directory
                         (expand-file-name "checkpoints/" (romacs-checkpoint--base-directory))))))

(defun romacs-checkpoint--private-p (path expect-dir)
  "Non-nil when PATH is this user's private directory (EXPECT-DIR) or
regular file, no symlink (`romacs-checkpoint--private-attrs-p')."
  (let ((name (directory-file-name path)))
    (and (not (file-symlink-p name))
         (romacs-checkpoint--private-attrs-p (file-attributes name) (file-modes name 'nofollow)
                                             (user-uid) expect-dir))))

(defun romacs-checkpoint--trusted-dir-p (directory)
  "Non-nil when DIRECTORY is this user's own, private and no symlink."
  (romacs-checkpoint--private-p directory t))

(defun romacs-checkpoint--trusted-file-p (file)
  "Non-nil when FILE is this user's own regular file, private and no symlink."
  (romacs-checkpoint--private-p file nil))

(defun romacs-checkpoint--own-file ()
  "This session's checkpoint file, its directory made private when new.
Signal an error when the directory is not this user's private one."
  (let ((directory (romacs-checkpoint--directory)))
    (unless (file-exists-p directory) (with-file-modes #o700 (make-directory directory t)))
    (unless (romacs-checkpoint--trusted-dir-p directory)
      (error "Not writing a checkpoint: %s is not a private directory of yours" directory))
    (expand-file-name (format "checkpoint-%d-%s.image" (emacs-pid) romacs-checkpoint--token) directory)))

;;;; Which buffers

(defun romacs-checkpoint--candidate-p (buffer)
  "Non-nil when BUFFER may hold unsaved typed text, checked in memory only:
modified, not internal, and visiting a file or writable."
  (and (buffer-modified-p buffer)
       (not (string-prefix-p " " (buffer-name buffer)))
       (or (buffer-local-value 'buffer-file-name buffer)
           (not (buffer-local-value 'buffer-read-only buffer)))))

(defun romacs-checkpoint--blocked (buffer)
  "Why a `warm-restart-blocker-functions' entry blocks BUFFER, or nil."
  (with-current-buffer buffer
    (condition-case err (warm-restart--blocker)
      (error (format "its blocker failed: %s" (error-message-string err))))))

(defun romacs-checkpoint--kept-out (buffer)
  "Why BUFFER's own text stays out of every checkpoint, or nil: no image
holds it (`warm-restart-kept-out-reason'), `warm-restart-exclude-reason'
says why, or it edits a password-store entry."
  (with-current-buffer buffer
    (or (warm-restart-kept-out-reason)
        (and (bound-and-true-p warm-restart-exclude-reason) (format "%s" warm-restart-exclude-reason))
        (and (derived-mode-p 'romacs-pass-edit-mode) "an unsaved password-store entry"))))

(defun romacs-checkpoint--excluded (buffer)
  "Why BUFFER's text never goes in a checkpoint, or nil: it or its base
buffer is kept out (`romacs-checkpoint--kept-out') or blocked."
  (let ((base (or (buffer-base-buffer buffer) buffer)))
    (or (romacs-checkpoint--kept-out buffer)
        (romacs-checkpoint--blocked buffer)
        (and (not (eq base buffer))
             (or (romacs-checkpoint--kept-out base) (romacs-checkpoint--blocked base))))))

(defun romacs-checkpoint--assess (buffer)
  "BUFFER's part in a checkpoint: (entry . PLAN-ENTRY), carried as
`warm-restart-plan' lays an entry out; (lost . NOTE), an unsaved buffer
it leaves out; or nil."
  (when (with-current-buffer buffer (warm-restart-unsaved-p))
    (let ((why (romacs-checkpoint--excluded buffer))
          (class (with-current-buffer buffer (warm-restart--classify))))
      (cond (why (cons 'lost (list :buffer (buffer-name buffer) :reason why :unsaved t)))
            ((memq (car class) '(file text))
             (cons 'entry (list :name (buffer-name buffer) :strategy (car class) :reason (cdr class)
                                :modified t :unsaved t :buffer buffer)))
            ;; Its base buffer carries its text.
            ((eq (car class) 'indirect) nil)
            (class (cons 'lost (list :buffer (buffer-name buffer) :reason (cdr class) :unsaved t)))))))

(defun romacs-checkpoint--scan ()
  "The unsaved buffers, as (:entries PLAN-ENTRIES :lost NOTES).
warm-restart.el loads only when a buffer may hold unsaved text."
  (let ((candidates (seq-filter #'romacs-checkpoint--candidate-p (buffer-list))) entries lost)
    (when candidates
      (require 'warm-restart)
      (dolist (buffer candidates)
        (pcase (romacs-checkpoint--assess buffer)
          (`(entry . ,entry) (push entry entries))
          (`(lost . ,note) (push note lost)))))
    (list :entries (nreverse entries) :lost (nreverse lost))))

(defun romacs-checkpoint--keys (entries)
  "The signature of plan ENTRIES: each buffer's id, text tick, file and name."
  (romacs-checkpoint--signature
   (mapcar (lambda (entry)
             (with-current-buffer (plist-get entry :buffer)
               (list (warm-restart--buffer-id) (buffer-chars-modified-tick)
                     buffer-file-name (buffer-name))))
           entries)))

;;;; Writing

(defun romacs-checkpoint--local-p (file)
  "Non-nil when no file name handler serves FILE's attributes (a remote
file's would): asked without calling one."
  (not (or (find-file-name-handler file 'file-attributes)
           (find-file-name-handler file 'verify-visited-file-modtime))))

(defun romacs-checkpoint--disk-meta (record)
  "RECORD with `:disk-meta' (:size SIZE :inode INODE), the current buffer's
local file as it was read, when its modification time still matches:
the baseline a recovery checks the file against."
  (let* ((file (plist-get record :file))
         (attributes (and file (eq (plist-get record :strategy) 'file) (romacs-checkpoint--local-p file)
                          (verify-visited-file-modtime (current-buffer)) (file-attributes file))))
    (if (not attributes)
        record
      (plist-put record :disk-meta (list :size (file-attribute-size attributes)
                                         :inode (file-attribute-inode-number attributes))))))

(defun romacs-checkpoint--record (entry blobs)
  "Plan ENTRY's image record (`warm-restart--record-or-companion'), its undo
kept to `romacs-checkpoint-undo-limit', `:undo-cut' when it was cut, and
its file's `romacs-checkpoint--disk-meta'."
  (with-current-buffer (plist-get entry :buffer)
    (pcase-let ((`(,undo . ,cut) (romacs-checkpoint--bounded-undo buffer-undo-list romacs-checkpoint-undo-limit)))
      (let ((record (let ((buffer-undo-list undo)) (warm-restart--record-or-companion entry blobs))))
        (if (plist-member record :lost)
            record
          (romacs-checkpoint--disk-meta (if cut (plist-put record :undo-cut t) record)))))))

(defun romacs-checkpoint--form (records lost meta)
  "A schema-1 image form of RECORDS, naming the buffers LOST left out and
the process META describes: no window, no global, no part."
  (list :schema warm-restart--schema :pid (emacs-pid) :created (format-time-string "%FT%T%z")
        :transcripts t :emacs-version emacs-version :checkpoint meta
        :buffers (cl-remove-if (lambda (r) (plist-member r :lost)) records)
        :frames nil :parts nil
        :lost (append lost (cl-loop for r in records when (plist-member r :lost)
                                    collect (list :buffer (plist-get r :lost) :reason (plist-get r :reason))))))

(defun romacs-checkpoint--write-image (file scan)
  "Write SCAN's buffers to FILE, whole or not at all; the ids of the
buffers it holds."
  (let ((blobs (cons 0 nil)) (warm-restart--staging (list nil))
        (warm-restart--libraries (make-hash-table :test #'eq)))
    (unwind-protect
        (let* ((named (warm-restart--name-companions
                       (mapcar (lambda (entry) (romacs-checkpoint--record entry blobs)) (plist-get scan :entries))))
               (records (warm-restart--based (car named))))
          (romacs--session-image-write
           file (warm-restart--print (romacs-checkpoint--form records (plist-get scan :lost) (romacs-checkpoint--meta)))
           (nreverse (cdr blobs)))
          (cl-loop for record in records unless (plist-member record :lost) collect (plist-get record :id)))
      (mapc #'kill-buffer (car warm-restart--staging)))))

(defun romacs-checkpoint--clear ()
  "Delete this session's checkpoint, if it has one."
  (romacs-checkpoint--own)
  (when romacs-checkpoint--file
    (ignore-error file-missing (delete-file romacs-checkpoint--file))
    (setq romacs-checkpoint--file nil))
  (setq romacs-checkpoint--last-signature nil romacs-checkpoint--last-ids nil))

;;;###autoload
(defun romacs-checkpoint-now ()
  "Checkpoint the buffers holding unsaved text now, unless nothing changed.
Write this session's checkpoint when an unsaved buffer's text changed
since the last one, delete it when none is left, and do nothing
otherwise.  Return (:status written, cleared or skipped :file FILE
:buffers COUNT :ids IDS), IDS those of the buffers the checkpoint on
disk holds."
  (interactive)
  (romacs-checkpoint--own)
  (let* ((scan (romacs-checkpoint--scan))
         (signature (and (plist-get scan :entries) (romacs-checkpoint--keys (plist-get scan :entries))))
         (action (romacs-checkpoint--decide signature romacs-checkpoint--last-signature
                                            (and romacs-checkpoint--file t)))
         (count (length (plist-get scan :entries))))
    (pcase action
      ('clear (romacs-checkpoint--clear) (list :status 'cleared :file nil :buffers 0 :ids nil))
      ('skip (list :status 'skipped :file romacs-checkpoint--file :buffers count :ids romacs-checkpoint--last-ids))
      (_ (let* ((file (romacs-checkpoint--own-file)) (ids (romacs-checkpoint--write-image file scan)))
           (setq romacs-checkpoint--file file romacs-checkpoint--last-signature signature
                 romacs-checkpoint--last-ids ids)
           (list :status 'written :file file :buffers count :ids ids))))))

(defun romacs-checkpoint--on-idle ()
  "Checkpoint from the idle timer, unless a key, a prompt or a recursive
edit waits."
  (unless (or noninteractive (input-pending-p) (> (minibuffer-depth) 0) (> (recursion-depth) 0))
    (with-demoted-errors "Checkpoint not written: %S" (romacs-checkpoint-now))))

(defun romacs-checkpoint--at-exit ()
  "On `kill-emacs-hook': delete this session's checkpoint when its text is
saved, let go or carried (`romacs-checkpoint--exit-action'); else write
it afresh and keep it for the next session to recover."
  (romacs-checkpoint--own)
  (with-demoted-errors "Checkpoint at exit: %S"
    (pcase (romacs-checkpoint--exit-action (plist-get (romacs-checkpoint--scan) :entries)
                                           romacs-checkpoint--exit-confirmed
                                           (bound-and-true-p romacs-keeper-restarting))
      ('clear (romacs-checkpoint--clear))
      (_ (romacs-checkpoint-now)))))

(defun romacs-checkpoint--after-save ()
  "Delete this session's checkpoint once a save leaves no unsaved buffer."
  (romacs-checkpoint--own)
  (when (and romacs-checkpoint--file
             (null (plist-get (romacs-checkpoint--scan) :entries)))
    (romacs-checkpoint--clear)))

(provide 'romacs-checkpoint-write)
;;; romacs-checkpoint-write.el ends here
