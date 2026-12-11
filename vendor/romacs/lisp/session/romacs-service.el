;;; romacs-service.el --- Shared client, registry, and lifecycle for external services  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Effectful shell over `romacs-service-core' implementing the CONTRACT.md
;; external service boundary: verified private AF_UNIX socket directory
;; (`0700'), non-blocking line-framed NDJSON / JSON-RPC 2.0 transport,
;; `hello' handshake with deadline and optional async `:on-hello' gate,
;; non-blocking session-child or keeper supervision, bounded enqueue-time request
;; deadlines, bounded exponential reconnect, and live registry/activity hooks.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-service-core)
(require 'romacs-service-socket)

(defgroup romacs-service nil
  "External Romacs services over private Unix domain sockets."
  :group 'processes)

(defcustom romacs-service-spawn-retry-delay 0.15
  "Seconds to wait after spawning a supervised service before connecting."
  :type 'number)

(defvar romacs-service-change-hook nil
  "Hook run after a service changes phase.
Each function is called with `(SERVICE OLD-PHASE NEW-PHASE)'.")

(defvar romacs-service-registry-hook nil
  "Hook run after a service is registered or unregistered.
Each function is called with `(ACTION SERVICE)' where ACTION is
`register', `unregister' or `supervise' (a new supervision mode).")

(defvar romacs-service-activity-hook nil
  "Hook run when a service's pending or queued request count changes.
Each function is called with `(SERVICE)'.")

(defvar romacs-service-supervisors nil
  "How each supervision mode starts and stops a daemon: (MODE . OPS).
OPS is a plist of functions of the service: :live-p, :start (given the
argv too), :stop and, optionally, :restart and :leave (stop its daemon as
the service leaves the mode, instead of :stop).  A mode's library adds it;
`romacs-service-keeper' adds `keeper'.")

(defvar romacs-service--registry (make-hash-table :test #'eq)
  "Registered external services, mapping symbol name to `romacs-service' struct.")

(cl-defstruct (romacs-service (:constructor romacs-service--make) (:copier nil))
  "Runtime handle for one registered external service."
  spec
  state
  process
  child-process
  spawn-attempted
  (generation 0)
  (step-seq 0)
  (next-id 0)
  pending
  queue
  reconnect-timer
  handshake-timer
  keeper-handle
  keeper-retired
  keeper-stopping)

;;; Helpers and introspection

(defun romacs-service-object (&rest pairs)
  "Build a JSON object hash table from alternating key-value PAIRS."
  (apply #'romacs-service-core-object pairs))

(defun romacs-service--resolve (name-or-svc)
  "Return the `romacs-service' instance for NAME-OR-SVC, or signal an error."
  (cond ((romacs-service-p name-or-svc) name-or-svc)
        ((symbolp name-or-svc)
         (or (gethash name-or-svc romacs-service--registry)
             (error "Unknown Romacs service: %S" name-or-svc)))
        (t (error "Invalid service designator: %S" name-or-svc))))

(defun romacs-service--option-value (opt)
  "Read user option or function OPT, returning a string or nil."
  (cond ((functionp opt) (funcall opt))
        ((and (symbolp opt) (boundp opt)) (symbol-value opt))
        (t nil)))

(defun romacs-service-socket-path (name-or-svc)
  "Return the resolved Unix socket path for NAME-OR-SVC."
  (let* ((svc (romacs-service--resolve name-or-svc))
         (spec (romacs-service-spec svc))
         (opt-val (romacs-service--option-value (romacs-service-spec-socket-option spec)))
         (env-name (romacs-service-spec-socket-env spec))
         (env-val (and (stringp env-name) (getenv env-name))))
    (cond ((and (stringp opt-val) (not (string-empty-p opt-val))) (expand-file-name opt-val))
          ((and (stringp env-val) (not (string-empty-p env-val))) (expand-file-name env-val))
          (t (expand-file-name (romacs-service-spec-socket-name spec) (romacs-service-socket-dir))))))

(defun romacs-service-find-program (name-or-svc)
  "Find an executable program for NAME-OR-SVC following CONTRACT.md order."
  (let* ((svc (romacs-service--resolve name-or-svc))
         (spec (romacs-service-spec svc))
         (prog (romacs-service-spec-program spec))
         (opt-val (romacs-service--option-value (romacs-service-spec-program-option spec)))
         (path-match (and (stringp prog) (executable-find prog)))
         (xdg-home (or (getenv "XDG_DATA_HOME") (expand-file-name "~/.local/share")))
         (xdg-dirs (split-string (or (getenv "XDG_DATA_DIRS") "/usr/local/share:/usr/share") ":" t))
         (candidates (romacs-service-core-program-candidates spec opt-val path-match (cons xdg-home xdg-dirs))))
    (cl-find-if #'file-executable-p candidates)))

;;; Registry

(defun romacs-service--safe-call (fn &rest args)
  "Call FN with ARGS, demoting any error so transport loops never abort."
  (when (functionp fn)
    (with-demoted-errors "romacs-service callback error: %S"
      (apply fn args))))

(defun romacs-service--notify-registry (action svc)
  "Run `romacs-service-registry-hook' with ACTION and SVC."
  (dolist (fn romacs-service-registry-hook)
    (romacs-service--safe-call fn action svc)))

(defun romacs-service--notify-activity (svc)
  "Run `romacs-service-activity-hook' for SVC when any listener is installed."
  (when romacs-service-activity-hook
    (dolist (fn romacs-service-activity-hook)
      (romacs-service--safe-call fn svc))))

(defun romacs-service--check-supervisor (mode)
  "Return MODE once its supervision library is loaded, else signal an error."
  (unless (or (eq mode 'external) (assq mode romacs-service-supervisors))
    (error "Supervision mode `%s' needs its library: require `romacs-service-%s' first" mode mode))
  mode)

(defun romacs-service-register (name &rest plist)
  "Register or replace external service NAME with specification PLIST.
Return the `romacs-service' handle.  Ownership in the registry updates
before closing any replaced instance."
  (let* ((existing (gethash name romacs-service--registry))
         (spec (romacs-service-core-make-spec name plist))
         (svc (romacs-service--make
               :spec spec
               :state (romacs-service-state-make)
               :pending (make-hash-table :test #'eql))))
    (romacs-service--check-supervisor (romacs-service-spec-supervise spec))
    (puthash name svc romacs-service--registry)
    (when existing (romacs-service-close existing))
    (romacs-service--notify-registry 'register svc)
    svc))

(defun romacs-service-unregister (name)
  "Remove service NAME from the registry first, then close its old handle."
  (when-let* ((svc (gethash name romacs-service--registry)))
    (remhash name romacs-service--registry)
    (romacs-service-close svc)
    (romacs-service--notify-registry 'unregister svc)
    t))

(defun romacs-service-get (name)
  "Return the registered `romacs-service' for NAME, or nil."
  (gethash name romacs-service--registry))

(defun romacs-service-list ()
  "Return all registered `romacs-service' handles sorted by name."
  (let ((items nil))
    (maphash (lambda (_k svc) (push svc items)) romacs-service--registry)
    (sort items (lambda (a b)
                  (string< (symbol-name (romacs-service-spec-name (romacs-service-spec a)))
                           (symbol-name (romacs-service-spec-name (romacs-service-spec b))))))))

(defun romacs-service-status (name-or-svc)
  "Return an inspection plist describing NAME-OR-SVC."
  (let* ((svc (romacs-service--resolve name-or-svc))
         (spec (romacs-service-spec svc))
         (st (romacs-service-state svc)))
    (list :name (romacs-service-spec-name spec)
          :description (romacs-service-spec-description spec)
          :phase (romacs-service-state-phase st)
          :socket (or (romacs-service-state-socket st) (romacs-service-socket-path svc))
          :epoch (romacs-service-state-epoch st)
          :protocol (romacs-service-state-protocol st)
          :protocol-name (romacs-service-state-protocol-name st)
          :version (romacs-service-state-version st)
          :capabilities (romacs-service-state-capabilities st)
          :supervise (romacs-service-spec-supervise spec)
          :pending-count (hash-table-count (romacs-service-pending svc))
          :queued-count (length (romacs-service-queue svc))
          :attempt (romacs-service-state-attempt st)
          :last-error (romacs-service-state-last-error st)
          :connected-at (romacs-service-state-connected-at st))))

(defun romacs-service-connected-p (name-or-svc)
  "Return non-nil when NAME-OR-SVC is in phase `ready' on a live socket."
  (let ((svc (romacs-service--resolve name-or-svc)))
    (and (eq (romacs-service-state-phase (romacs-service-state svc)) 'ready)
         (processp (romacs-service-process svc))
         (process-live-p (romacs-service-process svc)))))

(defun romacs-service-epoch (name-or-svc)
  "Return the latest server epoch string for NAME-OR-SVC, or nil."
  (romacs-service-state-epoch (romacs-service-state (romacs-service--resolve name-or-svc))))

(defun romacs-service-capabilities (name-or-svc)
  "Return the list of capability strings reported by NAME-OR-SVC."
  (romacs-service-state-capabilities (romacs-service-state (romacs-service--resolve name-or-svc))))

(defun romacs-service-hello (name-or-svc)
  "Return the raw hello hash table received from NAME-OR-SVC, or nil."
  (romacs-service-state-hello (romacs-service-state (romacs-service--resolve name-or-svc))))

;;; Timers, socket cleanup, and effect execution

(defun romacs-service--cancel-timers (svc)
  "Cancel any pending reconnect or handshake timer on SVC."
  (when-let* ((timer (romacs-service-reconnect-timer svc)))
    (cancel-timer timer)
    (setf (romacs-service-reconnect-timer svc) nil))
  (when-let* ((timer (romacs-service-handshake-timer svc)))
    (cancel-timer timer)
    (setf (romacs-service-handshake-timer svc) nil)))

(defun romacs-service--start-handshake-timer (svc)
  "Arm the handshake/configuration deadline timer for SVC."
  (when-let* ((old (romacs-service-handshake-timer svc)))
    (cancel-timer old)
    (setf (romacs-service-handshake-timer svc) nil))
  (let ((timeout (romacs-service-spec-handshake-timeout (romacs-service-spec svc)))
        (gen (romacs-service-generation svc)))
    (when (and timeout (> timeout 0))
      (setf (romacs-service-handshake-timer svc)
            (run-at-time timeout nil
                         (lambda ()
                           (setf (romacs-service-handshake-timer svc) nil)
                           (when (and (eql gen (romacs-service-generation svc))
                                      (memq (romacs-service-state-phase (romacs-service-state svc))
                                            '(handshaking configuring)))
                             (romacs-service--step svc '(disconnect . "Service handshake timed out")))))))))

(defun romacs-service--close-socket (svc)
  "Close SVC's current network process and advance its generation.
A failed connect's process is deleted too, so none stays in `process-list'."
  (cl-incf (romacs-service-generation svc))
  (when-let* ((proc (romacs-service-process svc)))
    (setf (romacs-service-process svc) nil)
    (set-process-filter proc nil)
    (set-process-sentinel proc nil)
    (delete-process proc)))

(defun romacs-service--fail-entries (entries kind message)
  "Invoke error callbacks on pending or queued ENTRIES with KIND and MESSAGE."
  (let ((err (list :kind kind :message message)))
    (dolist (entry entries)
      (when-let* ((timer (plist-get entry :timer)))
        (cancel-timer timer))
      (romacs-service--safe-call (plist-get entry :on-err) err))))

(defun romacs-service--detach-entries (svc include-queue)
  "Detach pending (and optionally queued) requests from SVC and cancel timers."
  (let ((items nil)
        (table (romacs-service-pending svc)))
    (maphash (lambda (_id entry) (push entry items)) table)
    (clrhash table)
    (setq items (nreverse items))
    (when include-queue
      (setq items (append items (romacs-service-queue svc)))
      (setf (romacs-service-queue svc) nil))
    (dolist (entry items)
      (when-let* ((timer (plist-get entry :timer)))
        (cancel-timer timer)
        (plist-put entry :timer nil)))
    items))

(defun romacs-service--detach-effect-failures (svc effects)
  "Detach and cancel any entries targeted by `fail-pending'/`fail-all' in EFFECTS.
Returns `(REMAINING-EFFECTS . DETACHED-SETTLEMENTS)' so state cleanup happens
before `notify-state' and detached entries still settle even if a callback
reconnects."
  (let ((kept nil)
        (detached nil))
    (dolist (effect effects)
      (pcase effect
        (`(fail-pending ,kind ,msg)
         (let ((items (romacs-service--detach-entries svc nil)))
           (when items (push (list kind msg items) detached))))
        (`(fail-all ,kind ,msg)
         (let ((items (romacs-service--detach-entries svc t)))
           (when items (push (list kind msg items) detached))))
        (_ (push effect kept))))
    (cons (nreverse kept) (nreverse detached))))

(defun romacs-service--apply-effect (svc effect)
  "Execute one pure state-machine EFFECT on SVC."
  (pcase effect
    (`(cancel-timers) (romacs-service--cancel-timers svc))
    (`(start-handshake-timer) (romacs-service--start-handshake-timer svc))
    (`(close-socket) (romacs-service--close-socket svc))
    (`(start-socket) (romacs-service--open-socket svc))
    (`(spawn-service) (romacs-service--spawn svc))
    (`(run-on-hello ,hello) (romacs-service--run-on-hello svc hello))
    (`(flush-queue) (romacs-service--flush-queue svc))
    (`(schedule-reconnect ,delay) (romacs-service--schedule-reconnect svc delay))
    (`(notify-state ,old ,new) (romacs-service--notify-state svc old new))))

(defun romacs-service--step (svc event)
  "Feed EVENT into SVC's pure state machine and execute resulting effects.
Detaches failing requests before notifying observers, settles detached
entries once even across re-entrant reconnects, and stops superseded
transport effects via `step-seq'."
  (let* ((seq (cl-incf (romacs-service-step-seq svc)))
         (result (romacs-service-core-transition
                  (romacs-service-state svc) event (romacs-service-spec svc) (float-time)))
         (next-state (car result))
         (split (romacs-service--detach-effect-failures svc (cdr result)))
         (effects (car split))
         (settlements (cdr split)))
    (setf (romacs-service-state svc) next-state)
    (when (eq (romacs-service-state-phase next-state) 'ready)
      (setf (romacs-service-spawn-attempted svc) nil))
    (unwind-protect
        (catch 'superseded
          (dolist (effect effects)
            (unless (eql seq (romacs-service-step-seq svc))
              (throw 'superseded nil))
            (romacs-service--apply-effect svc effect)))
      (when settlements
        (romacs-service--notify-activity svc)
        (dolist (batch settlements)
          (romacs-service--fail-entries (nth 2 batch) (nth 0 batch) (nth 1 batch)))))
    next-state))

(defun romacs-service--notify-state (svc old new)
  "Run `:on-state' and `romacs-service-change-hook' for OLD -> NEW on SVC."
  (let ((spec (romacs-service-spec svc)))
    (romacs-service--safe-call (romacs-service-spec-on-state spec) svc old new)
    (dolist (fn romacs-service-change-hook)
      (romacs-service--safe-call fn svc old new))))

(defun romacs-service--schedule-reconnect (svc delay)
  "Schedule a reconnect attempt for SVC after DELAY seconds."
  (when-let* ((old (romacs-service-reconnect-timer svc)))
    (cancel-timer old))
  (let ((gen (romacs-service-generation svc)))
    (setf (romacs-service-reconnect-timer svc)
          (run-at-time delay nil
                       (lambda ()
                         (setf (romacs-service-reconnect-timer svc) nil)
                         (when (and (eql gen (romacs-service-generation svc))
                                    (eq (romacs-service-state-phase (romacs-service-state svc))
                                        'reconnecting))
                           (setf (romacs-service-spawn-attempted svc) nil)
                           (romacs-service-connect svc)))))))

(defun romacs-service--run-on-hello (svc hello)
  "Invoke `:on-hello' gate with HELLO on SVC, failing immediately if it signals."
  (let* ((gen (romacs-service-generation svc))
         (settled nil)
         (fn (romacs-service-spec-on-hello (romacs-service-spec svc)))
         (done (lambda (ok &optional reason)
                 (when (and (not settled) (eql gen (romacs-service-generation svc)))
                   (setq settled t)
                   (if ok
                       (romacs-service--step svc '(configured))
                     (romacs-service--step
                      svc (cons 'fail (cons 'configure-failed
                                            (or reason "Service configuration failed")))))))))
    (condition-case err
        (funcall fn svc hello done)
      (error
       (funcall done nil (error-message-string err))))))

;;; Transport and non-blocking supervision (`romacs-service-supervisors')

(defun romacs-service--supervisor (svc op)
  "The OP function of SVC's supervision mode, or nil."
  (plist-get (alist-get (romacs-service-spec-supervise (romacs-service-spec svc)) romacs-service-supervisors) op))

(defun romacs-service--supervised-live-p (svc)
  "Return non-nil when SVC's supervised daemon runs."
  (when-let* ((live-p (romacs-service--supervisor svc :live-p))) (funcall live-p svc)))

(defun romacs-service--stop-supervised (svc)
  "Terminate SVC's supervised daemon."
  (when-let* ((stop (romacs-service--supervisor svc :stop))) (funcall stop svc)))

(defun romacs-service--child-live-p (svc)
  "Return non-nil when SVC's child process runs; delete and forget a dead one."
  (let ((child (romacs-service-child-process svc)))
    (cond ((and (processp child) (process-live-p child)) t)
          (child (setf (romacs-service-child-process svc) nil)
                 (when (processp child) (delete-process child))
                 nil))))

(defun romacs-service--child-start (svc argv)
  "Start ARGV as SVC's child process, ended with this editor."
  (setf (romacs-service-child-process svc)
        (make-process
         :name (format "romacs-service-%s-proc" (romacs-service-spec-name (romacs-service-spec svc)))
         :command argv :connection-type 'pipe :noquery t
         :sentinel (lambda (p event) (romacs-service--on-child-sentinel svc p event)))))

(defun romacs-service--child-stop (svc)
  "Terminate SVC's child process and delete it."
  (when-let* ((child (romacs-service-child-process svc)))
    (setf (romacs-service-child-process svc) nil)
    (delete-process child)))

(setf (alist-get 'child romacs-service-supervisors)
      (list :live-p #'romacs-service--child-live-p :start #'romacs-service--child-start
            :stop #'romacs-service--child-stop))

(defun romacs-service--spawn (svc)
  "Launch SVC's program under its supervision mode, then connect."
  (let* ((spec (romacs-service-spec svc))
         (socket (romacs-service-state-socket (romacs-service-state svc)))
         (program (romacs-service-find-program svc)))
    (cond
     ((romacs-service--supervised-live-p svc)
      (romacs-service--schedule-post-spawn svc))
     ((null program)
      (romacs-service--step
       svc (cons 'fail (cons 'missing-program (romacs-service-core-missing-message spec socket)))))
     (t
      (condition-case err
          (progn
            (funcall (romacs-service--supervisor svc :start) svc (cons program (romacs-service-core-argv spec socket)))
            (setf (romacs-service-spawn-attempted svc) t)
            (romacs-service--schedule-post-spawn svc))
        (error (romacs-service--step svc (cons 'fail (cons 'spawn-failed (error-message-string err))))))))))

(defun romacs-service--on-child-sentinel (svc proc event)
  "Handle exit EVENT from supervised child PROC on SVC."
  (when (and (eq proc (romacs-service-child-process svc))
             (not (process-live-p proc)))
    (setf (romacs-service-child-process svc) nil)
    (delete-process proc)
    (when (eq (romacs-service-state-phase (romacs-service-state svc)) 'starting)
      (romacs-service--step
       svc (cons 'disconnect (format "Supervised service exited before ready: %s" (string-trim event)))))))

(defun romacs-service--schedule-post-spawn (svc)
  "Schedule connecting SVC's socket after spawning its server."
  (when-let* ((old (romacs-service-reconnect-timer svc)))
    (cancel-timer old))
  (let ((gen (romacs-service-generation svc)))
    (setf (romacs-service-reconnect-timer svc)
          (run-at-time romacs-service-spawn-retry-delay nil
                       (lambda ()
                         (setf (romacs-service-reconnect-timer svc) nil)
                         (when (and (eql gen (romacs-service-generation svc))
                                    (eq (romacs-service-state-phase (romacs-service-state svc))
                                        'starting))
                           (romacs-service--step
                            svc (cons 'connect (romacs-service-state-socket (romacs-service-state svc))))))))))

(defun romacs-service--open-socket (svc)
  "Open a non-blocking framed Unix socket process for SVC."
  (romacs-service--close-socket svc)
  (let* ((spec (romacs-service-spec svc))
         (socket (romacs-service-state-socket (romacs-service-state svc)))
         (proc-name (format "romacs-service-%s" (romacs-service-spec-name spec))))
    (condition-case err
        (let ((proc (make-network-process
                     :name proc-name
                     :family 'local
                     :service socket
                     :coding 'binary
                     :nowait t
                     :noquery t
                     :filter (lambda (p frames) (romacs-service--on-frames svc p frames))
                     :sentinel (lambda (p event) (romacs-service--on-sentinel svc p event)))))
          ;; Held first: framing a failed connect signals, and the failure's
          ;; `close-socket' deletes the process it holds.
          (setf (romacs-service-process svc) proc)
          (set-process-framing proc 'lines (romacs-service-spec-message-limit spec))
          (when (eq (process-status proc) 'open)
            (romacs-service--step svc '(connected))))
      (error (romacs-service--handle-connect-error svc (error-message-string err))))))

(defun romacs-service--handle-connect-error (svc message)
  "Handle a socket open failure with MESSAGE on SVC."
  (let* ((spec (romacs-service-spec svc))
         (supervise (romacs-service-spec-supervise spec))
         (socket (romacs-service-state-socket (romacs-service-state svc))))
    (cond ((and (eq supervise 'external)
                (= (romacs-service-state-attempt (romacs-service-state svc)) 0)
                (not (file-exists-p socket)))
           (romacs-service--step
            svc (cons 'fail (cons 'not-running (romacs-service-core-missing-message spec socket)))))
          ((and (memq supervise '(child keeper))
                (not (romacs-service--supervised-live-p svc))
                (not (romacs-service-spawn-attempted svc)))
           (romacs-service--step svc (cons 'spawn socket)))
          (t (romacs-service--step svc (cons 'disconnect message))))))

(defun romacs-service--on-sentinel (svc proc event)
  "Handle process status change EVENT from PROC on SVC."
  (when (eq proc (romacs-service-process svc))
    (let ((trimmed (string-trim event)))
      (cond ((string-prefix-p "open" trimmed)
             (romacs-service--step svc '(connected)))
            ((not (process-live-p proc))
             (setf (romacs-service-process svc) nil)
             (delete-process proc)
             (romacs-service--step svc (cons 'disconnect trimmed)))))))

(defun romacs-service--on-frames (svc proc frames)
  "Handle framed NDJSON lines FRAMES received on PROC for SVC in strict order."
  (catch 'stop
    (dolist (frame frames)
      (unless (eq proc (romacs-service-process svc))
        (throw 'stop nil))
      (cond ((eq frame 'over)
             (romacs-service--step
              svc (cons 'fail (cons 'frame-too-large "Incoming service message exceeded size limit")))
             (throw 'stop nil))
            ((and (stringp frame) (not (string-empty-p frame)))
             (when-let* ((msg (romacs-service-core-parse-line frame)))
               (romacs-service--dispatch-message svc msg)))))))

(defun romacs-service--dispatch-message (svc msg)
  "Dispatch one parsed JSON hash table MSG on SVC."
  (pcase (romacs-service-core-classify msg)
    (`(hello . ,payload) (romacs-service--handle-hello svc payload))
    (`(reply ,id ,ok ,payload) (romacs-service--handle-reply svc id ok payload))
    (`(event ,method ,params)
     (romacs-service--safe-call (romacs-service-spec-on-event (romacs-service-spec svc))
                                svc method params))))

(defun romacs-service--handle-hello (svc payload)
  "Validate hello PAYLOAD and advance SVC's state machine."
  (let* ((spec (romacs-service-spec svc))
         (checked (romacs-service-core-validate-hello
                   payload
                   (romacs-service-spec-protocol-min spec)
                   (romacs-service-spec-protocol-max spec))))
    (if (eq (car checked) 'ok)
        (romacs-service--step svc (cons 'hello (cdr checked)))
      (romacs-service--step svc (cons 'fail (cons 'incompatible-protocol (cdr checked)))))))

(defun romacs-service--handle-reply (svc id ok payload)
  "Settle pending request ID on SVC with OK flag and PAYLOAD."
  (when-let* ((entry (gethash id (romacs-service-pending svc))))
    (remhash id (romacs-service-pending svc))
    (when-let* ((timer (plist-get entry :timer)))
      (cancel-timer timer))
    (romacs-service--notify-activity svc)
    (if ok
        (romacs-service--safe-call (plist-get entry :on-ok) payload)
      (romacs-service--safe-call (plist-get entry :on-err) payload))))

;;; Outbound sending and bounded request queue

(defun romacs-service--outbound-limit (svc)
  "Return effective outbound NDJSON byte limit for SVC."
  (let ((spec-limit (romacs-service-spec-message-limit (romacs-service-spec svc)))
        (peer-limit (romacs-service-state-max-line (romacs-service-state svc))))
    (if (and (integerp peer-limit) (> peer-limit 0))
        (min spec-limit peer-limit)
      spec-limit)))

(defun romacs-service--write-line (svc line)
  "Send encoded NDJSON LINE on SVC without blocking; return non-nil on success."
  (let ((proc (romacs-service-process svc))
        (limit (romacs-service-spec-queue-limit (romacs-service-spec svc))))
    (when (and (processp proc) (process-live-p proc))
      (condition-case err
          (progn
            (romacs-process-send-nowait proc line)
            (if (and (process-live-p proc) (> (romacs-process-unsent-bytes proc) limit))
                (progn
                  (romacs-service--step svc (cons 'disconnect "Outbound service queue overflow"))
                  nil)
              (eq proc (romacs-service-process svc))))
        (error
         (romacs-service--step svc (cons 'disconnect (error-message-string err)))
         nil)))))

(defun romacs-service--send-request-now (svc method params on-ok on-err timeout)
  "Immediately encode and transmit a JSON-RPC request on SVC."
  (let* ((id (cl-incf (romacs-service-next-id svc)))
         (encoded (romacs-service-core-encode-request
                   id method params (romacs-service--outbound-limit svc))))
    (if (eq (car encoded) 'error)
        (progn
          (romacs-service--safe-call on-err (list :kind 'encode-error :message (cdr encoded)))
          nil)
      (let* ((timer (when (and timeout (> timeout 0))
                      (run-at-time timeout nil #'romacs-service--timeout-request svc id timeout)))
             (entry (list :id id :on-ok on-ok :on-err on-err :timer timer)))
        (puthash id entry (romacs-service-pending svc))
        (if (romacs-service--write-line svc (cdr encoded))
            (romacs-service--notify-activity svc)
          (when (gethash id (romacs-service-pending svc))
            (remhash id (romacs-service-pending svc))
            (when timer (cancel-timer timer))
            (romacs-service--notify-activity svc)
            (romacs-service--safe-call on-err (list :kind 'send-failed :message "Failed to write service request"))))
        id))))

(defun romacs-service--timeout-request (svc id timeout)
  "Expire pending request ID on SVC after TIMEOUT seconds."
  (when-let* ((entry (gethash id (romacs-service-pending svc))))
    (remhash id (romacs-service-pending svc))
    (romacs-service--notify-activity svc)
    (romacs-service--safe-call
     (plist-get entry :on-err)
     (list :kind 'timeout :message (format "Service request %s timed out after %.1fs" id timeout)))))

(defun romacs-service--timeout-queued (svc entry timeout)
  "Expire queued request ENTRY on SVC after TIMEOUT seconds."
  (when (memq entry (romacs-service-queue svc))
    (setf (romacs-service-queue svc) (delq entry (romacs-service-queue svc)))
    (romacs-service--notify-activity svc)
    (romacs-service--safe-call
     (plist-get entry :on-err)
     (list :kind 'timeout :message (format "Queued service request timed out after %.1fs" timeout)))))

(defun romacs-service--enqueue-request (svc method params on-ok on-err timeout)
  "Queue a request on SVC with an enqueue-time deadline and bounded length."
  (let ((max-q (romacs-service-spec-max-queue (romacs-service-spec svc))))
    (if (>= (length (romacs-service-queue svc)) max-q)
        (romacs-service--safe-call
         on-err (list :kind 'queue-full
                      :message (format "Service request queue reached limit (%d)" max-q)))
      (let* ((deadline (when (and timeout (> timeout 0)) (+ (float-time) timeout)))
             (entry (list :method method :params params :on-ok on-ok :on-err on-err
                          :timeout timeout :deadline deadline :timer nil)))
        (when deadline
          (plist-put entry :timer
                     (run-at-time timeout nil #'romacs-service--timeout-queued svc entry timeout)))
        (setf (romacs-service-queue svc) (append (romacs-service-queue svc) (list entry)))
        (romacs-service--notify-activity svc)))))

(defun romacs-service--flush-queue (svc)
  "Transmit queued requests on SVC one at a time, keeping unsent items live."
  (while (and (romacs-service-queue svc) (romacs-service-connected-p svc))
    (let* ((item (pop (romacs-service-queue svc)))
           (deadline (plist-get item :deadline))
           (remaining (and deadline (- deadline (float-time)))))
      (when-let* ((timer (plist-get item :timer)))
        (cancel-timer timer)
        (plist-put item :timer nil))
      (if (and remaining (<= remaining 0))
          (unwind-protect
              (romacs-service--safe-call
               (plist-get item :on-err)
               (list :kind 'timeout :message "Queued service request expired before transmission"))
            (romacs-service--notify-activity svc))
        (let ((sent nil))
          (unwind-protect
              (setq sent (romacs-service--send-request-now
                          svc (plist-get item :method) (plist-get item :params)
                          (plist-get item :on-ok) (plist-get item :on-err) remaining))
            (unless sent (romacs-service--notify-activity svc))))))))

;;; Public lifecycle and RPC commands

(defun romacs-service-connect (name-or-svc)
  "Connect NAME-OR-SVC, spawning it first when configured and not listening.
While a stopped keeper daemon's exit is unconfirmed (a restart, or a
`romacs-service-set-supervise' leaving `keeper'), the wait connects."
  (let* ((svc (romacs-service--resolve name-or-svc))
         (spec (romacs-service-spec svc))
         (phase (romacs-service-state-phase (romacs-service-state svc))))
    (cond
     ((memq phase '(starting connecting handshaking configuring ready))
      (romacs-service-state svc))
     ((and (eq phase 'stopped) (romacs-service-keeper-stopping svc))
      (unless (romacs-service-reconnect-timer svc)
        (funcall (plist-get (alist-get 'keeper romacs-service-supervisors) :restart) svc))
      (romacs-service-state svc))
     (t
      (let ((socket (romacs-service-socket-path svc)))
        (when (string-prefix-p (file-name-as-directory (romacs-service-socket-dir)) socket)
          (romacs-service-ensure-socket-dir))
        (cond ((or (file-exists-p socket)
                   (eq (romacs-service-spec-supervise spec) 'external)
                   (romacs-service--supervised-live-p svc))
               (romacs-service--step svc (cons 'connect socket)))
              (t (romacs-service--step svc (cons 'spawn socket)))))))))

(defun romacs-service-close (name-or-svc &optional stop-process)
  "Close NAME-OR-SVC's socket, fail pending calls, and stop reconnecting.
With non-nil STOP-PROCESS, also terminate a supervised daemon; without
it a keeper daemon outlives the editor's restart."
  (let ((svc (romacs-service--resolve name-or-svc)))
    (setf (romacs-service-spawn-attempted svc) nil)
    (romacs-service--step svc '(close))
    (when stop-process
      (romacs-service--stop-supervised svc))
    (romacs-service-state svc)))

(defun romacs-service-restart (name-or-svc)
  "Close NAME-OR-SVC (stopping any supervised process) and connect anew.
A mode's own :restart (`romacs-service-supervisors') may connect later."
  (let ((svc (romacs-service--resolve name-or-svc)))
    (romacs-service-close svc nil)
    (if-let* ((restart (romacs-service--supervisor svc :restart)))
        (funcall restart svc)
      (romacs-service--stop-supervised svc)
      (romacs-service-connect svc))))

(defun romacs-service-set-supervise (name-or-svc mode)
  "Make NAME-OR-SVC supervise its daemon as MODE once it is stopped or failed.
MODE is `external', `child' or `keeper' (with its library loaded).
Return non-nil when NAME-OR-SVC uses MODE; nil while it runs or a
restart waits, so the caller applies MODE again when it stops, as from
its `:on-state'.  Leaving a mode first stops the daemon this session runs
under it, so the next connect cannot reach that daemon.  It never steps
or closes the service, and runs `romacs-service-registry-hook' with
`supervise' after a change."
  (let* ((svc (romacs-service--resolve name-or-svc))
         (spec (romacs-service-spec svc))
         (mode (romacs-service--check-supervisor
                (romacs-service-core-check-supervise mode (romacs-service-spec-name spec)))))
    (cond ((eq mode (romacs-service-spec-supervise spec)) t)
          ((or (not (memq (romacs-service-state-phase (romacs-service-state svc)) '(stopped failed)))
               (romacs-service-reconnect-timer svc))
           nil)
          (t (if-let* ((leave (romacs-service--supervisor svc :leave)))
                 (funcall leave svc)
               (when (romacs-service--supervised-live-p svc)
                 (romacs-service--stop-supervised svc)))
             (setf (romacs-service-spec-supervise spec) mode
                   (romacs-service-spawn-attempted svc) nil)
             (romacs-service--notify-registry 'supervise svc)
             t))))

(defun romacs-service-request (name-or-svc method params on-ok &optional on-err timeout)
  "Send JSON-RPC 2.0 request METHOD with PARAMS to NAME-OR-SVC.
Invoke ON-OK with the result or ON-ERR with an error object/plist.
Requests sent before `ready' are queued with deadlines running from
enqueue time and trigger `romacs-service-connect' when `stopped' or
`failed'.  TIMEOUT overrides the spec default."
  (let* ((svc (romacs-service--resolve name-or-svc))
         (phase (romacs-service-state-phase (romacs-service-state svc)))
         (limit-sec (if timeout timeout (romacs-service-spec-request-timeout (romacs-service-spec svc)))))
    (if (romacs-service-connected-p svc)
        (romacs-service--send-request-now svc method params on-ok on-err limit-sec)
      (romacs-service--enqueue-request svc method params on-ok on-err limit-sec)
      (when (memq phase '(stopped failed))
        (romacs-service-connect svc))
      nil)))

(defun romacs-service-handshake-request (name-or-svc method params on-ok &optional on-err timeout)
  "Send a JSON-RPC request during NAME-OR-SVC's `:on-hello' gate.
Bypasses the normal `ready' queue while the service is in `configuring'."
  (let* ((svc (romacs-service--resolve name-or-svc))
         (phase (romacs-service-state-phase (romacs-service-state svc)))
         (limit-sec (if timeout timeout (romacs-service-spec-request-timeout (romacs-service-spec svc)))))
    (if (memq phase '(configuring ready))
        (romacs-service--send-request-now svc method params on-ok on-err limit-sec)
      (romacs-service--safe-call
       on-err (list :kind 'invalid-phase :message (format "Cannot send handshake request in phase %s" phase)))
      nil)))

(defun romacs-service-notify (name-or-svc method params)
  "Send a JSON-RPC 2.0 notification METHOD with PARAMS to NAME-OR-SVC.
Return non-nil when written to a live `ready' socket."
  (let ((svc (romacs-service--resolve name-or-svc)))
    (when (romacs-service-connected-p svc)
      (let ((encoded (romacs-service-core-encode-notification
                      method params (romacs-service--outbound-limit svc))))
        (when (eq (car encoded) 'ok)
          (romacs-service--write-line svc (cdr encoded)))))))

(defun romacs-service--on-kill-emacs ()
  "Close all client sockets on exit; external and keeper daemons run on."
  (maphash (lambda (_name svc)
             (ignore-errors (romacs-service-close svc nil)))
           romacs-service--registry))

(add-hook 'kill-emacs-hook #'romacs-service--on-kill-emacs)

(provide 'romacs-service)
;;; romacs-service.el ends here
