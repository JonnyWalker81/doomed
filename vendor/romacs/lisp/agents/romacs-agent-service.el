;;; romacs-agent-service.el --- The agent session protocol, served  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The agents service (doc/agent-protocol.org): the one interface every
;; client of this machine's agent sessions speaks, the local editor's,
;; another machine's (through `romacs-relay') and a phone's.  It listens
;; on `service.sock' under the agents' runtime directory and speaks
;; JSON-RPC lines (romacs-agent-rpc.el).
;;
;; It serves the session list, and one session's live events.
;;
;; The list: `agents/hello', then
;; `agents/sessions.watch', each row as this machine's board shows it
;; (its state key is the board's, made here, never again by a client),
;; replies paged by whole units and continued by `agents/page', and every
;; change after as `agents/sessions.changed'.
;;
;; An event or store write checks a session's summary and its parent's;
;; when it comes, goes or moves, it also checks its children's summaries.
;; Once a minute at idle, the service checks every session.  A row is
;; made again when its summary changes or a child joins or leaves it.
;;
;; A session: `agents/session.open' answers its row and the cursor its
;; live events follow from; each record unit's events after it come as
;; `agents/event', and its row's changes as `agents/session.changed', in
;; one order its revisions number.  Opening reads; it never loads a
;; session, and one not loaded has no live events until it is.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-agent)
(require 'romacs-agent-rpc)
(require 'romacs-agent-board)
(require 'romacs-agent-summary)
(require 'romacs-agent-index)
(require 'romacs-agent-wire)
(require 'romacs-agent-events)
(require 'romacs-agent-renew)
(require 'romacs-agent-service-catalog)
(require 'romacs-agent-service-history)
(require 'romacs-mcp)

(defconst romacs-agent-service-version '(1 1)
  "The protocol version served: major, minor.")

(defconst romacs-agent-service--unit-budget (* 768 1024)
  "The bytes of units one reply holds at most (Framing).")

(defconst romacs-agent-service--text-limit 1024
  "The most characters of each string in a row: a row stays small, and a
session's full title comes with the session.")

(defconst romacs-agent-service--token-life 60
  "Seconds a continuation token lives unused.")

(defconst romacs-agent-service--tokens-held 4
  "The continuation tokens one connection may hold.")

(defconst romacs-agent-service--whole-every 60
  "Seconds between checks for session ids and stale summaries.")

(defvar romacs-agent-service--listeners nil
  "Each listener and its socket's node, (PROCESS SOCKET . NODE): the local
clients' and the relay's; a socket is deleted only while it is ours.")
(defvar romacs-agent-service--peers nil "The connections, as `romacs-agent-rpc's.")
(defvar romacs-agent-service--generation nil "This service's generation: a UUID made at its start.")
(defvar romacs-agent-service-init-failure nil
  "What failed as this service's process loaded its user's init, as said,
or nil: told every client in hello's server info (`init_failure').")

(cl-defstruct (romacs-agent-service--list (:constructor romacs-agent-service--list-make) (:copier nil))
  "The session list as served: its REVISION; each id's ROW, and in TEXTS
the (SUMMARY . JSON) it was made from and compared by; the revision
each last changed at (SINCE); the ids REMOVED, each with the revision
it went at; and the CHILDREN of each parent id, a table of their ids."
  (revision 0)
  (rows (make-hash-table :test #'equal))
  (texts (make-hash-table :test #'equal))
  (since (make-hash-table :test #'equal))
  (removed (make-hash-table :test #'equal))
  (children (make-hash-table :test #'equal)))

(defvar romacs-agent-service--list nil "The list as served (`romacs-agent-service--list').")
(defvar romacs-agent-service--units (make-hash-table :test #'equal)
  "Each subscribed session's record unit under way: its events, last first.")
(defvar romacs-agent-service--refresh-timer nil "Makes the rows that may have changed again, soon.")
(defvar romacs-agent-service--poll-timer nil "Looks at the store, prunes tokens, every few seconds.")
(defvar romacs-agent-service--dirty nil "The ids of the sessions whose rows may have changed.")
(defvar romacs-agent-service--store-place nil "Where the store's rows were last looked at (`romacs-agent-rows-since').")
(defvar romacs-agent-service--whole-at 0 "When every session was last checked.")

;;; Places and the listener

(defun romacs-agent-service-socket ()
  "Where the service listens: `service.sock' in a directory of its own in
the agents' runtime directory, its user's alone."
  (expand-file-name "service/service.sock" (romacs-agent--runtime-root)))

;;;###autoload
(defun romacs-agent-service-start (&optional socket)
  "Serve the agent session protocol on SOCKET (`romacs-agent-service-socket'
by default), and to the relay (`romacs-relay') on `service-relay.sock'
beside it, in a directory of this user's alone, replacing only a socket
of this user's that nothing answers at."
  (interactive)
  (when romacs-agent-service--listeners (user-error "The agents service already runs"))
  (romacs-agent-store--require-owner)
  (let ((socket (or socket (romacs-agent-service-socket))))
    (condition-case err
        (progn
          (setq romacs-agent-service--generation (romacs-agent--uuid)
                romacs-agent-service--list (romacs-agent-service--list-make))
          (romacs-agent-service--listen socket #'romacs-agent-service--accept)
          (romacs-agent-service--listen (expand-file-name "service-relay.sock" (file-name-directory socket))
                                        #'romacs-agent-service--accept-relayed)
          (add-hook 'romacs-agent-event-functions #'romacs-agent-service--event)
          (add-hook 'romacs-agent-loaded-functions #'romacs-agent-service--loaded)
          (setq romacs-agent-service--poll-timer (run-at-time 3 3 #'romacs-agent-service--poll))
          (add-hook 'kill-emacs-hook #'romacs-agent-service-stop))
      (error (romacs-agent-service-stop) (signal (car err) (cdr err))))
    socket))

(defun romacs-agent-service--listen (socket accept)
  "Listen on SOCKET, its connections made by ACCEPT, in a directory of this
user's alone, replacing only a stale socket of this user's."
  (server-ensure-safe-dir (file-name-directory socket))
  (when (or (file-exists-p socket) (file-symlink-p socket))
    (let ((stale (romacs-mcp--stale-socket-id socket)))
      (unless stale (user-error "%s is there and is no stale socket of yours" socket))
      (unless (equal stale (romacs-mcp--owned-socket-snapshot socket))
        (user-error "%s changed while the service started" socket))
      (let (delete-by-moving-to-trash) (delete-file socket))))
  (let ((process (make-network-process :name "romacs-agent-service" :family 'local :service socket
                                       :server t :noquery t :coding 'no-conversion
                                       :filter #'romacs-agent-service--filter
                                       :sentinel #'romacs-agent-service--sentinel
                                       :log accept)))
    (push (cons process (cons socket (romacs-mcp--socket-id socket))) romacs-agent-service--listeners)))

(defun romacs-agent-service-stop ()
  "Stop serving: close every connection, and the sockets while they are ours."
  (interactive)
  (remove-hook 'romacs-agent-event-functions #'romacs-agent-service--event)
  (remove-hook 'romacs-agent-loaded-functions #'romacs-agent-service--loaded)
  (remove-hook 'kill-emacs-hook #'romacs-agent-service-stop)
  (dolist (timer (list romacs-agent-service--refresh-timer romacs-agent-service--poll-timer
                       romacs-agent-service--idle-timer))
    (when (timerp timer) (cancel-timer timer)))
  (mapc #'romacs-agent-rpc-close romacs-agent-service--peers)
  (pcase-dolist (`(,process ,socket . ,node) romacs-agent-service--listeners)
    (when (process-live-p process) (delete-process process))
    (when (and node (equal (romacs-mcp--socket-id socket) node))
      (let (delete-by-moving-to-trash) (delete-file socket))))
  (setq romacs-agent-service--listeners nil
        romacs-agent-service--peers nil romacs-agent-service--refresh-timer nil romacs-agent-service--poll-timer nil
        romacs-agent-service--list nil romacs-agent-service--dirty nil
        romacs-agent-service--whole-at 0 romacs-agent-service--idle-timer nil
        romacs-agent-service--commands-root nil)
  (clrhash romacs-agent-service--units))

;;; Connections

(cl-defstruct (romacs-agent-service--peer (:constructor romacs-agent-service--peer-make) (:copier nil))
  "What the service keeps of a connection: whether it said hello, its
identity, its client's INSTANCE, whether it watches the list, its continuation tokens, each
\(TOKEN TIME . STATE), and its subscriptions to sessions (OPEN, a table
by id of `romacs-agent-service--subscription's)."
  hello identity instance watching tokens (open (make-hash-table :test #'equal)))

(defun romacs-agent-service--accept (_listener process _message)
  (let ((rpc (romacs-agent-rpc-make process (romacs-agent-service--peer-make
                                            :identity (romacs-agent-rpc-object "via" "local"
                                                                               "login" (user-login-name))))))
    (process-put process 'romacs-agent-rpc rpc)
    (push rpc romacs-agent-service--peers)))

(defun romacs-agent-service--accept-relayed (_listener process _message)
  "A connection from the relay: who called is its first message's to say
\(`agents/transport'), before anything else is served it."
  (let ((rpc (romacs-agent-rpc-make process (romacs-agent-service--peer-make))))
    (process-put process 'romacs-agent-rpc rpc)
    (push rpc romacs-agent-service--peers)))

(defun romacs-agent-service--transport (rpc message)
  "Bind RPC, a relay's connection, to the caller MESSAGE names: its first
message, `agents/transport', whose via is the tailnet's or ssh's.  Any
other first message closes it."
  (let* ((params (gethash "params" message))
         (via (and (hash-table-p params) (car (member (gethash "via" params) '("tailnet" "ssh"))))))
    (if (and (equal (gethash "method" message) "agents/transport") via
             (stringp (gethash "login" params)))
        (setf (romacs-agent-service--peer-identity (romacs-agent-rpc-data rpc))
              (romacs-agent-rpc-object "via" via "login" (gethash "login" params)
                                       "peer" (let ((peer (gethash "peer" params))) (if (stringp peer) peer :null))))
      (romacs-agent-rpc-close rpc))))

(defun romacs-agent-service--sentinel (process _event)
  (unless (process-live-p process)
    (let ((rpc (process-get process 'romacs-agent-rpc)))
      (setq romacs-agent-service--peers (delq rpc romacs-agent-service--peers))
      ;; A session no connection has open any more keeps nothing.
      (when rpc
        (maphash (lambda (id _) (unless (romacs-agent-service--subscriptions id) (remhash id romacs-agent-service--units)))
                 (romacs-agent-service--peer-open (romacs-agent-rpc-data rpc)))))))

(defun romacs-agent-service--filter (process chunk)
  (when-let* ((rpc (process-get process 'romacs-agent-rpc)))
    (let ((lines (romacs-agent-rpc-lines rpc chunk)))
      (if (eq lines 'over)
          (romacs-agent-rpc-close rpc)
        ;; No more of them once one closed it.
        (while (and lines (romacs-agent-rpc-live-p rpc))
          (romacs-agent-service--handle rpc (pop lines)))))))

(defconst romacs-agent-service--methods
  '(("agents/hello" . romacs-agent-service--hello)
    ("agents/sessions.watch" . romacs-agent-service--watch)
    ("agents/page" . romacs-agent-service--page)
    ("agents/session.open" . romacs-agent-service--open)
    ("agents/session.close" . romacs-agent-service--close)
    ("agents/session.history" . romacs-agent-service--history)
    ("agents/send" . romacs-agent-service--send)
    ("agents/answer" . romacs-agent-service--answer-request)
    ("agents/interrupt" . romacs-agent-service--interrupt)
    ("agents/select" . romacs-agent-service--select)
    ("agents/settle" . romacs-agent-service--settle)
    ("agents/rename" . romacs-agent-service--rename)
    ("agents/start" . romacs-agent-service--start)
    ("agents/projects.list" . romacs-agent-service--projects-list)
    ("agents/providers.list" . romacs-agent-service--providers-list))
  "Each method served and its function, called with the connection and
the params; it returns the result, or signals `romacs-agent-service-error',
or returns a function, called with a responder that sends the result (or,
given (error CODE KIND MESSAGE), that error) once it is had.")

(define-error 'romacs-agent-service-error "Agent protocol error")

(defun romacs-agent-service--fail (code kind message &optional data)
  (signal 'romacs-agent-service-error (list code kind message data)))

(defun romacs-agent-service--answer (rpc id method params)
  "The reply to the request ID of METHOD with PARAMS on RPC, or nil when its
method answers later (it sends it then)."
  (condition-case err
      (let ((function (cdr (assoc method romacs-agent-service--methods))))
        (cond ((and (not (romacs-agent-service--peer-hello (romacs-agent-rpc-data rpc)))
                    (not (equal method "agents/hello")))
               (romacs-agent-service--fail -32002 "not-initialized" "Say agents/hello first"))
              ((null function) (romacs-agent-service--fail -32601 "unknown-method" "No such method"))
              ((not (hash-table-p params)) (romacs-agent-service--fail -32602 "bad-params" "Params must be an object")))
        (let ((result (funcall function rpc params)))
          (if (functionp result)
              (progn (funcall result (lambda (answer)
                                       (romacs-agent-rpc-send
                                        rpc (pcase answer
                                              (`(error ,code ,kind ,text) (romacs-agent-rpc-error id code kind text))
                                              (_ (romacs-agent-rpc-result id answer))))))
                     nil)
            (romacs-agent-rpc-result id result))))
    (romacs-agent-service-error
     (pcase-let ((`(,code ,kind ,text ,data) (cdr err))) (romacs-agent-rpc-error id code kind text data)))
    (error (romacs-agent-rpc-error id -32603 "internal" (error-message-string err)))))

(defun romacs-agent-service--handle (rpc line)
  "Answer the message LINE on RPC: a request is answered; a notification
from a client, of which none is defined, is ignored."
  (let* ((message (romacs-agent-rpc-parse line))
         (id (and message (gethash "id" message :none)))
         (method (and message (gethash "method" message))))
    (cond
     ;; A relay's connection says who called first.
     ((null (romacs-agent-service--peer-identity (romacs-agent-rpc-data rpc)))
      (if message (romacs-agent-service--transport rpc message) (romacs-agent-rpc-close rpc)))
     ((null message)
      (romacs-agent-rpc-send rpc (romacs-agent-rpc-error nil -32700 "parse-error" "Not a JSON object")))
     ((eq id :none))
     ;; Its id echoed only when it may be (Framing): a string or a number,
     ;; 128 bytes at most.
     ((or (not (or (stringp id) (numberp id))) (> (string-bytes (json-serialize id)) 128))
      (romacs-agent-rpc-send rpc (romacs-agent-rpc-error nil -32600 "bad-request" "A request id is a string or number of 128 bytes at most")))
     ((or (not (equal (gethash "jsonrpc" message) "2.0")) (not (stringp method)))
      (romacs-agent-rpc-send rpc (romacs-agent-rpc-error id -32600 "bad-request" "Not a JSON-RPC 2.0 request")))
     (t (when-let* ((reply (romacs-agent-service--answer rpc id method
                                                         (gethash "params" message (make-hash-table :test #'equal)))))
          (romacs-agent-rpc-send rpc reply))))))

(defun romacs-agent-service--hello (rpc params)
  "`agents/hello': the version both speak, this service, the caller's identity."
  (let* ((version (gethash "version" params))
         (major (and (vectorp version) (> (length version) 1) (aref version 0)))
         (minor (and major (aref version 1))))
    (unless (and (equal (gethash "protocol" params) "romacs-agents") (integerp major) (integerp minor))
      (romacs-agent-service--fail -32602 "bad-params" "Say protocol romacs-agents and version [MAJOR, MINOR]"))
    (unless (= major (car romacs-agent-service-version))
      (romacs-agent-service--fail -32013 "unsupported" "Another major version"
                                  (romacs-agent-rpc-object "served" (vconcat romacs-agent-service-version))))
    (let ((peer (romacs-agent-rpc-data rpc)) (client (gethash "client" params)))
      (setf (romacs-agent-service--peer-hello peer) t
            (romacs-agent-service--peer-instance peer)
            (let ((instance (and (hash-table-p client) (gethash "instance" client)))) (and (stringp instance) instance)))
      (romacs-agent-rpc-object
       "version" (vector major (min minor (cadr romacs-agent-service-version)))
       "server" (romacs-agent-rpc-object "host" (system-name) "build" emacs-version
                                         "generation" romacs-agent-service--generation
                                         "init_failure" (or romacs-agent-service-init-failure :null))
       "identity" (romacs-agent-service--peer-identity peer)
       "capabilities" []))))

;;; Rows

(defvar romacs-agent-service--projects (make-hash-table :test #'equal)
  "Each working directory's project name (`romacs-agent-board--project'),
made once: a name is abbreviated through the file system, and a list's
rows share few directories.")

(defun romacs-agent-service--project (cwd)
  (or (gethash cwd romacs-agent-service--projects)
      (puthash cwd (romacs-agent-board--project cwd) romacs-agent-service--projects)))

(defun romacs-agent-service--number (value)
  (if (numberp value) value :null))

(defun romacs-agent-service--text (value)
  "VALUE, a string cut to `romacs-agent-service--text-limit' characters, or null."
  (if (not (stringp value)) :null (if (> (length value) romacs-agent-service--text-limit) (substring value 0 romacs-agent-service--text-limit) value)))

(defun romacs-agent-service-row (summary)
  "The session SUMMARY says (`romacs-agent-summary') as a row (Protocol v1,
The session list), its key the one every view shows; its children are
counted where the rows are kept."
  (romacs-agent-rpc-object
   "id" (romacs-agent-summary-id summary)
   "title" (romacs-agent-service--text (romacs-agent-summary-title summary))
   "cwd" (romacs-agent-service--text (romacs-agent-summary-cwd summary))
   "project" (romacs-agent-service--text (romacs-agent-service--project (romacs-agent-summary-cwd summary)))
   "parent" (romacs-agent-service--text (romacs-agent-summary-parent summary))
   "harness" (symbol-name (romacs-agent-summary-harness summary))
   "provider" (romacs-agent-service--text (romacs-agent-summary-provider summary))
   "model" (romacs-agent-service--text (romacs-agent-summary-model summary))
   "effort" (romacs-agent-service--text (romacs-agent-summary-effort summary))
   "state" (symbol-name (romacs-agent-summary-state summary))
   "key" (symbol-name (romacs-agent-summary-state-key summary))
   "pending" (or (romacs-agent-summary-waiting-count summary) 0)
   "queued" (or (romacs-agent-summary-queue-length summary) 0)
   "activity" (romacs-agent-service--text (romacs-agent-summary-active-tool summary))
   "turn_start" (romacs-agent-service--number (romacs-agent-summary-turn-start summary))
   "input_seq" (or (romacs-agent-summary-input-seq summary) 0)
   "done_seq" (or (romacs-agent-summary-done-seq summary) 0)
   "seen_seq" (or (romacs-agent-summary-seen-seq summary) :null)
   "settled_seq" (or (romacs-agent-summary-settled-seq summary) :null)
   "failed" (if (romacs-agent-summary-failed summary) t :false)
   "last_time" (romacs-agent-service--number (romacs-agent-summary-last-time summary))
   "cost" (romacs-agent-service--number (romacs-agent-summary-cost summary))
   "context_used" (romacs-agent-service--number (romacs-agent-summary-context-used summary))
   "context_window" (romacs-agent-service--number (romacs-agent-summary-context-window summary))
   "workers" (romacs-agent-service--workers summary)
   "children" 0))

(defconst romacs-agent-service--no-workers (romacs-agent-rpc-object "seq" 0 "running" [])
  "Shared `workers' object for loaded sessions at seq 0 with no running workers.")
(defun romacs-agent-service--workers (summary)
  "Running harness work for SUMMARY's session (`seq' and `running'), or `:null'."
  (if-let* ((session (gethash (romacs-agent-summary-id summary) romacs-agent--sessions)))
      (let ((seq (romacs-agent-seq session)) (running (romacs-agent-ui-running-workers session)))
        (if (and (eql seq 0) (null running)) romacs-agent-service--no-workers
          (romacs-agent-rpc-object "seq" seq "running" (if running (vconcat running) []))))
    :null))

(defun romacs-agent-service--parent (row)
  (let ((parent (and row (gethash "parent" row)))) (and (stringp parent) parent)))

(defun romacs-agent-service--rows-of (list ids)
  "Check IDS for updates to LIST, as (ID . SUMMARY), nil for a session gone.
Check each one's parent, whose key follows its workers, and, for one that
came, went or moved, its children, whose keys follow their parent, and
its old parent, whose count changed."
  (let ((rows (romacs-agent-service--list-rows list))
        (children (romacs-agent-service--list-children list))
        (texts (romacs-agent-service--list-texts list))
        (seen (make-hash-table :test #'equal)) (updates nil) (todo ids))
    (while todo
      (let ((id (pop todo)))
        (unless (gethash id seen)
          (puthash id t seen)
          (let* ((summary (romacs-agent-summary id))
                 (parent (and summary (romacs-agent-summary-parent summary)))
                 (was (gethash id rows)) (old (romacs-agent-service--parent was)))
            (when (if summary (not (eq summary (car-safe (gethash id texts)))) was)
              (push (cons id summary) updates))
            (when (stringp parent) (push parent todo))
            (unless (and summary was (equal parent old))
              (when old (push old todo))
              (when-let* ((kids (gethash id children)))
                (maphash (lambda (kid _) (push kid todo)) kids)))))))
    (nreverse updates)))

(defun romacs-agent-service--index-child (children id old new)
  "Move ID from OLD to NEW in the CHILDREN index; either parent may be nil."
  (when-let* ((kids (and old (gethash old children))))
    (remhash id kids)
    (when (zerop (hash-table-count kids)) (remhash old children)))
  (when new
    (puthash id t (or (gethash new children)
                      (puthash new (make-hash-table :test #'equal) children)))))

(defun romacs-agent-service--index-updates (list updates)
  "Build rows from UPDATES to LIST and index their child moves.
UPDATES are (ID . SUMMARY) pairs, with nil summaries for sessions gone.
Return (ID SUMMARY ROW) triples, including affected parents from kept
summaries."
  (let ((rows (romacs-agent-service--list-rows list))
        (children (romacs-agent-service--list-children list))
        (texts (romacs-agent-service--list-texts list))
        (parents (make-hash-table :test #'equal))
        (moves nil)
        (built (cl-loop for (id . summary) in updates
                        collect (list id summary (and summary (romacs-agent-service-row summary))))))
    (pcase-dolist (`(,id ,_ ,row) built)
      (let ((old (romacs-agent-service--parent (gethash id rows)))
            (new (romacs-agent-service--parent row)))
        (unless (equal old new)
          (push (list id old new) moves)
          (when old (puthash old t parents))
          (when new (puthash new t parents)))))
    (dolist (update built)
      (remhash (car update) parents))
    (maphash (lambda (id _)
               (when-let* ((summary (car-safe (gethash id texts))))
                 (push (list id summary (romacs-agent-service-row summary)) built)))
             parents)
    (pcase-dolist (`(,id ,old ,new) (nreverse moves))
      (romacs-agent-service--index-child children id old new))
    built))

(defun romacs-agent-service--apply (list updates)
  "Apply UPDATES, each (ID . SUMMARY), to LIST and count each row's children.
Keep rows whose text changed under a new revision.  Return (REVISION
CHANGED REMOVED), or nil when nothing changed."
  (when updates
    (let ((built (romacs-agent-service--index-updates list updates))
          (rows (romacs-agent-service--list-rows list))
          (texts (romacs-agent-service--list-texts list))
          (children (romacs-agent-service--list-children list))
          (rendered nil)
          (changed nil) (removed nil))
      (pcase-dolist (`(,id ,summary ,row) built)
        (if (null row)
            (when (gethash id rows) (push id removed))
          (let ((kids (gethash id children)))
            (puthash "children" (if kids (hash-table-count kids) 0) row)
            (let ((text (json-serialize row))
                  (previous (gethash id texts)))
              (push (cons id (cons summary text)) rendered)
              (unless (equal text (if (consp previous) (cdr previous) previous))
                (push row changed))))))
      (prog1
          (when (or changed removed)
            (let ((revision (cl-incf (romacs-agent-service--list-revision list))))
              (dolist (row changed)
                (let ((id (gethash "id" row)))
                  (puthash id row rows)
                  (puthash id revision (romacs-agent-service--list-since list))
                  (remhash id (romacs-agent-service--list-removed list))))
              (dolist (id removed)
                (remhash id rows)
                (remhash id texts)
                (remhash id (romacs-agent-service--list-since list))
                (puthash id revision (romacs-agent-service--list-removed list)))
              (list revision changed removed)))
        (dolist (entry rendered)
          (puthash (car entry) (cdr entry) texts))))))

(defun romacs-agent-service--whole-updates (list)
  "Check every session for updates to LIST, as (ID . SUMMARY) pairs.
A served id that is gone has a nil summary."
  (let* ((summaries (romacs-agent-summary nil))
         (texts (romacs-agent-service--list-texts list))
         (seen (make-hash-table :test #'equal :size (length summaries)))
         (updates nil))
    (dolist (summary summaries)
      (let ((id (romacs-agent-summary-id summary)))
        (unless (gethash id seen)
          (puthash id t seen)
          (unless (eq summary (car-safe (gethash id texts)))
            (push (cons id summary) updates)))))
    (maphash (lambda (id _) (unless (gethash id seen) (push (cons id nil) updates)))
             (romacs-agent-service--list-rows list))
    updates))

(defun romacs-agent-service--refresh (&optional whole)
  "Check dirty sessions, or every session when WHOLE, for row changes.
Tell watchers what changed and each session's subscribers its row."
  (when (timerp romacs-agent-service--refresh-timer) (cancel-timer romacs-agent-service--refresh-timer))
  (setq romacs-agent-service--refresh-timer nil)
  (when romacs-agent-service--list
    (let* ((list romacs-agent-service--list)
           (taken (prog1 romacs-agent-service--dirty (setq romacs-agent-service--dirty nil)))
           (result (condition-case err
                       (romacs-agent-service--apply
                        list (if whole (romacs-agent-service--whole-updates list)
                               (romacs-agent-service--rows-of list (delete-dups (copy-sequence taken)))))
                     ((error quit)
                      (setq romacs-agent-service--dirty (append taken romacs-agent-service--dirty))
                      (signal (car err) (cdr err))))))
      (pcase-let ((`(,revision ,changed ,removed) result))
        (when whole (setq romacs-agent-service--whole-at (float-time)))
        (when (and revision (romacs-agent-service--listening-p))
          (romacs-agent-service--tell revision changed removed)
          (mapc #'romacs-agent-service--row-changed changed))))))

(defun romacs-agent-service--tell (revision changed removed)
  "Tell the watchers the list's REVISION: the rows CHANGED, the ids REMOVED;
too big for one message, that it is stale, and they ask for what changed."
  (let ((message (romacs-agent-rpc-notification
                  "agents/sessions.changed"
                  (romacs-agent-rpc-object "revision" revision "rows" (vconcat changed)
                                           "removed" (vconcat removed)))))
    (when (> (string-bytes (json-serialize message)) romacs-agent-rpc-message-limit)
      (setq message (romacs-agent-rpc-notification
                     "agents/sessions.changed" (romacs-agent-rpc-object "revision" revision "stale" t))))
    (dolist (rpc romacs-agent-service--peers)
      (when (romacs-agent-service--peer-watching (romacs-agent-rpc-data rpc))
        (romacs-agent-rpc-send rpc message)))))

(defun romacs-agent-service--listening-p ()
  "Whether a peer watches the list or has a session open."
  (cl-loop for rpc in romacs-agent-service--peers
           for peer = (romacs-agent-rpc-data rpc)
           thereis (or (romacs-agent-service--peer-watching peer)
                       (not (hash-table-empty-p (romacs-agent-service--peer-open peer))))))

(defun romacs-agent-service--catch-up ()
  "Refresh the kept rows before answering the first reader after a gap."
  (unless (romacs-agent-service--listening-p)
    (let ((place (and romacs-agent-rows-since
                      (if romacs-agent-rows-place
                          (funcall romacs-agent-rows-place)
                        (cdr (funcall romacs-agent-rows-since nil))))))
      (romacs-agent-service--refresh t)
      (setq romacs-agent-service--store-place place))))

(defun romacs-agent-service--refresh-soon ()
  (unless romacs-agent-service--refresh-timer
    (setq romacs-agent-service--refresh-timer
          (run-at-time 0.1 nil (lambda ()
                                (setq romacs-agent-service--refresh-timer nil)
                                (when (romacs-agent-service--listening-p)
                                  (romacs-agent-service--refresh)))))))

(defun romacs-agent-service--event (session event)
  "SESSION raised EVENT: its row may have changed, and its subscribers are
sent its record unit once it is whole.  Never signals: it runs in the
session's fold."
  (condition-case err
      (let ((id (romacs-agent-id session)))
        (when (romacs-agent-service--listening-p)
          (push id romacs-agent-service--dirty)
          (romacs-agent-service--refresh-soon))
        (romacs-agent-service--unit-event id session event))
    (error (message "romacs-agent-service: %s" (error-message-string err)))))

(defun romacs-agent-service--reconcile-ids ()
  "Queue ids whose membership or summary changed outside the event stream."
  (let* ((ids (romacs-agent-index-ids))
         (list romacs-agent-service--list)
         (texts (romacs-agent-service--list-texts list))
         dirty)
    (romacs-agent-summary--still)
    (maphash (lambda (id _) (puthash id t ids)) romacs-agent--sessions)
    (maphash (lambda (id _)
               (let* ((kept (gethash id romacs-agent--summaries))
                      (stamp (car kept))
                      (loaded (gethash id romacs-agent--sessions)))
                 (unless (and kept
                              (eq (cddr kept) (car-safe (gethash id texts)))
                              (if loaded (eq loaded stamp)
                                (and (consp stamp)
                                     (not (member (nth 8 stamp) '("starting" "running" "waiting-approval"))))))
                   (push id dirty))))
             ids)
    (maphash (lambda (id _) (unless (gethash id ids) (push id dirty))) texts)
    (setq romacs-agent-service--dirty (append dirty romacs-agent-service--dirty)
          romacs-agent-service--whole-at (float-time))
    (when romacs-agent-service--dirty (romacs-agent-service--refresh-soon))))

(defvar romacs-agent-service--idle-timer nil "Checks session ids after the editor is idle.")

(defun romacs-agent-service--whole-when-idle ()
  "Check stored ids and stale summaries with a reader after two idle seconds."
  (when (and (romacs-agent-service--listening-p)
             (not (timerp romacs-agent-service--idle-timer)))
    (setq romacs-agent-service--idle-timer
          (run-with-idle-timer 2 nil (lambda ()
                                       (setq romacs-agent-service--idle-timer nil)
                                       (when (romacs-agent-service--listening-p)
                                         (romacs-agent-service--reconcile-ids))
                                       (when (> (- (float-time) romacs-agent-service--pruned-at) 3600)
                                         (setq romacs-agent-service--pruned-at (float-time))
                                         (romacs-agent-service--commands-prune)))))))

(defvar romacs-agent-service--pruned-at 0
  "When the commands kept were last pruned: once an hour, at idle.")

(defun romacs-agent-service--poll ()
  "The rows other processes wrote since the last look may have changed;
expired tokens are let go."
  (when (and romacs-agent-rows-since (romacs-agent-service--listening-p))
    (pcase-let ((`(,ids . ,place) (funcall romacs-agent-rows-since romacs-agent-service--store-place)))
      (setq romacs-agent-service--store-place place
            romacs-agent-service--dirty (append ids romacs-agent-service--dirty))))
  (dolist (rpc romacs-agent-service--peers)
    (let ((peer (romacs-agent-rpc-data rpc)))
      (setf (romacs-agent-service--peer-tokens peer)
            (cl-remove-if (lambda (entry) (> (- (float-time) (cadr entry)) romacs-agent-service--token-life))
                          (romacs-agent-service--peer-tokens peer)))))
  (when (romacs-agent-service--listening-p)
    (when (> (- (float-time) romacs-agent-service--whole-at) romacs-agent-service--whole-every)
      (romacs-agent-service--whole-when-idle))
    (when romacs-agent-service--dirty (romacs-agent-service--refresh-soon))))

;;; Watching, paging

(defun romacs-agent-service--watch (rpc params)
  "`agents/sessions.watch': every row, or, with SINCE a revision of this
generation (GENERATION names the one it is of), those changed after it
and the ids removed after it."
  (romacs-agent-service--catch-up)
  (let* ((list romacs-agent-service--list)
         (since (gethash "since" params))
         (since (and (integerp since) (equal (gethash "generation" params) romacs-agent-service--generation)
                     (<= since (romacs-agent-service--list-revision list))
                     since))
         (rows nil) (removed nil))
    (maphash (lambda (id row)
               (when (or (null since) (> (gethash id (romacs-agent-service--list-since list) 0) since))
                 (push row rows)))
             (romacs-agent-service--list-rows list))
    (when since
      (maphash (lambda (id revision) (when (> revision since) (push id removed)))
               (romacs-agent-service--list-removed list)))
    (setf (romacs-agent-service--peer-watching (romacs-agent-rpc-data rpc)) t)
    (romacs-agent-service--paged rpc (list :revision (romacs-agent-service--list-revision list)
                                           :reset (null since) :rows rows :removed removed))))

(defun romacs-agent-service--paged (rpc state)
  "STATE, a list reply's (:revision :reset :rows :removed), as one reply:
whole units (rows, then removed ids) up to the budget, at least one, and
a token continuing it."
  (let ((budget romacs-agent-service--unit-budget)
        (rows (plist-get state :rows)) (removed (plist-get state :removed))
        (taken-rows nil) (taken-removed nil) (first t))
    (cl-flet ((fits (unit) (let ((bytes (string-bytes (json-serialize unit))))
                             (when (or first (<= bytes budget))
                               (setq budget (- budget bytes) first nil)
                               t))))
      (while (and rows (fits (car rows))) (push (pop rows) taken-rows))
      (unless rows
        (while (and removed (fits (car removed))) (push (pop removed) taken-removed))))
    (romacs-agent-rpc-object
     "revision" (plist-get state :revision) "reset" (if (plist-get state :reset) t :false)
     "rows" (vconcat (nreverse taken-rows))
     "removed" (vconcat (nreverse taken-removed))
     ;; The rest continues this reply: no reset again.
     "more" (if (or rows removed)
                (romacs-agent-service--token rpc (list :revision (plist-get state :revision) :reset nil
                                                       :rows rows :removed removed))
              :null))))

(defun romacs-agent-service--token (rpc state)
  "A continuation token of RPC's for STATE; its oldest token dies when it
holds too many."
  (let* ((peer (romacs-agent-rpc-data rpc))
         (token (substring (romacs-agent--uuid) 0 18))
         (tokens (cons (cons token (cons (float-time) state)) (romacs-agent-service--peer-tokens peer))))
    (setf (romacs-agent-service--peer-tokens peer) (seq-take tokens romacs-agent-service--tokens-held))
    token))

(defun romacs-agent-service--page (rpc params)
  "`agents/page': the rest of a paged reply, by its token."
  (let* ((peer (romacs-agent-rpc-data rpc))
         (token (gethash "more" params))
         (entry (assoc token (romacs-agent-service--peer-tokens peer))))
    (setf (romacs-agent-service--peer-tokens peer) (delq entry (romacs-agent-service--peer-tokens peer)))
    (if (or (null entry) (> (- (float-time) (cadr entry)) romacs-agent-service--token-life))
        (romacs-agent-service--fail -32017 "stale" "The token expired: start the call again")
      (let ((state (cddr entry)))
        (funcall (or (plist-get state :page) #'romacs-agent-service--paged) rpc state)))))

;;; One session

;; Each connection's subscription to a session is its own: the seq its
;; live events follow from (CUTOFF: a unit at or below it, a replay's, is
;; never sent it) and the REVISION its notices are numbered by.  A live
;; unit carries its seq alone: it is a record past the open's cursor,
;; of the run the open saw; the epoch and adapter that history is read
;; under come with the open and each page.  Sending reads nothing.

(defconst romacs-agent-service--string-limit (* 64 1024)
  "The most bytes of one string in an event as sent: the rest is cut, the
event saying how long it was (Framing).")

(defconst romacs-agent-service--unit-limit (* 256 1024)
  "The most bytes of one record unit's events as sent.")

(cl-defstruct (romacs-agent-service--subscription (:constructor romacs-agent-service--subscription-make)
                                                  (:copier nil))
  "A connection's subscription to a session: its CUTOFF seq, REVISION,
and the requests it was told are PENDING, by harness id."
  cutoff (revision 0) (pending (make-hash-table :test #'equal)))

(defun romacs-agent-service--subscriptions (id)
  "Each (RPC . SUBSCRIPTION) to session ID."
  (delq nil (mapcar (lambda (rpc)
                      (let ((subscription (gethash id (romacs-agent-service--peer-open (romacs-agent-rpc-data rpc)))))
                        (and subscription (cons rpc subscription))))
                    romacs-agent-service--peers)))

(defun romacs-agent-service--notify (rpc subscription id method params)
  "Send RPC, subscribed to session ID, METHOD with PARAMS (a table; the
session and the subscription's next revision put in it)."
  (puthash "session" id params)
  (puthash "revision" (cl-incf (romacs-agent-service--subscription-revision subscription)) params)
  (romacs-agent-rpc-send rpc (romacs-agent-rpc-notification method params)))

(defvar romacs-agent-service--adapters (make-hash-table :test #'eq)
  "Each harness's adapter version, made once (`romacs-agent-service--adapter').")

(defun romacs-agent-service--adapter (harness)
  "The adapter version of HARNESS: a digest of its driver's source and of
the event schema, so a client holding another's events reads them again
\(Cursors).  A driver with no source found says so in its version."
  (or (gethash harness romacs-agent-service--adapters)
      (puthash harness
               (let ((file (locate-library (format "romacs-agent-%s.el" harness) t)))
                 (if (and file (file-readable-p file))
                     (substring (secure-hash 'sha256 (concat (prin1-to-string romacs-agent-wire-events)
                                                             (with-temp-buffer (insert-file-contents file) (buffer-string))))
                                0 16)
                   (format "%s-unknown" harness)))
               romacs-agent-service--adapters)))

(defun romacs-agent-service--epoch (session)
  "SESSION's epoch: the run of its host its `status.json' names
\(`hostRun'), or 0 before any.  A new run's records go on from a ring or
a journal begun anew, not from what a reader of the last run held."
  (or (and-let* ((status (romacs-agent--read-status session))
                 (run (gethash "hostRun" status))
                 ((stringp run)))
        run)
      0))

(defun romacs-agent-service--cursor (session seq)
  "The cursor at SEQ of SESSION's records."
  (romacs-agent-rpc-object "seq" seq "epoch" (romacs-agent-service--epoch session)
                           "adapter" (romacs-agent-service--adapter (romacs-agent-harness session))))

(defun romacs-agent-service--last-seq (session)
  "The seq of SESSION's last record as kept, store, journal or ring: what an
open answers, whatever the editor has folded so far."
  (cond
   ((romacs-agent-events-p session)
    (1- (romacs-agent--journal-end session)))
   ((and-let* ((dir (romacs-agent-dir session))
               (journal (expand-file-name "journal.jsonl" dir))
               (seq (romacs-agent-store--last-seq journal)))
      seq))
   (t
    (max (or (and (integerp (romacs-agent-seq session)) (romacs-agent-seq session)) 0)
         (or (and-let* ((status (romacs-agent--read-status session))
                        (seq (gethash "seq" status))
                        ((integerp seq)))
               seq)
             0)))))

(defun romacs-agent-service--pointer (path key)
  "PATH, a JSON Pointer, and KEY below it (~ and / escaped)."
  (concat path "/" (replace-regexp-in-string "/" "~1" (replace-regexp-in-string "~" "~0" key t t) t t)))

(defun romacs-agent-service--cut (value limit cut path)
  "VALUE, a sent event's or a part of one at PATH (a JSON Pointer), with
each string over LIMIT bytes cut to its first LIMIT; each cut's pointer
and length pushed to CUT, a cons whose car holds them."
  (cond ((and (stringp value) (> (string-bytes value) limit))
         (push (cons path (string-bytes value)) (car cut))
         (let ((end (min (length value) limit)))
           (while (> (string-bytes (substring value 0 end)) limit)
             (setq end (- end (max 1 (/ (- (string-bytes (substring value 0 end)) limit) 4)))))
           (substring value 0 end)))
        ((hash-table-p value)
         (let ((copy (make-hash-table :test #'equal :size (hash-table-count value))))
           (maphash (lambda (key item)
                      (puthash key (romacs-agent-service--cut item limit cut (romacs-agent-service--pointer path key)) copy))
                    value)
           copy))
        ((vectorp value)
         (let ((i -1))
           (vconcat (mapcar (lambda (item)
                              (romacs-agent-service--cut item limit cut (romacs-agent-service--pointer
                                                                       path (number-to-string (cl-incf i)))))
                            value))))
        (t value)))

(defun romacs-agent-service--sendable-p (events)
  "Whether EVENTS can be sent as a notification's: within the unit's limit,
and encodable where they stand in it (a harness's JSON may nest too deep)."
  (condition-case nil
      (<= (string-bytes (json-serialize (romacs-agent-rpc-notification
                                         "agents/event" (romacs-agent-rpc-object "events" events))))
          romacs-agent-service--unit-limit)
    (error nil)))

(defun romacs-agent-service--asked (session events)
  "EVENTS with what the protocol says of SESSION's requests: the run each
approval, answer and who gave it was asked in, and whether this editor's
policy answers an approval (the policy runs here alone)."
  (mapcar (lambda (event)
            (if (memq (plist-get event :type) '(approval answered attributed))
                (append event (list :run (plist-get (romacs-agent-driver-state session) :run))
                        (and (eq (plist-get event :type) 'approval)
                             (list :policy (romacs-agent--auto-answer-p session event))))
              event))
          events))

(defun romacs-agent-service--bounded (events &optional session)
  "EVENTS, SESSION's, as sent, a vector of wire objects, within the unit's
limit (`romacs-agent-service--asked' of SESSION when given): each
string cut to the string limit, then to less while the unit is over, an
event with a cut string naming each by its JSON Pointer under `truncated',
with the length it had.  A unit still over, or not encodable, is
`oversize': its events are not sent."
  (or (ignore-errors
        (let ((unit (romacs-agent-wire-unit (if session (romacs-agent-service--asked session events) events))))
          (cl-loop for limit in (list romacs-agent-service--string-limit 8192 1024)
                   for bounded = (vconcat (mapcar (lambda (event)
                                                    (let* ((cut (list nil))
                                                           (sent (romacs-agent-service--cut event limit cut "")))
                                                      (when (car cut)
                                                        (let ((lengths (make-hash-table :test #'equal)))
                                                          (pcase-dolist (`(,path . ,bytes) (car cut)) (puthash path bytes lengths))
                                                          (puthash "truncated" lengths sent)))
                                                      sent))
                                                  unit))
                   when (romacs-agent-service--sendable-p bounded)
                   return bounded)))
      'oversize))

(defun romacs-agent-service--send-unit (rpc subscription id seq sent &optional gap)
  "Send RPC SENT (`romacs-agent-service--bounded''s) as session ID's record
unit at SEQ, with GAP, (AFTER . UPTO), when given; its cutoff moves to SEQ."
  (let ((params (romacs-agent-rpc-object "seq" seq)))
    (setf (romacs-agent-service--subscription-cutoff subscription) seq)
    (when gap (puthash "gap" (romacs-agent-rpc-object "after" (car gap) "upto" (cdr gap)) params))
    (if (eq sent 'oversize)
        (progn (puthash "events" [] params) (puthash "oversize" t params))
      (puthash "events" sent params))
    (romacs-agent-service--notify rpc subscription id "agents/event" params)))

(defun romacs-agent-service--unit-event (id session event)
  "Keep SESSION's EVENT for its record unit, sent once whole (its last
event) to each subscription past whose cutoff it is.  Only the session
the editor has loaded: a replay's copy shares its id, and is no live
event."
  ;; Who answered is said a unit before the answer: kept until it leaves.
  (when (and (eq (plist-get event :type) 'attributed) (eq session (romacs-agent-loaded id)))
    (puthash (cons id (plist-get event :request-id)) event romacs-agent-service--attributed))
  (when-let* (((eq session (romacs-agent-loaded id)))
              (seq (plist-get event :seq))
              (subscriptions (romacs-agent-service--subscriptions id)))
    (push event (gethash id romacs-agent-service--units))
    (when (plist-get event :last)
      (let ((events (nreverse (gethash id romacs-agent-service--units))))
        ;; Taken before it is encoded: a failure never leaves it for the next.
        (remhash id romacs-agent-service--units)
        (let ((sent (romacs-agent-service--bounded events session))
              (pending (romacs-agent-service--requests
                        session events (romacs-agent-service--subscription-pending (cdar subscriptions)))))
          (pcase-dolist (`(,rpc . ,subscription) subscriptions)
            (when (and (> seq (romacs-agent-service--subscription-cutoff subscription)) (not (equal sent [])))
              (romacs-agent-service--send-unit rpc subscription id seq sent))
            ;; What it waits on, whatever its cutoff: a request kept by the
            ;; open's cursor may be folded only now.
            (romacs-agent-service--pending-changed rpc subscription session pending events))))))
  (when (and (plist-get event :last) (> (hash-table-count romacs-agent-service--attributed) 0)
             (eq session (romacs-agent-loaded id)))
    (romacs-agent-service--attributed-gone session)))

(defvar romacs-agent-service--attributed (make-hash-table :test #'equal)
  "Who answered each request, by (SESSION . HARNESS-ID): its attributed
event, kept from its note until the request leaves.")

(defun romacs-agent-service--attributed-gone (session)
  "Let go of who answered SESSION's requests it no longer waits on, at a
unit's end, after its subscribers were told: whoever follows it."
  (let ((id (romacs-agent-id session)) (approvals (romacs-agent-approvals session)))
    (maphash (lambda (key _)
               (when (and (equal (car key) id) (not (and (hash-table-p approvals) (gethash (cdr key) approvals))))
                 (remhash key romacs-agent-service--attributed)))
             (copy-hash-table romacs-agent-service--attributed))))

;;; Commands

(defconst romacs-agent-service--command-life (* 24 60 60)
  "The seconds a command run is kept for its repeats (Commands, Repeats).")

(defconst romacs-agent-service--command-most 10000
  "The most commands kept; the oldest go first.")

(defvar romacs-agent-service--commands (make-hash-table :test #'equal)
  "The commands this service ran, by key: (DIGEST TIME . OUTCOME), OUTCOME
the JSON of its result, or (waiting RESPOND ...) while its admission is
kept, those its repeats wait with.  Authoritative in memory while this
process holds `owner.lock'; persisted to `service-commands.json'.")

(defvar romacs-agent-service--commands-json (make-hash-table :test #'equal)
  "Pre-encoded JSON member strings for each persisted command key.")

(defvar romacs-agent-service--commands-root nil
  "Cons `(STATE-ROOT . TABLE)' naming the table loaded from disk.")

(defvar romacs-agent-service--commands-empty nil
  "Non-nil when `romacs-agent-service--commands' was loaded empty.")

(defun romacs-agent-service--commands-file ()
  "Path to the service's kept commands JSON file under the agents' state root."
  (expand-file-name "service-commands.json" (romacs-agent--state-root)))

(defun romacs-agent-service--command-json-entry (key digest outcome at)
  "Encode one `service-commands.json' member string for KEY."
  (format "%s:%s"
          (romacs-agent--json key)
          (romacs-agent--json (romacs-agent-rpc-object "digest" digest "outcome" outcome "at" at))))

(defun romacs-agent-service--commands-evict (before)
  "Drop expired (older than BEFORE) and excess entries over cap from memory.
Return alist of dropped `(KEY CMD . JSON)' for rollback on write failure."
  (let ((expired nil) (oldest-key nil) (oldest-at nil) (dropped nil))
    (maphash (lambda (key kept)
               (let ((at (cadr kept)) (waiting (eq (car-safe (cddr kept)) 'waiting)))
                 (cond ((and (not waiting) (< at before)) (push key expired))
                       ((and (not waiting) (or (null oldest-at) (< at oldest-at))) (setq oldest-key key oldest-at at)))))
             romacs-agent-service--commands)
    (cl-flet ((drop (k)
                (push (cons k (cons (gethash k romacs-agent-service--commands)
                                    (gethash k romacs-agent-service--commands-json)))
                      dropped)
                (remhash k romacs-agent-service--commands)
                (remhash k romacs-agent-service--commands-json)))
      (mapc #'drop expired)
      (let ((excess (- (hash-table-count romacs-agent-service--commands-json) romacs-agent-service--command-most)))
        (cond ((and (= excess 1) oldest-key) (drop oldest-key))
              ((> excess 1)
               (let ((ordered nil))
                 (maphash (lambda (k v) (push (cons k (cadr v)) ordered)) romacs-agent-service--commands)
                 (dolist (d (nthcdr romacs-agent-service--command-most (sort ordered (lambda (a b) (> (cdr a) (cdr b))))))
                   (drop (car d))))))))
    dropped))

(defun romacs-agent-service--commands-flush (before)
  "Flush `romacs-agent-service--commands' from memory to `service-commands.json'.
Drops expired entries older than BEFORE and caps at
`romacs-agent-service--command-most'.  Return `(ok t)' or `(error ERR)'."
  (let ((dropped nil) (written nil))
    (unwind-protect
        (condition-case err
            (progn
              (romacs-agent-store--require-owner)
              (setq dropped (romacs-agent-service--commands-evict before))
              (let ((file (romacs-agent-service--commands-file)))
                (make-directory (file-name-directory file) t)
                (romacs-agent--write-json
                 file (cons :raw (concat "{" (string-join (hash-table-values romacs-agent-service--commands-json) ",") "}")))
                (setq romacs-agent-service--commands-empty (zerop (hash-table-count romacs-agent-service--commands))
                      written t)
                '(ok t)))
          (error (list 'error err)))
      (unless written
        (dolist (e dropped)
          (when (cadr e) (puthash (car e) (cadr e) romacs-agent-service--commands))
          (when (cddr e) (puthash (car e) (cddr e) romacs-agent-service--commands-json)))))))

(defun romacs-agent-service--commands-ingest (key digest outcome at)
  "Insert KEY into in-memory command tables."
  (puthash key (cons digest (cons at outcome)) romacs-agent-service--commands)
  (puthash key (romacs-agent-service--command-json-entry key digest outcome at)
           romacs-agent-service--commands-json))

(defun romacs-agent-service--commands-read-file (file before)
  "Ingest unexpired entries (at >= BEFORE) from JSON FILE into memory."
  (let ((raw (romacs-agent--read-json file)))
    (when (hash-table-p raw)
      (maphash (lambda (key entry)
                 (when (hash-table-p entry)
                   (let ((digest (gethash "digest" entry))
                         (outcome (gethash "outcome" entry))
                         (at (gethash "at" entry)))
                     (when (and (stringp digest) (stringp outcome) (numberp at) (>= at before))
                       (romacs-agent-service--commands-ingest key digest outcome at)))))
               raw))))

(defun romacs-agent-service--legacy-commands (file before)
  "Load unexpired rows from legacy SQLite `commands' table (leaving it untouched).
Acquires ownership first, re-checks FILE under ownership, and signals on a
legacy DB read error so the table remains unloaded and migration retries later."
  (when (file-attributes (romacs-agent-store--file))
    (let ((owned (romacs-agent-store--ensure-owner)))
      (if (file-exists-p file)
          (romacs-agent-service--commands-read-file file before)
        (let ((loaded nil))
          (pcase-dolist (`(,key ,digest ,outcome ,at)
                         (romacs-agent-store--legacy-rows
                          "commands" "select key, digest, outcome, at from commands where at >= ?"
                          (list before)))
            (when (and (stringp key) (stringp digest) (stringp outcome) (numberp at))
              (romacs-agent-service--commands-ingest key digest outcome at)
              (setq loaded t)))
          (when (and loaded owned)
            (romacs-agent-service--commands-flush before)))))))

(defun romacs-agent-service--commands-load ()
  "Load `service-commands.json' (or legacy SQLite `commands') into memory once.
On read error, leaves the table unloaded so admission is refused and retried."
  (let ((root (romacs-agent--state-root)))
    (unless (and (equal (car-safe romacs-agent-service--commands-root) root)
                 (eq (cdr-safe romacs-agent-service--commands-root) romacs-agent-service--commands)
                 (or (> (hash-table-count romacs-agent-service--commands) 0)
                     romacs-agent-service--commands-empty))
      (clrhash romacs-agent-service--commands-json)
      (let ((before (- (float-time) romacs-agent-service--command-life))
            (file (romacs-agent-service--commands-file)))
        (if (file-exists-p file)
            (romacs-agent-service--commands-read-file file before)
          (romacs-agent-service--legacy-commands file before)))
      (setq romacs-agent-service--commands-root (cons root romacs-agent-service--commands)
            romacs-agent-service--commands-empty (zerop (hash-table-count romacs-agent-service--commands))))))

(defun romacs-agent-service--command-put (key digest outcome at)
  "Update KEY in memory and flush `service-commands.json' from memory."
  (romacs-agent-service--commands-load)
  (let* ((prev-cmd (gethash key romacs-agent-service--commands))
         (prev-at (and prev-cmd (cadr prev-cmd)))
         (waiting (and prev-cmd (eq (car-safe (cddr prev-cmd)) 'waiting)))
         (prev-json (gethash key romacs-agent-service--commands-json)))
    (if waiting
        (setcar (cdr prev-cmd) at)
      (puthash key (cons digest (cons at outcome)) romacs-agent-service--commands))
    (puthash key (romacs-agent-service--command-json-entry key digest outcome at)
             romacs-agent-service--commands-json)
    (let ((written (romacs-agent-service--commands-flush (- at romacs-agent-service--command-life))))
      (unless (equal written '(ok t))
        (cond (waiting (setcar (cdr prev-cmd) prev-at))
              (prev-cmd (puthash key prev-cmd romacs-agent-service--commands))
              (t (remhash key romacs-agent-service--commands)))
        (if prev-json (puthash key prev-json romacs-agent-service--commands-json)
          (remhash key romacs-agent-service--commands-json)))
      written)))

(defvar romacs-agent-service--progress nil
  "While a command's effect runs, a function keeping what it reached, a
result's table: a repeat after the service stops gets that.")

(defun romacs-agent-service--ordered-json (value)
  "Return JSON VALUE with its object keys in a stable order."
  (cond ((hash-table-p value)
         (let ((ordered (make-hash-table :test #'equal)))
           (dolist (key (sort (hash-table-keys value) #'string<))
             (puthash key (romacs-agent-service--ordered-json (gethash key value)) ordered))
           ordered))
        ((vectorp value) (vconcat (mapcar #'romacs-agent-service--ordered-json value)))
        (t value)))

(defun romacs-agent-service--command-digests (method params)
  "Return the current and legacy digests of METHOD with PARAMS, ignoring cid."
  (let ((arguments (copy-hash-table params)))
    (remhash "cid" arguments)
    (list (concat "v2:" (secure-hash 'sha1
                                    (concat method " " (json-serialize (romacs-agent-service--ordered-json arguments)))))
          (secure-hash 'sha1 (concat method " " (json-serialize arguments))))))

(defun romacs-agent-service--command-finish (key entry result &optional kept-at outcome)
  "Reply to ENTRY's waiting calls with RESULT, keeping OUTCOME at KEPT-AT."
  (let ((waiting (cdr (cddr entry))))
    (if outcome
        (setcdr entry (cons kept-at outcome))
      (remhash key romacs-agent-service--commands))
    (dolist (respond waiting) (funcall respond result))))

(defun romacs-agent-service--command-run (key digest effect finish)
  "Run admitted command EFFECT, then keep its result before calling FINISH."
  (cl-flet ((complete (result)
              (let* ((json (json-serialize (if (eq (car-safe result) 'error)
                                               (romacs-agent-rpc-object "refused" (vconcat (cdr result)))
                                             result)))
                     (at (float-time))
                     (written (romacs-agent-service--command-put key digest json at)))
                (if (equal written '(ok t))
                    (funcall finish result at json)
                  (funcall finish '(error -32018 "not-kept" "How the command ended was not kept: it may have taken effect")
                           at "{\"state\":\"unknown\"}")))))
    (condition-case err
        (let* ((romacs-agent-service--progress
                (lambda (outcome &optional done)
                  (let ((written (romacs-agent-service--command-put key digest (json-serialize outcome) (float-time))))
                    (when done (funcall done written)))))
               (result (funcall effect)))
          (if (functionp result)
              (funcall result (lambda (result) (complete result)))
            (complete result)))
      ((romacs-agent-service-error error quit)
       (complete (if (eq (car err) 'romacs-agent-service-error)
                     (list 'error (nth 1 err) (nth 2 err) (nth 3 err))
                   (list 'error -32603 "internal" (error-message-string err))))))))

(defun romacs-agent-service--command-admit (key digests effect respond)
  "Keep one admission by KEY before running EFFECT, then call RESPOND.
DIGESTS includes the legacy digest for rows written by an older service."
  (condition-case err
      (progn
        (romacs-agent-service--commands-load)
        (let* ((digest (car digests))
               (at (float-time))
               (before (- at romacs-agent-service--command-life))
               (existing (gethash key romacs-agent-service--commands))
               (entry (list digest at 'waiting respond))
               (finish (lambda (result &optional kept-at outcome)
                         (romacs-agent-service--command-finish key entry result kept-at outcome))))
          (cond
           ((and existing (>= (cadr existing) before) (not (eq (car-safe (cddr existing)) 'waiting)))
            (if (member (car existing) digests)
                (funcall respond (romacs-agent-service--kept-result (cddr existing)))
              (funcall respond '(error -32015 "cid-conflict" "This cid named another command"))))
           (t
            (puthash key entry romacs-agent-service--commands)
            (puthash key (romacs-agent-service--command-json-entry key digest "{\"state\":\"unknown\"}" at)
                     romacs-agent-service--commands-json)
            (if (equal (romacs-agent-service--commands-flush before) '(ok t))
                (romacs-agent-service--command-run key digest effect finish)
              (remhash key romacs-agent-service--commands-json)
              (funcall finish '(error -32603 "internal" "The command was not kept: not run")))))))
    (error
     (funcall respond (list 'error -32603 "internal"
                            (format "The command ledger could not be read: %s" (error-message-string err)))))))

(defun romacs-agent-service--peer-key (peer)
  "Who PEER is, as its commands and drafts are kept: its login and its
client's instance."
  (let ((identity (romacs-agent-service--peer-identity peer)))
    (format "%s %s" (or (and (hash-table-p identity) (gethash "login" identity)) "")
            (or (romacs-agent-service--peer-instance peer) ""))))

(defun romacs-agent-service--command (rpc method params effect)
  "Run METHOD with PARAMS once for RPC's peer and the client's cid.
A matching repeat gets the kept result or waits for the original reply.
A different call with the same cid gets cid-conflict.  Run EFFECT only
after admission is kept, even if the service lost the original result."
  (let* ((peer (romacs-agent-rpc-data rpc)) (cid (gethash "cid" params)))
    (unless (stringp cid) (romacs-agent-service--fail -32602 "bad-params" "A command carries its cid"))
    (let* ((key (concat (romacs-agent-service--peer-key peer) " " cid))
           (digests (romacs-agent-service--command-digests method params))
           (load-err nil)
           (kept (condition-case err (romacs-agent-service--kept key)
                   (error (setq load-err err) nil))))
      (cond
       (load-err
        (lambda (respond)
          (funcall respond (list 'error -32603 "internal"
                                 (format "The command ledger could not be read: %s"
                                         (error-message-string load-err))))))
       ((and kept (not (member (car kept) digests)))
        (romacs-agent-service--fail -32015 "cid-conflict" "This cid named another command"))
       ((and kept (eq (car-safe (cddr kept)) 'waiting))
        (lambda (respond) (setcdr (cddr kept) (cons respond (cdr (cddr kept))))))
       (kept (let ((result (romacs-agent-service--kept-result (cddr kept))))
               (if (eq (car-safe result) 'error) (apply #'romacs-agent-service--fail (cdr result)) result)))
       (t (lambda (respond) (romacs-agent-service--command-admit key digests effect respond)))))))

(defun romacs-agent-service--kept-result (json)
  "The result JSON, a kept command's, says: unknown when it says none,
\(error CODE KIND MESSAGE) when it was refused.  A start kept queued is
its session's as it is now: run, refused, or queued still."
  (let ((result (ignore-errors (json-parse-string json :null-object :null :false-object :false))))
    (cond ((null result) (romacs-agent-rpc-object "state" "unknown"))
          ((vectorp (gethash "refused" result)) (cons 'error (append (gethash "refused" result) nil)))
          ((and (equal (gethash "state" result) "queued") (stringp (gethash "id" result)))
           (let ((session (romacs-agent-loaded (gethash "id" result))))
             (pcase (and session (romacs-agent-service--launch-state session))
               ((or 'nil 'waiting) result)
               (outcome outcome))))
          (t result))))

(defun romacs-agent-service--kept (key)
  "The command KEY names as it is kept, (DIGEST TIME . OUTCOME), within its
life: served from the authoritative in-memory table (loaded once)."
  (romacs-agent-service--commands-load)
  (let ((kept (gethash key romacs-agent-service--commands)))
    (if (and kept (> (- (float-time) (cadr kept)) romacs-agent-service--command-life))
        (progn
          (remhash key romacs-agent-service--commands)
          (remhash key romacs-agent-service--commands-json)
          nil)
      kept)))

(defun romacs-agent-service--commands-prune ()
  "Let go of the commands past their life, and of all but the newest
`romacs-agent-service--command-most': at idle, never per command."
  (when (ignore-errors (romacs-agent-service--commands-load) t)
    (let ((before (- (float-time) romacs-agent-service--command-life))
          (count (hash-table-count romacs-agent-service--commands)))
      (when (and (> count 0) (romacs-agent-store--ensure-owner))
        (romacs-agent-service--commands-flush before)))))

(defun romacs-agent-service--live-session (params)
  "The session PARAMS name by id, loaded to act on: unknown-session when
there is none."
  (let ((id (gethash "id" params)))
    (or (and (stringp id) (romacs-agent-get id))
        (romacs-agent-service--fail -32010 "unknown-session" "No such session"))))

(defun romacs-agent-service--submitted (answer)
  "The result of `agents/send' for ANSWER, `romacs-agent-submit''s: its
state, queued with its place in the queue while it waits, written, or
unconfirmed (its line cut short as it went: it goes no second time); a
refusal as the protocol's error for its reason
\(`romacs-agent-submit-refusals')."
  (cond ((plist-get answer :reason)
         (append (list 'error) (or (cdr (assq (plist-get answer :reason) romacs-agent-submit-refusals))
                                   (cdr (assq 'owner-unavailable romacs-agent-submit-refusals)))
                 (list (plist-get answer :message))))
        ((eq (plist-get answer :status) 'unconfirmed) (romacs-agent-rpc-object "state" "unconfirmed"))
        ((plist-get answer :queued) (romacs-agent-rpc-object "state" "queued" "queued" (plist-get answer :queued)))
        ;; A slash command ran: what it said goes with it.
        ((plist-get answer :command)
         (apply #'romacs-agent-rpc-object "state" "written" "command" (plist-get answer :command)
                (and (plist-get answer :message) (list "message" (plist-get answer :message)))))
        (t (romacs-agent-rpc-object "state" "written"))))

(defun romacs-agent-service--send (rpc params)
  "`agents/send': the user's TEXT to session ID, MODE now (into the turn
under way, when one runs), steer (the same), next (once it ends) or
interrupt (first of what waits, the turn under way interrupted), as
`romacs-agent-submit' admits a draft, under its DRAFTID (a fresh one
when it names none) kept per caller: a draft sent again under its id is
sent once while this editor runs."
  (romacs-agent-service--command
   rpc "agents/send" params
   (lambda ()
     (let ((scope (romacs-agent-service--peer-key (romacs-agent-rpc-data rpc)))
           (images (gethash "images" params)))
       (lambda (respond)
         (romacs-agent--submit-draft
          scope (gethash "id" params)
          (list :draft-id (gethash "draftId" params (romacs-agent--uuid))
                :kind (cdr (assoc (gethash "mode" params) romacs-agent-submit-modes))
                :text (gethash "text" params) :attachments (if (vectorp images) (append images nil) images))
          (lambda (answer) (funcall respond (romacs-agent-service--submitted answer)))))))))

(defun romacs-agent-service--interrupt (rpc params)
  "`agents/interrupt': session ID's turn under way interrupted."
  (romacs-agent-service--command
   rpc "agents/interrupt" params
   (lambda ()
     (condition-case err
         (progn (romacs-agent-interrupt (romacs-agent-service--live-session params))
                (romacs-agent-rpc-object "state" "written"))
       (user-error (romacs-agent-service--fail -32012 "not-live" (error-message-string err)))))))

(defun romacs-agent-service--selection (session params)
  "What `agents/select''s PARAMS ask SESSION to run on, (PROVIDER MODEL
EFFORT): each one named, else as SESSION runs now; under another account
than its own, that account's own model and effort where none is named."
  (let* ((named (lambda (key) (let ((value (gethash key params))) (and (stringp value) (not (string-empty-p value)) value))))
         (wanted (romacs-agent--wanted session))
         (provider (or (funcall named "provider") (plist-get wanted :provider)))
         (own (equal provider (plist-get wanted :provider))))
    (list provider (or (funcall named "model") (and own (plist-get wanted :model)))
          (or (funcall named "effort") (and own (plist-get wanted :effort))))))

(defun romacs-agent-service--select (rpc params)
  "`agents/select': session ID run on MODEL at EFFORT under PROVIDER
\(`romacs-agent-service--selection'): within its harness from its next turn
on, another harness's in a new conversation briefed on this one, now when
it is idle, else once its turn ends (`romacs-agent-run-on').  Its state:
written, queued while a harness switch waits for the turn's end, or
unchanged when it runs on that already."
  (romacs-agent-service--command
   rpc "agents/select" params
   (lambda ()
     (let ((session (romacs-agent-service--live-session params)))
       (condition-case err
           (romacs-agent-rpc-object
            "state" (pcase (apply #'romacs-agent-run-on session
                                  (append (romacs-agent-service--selection session params)
                                          ;; A switch failing later is said in its chat.
                                          (list nil (romacs-agent-renew--told session "Switch"))))
                      ('nil "unchanged") ('soon "queued") (_ "written")))
         (user-error (romacs-agent-service--fail -32602 "bad-params" (error-message-string err))))))))

(defun romacs-agent-service--settle (rpc params)
  "`agents/settle': settle session ID when ON is true, else bring it back,
loaded or not, as the board does (`romacs-agent-settle-recorded').  Its
state: applied, or unknown when there is no such session; and the
list's revision once its row is made again."
  (romacs-agent-service--command
   rpc "agents/settle" params
   (lambda ()
     (let ((id (gethash "id" params)) (on (gethash "on" params)))
       (unless (and (stringp id) (memq on '(t :false)))
         (romacs-agent-service--fail -32602 "bad-params" "Settle takes an id and on, true or false"))
       (let ((applied (romacs-agent-settle-recorded id (eq on :false))))
         (when applied
           (push id romacs-agent-service--dirty)
           (romacs-agent-service--refresh))
         (romacs-agent-rpc-object "state" (if applied "applied" "unknown")
                                  "revision" (romacs-agent-service--list-revision romacs-agent-service--list)))))))

(defun romacs-agent-service--rename (rpc params)
  "`agents/rename': name session ID TITLE (`romacs-agent-rename').
Its state: applied, or unknown when there is no such session; and the
list's revision once its row is made again."
  (romacs-agent-service--command
   rpc "agents/rename" params
   (lambda ()
     (let* ((id (gethash "id" params))
            (raw (gethash "title" params))
            (title (and (stringp raw) (string-trim raw))))
       (unless (and (stringp id) title (not (string-empty-p title)))
         (romacs-agent-service--fail -32602 "bad-params" "Rename takes an id and a non-empty title"))
       (let ((applied (and (romacs-agent-get id)
                           (progn (romacs-agent-rename id title) t))))
         (when applied
           (push id romacs-agent-service--dirty)
           (romacs-agent-service--refresh))
         (romacs-agent-rpc-object "state" (if applied "applied" "unknown")
                                  "revision" (romacs-agent-service--list-revision romacs-agent-service--list)))))))

(defun romacs-agent-service--asked-by (session handle)
  "The harness's id of what SESSION waits on that HANDLE (a table) names,
and its approval event, or nil."
  (let ((found nil))
    (maphash (lambda (id asked)
               (let ((own (romacs-agent-service--request-handle asked)))
                 (when (and (equal (gethash "id" own) (gethash "id" handle)) (equal (gethash "run" own) (gethash "run" handle)))
                   (setq found (cons id (romacs-agent-service--request-event asked))))))
             (romacs-agent-service--requests session))
    found))

(defun romacs-agent-service--given-answers (event answers)
  "ANSWERS, a table of question id to {options, text}, as the harness
takes them for EVENT's questions: ((QUESTION . ANSWER) ...)."
  (cl-loop for (text . props) in (plist-get event :questions) for q from 1
           for given = (and (hash-table-p answers) (gethash (format "q%d" q) answers))
           when (hash-table-p given)
           collect (cons text (string-join
                               (append (cl-loop for option across (or (gethash "options" given) [])
                                                for index = (and (stringp option) (string-prefix-p "o" option)
                                                                 (string-to-number (substring option 1)))
                                                for label = (and index (> index 0) (nth (1- index) (plist-get props :options)))
                                                when label collect label)
                                       (let ((free (gethash "text" given))) (and (stringp free) (list free))))
                               ", "))))

(defun romacs-agent-service--actor (rpc)
  "RPC's caller as the actor answering (`romacs-agent-respond'): its user,
its login and its client's instance as it said them."
  (let* ((peer (romacs-agent-rpc-data rpc)) (identity (romacs-agent-service--peer-identity peer)))
    (list :kind 'user
          :login (let ((login (and (hash-table-p identity) (gethash "login" identity)))) (and (stringp login) login))
          :client (romacs-agent-service--peer-instance peer))))

(defun romacs-agent-service--answer-request (rpc params)
  "`agents/answer': session ID's request HANDLE answered: DECISION allow
or deny, SCOPE once or session, REASON told the agent when it denies,
ANSWERS to its questions.  A request is answered once
\(`romacs-agent-respond'): a second answer, a policy's too, finds it gone."
  (romacs-agent-service--command
   rpc "agents/answer" params
   (lambda ()
     (let* ((session (romacs-agent-service--live-session params)) (handle (gethash "handle" params))
            (decision (gethash "decision" params)) (scope (gethash "scope" params)) (reason (gethash "reason" params))
            (asked (and (hash-table-p handle) (romacs-agent-service--asked-by session handle))))
       (unless (member decision '("allow" "deny"))
         (romacs-agent-service--fail -32602 "bad-params" "decision allow or deny"))
       (unless asked
         (romacs-agent-service--fail -32011 "request-gone" "That request is answered, settled or gone"))
       (condition-case err
           (progn
             (romacs-agent-respond
              session (car asked)
              (and (equal decision "allow")
                   (let ((answers (romacs-agent-service--given-answers (cdr asked) (gethash "answers" params))))
                     (cond (answers (list :answers answers)) ((equal scope "session") (list :always t)) (t t))))
              (and (stringp reason) reason) (romacs-agent-service--actor rpc))
             (romacs-agent-rpc-object "state" "written"))
         (user-error (romacs-agent-service--fail -32011 "request-gone" (error-message-string err)))
         (error (romacs-agent-service--fail -32012 "not-live" (error-message-string err))))))))

;;; Starting sessions

(defun romacs-agent-service--start (rpc params)
  "`agents/start': a session started in directory CWD under PROVIDER
\(an instance's name; the default by default), with MODEL, EFFORT,
TITLE and PARENT when given, sent PROMPT when given.  Its host runs in a
unit of its own, never untracked.  Its id is kept once it is made, so a
repeat after the service stops names it."
  (romacs-agent-service--command
   rpc "agents/start" params
   (lambda ()
     (let* ((get (lambda (key) (let ((value (gethash key params))) (and (stringp value) (not (string-empty-p value)) value))))
            (cwd (funcall get "cwd")) (progress romacs-agent-service--progress))
       (unless (and cwd (file-name-absolute-p cwd) (file-directory-p cwd))
         (romacs-agent-service--fail -32602 "bad-params" "cwd, a directory on the agents' host"))
       ;; Its id made, and kept, before anything of it is: a repeat after a
       ;; stop names it, whatever came of its start.
       (let ((id (romacs-agent--uuid)))
         (lambda (finish)
           (funcall progress (romacs-agent-rpc-object "state" "unknown" "id" id "milestone" "allocated")
                    (lambda (answer)
                      (let ((result
                               (if (not (equal answer '(ok t)))
                                   (list 'error -32603 "internal" "Its id was not kept: not started")
                                 (condition-case err
                                     (let ((session (romacs-agent-start
                                                     cwd (funcall get "prompt") (funcall get "title") (funcall get "provider")
                                                     (append (list :id id :tracked t)
                                                             (and (funcall get "model") (list :model (funcall get "model")))
                                                             (and (funcall get "effort") (list :effort (funcall get "effort")))
                                                             (and (funcall get "parent") (list :parent (funcall get "parent")))))))
                                       ;; Its host started, or waited for: answered as its
                                       ;; launch comes out.
                                       (romacs-agent-service--launched session finish (+ (float-time) romacs-agent-start-deadline))
                                       'later)
                                   (user-error (list 'error -32602 "bad-params" (error-message-string err)))
                                   ((error quit) (list 'error -32603 "internal" (error-message-string err)))))))
                        (unless (eq result 'later) (funcall finish result)))))))))))

(defun romacs-agent-service--launched (session finish deadline)
  "Call FINISH with how SESSION's start came out: written once its host
runs (a per-turn session's at once), refused once it is unstarted, still
queued at DEADLINE (a repeat then reads it again,
`romacs-agent-service--kept-result')."
  (pcase (romacs-agent-service--launch-state session)
    ('waiting
     (if (> (float-time) deadline)
         (funcall finish (romacs-agent-rpc-object "state" "queued" "id" (romacs-agent-id session)))
       (run-at-time 0.2 nil #'romacs-agent-service--launched session finish deadline)))
    (outcome (funcall finish outcome))))

(defun romacs-agent-service--launch-state (session)
  "How SESSION's start comes out: written, refused, or `waiting'."
  (let ((id (romacs-agent-id session)))
    (cond ((or (romacs-agent-unit session) (romacs-agent--per-turn-p session))
           (romacs-agent-rpc-object "state" "written" "id" id))
          ((memq (romacs-agent-state session) '(unstarted ended))
           (list 'error -32012 "not-live"
                 (format "Session %s did not start: %s" id (or (romacs-agent-reply session) "its host did not"))))
          (t 'waiting))))



(defun romacs-agent-service--projects-list (_rpc _params)
  "`agents/projects.list': each project sessions worked in, newest first."
  (romacs-agent-service--catch-up)
  (romacs-agent-service-catalog-projects (romacs-agent-service--list-rows romacs-agent-service--list)))

(defun romacs-agent-service--providers-list (_rpc _params)
  "`agents/providers.list': enabled instances and the models they offer."
  (romacs-agent-service-catalog-providers))

;;; Pending requests

(cl-defstruct (romacs-agent-service--request (:constructor romacs-agent-service--request-make)
                                             (:copier nil))
  "An approval's immutable RAW value, decoded EVENT, and bounded WIRE request."
  raw event wire)

(defun romacs-agent-service--request-project (session id raw events)
  "Project SESSION's approval ID with RAW content and any live EVENTS."
  (let* ((live (cl-find-if (lambda (event)
                            (and (eq (plist-get event :type) 'approval)
                                 (equal (plist-get event :request-id) id)))
                          events))
         (event (car (romacs-agent-service--asked
                      session (list (or live (romacs-agent-request-event session id raw)))))))
    (romacs-agent-service--request-make
     :raw raw :event event
     :wire (romacs-agent-service--bounded-request (romacs-agent-wire-request event)))))

(defun romacs-agent-service--request-kept (kept id raw)
  "The projection in KEPT of the approval ID with unchanged RAW content."
  (when-let* ((kept) (request (gethash id kept))
              ((eq raw (romacs-agent-service--request-raw request))))
    request))

(defun romacs-agent-service--requests (session &optional events kept)
  "Project SESSION's pending approvals, reusing the unchanged entries in KEPT.
Use EVENTS' own approval when available, with its time."
  (let* ((approvals (romacs-agent-approvals session))
         (unchanged (and kept (= (hash-table-count kept) (hash-table-count approvals))
                         (cl-loop for id being the hash-keys in approvals using (hash-values raw)
                                  always (romacs-agent-service--request-kept kept id raw)))))
    (if unchanged kept
      (let ((requests (make-hash-table :test #'equal)))
        (maphash (lambda (id raw)
                   (puthash id (or (romacs-agent-service--request-kept kept id raw)
                                   (romacs-agent-service--request-project session id raw events))
                            requests))
                 approvals)
        requests))))

(defun romacs-agent-service--bounded-request (request)
  "REQUEST as sent, within one message's limit: its strings cut as an
event's are, the cuts named under `truncated'; still over, its handle,
kind and since alone, `oversize'."
  (or (cl-loop for limit in (list romacs-agent-service--string-limit 8192 1024)
               for cut = (list nil)
               for sent = (romacs-agent-service--cut request limit cut "")
               when (car cut)
               do (let ((lengths (make-hash-table :test #'equal)))
                    (pcase-dolist (`(,path . ,bytes) (car cut)) (puthash path bytes lengths))
                    (puthash "truncated" lengths sent))
               when (ignore-errors (<= (string-bytes (json-serialize sent)) romacs-agent-service--unit-limit))
               return sent)
      (romacs-agent-rpc-object "handle" (gethash "handle" request) "kind" (gethash "kind" request)
                               "since" (gethash "since" request) "oversize" t)))

(defun romacs-agent-service--pending-page (rpc state)
  "STATE's requests, its :rest, as one reply's pending: whole requests
within a unit's budget, at least one, and a token continuing it."
  (let ((budget romacs-agent-service--unit-budget) (rest (plist-get state :rest)) (taken nil) (first t))
    (while (and rest (let ((bytes (string-bytes (json-serialize (car rest)))))
                       (when (or first (<= bytes budget)) (setq budget (- budget bytes) first nil) t)))
      (push (pop rest) taken))
    (romacs-agent-rpc-object
     "pending" (vconcat (nreverse taken))
     "more" (if rest (romacs-agent-service--token rpc (list :page #'romacs-agent-service--pending-page :rest rest)) :null))))

(defun romacs-agent-service--resolution (session id events)
  "How SESSION's request ID left, as EVENTS, the record unit it left in,
say, and who answered it, its note's (kept since it came):
`pending.resolved''s params but the session's and its revision's."
  (let ((answered (cl-find-if (lambda (event) (and (eq (plist-get event :type) 'answered) (equal (plist-get event :request-id) id)))
                              events))
        (attributed (or (cl-find-if (lambda (event) (and (eq (plist-get event :type) 'attributed) (equal (plist-get event :request-id) id)))
                                    events)
                        (gethash (cons (romacs-agent-id session) id) romacs-agent-service--attributed))))
    (romacs-agent-rpc-object
     "how" (cond ((and answered (plist-get answered :behavior)) "answered")
                 (answered "harness")
                 ((cl-find 'exit events :key (lambda (event) (plist-get event :type))) "exit")
                 ((cl-find 'done events :key (lambda (event) (plist-get event :type))) "turn-end")
                 (t "harness"))
     "actor" (let ((actor (plist-get attributed :actor)))
               ;; Who answered as recorded, else who settled it.
               (romacs-agent-rpc-object "kind" (cond ((plist-get actor :kind))
                                                     ((null answered) "harness")
                                                     ((plist-get answered :behavior) "unknown")
                                                     (t "harness"))
                                        "login" (or (plist-get actor :login) :null)
                                        "client" (or (plist-get actor :client) :null)))
     "decision" (or (plist-get attributed :decision) (plist-get answered :behavior) :null)
     "scope" (or (plist-get attributed :scope) :null)
     "reason" (or (plist-get attributed :reason) :null)
     "answers" (or (plist-get attributed :answers) (plist-get answered :answers) :null))))

(defun romacs-agent-service--request-handle (request)
  "The wire handle of a projected REQUEST."
  (gethash "handle" (romacs-agent-service--request-wire request)))

(defun romacs-agent-service--pending-changed (rpc subscription session now events)
  "Tell RPC what changed from SUBSCRIPTION's pending requests to NOW.
SESSION and EVENTS, if any, describe how a request was resolved."
  (let ((known (romacs-agent-service--subscription-pending subscription))
        (id (romacs-agent-id session)))
    (unless (eq known now)
      (maphash (lambda (harness-id asked)
                 (let ((next (gethash harness-id now))
                       (handle (romacs-agent-service--request-handle asked)))
                   (when (or (null next)
                             (not (equal (gethash "run" handle)
                                         (gethash "run" (romacs-agent-service--request-handle next)))))
                     (let ((params (romacs-agent-service--resolution session harness-id events)))
                       (puthash "handle" handle params)
                       (romacs-agent-service--notify rpc subscription id "agents/pending.resolved" params)))))
               known)
      (maphash (lambda (harness-id asked)
                 (unless (romacs-agent-service--request-kept known harness-id (romacs-agent-service--request-raw asked))
                   (romacs-agent-service--notify
                    rpc subscription id "agents/pending.added"
                    (romacs-agent-rpc-object "request" (romacs-agent-service--request-wire asked)))))
               now)
      (setf (romacs-agent-service--subscription-pending subscription) now))))

(defun romacs-agent-service--loaded (session _manifest)
  "SESSION is loaded, its records folded to its seq with no events raised
\(a worker's fold, a journal read with no supervisor): each subscription
whose cutoff is behind is sent that gap at once, an event of no events.
It reads nothing."
  (when-let* ((id (romacs-agent-id session))
              (seq (romacs-agent-seq session))
              ((integerp seq))
              (subscriptions (romacs-agent-service--subscriptions id))
              (pending (romacs-agent-service--requests
                        session nil (romacs-agent-service--subscription-pending (cdar subscriptions)))))
    (pcase-dolist (`(,rpc . ,subscription) subscriptions)
      (let ((cutoff (romacs-agent-service--subscription-cutoff subscription)))
        (when (> seq cutoff)
          (romacs-agent-service--send-unit rpc subscription id seq [] (cons cutoff seq)))
        ;; A fold may reach a request kept by the open's cursor only now.
        (romacs-agent-service--pending-changed rpc subscription session pending nil)))))

(defun romacs-agent-service--row-changed (row)
  "Tell the subscribers of ROW's session its row."
  (let ((id (gethash "id" row)))
    (pcase-dolist (`(,rpc . ,subscription) (romacs-agent-service--subscriptions id))
      (romacs-agent-service--notify rpc subscription id "agents/session.changed"
                                    (romacs-agent-rpc-object "row" row)))))

(defun romacs-agent-service--open (rpc params)
  "`agents/session.open': session ID's row and the cursor its live events
follow from, the last record kept; then its subscription made.  It reads:
a session not loaded stays so."
  (romacs-agent-service--catch-up)
  (let* ((id (gethash "id" params))
         (session (and (stringp id) (or (romacs-agent-loaded id) (romacs-agent-index-session id)))))
    (unless session (romacs-agent-service--fail -32010 "unknown-session" "No such session"))
    (let* ((seq (romacs-agent-service--last-seq session))
           (cursor (romacs-agent-service--cursor session seq))
           (reply (romacs-agent-rpc-object
                   "revision" 0 "cursor" cursor
                   "row" (or (gethash id (romacs-agent-service--list-rows romacs-agent-service--list)) :null)
                   "pending" [] "answering" [] "queue" [] "undelivered" [] "more" :null))
           (subscription (romacs-agent-service--subscription-make :cutoff seq)))
      (let* ((requests (romacs-agent-service--requests session))
             (page (romacs-agent-service--pending-page
                    rpc (list :rest (let ((asked nil)) (maphash (lambda (_ each) (push (romacs-agent-service--request-wire each) asked)) requests)
                                         (nreverse asked))))))
        ;; What does not fit the reply comes in pages (`agents/page').
        (puthash "pending" (gethash "pending" page) reply)
        (puthash "more" (gethash "more" page) reply)
        (setf (romacs-agent-service--subscription-pending subscription) requests))
      ;; Made only once its reply is: a reply that fails subscribes nothing.
      (puthash id subscription (romacs-agent-service--peer-open (romacs-agent-rpc-data rpc)))
      reply)))

(defun romacs-agent-service--close (rpc params)
  "`agents/session.close': session ID's subscription let go."
  (let ((id (gethash "id" params)))
    (remhash id (romacs-agent-service--peer-open (romacs-agent-rpc-data rpc)))
    (unless (romacs-agent-service--subscriptions id) (remhash id romacs-agent-service--units))
    (romacs-agent-rpc-object)))

(defun romacs-agent-service--history (rpc params)
  "`agents/session.history': session ID's record units with AFTER < seq
<= UPTO, or, with no AFTER, its last turns up to UPTO."
  (let* ((id (gethash "id" params))
         (upto (gethash "upto" params))
         (after (gethash "after" params))
         (turns (let ((n (gethash "turns" params))) (if (and (integerp n) (> n 0)) (min n 50) 3)))
         (records (let ((n (gethash "records" params)))
                    (if (and (integerp n) (> n 0))
                        (min n romacs-agent-service--records)
                      romacs-agent-service--records)))
         (session (and (stringp id) (or (romacs-agent-loaded id) (romacs-agent-index-session id)))))
    (unless session (romacs-agent-service--fail -32010 "unknown-session" "No such session"))
    (unless (and (integerp upto) (or (null after) (and (integerp after) (<= after upto))))
      (romacs-agent-service--fail -32602 "bad-params" "upto, and after when given, are seqs, after <= upto"))
    (romacs-agent-service-history-read
     rpc
     (list :unit-budget romacs-agent-service--unit-budget
           :live-peer-p (lambda (peer) (and (romacs-agent-rpc-live-p peer) (memq peer romacs-agent-service--peers)))
           :epoch #'romacs-agent-service--epoch
           :adapter #'romacs-agent-service--adapter
           :bounded #'romacs-agent-service--bounded
           :token #'romacs-agent-service--token)
     session upto after turns records)))

(provide 'romacs-agent-service)
;;; romacs-agent-service.el ends here
