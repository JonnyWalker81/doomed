;;; romacs-agent-service-history.el --- Agent service history serving  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Serves `agents/session.history' for every session storage backend:
;; legacy SQLite-imported sessions (`romacs-agent-events-p'), plain
;; `journal.jsonl' sessions, and live ring / native harness transcript
;; sessions (`romacs-agent-history-segment-plan').  All service-level
;; callbacks (`:unit-budget', `:live-peer-p', `:epoch', `:adapter',
;; `:bounded', `:token') are passed in via an OPS plist so this module
;; stays a clean lower layer of `romacs-agent-service'.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-agent)
(require 'romacs-agent-rpc)
(require 'romacs-agent-events)
(require 'romacs-agent-history)
(require 'romacs-agent-kept)
(require 'romacs-agent-store)

(declare-function romacs-agent-events--past "romacs-agent-events" (journal end))
(declare-function romacs-agent-events--line-at "romacs-agent-events" (journal size from))
(declare-function romacs-agent-events--first-seq "romacs-agent-events" (journal))
(declare-function romacs-agent--fetch-ring "romacs-agent-journal" (session))
(declare-function romacs-agent--live-host-p "romacs-agent-relay" (session))
(declare-function romacs-agent--ring-host-p "romacs-agent-journal" (session))
(declare-function romacs-agent-history--get "romacs-agent-history" (harness key))
(declare-function romacs--harness-log-open "crates/romacs-vm/src/prims/agent_log.rs" (logs &optional harness))
(declare-function romacs--harness-log-fill "crates/romacs-vm/src/prims/agent_log.rs" (handle direction lines bytes scan))

(defconst romacs-agent-service--catch-up 4000
  "The most records a history read after a place spans: further behind,
it is `reset'.")

(defconst romacs-agent-service--records 20000
  "The most records a read from the end spans before UPTO, and how many
when its client asks for no fewer: a turn starting further back is read
from within it.")

(defconst romacs-agent-service--history-bytes (* 8 1024 1024)
  "The most bytes of units one history reply collects: past them, it stops
where it is, its cursor saying so.")

(defconst romacs-agent-service--replay-batch 200
  "The records a history replay folds between the editor's other work.")

(defconst romacs-agent-service--transcript-zero (ash 1 40)
  "Offset mapping non-negative transcript byte positions into negative seqs.")

(defconst romacs-agent-service--transcript-empty-cap 4
  "Maximum consecutive empty transcript pages skipped while reading earlier.")

;;; Reply and paging

(defun romacs-agent-service-history--reply (rpc ops session upto epoch units reset from)
  "Format a history reply of UNITS through UPTO under EPOCH via OPS.
FROM is the seq records begin at, or nil when at the session's start."
  (romacs-agent-service-history--units-page
   rpc
   (list :ops ops :from from
         :cursor (romacs-agent-rpc-object
                  "seq" upto "epoch" epoch
                  "adapter" (funcall (plist-get ops :adapter) (romacs-agent-harness session)))
         :reset reset
         :units (and (not reset)
                     (delq nil (mapcar (lambda (unit)
                                         (unless (equal (cdr unit) [])
                                           (let ((object (romacs-agent-rpc-object "seq" (car unit))))
                                             (if (eq (cdr unit) 'oversize)
                                                 (progn (puthash "events" [] object) (puthash "oversize" t object))
                                               (puthash "events" (cdr unit) object))
                                             object)))
                                       units))))))

(defun romacs-agent-service-history--units-page (rpc state)
  "Page STATE (:ops :from :cursor :reset :units) into one bounded reply."
  (let* ((ops (plist-get state :ops))
         (budget (plist-get ops :unit-budget))
         (units (plist-get state :units))
         (taken nil)
         (first t))
    (while (and units (let ((bytes (string-bytes (json-serialize (car units)))))
                        (when (or first (<= bytes budget)) (setq budget (- budget bytes) first nil) t)))
      (push (pop units) taken))
    (romacs-agent-rpc-object
     "cursor" (plist-get state :cursor) "reset" (if (plist-get state :reset) t :false)
     "from" (or (plist-get state :from) :null)
     "units" (vconcat (nreverse taken))
     "more" (if units
                (funcall (plist-get ops :token) rpc
                         (list :page #'romacs-agent-service-history--units-page
                               :ops ops :from (plist-get state :from)
                               :cursor (plist-get state :cursor) :units units))
              :null))))

;;; Async record replay (SQLite and plain journal.jsonl)

(defun romacs-agent-service-history--turn-start (session end)
  "Seq of the prompt starting the turn in SESSION before seq END, or nil."
  (when-let* ((prompt (romacs-agent--journal-last
                       session '("\"romacsRequest\"")
                       (lambda (record) (and (< (gethash "seq" record 0) end) (romacs-agent--record-request record))))))
    (gethash "seq" prompt)))

(defun romacs-agent-service-history--fold-line (scratch line from upto)
  "Fold JSON LINE into SCRATCH when its seq is in [FROM, UPTO]; return seq."
  (when-let* ((record (ignore-errors (json-parse-string line :object-type 'hash-table
                                                        :null-object :null :false-object :false)))
              (seq (gethash "seq" record 0)))
    (when (<= from seq upto) (romacs-agent-replay-record scratch record))
    seq))

(defun romacs-agent-service-history--replay-batch (state)
  "Fold one batch of records into replay STATE plist."
  (let* ((scratch (plist-get state :scratch))
         (pager (plist-get state :pager))
         (bounded-fn (plist-get (plist-get state :ops) :bounded))
         (from (plist-get state :from))
         (upto (plist-get state :upto))
         (after (plist-get state :after))
         (unit nil)
         (romacs-agent-event-functions
          (list (lambda (copy event)
                  (when-let* ((seq (plist-get event :seq)))
                    (when (> seq after) (push event unit))
                    (when (and (plist-get event :last) unit)
                      (let ((sent (funcall bounded-fn (nreverse unit) copy)))
                        (unless (equal sent [])
                          (let ((bytes (+ (plist-get state :bytes)
                                          (if (vectorp sent) (string-bytes (json-serialize sent)) 0))))
                            (plist-put state :bytes bytes)
                            (plist-put state :units (cons (cons seq sent) (plist-get state :units)))
                            (when (>= bytes romacs-agent-service--history-bytes)
                              (plist-put state :done t)
                              (plist-put state :stopped seq)))))
                      (setq unit nil)))))))
    (dotimes (_ romacs-agent-service--replay-batch)
      (when (and (null (plist-get state :lines)) (plist-get state :place) (not (plist-get state :done)))
        (pcase (funcall (car pager) (plist-get state :place))
          (`(,read . ,next) (plist-put state :lines read) (plist-put state :place next))
          (_ (plist-put state :place nil))))
      (when-let* (((not (plist-get state :done)))
                  (lines (plist-get state :lines))
                  (line (car lines)))
        (plist-put state :lines (cdr lines))
        (when-let* ((seq (romacs-agent-service-history--fold-line scratch line from upto)))
          (if (> seq upto)
              (progn (plist-put state :done t) (plist-put state :stopped upto))
            (plist-put state :folded (max (plist-get state :folded) seq))))))))

(defun romacs-agent-service-history--replay-with (rpc ops session pager start-place from upto after then fail)
  "Replay SESSION's records from PAGER at START-PLACE with FROM <= seq <= UPTO.
Call THEN with (UNITS STOPPED) for records past AFTER, or FAIL with WHY."
  (let* ((live-peer-p (plist-get ops :live-peer-p))
         (state (list :ops ops :scratch (romacs-agent-replay-copy session from)
                      :pager pager :place start-place :from from :upto upto :after after
                      :lines nil :done nil :units nil :bytes 0 :stopped nil :folded after))
         (step nil))
    (setq step
          (lambda ()
            (let ((scheduled nil))
              (unwind-protect
                  (condition-case err
                      (cond
                       ((eq (car pager) #'ignore) (plist-put state :done "The agents' store could not be read"))
                       ((not (funcall live-peer-p rpc)) (plist-put state :done 'gone))
                       (t
                        (romacs-agent-service-history--replay-batch state)
                        (if (and (not (plist-get state :done))
                                 (or (plist-get state :lines) (plist-get state :place)))
                            (progn (run-at-time 0 nil step) (setq scheduled t))
                          (unless (plist-get state :done) (plist-put state :done 'whole)))))
                    (error (plist-put state :done (error-message-string err))))
                (unless scheduled (funcall (cdr pager))))
              (let ((done (plist-get state :done)))
                (cond ((memq done '(whole t))
                       (funcall then (nreverse (plist-get state :units))
                                (or (plist-get state :stopped) (max (plist-get state :folded) after))))
                      ((stringp done) (funcall fail done)))))))
    (funcall step)))

(defun romacs-agent-service-history--replay-respond (rpc ops session pager start-place from upto after epoch report-from)
  "Return an async responder replaying PAGER from START-PLACE into a reply."
  (let ((epoch-fn (plist-get ops :epoch)))
    (lambda (respond)
      (romacs-agent-service-history--replay-with
       rpc ops session pager start-place from upto (or after (1- from))
       (lambda (units stopped)
         (funcall respond
                  (condition-case err
                      (romacs-agent-service-history--reply
                       rpc ops session stopped epoch units
                       (not (equal (funcall epoch-fn session) epoch))
                       report-from)
                    (error (list 'error -32603 "internal" (error-message-string err))))))
       (lambda (why) (funcall respond (list 'error -32603 "internal" why)))))))

;;; SQLite and plain journal backends

(defun romacs-agent-service-history--sqlite (rpc ops session upto after turns records epoch)
  "Serve history for SQLite-imported SESSION."
  (let ((from (cond ((not after)
                     (or (romacs-agent-tail-start session turns records
                                                  (and (< (1+ upto) (romacs-agent--journal-end session)) (1+ upto)))
                         0))
                    ((<= (- upto after) romacs-agent-service--catch-up)
                     (or (romacs-agent-service-history--turn-start session (+ after 2)) 0)))))
    (if (null from)
        (romacs-agent-service-history--reply rpc ops session upto epoch nil t nil)
      (romacs-agent-service-history--replay-respond
       rpc ops session (romacs-agent-events-pager session from)
       (cons (1- from) most-positive-fixnum) from upto after epoch
       (and (not after) (> from 0) from)))))

(defun romacs-agent-service-history--journal-range (session journal size upto after turns records)
  "Compute replay bounds for plain JOURNAL (SIZE bytes).
Returns `reset', `empty', or (FROM-SEQ START-BYTE REPORT-FROM)."
  (cond
   ((and after (> (- upto after) romacs-agent-service--catch-up)) 'reset)
   (after
    (let* ((from (or (romacs-agent-service-history--turn-start session (+ after 2)) 0))
           (start (or (car (romacs-agent-events--past journal from)) 0)))
      (list from start nil)))
   (t
    (let* ((first-seq (or (romacs-agent-events--first-seq journal) 1))
           (stop (or (car (romacs-agent-events--past journal (1+ upto))) size)))
      (if (<= stop 0)
          'empty
        (let* ((cut (car (romacs-agent--journal-file-tail session turns stop 0)))
               (from-seq (or (and cut (cdr (romacs-agent-events--line-at journal size cut))) first-seq))
               (capped (> (- (1+ upto) from-seq) records))
               (eff-seq (if capped (max first-seq (- (1+ upto) records)) from-seq))
               (start (if capped (or (car (romacs-agent-events--past journal eff-seq)) 0) (or cut 0))))
          (list eff-seq start (and (> eff-seq first-seq) eff-seq))))))))

(defun romacs-agent-service-history--journal (rpc ops session journal upto after turns records epoch)
  "Serve history for SESSION from its plain JOURNAL file."
  (let ((size (file-attribute-size (file-attributes journal))))
    (if (or (null size) (<= size 0))
        (romacs-agent-service-history--reply rpc ops session upto epoch nil nil nil)
      (pcase (romacs-agent-service-history--journal-range session journal size upto after turns records)
        ('reset (romacs-agent-service-history--reply rpc ops session upto epoch nil t nil))
        ('empty (romacs-agent-service-history--reply rpc ops session upto epoch nil nil nil))
        (`(,from-seq ,start-byte ,report-from)
         (let ((pager (cons (lambda (offset) (romacs-agent--journal-lines journal offset size)) #'ignore)))
           (romacs-agent-service-history--replay-respond
            rpc ops session pager start-byte from-seq upto after epoch report-from)))))))

;;; Ring host and native harness transcript backend

(defun romacs-agent-service-history--same-path-p (a b)
  "Whether paths A and B refer to the same file."
  (and (stringp a) (stringp b)
       (or (equal (expand-file-name a) (expand-file-name b))
           (and (file-exists-p a) (file-exists-p b)
                (equal (file-truename a) (file-truename b))))))

(defun romacs-agent-service-history--bound-paths (paths log-path log-end)
  "Bound only the entry matching LOG-PATH in PATHS to byte offset LOG-END."
  (cl-loop for p in paths
           if (romacs-agent-service-history--same-path-p p log-path)
           when (> log-end 0) collect (cons p log-end)
           else collect p))

(defun romacs-agent-service-history--bound-plan (plan log-path log-end)
  "Bound only LOG-PATH in segment PLAN to byte offset LOG-END."
  (when plan
    (cl-loop for seg in plan
             if (and (eq (plist-get seg :kind) 'paged) (integerp log-end) (stringp log-path))
             for paths = (romacs-agent-service-history--bound-paths (plist-get seg :paths) log-path log-end)
             when paths collect (plist-put (copy-sequence seg) :paths paths)
             else collect seg)))

(defun romacs-agent-service-history--indexed-runs (plan)
  "Annotate `paged' segments of PLAN with cumulative virtual byte ranges."
  (let ((offset 0) (runs nil))
    (dolist (seg plan)
      (when (eq (plist-get seg :kind) 'paged)
        (let ((files nil) (start offset))
          (dolist (entry (plist-get seg :paths))
            (let* ((path (if (consp entry) (car entry) entry))
                   (bound (and (consp entry) (cdr entry)))
                   (len (and (stringp path) (file-readable-p path)
                             (or bound (file-attribute-size (file-attributes path))))))
              (when (and (integerp len) (> len 0))
                (push (cons path len) files)
                (setq offset (+ offset len)))))
          (when files
            (push (list :harness (plist-get seg :harness) :start start :end offset :files (nreverse files))
                  runs)))))
    (nreverse runs)))

(defun romacs-agent-service-history--slice-run (runs end-byte)
  "Pick the last run in RUNS starting before END-BYTE (nil: full end).
Returns (:harness H :start S :files ((PATH . LEN) ...)) or nil."
  (let* ((limit (or end-byte (and runs (plist-get (car (last runs)) :end))))
         (target (and limit (> limit 0)
                      (cl-find-if (lambda (r) (< (plist-get r :start) limit)) (reverse runs)))))
    (when target
      (let ((rem (- limit (plist-get target :start))) (sliced nil))
        (dolist (file (plist-get target :files))
          (when (> rem 0)
            (let ((take (min rem (cdr file))))
              (push (cons (car file) take) sliced)
              (setq rem (- rem take)))))
        (when sliced
          (list :harness (plist-get target :harness)
                :start (plist-get target :start)
                :files (nreverse sliced)))))))

(defun romacs-agent-service-history--item-offset (files item)
  "Virtual byte offset within a run for Rust log ITEM `(KIND SEG OFF ...)'."
  (let ((seg (nth 1 item)) (off (nth 2 item)) (sum 0) (idx 0))
    (dolist (file files)
      (when (< idx seg) (setq sum (+ sum (cdr file))))
      (setq idx (1+ idx)))
    (+ sum off)))

(defun romacs-agent-service-history--pack-events (ops session events base-seq max-seq)
  "Encode transcript EVENTS as bounded `(SEQ . SENT)' units from BASE-SEQ."
  (let ((bounded-fn (plist-get ops :bounded)) (units nil) (idx 0) (bytes 0) (stop nil))
    (dolist (event events)
      (unless stop
        (let ((sent (funcall bounded-fn (list event) session)))
          (unless (equal sent [])
            (let* ((seq (min max-seq (+ base-seq idx)))
                   (add (if (vectorp sent) (string-bytes (json-serialize sent)) 0)))
              (setq bytes (+ bytes add) idx (1+ idx))
              (push (cons seq sent) units)
              (when (>= bytes romacs-agent-service--history-bytes) (setq stop t)))))))
    (nreverse units)))

(defun romacs-agent-service-history--read-run-page (ops session slice below max-seq)
  "Read one tail page from SLICE for SESSION, returning (:units :from :next-end)."
  (let* ((harness (plist-get slice :harness))
         (files (plist-get slice :files))
         (run-start (plist-get slice :start))
         (handle (condition-case nil (romacs--harness-log-open files harness) (error nil))))
    (if (not handle)
        (list :units nil :from nil :next-end nil)
      (unwind-protect
          (let* ((page (apply #'romacs--harness-log-fill handle 'up romacs-agent-history-page))
                 (items (plist-get page :items))
                 (hole (plist-get page :hole))
                 (first-pos (if items (+ run-start (romacs-agent-service-history--item-offset files (car items))) run-start))
                 (raw (funcall (romacs-agent-history--get harness :page-events) items hole below))
                 (events (romacs-agent-history-enrich-page raw (romacs-agent-history-romacs-index session)))
                 (next-end (cond ((and hole (> first-pos 0)) first-pos)
                                 ((> run-start 0) run-start)))
                 (from-seq (and next-end (- next-end romacs-agent-service--transcript-zero)))
                 (base-seq (or from-seq (- first-pos romacs-agent-service--transcript-zero)))
                 (units (romacs-agent-service-history--pack-events ops session events base-seq max-seq)))
            (list :units units :from from-seq :next-end next-end))
        (romacs-agent-history-close handle)))))

(defun romacs-agent-service-history--read-transcript (ops session runs end-byte below max-seq)
  "Read a non-empty transcript page from RUNS ending at END-BYTE."
  (let ((cursor end-byte) (tries 0) (result (list :units nil :from nil :next-end nil)))
    (while (< tries romacs-agent-service--transcript-empty-cap)
      (setq tries (1+ tries))
      (let ((slice (romacs-agent-service-history--slice-run runs cursor)))
        (if (not slice)
            (setq tries romacs-agent-service--transcript-empty-cap)
          (setq result (romacs-agent-service-history--read-run-page ops session slice below max-seq))
          (if (or (plist-get result :units) (null (plist-get result :next-end))
                  (and cursor (>= (plist-get result :next-end) cursor)))
              (setq tries romacs-agent-service--transcript-empty-cap)
            (setq cursor (plist-get result :next-end))))))
    result))

(defun romacs-agent-service-history--ring-units (ops session records after upto)
  "Replay ring RECORDS for SESSION, collecting `(SEQ . SENT)' past AFTER.
Stops at UPTO or `romacs-agent-service--history-bytes'."
  (let* ((bounded-fn (plist-get ops :bounded))
         (scratch (romacs-agent-replay-copy session nil))
         (units nil) (unit nil) (bytes 0) (done nil)
         (romacs-agent-event-functions
          (list (lambda (copy event)
                  (when-let* (((not done)) (seq (plist-get event :seq)))
                    (when (and (> seq after) (<= seq upto)) (push event unit))
                    (when (and (plist-get event :last) unit)
                      (let ((sent (funcall bounded-fn (nreverse unit) copy)))
                        (unless (equal sent [])
                          (setq bytes (+ bytes (if (vectorp sent) (string-bytes (json-serialize sent)) 0)))
                          (push (cons seq sent) units)
                          (when (>= bytes romacs-agent-service--history-bytes) (setq done t))))
                      (setq unit nil)))))))
    (dolist (record records)
      (when (and (not done) (hash-table-p record))
        (let ((seq (gethash "seq" record 0)))
          (when (<= seq upto) (romacs-agent-replay-record scratch record)))))
    (nreverse units)))

(defun romacs-agent-service-history--ring-first-seq (records)
  "Smallest integer seq in ring RECORDS, or nil."
  (cl-loop for record in records
           when (hash-table-p record)
           for seq = (gethash "seq" record)
           when (integerp seq) minimize seq))

(defun romacs-agent-service-history--transcript (rpc ops session upto after epoch)
  "Serve history for ring-host or native-transcript SESSION."
  (let* ((epoch-fn (plist-get ops :epoch))
         (live (and (romacs-agent--live-host-p session) (romacs-agent--ring-host-p session)))
         (snap (and live (romacs-agent--fetch-ring session)))
         (records (plist-get snap :records)))
    (if after
        (let ((first (romacs-agent-service-history--ring-first-seq records)))
          (cond
           ((>= after upto)
            (romacs-agent-service-history--reply rpc ops session upto epoch nil nil nil))
           ((and first (<= first (1+ after)))
            (let ((units (romacs-agent-service-history--ring-units ops session records after upto)))
              (romacs-agent-service-history--reply
               rpc ops session upto epoch units
               (not (equal (funcall epoch-fn session) epoch)) nil)))
           (t (romacs-agent-service-history--reply rpc ops session upto epoch nil t nil))))
      (let* ((meta (plist-get snap :meta))
             (plan (if snap
                       (romacs-agent-service-history--bound-plan
                        (romacs-agent-history-segment-plan session t)
                        (romacs-agent--value (gethash "logPath" meta))
                        (romacs-agent--value (gethash "logEnd" meta)))
                     (romacs-agent-history-segment-plan session)))
             (runs (romacs-agent-service-history--indexed-runs plan))
             (earlier (< upto 0))
             (end-byte (and earlier (+ upto romacs-agent-service--transcript-zero 1)))
             (max-seq (if earlier upto -1))
             (page (if runs (romacs-agent-service-history--read-transcript ops session runs end-byte earlier max-seq)
                     (list :units nil :from nil)))
             (ring (and (not earlier) records
                        (romacs-agent-service-history--ring-units ops session records -1 upto)))
             (units (append (plist-get page :units) ring)))
        (romacs-agent-service-history--reply
         rpc ops session upto epoch units
         (not (equal (funcall epoch-fn session) epoch))
         (plist-get page :from))))))

;;; Public entry point

(defun romacs-agent-service-history-read (rpc ops session upto after turns records)
  "Serve SESSION's history for RPC through OPS.
Returns either a JSON-RPC reply hash-table or an async responder function."
  (let* ((epoch (funcall (plist-get ops :epoch) session))
         (dir (romacs-agent-dir session))
         (journal (and dir (expand-file-name "journal.jsonl" dir))))
    (cond
     ((romacs-agent-events-p session)
      (romacs-agent-service-history--sqlite rpc ops session upto after turns records epoch))
     ((and (romacs-agent--live-host-p session) (romacs-agent--ring-host-p session))
      (romacs-agent-service-history--transcript rpc ops session upto after epoch))
     ((and journal (file-readable-p journal) (not (file-directory-p journal)))
      (romacs-agent-service-history--journal rpc ops session journal upto after turns records epoch))
     (t
      (romacs-agent-service-history--transcript rpc ops session upto after epoch)))))

(provide 'romacs-agent-service-history)
;;; romacs-agent-service-history.el ends here
