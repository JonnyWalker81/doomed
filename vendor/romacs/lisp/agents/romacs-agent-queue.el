;;; romacs-agent-queue.el --- Draft submission and queued messages -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Queue item representation, admission, coalescing, dispatch, draft
;; submission (`romacs-agent-submit'), slash-command routing, and user
;; queue management (hold, edit, reorder, drop, and durable backing).

;;; Code:

(require 'cl-lib)
(require 'seq)
(require 'romacs-agent)
(require 'romacs-mcp)

(declare-function romacs-agent-mark "romacs-agent-fold" (id kind on))
(declare-function romacs-agent-events-p "romacs-agent-events" (session))

;;; Queue items, holds, admission and dispatch

(defvar romacs-agent-hold-functions nil
  "Functions of a session saying whether something holds its messages:
any true holds them (`romacs-agent--held-p').")

(defun romacs-agent--held-p (session)
  "Whether SESSION's messages wait whatever its harness does: a rollback
or a renewal (romacs-agent-renew.el) holds them for the conversation it
leaves them to, a renewal until its new conversation's run starts, and a
relaunch until the run it ends has gone."
  (or (plist-get (romacs-agent-driver-state session) :rolling-back)
      (plist-get (romacs-agent-driver-state session) :relaunching)
      (romacs-agent-renewing session)
      (run-hook-with-args-until-success 'romacs-agent-hold-functions session)))

;; A message for a harness is an item of its queue, written by one
;; dispatcher when one predicate says it may be (romacs#308): whether a
;; message may go is never decided where it is sent.

(cl-defstruct (romacs-agent-item (:type list) (:copier nil)
                                 (:constructor romacs-agent-item
                                               (text &key images messages delivered valid (kind 'now) own token id position kept user)))
  "A message waiting for its harness.  KIND says when it may go: `now', a
steer into the turn under way as it was sent (TURN, that turn's number,
set at admission) while that turn runs and its harness can steer it,
else as a new turn; `next' only as a new turn.  OWN, Romacs's own
prompt (`romacs-agent--input'), goes as a new turn through the hold whose
TOKEN it carries.  VALID, when given, is asked as it would go: nil drops
it.  DELIVERED is called once it is written.  IMAGES and MESSAGES as
`romacs-agent--input' says.  One that is all data (no DELIVERED, no
VALID, no TOKEN) is kept across a restart (`romacs-agent--keep-item'):
ID names it, POSITION orders it, KEPT says its record is there.  FRONT:
put ahead of what waited (`romacs-agent--enqueue-first').  USER: its user
wrote it in a chat, theirs to change (`romacs-agent-queue-own-p').  HELD:
the user edits it, so it and what waits behind it wait
\(`romacs-agent-queue-hold'); `sending' from the moment the dispatcher
takes it, `written' once it is, no longer theirs to change
\(`romacs-agent--written')."
  text images messages delivered valid kind own token turn id position kept front user held)

(defvar romacs-agent--queue-quiet nil
  "Non-nil while a queue is rebuilt whole: its views are told once, after.")

(defun romacs-agent--turn-under-way-p (session)
  "Whether SESSION's records, or the message written last, have a turn
under way: a new turn waits for its end."
  (or (memq (romacs-agent-state session) '(running waiting-approval))
      (> (or (romacs-agent-input-seq session) 0) (romacs-agent-completed-seq session))))

(defun romacs-agent--steerable-p (session)
  "Whether SESSION's harness takes a message into the turn under way: its
driver's :steerable says, else any turn may be steered."
  (funcall (or (romacs-agent--harness-get session :steerable) #'always) session))

(defun romacs-agent--may-write-p (session item)
  "Whether ITEM may be written to SESSION's harness now: the gate is open
for it (`romacs-agent--open-p') and it goes as a new turn or a steer
\(`romacs-agent--goes-p')."
  (and (romacs-agent--open-p session (romacs-agent-item-token item)) (romacs-agent--goes-p session item)))

(defun romacs-agent--open-p (session token)
  "Whether SESSION's harness takes a message now, whatever it is.  Nothing
goes while a worker folds SESSION, it waits at its usage limit to move
on (its `limited' says `:moving'), its selection changes, or a rollback, a
renewal or a relaunch holds it (but the holder's own prompt, of TOKEN).  A
per-turn harness's starts a turn when none runs.  A persistent harness's
goes on the current attachment only, once it has replayed its records
\(caught up), its driver is ready and the line it wrote last is journaled
back, never to a harness stopped or ended."
  (and (not (plist-get (romacs-agent-limited session) :moving))
       (not (romacs-agent-pending-selection session))
       (if token (eq token (romacs-agent--held-p session)) (not (romacs-agent--held-p session)))
       (if (romacs-agent--per-turn-p session)
           ;; Its last run retired: its supervisor gone.
           (not (or (process-live-p (romacs-agent-connection session))
                    (memq (romacs-agent-state session) '(starting running waiting-approval))))
         (and (process-live-p (romacs-agent-connection session))
              (romacs-agent-caught-up session)
              (not (memq (romacs-agent-state session) '(ended unstarted detached)))
              (romacs-agent--ready-p session)
              (not (romacs-agent-startup-pending session))
              ;; Its mark is a file: asked last.
              (not (romacs-agent-stopped session))))))

(defun romacs-agent--goes-p (session item)
  "Whether ITEM goes to SESSION's open harness now: a new turn when none
is under way, a waiting message when the open turn is parked on
background workers (`romacs-agent--background-waiting-p'), else a steer
of the turn it was sent into, still running."
  (or (romacs-agent--per-turn-p session)
      (not (romacs-agent--turn-under-way-p session))
      (and (romacs-agent--background-waiting-p session)
           (romacs-agent--steerable-p session)
           (not (romacs-agent--cwd-gone-p session)))
      (romacs-agent--steer-p session item)))

(defun romacs-agent--steer-p (session item)
  "Whether ITEM steers SESSION's turn under way: the turn it was sent into,
which its harness can steer."
  (and (eql (romacs-agent-item-turn item) (romacs-agent-turns session))
       (romacs-agent--steerable-p session)
       ;; Its directory gone, it waits for the turn's end, and the run
       ;; that follows (`romacs-agent--stranded-p').
       (not (romacs-agent--cwd-gone-p session))))

(defun romacs-agent--pending-renewal-input (session)
  "The pending continuation of SESSION's automatic renewal, if any."
  (when (and (romacs-agent-brief session) (romacs-agent--live-p session)
             (not (romacs-agent-settled-p session)))
    (plist-get (romacs-agent-driver-state session) :renew-continuation)))

(defun romacs-agent--renewal-item (session)
  "The fallback message of SESSION's automatic renewal, when it may go."
  (when-let* ((prompt (romacs-agent--pending-renewal-input session))
              (item (romacs-agent-item
                     prompt :kind 'next :own romacs-agent--renew-continuation
                     :valid (lambda ()
                              (and (not (romacs-agent-queue session))
                                   (equal prompt (romacs-agent--pending-renewal-input session))))))
              ((romacs-agent--may-write-p session item)))
    item))

(defun romacs-agent--next-item (session)
  "The first message SESSION may send now, or nil.
A steer may pass a message waiting for a new turn.  A hold's own prompt
waits first.  An automatic renewal supplies a message to an empty queue."
  (if-let* ((head (car (romacs-agent-queue session))))
      ;; Its gate asked first: a hold predicate may wait, and what waits
      ;; may change meanwhile, so the head is read again after.
      (when (and (romacs-agent--open-p session (romacs-agent-item-token head))
                 (eq head (car (romacs-agent-queue session))))
        (cond ((romacs-agent-item-held head) nil)
              ((romacs-agent--goes-p session head) head)
              ;; A steer passes what waits for a new turn, never what its
              ;; user holds: that and what waits behind it wait.
              (t (cl-loop for item in (cdr (romacs-agent-queue session))
                          until (romacs-agent-item-held item)
                          when (and (romacs-agent-item-turn item) (romacs-agent--steer-p session item))
                          return item))))
    ;; Its directory gone, the run that follows takes it (`romacs-agent--stranded-p').
    (unless (romacs-agent--cwd-gone-p session) (romacs-agent--renewal-item session))))

(defun romacs-agent--wanted-item-p (session item)
  "Whether ITEM is still wanted at dispatch time.  A VALID that fails
cannot say so: ITEM is not, its failure said on SESSION, and nothing
behind it waits on it."
  (let ((valid (romacs-agent-item-valid item)))
    (or (null valid)
        (condition-case err (funcall valid)
          (error (romacs-agent--raise session (list :type 'error :text (format "A message was not sent: %s"
                                                                              (error-message-string err))))
                 nil)))))

(defun romacs-agent--encodable-p (item)
  "Whether ITEM is text JSON carries: its text, images and messages as
its line and its record hold them.  One that is not (a raw byte, as a
Lisp caller's string can hold) goes to no harness and no store."
  (ignore-errors
    (json-serialize (vconcat (list (romacs-agent-item-text item)) (romacs-agent-item-images item)
                             (mapcar #'romacs-agent--message-json (romacs-agent-item-messages item))))
    t))

(defun romacs-agent--validate-queue-group (session head)
  "Return (PARTS . STALE) for HEAD's turn in SESSION's queue, calling
followers' validators.  A steer passing the queue's head goes alone."
  (let ((queue (romacs-agent-queue session)) (parts (list head)) (stale nil))
    (when (and (eq head (car queue)) (romacs-agent--joinable-p head))
      (let ((results (romacs-agent--results-p head)))
        ;; A validator can reorder items farther down the queue.
        (cl-loop for item in (cdr queue)
                 while (romacs-agent--queue-group-follower-p item results)
                 do (if (romacs-agent--wanted-item-p session item) (push item parts) (push item stale)))))
    (cons (nreverse parts) stale)))

(defvar romacs-agent--writing nil
  "The queue items whose line is being written (`romacs-agent--write-queue-group').")

(defvar romacs-agent--failed nil
  "While `romacs-agent--opened' dispatches a session: (SESSION . ITEMS),
ITEMS the ones of SESSION whose write or delivery failed, as that failure
leaves the dispatch (`romacs-agent--send-queue-group').  Nil otherwise.")

(defun romacs-agent--written (unsure)
  "The items being written (`romacs-agent--writing') are: `written',
never sent or restored again, and so are the drafts they are
\(`romacs-agent--draft-written'), or, UNSURE, `unconfirmed' ones: their
line cut short as it went, it may not have gone, and goes no second time."
  (let ((inhibit-quit t))
    (dolist (part romacs-agent--writing)
      (setf (romacs-agent-item-held part) 'written)
      (romacs-agent--draft-written (romacs-agent-item-id part))
      (when unsure (romacs-agent--draft-unsure (romacs-agent-item-id part))))))

(defun romacs-agent--sent (write)
  "Call WRITE, which sends a line (or starts a turn), and commit what is
written at the moment it returns, nothing quitting between
\(`romacs-agent--written').  A quit within WRITE commits it unsure: a
message cut by C-g as it is sent may be lost, never sent twice."
  (let ((inhibit-quit t))
    (condition-case err
        (let ((inhibit-quit nil)) (funcall write))
      (quit (romacs-agent--written t) (signal (car err) (cdr err))))
    (romacs-agent--written nil)))

(defun romacs-agent--write-queue-group (session next parts)
  "Write PARTS as one turn, restoring NEXT's queue record on a failure
before it was written (`romacs-agent--written'), never after.  They are
`sending' while it is written."
  (romacs-agent--unkeep-item session next)
  (condition-case err
      (progn
        (dolist (part parts) (setf (romacs-agent-item-held part) 'sending))
        (let ((romacs-agent--writing parts))
          (romacs-agent--write session (romacs-agent--joined parts))
          ;; A write that returned has written: committed as its line was,
          ;; and so here should it have written no line through `romacs-agent--sent'.
          (unless (eq (romacs-agent-item-held (car parts)) 'written) (romacs-agent--written nil))))
    ((error quit)
     (unless (eq (romacs-agent-item-held (car parts)) 'written)
       (dolist (part parts) (setf (romacs-agent-item-held part) nil))
       (romacs-agent--keep-item session next))
     (signal (car err) (cdr err)))))

(defun romacs-agent--notify-delivered (parts)
  "Call each of PARTS' delivery callbacks and propagate the first failure."
  (let ((failed nil))
    (dolist (part parts)
      (when-let* ((delivered (romacs-agent-item-delivered part)))
        (condition-case err (funcall delivered)
          ((error quit) (setq failed (or failed err))))))
    (when failed (signal (car failed) (cdr failed)))))

(defun romacs-agent--send-queue-group (session next)
  "Write NEXT with its group and retire the accepted and stale entries:
once written, whatever follows the write.  Should the write or their
delivery fail, the group is what failed (`romacs-agent--failed')."
  (pcase-let ((`(,parts . ,stale) (romacs-agent--validate-queue-group session next)))
    (condition-case err
        (progn
          ;; A kept row restored after the write is skipped by its journaled id.
          (unwind-protect (romacs-agent--write-queue-group session next parts)
            ;; Get every accepted entry off the queue before a view or a quit can run.
            (when (eq (romacs-agent-item-held (car parts)) 'written)
              (let ((inhibit-quit t) (romacs-agent--queue-quiet t))
                (dolist (part (append parts stale)) (romacs-agent--dequeue session part)))))
          (romacs-agent--after-write "romacs-agent--changed" (lambda () (romacs-agent--changed session)))
          (romacs-agent--observe (lambda () (romacs-agent--notify-delivered parts))))
      ((error quit)
       (when (eq (car romacs-agent--failed) session) (setcdr romacs-agent--failed parts))
       (signal (car err) (cdr err))))))

(defun romacs-agent--dispatch-one (session)
  "Send or discard the next eligible item.  Return non-nil on progress:
an item written, or taken out of the queue.  A renewal's prompt let go
is none: in no queue, it would be the next item again.
A queued item is captured `sending' as it is chosen, before anything can
wait (its validator), so nothing takes it out of the queue or changes it
meanwhile; unwritten, it is let go again."
  (when (eq (car romacs-agent--failed) session) (setcdr romacs-agent--failed nil))
  (when-let* ((next (romacs-agent--next-item session)))
    (when (memq next (romacs-agent-queue session))
      (setf (romacs-agent-item-held next) 'sending))
    (unwind-protect
        (cond ((not (romacs-agent--wanted-item-p session next)) (romacs-agent--dequeue session next))
              ((romacs-agent--encodable-p next) (romacs-agent--send-queue-group session next) t)
              (t (prog1 (romacs-agent--dequeue session next)
                   (romacs-agent--raise session (list :type 'error :text "A message was not sent: its text is not UTF-8")))))
      (when (eq (romacs-agent-item-held next) 'sending) (setf (romacs-agent-item-held next) nil)))))

(defun romacs-agent--dispatch (session)
  "Drain SESSION's eligible messages, deferring reentrant dispatch requests.
A harness whose directory is gone runs again first, from another
\(`romacs-agent--stranded-p'): they go to that run."
  (cond ((romacs-agent-dispatch session) (setf (romacs-agent-dispatch session) 'again))
        ((romacs-agent--stranded-p session) (romacs-agent--relaunch session))
        (t (setf (romacs-agent-dispatch session) 'busy)
           (unwind-protect
               (let ((more t))
                 (while more
                   (setq more (or (romacs-agent--dispatch-one session)
                                  (eq (romacs-agent-dispatch session) 'again)))
                   (setf (romacs-agent-dispatch session) 'busy)))
             (setf (romacs-agent-dispatch session) nil)))))

;; Messages from other sessions that wait for a new turn go in one turn
;; (romacs#405): a turn each, a lane with a backlog would read its
;; parent's answers several turns late, each turn as long as its work.

(defun romacs-agent--joinable-p (item)
  "Whether ITEM may go in one turn with others like it: messages from
other sessions waiting for a new turn, nothing else riding on its write
\(no images, no hold's prompt, none kept across a restart, whose record
names the one item it was), not sent first (an interrupt's, which goes
alone), and not held by its user (who edits it: what waits behind it
waits); the dispatcher's own capture of it (`sending') is no hold."
  (and (eq (romacs-agent-item-kind item) 'next) (romacs-agent-item-messages item)
       (not (or (romacs-agent-item-images item) (romacs-agent-item-own item) (romacs-agent-item-token item)
                (romacs-agent-item-front item) (eq (romacs-agent-item-held item) t) (romacs-agent--keepable-p item)))))

(defun romacs-agent--results-p (item)
  "Whether ITEM delivers delegated tasks' results: its text is theirs."
  (and (cl-some (lambda (m) (plist-get m :wake)) (romacs-agent-item-messages item)) t))

(defun romacs-agent--queue-group-follower-p (item results)
  "Whether ITEM can follow a queue head whose result flag is RESULTS: one
not encodable ends the group, let go as a head."
  (and (romacs-agent--joinable-p item) (eq (romacs-agent--results-p item) results)
       (romacs-agent--encodable-p item)))

(defun romacs-agent--joined (parts)
  "PARTS, the wanted messages of a queue group, as the one item
written: the only one as it is; else their texts in order, and their
messages, each with its own text (results' text is the delivery's)."
  (if (null (cdr parts)) (car parts)
    (romacs-agent-item
     (mapconcat #'romacs-agent-item-text parts "\n\n")
     :kind 'next
     :messages (cl-loop for part in parts
                        append (mapcar (lambda (m) (if (plist-get m :text) m
                                                     (plist-put (copy-sequence m) :text (romacs-agent-item-text part))))
                                       (romacs-agent-item-messages part))))))

(defvar romacs-agent--dispatching nil
  "Sessions whose dispatch is due (`romacs-agent--dispatch-soon').")

(defun romacs-agent--dispatch-soon (session)
  "Dispatch SESSION's waiting messages once the editor is idle: after the
record being handled and the hooks it runs (a renewal taking its hold
first).  One timer for however many records come meanwhile."
  (when (and (or (romacs-agent-queue session) (romacs-agent--pending-renewal-input session))
             (not (memq session romacs-agent--dispatching)))
    (push session romacs-agent--dispatching)
    (run-at-time 0 nil (lambda ()
                         (setq romacs-agent--dispatching (delq session romacs-agent--dispatching))
                         (romacs-agent--dispatch session)))))

(defun romacs-agent--write (session item)
  "Write ITEM to SESSION's harness: a per-turn one's starts a turn."
  (if (romacs-agent--per-turn-p session)
      (romacs-agent--sent (lambda () (romacs-agent--turn session (romacs-agent-item-text item) (romacs-agent-item-images item)
                                                      (romacs-agent-item-messages item))))
    (romacs-agent--input session (romacs-agent-item-text item) (romacs-agent-item-images item)
                         (romacs-agent-item-messages item) (romacs-agent-item-own item)
                         (romacs-agent-item-id item))))

(defun romacs-agent--ended-text (session)
  "What a refusal of SESSION, its harness ended, says."
  (format "Session %s has ended: resume it (r) to go on" (romacs-agent-title session)))

(defun romacs-agent--message-ended (session)
  "Refuse a message or a control line to SESSION until its harness is resumed."
  (user-error "%s" (romacs-agent--ended-text session)))

(defun romacs-agent--records-ended-p (session attached)
  "Whether SESSION's records say its harness ended: when ATTACHED, once
the replay has finished."
  (and (memq (romacs-agent-state session) '(ended unstarted))
       (or (not attached) (romacs-agent-caught-up session))))

(defun romacs-agent--check-message-run (session attached)
  "Refuse a message to SESSION if its records say its harness ended.
When ATTACHED, let the replay finish before deciding."
  (when (romacs-agent--records-ended-p session attached)
    (romacs-agent--message-ended session)))

(defun romacs-agent--ended-p (session)
  "Whether SESSION's harness has ended, so no message goes until it is
resumed (`romacs-agent--open' refuses one): its records say so, or it
is neither attached, starting, nor has a supervisor's socket to attach
to.  A per-turn harness's or a stopped one's never has: a message starts
or resumes it.  A socket nothing listens on is found only by attaching."
  (and (not (romacs-agent--per-turn-p session))
       (not (romacs-agent-stopped session))
       (let ((attached (process-live-p (romacs-agent-connection session))))
         (or (romacs-agent--records-ended-p session attached)
             (not (or attached (eq (romacs-agent-state session) 'starting)
                      (when-let* ((socket (romacs-agent-host-socket session))) (file-exists-p socket))))))))

(defun romacs-agent--open (session)
  "Start what lets SESSION's waiting messages go: a supervisor still
running is attached; a stopped harness is resumed once it has gone
\(`romacs-agent--sentinel' resumes it otherwise).  An ended harness is
not resumed by a message: `user-error' says to resume it."
  (cond ((romacs-agent--per-turn-p session))
        ((romacs-agent-stopped session)
         (unless (process-live-p (romacs-agent-connection session)) (romacs-agent-resume session)))
        ((romacs-agent--ended-p session) (romacs-agent--message-ended session))
        ;; Its socket there: attached, else nothing listens on it.
        ((not (or (process-live-p (romacs-agent-connection session)) (eq (romacs-agent-state session) 'starting)
                  (processp (romacs-agent--attach session 0))))
         (romacs-agent--message-ended session))))

(defun romacs-agent--admit (session item &optional first keep)
  "Put ITEM in SESSION's queue (FIRST: ahead of what waits), start what
lets it go, and dispatch.  Refused (`user-error', ITEM not kept) when
SESSION's harness ended: nothing sends it.  KEEP, for a message no sender
keeps (a tool's delivery): kept for the resume instead, the refusal said
on SESSION."
  ;; Sent into a turn under way: a steer of that turn alone.
  (when (and (eq (romacs-agent-item-kind item) 'now) (romacs-agent--turn-under-way-p session))
    (setf (romacs-agent-item-turn item) (romacs-agent-turns session)))
  (let ((kept (if first (romacs-agent--enqueue-first session item) (romacs-agent--enqueue session item))))
    (when (and (eq (car-safe kept) 'error) (romacs-agent-item-user item))
      (romacs-agent--dequeue session item t)
      (if (consp (cadr kept))
          (signal (caadr kept) (cdadr kept))
        (error "%s" (cadr kept)))))
  (if (not keep)
      (romacs-agent--opened session item)
    (condition-case err (romacs-agent--opened session)
      (error (romacs-agent--raise session (list :type 'error :text (error-message-string err))))))
  ;; A message to a settled session, from its user or another session,
  ;; brings it back: it is active again.  Romacs's own prompts do not.
  (when (and (or (romacs-agent-item-user item) (romacs-agent-item-messages item))
             (eql (romacs-agent-settled-seq session) romacs-agent--inactive-settlement))
    (romacs-agent-settle session t))
  item)

(defun romacs-agent--opened (session &optional item)
  "Start what lets SESSION's waiting messages go, and dispatch.  ITEM,
when given, is taken out of the queue should that fail, or its own write
or delivery fail: its sender keeps it, and sends it again.  Another
message's failure is not ITEM's: it is said on SESSION, a message whose
write failed stays first for its next chance, and ITEM waits behind it."
  (let ((romacs-agent--failed (list session)))
    (condition-case err
        (progn
          ;; Not while its selection changes or something holds it: that resumes it.
          (unless (or (romacs-agent-pending-selection session) (romacs-agent--held-p session))
            (romacs-agent--open session))
          (romacs-agent--dispatch session))
      (error
       (if (and (cdr romacs-agent--failed) (not (memq item (cdr romacs-agent--failed))))
           (romacs-agent--raise session (list :type 'error :text (error-message-string err)))
         (when item (romacs-agent--dequeue session item))
         (signal (car err) (cdr err)))))))

(defun romacs-agent-send-later (session text &optional first images valid messages user)
  "Send TEXT to SESSION, with the attached IMAGES, as a turn of its own:
once the turn under way ends, now when none is; FIRST puts it ahead of
the messages already waiting.  VALID, when given, is asked before it
goes: nil drops it.  MESSAGES: from other sessions (`romacs-agent--input').
USER: its user wrote it, theirs to change while it waits."
  (romacs-agent--admit session (romacs-agent-item text :images images :messages messages :valid valid :kind 'next
                                                  :user user)
                       first))

;;; Submitting a draft

;; A draft goes to its session by one admission, `romacs-agent--submit-draft',
;; from this editor's chat (`romacs-agent-submit') or another's through
;; the service: answered once, never before the call returns, and by its
;; draft id, so a draft submitted again under its id is sent once while
;; this editor runs.

(defconst romacs-agent-submit-modes
  '(("now" . send) ("steer" . steer) ("next" . queue) ("interrupt" . interrupt))
  "Each mode of the protocol's `agents/send' and the kind of draft it is:
the kinds `romacs-agent-submit' takes.")

(defconst romacs-agent-submit-refusals
  '((invalid -32602 "bad-params") (no-session -32010 "unknown-session") (closed -32012 "not-live")
    (conflict -32019 "draft-conflict") (owner-unavailable -32603 "internal"))
  "Each reason `romacs-agent-submit' refuses for, with the protocol's error
code and kind that say it (doc/agent-protocol.org, Errors): the service
answers a refusal so, and a remote chat reads the reason back.")

(defun romacs-agent-submit-reason (kind)
  "The refusal reason the protocol's error KIND says: `owner-unavailable'
for a kind no reason has, as for a send that may not have been taken."
  (or (car (cl-find kind romacs-agent-submit-refusals :key #'caddr :test #'equal)) 'owner-unavailable))

(defvar romacs-agent--submit-drafts (make-hash-table :test #'equal)
  "Every draft `romacs-agent--submit-draft' took in this run of the
editor, by the id of the queue item it is (`romacs-agent--submit-item-id'):
\(STATE SESSION-ID DIGEST . WAITING).  STATE is `command' for a slash
command that ran (`romacs-agent-slash-command'), WAITING its answer;
`pending' while it is
admitted, WAITING the callbacks of its repeats; `queued' while its
message waits (`romacs-agent--draft-gone' lets it go should it leave the
queue unwritten); `written' once it is (`romacs-agent--draft-written').
A refusal is not kept: it had no effect, so a retry is a fresh attempt.
Nothing is let go otherwise: kept for the editor's run, not across a
restart.")

(defun romacs-agent-submit-answer (callback answer)
  "Call CALLBACK with ANSWER from a timer: after its caller returns."
  (run-at-time 0 nil callback answer))

(defun romacs-agent-submit-refused (intent reason message)
  "The answer refusing INTENT for REASON, MESSAGE saying why to its user."
  (list :draft-id (plist-get intent :draft-id) :status 'refused :reason reason :message message))

(defun romacs-agent--intent-invalid (intent)
  "Why INTENT is not one `romacs-agent-submit' takes, or nil: its draft id
a UUID, its kind known (`romacs-agent-submit-modes'), its text a string
and its attachments paths, and something to send."
  (let ((kind (plist-get intent :kind)) (text (plist-get intent :text))
        (attachments (plist-get intent :attachments)))
    (cond ((not (romacs-agent--uuid-p (plist-get intent :draft-id))) "A draft id is a UUID")
          ((not (and kind (rassq kind romacs-agent-submit-modes))) (format "No such kind of send: %s" kind))
          ((not (and (stringp text) (proper-list-p attachments) (cl-every #'stringp attachments)))
           "A draft is text and the paths it attaches")
          ((and (string-empty-p text) (null attachments)) "Nothing to send: write a message first"))))

(defun romacs-agent--submit-digest (session-id intent)
  "What INTENT to SESSION-ID sends, as a hash: its session, text and
attachments.  Its draft id named with another is another draft
\(`conflict'); with another kind, the same, its text gone already."
  (secure-hash 'sha1 (encode-coding-string
                      (let ((print-length nil) (print-level nil))
                        (prin1-to-string (list session-id (plist-get intent :text) (plist-get intent :attachments))))
                      'utf-8)))

(defun romacs-agent--submit-conflict (intent)
  "The answer refusing INTENT, whose draft id went before with other text."
  (romacs-agent-submit-refused
   intent 'conflict "This draft went before, as it was then; this send did not: send again to send it as it is now"))

(defun romacs-agent--submit-item-id (scope draft-id)
  "The id of the queue item DRAFT-ID becomes for SCOPE: the draft id for
this editor's chats; for a service peer's, a name-based UUID of SCOPE and
DRAFT-ID, as a queue is kept by session and item id: two peers naming
one draft id are two messages."
  (if (null scope) draft-id
    (let ((hash (secure-hash 'sha1 (encode-coding-string (concat scope "\0" draft-id) 'utf-8))))
      (format "%s-%s-5%s-%x%s-%s" (substring hash 0 8) (substring hash 8 12) (substring hash 13 16)
              (logior 8 (logand (string-to-number (substring hash 16 17) 16) 3))
              (substring hash 17 20) (substring hash 20 32)))))

(defun romacs-agent--submit-placed (session item-id draft-id)
  "The answer accepting DRAFT-ID as it is now: with :queued N while its
message, ITEM-ID, waits in SESSION's queue (nil: none loaded), N its place."
  (let ((place (and session (cl-position item-id (romacs-agent-queue session) :key #'romacs-agent-item-id :test #'equal))))
    (append (list :draft-id draft-id :status 'accepted) (and place (list :queued (1+ place))))))

(defun romacs-agent--draft-written (id)
  "The message of item ID is written: so is the draft it is, if it is one."
  (when-let* ((draft (and id (gethash id romacs-agent--submit-drafts))))
    (setcar draft 'written)))

(defun romacs-agent--draft-unsure (id)
  "The message of item ID may not have gone, its line cut short: the
draft it is, if it is one, is `unconfirmed', written for a retry, which
goes no second time."
  (when-let* ((draft (and id (gethash id romacs-agent--submit-drafts))))
    (setcar draft 'unconfirmed)))

(defun romacs-agent-submit-unconfirmed (intent)
  "The answer to INTENT whose message may not have gone: neither accepted
nor refused, its draft kept, and sent again under its id, not sent."
  (list :draft-id (plist-get intent :draft-id) :status 'unconfirmed
        :message "Unconfirmed: cut short as it was sent, it may not have gone; it goes no second time, so edit it to send it again"))

(defun romacs-agent--draft-gone (item)
  "ITEM left its queue unwritten: the draft it is, queued, goes with it.
One being admitted is the admission's to keep or let go."
  (when-let* ((id (romacs-agent-item-id item))
              (draft (gethash id romacs-agent--submit-drafts))
              ((eq (car draft) 'queued)))
    (remhash id romacs-agent--submit-drafts)))

(defun romacs-agent--draft-edited (session item)
  "ITEM, waiting for SESSION, says what it says now: the draft it is, if
it is one, is that draft now (`romacs-agent-queue-edit'), so a retry of
its new text is answered again."
  (when-let* ((draft (gethash (romacs-agent-item-id item) romacs-agent--submit-drafts)))
    (setf (nth 2 draft) (romacs-agent--submit-digest
                         (romacs-agent-id session) (list :text (romacs-agent-item-text item)
                                                         :attachments (romacs-agent-item-images item))))))

(defun romacs-agent--submit-run (session intent id)
  "Do what INTENT asks of SESSION, its message the queue item ID: `send'
and `steer' send now, into the turn under way; `queue' once it ends;
`interrupt' puts its message first of what waits, then interrupts the
turn under way, last, and only once its message is admitted, as nothing
can fail after it.  Nil when that was done; else why not, its message
back out of the queue unless it was written."
  (let ((item nil))
    (condition-case err
        (let ((interrupt (and (eq (plist-get intent :kind) 'interrupt)
                              (memq (romacs-agent-state session) '(starting running waiting-approval))
                              t)))
          (setq item (romacs-agent-item (plist-get intent :text) :images (plist-get intent :attachments)
                                        :kind (if (or interrupt (eq (plist-get intent :kind) 'queue)) 'next 'now)
                                        :user t :id id))
          (romacs-agent--admit session item interrupt)
          (when (and interrupt (memq item (romacs-agent-queue session)))
            (romacs-agent-interrupt session))
          nil)
      ((error quit)
       (unless (memq (car (gethash id romacs-agent--submit-drafts)) '(written unconfirmed))
         (when item (condition-case nil (romacs-agent--dequeue session item) ((error quit) nil))))
       (error-message-string err)))))

(defun romacs-agent--submit-settled (session intent id draft failed)
  "The answer to INTENT, admitted to SESSION as DRAFT, the queue item ID,
from what is so now, the one way an admission ends: accepted when its
message is written, or waits in the queue (with its place); unconfirmed
when its line was cut short (`romacs-agent--sent'); else refused, nothing
done, DRAFT let go, FAILED saying why."
  (let ((draft-id (plist-get intent :draft-id)))
    (cond ((eq (car draft) 'written) (romacs-agent--submit-placed session id draft-id))
          ((eq (car draft) 'unconfirmed) (romacs-agent-submit-unconfirmed intent))
          ((cl-find id (romacs-agent-queue session) :key #'romacs-agent-item-id :test #'equal)
           (setcar draft 'queued)
           (romacs-agent--submit-placed session id draft-id))
          (t (when (eq (gethash id romacs-agent--submit-drafts) draft) (remhash id romacs-agent--submit-drafts))
             (romacs-agent-submit-refused intent 'owner-unavailable
                                          (or failed "Taken out of its queue as it was admitted: not sent"))))))

(defun romacs-agent--submit-admit (scope session intent digest answer)
  "Admit INTENT, from SCOPE, to SESSION: one critical section with one
exit.  Its draft is `pending' from its first step; whatever ends it, a
signal or a quit included, its answer comes from what is so then
\(`romacs-agent--submit-settled'), given to ANSWER and to each repeat
waiting on it, once.  Observers are held while it runs, and after, until
the outermost admission's answers have gone out (`romacs-agent--held')."
  (let* ((id (romacs-agent--submit-item-id scope (plist-get intent :draft-id)))
         (draft (list 'pending (romacs-agent-id session) digest))
         (failed "The admission was cut short: not sent"))
    (unless romacs-agent--held (setq romacs-agent--held (list nil nil nil nil)))
    (unwind-protect
        (let ((romacs-agent--admitting (1+ romacs-agent--admitting)))
          (puthash id draft romacs-agent--submit-drafts)
          (setq failed (romacs-agent--submit-run session intent id)))
      (let ((inhibit-quit t))
        (let ((settled (romacs-agent--submit-settled session intent id draft failed))
              (waiting (reverse (cdddr draft))))
          (setcdr (cddr draft) nil)
          (funcall answer settled)
          (dolist (each waiting) (push (cons each (copy-sequence settled)) (nth 2 romacs-agent--held)))
          (cl-pushnew session (car romacs-agent--held))
          (when (zerop romacs-agent--admitting) (romacs-agent--release-later)))))))

(defun romacs-agent--submit-known (draft intent session-id id digest)
  "What to do with INTENT for SESSION-ID, its item ID and DIGEST, whose
draft this editor has, DRAFT (`romacs-agent--submit-drafts'): a step of
`romacs-agent--submit-step'.  Another session's or other text is a
`conflict'; one being admitted, waited on; one cut short as it was sent,
unconfirmed again; else accepted again, nothing sent."
  (cond ((not (and (equal (nth 1 draft) session-id) (equal (nth 2 draft) digest)))
         (cons 'answer (romacs-agent--submit-conflict intent)))
        ((eq (car draft) 'pending) (cons 'wait draft))
        ((eq (car draft) 'unconfirmed) (cons 'answer (romacs-agent-submit-unconfirmed intent)))
        ;; A slash command ran: its answer again, nothing run twice.
        ((eq (car draft) 'command) (cons 'answer (nth 3 draft)))
        (t (cons 'answer (romacs-agent--submit-placed (romacs-agent-loaded session-id) id
                                                      (plist-get intent :draft-id))))))

(defun romacs-agent--submit-session (session-id intent)
  "The session SESSION-ID names, loaded if it must be, as (session .
SESSION); or (answer . REFUSAL) when there is none or it cannot be
found.  A quit goes on."
  (condition-case err
      (if-let* ((session (and (stringp session-id) (romacs-agent-get session-id))))
          (cons 'session session)
        (cons 'answer (romacs-agent-submit-refused intent 'no-session (format "No session %s" session-id))))
    (error (cons 'answer (romacs-agent-submit-refused intent 'owner-unavailable (error-message-string err))))))

(defvar romacs-agent-slash-commands nil
  "The slash commands a user's draft can be, whatever the session's
harness: an alist of NAME (a string, without its slash) to (HANDLER
DOC).  HANDLER is called with the session and the text after the name,
trimmed, and returns what to tell the user, or signals a `user-error'
the draft is refused with.  Defined by `romacs-agent-define-slash-command'.")

(defun romacs-agent-define-slash-command (name doc handler)
  "Make /NAME a slash command of every session (`romacs-agent-slash-commands'):
DOC says what it does, HANDLER runs it."
  (setf (alist-get name romacs-agent-slash-commands nil nil #'equal) (list handler doc)))

(defun romacs-agent-slash-command (text)
  "The slash command TEXT, a draft, is, as (NAME HANDLER . ARGS), or nil:
a defined name after its slash, then nothing or a space.  Any other text
starting with a slash (a path, a harness's own command) is a message."
  (when (string-match "\\`/\\([[:alnum:]-]+\\)\\(?:[[:space:]]+\\(\\(?:.\\|\n\\)*\\)\\)?\\'" text)
    (when-let* ((name (match-string 1 text))
                (entry (alist-get name romacs-agent-slash-commands nil nil #'equal)))
      (cons name (cons (car entry) (string-trim (or (match-string 2 text) "")))))))

(defun romacs-agent--submit-slash (session intent command)
  "Run COMMAND (`romacs-agent-slash-command') of INTENT's draft for
SESSION, in place of sending it: the answer accepts the draft, saying
what was done, or refuses it with the command's error."
  (pcase-let ((`(,name ,handler . ,args) command))
    (condition-case err
        (let ((said (funcall handler session args)))
          (append (list :draft-id (plist-get intent :draft-id) :status 'accepted :command name)
                  (and (stringp said) (list :message said))))
      (user-error (romacs-agent-submit-refused intent 'invalid (error-message-string err))))))

(defun romacs-agent--submit-step (scope session-id intent)
  "What to do with INTENT, from SCOPE, to the session SESSION-ID names:
\(answer . ANSWER), answer it; (wait . DRAFT), wait for the answer of
DRAFT, being admitted; `again', look again, as loading its session took
its id meanwhile; or (admit SESSION DIGEST), admit it
\(`romacs-agent--submit-admit').  An ended harness is `closed'."
  (let* ((invalid (romacs-agent--intent-invalid intent))
         (id (and (not invalid) (romacs-agent--submit-item-id scope (plist-get intent :draft-id))))
         (digest (and id (romacs-agent--submit-digest session-id intent)))
         (draft (and id (gethash id romacs-agent--submit-drafts))))
    (cond (invalid (cons 'answer (romacs-agent-submit-refused intent 'invalid invalid)))
          (draft (romacs-agent--submit-known draft intent session-id id digest))
          (t (pcase (romacs-agent--submit-session session-id intent)
               (`(answer . ,refused) (cons 'answer refused))
               (`(session . ,session)
                (cond ((gethash id romacs-agent--submit-drafts) 'again)
                      ;; A slash command runs, whatever the harness's state;
                      ;; accepted, its draft is known as any other's is.
                      ((when-let* ((command (romacs-agent-slash-command (string-trim (plist-get intent :text)))))
                         (let ((answer (if (plist-get intent :attachments)
                                           (romacs-agent-submit-refused intent 'invalid
                                                                        (format "/%s takes no attachments" (car command)))
                                         (romacs-agent--submit-slash session intent command))))
                           (when (eq (plist-get answer :status) 'accepted)
                             (puthash id (list 'command (romacs-agent-id session) digest answer) romacs-agent--submit-drafts))
                           (cons 'answer answer))))
                      ((romacs-agent--ended-p session)
                       (cons 'answer (romacs-agent-submit-refused intent 'closed (romacs-agent--ended-text session))))
                      (t (list 'admit session digest)))))))))

(defun romacs-agent--submit-draft (scope session-id intent callback)
  "Submit INTENT, a user's draft, to the session SESSION-ID names, for
SCOPE: the service peer that sent it, nil for this editor's chats.
Return at once; CALLBACK is called once, after, with the answer, as
`romacs-agent-submit' says, whatever ends this, a quit included.  Every
draft comes this way, and is known by its item id for the editor's run
\(`romacs-agent--submit-drafts'): one being admitted makes a repeat wait
for its answer; one queued or written gets its answer again, nothing
sent (unconfirmed, one cut short as it was sent); one named for another
session or with other text, `conflict'.  Its session is found, loaded
if it must be, before it is admitted (`romacs-agent--submit-admit'); one
whose harness ended (`romacs-agent--ended-p') is `closed', nothing done
\(`romacs-agent--submit-step')."
  (let ((answered nil))
    (cl-flet ((answer (result)
                (let ((inhibit-quit t))
                  (unless answered
                    (setq answered t)
                    ;; Held, it goes out with the answers held, before their observers.
                    (if romacs-agent--held
                        (push (cons callback result) (nth 2 romacs-agent--held))
                      (romacs-agent-submit-answer callback result))))))
      (unwind-protect
          (pcase (romacs-agent--submit-step scope session-id intent)
            (`(answer . ,result) (answer result))
            (`(wait . ,draft)
             (let ((inhibit-quit t))
               (setcdr (cddr draft) (cons callback (cdddr draft)))
               (setq answered t)))
            ('again
             (setq answered t)
             (romacs-agent--submit-draft scope session-id intent callback))
            (`(admit ,session ,digest) (romacs-agent--submit-admit scope session intent digest #'answer)))
        (unless answered
          (answer (romacs-agent-submit-refused intent 'owner-unavailable "The submit was cut short: not sent"))))))
  nil)

(defun romacs-agent-submit (session-id intent callback)
  "Submit INTENT, a user's draft, to the session SESSION-ID names, and
return at once.  INTENT is (:draft-id ID :kind KIND :text TEXT
:attachments FILES): ID a UUID, which the message is named by in its
session's queue and records; KIND one of `send', `steer', `queue' or
`interrupt' (`romacs-agent--submit-run'); FILES, images sent with TEXT;
TEXT or FILES something to send.  CALLBACK is called once, after this
returns, with the answer, (:draft-id ID :status STATUS ...): STATUS
`accepted', with :queued N while it waits, N its place in the queue; or
`refused', with :reason and :message, and nothing done.  A reason is
`invalid', `no-session', `closed' (its harness ended: resume it),
`conflict' (ID was sent before with other text: this text needs an id
of its own) or `owner-unavailable'; `busy' is kept for an owner that
refuses for now.  An id accepted before gets its answer again, nothing
sent; one still being admitted, its answer once it has one.  This holds
while this editor runs: its answers are not kept across a restart.
STATUS is `unconfirmed', neither, its draft kept, when its line was cut
short by a quit as it was written (`romacs-agent--sent'): it goes no
second time.  A remote chat's source answers it as well when its
service's answer is not known (`romacs-agent-remote--unconfirmed')."
  (romacs-agent--submit-draft nil session-id intent callback))

(defun romacs-agent--enqueue-first (session item &optional done)
  "Put ITEM ahead of what waits for SESSION's harness; DONE as
`romacs-agent--keep-item' says."
  (setf (romacs-agent-item-front item) t)
  (unless (romacs-agent-item-position item)
    (setf (romacs-agent-item-position item)
          (if (romacs-agent-queue session) (- (romacs-agent-item-position (car (romacs-agent-queue session))) 1e-3)
            (float-time))))
  (push item (romacs-agent-queue session))
  (cl-incf (romacs-agent-queue-length session))
  (unless (romacs-agent-queue-tail session) (setf (romacs-agent-queue-tail session) (romacs-agent-queue session)))
  (prog1 (romacs-agent--keep-item session item done)
    (unless romacs-agent--queue-quiet (romacs-agent--changed session))))

(defun romacs-agent--enqueue (session item)
  (unless (romacs-agent-item-position item)
    (setf (romacs-agent-item-position item)
          ;; The time it came, after the last one waiting whatever the clock says.
          (if (romacs-agent-queue session)
              (max (float-time) (+ (romacs-agent-item-position (car (romacs-agent-queue-tail session))) 1e-3))
            (float-time))))
  (cl-incf (romacs-agent-queue-length session))
  (let ((cell (list item)))
    (if (romacs-agent-queue session)
        (setcdr (romacs-agent-queue-tail session) cell)
      (setf (romacs-agent-queue session) cell))
    (setf (romacs-agent-queue-tail session) cell))
  (prog1 (romacs-agent--keep-item session item)
    (unless romacs-agent--queue-quiet (romacs-agent--changed session))))

(defun romacs-agent--dequeue (session item &optional skip-unkeep)
  "Take ITEM (by identity) out of SESSION's queue; non-nil when it was there.
When SKIP-UNKEEP is non-nil, assume its durable record was already removed."
  (when (memq item (romacs-agent-queue session))
    (if (eq item (car (romacs-agent-queue session)))
        ;; The head, as a write takes it: at once.
        (unless (setf (romacs-agent-queue session) (cdr (romacs-agent-queue session)))
          (setf (romacs-agent-queue-tail session) nil))
      (setf (romacs-agent-queue session) (delq item (romacs-agent-queue session))
            (romacs-agent-queue-tail session) (last (romacs-agent-queue session))))
    (cl-decf (romacs-agent-queue-length session))
    (unless skip-unkeep (romacs-agent--unkeep-item session item))
    (romacs-agent--draft-gone item)
    (unless romacs-agent--queue-quiet (romacs-agent--changed session))
    t))

;;; The queue as its user changes it

(defun romacs-agent-queue-own-p (item)
  "Whether ITEM, waiting, is its user's own message, all data, not being
written: one they may edit, move or drop.  Only one its user wrote in a
chat (USER) is: another session's message, Romacs's own prompt or a
message it makes, or one a caller waits on (DELIVERED, VALID), is not."
  (and (romacs-agent-item-user item) (romacs-agent--keepable-p item)
       (not (romacs-agent-item-messages item)) (not (romacs-agent-item-own item))
       (not (memq (romacs-agent-item-held item) '(sending written)))))

(defun romacs-agent--queue-mine (session item)
  "Whether ITEM waits for SESSION and is its user's to change."
  (and (memq item (romacs-agent-queue session)) (romacs-agent-queue-own-p item)))

(defun romacs-agent-queue-hold (session item held)
  "Hold ITEM, waiting for SESSION, while its user edits it (HELD non-nil),
or let it go: held, it and what waits behind it wait.  Nil when ITEM is
no longer waiting, or not its user's to change."
  (when (romacs-agent--queue-mine session item)
    (setf (romacs-agent-item-held item) held)
    (unless held (romacs-agent--dispatch-soon session))
    (romacs-agent--changed session)
    t))

(defun romacs-agent-queue-edit (session item text)
  "Make ITEM, waiting for SESSION, say TEXT, in its place, and let it go:
its kept record too.  Nil when ITEM is no
longer waiting, or not its user's to change."
  (when (romacs-agent--queue-mine session item)
    (setf (romacs-agent-item-text item) text)
    (romacs-agent--draft-edited session item)
    ;; Its row as it is now, under the one key all its writes share: a
    ;; retry of an older write never lands after this one.
    (when (romacs-agent-item-kept item)
      (romacs-agent-store-queued-put (romacs-agent-id session) item))
    (romacs-agent-queue-hold session item nil)))

(defun romacs-agent-queue-drop (session item)
  "Take ITEM out of SESSION's queue, unsent, its kept record with it.
Nil when ITEM is no longer waiting, not its user's to change, or its
durable delete fails (leaving the draft queued in memory and on disk)."
  (when (romacs-agent--queue-mine session item)
    (let ((unkept (romacs-agent--unkeep-item session item)))
      (if (eq (car-safe unkept) 'error)
          (progn
            (message "Romacs: could not remove queued draft: %s"
                     (if (consp (cadr unkept)) (error-message-string (cadr unkept)) (cadr unkept)))
            nil)
        (when (romacs-agent--dequeue session item t)
          (romacs-agent--dispatch-soon session)
          (romacs-agent--changed session)
          t)))))

(defun romacs-agent-queue-move (session item delta)
  "Move ITEM DELTA places in SESSION's queue (-1 one sooner, 1 one later):
it and the one there change places, positions and being put first, so
a load merging kept messages keeps the order chosen; their kept rows
with them.  Nil when ITEM is no longer waiting, not its
user's to change, or has no place there."
  (let* ((queue (romacs-agent-queue session))
         (at (and (romacs-agent--queue-mine session item) (cl-position item queue)))
         (to (and at (+ at delta))))
    (when (and at (<= 0 to) (< to (length queue)))
      (let* ((other (nth to queue))
             (position (romacs-agent-item-position item))
             (front (romacs-agent-item-front item)))
        ;; The cells stay, their items change places: the tail holds.
        (setf (nth at queue) other (nth to queue) item
              (romacs-agent-item-position item) (romacs-agent-item-position other)
              (romacs-agent-item-position other) position
              (romacs-agent-item-front item) (romacs-agent-item-front other)
              (romacs-agent-item-front other) front)
        ;; The two rows as they are now, each under the one key all its
        ;; writes share: an older write's retry never lands after these.
        (dolist (moved (list item other))
          (when (romacs-agent-item-kept moved)
            (romacs-agent-store-queued-put (romacs-agent-id session) moved)))
        (romacs-agent--dispatch-soon session)
        (romacs-agent--changed session)
        t))))

(declare-function romacs-agent-events--db "romacs-agent-events" ())

(defun romacs-agent--sent-queued (session ids)
  "What SESSION's records say of IDS, kept messages of its: (SENT . UNSURE),
those an input record names (romacsQueued; written as an editor ended,
its kept row not yet let go) and those whose lookup failed.  Looked for
as they are written, never by reading its records here: in SQLite by a
query of its own inputs, an old chat's, and in its journal by grep."
  ;; Its id a UUID: as JSON, itself in quotes.
  (let* ((key (lambda (id) (format "\"romacsQueued\":\"%s\"" id)))
         ;; Whether its records are in SQLite too; not known, every lookup is unsure.
         (imported (condition-case nil (romacs-agent-events-p session) (error 'unknown)))
         (db (and imported (ignore-errors (romacs-agent-events--db))))
         ;; Each: t sent, nil not, `unsure' its lookup failed.
         (in-store
          (lambda (id)
            (cond ((null imported) nil)
                  ((or (eq imported 'unknown) (null db)) 'unsure)
                  (t (condition-case nil
                         (and (sqlite-select db "select 1 from events where session = ? and kind = 'in' and instr(record, ?) > 0 limit 1"
                                             (list (romacs-agent-id session) (funcall key id)))
                              t)
                       (error 'unsure))))))
         (journal (and (romacs-agent-dir session) (expand-file-name "journal.jsonl" (romacs-agent-dir session))))
         (in-journal
          (lambda (id)
            ;; No directory, or no journal in one it can read: never written.
            (cond ((null journal) nil)
                  ((file-exists-p journal)
                   (let ((status (condition-case nil (call-process "grep" nil nil nil "-qF" "-e" (funcall key id) journal)
                                   (error 2))))
                     (cond ((eql status 0) t) ((eql status 1) nil) (t 'unsure))))
                  ((file-accessible-directory-p (romacs-agent-dir session)) nil)
                  (t 'unsure))))
         ;; An old chat resumed has its inputs past SQLite's in its journal.
         (look (lambda (id)
                 (let ((stored (funcall in-store id)))
                   (if (eq stored t) t
                     (let ((journaled (funcall in-journal id)))
                       (if (eq journaled t) t (and (or stored journaled) 'unsure)))))))
        (sent nil) (unsure nil))
    (dolist (id ids)
      (let ((said (funcall look id)))
        (cond ((eq said t) (push id sent))
              ((eq said 'unsure) (push id unsure)))))
    (cons sent unsure)))

(defun romacs-agent--clear-queue (session)
  "Take every message out of SESSION's queue, and every one kept for it,
loaded or not."
  ;; One being written goes as it is.
  (dolist (item (romacs-agent-queue session))
    (unless (eq (romacs-agent-item-held item) 'sending) (romacs-agent--dequeue session item)))
  (romacs-agent-store-queued-clear (romacs-agent-id session))
  (romacs-agent-mark (romacs-agent-id session) 'queued nil))

;; What waits in a queue is kept across a restart (romacs#287): the user's
;; prompts and every other item that is all data.  One with a function
;; (a tool's delivery, a send's check) has its own keeping, or none
;; worth having after a restart.

(declare-function romacs-agent-store-queued-put "romacs-agent-store" (id item &optional done))
(declare-function romacs-agent-store-queued "romacs-agent-store" (id))
(declare-function romacs-agent-store-queued-delete "romacs-agent-store" (id item-id &optional done))
(declare-function romacs-agent-store-queued-clear "romacs-agent-store" (id))

(defun romacs-agent--keepable-p (item)
  "Whether ITEM is all data, so kept across a restart: not a hold's own
prompt either, written at once or not at all."
  (not (or (romacs-agent-item-delivered item) (romacs-agent-item-valid item) (romacs-agent-item-token item))))

(defun romacs-agent--keep-item (session item &optional done)
  "Keep ITEM, waiting in SESSION's queue, across a restart in `DIR/queued.json'
when the agents' state root exists.  Marks the session (`romacs-agent-mark')
and sets ITEM kept only once the durable write succeeds.  DONE, when given,
receives `(ok VALUE)' or `(error ERR)', or `(ok nil)' when nothing is written;
returns that same answer."
  (if (not (and (romacs-agent--keepable-p item) (not (romacs-agent-item-kept item))
                (file-directory-p (romacs-agent--state-root)) (romacs-agent--encodable-p item)))
      (progn (when done (funcall done '(ok nil))) '(ok nil))
    (setf (romacs-agent-item-id item) (or (romacs-agent-item-id item) (romacs-agent--uuid)))
    (let ((result nil))
      (romacs-agent-store-queued-put
       (romacs-agent-id session) item
       (lambda (answer)
         (setq result answer)
         (when (eq (car answer) 'ok)
           (romacs-agent-mark (romacs-agent-id session) 'queued t)
           (setf (romacs-agent-item-kept item) t))
         (when done (funcall done answer))))
      (or result '(ok t)))))

(defun romacs-agent--unkeep-item (session item)
  "ITEM is out of SESSION's queue: let go of its kept record, clearing `kept'
and the session's mark only once the durable delete succeeds and no rows remain.
Return `(ok t)', `(ok nil)' when nothing was durable, or `(error ERR)'."
  (if (not (and (romacs-agent-item-id item)
                (or (romacs-agent-item-kept item)
                    (and (romacs-agent--keepable-p item)
                         (file-directory-p (romacs-agent--state-root))))))
      '(ok nil)
    (let ((id (romacs-agent-id session))
          (item-id (romacs-agent-item-id item))
          (result nil))
      (romacs-agent-store-queued-delete
       id item-id
       (lambda (answer)
         (setq result answer)
         (when (eq (car answer) 'ok)
           (setf (romacs-agent-item-kept item) nil)
           ;; Its mark goes with the last row kept, not the last in this queue:
           ;; rows whose sending was unsure stay for the next load.
           (unless (or (cl-some (lambda (other) (and (not (eq other item)) (romacs-agent-item-kept other)))
                                (romacs-agent-queue session))
                       (condition-case nil
                           (cl-some (lambda (row) (not (equal (romacs-agent-item-id row) item-id)))
                                    (romacs-agent-store-queued id))
                         (romacs-agent-store-unread t)))
             (romacs-agent-mark id 'queued nil)))))
      (or result '(ok t)))))

(provide 'romacs-agent-queue)
;;; romacs-agent-queue.el ends here
