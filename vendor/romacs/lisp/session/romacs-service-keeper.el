;;; romacs-service-keeper.el --- Keeper supervision for external services  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The `keeper' supervision mode of `romacs-service': the service's daemon
;; is a kept handle of this session's keeper (`romacs-keeper'), which
;; parents it, so it outlives editor restarts.  A handle is found again by
;; its kind, "service", and its note, the service's name and socket: a
;; restarted session adopts the daemon its predecessor left running
;; instead of starting a second one.
;;
;; A handle number names a handle only in the keeper incarnation that
;; gave it out, so this file keeps each as a key (INCARNATION . HANDLE).
;; A `C-g' ends any wait on the keeper (a second one under
;; `inhibit-quit'); a quit while the keeper is asked about a service
;; fails it as `interrupted', then quits.
;;
;; A library that registers a `keeper' service requires this file, which
;; adds the mode to `romacs-service-supervisors'.

;;; Code:

(require 'cl-lib)
(require 'romacs-keeper)
(require 'romacs-service)

(defconst romacs-service-keeper-kind "service"
  "The keeper handle kind of a supervised service's daemon.")

(defcustom romacs-service-keeper-exit-wait 3.0
  "Seconds `romacs-service-restart' waits for a stopped daemon to exit.
The keeper kills a daemon that outlives its SIGTERM by two seconds."
  :type 'number
  :group 'romacs-service)

(defun romacs-service-keeper--incarnation ()
  "The incarnation of the keeper this session is attached to, or nil."
  (and (romacs-keeper-attached-p) (plist-get romacs-keeper-attachment :incarnation)))

;; Resolving a service's socket may call its own option function, so the
;; note is made before the keeper is asked anything: a quit there is not
;; the keeper's.
(defun romacs-service-keeper--note (svc)
  "SVC's keeper handle note: its name and socket, a unibyte string."
  (encode-coding-string
   (format "%s\n%s" (romacs-service-spec-name (romacs-service-spec svc))
           (or (romacs-service-state-socket (romacs-service-state svc))
               (romacs-service-socket-path svc)))
   'utf-8))

(defun romacs-service-keeper--asking (svc fn)
  "Call FN, which asks the keeper about SVC, and return its value.
A quit in it fails SVC as `interrupted', unless SVC moved on meanwhile,
then quits."
  (let ((generation (romacs-service-generation svc)))
    (condition-case err
        (funcall fn)
      (quit (when (eql generation (romacs-service-generation svc))
              (romacs-service--step svc '(fail interrupted . "Interrupted while asking the keeper")))
            (signal (car err) (cdr err))))))

(defun romacs-service-keeper--attach ()
  "Attach this session to its keeper, or signal why it cannot."
  (unless romacs-keeper-enabled
    (error "Keeper supervision needs a keeper, and `romacs-keeper-enabled' is nil"))
  (unless (romacs-keeper-attached-p)
    (romacs-keeper-attach)))

(defun romacs-service-keeper--ended-p (row)
  "Non-nil when ROW's child has ended."
  (memq (car-safe (plist-get row :status)) '(exited signaled)))

(defun romacs-service-keeper--rows (note)
  "The keeper's rows of daemons noted NOTE whose child has not ended.
A row whose child ended holds nothing but keeps the keeper from idling
out, so it is closed on the way."
  (let ((rows nil))
    (dolist (row (romacs-keeper-handles))
      (when (and (equal (plist-get row :kind) romacs-service-keeper-kind)
                 (equal (plist-get row :metadata) note))
        (if (romacs-service-keeper--ended-p row)
            (ignore-errors (romacs-keeper-close (plist-get row :handle) 0))
          (push row rows))))
    (nreverse rows)))

(defun romacs-service-keeper--running-p (handle &optional timeout)
  "Non-nil when the keeper lists HANDLE with a child that has not ended.
Signals when the keeper does not answer, within TIMEOUT seconds if given."
  (cl-some (lambda (row) (and (eql (plist-get row :handle) handle)
                              (not (romacs-service-keeper--ended-p row))))
           (romacs-keeper-handles timeout)))

(defun romacs-service-keeper--tracked (svc note)
  "SVC's tracked key when its daemon, noted NOTE, runs; else forget it.
A handle of another keeper incarnation, gone or ended is forgotten, as is
one the keeper fails to vouch for."
  (when-let* ((key (romacs-service-keeper-handle svc)))
    (or (and (equal (car key) (romacs-service-keeper--incarnation))
             (ignore-errors
               (cl-some (lambda (row) (eql (plist-get row :handle) (cdr key)))
                        (romacs-service-keeper--rows note)))
             key)
        (setf (romacs-service-keeper-handle svc) nil))))

(defun romacs-service-keeper-live-p (svc)
  "Return non-nil when SVC's tracked daemon runs in the attached keeper."
  (when (romacs-service-keeper-handle svc)
    (let ((note (romacs-service-keeper--note svc)))
      (romacs-service-keeper--asking svc (lambda () (romacs-service-keeper--tracked svc note))))))

(defun romacs-service-keeper--find (svc note)
  "The key of a running daemon noted NOTE that SVC did not retire, or nil.
A closed handle stays listed until its child is reaped.  Retired keys of
another keeper incarnation name nothing any more and are let go."
  (when-let* ((incarnation (romacs-service-keeper--incarnation)))
    (setf (romacs-service-keeper-retired svc)
          (cl-remove-if-not (lambda (key) (equal (car key) incarnation))
                            (romacs-service-keeper-retired svc)))
    (cl-loop for row in (romacs-service-keeper--rows note)
             for key = (cons incarnation (plist-get row :handle))
             unless (member key (romacs-service-keeper-retired svc))
             return key)))

(defun romacs-service-keeper-start (svc argv)
  "Track SVC's daemon in the keeper: a running one adopted, else ARGV spawned.
A spawned daemon is a kept handle in a session of its own, which
outlives this editor's quit and restart."
  (let ((note (romacs-service-keeper--note svc)))
    (romacs-service-keeper--asking
     svc
     (lambda ()
       (romacs-service-keeper--attach)
       (setf (romacs-service-keeper-handle svc)
             (or (romacs-service-keeper--find svc note)
                 (cons (romacs-service-keeper--incarnation)
                       (plist-get (romacs-keeper-spawn romacs-service-keeper-kind 1 argv
                                                       :kept t :session t :metadata note
                                                       :environment process-environment
                                                       :descriptors '((0 . null) (1 . null) (2 . null)))
                                  :handle))))))))

(defun romacs-service-keeper--close (key)
  "Close KEY's handle with SIGTERM.
A refusal signals unless the keeper then lists the handle as gone or
ended; when it cannot list either, the refusal stands."
  (condition-case err
      (romacs-keeper-close (cdr key) 15)
    (error (unless (condition-case nil (not (romacs-service-keeper--running-p (cdr key))) (error nil))
             (signal (car err) (cdr err))))))

(defun romacs-service-keeper-stop (svc)
  "Close SVC's daemon with SIGTERM and retire its handle; its key, or nil.
With nothing tracked, the running daemon found is closed: after a
restart nothing tracked it yet.  A close the keeper refuses signals, and
the handle stays tracked."
  (let ((note (romacs-service-keeper--note svc)))
    (romacs-service-keeper--asking
     svc
     (lambda ()
       (ignore-errors (romacs-service-keeper--attach))
       (when-let* ((key (and (romacs-keeper-attached-p)
                             (or (romacs-service-keeper--tracked svc note)
                                 (romacs-service-keeper--find svc note)))))
         (romacs-service-keeper--close key)
         (setf (romacs-service-keeper-handle svc) nil)
         (push key (romacs-service-keeper-retired svc))
         key)))))

(defun romacs-service-keeper--exit (svc key deadline)
  "Whether the daemon of KEY, which SVC stopped, is gone, as of now.
`gone' once the keeper no longer lists it running, or is another
incarnation; `running' while it does and DEADLINE, a `float-time', is
ahead; else (KIND . MESSAGE), the failure, a detached session's
included: no keeper then vouches for the exit.  Each ask of the keeper
is bounded by what is left of DEADLINE."
  (let ((left (- deadline (float-time)))
        (incarnation (romacs-service-keeper--incarnation)))
    (cond ((null incarnation)
           (cons 'stop-failed "The keeper detached before the stopped daemon's exit was seen"))
          ((not (equal (car key) incarnation)) 'gone)
          ((<= left 0)
           (cons 'stop-timeout (format "Service %s still runs %ss after its stop"
                                       (romacs-service-spec-name (romacs-service-spec svc))
                                       romacs-service-keeper-exit-wait)))
          (t (condition-case err
                 (if (romacs-service-keeper--asking
                      svc (lambda () (romacs-service-keeper--running-p (cdr key) left)))
                     'running
                   'gone)
               (error (cons 'stop-failed (error-message-string err))))))))

(defun romacs-service-keeper--await-exit (svc)
  "Connect SVC once its stopping daemon is gone; fail it if that is not seen.
A timer polls the keeper for at most `romacs-service-keeper-exit-wait'
seconds, so the new connection never reaches the dying daemon; a close
cancels it."
  (let ((deadline (+ (float-time) romacs-service-keeper-exit-wait))
        (timer nil))
    (setq timer
          (run-with-timer
           0.05 0.05
           (lambda ()
             (let ((outcome (romacs-service-keeper--exit svc (romacs-service-keeper-stopping svc) deadline)))
               (unless (eq outcome 'running)
                 (cancel-timer timer)
                 (setf (romacs-service-reconnect-timer svc) nil)
                 (if (not (eq outcome 'gone))
                     (romacs-service--step svc (cons 'fail outcome))
                   (setf (romacs-service-keeper-stopping svc) nil)
                   (romacs-service-connect svc)))))))
    (setf (romacs-service-reconnect-timer svc) timer)))

(defun romacs-service-keeper-restart (svc)
  "Stop SVC's daemon, then connect SVC once the keeper confirms its exit.
A daemon an earlier restart stopped whose exit is not confirmed yet is
waited for again: never stopped twice, never connected to."
  (unless (romacs-service-keeper-stopping svc)
    (setf (romacs-service-keeper-stopping svc) (romacs-service-keeper-stop svc)))
  (if (romacs-service-keeper-stopping svc)
      (romacs-service-keeper--await-exit svc)
    (romacs-service-connect svc)))

(defun romacs-service-keeper-leave (svc)
  "Stop SVC's daemon as SVC leaves `keeper', tracked or found by its note.
Its exit is then unconfirmed, so a connect under the new mode waits for
it (`romacs-service-keeper-restart') instead of reaching its socket."
  (unless (romacs-service-keeper-stopping svc)
    (setf (romacs-service-keeper-stopping svc) (romacs-service-keeper-stop svc))))

(setf (alist-get 'keeper romacs-service-supervisors)
      (list :live-p #'romacs-service-keeper-live-p :start #'romacs-service-keeper-start
            :stop #'romacs-service-keeper-stop :restart #'romacs-service-keeper-restart
            :leave #'romacs-service-keeper-leave))

(provide 'romacs-service-keeper)
;;; romacs-service-keeper.el ends here
