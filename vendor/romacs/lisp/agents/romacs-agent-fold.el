;;; romacs-agent-fold.el --- Background journal folding and session loading -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Lazy session loading (`romacs-agent-load-session'), startup restoration,
;; quiet-session watching, and relay attachment.

;;; Code:

(require 'cl-lib)
(require 'json)
(require 'seq)
(require 'romacs-agent)
(require 'romacs-agent-kept)
(require 'romacs-agent-queue)

(defvar romacs-agent--fold-drivers nil
  "The driver sources the editor gives a background worker.")

(defun romacs-agent--fold-bindings (&optional harnesses)
  "This editor's values of the agents' options for worker VMs.
HARNESSES names the drivers the worker will use to decode records."
  (let ((options
         (cl-loop for (symbol kind) in (get 'romacs-agent 'custom-group)
                  when (and (eq kind 'custom-variable) (boundp symbol)
                            (let ((value (symbol-value symbol))) (not (and (functionp value) (not (symbolp value))))))
                  collect (cons symbol (symbol-value symbol)))))
    (if harnesses
        (cons (cons 'romacs-agent--fold-drivers (romacs-agent--driver-sources harnesses)) options)
      options)))

;;;###autoload
(defvar romacs-agent-restored-hook nil
  "Run after `romacs-agent-restore' has loaded every recorded session.")

(defvar romacs-agent-loaded-functions nil
  "Functions called with each session a server loads and its manifest (a
hash table), once it is known: what is kept there besides the session's
own fields is taken back.")

(defvar romacs-agent--restored nil
  "The session table (`romacs-agent--sessions') the recorded sessions were
restored into (`romacs-agent-restore'), once: another table, as a test
binds, is restored anew.")

(defvar romacs-agent-listed-p nil
  "When non-nil, a function of a session's directory saying whether a
listing has it (romacs-agent-store): such a session with no kept state
and no supervisor running is left unloaded, its journal unread, until it
is asked for (`romacs-agent-get').")

(defvar romacs-agent-mark-kinds nil
  "What can wait on a session left unloaded, so a restore loads it: a list
of (KIND . FUNCTION), FUNCTION of a session's directory and its manifest
\(a table) saying whether KIND waits on it (a watch kept, a resume due).
The code that makes or ends one updates its mark (`romacs-agent-mark').")

;; What waits on a session is marked in one directory, a file a mark, so
;; a start knows which to load by listing it: never a session's own
;; directory, however many sessions are recorded.

(defun romacs-agent-mark (id kind on)
  "Mark that KIND waits on the session ID names, ON, or no longer."
  (let ((file (expand-file-name (format "%s.%s" id kind) (romacs-agent--marks-dir))))
    (if on
        (unless (file-exists-p file)
          (make-directory (file-name-directory file) t)
          (write-region "" nil file nil 'silent))
      (when (file-exists-p file) (delete-file file)))))

(defun romacs-agent--marked ()
  "The ids of the sessions something waits on, as a table, from one
listing of the marks directory: each id to the kinds it is marked for."
  (let ((dir (romacs-agent--marks-dir))
        (table (make-hash-table :test #'equal)))
    (when (file-directory-p dir)
      (dolist (file (romacs-agent--mark-files dir))
        (push (intern (or (file-name-extension file) "")) (gethash (file-name-sans-extension file) table))))
    table))

(defun romacs-agent--unmark (id kinds)
  "Take the marks of KINDS off the session ID names."
  (dolist (kind kinds) (romacs-agent-mark id kind nil)))

(defun romacs-agent--prune-orphan-marks (marked)
  "Take every mark of MARKED (`romacs-agent--marked') off the sessions
no longer recorded, their directory or its manifest gone: none is ever
loaded for them.  MARKED is left with the others."
  (dolist (id (hash-table-keys marked))
    (unless (file-readable-p (expand-file-name "manifest.json" (expand-file-name id (romacs-agent--state-root))))
      (romacs-agent--unmark id (gethash id marked))
      (remhash id marked))))

(defun romacs-agent--kind-waits-p (kind dir manifest)
  "Whether KIND still waits on the session recorded in DIR with MANIFEST,
as its entry in `romacs-agent-mark-kinds' says; a kind none says of, or
whose saying fails, waits."
  (let ((waiting (cdr (assq kind romacs-agent-mark-kinds))))
    (or (not waiting) (condition-case nil (funcall waiting dir manifest) (error t)))))

(defun romacs-agent--heal-marks (marked dirs)
  "MARKED (`romacs-agent--marked'), its marks on the sessions of DIRS that
nothing waits on any more taken off, on disk too: a session left with
none is no longer marked.  Only DIRS' marked sessions are read."
  (dolist (dir dirs marked)
    (let* ((id (file-name-nondirectory dir)) (kinds (gethash id marked))
           (manifest (and kinds (romacs-agent--read-json (expand-file-name "manifest.json" dir))))
           (stale (and (hash-table-p manifest)
                       (cl-remove-if (lambda (kind) (romacs-agent--kind-waits-p kind dir manifest)) kinds))))
      (when stale
        (romacs-agent--unmark id stale)
        (if (cl-subsetp kinds stale) (remhash id marked) (puthash id (cl-set-difference kinds stale) marked))))))

(defun romacs-agent--ends-unknown-p (session)
  "Whether SESSION's turn ends are not all known yet: still replayed
\(`romacs-agent--replaying-p'), folded from its journal's end alone till
its replay ends (`romacs-agent--ends-partial'), or older ones still read
back (`romacs-agent--recovering-ends-p'): what it owes is not known."
  (or (romacs-agent--replaying-p session) (gethash session romacs-agent--ends-partial)
      (romacs-agent--recovering-ends-p session)))

(defun romacs-agent--takes-ends-p (parent)
  "Whether the session PARENT, an id or nil, can still be given its
tasks' ends: recorded, and not cancelled."
  (and parent
       (if-let* ((loaded (gethash parent romacs-agent--sessions)))
           (not (romacs-agent-cancelled loaded))
         (let ((dir (expand-file-name parent (romacs-agent--state-root))))
           (and (file-directory-p dir) (not (file-exists-p (expand-file-name "cancelled" dir))))))))

(declare-function romacs-agent-store--last-seq "romacs-agent-store" (journal &optional end))

(defun romacs-agent--dir-activity (dir manifest)
  "The seq of the last activity of the session recorded in DIR, with
MANIFEST, its own files tell: the last its `status.json' says (its turn,
its end, its last record), else its journal's last record, and no older
than the last its chat showed (`seenSeq'); nil when none tells."
  (let* ((seen (gethash "seenSeq" manifest))
         (status (romacs-agent--dir-status dir))
         (last (if status
                   (apply #'max (mapcar (lambda (key) (let ((seq (gethash key status))) (if (integerp seq) seq 0)))
                                        '("turnSeq" "doneSeq" "seq")))
                 (romacs-agent-store--last-seq (expand-file-name "journal.jsonl" dir)))))
    (and last (max last (if (integerp seen) seen 0)))))

(defun romacs-agent--dir-settled-p (dir manifest)
  "Whether the session recorded in DIR, with MANIFEST, is settled: until
brought back, or through its last activity (`romacs-agent--dir-activity');
an activity none of its files tells is never taken as settled."
  (let ((settled (gethash "settledSeq" manifest)))
    (or (eql settled romacs-agent--inactive-settlement)
        (and (integerp settled)
             (when-let* ((activity (romacs-agent--dir-activity dir manifest)))
               (>= settled activity))))))

(defun romacs-agent--waits-on (dir)
  "The kinds of what waits on the session recorded in DIR, from its own
files (`romacs-agent-mark-kinds')."
  (let ((manifest (or (romacs-agent--read-json (expand-file-name "manifest.json" dir)) (make-hash-table))))
    (cl-loop for (kind . waiting) in romacs-agent-mark-kinds
             when (funcall waiting dir manifest) collect kind)))

(defun romacs-agent--waiting-p (dir)
  "Whether anything waits on the session recorded in DIR, from its own files."
  (and (romacs-agent--waits-on dir) t))

(defvar romacs-agent-listed-ids nil
  "When non-nil, a function of no arguments: the ids of the sessions a
listing has (`romacs-agent-listed-p'), as a table, in one asking.")

(defvar romacs-agent-prefixed-ids nil
  "When non-nil, a function of an id's short form (`romacs-agent--short'):
the ids with a row that begin with it.")

(defvar romacs-agent-rows-since nil
  "When non-nil, a function of a place in the listing (nil for its end now):
\(IDS . PLACE), the ids of the sessions whose rows were written after the
place, and the place after them; nil when there is no listing to ask.")

(defvar romacs-agent-rows-place nil
  "Zero-arg function returning the listing's current place without scanning.")

(defun romacs-agent--live-at-start ()
  "The ids of the sessions whose supervisor's socket is there, from one
listing of the runtime directory: each socket's directory names an id's
short form and its digest (`romacs-agent--key'), its ids found among the
rows that begin so, or, with no such row (its session's row not written
yet), among the recorded sessions' directories, listed once for all of
those sockets."
  (let ((root (romacs-agent--runtime-root)) (ids nil) (unmatched nil))
    (when (file-directory-p root)
      (dolist (key (directory-files root nil "-[0-9a-f]\\{8\\}\\'"))
        (when (file-exists-p (expand-file-name "host.sock" (expand-file-name key root)))
          (let ((found (seq-filter (lambda (id) (equal (romacs-agent--key id) key))
                                   (and romacs-agent-prefixed-ids
                                        (funcall romacs-agent-prefixed-ids (substring key 0 -9))))))
            (if found (setq ids (append found ids)) (push key unmatched))))))
    (when (and unmatched (file-directory-p (romacs-agent--state-root)))
      (let ((keys (make-hash-table :test #'equal)) (shorts (make-hash-table :test #'equal)))
        (dolist (key unmatched)
          (puthash key t keys)
          (puthash (substring key 0 -9) t shorts))
        ;; A name's digest only when its short form is one of theirs.
        (dolist (name (directory-files (romacs-agent--state-root) nil "\\`[0-9a-f]\\{8\\}-"))
          (when (and (gethash (romacs-agent--short name) shorts) (gethash (romacs-agent--key name) keys))
            (push name ids)))))
    ids))

(defvar romacs-agent--rows-seen nil
  "(SESSIONS . PLACE): for the session table SESSIONS, the place in the
listing its sessions were last looked for up to (`romacs-agent-rows-since').")

(defun romacs-agent--start-quick ()
  "Whether an editor's start may ask only of the marked and the live
sessions (`romacs-agent--start-dirs'): its marks known and the listing
answering; then the listing's place now."
  (and (not noninteractive)
       (romacs-agent--marked)
       romacs-agent-prefixed-ids romacs-agent-rows-since
       (if romacs-agent-rows-place
           (cons nil (funcall romacs-agent-rows-place))
         (funcall romacs-agent-rows-since nil))))

(defun romacs-agent--start-choice ()
  "(DIRS . QUICK): the directories a start asks of
\(`romacs-agent--start-dirs'), and whether it took the quick way, decided
once, for `romacs-agent--to-load' to know."
  (let ((quick (romacs-agent--start-quick)))
    (cons (romacs-agent--start-dirs quick) (and quick t))))

(defun romacs-agent--start-dirs (quick)
  "The session directories an editor's start asks whether to load
\(`romacs-agent--to-load').  On a quick start, only those something waits
on and those whose supervisor's socket is there: every other recorded
session stays unloaded on disk until asked for.  Else every session
recorded (`romacs-agent--new-session-dirs').  QUICK is
`romacs-agent--start-quick''s answer.  Either way the marks of sessions
no longer recorded are taken off first (`romacs-agent--prune-orphan-marks')."
  (let ((marked (romacs-agent--marked)))
    (romacs-agent--prune-orphan-marks marked)
    (if (not quick)
        (romacs-agent--new-session-dirs)
      (let ((dirs nil))
        ;; Every session recorded by now chosen among: a view's later look
        ;; asks only of those whose rows were written since.
        (setq romacs-agent--rows-seen (cons romacs-agent--sessions (cdr quick)))
        (dolist (id (delete-dups (append (hash-table-keys marked) (romacs-agent--live-at-start))) dirs)
          (let ((dir (expand-file-name id (romacs-agent--state-root))))
            (unless (or (gethash id romacs-agent--sessions) (not (file-directory-p dir)))
              (push dir dirs))))))))

(defun romacs-agent--recorded-since ()
  "(DIRS . FEW): the directories of the sessions recorded since this
session table's last look, not known: those whose rows were written
since, from the listing, few; at its first look, a start's
\(`romacs-agent--start-choice')."
  (let* ((seen (and (eq (car romacs-agent--rows-seen) romacs-agent--sessions) (cdr romacs-agent--rows-seen)))
         (since (and seen romacs-agent-rows-since (funcall romacs-agent-rows-since seen))))
    (when since (setq romacs-agent--rows-seen (cons romacs-agent--sessions (cdr since))))
    (if (not since)
        ;; Its first look, or no listing: as a start's.
        (romacs-agent--start-choice)
      (cons (delq nil (mapcar (lambda (id) (unless (gethash id romacs-agent--sessions)
                                             (expand-file-name id (romacs-agent--state-root))))
                              (delete-dups (car since))))
            t))))

(defun romacs-agent--live-ids (ids)
  "Those of IDS whose supervisor's socket is there, as a table: from one
listing of the runtime directory, where each has a directory named by its
key (`romacs-agent--key'); a socket's path made, and asked of, only for an
id whose short form one is named by, never every session's."
  (let ((root (romacs-agent--runtime-root)) (shorts (make-hash-table :test #'equal))
        (live (make-hash-table :test #'equal)))
    (when (file-directory-p root)
      (dolist (key (directory-files root nil "-[0-9a-f]\\{8\\}\\'"))
        (puthash (substring key 0 -9) t shorts)))
    (dolist (id ids)
      (when (and (gethash (romacs-agent--short id) shorts) (file-exists-p (romacs-agent--host-socket id)))
        (puthash id t live)))
    live))

(defvar romacs-agent-quiet-p nil
  "Called with a session's directory: when its row says it wants nothing
now (idle, nothing asked of the user, no error, nothing owed to its
parent) and nothing came since its state was kept, the place its records
were found to end at, or `settled' when explicitly settled; else nil.
Nil: none is.")

(defvar romacs-agent--settled-live (make-hash-table :test #'equal)
  "The settled sessions left unloaded whose supervisor ran when last seen,
id to t: their harness is stopped to sleep once idle
\(`romacs-agent-tools--reap-sweep'), never loaded for it.")

(defun romacs-agent--unloaded-p (dir &optional listed marked live)
  "Whether the session recorded in DIR is left unloaded at a start: listed,
nothing waiting on it (`romacs-agent-mark-kinds'), and either no
supervisor's socket or its row quiet (`romacs-agent-quiet-p').  A quiet
session whose supervisor runs attaches when first asked for or when its
supervisor writes more (`romacs-agent--quiet-watch').  An explicitly
settled session is left until asked for unless it has work marked, a
supervisor of its kept to be stopped once idle (`romacs-agent--settled-live').
LISTED, MARKED and LIVE, tables of ids, answer for every session at once
\(`romacs-agent--to-load'); without them DIR's own files are asked."
  (let* ((id (file-name-nondirectory dir))
         (live (if live (gethash id live) (file-exists-p (romacs-agent--host-socket id))))
         (quiet nil))
    (and romacs-agent-listed-p
         (or (and listed (gethash id listed)) (funcall romacs-agent-listed-p dir))
         (not (if marked (gethash id marked) (romacs-agent--waiting-p dir)))
         (or (not live)
             (when (and romacs-agent-quiet-p (setq quiet (funcall romacs-agent-quiet-p dir)))
               (if (eq quiet 'settled)
                   (puthash id t romacs-agent--settled-live)
                 (romacs-agent--quiet-watch dir quiet))
               t)))))

(defun romacs-agent--to-load (dirs &optional few)
  "Those of the session directories DIRS a start loads: not left unloaded
\(`romacs-agent--unloaded-p'), asked of the listing, the marks and the
runtime directory once for them all, so a start costs the sessions it
loads, not those recorded.  FEW: DIRS are a quick start's, their rows
asked of one at a time, never every row."
  (let* (;; Every row asked at once for many; a row each for few.
         (listed (and romacs-agent-listed-ids (not few) (> (length dirs) 64) (funcall romacs-agent-listed-ids)))
         (marked (romacs-agent--heal-marks (romacs-agent--marked) dirs))
         (live (romacs-agent--live-ids (mapcar #'file-name-nondirectory dirs)))
         (load (seq-remove (lambda (dir) (romacs-agent--unloaded-p dir listed marked live)) dirs)))
    load))

;; A quiet session whose supervisor runs is left a row; what its supervisor
;; writes meanwhile (a message come in, a task's end, an ask) is seen in its
;; records, and loads it: attached, it reads them as it would have live.  A
;; timer looks while any is left, one query for every quiet session in
;; SQLite (a file's size for one still in a journal), and stops when none
;; is: the editor at rest does nothing.  (A watch on the database's log was
;; tried instead: this build delivered it no file-notify event in a batch
;; process, so the timer is what can be relied on.)

(defvar romacs-agent--quiet (make-hash-table :test #'equal)
  "The quiet sessions left unloaded whose supervisor runs: id to how far
their records went then (`romacs-agent--journal-end').")

(defvar romacs-agent--quiet-timer nil "The timer looking at the quiet sessions' records.")

(defconst romacs-agent--quiet-every 2 "Seconds between looks at the quiet sessions' records.")

(declare-function romacs-agent-events-ends "romacs-agent-events" (ids))

(defun romacs-agent--quiet-session (dir)
  "A session record for DIR, to ask its records about: no state read."
  (romacs-agent--make :id (file-name-nondirectory dir) :dir dir))

(defun romacs-agent--quiet-watch (dir mark)
  "Look at the records of the session recorded in DIR, left unloaded with
its supervisor running, until it is loaded or its supervisor ends: from
MARK, the place they were found quiet to end at, so a record written
since is new."
  (let ((id (file-name-nondirectory dir)))
    (unless (gethash id romacs-agent--quiet)
      (puthash id mark romacs-agent--quiet))
    (unless (timerp romacs-agent--quiet-timer)
      (setq romacs-agent--quiet-timer
            (run-with-timer romacs-agent--quiet-every romacs-agent--quiet-every #'romacs-agent--quiet-tick)))))

(defun romacs-agent--quiet-ends ()
  "How far each quiet session's records go now, id to place: `status.json'
for ring hosts (forcing a wake when active or awaiting attention), one
query for those in SQLite, a journal's size for the others."
  (let ((ends (make-hash-table :test #'equal)) (in-sqlite nil))
    (maphash (lambda (id _mark)
               (let* ((dir (expand-file-name id (romacs-agent--state-root)))
                      (status (romacs-agent--dir-status dir)))
                 (cond
                  (status
                   (puthash id (if (romacs-agent--status-active-p status)
                                   most-positive-fixnum
                                 (or (gethash "seq" status) 0))
                            ends))
                  ;; Its store not read: not looked at until it is.
                  (t (ignore-error romacs-agent-store-unread
                       (if (romacs-agent-events-p (romacs-agent--quiet-session dir)) (push id in-sqlite)
                         (puthash id (romacs-agent--journal-end (romacs-agent--quiet-session dir)) ends)))))))
             romacs-agent--quiet)
    ;; Past SQLite's records, an old chat resumed writes its journal.
    (pcase-dolist (`(,id . ,end) (and in-sqlite (romacs-agent-events-ends in-sqlite)))
      (let ((journal (expand-file-name "journal.jsonl" (expand-file-name id (romacs-agent--state-root)))))
        (puthash id (max end (1+ (or (romacs-agent-store--last-seq journal) 0))) ends)))
    ends))

(defun romacs-agent--quiet-tick ()
  "Load each quiet session whose supervisor wrote more since it was left:
attached, it reads what came.  One loaded otherwise, or whose supervisor
ended, is no longer looked at; with none left, the timer stops."
  (let ((ends (romacs-agent--quiet-ends)) (due nil))
    (maphash (lambda (id mark)
               ;; Wrote more, or its supervisor ended (it writes its exit,
               ;; then lets its socket go): loaded, so what came, its exit
               ;; too, is read.
               (cond ((gethash id romacs-agent--sessions) (push (cons id nil) due))
                     ((or (> (or (gethash id ends) mark) mark)
                          (not (file-exists-p (romacs-agent--host-socket id))))
                      (push (cons id t) due))))
             romacs-agent--quiet)
    (pcase-dolist (`(,id . ,load) due)
      (remhash id romacs-agent--quiet)
      (when load
        (with-demoted-errors "romacs-agent: loading a quiet session: %S" (romacs-agent-load-session id)))))
  (when (zerop (hash-table-count romacs-agent--quiet)) (romacs-agent--quiet-stop)))

(defun romacs-agent--quiet-stop ()
  "Nothing is quiet: no timer."
  (when (timerp romacs-agent--quiet-timer) (cancel-timer romacs-agent--quiet-timer))
  (setq romacs-agent--quiet-timer nil))

(defun romacs-agent--restore-load (dir)
  "Load the session recorded in DIR as a restore does: its directory was
chosen to (`romacs-agent--to-load')."
  (romacs-agent--load dir))

(defun romacs-agent--load-new (&optional strict)
  "Load each session recorded since this process knew the others: a
directory named by no known session's id, its records not read for one
that is, and none left unloaded (`romacs-agent--unloaded-p').  Non-nil
when any was loaded.  The store not read yet: none loaded now, a later
view asks again; STRICT, `romacs-agent-store-unread' says so."
  (let ((loaded nil))
    (dolist (dir (condition-case err
                     (pcase-let ((`(,dirs . ,few) (romacs-agent--recorded-since))) (romacs-agent--to-load dirs few))
                   (romacs-agent-store-unread (when strict (signal (car err) (cdr err))))))
      (romacs-agent--load dir)
      (when (gethash (file-name-nondirectory dir) romacs-agent--sessions) (setq loaded t)))
    loaded))

(defun romacs-agent-know-sessions ()
  "Know every recorded session, cheaply after the first time: restored
\(attached, swept) once in this process, then only those recorded since
loaded, none attached again.  What a view of the sessions calls as it
opens."
  (cond
   ;; A restore under way: the sessions known so far, the rest as they load
   ;; (a view refreshes as each changes).
   (romacs-agent--restoring)
   ((not (eq romacs-agent--restored romacs-agent--sessions)) (romacs-agent-restore))
   ;; A session recorded since is known as a restore knows one: its
   ;; watches, missed wakes and the rest (`romacs-agent-restored-hook').
   ((romacs-agent--load-new) (run-hooks 'romacs-agent-restored-hook))))

(declare-function romacs-startup-progress "animate.rs" (stage &optional label state))

(defconst romacs-agent--restore-turn 0.05
  "Seconds of loading `romacs-agent-restore-soon' does in one turn of the
command loop, past the turn's first session: short enough that a key
waits for no step.")

(defvar romacs-agent--restore-pending nil
  "The session directories `romacs-agent-restore-soon' has still to load.")

(defvar romacs-agent--restore-count 0
  "How many sessions the running `romacs-agent-restore-soon' loads in all.")

(defvar romacs-agent--restoring nil
  "Non-nil from a `romacs-agent-restore-soon''s start until its tail.")

(defun romacs-agent--new-session-dirs ()
  "The directories of the recorded sessions this process does not know yet."
  (and (file-directory-p (romacs-agent--state-root))
       (cl-remove-if (lambda (dir) (gethash (file-name-nondirectory dir) romacs-agent--sessions))
                     (directory-files (romacs-agent--state-root) t "\\`[0-9a-f]\\{8\\}-"))))

(defun romacs-agent-restore ()
  "Know every recorded session, and attach to those whose supervisor runs.
A server runs this at its start, so sessions survive it; a restore
`romacs-agent-restore-soon' began ends here, at once."
  (let ((pending romacs-agent--restore-pending) (unread nil))
    ;; Its tail tells what loads now, late loads too: once.
    (setq romacs-agent--restore-pending nil romacs-agent--restoring nil romacs-agent--late-loads nil)
    (if pending (mapc #'romacs-agent--restore-load pending)
      (condition-case nil (romacs-agent--load-new t)
        (romacs-agent-store-unread (setq unread t))))
    (if unread
        ;; Not restored: the store read, it goes on (`romacs-agent--restore-later').
        (romacs-agent--restore-later)
      (romacs-agent--restore-tail)
      (when pending (romacs-agent--restore-progress 'done)))))

(declare-function romacs-agent-cost-start "romacs-agent-cost" ())

(defun romacs-agent-restore-soon ()
  "`romacs-agent-restore' from the command loop, `romacs-agent--restore-turn'
seconds of it a turn: a server's start answers its socket and shows its
window first, and the editor answers between turns however many sessions
are recorded.  Its progress is the `agents' stage of
`romacs-startup-progress', a session at a time.  A server runs this at its
start, so sessions survive it."
  (unless romacs-agent--restore-pending
    ;; Restoring as the sessions to load are chosen: one with no row yet
    ;; is listed while a start's fill runs (`romacs-agent-listed-p').
    (setq romacs-agent--restoring t)
    (require 'romacs-agent-cost)
    (romacs-agent-cost-start)
    (pcase (condition-case err (pcase-let ((`(,dirs . ,quick) (romacs-agent--start-choice)))
                                 (cons 'chosen (romacs-agent--to-load dirs quick)))
             ;; Not chosen: no start under way, so the next view's asks again.
             ;; A session's queue not read (an I/O error) is no rows
             ;; unknown: chosen once it is, never every session loaded as
             ;; unlisted.
             (romacs-agent-store-unread
              (setq romacs-agent--restoring nil romacs-agent--rows-seen nil)
              (romacs-agent--restore-later)
              nil)
             (error (setq romacs-agent--restoring nil romacs-agent--rows-seen nil)
                    (signal (car err) (cdr err))))
      (`(chosen . ,(and dirs (pred consp)))
       (setq romacs-agent--restore-pending dirs romacs-agent--restore-count (length dirs))
       (romacs-agent--restore-progress 'running)
       (run-at-time 0 nil #'romacs-agent--restore-step))
      ;; Its tail waits for sessions loaded earlier and folded aside still.
      (`(chosen . ,_) (romacs-agent--restore-finish)))))

(defvar romacs-agent--restore-retry nil
  "The timer trying a start's restore again, held by an unread store.")

(defconst romacs-agent--restore-retry-after 10
  "Seconds after which a restore an unread store held is tried again.")

(defun romacs-agent--restore-later ()
  "Restore a while later: a read that failed for a moment goes again."
  (unless (timerp romacs-agent--restore-retry)
    (setq romacs-agent--restore-retry
          (run-at-time romacs-agent--restore-retry-after nil #'romacs-agent--restore-when-readable))))

(defun romacs-agent--restore-when-readable ()
  "A while has passed: the start's restore an unread store held goes on,
once, unless one ran meanwhile."
  (when (timerp romacs-agent--restore-retry) (cancel-timer romacs-agent--restore-retry))
  (setq romacs-agent--restore-retry nil)
  (unless (or romacs-agent--restoring romacs-agent--restore-pending
              (eq romacs-agent--restored romacs-agent--sessions))
    (romacs-agent-restore-soon)))

(defun romacs-agent--restore-step ()
  "Load the next turn's sessions of a `romacs-agent-restore-soon'; the last
turn ends it.  A session that fails to load is reported and the others go
on."
  (when romacs-agent--restore-pending
    (let ((until (+ (float-time) romacs-agent--restore-turn)))
      (while (when-let* ((dir (pop romacs-agent--restore-pending)))
               (with-demoted-errors "romacs-agent: loading a session: %S" (romacs-agent--restore-load dir))
               (< (float-time) until))))
    ;; Said once a turn, not a session at a time.  Sessions loaded after
    ;; startup are no start's progress.
    (when romacs-agent--restoring (romacs-agent--restore-progress 'running))
    (if romacs-agent--restore-pending
        (run-at-time 0 nil #'romacs-agent--restore-step)
      (romacs-agent--restore-finish))))

(defvar romacs-agent--late-loads nil
  "Non-nil while sessions found after a start's restore ended load:
known as a restore knows them once they have (`romacs-agent-restored-hook').")

(defun romacs-agent--restore-finish ()
  "Finish `romacs-agent-restore-soon' once nothing is left to load."
  (when (and romacs-agent--late-loads (not romacs-agent--restoring) (null romacs-agent--restore-pending))
    (setq romacs-agent--late-loads nil)
    (run-hooks 'romacs-agent-restored-hook))
  (when romacs-agent--restoring
    (if romacs-agent--restore-pending
        (romacs-agent--restore-progress 'running)
      (setq romacs-agent--restoring nil)
      (romacs-agent--restore-tail)
      (romacs-agent--restore-progress 'done))))

(defun romacs-agent--restore-progress (status)
  "Say where a `romacs-agent-restore-soon' is, its STATUS `running' or `done'."
  (let ((done (max 0 (- romacs-agent--restore-count (length romacs-agent--restore-pending)))))
    (romacs-startup-progress 'agents (format "Agent sessions %d/%d" done romacs-agent--restore-count)
                             (list :status status :done done :of romacs-agent--restore-count))))

(defun romacs-agent-load-session (id)
  "The session ID names, loaded from its record when this editor does not
know it yet, without loading every other one; attached when its
supervisor listens (one a start left a row, quiet: its first use)."
  (or (gethash id romacs-agent--sessions)
      (and (stringp id) (string-match-p "\\`[0-9a-f]\\{8\\}-[^/]*\\'" id)
           (let ((dir (expand-file-name id (romacs-agent--state-root))))
             (when-let* (((file-directory-p dir)) (session (romacs-agent--load dir)))
               (romacs-agent--attach-listening session)
               session)))))

(defun romacs-agent--attach-listening (session)
  "Attach SESSION when it is detached and its supervisor listens."
  (when (and (romacs-agent-p session) (eq (romacs-agent-state session) 'detached) (not (romacs-agent-cancelled session))
             (not (process-live-p (romacs-agent-connection session)))
             (file-exists-p (romacs-agent-host-socket session)))
    (remhash session romacs-agent--reattaching)
    (romacs-agent--attach session 0)))

(defun romacs-agent--restore-tail ()
  "Every recorded session is known: attach to the supervisors still
listening, serve their relays, sweep what ended processes left, and say so."
  ;; Known and detached, its supervisor still listening: attached again.
  ;; One folded aside attaches once its kept state is back.
  (dolist (session (hash-table-values romacs-agent--sessions))
    (romacs-agent--attach-listening session))
  ;; A session whose supervisor runs may call a tool any moment, a quiet
  ;; one left a row too: the endpoint listens now, where its relay looks.
  (when (or (> (hash-table-count romacs-agent--quiet) 0)
            (cl-some (lambda (session) (file-exists-p (romacs-agent-host-socket session)))
                     (hash-table-values romacs-agent--sessions)))
    (romacs-agent--endpoint))
  (romacs-agent--sweep)
  (setq romacs-agent--restored romacs-agent--sessions)
  (run-hooks 'romacs-agent-restored-hook))

(provide 'romacs-agent-fold)
;;; romacs-agent-fold.el ends here
