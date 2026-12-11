;;; romacs-agent-wake.el --- Parent/child wake and question coordination -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Parent/child wake routing, pending ends, `all' wake-rule coordination,
;; sibling message copies, incoming envelope parsing, parent-question
;; forwarding, and session reparenting (adoption).

;;; Code:
(require 'cl-lib)
(require 'romacs-agent)
(require 'romacs-agent-summary)

(defun romacs-agent-tools--status (summary)
  "The task status of the session SUMMARY says (`romacs-agent-summary'), in
T3 Code's words: a plan it offers waits on its user as an approval does."
  (let ((state (romacs-agent-summary-state summary)))
    (cond ((romacs-agent-summary-cancelled summary) "cancelled")
          ((or (eq state 'waiting-approval) (romacs-agent-summary-plan-offer-waits summary)) "waiting")
          ;; Never started: failed, whatever waits for it, its state saying
          ;; so (not detached).
          ((eq state 'unstarted) "failed")
          ((or (memq state '(starting running)) (> (romacs-agent-summary-queue-length summary) 0)) "running")
          ((romacs-agent-summary-failed summary) "failed")
          ;; Its turn over, the tasks it delegated still at work: its own
          ;; task is not done (T3 Code's waiting_for_children).
          ((romacs-agent-tools--delegates-working-p summary) "running")
          ((> (romacs-agent-summary-turns summary) 0) "completed")
          ((eq state 'ended) "failed")
          (t (symbol-name state)))))

(defun romacs-agent-tools--delegates-working-p (summary)
  "Whether a task the session SUMMARY says delegated will yet wake that
session with its end: it is at work, or its end waits to be delivered.
A turn of the session's ending then is not its own task's end.  Only a
task whose every end wakes it (rule end or all) counts: one that wakes
it only on failure, or never, may end and leave it asleep."
  (cl-some (lambda (row)
             (when-let* ((id (plist-get row :id)) (child (romacs-agent-summary id)))
               (and (member (or (romacs-agent-summary-wake-rule child) "end") '("end" "all"))
                    (or (member (romacs-agent-tools--status child) '("running" "waiting"))
                        ;; Ended, its end not yet in this session's harness.
                        (romacs-agent-summary-undelivered child)))))
           (romacs-agent-summary-children-rows summary)))

(defun romacs-agent-tools--woken-file (session)
  (expand-file-name "woken" (romacs-agent-dir session)))

(defvar romacs-agent-tools--woken-seqs (make-hash-table :test #'eq :weakness 'key)
  "Each session's last turn end delivered to its parent, as its file was
read or written here: an end is checked against it without reading it.")

(defun romacs-agent-tools--woken (session)
  "The journal seq of SESSION's last turn end delivered to its parent."
  (or (gethash session romacs-agent-tools--woken-seqs)
      (puthash session
               (or (ignore-errors (with-temp-buffer (insert-file-contents (romacs-agent-tools--woken-file session))
                                                    (string-to-number (buffer-string))))
                   0)
               romacs-agent-tools--woken-seqs)))

(defun romacs-agent-tools--mark-woken (session seq)
  "SESSION's turn ends through SEQ are delivered (never moving back): the
parent's harness takes them in order."
  (when (> seq (romacs-agent-tools--woken session))
    (with-temp-file (romacs-agent-tools--woken-file session) (insert (number-to-string seq)))
    (puthash session seq romacs-agent-tools--woken-seqs)
    (romacs-agent-tools--owed-paid session)
    ;; Its summary says whether an end waits to be delivered.
    (romacs-agent--summary-stale (romacs-agent-id session))))

(defun romacs-agent-tools--owed-paid (session)
  "SESSION's `owed' mark goes once none of its ends is still to be given
to its parent (`romacs-agent-tools--hand-on'), or it has none to give
them to (`romacs-agent--takes-ends-p'), or is cancelled: a newer end
answered leaves an older one still on its way, or not yet known, marked."
  (unless (and (not (romacs-agent-cancelled session))
               (romacs-agent--takes-ends-p (plist-get (romacs-agent-options session) :parent))
               (or (gethash session romacs-agent-tools--held) (romacs-agent--ends-unknown-p session)
                   (cl-some (lambda (end) (romacs-agent-tools--wanted-p session (car end))) (romacs-agent-ends session))))
    (romacs-agent-mark (romacs-agent-id session) 'owed nil)))

(defconst romacs-agent-tools--wake-limit 16000
  "The most of a child's result a wake carries: the rest is
romacs_task_status's.")

(defun romacs-agent-tools--wake-result (id result)
  "RESULT, of task ID, as a wake carries it: whole, or its start and where
the rest is."
  (if (<= (length result) romacs-agent-tools--wake-limit) result
    (format "%s\n[Result cut at %d of %d characters: romacs_task_status with taskId %s has it whole.]"
            (substring result 0 romacs-agent-tools--wake-limit) romacs-agent-tools--wake-limit (length result) id)))

(defun romacs-agent-tools--limit-note (summary)
  "What a wake adds to the end at its usage limit of the session SUMMARY
says: where it could go on."
  (when-let* ((limited (romacs-agent-summary-limited summary)))
    (let ((alternatives (romacs-agent-summary-alternatives summary))
          (model (plist-get limited :model)))
      (format "\n[Usage limit %s%s. %s]"
              (if model (format "for %s on %s" model (plist-get limited :provider))
                (format "on %s" (plist-get limited :provider)))
              (if (plist-get limited :resets)
                  (format-time-string " (resets %b %-d %H:%M)" (seconds-to-time (plist-get limited :resets))) "")
              (if model
                  (let ((lossless (cl-remove-if-not (lambda (a) (plist-get a :lossless)) alternatives))
                        (handoffs (cl-remove-if (lambda (a) (plist-get a :lossless)) alternatives)))
                    (format "Its other models run: romacs_task_switch with taskId and model goes on in place, \
the same conversation%s%s."
                            (if lossless
                                (format ", or with provider (%s) on %s"
                                        (mapconcat (lambda (a) (plist-get a :provider)) lossless ", ") model) "")
                            (if handoffs
                                (format "; %s take a handoff on a brief, on a model of their own"
                                        (mapconcat (lambda (a) (plist-get a :provider)) handoffs ", ")) "")))
              (if alternatives
                  (concat "With room: "
                          (mapconcat (lambda (a) (format "%s (%s)" (plist-get a :provider)
                                                         (if (plist-get a :lossless) "the same conversation moves" "a handoff on a brief")))
                                     alternatives ", ")
                          ". romacs_task_switch with that provider goes on there.")
                "No instance has room."))))))

(defun romacs-agent-tools--wake-result-of (summary end)
  "What the wake of the turn END of the session SUMMARY says, says of its
result."
  (romacs-agent-tools--wake-result (romacs-agent-summary-id summary)
                                   (concat (or (nth 1 end) "") (and (nth 2 end) (romacs-agent-tools--limit-note summary)))))

(defun romacs-agent-tools--end-state (summary end)
  "What a wake says of the turn END, (SEQ RESULT FAILED), of the session
SUMMARY says, as its status says it: failed; waiting, its last end while
the plan it offers waits on its user; else completed."
  (cond ((nth 2 end) "failed")
        ((and (romacs-agent-summary-plan-offer-waits summary)
              (eql (car end) (romacs-agent-summary-done-seq summary))) "waiting")
        (t "completed")))

(defun romacs-agent-tools--wake-message (summary end)
  "The record (`romacs-agent-make-message') of the wake of the turn END of
the session SUMMARY says: a child's result, answering the message its
turn began with."
  (let ((result (romacs-agent-tools--wake-result-of summary end))
        (id (romacs-agent-summary-id summary)))
    (append (romacs-agent-make-message (concat "m-" (romacs-agent--uuid)) "child"
                                  (list :session id :name (or (romacs-agent-summary-title summary) id))
                                  (nth 3 end) result)
            (list :wake (list :state (romacs-agent-tools--end-state summary end) :chars (length result))))))

(defun romacs-agent-tools--wake-text (summary end)
  "The parent's message for the turn END, (SEQ RESULT FAILED), of the
session SUMMARY says.  Its head says how long its result is: wakes go
together, and a result may hold anything."
  (let ((result (romacs-agent-tools--wake-result-of summary end)))
    (format "Delegated task %s (%s) [%s, %d chars%s]:\n%s"
            (romacs-agent-summary-id summary) (romacs-agent-summary-title summary)
            (romacs-agent-tools--end-state summary end) (length result)
            ;; The turn answered a message: the reply names it.
            (if (nth 3 end) (format ", re %s" (nth 3 end)) "")
            result)))

(defconst romacs-agent-tools--wake-head
  "Delegated task \\([0-9a-f-]\\{36\\}\\) (\\(.*\\)) \\[\\(completed\\|failed\\|waiting\\|sent\\)\\(?:, \\([0-9]+\\) chars\\)?\\(?:, re \\(m-[0-9a-f-]+\\)\\)?\\]:\n"
  "A wake's head: its task, title, state (\"sent\": a copy of its message to
another task of its parent; \"waiting\": a plan offered waits on its user),
when it says, its result's length, and the message the turn answered.")

(defun romacs-agent-tools--wakes-parse (text)
  "TEXT read back as the wakes it carries, in order, each a plist of :id
:title :state :reply-to (the message the turn answered) and :result, or
nil; after the last, the lines saying how to answer each.  A head's
length takes its result whatever it holds; one with none (a wake of
before) takes the rest of TEXT.  The harness takes wakes as a plain
message, so its journal keeps only this text.  It is read in a buffer,
each place where it is: nothing is searched for further on, nor reached
by counting characters from the start."
  (with-temp-buffer
    (insert text)
    (goto-char (point-min))
    (let ((wakes nil) (ok t))
      (while (and ok (not (eobp)))
        (cond
         ((looking-at romacs-agent-tools--wake-head)
          (let* ((from (match-end 0))
                 (size (match-string 4))
                 (to (if size (+ from (string-to-number size)) (point-max))))
            (if (> to (point-max)) (setq ok nil)
              (push (list :id (match-string 1) :title (match-string 2) :state (match-string 3)
                          :reply-to (match-string 5) :result (buffer-substring-no-properties from to))
                    wakes)
              (goto-char to)
              (unless (eobp) (if (looking-at "\n\n") (forward-char 2) (setq ok nil))))))
         ;; The lines saying how to answer each, after the last.
         ((and wakes (looking-at "\\(?:Reply to [^\n]*\\(?:\n\\|\\'\\)\\)+\\'"))
          (goto-char (point-max)))
         (t (setq ok nil))))
      (and ok (nreverse wakes)))))

(defconst romacs-agent--parent-reply-line
  "Your turn's reply answers this message from your parent."
  "The line after a message from the receiver's parent when the
receiver's turn's reply reaches it (`romacs-agent--turn-answers-p'): the
one channel that answers it, so no call is offered to answer it twice.
Beside the regexp that reads it back, which needs it as it loads.")

(defconst romacs-agent--reply-line-regexp
  (concat "\n\\(?:"
          "Reply to this message with SendMessage(to=\"[^\"\n]*\", message=\\.\\.\\.)\\."
          "\\|Reply to this \\(?:message\\|result\\) with romacs_task_reply(messageId=\"[^\"\n]*\", text=\\.\\.\\.)\\."
          "\\|Its sender is outside Romacs and has no reply route: it reads only your turn's reply\\."
          "\\|" (regexp-quote romacs-agent--parent-reply-line)
          "\\)[ \t]*\\(?:\n[ \t\n]*\\|\\'\\)")
  "The line `romacs-agent--message-reply-line' writes after an envelope,
each of its forms whole, and the space after it.")

(defun romacs-agent--envelope-at (text at)
  "The whole envelope of TEXT at AT, the line its sender wrote saying how
to answer it after it (`romacs-agent--message-reply-line'), as (MESSAGE
. END), MESSAGE a plist of :from, :state and :text; nil if none is
there.  An envelope without that line is a user's example."
  (when (eq (string-match "<romacs-message\\( [^>]*\\)?>\n?" text at) at)
    (let* ((attributes (or (match-string 1 text) ""))
           (open-end (match-end 0))
           (attribute (lambda (name)
                        (and (string-match (format " %s=\"\\([^\"]*\\)\"" name) attributes)
                             (match-string 1 attributes))))
           (from (funcall attribute "from"))
           (kind (funcall attribute "kind"))
           (close (string-search "</romacs-message>" text open-end))
           (body (and close (string-trim-right (substring text open-end close) "\n")))
           (after (and close (+ close (length "</romacs-message>")))))
      (when (and after (eq (string-match romacs-agent--reply-line-regexp text after) after))
        (cons (list :from (or from "a session") :state kind :text body) (match-end 0))))))

(defun romacs-agent--envelopes (text)
  "The messages of TEXT when it is whole envelopes and space alone, in
order; nil otherwise."
  (let ((at (progn (string-match "\\`[ \t\n]*" text) (match-end 0))) (found nil) (ok t))
    (while (and ok (< at (length text)))
      (if-let* ((envelope (romacs-agent--envelope-at text at)))
          (setq found (cons (car envelope) found) at (cdr envelope))
        (setq ok (string-match-p "\\`[ \t\n]*\\'" (substring text at)) at (length text))))
    (and ok found (nreverse found))))

(defun romacs-agent-incoming-of (text)
  "TEXT, written to an agent as a user's turn, read as what came from
elsewhere: other sessions' messages (whole <romacs-message> envelopes,
`romacs-agent--message-envelope', each with the line saying how to
answer it) or a delegated task's wakes.  A list of plists of :from
\(whom it came from), :state (the message's kind, or the task's state)
and :text (its body), one per message or wake; nil for anything else,
the user's own words among them."
  (cond ((not (stringp text)) nil)
        ((string-match-p "\\`[ \t\n]*<romacs-message[ >]" text) (romacs-agent--envelopes text))
        ((string-prefix-p "Delegated task " text)
         (mapcar (lambda (wake) (list :from (plist-get wake :title) :state (plist-get wake :state)
                                      :text (plist-get wake :result)))
                 (romacs-agent-tools--wakes-parse text)))))

(defun romacs-agent-tools--wake-parse (text)
  "TEXT read back as one wake (`romacs-agent-tools--wakes-parse'), or nil."
  (let ((wakes (romacs-agent-tools--wakes-parse text)))
    (and (= (length wakes) 1) (car wakes))))

(defvar romacs-agent-tools--answered (make-hash-table :test #'equal)
  "A child's id to a table of its turn ends' seqs a `wait' answered with,
read once from its `answered' file.")

(defun romacs-agent-tools--answered-table (session)
  (or (gethash (romacs-agent-id session) romacs-agent-tools--answered)
      (let ((table (make-hash-table)) (file (expand-file-name "answered" (romacs-agent-dir session))))
        (when (file-readable-p file)
          (dolist (line (split-string (with-temp-buffer (insert-file-contents file) (buffer-string)) "\n" t))
            (puthash (string-to-number line) t table)))
        (puthash (romacs-agent-id session) table romacs-agent-tools--answered))))

(defun romacs-agent-tools--write-answered (session seq)
  "Keep that SESSION's turn end SEQ is answered, in its `answered' file."
  (write-region (format "%d\n" seq) nil (expand-file-name "answered" (romacs-agent-dir session)) t 'silent))

(defun romacs-agent-tools--mark-answered (session seq &optional unwritten)
  "SESSION's turn end SEQ is answered: its parent has it, and earlier
ends still on their way stay so.  UNWRITTEN: not kept yet, its caller
writes it (`romacs-agent-tools--write-answered')."
  (puthash seq t (romacs-agent-tools--answered-table session))
  (romacs-agent--summary-stale (romacs-agent-id session))
  (unless unwritten
    (romacs-agent-tools--write-answered session seq)
    ;; Kept first: the mark goes only once a restart reads it answered.
    (romacs-agent-tools--owed-paid session)))

(defun romacs-agent-tools--answer (session seq &optional unwritten)
  "A `wait' answered with SESSION's turn end SEQ: marked so
\(`romacs-agent-tools--mark-answered', UNWRITTEN as it says), it goes from
SESSION's ends now, no delivery may follow.  The ends are walked only
down to it: a wait answers its newest end."
  (romacs-agent-tools--mark-answered session seq unwritten)
  ;; Newest first: past an older seq it is not there (gone already).
  (let ((ends (romacs-agent-ends session)))
    (if (eql (car (car ends)) seq)
        (setf (romacs-agent-ends session) (cdr ends))
      (let ((cell ends))
        (while (and (cdr cell) (> (car (cadr cell)) seq)) (setq cell (cdr cell)))
        (when (and (cdr cell) (eql (car (cadr cell)) seq)) (setcdr cell (cddr cell)))))))

(defun romacs-agent-tools--drop-answered (child handed answered)
  "Let go of CHILD's ends whose seqs ANSWERED (a table) holds, all newer
than HANDED: only its ends newer than that are walked."
  (let ((kept nil) (rest (romacs-agent-ends child)))
    (while (and rest (> (car (car rest)) handed))
      (unless (gethash (car (car rest)) answered) (push (car rest) kept))
      (setq rest (cdr rest)))
    (setf (romacs-agent-ends child) (nconc (nreverse kept) rest))))

(defun romacs-agent-tools--wanted-p (session seq &optional summary)
  "Whether SESSION's turn end SEQ is still to be given to its parent: it
is not cancelled, as its SUMMARY says (read when not given), and the end
is not delivered or answered yet."
  (and (not (romacs-agent-summary-cancelled (or summary (romacs-agent-summary-held session))))
       (> seq (romacs-agent-tools--woken session))
       (not (gethash seq (romacs-agent-tools--answered-table session)))))

(defconst romacs-agent-tools--wake-rules '("end" "failure" "all" "none")
  "When a delegated task's end wakes its parent: each end; only a failed
one; once every task of the parent's delegated with \"all\" has ended; never
\(its result is romacs_task_status's).")

(defun romacs-agent-tools--wake-rule (child)
  (or (plist-get (romacs-agent-options child) :wake) "end"))

(defun romacs-agent-tools--wake-arg (wake)
  "WAKE, a wake rule asked for (`romacs-agent-tools--wake-rules') or nil;
else a `user-error'."
  (if (or (null wake) (member wake romacs-agent-tools--wake-rules)) wake
    (user-error "wake must be one of %s" (string-join romacs-agent-tools--wake-rules ", "))))

(defvar romacs-agent-tools--pending (make-hash-table :test #'equal)
  "A parent's id to the ends of its children waiting to wake it, oldest
first, each (CHILD . END): the ends that come while it works, or close
together, wake it once.")

(defun romacs-agent-tools--quiet-p (result)
  "Whether a child's RESULT asks nothing of its parent: empty (a resumed
harness's own turn), or each paragraph starts with [quiet], so a report
after a quiet note still wakes it.  romacs_task_status still has it."
  (cl-every (lambda (paragraph) (string-prefix-p "[quiet]" paragraph))
            (split-string (or result "") "\r?\n[ \t\r]*\n" t "[ \t\r\n]+")))

(defun romacs-agent-tools--wakes-p (child end &optional summary)
  "Whether CHILD's turn END, (SEQ RESULT FAILED), wakes its parent: a
failure, unless its rule, as its SUMMARY says (read when not given), is
\"none\"; another end by its rule, unless its result is quiet
\=(`romacs-agent-tools--quiet-p').  One whose own tasks still work is
held (`romacs-agent-tools--hand-on')."
  (pcase (romacs-agent-summary-wake-rule (or summary (romacs-agent-summary-held child)))
    ("none" nil)
    ("failure" (nth 2 end))
    (_ (or (nth 2 end) (not (romacs-agent-tools--quiet-p (nth 1 end)))))))

(defun romacs-agent-tools--wake-held-p (limited replaying)
  "Whether a child's ends wait to go to its parent, the one rule: at its
usage limit (LIMITED, `romacs-agent-limited'), it waits to move on
\=(`:moving', for a bounded time: `romacs-agent-tools--hand-over'), or its
records are still REPLAYING, so whether it moves is not yet known (till
it catches up or its attachment goes: `romacs-agent-tools--on-event')."
  (and limited (or (plist-get limited :moving) replaying) t))

(defun romacs-agent-tools--wake (child)
  "Hand CHILD's new turn ends to its parent's next wake, as CHILD's wake
rule says; an end no rule lets wake it is done with.  Each end is handed
on once; none while CHILD may move on at its usage limit
\=(`romacs-agent-tools--wake-held-p'), nor while its older ends are read back."
  (unless (or (romacs-agent--recovering-ends-p child)
              (romacs-agent-tools--wake-held-p (romacs-agent-limited child)
                                               (and (process-live-p (romacs-agent-connection child)) (not (romacs-agent-caught-up child)))))
    (romacs-agent-tools--hand-on child)))

(defvar romacs-agent-tools--handed (make-hash-table :test #'eq :weakness 'key)
  "A child to the seq of its last turn end handed to its parent's wake by
this process.  Its ends stay in it until delivered
\(`romacs-agent-tools--wanted-p'): a restart before then, its state kept,
hands them on again.")

(defvar romacs-agent-tools--pruned (make-hash-table :test #'eq :weakness 'key)
  "A child to the delivered seq its ends were last pruned at: they are
pruned again only once more of them are delivered.  An end answered goes
as it is (`romacs-agent-tools--answer').")

(defun romacs-agent-tools--unhanded (child)
  "CHILD's turn ends not yet handed on by this process, oldest first: the
newest of its ends, newest first, down to the last handed on."
  (let ((handed (gethash child romacs-agent-tools--handed 0)) (new nil))
    (cl-loop for end in (romacs-agent-ends child) while (> (car end) handed) do (push end new))
    new))

(defun romacs-agent-tools--prune-ends (child &optional summary)
  "Let go of CHILD's ends its parent has, once more of them are delivered
since they were last pruned (and the first time, what a restart kept): a
parent at work while ends pile up costs nothing per end.  SUMMARY is
CHILD's, when read already."
  (let ((woken (romacs-agent-tools--woken child)))
    (unless (eql woken (gethash child romacs-agent-tools--pruned))
      (puthash child woken romacs-agent-tools--pruned)
      (setf (romacs-agent-ends child)
            (cl-remove-if-not (lambda (end) (romacs-agent-tools--wanted-p child (car end) summary))
                              (romacs-agent-ends child))))))

(defun romacs-agent-tools--hand-on (child)
  ;; Its parent, loaded when only listed: a task's end reaches it all the same.
  (let ((parent (romacs-agent-load-session (plist-get (romacs-agent-options child) :parent)))
        (handed (gethash child romacs-agent-tools--handed 0))
        (ends (romacs-agent-tools--unhanded child))
        ;; Read once, when it has ends: what each end's handing on reads of it.
        (summary (and (romacs-agent-ends child) (romacs-agent-summary-held child)))
        (answered nil))
    (romacs-agent-tools--prune-ends child summary)
    (when parent
      (dolist (end ends)
        (puthash child (car end) romacs-agent-tools--handed)
        ;; A newer end of it: one held before is superseded.
        (remhash child romacs-agent-tools--held)
        (when (romacs-agent-tools--wanted-p child (car end) summary)
          (cond
           ((not (romacs-agent-tools--wakes-p child end summary))
            ;; Done with on its own: an earlier end still waiting stays wanted.
            (romacs-agent-tools--mark-answered child (car end))
            (puthash (car end) t (or answered (setq answered (make-hash-table)))))
           ;; A coordinator whose own tasks still work: its turn after
           ;; theirs ends its task; held till then, should none wake it.
           ((and (not (nth 2 end)) (romacs-agent-tools--delegates-working-p summary))
            (romacs-agent-mark (romacs-agent-id child) 'owed t)
            (puthash child end romacs-agent-tools--held))
           (t
            ;; Owed to its parent till delivered: a restart meanwhile
            ;; loads it (its mark), and hands it on again.
            (romacs-agent-mark (romacs-agent-id child) 'owed t)
            ;; Newest first: an end is added in constant time.
            (push (cons child end) (gethash (romacs-agent-id parent) romacs-agent-tools--pending))))))
      ;; They go at once, in one walk of the new ends alone.
      (when answered (romacs-agent-tools--drop-answered child handed answered))
      (romacs-agent-tools--wake-soon parent)
      ;; CHILD's end may have been its coordinator's last task's.
      (romacs-agent-tools--release-held parent))
    (romacs-agent-tools--owed-paid child)))

(defvar romacs-agent-tools--held (make-hash-table :test #'eq :weakness 'key)
  "A coordinator to its end held while the tasks it delegated worked
\(`romacs-agent-tools--hand-on').  A restart loses none: the end stays
unanswered and its `owed' mark loads it, handed on anew.")

(defun romacs-agent-tools--release-held (coordinator)
  "Hand on COORDINATOR's held end to its parent once its tasks are done
and none of their ends woke it: it runs no turn after them, so its held
end is its task's."
  (when-let* ((end (gethash coordinator romacs-agent-tools--held))
              ((not (gethash (romacs-agent-id coordinator) romacs-agent-tools--pending)))
              ((not (memq (romacs-agent-state coordinator) '(starting running waiting-approval))))
              ((not (romacs-agent-tools--delegates-working-p (romacs-agent-summary-held coordinator))))
              (parent (romacs-agent-load-session (plist-get (romacs-agent-options coordinator) :parent))))
    (remhash coordinator romacs-agent-tools--held)
    (push (cons coordinator end) (gethash (romacs-agent-id parent) romacs-agent-tools--pending))
    (romacs-agent-tools--wake-soon parent)))

(defvar romacs-agent-tools--waking (make-hash-table :test #'equal)
  "Parents whose wake is scheduled.")

(defun romacs-agent-tools--wake-soon (parent)
  "Wake PARENT a moment from now with what waits for it: ends that come
meanwhile go with it.  A settled parent's ends stay pending."
  (let ((id (romacs-agent-id parent)))
    (when (and (romacs-agent--goes-on-p parent) (not (gethash id romacs-agent-tools--waking)))
      (puthash id t romacs-agent-tools--waking)
      (run-at-time 0.5 nil (lambda ()
                             (remhash id romacs-agent-tools--waking)
                             (when (and (eq (gethash id romacs-agent--sessions) parent)
                                        (romacs-agent--goes-on-p parent))
                               (romacs-agent-tools--flush parent)))))))

(defun romacs-agent-tools--at-work-p (summary)
  "Whether the task SUMMARY says still runs or waits on its user: an
\"all\" task that does holds its parent's wake."
  (member (romacs-agent-tools--status summary) '("running" "waiting")))

(defun romacs-agent-tools--all-pending-p (parent)
  "Whether a task PARENT delegated with the \"all\" rule is at work, or
has ended without its end handed on yet."
  (cl-some (lambda (child)
             (let ((summary (romacs-agent-summary-held child)))
               (and (equal (romacs-agent-summary-wake-rule summary) "all")
                    (or (romacs-agent-tools--at-work-p summary)
                        (romacs-agent-tools--unhanded child)
                        (gethash (romacs-agent-id child) romacs-agent-tools--scheduled)))))
           (romacs-agent-children parent)))

(defun romacs-agent-tools--flush (parent)
  "Wake PARENT once with the ends waiting for it, unless it is at work: its
turn's end wakes it then.  Ends of \"all\" tasks wait for the last of them."
  (unless (memq (romacs-agent-summary-state (romacs-agent-summary-held parent))
                '(starting running waiting-approval))
    (let* ((hold (romacs-agent-tools--all-pending-p parent))
           (copies (gethash (romacs-agent-id parent) romacs-agent-tools--copies))
           ;; Each child's summary, read once this pass.
           (summaries (make-hash-table :test #'eq))
           (summary (lambda (child) (with-memoization (gethash child summaries)
                                      (romacs-agent-summary-held child))))
           (held nil) (ready nil))
      ;; One pass, oldest first: the ends still wanted, held or ready.
      (dolist (item (reverse (gethash (romacs-agent-id parent) romacs-agent-tools--pending)))
        (when (romacs-agent-tools--wanted-p (car item) (cadr item) (funcall summary (car item)))
          (if (and hold (equal (romacs-agent-summary-wake-rule (funcall summary (car item))) "all"))
              (push item held)
            (push item ready))))
      (setq ready (nreverse ready))
      (puthash (romacs-agent-id parent) held romacs-agent-tools--pending)
      (when ready
        (romacs-agent-tools--deliver
         parent
         (mapconcat #'identity
                    (append (mapcar (lambda (item) (romacs-agent-tools--wake-text (funcall summary (car item)) (cdr item)))
                                    ready)
                            ;; Its tasks' messages to each other since the last: copies, never a wake.
                            (mapcar (lambda (copy) (romacs-agent-tools--copy-text (car copy) (cdr copy))) copies))
                    "\n\n")
         ;; Delivered only once the parent's harness has it; the copies kept till then.
         (lambda ()
           (dolist (item ready) (romacs-agent-tools--mark-woken (car item) (cadr item)))
           (puthash (romacs-agent-id parent)
                    (cl-remove-if (lambda (copy) (memq copy copies))
                                  (gethash (romacs-agent-id parent) romacs-agent-tools--copies))
                    romacs-agent-tools--copies))
         (lambda () (cl-some (lambda (item) (romacs-agent-tools--wanted-p (car item) (cadr item))) ready))
         ;; Each is a message from another session: the chat reads these.
         (append (mapcar (lambda (item) (romacs-agent-tools--wake-message (funcall summary (car item)) (cdr item)))
                         ready)
                 (mapcar (lambda (copy) (romacs-agent-tools--copy-message (car copy) (cdr copy))) copies))
         ;; A turn of its own, after the one running.
         'next)))))

(defun romacs-agent-tools--deliver (session text delivered &optional valid messages kind)
  "Give SESSION's harness TEXT as its next message, then call DELIVERED;
KIND as `romacs-agent-item' says (`now' by default: into a turn running).
A per-turn harness takes it as its next turn (queued behind a running
one); another once its supervisor is attached.  VALID, when given, is
asked first: nil drops the message.  MESSAGES say whose it is
\(`romacs-agent--input')."
  ;; A parent whose harness was stopped or ended is resumed to take it.
  ;; A resume that fails leaves it admitted all the same: it waits in the
  ;; queue for the parent's next run, never dropped with the resume.
  (unless (or (process-live-p (romacs-agent-connection session)) (eq (romacs-agent-state session) 'starting))
    (condition-case err (romacs-agent--continue session)
      (error (romacs-agent--raise session (list :type 'error :text (error-message-string err))))))
  ;; No sender keeps it: kept for the resume, should it be refused.
  (romacs-agent--admit session (romacs-agent-item text :messages messages :delivered delivered :valid valid
                                                  :kind (or kind 'now))
                       nil t))

(defvar romacs-agent-tools--scheduled (make-hash-table :test #'equal)
  "Children whose wake is scheduled.")

(defun romacs-agent-tools--forget-ends (child)
  "Forget what was delivered or answered of CHILD's ends, and its ends
waiting for its parent: a session with no journal has had no end but its
launches' failures, each numbered as the first, so the next one wakes
its parent again."
  (delete-file (romacs-agent-tools--woken-file child))
  (remhash child romacs-agent-tools--woken-seqs)
  (romacs-agent-mark (romacs-agent-id child) 'owed nil)
  (delete-file (expand-file-name "answered" (romacs-agent-dir child)))
  (remhash (romacs-agent-id child) romacs-agent-tools--answered)
  (remhash child romacs-agent-tools--handed)
  (remhash child romacs-agent-tools--pruned)
  (romacs-agent-tools--drop-pending child (plist-get (romacs-agent-options child) :parent)))

(defun romacs-agent-tools--drop-pending (child parent)
  "Take CHILD's ends waiting to wake PARENT, a session id (nil: none), off
its queue (`romacs-agent-tools--pending')."
  (when parent
    (puthash parent (cl-remove child (gethash parent romacs-agent-tools--pending) :key #'car)
             romacs-agent-tools--pending)))

(defun romacs-agent-tools--on-event (session event)
  ;; Its first launch failed: its end is new, whatever an earlier
  ;; failure's was.  A relaunch's (a renewal's, a switch's) keeps its ends.
  (when (and (eq (plist-get event :type) 'unstarted) (not (romacs-agent-renewing session))
             (not (plist-get (romacs-agent-driver-state session) :run)))
    (romacs-agent-tools--forget-ends session))
  ;; A parent finished its turn or was brought back: its waiting ends can go.
  (when (and (memq (plist-get event :type) '(done settled))
             (gethash (romacs-agent-id session) romacs-agent-tools--pending))
    (romacs-agent-tools--wake-soon session))
  (when (and (plist-get (romacs-agent-options session) :parent) (not (romacs-agent--replaying-p session))
             (or (memq (plist-get event :type) '(done unstarted))
                 (and (eq (plist-get event :type) 'exit) (romacs-agent-failed session)
                      (= (romacs-agent-done-seq session) (or (plist-get event :seq) -1)))
                 ;; At its limit, its attachment gone or back: ends held
                 ;; while it replayed (`romacs-agent-tools--wake-held-p') go now.
                 (and (eq (plist-get event :type) 'status) (romacs-agent-limited session)
                      (romacs-agent-tools--unhanded session))))
    ;; A moment later, never mid-replay (`romacs-agent-tools--limit-caught-up' then): a `wait'
    ;; answering with this end (its poll runs every 0.05 s) marks it answered first.
    ;; One timer per child: the ends that come meanwhile go with it.
    (unless (gethash (romacs-agent-id session) romacs-agent-tools--scheduled)
      (puthash (romacs-agent-id session) t romacs-agent-tools--scheduled)
      (run-at-time 0.5 nil (lambda ()
                             (remhash (romacs-agent-id session) romacs-agent-tools--scheduled)
                             (romacs-agent-tools--wake session))))))

(add-hook 'romacs-agent-event-functions #'romacs-agent-tools--on-event)

(defun romacs-agent-tools--delegate-gone (session event)
  "SESSION, a delegated task, stopped, ended or was cancelled (EVENT):
its parent's end held while it worked may go now
\(`romacs-agent-tools--release-held')."
  (when-let* (((or (eq (plist-get event :type) 'exit)
                   (and (eq (plist-get event :type) 'status)
                        ;; Its supervisor out of reach once its attachments
                        ;; gave up: it works for no one here.
                        (member (plist-get event :text) '("stopped" "cancelled" "supervisor not reachable")))))
              (parent-id (plist-get (romacs-agent-options session) :parent))
              (parent (romacs-agent-loaded parent-id))
              ((gethash parent romacs-agent-tools--held)))
    (romacs-agent-tools--release-held parent)))

(add-hook 'romacs-agent-event-functions #'romacs-agent-tools--delegate-gone)

(defconst romacs-agent-tools--streaming-events
  '(delta thinking tool tool-output record-state usage cache rate-limit message-end handshake)
  "The events of a turn under way, which never end a task's work.")

(defun romacs-agent-tools--released (session event)
  "Wake SESSION's parent soon when SESSION, delegated with the \"all\" rule,
is no longer at work after EVENT (`romacs-agent-tools--at-work-p': a plan
offer withdrawn or settled, an ask gone, its run ended) while ends wait
for that parent: the ends it held may go now."
  (when-let* (((not (memq (plist-get event :type) romacs-agent-tools--streaming-events)))
              (parent (plist-get (romacs-agent-options session) :parent))
              ((gethash parent romacs-agent-tools--pending))
              (summary (romacs-agent-summary-held session))
              ((equal (romacs-agent-summary-wake-rule summary) "all"))
              ((not (romacs-agent-tools--at-work-p summary)))
              (waiting (romacs-agent-loaded parent)))
    (romacs-agent-tools--wake-soon waiting)))

(add-hook 'romacs-agent-event-functions #'romacs-agent-tools--released)

(defun romacs-agent-tools--say-unsure (session event)
  "Tell SESSION's parent, when it has one, EVENT's error saying messages
kept for SESSION may not have reached it (`romacs-agent-store--sent-of'):
a turn of its own, nothing sent again."
  (when-let* (((eq (plist-get event :type) 'error)) ((plist-get event :unsure))
              (parent (romacs-agent-load-session (plist-get (romacs-agent-options session) :parent))))
    (romacs-agent-tools--deliver parent (plist-get event :text) #'ignore nil nil 'next)))

(add-hook 'romacs-agent-event-functions #'romacs-agent-tools--say-unsure)

(defun romacs-agent-tools--wake-missed ()
  "After a restart: wake the parents of children that ended meanwhile."
  (dolist (session (romacs-agent-sessions))
    (when (plist-get (romacs-agent-options session) :parent) (romacs-agent-tools--wake session))))

(add-hook 'romacs-agent-restored-hook #'romacs-agent-tools--wake-missed)

(defvar romacs-agent-tools--copies (make-hash-table :test #'equal)
  "A parent's id to the copies of its tasks' messages to each other, oldest
first, each (SENDER TARGET MODE TEXT): they go with its next wake, never
waking it.")

(defun romacs-agent-tools--copy-body (copy)
  "What a COPY, (TARGET MODE TEXT), says: its task, how, and the message."
  (pcase-let ((`(,target ,mode ,text) copy))
    (format "To task %s (%s), %s:\n%s" (romacs-agent-id target)
            (romacs-agent-summary-title (romacs-agent-summary-held target)) mode text)))

(defun romacs-agent-tools--copy-text (sender copy)
  "SENDER's message COPY, (TARGET MODE TEXT), as a wake its parent reads
\(state \"sent\")."
  (let ((body (romacs-agent-tools--copy-body copy)))
    (format "Delegated task %s (%s) [sent, %d chars]:\n%s"
            (romacs-agent-id sender) (romacs-agent-summary-title (romacs-agent-summary-held sender))
            (length body) body)))

(defun romacs-agent-tools--copy-message (sender copy)
  "The record of SENDER's message COPY, (TARGET MODE TEXT), to its parent:
a sibling's message, sent to TARGET."
  (pcase-let ((`(,target ,_mode ,text) copy))
    (append (romacs-agent-make-message (concat "m-" (romacs-agent--uuid)) "sibling"
                                  (list :session (romacs-agent-id sender)
                                        :name (or (romacs-agent-summary-title (romacs-agent-summary-held sender))
                                                  (romacs-agent-id sender)))
                                  nil text)
            (list :wake (list :state "sent" :chars (length text) :to (romacs-agent-id target))))))

;;; A task's question to its parent (T3 Code's delegated question)
;;
;; A request only a user answers (a question, a plan to proceed with,
;; a call under a policy that asks) blocks a delegated task.  Its parent
;; is told, a turn of its own, and may answer it (romacs_task_answer) as
;; its user would; the user may still answer in the task's chat.

(defun romacs-agent-tools--question-text (child event)
  "What CHILD's request EVENT asks, as its parent is told it."
  (let ((questions (plist-get event :questions)))
    (concat (format "Delegated task %s (%s) waits on an answer, request %s:\n"
                    (romacs-agent-title child) (romacs-agent-id child) (plist-get event :request-id))
            (cond (questions
                   (mapconcat (lambda (q)
                                (concat "- " (car q)
                                        (when-let* ((options (plist-get (cdr q) :options)))
                                          (concat " [" (string-join options " | ") "]"))))
                              questions "\n"))
                  ((plist-get event :plan) "It presents its plan: proceed?")
                  (t (format "It asks to run %s." (plist-get event :tool))))
            "\nAnswer it with romacs_task_answer, or leave it to the user in its chat.")))

(defvar romacs-agent-tools--asked-parents (make-hash-table :test #'equal)
  "(TASK-ID . REQUEST-ID) its parent was told of this process: once.")

(defun romacs-agent-tools--forget-ask (session request-id)
  "Forget SESSION's notice to its parent about REQUEST-ID."
  (when-let* ((id (romacs-agent-id session)) ((eq (romacs-agent-loaded id) session)))
    (remhash (cons id request-id) romacs-agent-tools--asked-parents)))
(setq romacs-agent--forget-ask-function #'romacs-agent-tools--forget-ask)

(defun romacs-agent-tools--ask-parent (session event)
  "Tell SESSION's parent the request EVENT, live, that waits on SESSION's
user, once, unless SESSION's rule wakes no one or the parent is settled
\(the user sees it in SESSION's chat): dropped once it is answered."
  (when (eq (plist-get event :type) 'answered)
    (romacs-agent-tools--forget-ask session (plist-get event :request-id)))
  (when-let* (((eq (plist-get event :type) 'approval))
              (parent-id (plist-get (romacs-agent-options session) :parent))
              ((romacs-agent--live-p session))
              (id (plist-get event :request-id))
              (key (cons (romacs-agent-id session) id))
              ((not (gethash key romacs-agent-tools--asked-parents)))
              ((romacs-agent--user-answers-p session id))
              ((not (equal (romacs-agent-tools--wake-rule session) "none")))
              (parent (romacs-agent-load-session parent-id))
              ((romacs-agent--goes-on-p parent)))
    (puthash key t romacs-agent-tools--asked-parents)
    (romacs-agent-tools--deliver parent (romacs-agent-tools--question-text session event) #'ignore
                                 (lambda () (and (gethash id (romacs-agent-approvals session)) t))
                                 nil 'next)))

(add-hook 'romacs-agent-event-functions #'romacs-agent-tools--ask-parent)

(defun romacs-agent-tools--ask-parent-pending (session)
  "SESSION caught up with its records: its parent is told the requests
still waiting on its user that came while it replayed."
  (dolist (id (romacs-agent-asks session))
    (when-let* ((wire (gethash id (romacs-agent-approvals session))))
      (romacs-agent-tools--ask-parent
       session (append (list :type 'approval :request-id id) (romacs-agent-request-event session id wire))))))

(add-hook 'romacs-agent-caught-up-functions #'romacs-agent-tools--ask-parent-pending)

;;; Adopting a session
;;
;; A session goes under another, its parent from then on as if it had
;; delegated it: the one parent its ends wake, the one that may message,
;; answer or cancel it.  Its own tasks stay under it.  Its ends so far
;; are no news to its new parent.

(defun romacs-agent-tools--parent-id (id)
  "The id of session ID's parent, read without loading it, or nil."
  (when-let* ((session (romacs-agent-get id t)))
    (plist-get (romacs-agent-options session) :parent)))

(defun romacs-agent-tools--under-p (id ancestor)
  "Whether session ID is ANCESTOR or runs under it, by the parents above
ID (a loop among them ends the walk)."
  (let ((seen nil))
    (while (and id (not (equal id ancestor)) (not (member id seen)))
      (push id seen)
      (setq id (romacs-agent-tools--parent-id id)))
    (equal id ancestor)))

(defun romacs-agent-tools--check-adoption (child parent steal)
  "Refuse CHILD going under PARENT, a session id: none is PARENT's, PARENT
is CHILD or runs under it, or CHILD is another session's and not STEAL."
  (let ((id (romacs-agent-id child)) (old (plist-get (romacs-agent-options child) :parent)))
    (unless (romacs-agent-get parent t) (user-error "No session %s" parent))
    (when (romacs-agent-tools--under-p parent id)
      (user-error "Cannot adopt self or ancestor: %s is %s or runs under it" parent id))
    (when (and old (not (equal old parent)) (not steal))
      (user-error "Session %s belongs to session %s: pass steal true to take it over" id old))))

(defun romacs-agent-tools--quiet-ends (child old)
  "Let CHILD's ends so far wake no one: those waiting for OLD, the id of
its parent till now (nil: none), go, and its last turn's end counts as
delivered, kept so across a restart (`romacs-agent-tools--mark-woken')."
  (romacs-agent-tools--drop-pending child old)
  (remhash child romacs-agent-tools--held)
  (romacs-agent-tools--mark-woken child (romacs-agent-done-seq child)))

(defun romacs-agent-tools--free-parent (old)
  "OLD, a parent's id, lost a task: its own end held while that task
worked may go, and ends of its other tasks held for it with it."
  (when-let* ((parent (romacs-agent-get old t)))
    (romacs-agent-tools--release-held parent)
    (when (gethash old romacs-agent-tools--pending) (romacs-agent-tools--wake-soon parent))))

(defun romacs-agent-adopt-session (child-id new-parent-id &optional wake steal)
  "Make session NEW-PARENT-ID the parent of session CHILD-ID, as if it had
delegated it: CHILD-ID's turn ends wake it by WAKE, a rule of
`romacs-agent-tools--wake-rules' (by default its rule so far, else
\"end\"), and it may message, answer or cancel CHILD-ID.  CHILD-ID's own
tasks stay under it.  Its ends so far wake no one.  Refused when
NEW-PARENT-ID is CHILD-ID or runs under it, and when another session owns
CHILD-ID, unless STEAL: then that one's ends of it waiting go, and its
own end held while CHILD-ID worked may go.  Adopting it again only sets
WAKE, when given.  Kept in its manifest: a restart keeps it.  The
`reparented' event says it to the views.  Return CHILD-ID's session."
  (let* ((child (or (romacs-agent-get child-id) (user-error "No session %s" child-id)))
         (old (plist-get (romacs-agent-options child) :parent)))
    (romacs-agent-tools--wake-arg wake)
    (romacs-agent-tools--check-adoption child new-parent-id steal)
    (if (equal old new-parent-id)
        (when wake
          (romacs-agent--set-options child (plist-put (copy-sequence (romacs-agent-options child)) :wake wake)))
      (romacs-agent-tools--quiet-ends child old)
      (romacs-agent--reparent child new-parent-id (or wake (romacs-agent-tools--wake-rule child)))
      ;; Its parents' rows are made again by it: what frees OLD reads them.
      (romacs-agent--raise child (list :type 'reparented :from old))
      (when old (romacs-agent-tools--free-parent old)))
    child))

(provide 'romacs-agent-wake)
;;; romacs-agent-wake.el ends here
