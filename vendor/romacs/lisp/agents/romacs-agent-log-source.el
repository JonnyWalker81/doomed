;;; romacs-agent-log-source.el --- Local chat source, replay, and history paging  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Fourth layer of the `romacs-agent-log' DAG
;; (core -> blocks -> render -> source -> draft -> log).
;; Owns the local source implementation (`romacs-agent-log-local-source'
;; methods), session binding/reset helpers, journal/ring replay, imported
;; transcripts, segment-plan and Rust tail paging, earlier-turn loading,
;; and ask synchronization.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'seq)
(require 'romacs-agent-glyphs)
(require 'romacs-agent-log-core)
(require 'romacs-agent-log-blocks)
(require 'romacs-agent-log-render)

(defvar romacs-agent-event-functions)
(defvar romacs-agent-ui--session)
(defvar romacs-agent-log-tables--target)
(declare-function romacs-agent-id "romacs-agent-core" (session))
(declare-function romacs-agent-cwd "romacs-agent-core" (session))
(declare-function romacs-agent-title "romacs-agent-core" (session))
(declare-function romacs-agent-state "romacs-agent-core" (session))
(declare-function romacs-agent-harness "romacs-agent-core" (session))
(declare-function romacs-agent-harness-session "romacs-agent-core" (session))
(declare-function romacs-agent-dir "romacs-agent-core" (session))
(declare-function romacs-agent-options "romacs-agent-core" (session))
(declare-function romacs-agent-imported "romacs-agent-core" (session))
(declare-function romacs-agent-seq "romacs-agent-core" (session))
(declare-function romacs-agent-approvals "romacs-agent-core" (session))
(declare-function romacs-agent-loaded "romacs-agent-core" (id))
(declare-function romacs-agent-get "romacs-agent-state" (id &optional row-only))
(declare-function romacs-agent-submit "romacs-agent-queue" (session-id intent callback))
(declare-function romacs-agent-interrupt "romacs-agent" (session))
(declare-function romacs-agent-respond "romacs-agent" (session request-id allow &optional message by))
(declare-function romacs-agent-mark-seen "romacs-agent-state" (session))
(declare-function romacs-agent-request-event "romacs-agent-drivers" (session id request))
(declare-function romacs-agent-replay-copy "romacs-agent-state" (session from &optional harness))
(declare-function romacs-agent--clear-message "romacs-agent-journal" (session))
(declare-function romacs-agent-replay-record "romacs-agent-state" (copy record))
(declare-function romacs-agent-tail-start "romacs-agent-kept" (session turns records &optional end))
(declare-function romacs-agent--harness-get "romacs-agent-drivers" (session key))
(declare-function romacs-agent--auto-answer-p "romacs-agent-core" (_session event))
(declare-function romacs-agent--read-journal "romacs-agent-relay" (session function &optional from end skip))
(declare-function romacs-agent--value "romacs-agent-record" (value))
(declare-function romacs-agent--fetch-ring "romacs-agent-journal" (session))
(declare-function romacs-agent--live-host-p "romacs-agent-relay" (session))
(declare-function romacs-agent--ring-host-p "romacs-agent-journal" (session))
(declare-function romacs-agent-ask-open "romacs-agent-ask" (session id questions &optional place respond))
(declare-function romacs-agent-events-p "romacs-agent-events" (session))
(declare-function romacs-agent-events-journal-page "romacs-agent-events" (session items more))
(declare-function romacs-agent-events-journal-turn-p "romacs-agent-events" (items))
(declare-function romacs-agent-events-journal-records "romacs-agent-events" (items))
(declare-function romacs-agent-history-events "romacs-agent-history" (harness imported))
(declare-function romacs-agent-history-paged-p "romacs-agent-history" (harness))
(declare-function romacs-agent-history-segment-plan "romacs-agent-history" (session &optional include-empty))
(declare-function romacs-agent-history-unavailable-note "romacs-agent-history" (session))
(declare-function romacs-agent-history-romacs-index "romacs-agent-history" (session))
(declare-function romacs-agent-history-enrich-page "romacs-agent-history" (events index))
(declare-function romacs-agent-history-open-page "romacs-agent-history" (harness imported &optional budget))
(declare-function romacs-agent-history-page "romacs-agent-history" (harness handle &optional budget below))
(declare-function romacs-agent-history-open-run "romacs-agent-history" (run &optional budget))
(declare-function romacs-agent-history-close "romacs-agent-history" (handle))
(declare-function romacs--harness-log-open "crates/romacs-vm/src/prims/agent_log.rs" (logs &optional harness))
(declare-function romacs--harness-log-fill "crates/romacs-vm/src/prims/agent_log.rs" (handle direction lines bytes scan))
(declare-function romacs-agent-log-activity-set "romacs-agent-log-activity" (text &optional at))
(declare-function romacs-agent-log-tables--width "romacs-agent-log-tables" ())
(declare-function romacs-agent-log-turns--dim-above "romacs-agent-log-turns" (end))

(defcustom romacs-agent-log-records 4000
  "The most of a session's latest records its chat draws as it opens,
whatever turns they are: a turn longer than that opens at its end."
  :type 'natnum :group 'romacs-agent)

(defcustom romacs-agent-log-turns 10
  "How many of a session's latest turns its chat shows as it opens; the
line above them brings earlier ones."
  :type 'natnum :group 'romacs-agent)

(defvar-local romacs-agent-log--seq 0 "The seq of the last record drawn.")
(defvar-local romacs-agent-log--from nil
  "Where the drawn records begin (a place, as `romacs-agent--journal-tail'
gives it), or nil when they begin at the session's start; `transcript'
when the harness transcript drawn above them has more above it
\=(`romacs-agent-log--transcript').")
(defvar-local romacs-agent-log--romacs-index nil
  "In-memory `romacs.jsonl' index `(REQUESTS . ANSWERS)' for paged chats.")
(defvar-local romacs-agent-log--earlier-segments nil
  "Earlier segment-plan runs above the active transcript handle.")

(defvar-local romacs-agent-log--transcript nil
  "The unread rest of the harness transcript drawn above the records:
\=(HANDLE . HARNESS), HANDLE a `romacs--harness-log-open' handle; nil when
none is.")
(defvar-local romacs-agent-log--filled nil
  "Whether the chat has drawn its session's records: a restored chat does
when a window first shows it.")

(defun romacs-agent-log--buffer-name (session)
  "SESSION's chat buffer name: *subagent: TITLE* when another session
delegated it, else *agent: TITLE*."
  (format (if (plist-get (romacs-agent-options session) :parent) "*subagent: %s*" "*agent: %s*")
          (or (romacs-agent-title session) (romacs-agent-id session))))

(defun romacs-agent-log--set-session (session)
  "Make SESSION the current chat's, named by its title; the session this
editor's session commands act on (`romacs-agent-ui--session'), when they
act on its source's."
  (setq romacs-agent-log--session session romacs-agent-log--session-id (romacs-agent-id session))
  (setq-local romacs-agent-ui--session (and (romacs-agent-log--commands-p) session))
  (let ((name (romacs-agent-log--buffer-name session)))
    (unless (equal (buffer-name) name) (rename-buffer name t)))
  (when-let* ((directory (romacs-agent-log-source-directory romacs-agent-log--source session)))
    (setq default-directory (file-name-as-directory directory)))
  (romacs-agent-log--header-show))

(defun romacs-agent-log--clear ()
  "Empty the current chat's transcript, to draw its session afresh: what it
drew forgotten, its markers let go, its composer kept."
  ;; What streams is dropped, not faced: its text goes too.
  (romacs-agent-log--close-stream 'discard)
  (romacs-agent-log--close-transcript)
  (romacs-agent-log--writing (romacs-agent-log-activity-set ""))
  (when romacs-agent-log--blocks
    (mapc #'romacs-agent-log--close-block (hash-table-values romacs-agent-log--blocks)))
  (dolist (ask romacs-agent-log--asks)
    (set-marker (romacs-agent-log-ask-start ask) nil)
    (set-marker (romacs-agent-log-ask-end ask) nil))
  (dolist (owed romacs-agent-log--ended-asks) (set-marker (romacs-agent-log-owed-at owed) nil))
  (pcase-dolist (`(,_ ,start . ,end) romacs-agent-log--drawn-ahead) (set-marker start nil) (set-marker end nil))
  (romacs-agent-log--writing
    (delete-region (point-min) romacs-agent-log--end))
  (setq romacs-agent-log--current nil romacs-agent-log--early nil romacs-agent-log--asks nil
        romacs-agent-log--attributed nil romacs-agent-log--ended-asks nil
        romacs-agent-log--prompts nil romacs-agent-log--seq 0 romacs-agent-log--drawn-ahead nil
        romacs-agent-log--from nil romacs-agent-log--root-kind nil romacs-agent-log--offered nil
        romacs-agent-log--thinking-overrides nil romacs-agent-log--earlier-segments nil))

(cl-defmethod romacs-agent-log-source-directory ((_source romacs-agent-log-local-source) session)
  (let ((cwd (romacs-agent-cwd session)))
    (and cwd (file-directory-p cwd) (expand-file-name cwd))))

(defun romacs-agent-log--loaded (session)
  "SESSION, the chat's, loaded: a restored chat's is its row until used."
  (let ((id (romacs-agent-id session)))
    (unless (eq (romacs-agent-loaded id) session)
      (romacs-agent-log--set-session (or (romacs-agent-get id) session)))
    romacs-agent-log--session))

(cl-defmethod romacs-agent-log-source-approvals ((_source romacs-agent-log-local-source) session)
  (romacs-agent-approvals session))

(cl-defmethod romacs-agent-log-source-submit ((_source romacs-agent-log-local-source) session intent callback)
  (romacs-agent-submit (romacs-agent-id (romacs-agent-log--loaded session)) intent callback))

(cl-defmethod romacs-agent-log-source-interrupt ((_source romacs-agent-log-local-source) session)
  (romacs-agent-interrupt (romacs-agent-log--loaded session)))

(cl-defmethod romacs-agent-log-source-respond ((_source romacs-agent-log-local-source) session id allow reason)
  (romacs-agent-respond (romacs-agent-log--loaded session) id allow reason 'user))

(cl-defmethod romacs-agent-log-source-ask ((_source romacs-agent-log-local-source) session id questions)
  (romacs-agent-ask-open (romacs-agent-log--loaded session) id questions))

(cl-defmethod romacs-agent-log-source-seen ((_source romacs-agent-log-local-source) session)
  (romacs-agent-mark-seen session))

(cl-defmethod romacs-agent-log-source-request-event ((_source romacs-agent-log-local-source) session id request)
  (romacs-agent-request-event session id request))

(cl-defmethod romacs-agent-log-source-chats ((_source romacs-agent-log-local-source))
  romacs-agent-log--chats)

(cl-defmethod romacs-agent-log-source-answers-p ((_source romacs-agent-log-local-source) session event)
  (romacs-agent--auto-answer-p session event))

(cl-defmethod romacs-agent-log-source-commands-p ((_source romacs-agent-log-local-source))
  t)

(cl-defmethod romacs-agent-log-source-restorable-p ((_source romacs-agent-log-local-source))
  t)

;;; Replay

(defun romacs-agent-log--replay (session from end)
  "Draw SESSION's records from place FROM to place END at the transcript's
end, replayed into a copy so the session is not touched."
  (let ((scratch (romacs-agent-replay-copy session from)) (buffer (current-buffer)))
    ;; Its message is the live session's: a delta before the first message
    ;; begun here is of none, and marks none as streamed, so that one is
    ;; drawn whole whose own deltas are passed over.
    (romacs-agent--clear-message scratch)
    (let ((romacs-agent-event-functions
           (list (lambda (_ event)
                   (with-current-buffer buffer
                     (let ((romacs-agent-log--replaying scratch))
                       (romacs-agent-log-draw session event))
                     (when-let* ((seq (plist-get event :seq))) (setq romacs-agent-log--seq (max romacs-agent-log--seq seq))))))))
      ;; What a whole record says again is drawn from that.
      (romacs-agent--read-journal session (lambda (record) (romacs-agent-replay-record scratch record)) from end
                                  (romacs-agent--harness-get session :streamed-skip)))
    (romacs-agent-log--close-stream)))

(defun romacs-agent-log--earlier-line (from)
  "Format the clickable earlier-turns marker line for position FROM."
  (romacs-agent-log--sealed
   (propertize (concat (propertize (format "%s earlier turns · %s shows them" (romacs-agent-glyph 'earlier) (romacs-agent-log--key 'romacs-agent-log-open))
                                   'face 'romacs-agent-log-note)
                       "\n")
               'romacs-agent-log-earlier from 'romacs-agent-log-entry 'earlier)))

(defun romacs-agent-log--read-imported (session imported)
  "Read for SESSION the end of the harness transcript IMPORTED names (:path,
:size): a page of it where its harness reads it a page at a time
\=(`romacs-agent-history-open-page'), its unread rest kept to draw above as
asked; from a prompt on otherwise (`romacs-agent-history-events').
Return (DRAW . KEPT): DRAW draws what was read into the current chat and
returns its events, KEPT whether a rest was kept."
  (require 'romacs-agent-history)
  (let* ((path (plist-get imported :path))
         (harness (or (plist-get imported :harness) (romacs-agent-harness session)))
         (paged (romacs-agent-history-paged-p harness))
         (read (if paged (romacs-agent-history-open-page harness imported)
                 (romacs-agent-history-events harness imported)))
         (kept (and paged (cdr read) t)))
    (when kept (let ((inhibit-quit t)) (romacs-agent-log--keep-transcript (cdr read) harness)))
    (cons (lambda ()
            (if (null read)
                (romacs-agent-log--line nil 'error (format "%s %s is gone" (romacs-agent-glyph 'denied) (abbreviate-file-name path)) 'romacs-agent-log-denied)
              (when (and (cdr read) (not paged))
                (romacs-agent-log--note nil (format "earlier turns are in %s" (abbreviate-file-name path))))
              (dolist (event (car read)) (romacs-agent-log-draw session event))
              (romacs-agent-log--close-stream))
            (car read))
          kept)))

(defun romacs-agent-log-draw-imported (session imported)
  "Draw the harness transcript IMPORTED names (:path, :size) for SESSION
at the chat's end, as `romacs-agent-log--read-imported' reads it, the rest
drawn above as asked.  Return the events drawn."
  (pcase-let ((`(,draw . ,kept) (romacs-agent-log--read-imported session imported)))
    (when kept
      (setq romacs-agent-log--from 'transcript)
      (romacs-agent-log--writing
        (save-excursion
          (goto-char (point-min))
          (insert (romacs-agent-log--earlier-line 'transcript)))))
    (funcall draw)))

(defun romacs-agent-log--close-handle ()
  "Close only the active harness transcript handle, keeping chat-wide state."
  (when-let* ((transcript romacs-agent-log--transcript))
    (setq romacs-agent-log--transcript nil)
    (romacs-agent-history-close (car transcript))))

(defun romacs-agent-log--keep-transcript (handle harness)
  "Keep HANDLE, the unread rest of HARNESS's transcript the chat draws the
end of, to draw above as asked (`romacs-agent-log-earlier')."
  (romacs-agent-log--close-handle)
  (setq romacs-agent-log--transcript (cons handle harness))
  (add-hook 'kill-buffer-hook #'romacs-agent-log--close-transcript nil t)
  (add-hook 'change-major-mode-hook #'romacs-agent-log--close-transcript nil t))

(defun romacs-agent-log--close-transcript ()
  "Let go of the harness transcript handle and chat-wide paging lists."
  (setq romacs-agent-log--romacs-index nil
        romacs-agent-log--earlier-segments nil)
  (romacs-agent-log--close-handle))

(defun romacs-agent-log--at<= (a b)
  "Whether transcript coordinate A `(SEGMENT . OFFSET)' is at or before B."
  (or (< (car a) (car b))
      (and (= (car a) (car b)) (<= (cdr a) (cdr b)))))

(defun romacs-agent-log--first-at ()
  "The first transcript coordinate drawn in this buffer, or nil."
  (when-let* ((pos (text-property-not-all (point-min) (point-max) 'romacs-agent-log-at nil)))
    (get-text-property pos 'romacs-agent-log-at)))

(defun romacs-agent-log--find-at (target)
  "The first position in this buffer at or past coordinate TARGET, or nil."
  (let ((pos (point-min)) (limit (point-max)) (found nil))
    (while (and (not found) (setq pos (text-property-not-all pos limit 'romacs-agent-log-at nil)))
      (if (romacs-agent-log--at<= target (get-text-property pos 'romacs-agent-log-at))
          (setq found pos)
        (setq pos (next-single-property-change pos 'romacs-agent-log-at nil limit))))
    found))

(defun romacs-agent-log--insert-seam (event pos)
  "Insert seam EVENT as a sealed note line at POS in the current chat."
  (romacs-agent-log--writing
    (save-excursion
      (goto-char pos)
      (let ((text (romacs-agent-log--entry
                   (propertize "· goes on from an earlier point" 'face 'romacs-agent-log-note)
                   'note event)))
        (insert (romacs-agent-log--sealed (if (bolp) text (concat "\n" text))))))))

(defun romacs-agent-log--draw-missing-segment (seg)
  "Draw one clickable placeholder row for missing segment SEG."
  (let ((label (capitalize (symbol-name (plist-get seg :harness)))))
    (romacs-agent-log--note '(:journal t)
                            (format "earlier %s log missing: open the journal view" label))))

(defun romacs-agent-log--renderable-run-p (run)
  "Whether segment plan RUN is directly renderable (`paged')."
  (eq (plist-get run :kind) 'paged))

(defun romacs-agent-log--split-plan (plan)
  "Split segment PLAN around its last renderable run: `(BEFORE LAST AFTER)'."
  (let ((idx nil) (i 0))
    (dolist (run plan)
      (when (romacs-agent-log--renderable-run-p run) (setq idx i))
      (setq i (1+ i)))
    (when idx
      (list (seq-take plan idx) (nth idx plan) (nthcdr (1+ idx) plan)))))

(defun romacs-agent-log--pop-earlier-segment (session)
  "Draw the newest remaining earlier segment of SESSION above the chat."
  (let* ((rev (reverse romacs-agent-log--earlier-segments))
         (run (car rev))
         (rest (nreverse (cdr rev))))
    (setq romacs-agent-log--earlier-segments rest)
    (if (not (romacs-agent-log--renderable-run-p run))
        (romacs-agent-log--draw-above session (and rest 'transcript)
                                      (lambda () (romacs-agent-log--draw-missing-segment run)))
      (let* ((harness (plist-get run :harness))
             (opened (condition-case nil (romacs-agent-history-open-run run) (error nil)))
             (raw (car opened)) (handle (cdr opened))
             (events (if romacs-agent-log--romacs-index
                         (romacs-agent-history-enrich-page raw romacs-agent-log--romacs-index)
                       raw)))
        (when handle (romacs-agent-log--keep-transcript handle harness))
        (romacs-agent-log--draw-above
         session (and (or handle rest) 'transcript)
         (lambda ()
           (if events (dolist (ev events) (romacs-agent-log-draw session ev))
             (romacs-agent-log--draw-missing-segment run))))))))

(defconst romacs-agent-log--journal-budget '(6 524288 4194304)
  "Rust pager budget `(LINES BYTES SCAN)' for tail-first `journal.jsonl' pages.")

(defun romacs-agent-log--journal-earlier (session handle)
  "Draw one earlier Rust-paged `journal.jsonl' page above the current chat."
  (let* ((page (apply #'romacs--harness-log-fill handle 'up romacs-agent-log--journal-budget))
         (journal (romacs-agent-events-journal-page session (plist-get page :items) (plist-get page :hole)))
         (sqlite-end (car journal))
         (more (and (plist-get page :hole) (not sqlite-end)))
         (items (if journal (cdr journal) (plist-get page :items))))
    (unless more (romacs-agent-log--close-handle))
    (let* ((imported (and (not more) (not sqlite-end) (romacs-agent-imported session)))
           (read (and imported (romacs-agent-log--read-imported session imported)))
           (next-from (cond (more 'transcript)
                            (sqlite-end sqlite-end)
                            ((cdr read) 'transcript))))
      (romacs-agent-log--draw-above
       session next-from
       (lambda ()
         (when read (funcall (car read)))
         (when items (romacs-agent-log--replay-ring session (romacs-agent-events-journal-records items) nil)))))))

(defun romacs-agent-log--transcript-earlier (session)
  "Draw the page of SESSION's harness transcript above what the chat shows."
  ;; One page is atomic: bounded by its budget, so C-g still lands within
  ;; one page without advancing the hole past rows never drawn.
  (let ((inhibit-quit t))
    (cond
     ((null romacs-agent-log--transcript)
      (when romacs-agent-log--earlier-segments
        (romacs-agent-log--pop-earlier-segment session)))
     ((eq (cdr romacs-agent-log--transcript) 'journal)
      (romacs-agent-log--journal-earlier session (car romacs-agent-log--transcript)))
     (t
      (pcase-let* ((`(,handle . ,harness) romacs-agent-log--transcript)
                   (`(,raw-events . ,more) (romacs-agent-history-page harness handle nil t))
                   (events (if romacs-agent-log--romacs-index
                               (romacs-agent-history-enrich-page raw-events romacs-agent-log--romacs-index)
                             raw-events))
                   (first-at (romacs-agent-log--first-at))
                   (late nil) (above nil)
                   (inline-missing (and (not more) romacs-agent-log--earlier-segments
                                        (cl-every (lambda (r) (not (romacs-agent-log--renderable-run-p r)))
                                                  romacs-agent-log--earlier-segments)
                                        romacs-agent-log--earlier-segments)))
        (dolist (event events)
          (let ((at (and (eq (plist-get event :type) 'seam) (plist-get event :at))))
            (if (and at first-at (romacs-agent-log--at<= first-at at) (romacs-agent-log--find-at at))
                (push event late)
              (push event above))))
        (dolist (event (nreverse late))
          (when-let* ((pos (romacs-agent-log--find-at (plist-get event :at))))
            (romacs-agent-log--insert-seam event pos)))
        (when inline-missing (setq romacs-agent-log--earlier-segments nil))
        (let ((more-after (or more romacs-agent-log--earlier-segments)))
          (romacs-agent-log--draw-above
           session (and more-after 'transcript)
           (lambda ()
             (dolist (seg inline-missing) (romacs-agent-log--draw-missing-segment seg))
             (dolist (event (nreverse above)) (romacs-agent-log-draw session event)))))
        (unless more
          (romacs-agent-log--close-handle)
          (unless romacs-agent-log--earlier-segments
            (setq romacs-agent-log--romacs-index nil))))))))

(defun romacs-agent-log--draw-opened-logs (session harness opened &optional more-before)
  "Draw tail page OPENED `(EVENTS . HANDLE)' of HARNESS logs for SESSION,
enriching turns from `romacs.jsonl'.  MORE-BEFORE keeps an earlier button
above even when HANDLE is nil.  Releases HANDLE on non-local exit."
  (pcase-let ((`(,raw-events . ,handle) opened)
              (ready nil))
    (unwind-protect
        (progn
          (when handle
            (let ((inhibit-quit t)) (romacs-agent-log--keep-transcript handle harness)))
          (let* ((index (romacs-agent-history-romacs-index session))
                 (events (romacs-agent-history-enrich-page raw-events index))
                 (has-more (or handle more-before)))
            (when has-more (setq romacs-agent-log--romacs-index index))
            (setq romacs-agent-log--from (and has-more 'transcript))
            (when has-more
              (romacs-agent-log--writing
                (save-excursion
                  (goto-char (point-min))
                  (insert (romacs-agent-log--earlier-line 'transcript)))))
            (dolist (event events)
              (romacs-agent-log-draw session event))
            (romacs-agent-log--close-stream)
            (setq ready t)
            events))
      (unless ready (romacs-agent-log--close-transcript)))))

(defun romacs-agent-log--draw-segment-plan (session plan)
  "Draw SESSION's segment PLAN in order, returning non-nil when anything drew."
  (let ((split (romacs-agent-log--split-plan plan)))
    (if (null split)
        (progn
          (dolist (seg plan) (romacs-agent-log--draw-missing-segment seg))
          (and plan t))
      (pcase-let* ((`(,before ,last-run ,after) split)
                   (harness (plist-get last-run :harness))
                   (opened (condition-case nil (romacs-agent-history-open-run last-run) (error nil))))
        (when (and opened (or (car opened) (cdr opened)))
          (let ((inline-before (and before (null (cdr opened))
                                    (cl-every (lambda (r) (not (romacs-agent-log--renderable-run-p r))) before))))
            (when inline-before
              (dolist (seg before) (romacs-agent-log--draw-missing-segment seg)))
            (let ((events (romacs-agent-log--draw-opened-logs session harness opened
                                                              (and before (not inline-before)))))
              (when (and before (not inline-before))
                (setq romacs-agent-log--earlier-segments before))
              (dolist (seg after) (romacs-agent-log--draw-missing-segment seg))
              (or events t))))))))

(defun romacs-agent-log--same-path-p (a b)
  "Whether paths A and B refer to the same file."
  (and (stringp a) (stringp b)
       (or (equal (expand-file-name a) (expand-file-name b))
           (and (file-exists-p a) (file-exists-p b)
                (equal (file-truename a) (file-truename b))))))

(defun romacs-agent-log--active-missing-p (entry log-path active-id)
  "Whether missing segment ENTRY names the live ring's active segment."
  (and (eq (plist-get entry :kind) 'missing)
       (let ((id (plist-get entry :id)))
         (or (and active-id (equal id active-id))
             (and (stringp log-path) id (string-suffix-p id (file-name-base log-path)))))))

(defun romacs-agent-log--bound-paths (paths log-path log-end)
  "Bound only the entry matching LOG-PATH in PATHS to byte offset LOG-END."
  (let ((out nil))
    (dolist (p paths)
      (if (romacs-agent-log--same-path-p p log-path)
          (when (> log-end 0) (push (cons p log-end) out))
        (push p out)))
    (nreverse out)))

(defun romacs-agent-log--bound-plan (plan log-path log-end &optional active-id)
  "Bound only LOG-PATH in segment PLAN to byte offset LOG-END.
Earlier segments stay whole.  When LOG-PATH is missing from disk, drops a
trailing missing placeholder for the active live ring segment."
  (when plan
    (let ((out nil) (tail (car (last plan))))
      (dolist (seg plan)
        (cond
         ((and (eq (plist-get seg :kind) 'paged) (integerp log-end) (stringp log-path))
          (when-let* ((paths (romacs-agent-log--bound-paths (plist-get seg :paths) log-path log-end)))
            (push (plist-put (copy-sequence seg) :paths paths) out)))
         ((and (eq seg tail) (romacs-agent-log--active-missing-p seg log-path active-id)))
         (t (push seg out))))
      (nreverse out))))

(defun romacs-agent-log--replay-ring (session records &optional keep-stream)
  "Replay ring RECORDS into the current chat for SESSION; one that is an
event (a `large' record's) is drawn as it is.
When KEEP-STREAM is non-nil, leave any open streaming block unclosed."
  (let ((scratch (romacs-agent-replay-copy session nil))
        (buffer (current-buffer)))
    (romacs-agent--clear-message scratch)
    (let ((romacs-agent-event-functions
           (list (lambda (_ event)
                   (with-current-buffer buffer
                     (let ((romacs-agent-log--replaying scratch))
                       (romacs-agent-log-draw session event))
                     (when-let* ((seq (plist-get event :seq)))
                       (setq romacs-agent-log--seq (max romacs-agent-log--seq seq))))))))
      (dolist (record records)
        (if (hash-table-p record)
            (romacs-agent-replay-record scratch record)
          (romacs-agent-log--close-stream)
          (romacs-agent-log-draw session record))))
    (unless keep-stream (romacs-agent-log--close-stream))))

(defun romacs-agent-log--pos-anchor (pos)
  "Encode buffer position POS as an anchor surviving a transcript refill."
  (cond ((>= pos romacs-agent-log--input)
         (cons 'composer (- pos romacs-agent-log--input)))
        ((get-text-property pos 'romacs-agent-log-at)
         (cons 'at (get-text-property pos 'romacs-agent-log-at)))
        (t (cons 'line (line-number-at-pos pos)))))

(defun romacs-agent-log--resolve-anchor (anchor)
  "Resolve ANCHOR from `romacs-agent-log--pos-anchor' in the refilled chat."
  (pcase anchor
    (`(composer . ,off) (min (point-max) (+ romacs-agent-log--input (max 0 off))))
    (`(at . ,coord) (or (romacs-agent-log--find-at coord) (point-min)))
    (`(line . ,n)
     (save-excursion (goto-char (point-min)) (forward-line (max 0 (1- n))) (point)))
    (_ (point-max))))

(defun romacs-agent-log--save-windows ()
  "Capture point and each live window's scroll/point anchor before a refill."
  (cons (romacs-agent-log--pos-anchor (point))
        (mapcar (lambda (win)
                  (let* ((ws (window-start win))
                         (we (window-end win t))
                         (at-bottom (or (>= ws romacs-agent-log--end) (>= we romacs-agent-log--end))))
                    (list win (if at-bottom 'bottom (romacs-agent-log--pos-anchor ws))
                          (romacs-agent-log--pos-anchor (window-point win)))))
                (get-buffer-window-list (current-buffer) nil t))))

(defun romacs-agent-log--restore-windows (saved)
  "Restore point and window scroll/point positions from SAVED after a refill."
  (goto-char (romacs-agent-log--resolve-anchor (car saved)))
  (pcase-dolist (`(,win ,ws-anchor ,pt-anchor) (cdr saved))
    (when (and (window-live-p win) (eq (window-buffer win) (current-buffer)))
      (let ((pt (romacs-agent-log--resolve-anchor pt-anchor)))
        (if (eq ws-anchor 'bottom)
            (with-selected-window win
              (goto-char (point-max))
              (recenter -1)
              (goto-char pt))
          (set-window-start win (romacs-agent-log--resolve-anchor ws-anchor) t)
          (set-window-point win pt))))))

(defun romacs-agent-log--fill-ring (session snap &optional depth)
  "Fill the current chat for live ring SESSION from one atomic SNAP.
Reads `logPath' strictly up to SNAP's exact `logEnd' (earlier segments
whole), then replays SNAP's ring records with no overlap.  If the primary
attachment advanced past SNAP's seq during the fill, refreshes up to twice."
  (let* ((meta (plist-get snap :meta))
         (records (plist-get snap :records))
         (state (gethash "state" meta))
         (seq (or (gethash "seq" meta) 0))
         (log-path (romacs-agent--value (gethash "logPath" meta)))
         (log-end (romacs-agent--value (gethash "logEnd" meta)))
         (running (member state '("running" "ask")))
         (plan (progn (require 'romacs-agent-history)
                      (romacs-agent-log--bound-plan
                       (romacs-agent-history-segment-plan session t)
                       log-path log-end (romacs-agent-harness-session session)))))
    (when plan
      (romacs-agent-log--draw-segment-plan session plan))
    (when records
      (romacs-agent-log--replay-ring session records running))
    (setq romacs-agent-log--seq (max romacs-agent-log--seq seq))
    (if (and (< (or depth 0) 2)
             (> (romacs-agent-seq session) romacs-agent-log--seq))
        (when-let* ((fresh (romacs-agent--fetch-ring session)))
          (romacs-agent-log--clear)
          (romacs-agent-log--fill-ring session fresh (1+ (or depth 0))))
      (romacs-agent-log--sync-asks session))))

(defun romacs-agent-log--refill-ring (session)
  "Re-fill the current chat for live ring SESSION from one atomic host snapshot.
Preserves the composer draft and each window's scroll position and point."
  (when-let* ((snap (romacs-agent--fetch-ring session)))
    (let ((saved (romacs-agent-log--save-windows)))
      (romacs-agent-log--clear)
      (romacs-agent-log--fill-ring session snap)
      (romacs-agent-log--separator t)
      (romacs-agent-log--activity-refresh)
      (romacs-agent-log--restore-windows saved)
      (romacs-agent-log--header-show))))

(defun romacs-agent-log--fill-journal (session)
  "Fill the current chat tail-first from SESSION's `journal.jsonl' via Rust.
Returns non-nil when `journal.jsonl' existed and was paged: not when an
imported session's holds no turn past SQLite's records
\(`romacs-agent-events-journal-page')."
  (when-let* ((dir (romacs-agent-dir session))
              (journal (expand-file-name "journal.jsonl" dir))
              ((and (file-exists-p journal) (not (file-directory-p journal))))
              (handle (condition-case nil (romacs--harness-log-open (list journal) 'journal) (error nil))))
    (let ((keep nil))
      (unwind-protect
          (let* ((page (apply #'romacs--harness-log-fill handle 'up romacs-agent-log--journal-budget))
                 (journal (romacs-agent-events-journal-page session (plist-get page :items) (plist-get page :hole)))
                 (sqlite-end (car journal))
                 (more (and (plist-get page :hole) (not sqlite-end)))
                 (items (if journal (cdr journal) (plist-get page :items))))
            ;; An imported session's journal with no turn past SQLite's:
            ;; SQLite's last turns are read, then its journal past them.
            (unless (and (car journal) (not (romacs-agent-events-journal-turn-p items)))
              (cond
               (more
                (setq keep t)
                (let ((inhibit-quit t)) (romacs-agent-log--keep-transcript handle 'journal))
                (setq romacs-agent-log--from 'transcript))
               (sqlite-end
                (setq romacs-agent-log--from sqlite-end)))
              (when romacs-agent-log--from
                (romacs-agent-log--writing
                  (save-excursion
                    (goto-char (point-min))
                    (insert (romacs-agent-log--earlier-line romacs-agent-log--from)))))
              (when (and (not more) (not sqlite-end) (romacs-agent-imported session))
                (romacs-agent-log-draw-imported session (romacs-agent-imported session)))
              (when items
                (romacs-agent-log--replay-ring
                 session (romacs-agent-events-journal-records items)
                 (memq (romacs-agent-state session) '(running waiting-approval))))
              (romacs-agent-log--sync-asks session)
              t))
        (unless keep (romacs-agent-history-close handle))))))

(defun romacs-agent-log--fill-unavailable (session)
  "Draw SESSION's missing-history note when its driver declares one."
  (when-let* (((not (romacs-agent-events-p session)))
              ((not (and (romacs-agent-dir session)
                         (file-exists-p (expand-file-name "journal.jsonl" (romacs-agent-dir session))))))
              (note (romacs-agent-history-unavailable-note session)))
    (romacs-agent-log--note '(:journal t) note)
    (romacs-agent-log--sync-asks session)
    t))

(cl-defmethod romacs-agent-log-source-fill ((_source romacs-agent-log-local-source) session)
  "Draw SESSION's last turns: from harness logs plus host ring for a live
ring host, from harness logs for a stored paged session, from `journal.jsonl'
via the Rust tail pager, else from legacy records."
  (let* ((live (romacs-agent--live-host-p session))
         (snap (and live (romacs-agent--ring-host-p session) (romacs-agent--fetch-ring session)))
         (plan (unless live
                 (require 'romacs-agent-history)
                 (romacs-agent-history-segment-plan session))))
    (cond
     (snap (romacs-agent-log--fill-ring session snap))
     ((and plan (romacs-agent-log--draw-segment-plan session plan))
      (romacs-agent-log--sync-asks session))
     ((romacs-agent-log--fill-journal session))
     ((and (not live) (romacs-agent-log--fill-unavailable session)))
     (t
      (let* ((from (romacs-agent-tail-start session romacs-agent-log-turns romacs-agent-log-records)))
        (setq romacs-agent-log--from from)
        (when from
          (romacs-agent-log--writing
            (save-excursion
              (goto-char (point-min))
              (insert (romacs-agent-log--earlier-line from)))))
        ;; From its start: an imported session's harness transcript first.
        (when-let* (((null from)) (imported (romacs-agent-imported session)))
          (romacs-agent-log-draw-imported session imported))
        (romacs-agent-log--replay session from nil)
        (romacs-agent-log--sync-asks session))))))

(defun romacs-agent-log--sync-asks (session)
  "What SESSION waits on now is what its chat shows waiting, whatever its
records drew: a block no longer waited on settled, one waited on drawn."
  (let ((approvals (romacs-agent-log-source-approvals romacs-agent-log--source session)))
    (dolist (id (mapcar #'romacs-agent-log-ask-id romacs-agent-log--asks))
      (unless (gethash id approvals)
        (romacs-agent-log--settle-ask id)
        ;; Said where it ended: what streams since goes on unbroken.
        (when-let* ((ended (romacs-agent-log--drop-ended id)))
          (romacs-agent-log--writing
            (save-excursion (goto-char (cdr ended)) (insert (romacs-agent-log--sealed (car ended))))))))
    (maphash (lambda (id request)
               (unless (romacs-agent-log--ask-of id)
                 (romacs-agent-log--ask-block (romacs-agent-log-source-request-event romacs-agent-log--source session id request))))
             approvals)))

(defun romacs-agent-log-earlier ()
  "Show the turns before those this chat shows, above them."
  (interactive nil romacs-agent-log-mode)
  (romacs-agent-log-source-earlier romacs-agent-log--source romacs-agent-log--session))

(cl-defmethod romacs-agent-log-source-earlier ((_source romacs-agent-log-local-source) session)
  "Draw SESSION's turns before those the chat shows from its records, or
from the harness transcript above them."
  (let ((end romacs-agent-log--from))
    (cond ((null end) (user-error "This chat shows the session from its start"))
          ((eq end 'transcript) (romacs-agent-log--transcript-earlier session))
          (t (romacs-agent-log--records-earlier session end)))))

(defun romacs-agent-log--records-earlier (session end)
  "Draw SESSION's turns from its records before END above what the chat
shows; reaching their start, an imported session's harness transcript
above them, as a fill from the start draws it."
  (let* ((from (romacs-agent-tail-start session romacs-agent-log-turns romacs-agent-log-records end))
         (imported (and (null from) (romacs-agent-imported session)))
         (read (and imported (romacs-agent-log--read-imported session imported))))
    (romacs-agent-log--draw-above session (if (cdr read) 'transcript from)
                                  (lambda ()
                                    (when read (funcall (car read)))
                                    (romacs-agent-log--replay session from end)))))

(defvar romacs-agent-log-page-init-function nil
  "Function initializing the scratch buffer for `romacs-agent-log--draw-above'.
Set to `romacs-agent-log-mode' when `romacs-agent-log' is loaded.")

(defun romacs-agent-log--draw-above (session from draw)
  "Put above what the current chat shows the turns DRAW draws of SESSION,
called in a chat of its own: the live end is untouched.  They begin at
FROM, nil at the session's start."
  (let* ((width (romacs-agent-log-tables--width))
         (text-map romacs-agent-log--text-map)
         (text (with-temp-buffer
                 (if romacs-agent-log-page-init-function
                     (funcall romacs-agent-log-page-init-function)
                   (setq-local romacs-agent-log--thinking-display romacs-agent-log-thinking-display
                               romacs-agent-log--thinking-applied nil))
                 (setq-local romacs-agent-log-tables--target width
                             romacs-agent-log--text-map text-map
                             romacs-agent-log--session session
                             romacs-agent-log--end (point-max-marker)
                             romacs-agent-log--input (point-max-marker))
                 (set-marker-insertion-type romacs-agent-log--end t)
                 (funcall draw)
                 (romacs-agent-log--close-stream)
                 ;; No approval here offers its keys: one settled later
                 ;; is settled, and one still waited on has its block at
                 ;; the chat's end (`romacs-agent-log--sync-asks').
                 (dolist (id (mapcar #'romacs-agent-log-ask-id romacs-agent-log--asks)) (romacs-agent-log--settle-ask id))
                 (buffer-substring (point-min) romacs-agent-log--end))))
    (save-restriction
      (narrow-to-region (point-min) (point-max))
      (romacs-agent-log--writing
        (save-excursion
          (goto-char (point-min))
          (let ((line-end (line-beginning-position 2)))
            (when (get-text-property (point) 'romacs-agent-log-earlier) (delete-region (point) line-end)))
          (insert (if from (romacs-agent-log--earlier-line from) "") text)
          ;; A rollback either side of the new page's start reaches over it.
          (romacs-agent-log-turns--dim-above (point))))))
  (setq romacs-agent-log--from from))

(provide 'romacs-agent-log-source)
;;; romacs-agent-log-source.el ends here
