;;; romacs-agent-log-render.el --- Event dispatch, approvals, and chat chrome  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Third layer of the `romacs-agent-log' DAG
;; (core -> blocks -> render -> source -> draft -> log).
;; Owns approval/ask blocks, prompt/done/plan/exit event rendering,
;; `romacs-agent-log-draw', separator/activity/header chrome, and the
;; elapsed-time header ticker.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'seq)
(require 'romacs-agent-glyphs)
(require 'romacs-working)
(require 'romacs-agent-log-images)
(require 'romacs-agent-composer)
(require 'romacs-agent-log-core)
(require 'romacs-agent-log-blocks)

(declare-function romacs-agent-id "romacs-agent-core" (session))
(declare-function romacs-agent-title "romacs-agent-core" (session))
(declare-function romacs-agent-state "romacs-agent-core" (session))
(declare-function romacs-agent-doing "romacs-agent-state" (session))
(declare-function romacs-agent-turn-start "romacs-agent-core" (session))
(declare-function romacs-agent-approvals "romacs-agent-core" (session))
(declare-function romacs-agent-children-rows "romacs-agent-core" (session))
(declare-function romacs-agent-loaded "romacs-agent-core" (id))
(declare-function romacs-agent-plan-offered "romacs-agent-core" (session))
(declare-function romacs-agent-plan-offer-waits "romacs-agent-core" (session))
(declare-function romacs-agent--live-p "romacs-agent-core" (session))
(declare-function romacs-agent--per-turn-p "romacs-agent-drivers" (session))
(declare-function romacs-agent--background-waiting-p "romacs-agent-drivers" (session))
(declare-function romacs-agent-rows-name "romacs-agent-rows" (name))
(declare-function romacs-agent-log-activity-bounds "romacs-agent-log-activity" ())
(declare-function romacs-agent-log-activity-lines "romacs-agent-log-activity" (rows width))
(declare-function romacs-agent-log-activity-set "romacs-agent-log-activity" (text &optional at))
(declare-function romacs-agent-log-attach-place "romacs-agent-log-attach" ())
(declare-function romacs-agent-log-rounds-you "romacs-agent-log-rounds" (text))
(declare-function romacs-agent-log-rounds-incoming "romacs-agent-log-rounds" (event incoming))
(declare-function romacs-agent-log-rounds-end "romacs-agent-log-rounds" ())
(declare-function romacs-agent-log-turns-rolled-back "romacs-agent-log-turns" (event))
(declare-function romacs-agent-incoming-of "romacs-agent-wake" (text))
(declare-function romacs-agent-ui--header-text "romacs-agent-ui" (inputs))
(declare-function romacs-agent-ui-chip-of "romacs-agent-ui" (chat))
(declare-function romacs-agent-ui--header-inputs "romacs-agent-ui" (session &optional summary))

;;; Approvals and events

(defun romacs-agent-log--ask (session event)
  "Draw approval EVENT: a block at the end that waits on the user, unless
Romacs answers it by its policy, which draws that answer and who gave it.
Live, in a chat no window shows, the echo area says so too."
  (unless (romacs-agent-log-source-answers-p romacs-agent-log--source session event)
    (romacs-agent-log--ask-block event)
    (when (and (romacs-agent--live-p session) (not (get-buffer-window (current-buffer) 'visible)))
      (message "%s %s waits on you: %s"
               (propertize (romacs-agent-glyph 'asks) 'face 'romacs-agent-log-ask) (romacs-agent-title session)
               (substitute-command-keys "\\[romacs-agents] shows it")))))

(defun romacs-agent-log--ask-head (event)
  "What EVENT, a request, asks of the user, in a few words."
  (let ((who (if (plist-get event :parent) "A subagent" "The agent")))
    (cond ((plist-get event :questions) (format "%s asks you:" who))
          ((plist-get event :plan) (format "%s presents its plan: proceed?" who))
          (t (format "%s wants to run %s:" who (romacs-agent-rows-name (plist-get event :tool)))))))

(defun romacs-agent-log--ask-body (event)
  "What EVENT, a request, asks about: its questions and their options, a
call's input, or nil for a plan, shown above it."
  (let ((questions (plist-get event :questions)))
    (cond (questions
           (mapconcat (lambda (q)
                        (concat "  " (car q)
                                (when-let* ((options (plist-get (cdr q) :options)))
                                  (concat "\n    " (string-join options " · ")))))
                      questions "\n"))
          ((plist-get event :plan) nil)
          (t (let ((json (romacs-agent-log--json (plist-get event :input))))
               (pcase-let ((`(,shown . ,count) (romacs-agent-log--lines json 30)))
                 (if-let* ((more (romacs-agent-log--more count 30 json)))
                     (concat shown "\n" more)
                   shown)))))))

(defun romacs-agent-log--ask-keys (event)
  "The keys that answer EVENT, a request, and what each does."
  (cond ((plist-get event :questions)
         (romacs-agent-log--keys 'romacs-agent-log-allow "choose" 'romacs-agent-log-deny "decline"))
        ((plist-get event :plan)
         (romacs-agent-log--keys 'romacs-agent-log-allow "proceed" 'romacs-agent-log-deny "keep planning, saying why"))
        (t (romacs-agent-log--keys 'romacs-agent-log-allow "allow" 'romacs-agent-log-allow-always "allow for this session"
                                   'romacs-agent-log-deny "deny"))))

(defun romacs-agent-log--ask-text (event)
  "The approval block of EVENT, a request: heading, why, what it asks, keys."
  (let ((why (plist-get event :description))
        (body (romacs-agent-log--ask-body event)))
    (concat (propertize (concat (romacs-agent-glyph 'asks) " " (romacs-agent-log--ask-head event)) 'face 'romacs-agent-log-ask)
            (if why (concat "\n  " (propertize why 'face 'romacs-agent-log-note)) "")
            ;; Its question and choices in the text's own face: the
            ;; decision reads first, after the heading.
            (if body (concat "\n" (propertize (replace-regexp-in-string "^" "  " body)
                                               'face (if (plist-get event :questions) 'default 'romacs-agent-log-output)))
              "")
            "\n" (propertize (concat "  " (romacs-agent-log--ask-keys event) "\n") 'romacs-agent-log-keys t))))

(defun romacs-agent-log--ask-block (event)
  "Draw EVENT, a request, as a block its keys answer."
  (romacs-agent-log--close-stream)
  (let ((id (plist-get event :request-id))
        (start (copy-marker romacs-agent-log--end)))
    (romacs-agent-log--put (propertize (romacs-agent-log--entry (romacs-agent-log--ask-text event) 'ask event)
                                       'romacs-agent-log-request id
                                       'romacs-agent-log-full (list (plist-get event :input))
                                       'romacs-agent-log-questions (plist-get event :questions)
                                       'romacs-agent-log-plan (plist-get event :plan)
                                       'keymap romacs-agent-log-ask-map))
    (push (romacs-agent-log-ask--make :id id :start start :end (copy-marker romacs-agent-log--end))
          romacs-agent-log--asks)))

(defun romacs-agent-log--settle-ask (id)
  "The approval block of request ID answered: no longer a warning."
  (when-let* ((ask (romacs-agent-log--ask-of id)))
    (let ((start (romacs-agent-log-ask-start ask)) (end (romacs-agent-log-ask-end ask)))
      (romacs-agent-log--writing
        ;; Its keys answer nothing any more: their row goes.
        (when-let* ((keys (text-property-any start end 'romacs-agent-log-keys t)))
          (delete-region keys (or (next-single-property-change keys 'romacs-agent-log-keys nil end) end)))
        (add-face-text-property start end 'romacs-agent-log-note)
        ;; It answers nothing any more: no keys, no request to answer.
        (remove-text-properties start end '(keymap nil romacs-agent-log-request nil))
        (put-text-property start end 'keymap (or romacs-agent-log--text-map romacs-agent-log-transcript-map))))
    (setq romacs-agent-log--asks (delq ask romacs-agent-log--asks))))

(defun romacs-agent-log--close-asks (session event how)
  "SESSION's turn ended or its harness exited (HOW, `turn-end' or `exit',
at EVENT) with approvals drawn open: each it no longer waits on (then,
in a replay) settled, and said why.  One answered was not delivered: a
recorded answer settles its block."
  (let ((approvals (if romacs-agent-log--replaying (romacs-agent-approvals romacs-agent-log--replaying)
                     (romacs-agent-log-source-approvals romacs-agent-log--source session))))
    (dolist (ask romacs-agent-log--asks)
      (let* ((id (romacs-agent-log-ask-id ask))
             (why (cond ((member id romacs-agent-log--attributed) "an answer not delivered: the harness never took it")
                        ((eq how 'exit) "the harness exited with it unanswered")
                        (t "the turn ended with it unanswered"))))
        (cond ((and (not (gethash id approvals)) (not romacs-agent-log--closes-deferred))
               (romacs-agent-log--settle-ask id)
               (romacs-agent-log--note event why)
               (romacs-agent-log--drop-ended id))
              ;; Still listed by a source that says so later, or drawn
              ;; from a source's history before what it waits on now:
              ;; said, where it first ended, once it lets it go, unless
              ;; an answer settles it.  A later turn's end is not its.
              ((and (not romacs-agent-log--replaying) (not (romacs-agent-log--owed id)))
               (romacs-agent-log--close-stream)
               (push (romacs-agent-log-owed--make
                      :id id :entry (romacs-agent-log--entry (propertize (concat "· " why) 'face 'romacs-agent-log-note) 'note event)
                      :at (copy-marker romacs-agent-log--end))
                     romacs-agent-log--ended-asks)))))))

(defun romacs-agent-log--answers-text (by answers)
  "What BY answered to questions, ANSWERS a table of question to answer:
one question, its answer; more, each question with its own."
  (concat (pcase by ("user" "answered: ") ("policy" "answered by Romacs: ")
                 ("harness" "answered by the harness: ") (_ "answered: "))
          (let ((one (= (hash-table-count answers) 1)))
            (mapconcat (lambda (question)
                         (if one (format "%s" (gethash question answers))
                           (format "%s → %s" question (gethash question answers))))
                       (hash-table-keys answers) " · "))))

(defun romacs-agent-log--decision-text (by allowed)
  "Who decided, BY, and whether ALLOWED."
  (pcase by
    ("user" (if allowed "allowed by you" "denied by you"))
    ("policy" (if allowed "allowed by Romacs (romacs-agent-approval-policy)" "denied by Romacs"))
    ("harness" (if allowed "allowed by the harness" "denied by the harness"))
    (_ (if allowed "allowed" "denied"))))

(defun romacs-agent-log--answer-text (actor decision scope reason &optional answers)
  "Who answered, and how: ACTOR a plist of :kind (\"user\", \"policy\",
\"harness\" or \"unknown\"), :login and :client; DECISION allow or deny;
ANSWERS, a table of question to answer, what was answered: a question's
answer says what was chosen, never that a tool was allowed.  An answer
from a client other than this editor says which."
  (let* ((by (plist-get actor :kind))
         (client (plist-get actor :client))
         (via (if (and client (not (equal client "editor"))) (format " (via %s)" client) ""))
         (allowed (equal decision "allow")))
    (if (and (hash-table-p answers) allowed)
        (concat (propertize (concat (romacs-agent-glyph 'allowed) " ") 'face 'romacs-agent-log-allowed) (romacs-agent-log--answers-text by answers) via)
      (concat (propertize (concat (romacs-agent-glyph (if allowed 'allowed 'denied)) " ") 'face (if allowed 'romacs-agent-log-allowed 'romacs-agent-log-denied))
              (romacs-agent-log--decision-text by allowed)
              via
              (if (equal scope "session") " for this session" "")
              (if (and reason (not (string-empty-p reason))) (concat ": " reason) "")))))

(defun romacs-agent-log--answered (event)
  "Draw answer EVENT, from the harness's records: its block settled, and,
unless a note said who gave it, that it was answered."
  (let ((id (plist-get event :request-id)))
    (romacs-agent-log--settle-ask id)
    ;; Settled: no longer left to say its turn ended with it open.
    (romacs-agent-log--drop-ended id)
    ;; Settled by the harness over an answer it never took.
    (when (and (eq (plist-get event :how) 'harness) (member id romacs-agent-log--attributed))
      (romacs-agent-log--note event "an answer not delivered: the harness settled it first"))
    (unless (member id romacs-agent-log--attributed)
      (romacs-agent-log--line event 'answer
                              (pcase (plist-get event :behavior)
                                ("allow" (concat (propertize (concat (romacs-agent-glyph 'allowed) " ") 'face 'romacs-agent-log-allowed) "allowed (who: not recorded)"))
                                ("deny" (concat (propertize (concat (romacs-agent-glyph 'denied) " ") 'face 'romacs-agent-log-denied) "denied (who: not recorded)"))
                                (_ (propertize (if (eq (plist-get event :how) 'harness)
                                                   "· settled by the harness: no longer asked"
                                                 "· settled: the harness no longer asks")
                                               'face 'romacs-agent-log-note)))))))

(defun romacs-agent-log--incomings (event)
  "What input EVENT brought from elsewhere, as plists of :from :state
:text (`romacs-agent-log-rounds-incoming'), or nil for the user's own
words: the messages Romacs delivered, else what its text says it is."
  (if-let* ((messages (plist-get event :messages)))
      ;; Each as Romacs delivered it: whom from, a wake's state or the
      ;; message's kind, its own body.
      (mapcar (lambda (m) (list :from (or (plist-get (plist-get m :from) :name) "a session")
                                :state (or (plist-get (plist-get m :wake) :state) (plist-get m :kind))
                                :text (or (plist-get m :text) (plist-get event :text))))
              messages)
    (romacs-agent-incoming-of (plist-get event :text))))

(defun romacs-agent-log--prompt (event)
  "Draw input EVENT: the user's message, opening a round, or what came
from elsewhere, opening one of its own.  One drawn as it was
sent (`romacs-agent-log--drawn-ahead') is not drawn again."
  (if-let* ((incomings (romacs-agent-log--incomings event)))
      (dolist (incoming incomings) (romacs-agent-log-rounds-incoming event incoming))
    (if-let* ((ahead (assoc (plist-get event :queued) romacs-agent-log--drawn-ahead)))
        (pcase-let ((`(,_ ,start . ,end) ahead))
          (setq romacs-agent-log--drawn-ahead (delq ahead romacs-agent-log--drawn-ahead))
          (romacs-agent-log--writing
            (when-let* ((seq (plist-get event :seq))) (put-text-property start end 'romacs-agent-log-seq seq))
            (when-let* ((request (plist-get event :request))) (put-text-property start end 'romacs-agent-log-turn request)))
          (set-marker start nil)
          (set-marker end nil))
      (romacs-agent-log--prompt-own event))))

(defun romacs-agent-log--prompt-own (event)
  "Draw input EVENT, the user's own message, the images it links under it."
  (let* ((text (or (plist-get event :text) ""))
         (images (plist-get event :images))
         (_ (push (string-trim text) romacs-agent-log--prompts))
         (shown (romacs-agent-log-images-message (propertize (string-trim text) 'face 'romacs-agent-log-prompt)))
         (head (cond ((plist-get event :steer) (propertize (concat (romacs-agent-glyph 'steer) " ") 'face 'romacs-agent-log-prompt))
                     (t (propertize (concat (romacs-agent-glyph 'prompt) " ") 'face 'romacs-agent-log-prompt-mark)))))
    (romacs-agent-log--line event 'prompt
                            (let ((line (concat (if (romacs-agent-log--blank-p) "" "\n")
                                                head
                                                (car shown)
                                                (if images (propertize (format "  [%d image%s]" (length images) (if (cdr images) "s" ""))
                                                                       'face 'romacs-agent-log-note)
                                                  "")
                                                (if (cdr shown) (concat "\n" (cdr shown)) ""))))
                              ;; The turn it starts, by its request, on all of it
                              ;; (where prompt motion lands too): a diff or a
                              ;; rollback of the turn at point reads it.
                              (let ((line (romacs-agent-log-rounds-you line)))
                                (if-let* ((request (plist-get event :request)))
                                    (propertize line 'romacs-agent-log-turn request)
                                  line))))))

(defun romacs-agent-log--done (event)
  "Draw turn end EVENT: a rule with how long it took, when it ended and
why it failed; what it cost RET on it shows, never the rule."
  (romacs-agent-log--line
   event 'turn
   (let ((cost (plist-get event :cost)))
     (concat (when-let* ((reason (or (plist-get event :reason) (and (plist-get event :error) (plist-get event :text)))))
               (concat (propertize (concat (romacs-agent-glyph 'denied) " " reason) 'face 'romacs-agent-log-denied) "\n"))
             (propertize
              (concat (romacs-agent-glyph-styled 'turn-end)
                      (propertize
                       (concat " " (string-join (delq nil (list
                                                           (and (plist-get event :interrupted) "interrupted")
                                                           (when-let* ((s (plist-get event :duration))) (format "%ds" (round s)))
                                                           ;; A transcript's turns may not say when they ended.
                                                           (when-let* ((time (plist-get event :time))) (format-time-string "%H:%M" time))))
                                                " · "))
                       'face 'romacs-agent-log-rule))
              'romacs-agent-log-full (and cost (cons nil (format "This turn cost $%.2f." cost))))))))

(defun romacs-agent-log--retire-offer ()
  "The plan row drawn taking y offers nothing more: its keys are the
transcript's again, as any other row's."
  (save-restriction
    (widen)
    (let ((at (point-min)))
      (while (setq at (text-property-not-all at (point-max) 'romacs-agent-log-proceed nil))
        (let ((end (next-single-property-change at 'romacs-agent-log-proceed nil (point-max))))
          (romacs-agent-log--writing
            (remove-text-properties at end '(romacs-agent-log-proceed nil))
            (put-text-property at end 'keymap (or romacs-agent-log--text-map romacs-agent-log-transcript-map)))
          (setq at end)))))
  (setq romacs-agent-log--offered nil))

(defun romacs-agent-log--offer-moved ()
  "Retire the plan row drawn taking y once its session no longer offers
that plan: replaced, proceeded with or taken back."
  (when (and romacs-agent-log--offered (not (eql romacs-agent-log--offered (romacs-agent-log--proceed-offered))))
    (romacs-agent-log--retire-offer)))

(defun romacs-agent-log--proceed-offered ()
  "The plan the chat's session offers to proceed with by leaving plan
mode, its event's seq, or nil: the session's own fact
\=(`romacs-agent-proceed')."
  (and romacs-agent-log--session (romacs-agent-plan-offered romacs-agent-log--session)))

(defun romacs-agent-log--attributed (event)
  "Draw EVENT, who answered a request: said, its block settled once its
answer is written."
  (push (plist-get event :request-id) romacs-agent-log--attributed)
  (romacs-agent-log--line event 'answer
                          ;; A service older than :actor says who alone.
                          (romacs-agent-log--answer-text (or (plist-get event :actor)
                                                             (list :kind (or (plist-get event :by) "unknown")))
                                                         (plist-get event :decision)
                                                         (plist-get event :scope) (plist-get event :reason)
                                                         (plist-get event :answers))))

(defun romacs-agent-log--plan (session event)
  "Draw EVENT, SESSION's plan; the one it offers to proceed with, its text
alone takes y, for that plan (`romacs-agent-proceed'), until it offers
another or none (`romacs-agent-log--offer-moved')."
  (let ((text (concat (propertize (concat (romacs-agent-glyph 'plan) " Plan\n") 'face 'romacs-agent-log-prompt) (plist-get event :text)))
        (seq (plist-get event :seq)))
    (when (and seq (eql seq (romacs-agent-plan-offered session)))
      (when romacs-agent-log--offered (romacs-agent-log--retire-offer))
      (setq text (propertize text 'romacs-agent-log-proceed seq 'keymap romacs-agent-log-plan-map)
            romacs-agent-log--offered seq))
    (romacs-agent-log--line event 'plan text)))

(defun romacs-agent-log--compacted (event)
  "Draw EVENT, the context compacted: its summary's first lines, all of it
on RET from anywhere in the entry."
  (let* ((summary (or (plist-get event :text) ""))
         (lines (romacs-agent-log--lines summary romacs-agent-log-output-lines)))
    (romacs-agent-log--line event 'note
                            (propertize
                             (concat "· context compacted\n" (car lines)
                                     (if-let* ((more (romacs-agent-log--more (cdr lines) romacs-agent-log-output-lines summary)))
                                         (concat "\n" more)
                                       ""))
                             'romacs-agent-log-full (cons nil summary))
                            'romacs-agent-log-note)))

(defun romacs-agent-log--exit (session event)
  "Draw EVENT, SESSION's harness exited: a turn it cut is a round ended,
and an exit a per-turn driver's turn did not mean is said."
  (setq romacs-agent-log--current nil romacs-agent-log--early nil)
  (romacs-agent-log--close-asks session event 'exit)
  (romacs-agent-log--close-stream)
  (romacs-agent-log-rounds-end)
  (unless (and (romacs-agent--per-turn-p session) (eql (plist-get event :status) 0))
    (romacs-agent-log--note event (format "harness exited (%s)" (plist-get event :status)))))

(defun romacs-agent-log--selection-label (selection)
  "SELECTION, a model and effort, as a note says it."
  (mapconcat #'identity (or (delq nil (list (plist-get selection :model) (plist-get selection :effort)))
                            '("harness's own"))
             " · "))

(defun romacs-agent-log--unknown (event)
  "Draw EVENT, what Romacs does not read of its harness: named, its whole
on RET."
  (let* ((raw (plist-get event :raw))
         (name (or (plist-get event :method)
                   (and (hash-table-p raw) (stringp (gethash "type" raw)) (gethash "type" raw))
                   (and (stringp raw) (truncate-string-to-width (car (split-string raw "\n")) 100
                                                                nil nil (truncate-string-ellipsis)))
                   "a line Romacs does not read")))
    (romacs-agent-log--line event 'note
                            (propertize (concat "· " name)
                                        'romacs-agent-log-full (cons nil (if (stringp raw) raw (romacs-agent-log--json raw))))
                            'romacs-agent-log-note)))

(defun romacs-agent-log--selection-text (event)
  "Describe model/effort selection change EVENT as a transcript note."
  (format "%s → %s"
          (romacs-agent-log--selection-label (plist-get event :from))
          (romacs-agent-log--selection-label (plist-get event :to))))

(defun romacs-agent-log--renewed-text (event)
  "Describe conversation renewal EVENT as a transcript note."
  (if-let* ((provider (plist-get event :provider)))
      (format "switched to %s: a new conversation, briefed on this one" provider)
    (if (equal (plist-get event :why) "clear")
        "cleared: a new conversation"
      (format "renewed: a new conversation%s"
              (if-let* ((why (plist-get event :why))) (format " (%s)" why) "")))))

(defun romacs-agent-log-draw (session event)
  "Draw SESSION's EVENT in the current chat."
  (pcase (plist-get event :type)
    ('input (romacs-agent-log--prompt event))
    ;; A per-turn driver's delivery waiting: its `input' draws it.
    ('incoming nil)
    ('arrival (romacs-agent-log-rounds-incoming event event))
    ('delta (when-let* ((text (plist-get event :text))) (romacs-agent-log--stream event 'text text)))
    ('thinking (when-let* ((text (plist-get event :text))) (romacs-agent-log--stream event 'thinking text)))
    ('message-end (if-let* ((block (romacs-agent-log--block (plist-get event :parent))))
                      (romacs-agent-log--flush block)
                    (romacs-agent-log--close-stream)))
    ('tool (romacs-agent-log--tool event))
    ('task (romacs-agent-log--task session event))
    ('tool-output (romacs-agent-log--tool-output event))
    ('approval (romacs-agent-log--ask session event))
    ;; Who answered: said, the block settled once its answer is written.
    ('attributed (romacs-agent-log--attributed event))
    ('answered (romacs-agent-log--answered event))
    ('plan (romacs-agent-log--plan session event))
    ('done (setq romacs-agent-log--current nil romacs-agent-log--early nil)
           (romacs-agent-log--close-asks session event 'turn-end)
           (romacs-agent-log--done event)
           (romacs-agent-log-rounds-end))
    ('error (romacs-agent-log--line event 'error (concat (romacs-agent-glyph 'denied) " " (or (plist-get event :text) "error")) 'romacs-agent-log-denied))
    ('unstarted (romacs-agent-log--line event 'error (concat (romacs-agent-glyph 'denied) " " (or (plist-get event :text) "never started"))
                                        'romacs-agent-log-denied))
    ;; What a session's state says (the header shows it) is no line.
    ('status (when-let* ((text (plist-get event :text))
                         ((not (member text '("requesting" "selection armed")))))
               (romacs-agent-log--note event text)))
    ('compacted (romacs-agent-log--compacted event))
    ;; A harness transcript's line not going on from the one above it.
    ('seam (romacs-agent-log--note event "goes on from an earlier point"))
    ('large (romacs-agent-log--note event (format "a record of %s (%d bytes), not shown"
                                                  (file-size-human-readable (plist-get event :bytes)) (plist-get event :bytes))))
    ('exit (romacs-agent-log--exit session event))
    ('renewed (romacs-agent-log--note event (romacs-agent-log--renewed-text event)))
    ('forked (romacs-agent-log--note event (format "forked from %s" (or (plist-get event :title) (plist-get event :from)))))
    ('rolled-back (romacs-agent-log-turns-rolled-back event))
    ('replied (romacs-agent-log--note event (format "replied to %s" (plist-get event :message))))
    ('selection (romacs-agent-log--note event (romacs-agent-log--selection-text event)))
    ('unknown (romacs-agent-log--unknown event))
    ;; State, not content: the header and separator say it.
    (_ nil)))

;;; The separator and header

(defun romacs-agent-log--doing (session)
  "What SESSION does now, as the separator says it: (STATE . WORDS).
This chat's own facts come first: a request it shows still pending, or
a plan it offers, waits on the user, though the session's state may not
say so yet (a remote mirror's row comes after its requests).  Else STATE
is the session's own (`romacs-agent-doing').  WORDS is nil when the
working thread says it alone: busy or idle."
  (let ((state (romacs-agent-state session)) (pending (romacs-agent-log--pending)))
    (pcase (if pending 'waiting (romacs-agent-doing session))
      ('waiting
       (let ((question (when-let* ((ask (car pending)))
                         (get-text-property (romacs-agent-log-ask-start ask) 'romacs-agent-log-questions))))
         (cons 'waiting (substitute-command-keys
                         (concat (romacs-agent-glyph 'asks) " waits on you: \\<romacs-agent-log-mode-map>\\[romacs-agent-log-allow] "
                                 (if question "choose" "allow") " · \\[romacs-agent-log-deny] "
                                 (if question "decline" "deny") " · \\[romacs-agent-log-next-ask] goes to it")))))
      ((and 'idle (guard (eq state 'idle)) (guard (romacs-agent-plan-offer-waits session)))
       (cons 'waiting (substitute-command-keys
                       (concat (romacs-agent-glyph 'asks) " plan ready: \\<romacs-agent-log-mode-map>\\[romacs-agent-log-allow] proceeds, leaving plan mode · type to keep planning"))))
      ((guard (romacs-agent-composer-slash-doing (current-buffer)))
       (romacs-agent-composer-slash-doing (current-buffer)))
      ;; Busy or idle, the thread's motion says; what runs, its row does.
      ('working (cons 'working nil))
      ;; A turn that failed and is not yet seen: said so, until the next.
      ('failed (cons 'failed "failed"))
      (_ (cons 'idle (unless (or (eq state 'idle) (romacs-agent--background-waiting-p session))
                       (format "%s" state)))))))

(defvar romacs-agent-log-separator-rows-function nil
  "A function of no arguments giving the rows the separator shows between
its rule and the composer's prompt, each ending in a newline (what waits
to be sent: romacs-agent-log-queue.el), or nil for none.")

(defun romacs-agent-log--divider-text (doing)
  "The divider line for DOING, (STATE . WORDS): its rule is its newline's
face, which each window showing it extends to that window's edge."
  (let ((face (pcase (car doing) ('waiting 'romacs-agent-log-ask) ('working 'romacs-working-running)
                ('failed 'romacs-agent-log-denied) (_ 'romacs-agent-log-rule))))
    (concat (romacs-working-still romacs-agent-log--thread-cols (romacs-agent-log--work doing))
            (if (cdr doing) (concat " " (propertize (cdr doing) 'face (list face 'bold)) " ") " ")
            (propertize "\n" 'face 'romacs-agent-log-rule-line))))

(defun romacs-agent-log--separator-field (text)
  "TEXT as read-only chrome, including its boundary with the composer."
  (propertize (romacs-agent-log--sealed text) 'field 'romacs-agent-log-separator))

(defun romacs-agent-log--write-separator (divider rows)
  "Write DIVIDER and ROWS below the live activity, preserving the composer."
  (let* ((marker (romacs-agent-log--divider-marker))
         (start (marker-position marker))
         (end (marker-position romacs-agent-log--end))
         (old (- romacs-agent-log--input start))
         (prompt (if romacs-agent-log--floating
                     rows
                   (concat rows (propertize (concat (romacs-agent-glyph 'composer) " ")
                                            'face (if romacs-agent-log--sending 'romacs-agent-compose-sending
                                                    'romacs-agent-log-prompt))))))
    (goto-char start)
    (insert (romacs-agent-log--separator-field (concat divider prompt)))
    (delete-region (point) (+ (point) old))
    (set-marker romacs-agent-log--input (point))
    (set-marker marker start)
    (when-let* ((bounds (romacs-agent-log-activity-bounds))) (set-marker (cdr bounds) start))
    (set-marker romacs-agent-log--end end)
    (when romacs-agent-log--floating
      (romacs-agent-composer-refresh-header (current-buffer)))))

(defun romacs-agent-log--activity-refresh ()
  "Show the session's unsettled threads and active subagents above the divider."
  (when romacs-agent-log--input
    (save-restriction
      (widen)
      (let ((text (romacs-agent-log-activity-lines (romacs-agent-children-rows romacs-agent-log--session)
                                                   romacs-agent-log-row-width))
            (end (marker-position romacs-agent-log--end)))
        (romacs-agent-log--writing
          (romacs-agent-log-activity-set (romacs-agent-log--separator-field text) end)
          (set-marker romacs-agent-log--end end))))))

(defun romacs-agent-log--separator (&optional force)
  "Write the separator again when what the session does, or what waits to
be sent, changed; a plan row its session no longer offers takes y no
more (`romacs-agent-log--offer-moved')."
  (romacs-agent-log--offer-moved)
  (let ((doing (romacs-agent-log--doing romacs-agent-log--session))
        (rows (and romacs-agent-log-separator-rows-function (funcall romacs-agent-log-separator-rows-function))))
    (when (or force (not (equal doing romacs-agent-log--state))
              (not (equal-including-properties rows romacs-agent-log--rows)))
      (setq romacs-agent-log--state doing romacs-agent-log--rows rows)
      (let ((on (get-text-property (point) 'romacs-agent-log-queued)))
        (romacs-agent-log--writing
          (save-excursion
            ;; The new one put before the old one goes: a point in the
            ;; composer stays there, one at the transcript's end stays there.
            (romacs-agent-log--write-separator (romacs-agent-log--divider-text doing) rows))
          (romacs-agent-log-attach-place))
      ;; Point on a queued row stays on it while it waits.
      (when-let* ((on) (at (text-property-any romacs-agent-log--end romacs-agent-log--input 'romacs-agent-log-queued on)))
        (goto-char at)))
      ;; The thread moves as the session does, drawn by the display.
      (romacs-working-set (current-buffer) (romacs-agent-log--work doing)))))

(defun romacs-agent-log--marks-changed ()
  "A mark of `romacs-agent-glyph-alist' changed: every chat's separator,
the composer's mark in it, is written again, a narrowed chat's too."
  (dolist (buffer (buffer-list))
    (when (markerp (buffer-local-value 'romacs-agent-log--input buffer))
      (with-current-buffer buffer
        (if (not (buffer-narrowed-p))
            (romacs-agent-log--separator t)
          ;; The narrowing's end stays before the separator written at it.
          (let ((beg (point-min-marker)) (end (copy-marker (point-max))))
            (unwind-protect (progn (widen) (romacs-agent-log--separator t))
              (narrow-to-region beg end)
              (set-marker beg nil)
              (set-marker end nil))))))))

(add-hook 'romacs-agent-glyph-alist-changed-hook #'romacs-agent-log--marks-changed)

(defun romacs-agent-log--header-inputs (session)
  "What SESSION's header reads (`romacs-agent-ui--header-inputs'), its
state as its summary says it when that summary is SESSION's: another
machine's mirror, or the session this editor has loaded.  A record no
registry holds (a transcript's, a copy) says its own, never asking the
store for a row on each tick."
  (romacs-agent-ui--header-inputs
   session (and (or (not (romacs-agent-log-source-commands-p romacs-agent-log--source))
                    (eq (romacs-agent-loaded (romacs-agent-id session)) session))
                (romacs-agent-log--summary))))

(defun romacs-agent-log--waiting-count ()
  "How many things wait on the user here: its approvals, and a plan offered."
  (+ (length romacs-agent-log--asks)
     (if (and romacs-agent-log--session (romacs-agent-plan-offer-waits romacs-agent-log--session)) 1 0)))

(defun romacs-agent-log--header-snapshot (session)
  "Read the values from SESSION and this chat that the header needs."
  (let* ((state (romacs-agent-state session))
         (pending (romacs-agent-log--waiting-count))
         (start (romacs-agent-turn-start session))
         (elapsed (and start (zerop pending) (memq state '(starting running))
                       (not (romacs-agent--background-waiting-p session))
                       (round (- (float-time) start)))))
    (list (romacs-agent-log--header-inputs session) pending elapsed (eq state 'history))))

(defun romacs-agent-log--header-show ()
  "Make the header say what the session says now: a value, never a form,
so a redisplay runs no Lisp for it; made only when what it reads changed."
  (let ((inputs (romacs-agent-log--header-snapshot romacs-agent-log--session))
        (chip (romacs-agent-ui-chip-of (current-buffer))))
    (unless (equal-including-properties inputs romacs-agent-log--header-made)
      (setq romacs-agent-log--header-made inputs)
      (let ((header (string-replace "%" "%%" (apply #'romacs-agent-log--header inputs))))
        (unless (equal-including-properties header header-line-format)
          (setq header-line-format header)
          (force-mode-line-update)))
      ;; The composer shows the chip too: told when it is made anew.
      (when (and romacs-agent-log--floating (not (eq chip (romacs-agent-ui-chip-of (current-buffer)))))
        (romacs-agent-composer-refresh-header (current-buffer))))))

(defun romacs-agent-log--header (inputs pending elapsed history)
  "Render the chat header from INPUTS, PENDING requests and ELAPSED seconds.
HISTORY says the chat shows a read-only transcript."
  (concat (romacs-agent-ui--header-text inputs)
          (when (> pending 0)
            (propertize (format "  %s %d wait%s on you" (romacs-agent-glyph 'asks) pending (if (= pending 1) "s" ""))
                        'face 'romacs-agent-log-ask))
          (when history
            (concat " read-only · "
                    (propertize (substitute-command-keys
                                 "\\<romacs-agent-history-text-map>\\[romacs-agent-history-resume-this]")
                                'face 'romacs-agent-log-header-key)
                    " resumes"))
          (when elapsed
            (propertize (format "  %ds · %s stops" elapsed
                                (substitute-command-keys "\\<romacs-agent-log-mode-map>\\[romacs-agent-log-interrupt]"))
                        'face 'romacs-agent-log-note))))

;;; The clock

;; One timer redraws the header of every shown chat whose turn runs, once
;; a second; it ends when none runs.
(defvar romacs-agent-log--ticker nil
  "Timer refreshing elapsed-time headers for visible running chats.")

(defun romacs-agent-log--tick ()
  "Refresh headers of visible running chats and stop when none run."
  (let ((running nil))
    (dolist (window (window-list-1 nil 'nomini 'visible))
      (with-current-buffer (window-buffer window)
        (when (and (derived-mode-p 'romacs-agent-log-mode)
                   (memq (romacs-agent-state romacs-agent-log--session) '(starting running waiting-approval))
                   (not (romacs-agent--background-waiting-p romacs-agent-log--session)))
          (setq running t)
          (romacs-agent-log--header-show))))
    (unless (or running (not (timerp romacs-agent-log--ticker)))
      (cancel-timer romacs-agent-log--ticker)
      (setq romacs-agent-log--ticker nil))))

(defun romacs-agent-log--tick-start ()
  "Start the elapsed-time header ticker if it is not already running."
  (unless (timerp romacs-agent-log--ticker)
    (setq romacs-agent-log--ticker (run-at-time 1 1 #'romacs-agent-log--tick))))

(provide 'romacs-agent-log-render)
;;; romacs-agent-log-render.el ends here
