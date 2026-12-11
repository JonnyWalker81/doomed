;;; romacs-agent-attach.el --- Supervisor attachment, streaming, writes and held notes -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Host connection layer for `romacs-agent':
;; - Framing, draining, record delivery, sentinel handling, and backoff
;;   reattachment to `romacs-agent-host'.
;; - Writing lines (`romacs-agent--line') and driving startup handshake
;;   steps (`romacs-agent--step', `romacs-agent--mark-ready').
;; - Held notes and notes-only host management so notes are never numbered
;;   or dropped across detach/reattach cycles.

;;; Code:
(require 'cl-lib)
(require 'json)
(require 'romacs-mcp)
(require 'romacs-agent-core)
(require 'romacs-agent-drivers)
(require 'romacs-agent-journal)
(require 'romacs-agent-relay)
(require 'romacs-agent-state)

(declare-function romacs-agent--dispatch "romacs-agent-queue" (session))
(declare-function romacs-agent--message-ended "romacs-agent-queue" (session))
(declare-function romacs-agent--recorded-p "romacs-agent-kept" (session))

;;; Upper-layer dispatch seam

(defvar romacs-agent--resume-function nil
  "Function called with (SESSION) to resume a stopped or restarted session.")

;;; Writing lines and startup stepping

(defun romacs-agent--line (session object &optional journal)
  "Write OBJECT as one line to SESSION's harness; JOURNAL, when given, is
what the journal keeps of it: a message (`romacs-agent--input'), which
goes on the attachment the dispatcher checked only.  For a control line,
a detached session whose supervisor still runs is attached first; one
whose supervisor ended says so: it resumes with `romacs-agent-resume'."
  (let ((connection (romacs-agent-connection session))
        ;; The harness's line is text inside the envelope: serialized once.
        (line (concat (json-serialize
                       (if journal
                           (romacs-mcp--object "write" (romacs-agent--json object) "journal" (romacs-agent--json journal))
                         (romacs-mcp--object "write" (romacs-agent--json object))))
                      "\n")))
    (cond ((process-live-p connection) (process-send-string connection line))
          ;; A message never attaches (`romacs-agent--may-write-p').
          (journal (user-error "Session %s is not attached: its message waits" (romacs-agent-title session)))
          ;; A stopped supervisor leaves its socket: only a connection says it listens.
          ((and (file-exists-p (romacs-agent-host-socket session)) (processp (romacs-agent--attach session 0)))
           (process-send-string (romacs-agent-connection session) line))
          (t (romacs-agent--message-ended session)))))

(defun romacs-agent--mark-ready (session)
  "Mark SESSION's driver ready and dispatch what was waiting for startup."
  (unless (plist-get (romacs-agent-driver-state session) :ready)
    (romacs-agent--apply-driver-state session '(:ready t))
    (let* ((before (romacs-agent-state session))
           (after (romacs-agent--ready-state before (romacs-agent-input-seq session)
                                             (romacs-agent-completed-seq session)))
           (became-idle (and (eq after 'idle) (not (eq before after)))))
      (when became-idle (setf (romacs-agent-state session) 'idle))
      (unwind-protect (romacs-agent--dispatch session)
        ;; The reply to startup and the first queued send share one view update.
        (when (and became-idle (eq (romacs-agent-state session) 'idle))
          (romacs-agent--changed session))))))

(defun romacs-agent--step (session)
  "Advance SESSION's driver after catch-up and the last line's journal echo."
  (when-let* (((romacs-agent--live-p session))
              (next (romacs-agent--harness-get session :next))
              ((not (romacs-agent-startup-pending session)))
              ((process-live-p (romacs-agent-connection session)))
              (step (funcall next session)))
    (if (eq step :ready)
        (romacs-agent--mark-ready session)
      (setf (romacs-agent-startup-pending session) (romacs-agent--step-id step))
      (romacs-agent--line session step))))

;;; Attachment framing, draining and sentinel

(defun romacs-agent--filter (process frames)
  "Handle the records PROCESS's supervisor sent, FRAMES the lines read last
\(PROCESS is framed in lines, `romacs-agent--frame').  Lines wait in a
queue, oldest first; lines that come while records are handled (a
handler waiting on a process) wait behind them, so records are handled
once each, in the order they were sent; `romacs-agent--drain' handles
them, a turn's slice at a time: with one taken, the next is its timer's."
  (when frames
    (if (process-get process 'frames)
        (setcdr (process-get process 'frames-tail) frames)
      (process-put process 'frames frames))
    (process-put process 'frames-tail (last frames))
    (unless (process-get process 'drain-timer) (romacs-agent--drain process))))

(defun romacs-agent--frame (process)
  "Frame PROCESS, an attachment, in lines (`set-process-framing'), so its
filter is called with whole records: a long one costs its length."
  (set-process-framing process 'lines)
  process)

(defconst romacs-agent--drain-turn 0.025
  "Seconds of a supervisor's records the editor handles at a time: the
rest a turn of the command loop later.  An attachment's replay can hold
thousands of records, and is read as fast as it comes (a supervisor
whose writes block lets the attachment go).")

(defun romacs-agent--drain (process)
  "Handle PROCESS's whole lines waiting, `romacs-agent--drain-turn' seconds
of them, the rest from a timer (`romacs-agent--drain-later').  Never
inside itself.  Its end, once seen, waits for them
\(`romacs-agent--sentinel')."
  (when (romacs-agent--let-go-p process)
    ;; What replaced it is replayed them, from the last record seen.
    (process-put process 'frames nil)
    (process-put process 'frames-tail nil))
  (unless (process-get process 'draining)
    (process-put process 'draining t)
    (let ((until (+ (float-time) romacs-agent--drain-turn)))
      (unwind-protect
          (romacs-agent--filter-lines process until)
        (process-put process 'draining nil)
        ;; What is left goes on, however the slice ended (a quit in a handler).
        (when (or (romacs-agent--output-waits-p process) (process-get process 'ended))
          (romacs-agent--drain-soon process))))
    (when (and (process-get process 'ended) (not (romacs-agent--output-waits-p process)))
      (process-put process 'ended nil)
      (romacs-agent--sentinel process nil))))

(defun romacs-agent--output-waits-p (process)
  "Whether a line of PROCESS's output waits to be handled."
  (and (process-get process 'frames) t))

(defun romacs-agent--let-go-p (process)
  "Whether PROCESS is an attachment this editor let go: ended, and another
in its place (or none).  One its supervisor ended is its session's still
until its end is handled."
  (and (not (process-live-p process)) (not (process-get process 'notes-only))
       (not (eq (romacs-agent-connection (process-get process 'romacs-agent)) process))))

(defun romacs-agent--drain-soon (process)
  "`romacs-agent--drain' PROCESS from a timer, a turn of the command loop
from now, unless one is set."
  (unless (process-get process 'drain-timer)
    (process-put process 'drain-timer (run-at-time 0 nil #'romacs-agent--drain-later process))))

(defun romacs-agent--drain-later (process)
  "`romacs-agent--drain' PROCESS from its timer, which, unlike a filter,
keeps no match data of its own."
  (process-put process 'drain-timer nil)
  (save-match-data (romacs-agent--drain process)))

(defun romacs-agent--record-failed (session err)
  "Report ERR, raised handling one of SESSION's records, at once: in its
chat as an error line and in *Messages*, never left silent (a startup
answer not handled leaves its session starting)."
  (let ((text (format "Handling a record failed: %s" (error-message-string err))))
    (message "romacs-agent: %s: %s" (romacs-agent-id session) text)
    (with-demoted-errors "romacs-agent: reporting a record's failure: %S"
      (romacs-agent--raise session (list :type 'error :text text)))))

(defun romacs-agent--supervisor-attached (session process &optional record)
  "Finish SESSION's replay from PROCESS (with ack RECORD) and let work go."
  (romacs-agent--kept session process)
  (romacs-agent--send-held session process)
  (remhash session romacs-agent--reattaching)
  (let ((ring (romacs-agent--apply-ring-attached session process record)))
    (when (eq (romacs-agent-state session) 'detached)
      (setf (romacs-agent-state session)
            (or (car ring)
                (romacs-agent--attached-state (> (hash-table-count (romacs-agent-approvals session)) 0)
                                              (romacs-agent-input-seq session)
                                              (romacs-agent-completed-seq session))))
      (romacs-agent--raise session (list :type 'status :text "attached")))
    (when (cdr ring)
      (romacs-agent--raise session (cdr ring))))
  (setf (romacs-agent-caught-up session) t)
  (romacs-agent--run-hook 'romacs-agent-caught-up-functions session)
  (romacs-agent--seen-caught-up session)
  (romacs-agent--allow-tool-calls session)
  (romacs-agent--step session)
  (romacs-agent--dispatch session)
  (when (and romacs-agent--settle-function (romacs-agent-pending-selection session))
    (funcall romacs-agent--settle-function session)))

(defun romacs-agent--apply-attachment-record (session process record)
  "Handle RECORD from PROCESS, one of SESSION's attachment connections."
  (let ((notes-only (process-get process 'notes-only)))
    (pcase (romacs-agent--attachment-record-kind record notes-only)
      ('journal
       (unless notes-only (romacs-agent--kept session process))
       (romacs-agent--record session record))
      ('notes-refused (delete-process process))
      ('notes-attached
       (process-put process 'attached t)
       (romacs-agent--send-held session process)
       (romacs-agent--notes-written session))
      ('refused
       (romacs-agent--raise session (list :type 'error :text "another server is attached")))
      ('unexpected-notes-host
       ;; End the notes host so it releases the lock for the supervisor.
       (when (eq (romacs-agent-connection session) process)
         (setf (romacs-agent-connection session) nil))
       (delete-process process)
       (run-at-time 0.1 nil #'romacs-agent--attach session romacs-agent--launch-tries))
      ('attached (romacs-agent--supervisor-attached session process record)))))

(defun romacs-agent--filter-lines (process until)
  "Handle the lines waiting from PROCESS until time UNTIL, one at least,
each on its own: one whose handling signals is reported and the next
handled, so no error loses the records after it.  A line is taken off
before it is handled: a handler that exits nonlocally (a quit) leaves
the lines after it waiting."
  (let ((session (process-get process 'romacs-agent))
        ;; One line at least, whatever the turn's budget.
        (first t))
    (while (and (process-get process 'frames) (or first (< (float-time) until)))
      (setq first nil)
      (let* ((frames (process-get process 'frames))
             (line (car frames)))
        (process-put process 'frames (cdr frames))
        ;; Nothing waits: no record is kept by the queue's tail.
        (unless (cdr frames) (process-put process 'frames-tail nil))
        (let ((record (and (stringp line)
                           (ignore-errors
                             ;; JSON false and null are kept, so a tool's input
                             ;; written back (an approval) is the one the harness sent.
                             (json-parse-string (decode-coding-string line 'utf-8)
                                                :object-type 'hash-table :null-object :null :false-object :false)))))
          (condition-case err
              (romacs-agent--apply-attachment-record session process record)
            (error (romacs-agent--record-failed session err))))))))

(defun romacs-agent--connection-closed (session)
  "Handle the end of SESSION's active supervisor attachment."
  ;; Ended before it acknowledged, the supervisor launched for it is
  ;; no longer awaited; what follows may launch the next.
  (remhash (romacs-agent-id session) romacs-agent--launched)
  (let ((aborted (not (romacs-agent-caught-up session))))
    (setf (romacs-agent-connection session) nil)
    ;; What fails there never keeps it attached nor from attaching again.
    (when aborted
      (with-demoted-errors "romacs-agent: after a replay cut short: %S"
        (romacs-agent--run-hook 'romacs-agent-replay-aborted-functions session))))
  (romacs-agent-relay-detached (romacs-agent-id session))
  ;; A run so short its supervisor left before answering the
  ;; attachment: its journal has what was not sent.
  (when (and (romacs-agent--per-turn-p session) (not (eq (romacs-agent-state session) 'idle)))
    (romacs-agent--caught-up-p session))
  (if (and (romacs-agent--per-turn-p session) (eq (romacs-agent-state session) 'idle))
      (romacs-agent--run-ended session)
    (unless (eq (romacs-agent-state session) 'ended)
      (setf (romacs-agent-state session) (if (romacs-agent-stopped session) (romacs-agent--ended-state session) 'detached)))
    (romacs-agent--raise session (list :type 'status :text (cond ((romacs-agent-reaped-p session) "asleep")
                                                                  ((romacs-agent-stopped session) "stopped")
                                                                  (t "detached"))))
    ;; Spoken to while it stopped: resumed to take it.  Not when a
    ;; selection restarted it: that resumes it once the selection is
    ;; in effect, below, and a resume now would run the old one.
    (when (and romacs-agent--resume-function
               (romacs-agent-stopped session) (romacs-agent-queue session)
               (not (romacs-agent-pending-selection session))
               ;; A relaunch resumes it.
               (not (gethash session romacs-agent--relaunching)))
      (funcall romacs-agent--resume-function session))
    (romacs-agent--reattach-later session)
    ;; The harness gone (a turn cut, a restart asked for): a selection
    ;; waiting for it takes effect.
    (when (and romacs-agent--settle-function (romacs-agent-pending-selection session))
      (funcall romacs-agent--settle-function session)))
  ;; Notes it did not write: through whatever comes next, or another host.
  (romacs-agent--held-host session))

(defun romacs-agent--sentinel (process _event)
  "PROCESS, an attachment, ended: once its records waiting are handled
\(`romacs-agent--drain'), its session is detached, or its run ends."
  (cond
   ((process-live-p process))
   ;; Its end comes after its records, as they were sent.
   ((or (process-get process 'draining) (romacs-agent--output-waits-p process))
    (process-put process 'ended t)
    (romacs-agent--drain-soon process))
   (t
    (let ((session (process-get process 'romacs-agent)))
      (when (eq (romacs-agent-connection session) process)
        (romacs-agent--connection-closed session))))))

(defconst romacs-agent--reattach-delays '(1 2 4 8 15 30 60)
  "Seconds before each look for a supervisor that still listens after its
attachment ended: another server leaving it (a restart's predecessor), or
its writes timing out on a server too busy to read (a restart's replay of
every journal at once).")

(defvar romacs-agent--reattaching (make-hash-table :test #'eq :weakness 'key)
  "How many times each session has looked for its supervisor again since
its attachment ended (`romacs-agent--reattach-later').  Kept beside the
session record, not in it: records made by an earlier definition of it
\(a live load) work here the same.")

(defun romacs-agent--reattach-later (session)
  "Attach SESSION again a moment from now, when its supervisor still
listens and it has looked fewer times than `romacs-agent--reattach-delays'
says: one that has ended its journal, or been cancelled, is left as it is."
  (let* ((tries (gethash session romacs-agent--reattaching 0))
         (delay (nth tries romacs-agent--reattach-delays)))
    (when (and delay (not (romacs-agent--per-turn-p session)) (not (romacs-agent-cancelled session))
               (not (eq (romacs-agent-state session) 'ended)) (not (romacs-agent-stopped session))
               (file-exists-p (romacs-agent-host-socket session)))
      (puthash session (1+ tries) romacs-agent--reattaching)
      (run-at-time delay nil #'romacs-agent--reattach session))))

(defun romacs-agent--reattach (session)
  "Attach SESSION again, unless something has meanwhile."
  (when (and (eq (romacs-agent-loaded (romacs-agent-id session)) session)
             (not (romacs-agent-cancelled session))
             (not (process-live-p (romacs-agent-connection session)))
             (eq (romacs-agent-state session) 'detached))
    (romacs-agent--attach session 0)))

(defun romacs-agent--attach (session &optional tries steal)
  "Attach to SESSION's supervisor and replay what this server has not seen.
Retried for a while: a new supervisor takes a moment to listen.  Never a
second time while it is attached (a retry come late, another caller): a
second attachment is refused by its supervisor, and the first, no longer
known, would go on unseen; STEAL takes it over, the first let go.
One a worker folds still attaches once it is folded, and this is nil:
its supervisor would replay to the editor every record past its kept
state, which may be most of its history."
  (if (and (not steal) (process-live-p (romacs-agent-connection session)))
      (romacs-agent-connection session)
    (romacs-agent--connect session tries steal)))

(defun romacs-agent--connect-failed (session tries steal)
  "Handle a failed socket connection to SESSION's supervisor."
  (cond ;; Stopped here, its socket left behind: ended, not lost, whatever
        ;; an earlier run's journaled exit replays as.
        ((romacs-agent-stopped session)
         (romacs-agent--caught-up-p session)
         (setf (romacs-agent-state session) (romacs-agent--ended-state session))
         (romacs-agent--changed session)
         (romacs-agent--no-supervisor session)
         nil)
        ((romacs-agent--caught-up-p session)
         ;; It ended before this server attached: its journal says it all.
         ;; The run's end may launch the next, which takes its notes; else
         ;; they find another host.
         (remhash (romacs-agent-id session) romacs-agent--launched)
         (prog1 (romacs-agent--run-ended session)
           (romacs-agent--held-host session)))
        ((> (or tries 0) 0)
         (run-at-time 0.1 nil #'romacs-agent--attach session (1- tries) steal))
        ;; Not a record from any supervisor: none ever ran.
        ((not (romacs-agent--recorded-p session))
         (romacs-agent--raise session (list :type 'unstarted :seq (1+ (romacs-agent-seq session))
                                            :text "its supervisor never started"))
         (romacs-agent--no-supervisor session)
         nil)
        (t (setf (romacs-agent-state session) 'detached)
           (romacs-agent--raise session (list :type 'status :text "supervisor not reachable"))
           ;; No socket at all: no supervisor of it runs, and its notes
           ;; go through a notes-only host; one there may yet answer,
           ;; and they wait for it.
           (unless (file-exists-p (romacs-agent-host-socket session))
             (romacs-agent--no-supervisor session))
           ;; Tried again a while, as a lost attachment is, while its
           ;; socket is there: no view's opening comes to retry it.
           (romacs-agent--reattach-later session)
           nil)))

(defun romacs-agent--connect (session tries steal)
  "Connect to SESSION's supervisor and ask to attach, TRIES more times
while it does not yet listen; the connection it replaces is let go."
  (condition-case nil
      (let ((old (romacs-agent-connection session))
            (process (romacs-agent--frame (make-network-process
                      :name (format "romacs-agent-%s" (romacs-agent--key (romacs-agent-id session)))
                      :family 'local :service (romacs-agent-host-socket session)
                      :coding 'no-conversion :noquery t
                      :filter #'romacs-agent--filter :sentinel #'romacs-agent--sentinel))))
        (process-put process 'romacs-agent session)
        (setf (romacs-agent-connection session) process (romacs-agent-caught-up session) nil)
        (process-send-string
         process (concat (json-serialize
                          (romacs-mcp--object "attach" (romacs-mcp--object "from" (romacs-agent--attach-from session)
                                                                           "steal" (if steal t :false))))
                         "\n"))
        (when (and (processp old) (process-live-p old)) (delete-process old))
        process)
    (file-error (romacs-agent--connect-failed session tries steal))))

(defun romacs-agent--no-supervisor (session)
  "Stop awaiting SESSION's supervisor and send held notes through another host."
  (remhash (romacs-agent-id session) romacs-agent--launched)
  (romacs-agent--held-host session))

(defun romacs-agent--held-host (session)
  "A host for SESSION's held notes, when it has any (`romacs-agent--ensure-host')."
  (when (gethash (romacs-agent-id session) romacs-agent--held-notes)
    (romacs-agent--ensure-host session)))

(defun romacs-agent--caught-up-p (session)
  "Replay what SESSION's last supervisor journaled since it started, unseen
here; non-nil when that ends with the harness's exit.  While a launch of
SESSION waits for its supervisor, only an exit after a `run' note past
what it had seen as it launched counts: an earlier run's exit is no end
of the one launched.
What the replay folded is kept, so the next start reads on from there."
  (when (romacs-agent-journal-start session)
    (let* ((launching (gethash (romacs-agent-id session) romacs-agent--launched))
           ;; Its run's records follow the seq seen as it launched, however
           ;; many tries have read some of them since.
           (seen (if (integerp launching) launching (romacs-agent-seq session)))
           (ran nil) (ended nil))
      (romacs-agent--read-journal
       session (lambda (record)
                 (cond ((and launching (romacs-agent--note-p record "run") (> (or (gethash "seq" record) 0) seen))
                        (setq ran t ended nil))
                       ((and (not (eq (gethash "exit" record :absent) :absent)) (or ran (not launching)))
                        (setq ended t)))
                 (romacs-agent--record session record))
       (romacs-agent-journal-start session))
      (when (and (not ended)
                 (let ((status (romacs-agent--read-status session)))
                   (and status (equal (gethash "state" status) "exited")
                        (or (not launching) (> (or (gethash "seq" status) 0) seen)))))
        (let ((status (romacs-agent--read-status session)))
          (romacs-agent--apply-status session status)
          (setf (romacs-agent-state session) (romacs-agent--ended-state session))
          (setq ended t)))
      ended)))

(defun romacs-agent--run-ended (session)
  "A per-turn harness's run ended: a new selection applies, then the next
waiting message starts a turn."
  (when (and romacs-agent--settle-function (romacs-agent--per-turn-p session) (eq (romacs-agent-state session) 'idle))
    (funcall romacs-agent--settle-function session)))

;;; Held notes and notes-only host

(defvar romacs-agent--note-hosts (make-hash-table :test #'equal)
  "Each session id to the connection to the notes-only host started for
it, or t while that host starts.  Its own, never the session's
connection: the session has no supervisor attached, whatever it says.")

(defvar romacs-agent--held-notes (make-hash-table :test #'equal)
  "Each session id to its notes waiting for its supervisor, oldest first,
each with its `romacsNote' id: one runs, or starts, and is not attached
here.  Sent through it each time it acknowledges this server's
attachment, and let go once its record of the note comes back
\(`romacs-agent--held-echoed'); never numbered here.")

(defvar romacs-agent--launched (make-hash-table :test #'equal)
  "The ids of the sessions whose supervisor this server launched and has
not attached to, or seen fail, yet, each to the seq it had seen as it
launched: the launched run's records come after it.")

(defconst romacs-agent--notes-tries 5
  "How many notes-only hosts in a row a session's held notes are tried
through, a second apart, before they wait for its next note or a drain.")

(defvar romacs-agent--notes-retrying (make-hash-table :test #'equal)
  "The ids of the sessions whose held notes wait a moment for another
notes-only host (`romacs-agent--notes-again').")

(defvar romacs-agent--notes-tried (make-hash-table :test #'equal)
  "Each session id to how many notes-only hosts in a row ended with its
notes still held.")

(defun romacs-agent--check-note (session)
  "Refuse (`user-error') a note for SESSION its journal cannot take here:
detached, its supervisor perhaps running, the journal is that
supervisor's, numbered by it; this server writes it nothing until
attached (another may be)."
  (when (and (eq (romacs-agent-state session) 'detached)
             (not (process-live-p (romacs-agent-connection session)))
             (not (romacs-agent--per-turn-p session))
             ;; What answers at its socket may be the notes-only host
             ;; started here for it, which takes the note.
             (not (gethash (romacs-agent-id session) romacs-agent--note-hosts))
             (romacs-agent-host-socket session) (romacs-agent--supervisor-listens-p session))
    (user-error "Session %s is detached: attach to it (show its chat) first" (romacs-agent-title session))))

(defun romacs-agent--flush-batch-notes ()
  "In `--batch', wait for held notes to echo through their host before exiting.
Interactive sessions and warm restarts never install or run this hook."
  (when (and noninteractive (> (romacs-agent-held-notes-count) 0))
    (romacs-agent--held-hosts)
    (let ((deadline (+ (float-time) 10.0)))
      (while (and (> (romacs-agent-held-notes-count) 0)
                  (romacs-agent-held-notes-live-p)
                  (< (float-time) deadline))
        (accept-process-output nil 0.05)))
    (when (> (romacs-agent-held-notes-count) 0)
      (romacs-agent--held-given-up))))

(defun romacs-agent--note (session note)
  "Record NOTE in SESSION's records, through the host that writes them: its
supervisor, or a notes-only host started for it
\(`romacs-agent--ensure-host').  The note is held until its record comes
back (`romacs-agent--held-echoed'), so one a stolen or ended attachment
never wrote goes again through the next.  This server never numbers or
writes a session's records itself.  Refused while detached from a
supervisor that may run (`romacs-agent--check-note')."
  (romacs-agent--check-note session)
  (let ((connection (romacs-agent-connection session)) (held (copy-hash-table note)))
    ;; Known by its id when its record comes back: let go then.
    ;; Unique across editors: a note an earlier one held, journaled, is
    ;; never taken for this one's echo.
    (puthash "romacsNote" (romacs-agent--uuid) held)
    (puthash (romacs-agent-id session)
             (append (gethash (romacs-agent-id session) romacs-agent--held-notes) (list held))
             romacs-agent--held-notes)
    (when noninteractive
      (add-hook 'kill-emacs-hook #'romacs-agent--flush-batch-notes 89))
    (if-let* ((host (if (process-live-p connection) connection (romacs-agent--notes-attached session))))
        (process-send-string host (concat (json-serialize (romacs-mcp--object "note" held)) "\n"))
      (romacs-agent--ensure-host session))))

(defun romacs-agent--notes-attached (session)
  "The connection to SESSION's notes-only host once that host has
acknowledged it, else nil."
  (let ((host (gethash (romacs-agent-id session) romacs-agent--note-hosts)))
    (and (processp host) (process-live-p host) (process-get host 'attached) host)))

(defun romacs-agent--ensure-host (session)
  "A host to write SESSION's held notes: its supervisor, attached when one
may run, else a notes-only host started off the main VM.  Nothing while
a host is on its way: it takes them as it attaches."
  (let ((id (romacs-agent-id session)))
    (cond ((process-live-p (romacs-agent-connection session)))
          ((gethash id romacs-agent--launched))
          ((gethash id romacs-agent--note-hosts))
          ((romacs-agent--supervisor-may-run-p session)
           (romacs-agent--attach session romacs-agent--launch-tries))
          ;; Its directory removed: the session is gone, and its notes
          ;; with it; no host makes it again.
          ((not (file-directory-p (romacs-agent-dir session)))
           (remhash id romacs-agent--held-notes))
          ((null (gethash id romacs-agent--held-notes)))
          (t (funcall romacs-agent--notes-host session)))))

(defvar romacs-agent--notes-host #'romacs-agent--launch-notes
  "Start a notes-only host for a session: the real one, a process.  A
test puts in its place one that writes the held notes and echoes them.")

(defun romacs-agent--launch-notes (session)
  "Start a notes-only host for SESSION, asynchronously, and attach to it:
it journals the notes held for SESSION, numbered on from its last seq,
and ends as this server lets go."
  (let* ((id (romacs-agent-id session))
         (command (append (list (romacs-agent--program "romacs-agent-host") "--dir" (romacs-agent-dir session)
                                "--socket" (romacs-agent-host-socket session))
                          (romacs-agent--seq-floor session)
                          (list "--notes-only"))))
    (make-directory (file-name-directory (romacs-agent-host-socket session)) t)
    (puthash id t romacs-agent--note-hosts)
    (make-process :name (format "romacs-agent-notes-%s" (romacs-agent--key id)) :noquery t
                  :connection-type 'pipe :buffer nil :command (cons "setsid" (cons "--fork" command))
                  :sentinel #'ignore)
    (romacs-agent--notes-connect session romacs-agent--launch-tries)))

(defun romacs-agent--notes-connect (session tries)
  "Connect to SESSION's notes-only host, TRIES more times 0.1 s apart
while it does not yet listen; given up, its notes stay held."
  (let ((id (romacs-agent-id session)))
    (when (eq (gethash id romacs-agent--note-hosts) t)
      (condition-case nil
          (let ((host (romacs-agent--frame
                       (make-network-process
                        :name (format "romacs-agent-notes-%s" (romacs-agent--key id))
                        :family 'local :service (romacs-agent-host-socket session)
                        :coding 'no-conversion :noquery t
                        :filter #'romacs-agent--filter :sentinel #'romacs-agent--notes-sentinel))))
            (process-put host 'romacs-agent session)
            (process-put host 'notes-only t)
            (puthash id host romacs-agent--note-hosts)
            (process-send-string
             host (concat (json-serialize (romacs-mcp--object "attach" (romacs-mcp--object "from" (max 1 (romacs-agent-seq session))
                                                                                          "steal" :false)))
                          "\n")))
        (file-error
         (if (> tries 0) (run-at-time 0.1 nil #'romacs-agent--notes-connect session (1- tries))
           (remhash id romacs-agent--note-hosts)
           (romacs-agent--notes-again session)))))))

(defun romacs-agent--notes-sentinel (process _event)
  "A connection to a notes-only host ended: that host ends with it; notes
it did not write go through another (`romacs-agent--notes-again')."
  (unless (process-live-p process)
    (let ((session (process-get process 'romacs-agent)))
      (when (eq (gethash (romacs-agent-id session) romacs-agent--note-hosts) process)
        (remhash (romacs-agent-id session) romacs-agent--note-hosts)
        (romacs-agent--notes-again session)))))

(defun romacs-agent--notes-again (session)
  "SESSION's notes-only host is gone with notes still held: another is
started for them a second later, a few times in a row."
  (let ((id (romacs-agent-id session)))
    (if (null (gethash id romacs-agent--held-notes)) (remhash id romacs-agent--notes-tried)
      (when (and (< (gethash id romacs-agent--notes-tried 0) romacs-agent--notes-tries)
                 (not (gethash id romacs-agent--notes-retrying)))
        (puthash id (1+ (gethash id romacs-agent--notes-tried 0)) romacs-agent--notes-tried)
        ;; On its way meanwhile: a drain waits for it.
        (puthash id t romacs-agent--notes-retrying)
        (run-at-time 1 nil (lambda ()
                             (remhash id romacs-agent--notes-retrying)
                             (romacs-agent--ensure-host session)))))))

(defun romacs-agent--held-hosts ()
  "Start a host for each session's held notes that none is on its way
to: a batch process's exit then waits for them
\(`romacs-agent--flush-batch-notes')."
  (maphash (lambda (id _notes)
             (when-let* ((session (romacs-agent-loaded id)))
               (remhash id romacs-agent--notes-tried)
               (romacs-agent--ensure-host session)))
           (copy-hash-table romacs-agent--held-notes)))

(defun romacs-agent--held-given-up ()
  "A batch process ends with notes still held: name each session's, by
their types, in the log and the usage log."
  (maphash (lambda (id notes)
             (let ((types (mapcar (lambda (note) (format "%s" (gethash "type" note))) notes)))
               (message "romacs-agent: %d notes of session %s not saved: %s" (length notes) id (string-join types ", "))
               (when (fboundp 'romacs-usage-log-note)
                 (romacs-usage-log-note "agent-notes-not-saved" :session id :notes (vconcat types)))))
           romacs-agent--held-notes))

(defun romacs-agent--end-notes-host (session)
  "Let SESSION's notes-only host go, starting or attached: it ends, and
frees the session's lock, once let go (or, never attached, a moment
later).  An attachment that meets it where a supervisor is looked for
lets it go and looks again; notes it did not echo stay held."
  (let ((host (gethash (romacs-agent-id session) romacs-agent--note-hosts)))
    (remhash (romacs-agent-id session) romacs-agent--note-hosts)
    (when (and (processp host) (process-live-p host)) (delete-process host))))

(defun romacs-agent--notes-written (session)
  "SESSION's notes-only host has written every note held: let it go, so it
ends."
  (when-let* (((null (gethash (romacs-agent-id session) romacs-agent--held-notes)))
              (host (gethash (romacs-agent-id session) romacs-agent--note-hosts))
              ((processp host)))
    (run-at-time 0 nil (lambda ()
                         ;; A note made meanwhile went to it: kept.
                         (when (and (process-live-p host) (null (gethash (romacs-agent-id session) romacs-agent--held-notes)))
                           (delete-process host))))))

(defun romacs-agent--held-echoed (session record)
  "RECORD, SESSION's, is a held note come back from its supervisor: let
it go.  Never for a replay's copy (`romacs-agent--copies'): it shares
the session's id, and an old note there may share a held one's."
  (when-let* (((not (romacs-agent--replay-copy-p session)))
              (note (gethash "note" record))
              ((hash-table-p note))
              (id (gethash "romacsNote" note))
              (held (gethash (romacs-agent-id session) romacs-agent--held-notes)))
    (let ((rest (cl-remove-if (lambda (h) (equal (gethash "romacsNote" h) id)) held)))
      (if rest (puthash (romacs-agent-id session) rest romacs-agent--held-notes)
        (remhash (romacs-agent-id session) romacs-agent--held-notes)
        (romacs-agent--notes-written session)))))

(defun romacs-agent--supervisor-may-run-p (session)
  "Whether a supervisor of SESSION may be running, not attached here: one
launched here and not yet attached or failed, or one answering at its
socket."
  (or (gethash (romacs-agent-id session) romacs-agent--launched)
      (and (romacs-agent-host-socket session) (file-exists-p (romacs-agent-host-socket session))
           (romacs-agent--supervisor-listens-p session))))

(defun romacs-agent--send-held (session process)
  "Send SESSION's held notes through its supervisor's PROCESS, in order,
as it acknowledges this server's attachment: kept until each comes back
\(`romacs-agent--held-echoed'), so one a refused or stolen attachment
never wrote goes again with the next.  The replay before the
acknowledgement has let go of the ones written already.  A PROCESS
gone meanwhile (its attachment stolen, its host ended) takes none: they
stay held for the next host, and nothing is signalled in the filter
this runs from, whose records after the acknowledgement would be lost."
  (remhash (romacs-agent-id session) romacs-agent--launched)
  (let ((lines (mapcar (lambda (note) (concat (json-serialize (romacs-mcp--object "note" note)) "\n"))
                       (gethash (romacs-agent-id session) romacs-agent--held-notes))))
    (condition-case nil
        (dolist (line lines) (process-send-string process line))
      ;; Its pipe closed as it was written to.
      (error nil))))

(defun romacs-agent-held-notes-count ()
  "How many notes wait for a supervisor that is not attached here."
  (let ((count 0))
    (maphash (lambda (_id notes) (cl-incf count (length notes))) romacs-agent--held-notes)
    count))

(defun romacs-agent-held-notes-live-p ()
  "Whether a host is on its way for some held notes: launched here,
attached, or to start once its session is moved."
  (catch 'live
    (maphash (lambda (id _notes)
               (when (or (gethash id romacs-agent--launched)
                         (gethash id romacs-agent--note-hosts)
                         (gethash id romacs-agent--notes-retrying)
                         (when-let* ((session (romacs-agent-loaded id))) (process-live-p (romacs-agent-connection session))))
                 (throw 'live t)))
             romacs-agent--held-notes)
    nil))

(setq romacs-agent--record-before-function #'romacs-agent--held-echoed
      romacs-agent--after-record-function #'romacs-agent--step)

(provide 'romacs-agent-attach)
;;; romacs-agent-attach.el ends here
