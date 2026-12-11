;;; romacs-agent-store.el --- Per-session queued prompts and the old SQLite store, read  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Per-session atomic JSON persistence (`DIR/queued.json') for queued user
;; drafts (with one-time lazy migration from the legacy SQLite `queued'
;; table), the agents' `sessions.sqlite' opened to read (an earlier build's
;; store, which nothing writes now: romacs-agent-events.el reads the
;; records it holds), plus pure row-tuple helpers over the 23-element rows
;; returned by `romacs-agent-index'.

;;; Code:

(require 'cl-lib)
(require 'romacs-agent)

(declare-function romacs--agent-owner-lock "crates/romacs-vm/src/prims/agent_log.rs" (root action))

(defun romacs-agent-store--ensure-owner ()
  "Acquire exclusive ownership of `STATE-ROOT/owner.lock' if free.
Return non-nil when held by this process."
  (romacs--agent-owner-lock (romacs-agent--state-root) 'acquire))

(defun romacs-agent-store--require-owner ()
  "Ensure this process owns `STATE-ROOT/owner.lock', or signal an error."
  (or (romacs-agent-store--ensure-owner)
      (error "Agents state root is owned by another process (owner.lock held): %s"
             (romacs-agent--state-root))))

(defun romacs-agent-store--release-owner ()
  "Release this process's exclusive lock on `STATE-ROOT/owner.lock'."
  (romacs--agent-owner-lock (romacs-agent--state-root) 'release))

(defvar romacs-agent-store--db nil
  "The store opened to read, as (IDENTITY . DB), or nil: IDENTITY the
file it is (`romacs-agent-store--identity').")

(defun romacs-agent-store--file ()
  "Path to the shared SQLite file under the agents' state root."
  (expand-file-name "sessions.sqlite" (romacs-agent--state-root)))

(define-error 'romacs-agent-store-unread "The agents' store could not be read")

(defun romacs-agent-store--identity (file)
  "FILE as the file it is now: the path it resolves to, and that file's
device and inode, or nil when it is not there.  A file put in its place
under the same name, or behind the same link, is another."
  (let ((true (file-truename file)))
    (when-let* ((attributes (file-attributes true)))
      (list true (file-attribute-device-number attributes) (file-attribute-inode-number attributes)))))

(defun romacs-agent-store--open ()
  "The store of the current state root, opened to read, or nil when there
is none or this build has no SQLite; `romacs-agent-store-unread' when it
is there but cannot be opened: whose records it holds is not known.
Nothing makes or writes it now.  One opened is kept while it is the same
file (`romacs-agent-store--identity'): a file replaced or gone is let go."
  (let* ((file (romacs-agent-store--file))
         (identity (romacs-agent-store--identity file)))
    (if (and identity (equal (car romacs-agent-store--db) identity)) (cdr romacs-agent-store--db)
      (when (cdr romacs-agent-store--db) (ignore-errors (sqlite-close (cdr romacs-agent-store--db))))
      (setq romacs-agent-store--db nil)
      (when (and (fboundp 'sqlite-available-p) (sqlite-available-p) identity)
        (condition-case err
            (let ((db (or (sqlite-open file t) (error "Cannot open it"))))
              (sqlite-pragma db "busy_timeout = 200")
              (setq romacs-agent-store--db (cons identity db))
              db)
          (error (signal 'romacs-agent-store-unread (list file (error-message-string err)))))))))

(defun romacs-agent-store--version ()
  "What tells the store's files as they are now, or nil when there is
none: the path it resolves to, its device and inode, and its and its
write-ahead log's size and time of change.  Nothing writes it now; a
test's writer changes it."
  (let ((file (file-truename (romacs-agent-store--file))))
    (when-let* ((main (file-attributes file)))
      (list file (file-attribute-device-number main) (file-attribute-inode-number main)
            (file-attribute-size main) (file-attribute-modification-time main)
            (when-let* ((wal (file-attributes (concat file "-wal"))))
              (cons (file-attribute-size wal) (file-attribute-modification-time wal)))))))

(defvar romacs-agent-store--id-sets nil
  "The sessions each old table of the store has, read once for each
version of it (`romacs-agent-store--version'): an alist of TABLE to
\(VERSION . SET), SET a table of ids, or nil when it has no TABLE.")

(defun romacs-agent-store--ids-in (table)
  "The sessions the store's TABLE (a symbol: `imported', `queued') has
rows of, as a table of ids, read in one query for each version of its
files; nil with no store, no SQLite or no TABLE in it.  Signals
`romacs-agent-store-unread' when it is there but cannot be read."
  (when-let* ((version (romacs-agent-store--version))
              ((and (fboundp 'sqlite-available-p) (sqlite-available-p))))
    (let ((kept (alist-get table romacs-agent-store--id-sets)))
      (if (equal (car kept) version) (cdr kept)
        (let ((set (romacs-agent-store--read-ids table)))
          (setf (alist-get table romacs-agent-store--id-sets) (cons version set))
          set)))))

(defun romacs-agent-store--read-ids (table)
  "The sessions the store's TABLE has rows of, as a table, or nil when it
has no TABLE; `romacs-agent-store-unread' when it cannot be read."
  (condition-case err
      (let ((db (or (romacs-agent-store--open) (error "Cannot open it"))))
        (when (sqlite-select db "select 1 from sqlite_master where type = 'table' and name = ?" (list (symbol-name table)))
          (let ((set (make-hash-table :test #'equal)))
            (dolist (row (sqlite-select db (format "select distinct session from %s" table)))
              (puthash (car row) t set))
            set)))
    (romacs-agent-store-unread (signal (car err) (cdr err)))
    (error (signal 'romacs-agent-store-unread (list (romacs-agent-store--file) (error-message-string err))))))

(defun romacs-agent-store--last-seq (journal &optional end)
  "The seq of JOURNAL's last record, or of its last before byte END, read
from the bytes before alone, or nil."
  (let ((size (or end (file-attribute-size (file-attributes journal)))))
    (when (and size (> size 0))
      (with-temp-buffer
        (set-buffer-multibyte nil)
        (insert-file-contents-literally journal nil (max 0 (- size 65536)) size)
        (goto-char (point-max))
        ;; A record's line ends with its seq and time, or starts with its
        ;; seq: whichever the last line does.
        (and (re-search-backward "\"seq\":\\([0-9]+\\),\"t\":[-+.0-9eE]+}$\\|^{\"seq\":\\([0-9]+\\)," nil t)
             (string-to-number (or (match-string 1) (match-string 2))))))))

;;; Pure 23-element session row projection helpers

(defun romacs-agent-store-row-parent (row)
  "The id of the session that delegated the one ROW is, or nil."
  (nth 7 row))

(defun romacs-agent-store--row-of (row)
  "The `romacs-agent' record constructed from session ROW alone."
  (pcase-let* ((`(,id ,dir ,harness ,provider ,model ,title ,cwd ,parent ,state ,last ,cost ,input ,done ,seen ,settled
                  ,effort ,plan ,mode ,used ,window ,resume ,failed ,offer . ,_)
                row)
               (harness (intern (if (and (stringp harness) (not (string-empty-p harness))) harness "unknown"))))
    (romacs-agent--make :id id :dir dir :harness harness :provider provider :model model
                        :title title :cwd cwd
                        :options (append (and parent (list :parent parent)) (and effort (list :effort effort))
                                         (and (eql plan 1) (list :plan t)) (and resume (list :resume-at resume)))
                        :state (intern (or state "detached")) :last-time last :cost cost
                        :input-seq input :done-seq (or done 0) :seen-seq seen :settled-seq settled
                        :failed (eql failed 1) :permission-mode mode :context-used used
                        :context-window window :plan-offer offer)))

(defun romacs-agent-store--row-settled-p (row)
  "Whether 23-element ROW is settled."
  (when-let* ((settled (nth 14 row)))
    (or (eql settled romacs-agent--inactive-settlement)
        (>= settled (max (or (nth 11 row) 0) (or (nth 12 row) 0))))))

;;; Messages waiting in a session's queue (romacs#287)

(defun romacs-agent-store--queued-file (id)
  "Path to session ID's kept queued messages file (`DIR/queued.json')."
  (expand-file-name "queued.json" (expand-file-name id (romacs-agent--state-root))))

(defun romacs-agent-store--item-object (item)
  "Encode queued ITEM as a JSON-serializable hash table."
  (romacs-mcp--object "id" (romacs-agent-item-id item)
                      "position" (romacs-agent-item-position item)
                      "text" (romacs-agent-item-text item)
                      "images" (vconcat (romacs-agent-item-images item))
                      "messages" (vconcat (mapcar #'romacs-agent--message-json (romacs-agent-item-messages item)))
                      "own" (or (romacs-agent-item-own item) :null)
                      "user" (if (romacs-agent-item-user item) t :false)))

(defun romacs-agent-store--item-from-object (id position object)
  "Decode a queued item from ID, POSITION, and parsed JSON OBJECT strictly."
  (let ((text (gethash "text" object))
        (user (gethash "user" object))
        (own (gethash "own" object))
        (images (gethash "images" object))
        (messages (gethash "messages" object)))
    (unless (and (stringp id) (not (string-empty-p id)))
      (error "queued.json entry missing string id"))
    (unless (numberp position)
      (error "queued.json entry missing numeric position"))
    (unless (stringp text)
      (error "queued.json entry missing string text"))
    (unless (memq user '(t :false))
      (error "queued.json entry missing boolean user owner"))
    (unless (or (null own) (eq own :null) (stringp own))
      (error "queued.json entry has invalid own field"))
    (unless (or (null images) (vectorp images))
      (error "queued.json entry has invalid images field"))
    (unless (or (null messages) (vectorp messages))
      (error "queued.json entry has invalid messages field"))
    (romacs-agent-item text
                       :images (append images nil)
                       :messages (mapcar (lambda (kept)
                                           (let ((message (romacs-agent--message-of kept)))
                                             (if (equal (plist-get message :text) "")
                                                 (plist-put message :text nil)
                                               message)))
                                         messages)
                       :kind 'next :own (romacs-agent--value own)
                       :user (eq user t)
                       :id id :position position :kept t)))

(defun romacs-agent-store--queued-write-file (file items)
  "Atomically write ITEMS sorted by position to FILE (`DIR/queued.json')."
  (let ((sorted (sort (copy-sequence items)
                      (lambda (a b) (< (or (romacs-agent-item-position a) 0)
                                       (or (romacs-agent-item-position b) 0))))))
    (make-directory (file-name-directory file) t)
    (romacs-agent--write-json file (vconcat (mapcar #'romacs-agent-store--item-object sorted)))))

(defun romacs-agent-store--queued-read-file (id file)
  "Read and decode session ID's queued items from FILE.
Signals `romacs-agent-store-unread' if FILE cannot be read or parsed."
  (condition-case err
      (let ((raw (with-temp-buffer
                   (let ((coding-system-for-read 'utf-8)) (insert-file-contents file))
                   (json-parse-buffer :object-type 'hash-table :null-object :null :false-object :false))))
        (unless (vectorp raw)
          (error "queued.json is not a JSON array"))
        (let ((items (mapcar (lambda (obj)
                               (unless (hash-table-p obj) (error "queued.json entry is not an object"))
                               (romacs-agent-store--item-from-object
                                (gethash "id" obj) (gethash "position" obj) obj))
                             raw)))
          (sort items (lambda (a b) (< (or (romacs-agent-item-position a) 0)
                                       (or (romacs-agent-item-position b) 0))))))
    (error (signal 'romacs-agent-store-unread (list id (error-message-string err))))))

(defun romacs-agent-store--legacy-rows (table sql &optional args)
  "Query legacy SQLite TABLE with SQL and ARGS if `sessions.sqlite' has it.
Signals when it is there but cannot be read: what it holds is not taken
for nothing."
  (when (and (file-attributes (romacs-agent-store--file)) (fboundp 'sqlite-available-p) (sqlite-available-p))
    (let ((db (or (romacs-agent-store--open) (error "Cannot open legacy store %s" (romacs-agent-store--file)))))
      (when (sqlite-select db "select 1 from sqlite_master where type = 'table' and name = ?" (list table))
        (sqlite-select db sql args)))))

(defun romacs-agent-store--legacy-queued (id file)
  "Migrate legacy queued rows for session ID from `sessions.sqlite' into FILE
once, leaving the SQLite table untouched.  Acquires ownership first and
re-checks FILE under ownership so a stale snapshot never revives deleted rows.
A session the table has no rows of (`romacs-agent-store--ids-in') has
none to migrate: nothing more is asked, of SQLite or the lock."
  (condition-case err
      (when (and (file-attributes (romacs-agent-store--file))
                 (when-let* ((ids (romacs-agent-store--ids-in 'queued))) (gethash id ids)))
        (let ((owned (romacs-agent-store--ensure-owner)))
          (if (file-attributes file)
              (romacs-agent-store--queued-read-file id file)
            (let ((items (mapcar (lambda (row)
                                   (romacs-agent-store--item-from-object
                                    (nth 0 row) (nth 1 row) (json-parse-string (nth 2 row))))
                                 (romacs-agent-store--legacy-rows
                                  "queued" "select id, position, item from queued where session = ? order by position"
                                  (list id)))))
              (when (and items owned)
                (romacs-agent-store--queued-write-file file items))
              items))))
    (error (signal 'romacs-agent-store-unread (list id (error-message-string err))))))

(defun romacs-agent-store-queued (id)
  "The messages kept waiting for the session ID names, in order; none when
there are none.  Reads `DIR/queued.json'; when absent, migrates any legacy
rows from `sessions.sqlite' once.  Signals `romacs-agent-store-unread' on error."
  (let* ((file (romacs-agent-store--queued-file id))
         (exists (condition-case err (and (file-attributes file) t)
                   (error (signal 'romacs-agent-store-unread (list id (error-message-string err)))))))
    (if exists
        (romacs-agent-store--queued-read-file id file)
      (romacs-agent-store--legacy-queued id file))))

(defun romacs-agent-store--queued-mutate (id fn &optional done skip-when-missing)
  "Acquire `STATE-ROOT/owner.lock', load session ID's queued items under it,
transform via FN, and write atomically.  When SKIP-WHEN-MISSING is non-nil
and the state root does not exist yet, return `(ok t)' without creating it.
Calls DONE with `(ok t)' or `(error ERR)'."
  (let ((answer
         (if (and skip-when-missing (not (file-directory-p (romacs-agent--state-root))))
             '(ok t)
           (condition-case err
               (progn
                 (romacs-agent-store--require-owner)
                 (let* ((file (romacs-agent-store--queued-file id))
                        (items (romacs-agent-store-queued id))
                        (next (funcall fn items file)))
                   (unless (eq next :skip)
                     (romacs-agent-store--queued-write-file file next))
                   '(ok t)))
             (error (list 'error err))))))
    (when done (funcall done answer))
    answer))

(defun romacs-agent-store-queued-put (id item &optional done)
  "Keep ITEM, waiting in the queue of the session ID names, in `DIR/queued.json'."
  (romacs-agent-store--queued-mutate
   id
   (lambda (items _file)
     (let ((item-id (romacs-agent-item-id item)))
       (append (cl-remove-if (lambda (row) (equal (romacs-agent-item-id row) item-id)) items)
               (list item))))
   done))

(defun romacs-agent-store--queued-places (id places)
  "Move each kept item of session ID in PLACES, (ITEM-ID . POSITION), to its
new position in `DIR/queued.json'."
  (romacs-agent-store--queued-mutate
   id
   (lambda (items file)
     (if (and (null items) (not (file-exists-p file)))
         :skip
       (dolist (row items)
         (when-let* ((place (assoc (romacs-agent-item-id row) places)))
           (setf (romacs-agent-item-position row) (cdr place))))
       items))
   nil t))

(defun romacs-agent-store-queued-reorder (id items)
  "Move the kept entries of ITEMS for session ID to their current positions."
  (when items
    (romacs-agent-store--queued-places
     id (mapcar (lambda (item) (cons (romacs-agent-item-id item) (romacs-agent-item-position item))) items))))

(defun romacs-agent-store-queued-delete (id item-id &optional done)
  "Let go of kept message ITEM-ID of session ID in `DIR/queued.json'."
  (romacs-agent-store--queued-mutate
   id
   (lambda (items file)
     (let ((remaining (cl-remove-if (lambda (row) (equal (romacs-agent-item-id row) item-id)) items)))
       (if (or items (file-exists-p file)) remaining :skip)))
   done t))

(defun romacs-agent-store-queued-clear (id)
  "Let go of every message kept for session ID in `DIR/queued.json'."
  (romacs-agent-store--queued-mutate
   id (lambda (items file) (if (or items (file-exists-p file)) nil :skip)) nil t))

(defun romacs-agent-store--unsure-text (id title texts)
  "Warning message for task ID (TITLE) whose kept TEXTS could not be checked."
  (format "Messages queued for task %s (%s) may not have reached it, its records unread: %s.  They wait, unsent, for a later load that can tell whether they were; none is sent twice."
          id title (mapconcat (lambda (text) (format "%S" (car (split-string (or text "") "\n")))) texts ", ")))

(defun romacs-agent-store--sent-of (session kept)
  "What SESSION's records say of KEPT, messages kept for it, as
`romacs-agent--sent-queued' says."
  (let ((found (romacs-agent--sent-queued session (mapcar #'romacs-agent-item-id kept))))
    (when-let* ((unsure (cl-remove-if-not (lambda (item) (member (romacs-agent-item-id item) (cdr found))) kept)))
      (romacs-agent--raise session (list :type 'error :unsure t
                                         :text (romacs-agent-store--unsure-text
                                                (romacs-agent-id session) (romacs-agent-title session)
                                                (mapcar #'romacs-agent-item-text unsure)))))
    found))

(defun romacs-agent-store--requeue (session _manifest)
  "Restore queued messages for loaded SESSION, preserving order."
  (catch 'romacs-agent-store--unread
    (if (romacs-agent-cancelled session)
        (romacs-agent--clear-queue session)
      (let* ((waiting (romacs-agent-queue session))
             (ids (delq nil (mapcar #'romacs-agent-item-id waiting)))
             (kept (cl-remove-if (lambda (item) (member (romacs-agent-item-id item) ids))
                                 (condition-case err (romacs-agent-store-queued (romacs-agent-id session))
                                   (romacs-agent-store-unread
                                    (message "Romacs: %s's queued messages could not be read: %s"
                                             (romacs-agent-id session) (nth 2 err))
                                    (throw 'romacs-agent-store--unread nil)))))
             (found (and kept (romacs-agent-store--sent-of session kept))))
        (dolist (id (car found)) (romacs-agent-store-queued-delete (romacs-agent-id session) id))
        (setq kept (cl-remove-if (lambda (item) (or (member (romacs-agent-item-id item) (car found))
                                                    (member (romacs-agent-item-id item) (cdr found))))
                                 kept))
        (unless (or kept waiting (cdr found))
          (romacs-agent-mark (romacs-agent-id session) 'queued nil))
        (when kept
          (let ((order (let ((cut (1+ (or (cl-position-if #'romacs-agent-item-front waiting :from-end t) -1))))
                         (append (seq-take waiting cut) kept (seq-drop waiting cut)))))
            (setf (romacs-agent-queue session) nil (romacs-agent-queue-tail session) nil
                  (romacs-agent-queue-length session) 0)
            (when waiting
              (let ((place (- (apply #'min (mapcar #'romacs-agent-item-position order)) 1e-3)))
                (dolist (item order)
                  (setf (romacs-agent-item-position item) (setq place (+ place 1e-3))))
                (romacs-agent-store-queued-reorder (romacs-agent-id session)
                                                   (cl-remove-if-not #'romacs-agent-item-kept order))))
            (let ((romacs-agent--queue-quiet t))
              (dolist (item order) (romacs-agent--enqueue session item)))
            (romacs-agent--changed session))
          (romacs-agent--dispatch session)
          (when (cl-find romacs-agent--limit-continue kept :key #'romacs-agent-item-own :test #'equal)
            (romacs-agent--go-on session)))))))

(add-hook 'romacs-agent-loaded-functions #'romacs-agent-store--requeue)
;; A session with messages kept waiting is loaded as a restore runs.
(add-to-list 'romacs-agent-mark-kinds
             (cons 'queued (lambda (dir _manifest)
                             (condition-case nil
                                 (and (romacs-agent-store-queued (file-name-nondirectory (directory-file-name dir))) t)
                               (romacs-agent-store-unread t)))))

(provide 'romacs-agent-store)
;;; romacs-agent-store.el ends here
