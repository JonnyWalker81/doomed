;;; romacs-service-core.el --- Pure state and protocol core for external services  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Pure data types, wire-protocol framing helpers, discovery path logic,
;; and state-machine transitions for `romacs-service'.  No I/O, timers,
;; processes, or global state live in this file.

;;; Code:

(require 'cl-lib)
(require 'subr-x)

(defconst romacs-service-default-message-limit (* 1024 1024)
  "Default maximum byte length of a single NDJSON service frame.")

(defconst romacs-service-default-queue-limit (* 4 1024 1024)
  "Default maximum unsent bytes buffered before closing a stalled peer.")

(defconst romacs-service-default-max-queue 256
  "Default maximum number of outbound requests buffered before `ready'.")

(cl-defstruct (romacs-service-spec (:constructor romacs-service-spec--make) (:copier nil))
  "Configuration for a registered external Romacs service.
Only `romacs-service-set-supervise' changes it after registration."
  name
  description
  socket-name
  socket-option
  socket-env
  program
  program-option
  args
  (supervise 'external)
  (protocol-min 1)
  (protocol-max 1)
  (message-limit romacs-service-default-message-limit)
  (queue-limit romacs-service-default-queue-limit)
  (max-queue romacs-service-default-max-queue)
  (reconnect t)
  (backoff-min 0.5)
  (backoff-max 30.0)
  (handshake-timeout 10.0)
  (request-timeout 30.0)
  on-hello
  on-event
  on-state
  install-hint)

(cl-defstruct (romacs-service-state (:constructor romacs-service-state-make) (:copier romacs-service-state-copy))
  "Pure connection state snapshot for a service instance.
PHASE is one of `stopped', `starting', `connecting', `handshaking',
`configuring', `ready', `reconnecting', or `failed'."
  (phase 'stopped)
  socket
  epoch
  protocol
  protocol-name
  version
  capabilities
  hello
  max-line
  (attempt 0)
  last-error
  connected-at)

;;; Construction and validation

(defun romacs-service-core-check-supervise (mode name)
  "Return supervision MODE of service NAME, nil meaning `external'.
Signal an error unless MODE is `external', `child' or `keeper'."
  (let ((supervise (or mode 'external)))
    (unless (memq supervise '(external child keeper))
      (error "Invalid :supervise mode %S for service %s (expected `external', `child' or `keeper')"
             supervise name))
    supervise))

(defun romacs-service-core-make-spec (name plist)
  "Build a `romacs-service-spec' for symbol NAME from keyword PLIST."
  (unless (and (symbolp name) (not (keywordp name)) (not (null name)))
    (error "Service name must be a non-nil symbol: %S" name))
  (let ((supervise (romacs-service-core-check-supervise (plist-get plist :supervise) name)))
    (romacs-service-spec--make
     :name name
     :description (plist-get plist :description)
     :socket-name (or (plist-get plist :socket-name) (format "%s.sock" name))
     :socket-option (plist-get plist :socket-option)
     :socket-env (plist-get plist :socket-env)
     :program (plist-get plist :program)
     :program-option (plist-get plist :program-option)
     :args (plist-get plist :args)
     :supervise supervise
     :protocol-min (or (plist-get plist :protocol-min) 1)
     :protocol-max (or (plist-get plist :protocol-max) 1)
     :message-limit (or (plist-get plist :message-limit) romacs-service-default-message-limit)
     :queue-limit (or (plist-get plist :queue-limit) romacs-service-default-queue-limit)
     :max-queue (or (plist-get plist :max-queue) romacs-service-default-max-queue)
     :reconnect (if (plist-member plist :reconnect) (plist-get plist :reconnect) t)
     :backoff-min (or (plist-get plist :backoff-min) 0.5)
     :backoff-max (or (plist-get plist :backoff-max) 30.0)
     :handshake-timeout (if (plist-member plist :handshake-timeout)
                            (plist-get plist :handshake-timeout) 10.0)
     :request-timeout (if (plist-member plist :request-timeout)
                          (plist-get plist :request-timeout) 30.0)
     :on-hello (plist-get plist :on-hello)
     :on-event (plist-get plist :on-event)
     :on-state (plist-get plist :on-state)
     :install-hint (plist-get plist :install-hint))))

;;; Path and program discovery

(defun romacs-service-core-socket-dir (runtime-dir uid)
  "Return the private services socket directory for RUNTIME-DIR and UID."
  (if (and (stringp runtime-dir) (not (string-empty-p runtime-dir)))
      (expand-file-name "romacs/services" runtime-dir)
    (expand-file-name "services" (format "/tmp/romacs-%d" uid))))

(defun romacs-service-core-private-ancestors (runtime-dir uid)
  "Return ordered directories that must be user-owned 0700 for RUNTIME-DIR/UID."
  (if (and (stringp runtime-dir) (not (string-empty-p runtime-dir)))
      (list (expand-file-name "romacs" runtime-dir)
            (expand-file-name "romacs/services" runtime-dir))
    (let ((root (format "/tmp/romacs-%d" uid)))
      (list root (expand-file-name "services" root)))))

(defun romacs-service-core-socket-path (spec runtime-dir uid &optional option-val env-val)
  "Resolve SPEC's Unix socket path from OPTION-VAL, ENV-VAL, or default dir.
RUNTIME-DIR and UID determine the default private directory."
  (cond ((and (stringp option-val) (not (string-empty-p option-val)))
         (expand-file-name option-val))
        ((and (stringp env-val) (not (string-empty-p env-val)))
         (expand-file-name env-val))
        (t (expand-file-name (romacs-service-spec-socket-name spec)
                             (romacs-service-core-socket-dir runtime-dir uid)))))

(defun romacs-service-core-program-candidates (spec option-val path-match data-dirs)
  "Return ordered executable candidates for SPEC.
OPTION-VAL comes from a user option, PATH-MATCH from PATH lookup, and
DATA-DIRS from XDG data directories."
  (let ((program (romacs-service-spec-program spec))
        (candidates nil))
    (when (and (stringp option-val) (not (string-empty-p option-val)))
      (push (expand-file-name option-val) candidates))
    (when (and (stringp path-match) (not (string-empty-p path-match)))
      (push path-match candidates))
    (when (and (stringp program) (not (string-empty-p program)))
      (dolist (dir data-dirs)
        (when (and (stringp dir) (not (string-empty-p dir)))
          (push (expand-file-name (concat "romacs/services/" program) dir) candidates))))
    (delete-dups (nreverse candidates))))

(defun romacs-service-core-argv (spec socket)
  "Return argument tail for launching SPEC on SOCKET."
  (let ((args (romacs-service-spec-args spec)))
    (cond ((functionp args) (funcall args socket))
          ((listp args) (or args (list "--socket" socket)))
          (t (list "--socket" socket)))))

;;; Wire protocol: NDJSON / JSON-RPC 2.0 + hello

(defun romacs-service-core-object (&rest pairs)
  "Return a JSON object hash table populated from alternating key-value PAIRS."
  (let ((table (make-hash-table :test #'equal)))
    (cl-loop for (key value) on pairs by #'cddr do (puthash key value table))
    table))

(defun romacs-service-core-encode-line (message limit)
  "Serialize MESSAGE as a single UTF-8 NDJSON line bounded by LIMIT bytes.
Return `(ok . LINE)' or `(error . REASON)'."
  (condition-case err
      (let* ((line (concat (json-serialize message) "\n"))
             (bytes (1- (string-bytes line))))
        (if (> bytes limit)
            (cons 'error (format "Service message of %d bytes exceeds limit %d" bytes limit))
          (cons 'ok line)))
    (error (cons 'error (format "Failed to serialize service message: %s"
                                (error-message-string err))))))

(defun romacs-service-core-encode-request (id method params limit)
  "Encode a JSON-RPC 2.0 request with ID, METHOD, and PARAMS under LIMIT."
  (romacs-service-core-encode-line
   (romacs-service-core-object "jsonrpc" "2.0" "id" id "method" method
                               "params" (or params (romacs-service-core-object)))
   limit))

(defun romacs-service-core-encode-notification (method params limit)
  "Encode a JSON-RPC 2.0 notification for METHOD and PARAMS under LIMIT."
  (romacs-service-core-encode-line
   (romacs-service-core-object "jsonrpc" "2.0" "method" method
                               "params" (or params (romacs-service-core-object)))
   limit))

(defun romacs-service-core-parse-line (line)
  "Decode NDJSON LINE into a hash table, or nil when invalid."
  (when (and (stringp line) (not (string-empty-p line)))
    (let ((decoded (ignore-errors
                     (json-parse-string
                      (if (multibyte-string-p line) line (decode-coding-string line 'utf-8))
                      :object-type 'hash-table :array-type 'list
                      :null-object :null :false-object :false))))
      (and (hash-table-p decoded) decoded))))

(defun romacs-service-core--hello-frame-p (message)
  "Return non-nil when JSON hash table MESSAGE is a service greeting."
  (let ((marker (gethash "hello" message)))
    (or (eq marker t)
        (and (stringp marker) (not (string-empty-p marker)))
        (equal (gethash "method" message) "hello"))))

(defun romacs-service-core--classify-reply (message)
  "Classify MESSAGE as a strict JSON-RPC 2.0 reply, or nil if invalid."
  (let ((id (gethash "id" message :missing))
        (ver (gethash "jsonrpc" message))
        (res (gethash "result" message :missing))
        (err (gethash "error" message :missing)))
    (when (and (equal ver "2.0")
               (or (integerp id) (stringp id)))
      (let ((has-err (not (eq err :missing)))
            (has-res (not (eq res :missing))))
        (cond ((and has-err (not has-res) (hash-table-p err)) (list 'reply id nil err))
              ((and has-res (not has-err)) (list 'reply id t res))
              (t nil))))))

(defun romacs-service-core-classify (message)
  "Classify decoded JSON hash table MESSAGE into a tagged tuple.
Returns `(hello . MSG)', `(reply ID OK PAYLOAD)', `(event METHOD PARAMS)',
or `(unknown . MSG)'."
  (cond ((romacs-service-core--hello-frame-p message)
         (cons 'hello message))
        ((not (eq (gethash "id" message :missing) :missing))
         (or (romacs-service-core--classify-reply message)
             (cons 'unknown message)))
        ((and (stringp (gethash "method" message))
              (not (string-empty-p (gethash "method" message)))
              (let ((ver (gethash "jsonrpc" message :missing)))
                (or (eq ver :missing) (equal ver "2.0"))))
         (list 'event (gethash "method" message) (gethash "params" message)))
        (t (cons 'unknown message))))

(defun romacs-service-core--hello-range (params)
  "Extract `(MIN . MAX)' integer protocol range from hello PARAMS, or nil.
Supports `protocol_min'/`protocol_max', integer `protocol', or `[MAJOR MINOR]'
`version' array as emitted by `romacs-jabber'."
  (let ((proto (gethash "protocol" params))
        (pmin (gethash "protocol_min" params))
        (pmax (gethash "protocol_max" params))
        (ver (gethash "version" params)))
    (cond ((and (integerp pmin) (integerp pmax) (<= pmin pmax)) (cons pmin pmax))
          ((integerp proto) (cons proto proto))
          ((and (listp ver) (= (length ver) 2)
                (integerp (car ver)) (integerp (cadr ver)))
           (cons (car ver) (car ver)))
          (t nil))))

(defun romacs-service-core--hello-version-string (params)
  "Format the version field of hello PARAMS as a string, or nil."
  (let ((ver (gethash "version" params)))
    (cond ((stringp ver) ver)
          ((and (listp ver) (= (length ver) 2)
                (integerp (car ver)) (integerp (cadr ver)))
           (format "%d.%d" (car ver) (cadr ver)))
          (t nil))))

(defun romacs-service-core--hello-max-line (params)
  "Validate optional `max_line'/`max_line_bytes' in hello PARAMS.
Return `(ok . INT-OR-NIL)' or `(error . REASON)'."
  (let ((present (cond ((not (eq (gethash "max_line" params :missing) :missing))
                        (cons t (gethash "max_line" params)))
                       ((not (eq (gethash "max_line_bytes" params :missing) :missing))
                        (cons t (gethash "max_line_bytes" params)))
                       (t (cons nil nil)))))
    (if (not (car present))
        (cons 'ok nil)
      (let ((val (cdr present)))
        (if (and (integerp val) (> val 0))
            (cons 'ok val)
          (cons 'error (format "Service hello has invalid max_line: %S" val)))))))

(defun romacs-service-core-validate-hello (message min-ver max-ver)
  "Validate hello MESSAGE against supported protocol range MIN-VER..MAX-VER.
Return `(ok . PLIST)' or `(error . REASON)'."
  (let* ((params (let ((p (gethash "params" message)))
                   (if (hash-table-p p) p message)))
         (range (romacs-service-core--hello-range params))
         (max-line (romacs-service-core--hello-max-line params))
         (caps (gethash "capabilities" params :missing)))
    (cond
     ((null range)
      (cons 'error "Service hello missing integer protocol version"))
     ((eq (car max-line) 'error) max-line)
     ((and (not (eq caps :missing)) (not (eq caps :null)) (not (listp caps)))
      (cons 'error "Service hello capabilities must be a list"))
     (t
      (let ((hi (min max-ver (cdr range)))
            (lo (max min-ver (car range))))
        (if (> lo hi)
            (cons 'error (format "Incompatible service protocol %d..%d (client supports %d..%d)"
                                 (car range) (cdr range) min-ver max-ver))
          (cons 'ok (list :protocol hi
                          :protocol-name (let ((m (gethash "hello" message)))
                                           (and (stringp m) m))
                          :version (romacs-service-core--hello-version-string params)
                          :epoch (let ((e (gethash "epoch" params))) (and (stringp e) e))
                          :capabilities (if (listp caps) caps nil)
                          :max-line (cdr max-line)
                          :hello params))))))))

;;; Backoff and diagnostics

(defun romacs-service-core-backoff (attempt min-sec max-sec)
  "Return bounded exponential backoff in seconds for zero-based ATTEMPT."
  (let ((factor (expt 2.0 (min (max 0 attempt) 16))))
    (min (float max-sec) (* (float min-sec) factor))))

(defun romacs-service-core-missing-message (spec &optional socket)
  "Format an actionable message explaining that SPEC's service is unavailable."
  (let ((name (romacs-service-spec-name spec))
        (program (romacs-service-spec-program spec))
        (hint (romacs-service-spec-install-hint spec)))
    (string-join
     (delq nil
           (list (format "Service `%s' is not running" name)
                 (and socket (format "socket: %s" socket))
                 (and program (format "program not found: %s" program))
                 hint))
     " — ")))

;;; Pure connection state machine

(defun romacs-service-core--with (state &rest updates)
  "Return a copy of STATE with slot UPDATES applied."
  (let ((next (romacs-service-state-copy state)))
    (cl-loop for (slot val) on updates by #'cddr do
             (pcase slot
               (:phase (setf (romacs-service-state-phase next) val))
               (:socket (setf (romacs-service-state-socket next) val))
               (:epoch (setf (romacs-service-state-epoch next) val))
               (:protocol (setf (romacs-service-state-protocol next) val))
               (:protocol-name (setf (romacs-service-state-protocol-name next) val))
               (:version (setf (romacs-service-state-version next) val))
               (:capabilities (setf (romacs-service-state-capabilities next) val))
               (:hello (setf (romacs-service-state-hello next) val))
               (:max-line (setf (romacs-service-state-max-line next) val))
               (:attempt (setf (romacs-service-state-attempt next) val))
               (:last-error (setf (romacs-service-state-last-error next) val))
               (:connected-at (setf (romacs-service-state-connected-at next) val))))
    next))

(defun romacs-service-core--ordered-effects (old-phase new-phase pre post)
  "Assemble effects so PRE runs, then `notify-state', then POST callbacks."
  (append pre
          (unless (eq old-phase new-phase)
            (list (list 'notify-state old-phase new-phase)))
          post))

(defun romacs-service-core--on-hello (state info spec now)
  "Transition STATE on valid hello INFO under SPEC at timestamp NOW."
  (let ((old (romacs-service-state-phase state)))
    (if (not (memq old '(connecting handshaking)))
        (cons state nil)
      (let* ((gated (functionp (romacs-service-spec-on-hello spec)))
             (next-phase (if gated 'configuring 'ready))
             (next (romacs-service-core--with
                    state
                    :phase next-phase
                    :protocol (plist-get info :protocol)
                    :protocol-name (plist-get info :protocol-name)
                    :version (plist-get info :version)
                    :epoch (plist-get info :epoch)
                    :capabilities (plist-get info :capabilities)
                    :max-line (plist-get info :max-line)
                    :hello (plist-get info :hello)
                    :attempt (if gated (romacs-service-state-attempt state) 0)
                    :last-error nil
                    :connected-at (if gated (romacs-service-state-connected-at state) now)))
             (pre (if gated '((start-handshake-timer)) '((cancel-timers))))
             (post (if gated
                       (list (list 'run-on-hello (plist-get info :hello)))
                     '((flush-queue)))))
        (cons next (romacs-service-core--ordered-effects old next-phase pre post))))))

(defun romacs-service-core--on-disconnect (state reason spec now)
  "Transition STATE on unexpected disconnect REASON under SPEC at NOW."
  (let* ((old (romacs-service-state-phase state))
         (err (list :kind 'disconnected :message (or reason "Service disconnected") :at now)))
    (if (memq old '(stopped failed))
        (cons state nil)
      (if (romacs-service-spec-reconnect spec)
          (let* ((attempt (romacs-service-state-attempt state))
                 (delay (romacs-service-core-backoff
                         attempt
                         (romacs-service-spec-backoff-min spec)
                         (romacs-service-spec-backoff-max spec)))
                 (next (romacs-service-core--with
                        state :phase 'reconnecting :attempt (1+ attempt) :last-error err)))
            (cons next (romacs-service-core--ordered-effects
                        old 'reconnecting
                        (list '(cancel-timers) '(close-socket) (list 'schedule-reconnect delay))
                        (list (list 'fail-pending 'disconnected (plist-get err :message))))))
        (let ((next (romacs-service-core--with state :phase 'failed :last-error err)))
          (cons next (romacs-service-core--ordered-effects
                      old 'failed
                      '((cancel-timers) (close-socket))
                      (list (list 'fail-all 'disconnected (plist-get err :message))))))))))

(defun romacs-service-core--on-fail (state payload now)
  "Transition STATE into `failed' with PAYLOAD at timestamp NOW."
  (let* ((old (romacs-service-state-phase state))
         (kind (or (car-safe payload) 'failed))
         (msg (or (cdr-safe payload) (and (stringp payload) payload) "Service error"))
         (next (romacs-service-core--with
                state :phase 'failed :last-error (list :kind kind :message msg :at now))))
    (cons next (romacs-service-core--ordered-effects
                old 'failed
                '((cancel-timers) (close-socket))
                (list (list 'fail-all kind msg))))))

(defun romacs-service-core-transition (state event spec now)
  "Advance pure service STATE by EVENT under SPEC at timestamp NOW.
Return `(NEXT-STATE . EFFECTS)'."
  (let ((old (romacs-service-state-phase state))
        (tag (car event))
        (payload (cdr event)))
    (pcase tag
      ('connect
       (let ((next (romacs-service-core--with state :phase 'connecting :socket payload :last-error nil)))
         (cons next (romacs-service-core--ordered-effects
                     old 'connecting '((cancel-timers)) '((start-socket))))))
      ('spawn
       (let ((next (romacs-service-core--with state :phase 'starting :socket payload :last-error nil)))
         (cons next (romacs-service-core--ordered-effects
                     old 'starting '((cancel-timers)) '((spawn-service))))))
      ('connected
       (if (not (eq old 'connecting))
           (cons state nil)
         (let ((next (romacs-service-core--with state :phase 'handshaking)))
           (cons next (romacs-service-core--ordered-effects
                       old 'handshaking '((start-handshake-timer)) nil)))))
      ('hello (romacs-service-core--on-hello state payload spec now))
      ('configured
       (if (not (eq old 'configuring))
           (cons state nil)
         (let ((next (romacs-service-core--with state :phase 'ready :attempt 0 :last-error nil :connected-at now)))
           (cons next (romacs-service-core--ordered-effects
                       old 'ready '((cancel-timers)) '((flush-queue)))))))
      ('fail (romacs-service-core--on-fail state payload now))
      ('disconnect (romacs-service-core--on-disconnect state payload spec now))
      ('close
       (let ((next (romacs-service-core--with state :phase 'stopped :attempt 0)))
         (cons next (romacs-service-core--ordered-effects
                     old 'stopped
                     '((cancel-timers) (close-socket))
                     '((fail-all closed "Service closed"))))))
      (_ (cons state nil)))))

(provide 'romacs-service-core)
;;; romacs-service-core.el ends here
