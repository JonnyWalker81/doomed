;;; main-thread.el --- GNU's mutexes and condition variables, for one thread  -*- lexical-binding: t -*-

;; Part of neomacs's port of romacs; GPLv3 or later, as romacs.

;;; Commentary:

;; This VM is GNU built without threads: `main-thread' is nil and there is
;; no `make-thread', `current-thread' or `threads' feature, so code that
;; asks takes its single-threaded path.  Packages still make mutexes and
;; condition variables at load time (lsp-mode's `lsp-json-rpc-mutex'), so
;; those are GNU's thread.c objects for the one thread there is, with its
;; owner rules.  Waiting on a condition variable, which only another thread
;; could end, signals instead of blocking forever.

;;; Code:

(defconst main-thread--self (make-symbol "main-thread")
  "The owner of a mutex the one thread holds.")

(defun make-mutex (&optional name)
  "Create a mutex named NAME."
  (record 'mutex name nil 0))

(defun mutexp (object)
  "Return t if OBJECT is a mutex."
  (eq (type-of object) 'mutex))

(defun mutex-name (mutex)
  "Return the name of MUTEX."
  (aref mutex 1))

(defun mutex-lock (mutex)
  "Acquire MUTEX; the thread may hold it already, recursively."
  (aset mutex 2 main-thread--self)
  (aset mutex 3 (1+ (aref mutex 3)))
  nil)

(defun mutex-unlock (mutex)
  "Release MUTEX once."
  (unless (eq (aref mutex 2) main-thread--self)
    (error "Cannot unlock mutex owned by another thread"))
  (when (zerop (aset mutex 3 (1- (aref mutex 3))))
    (aset mutex 2 nil))
  nil)

(defun make-condition-variable (mutex &optional name)
  "Make a condition variable associated with MUTEX, named NAME."
  (record 'condition-variable mutex name))

(defun condition-variable-p (object)
  "Return t if OBJECT is a condition variable."
  (eq (type-of object) 'condition-variable))

(defun condition-mutex (cond)
  "Return the mutex associated with condition variable COND."
  (aref cond 1))

(defun condition-name (cond)
  "Return the name of condition variable COND."
  (aref cond 2))

(defun main-thread--held (cond)
  (unless (eq (aref (condition-mutex cond) 2) main-thread--self)
    (error "Condition variable’s mutex is not held by current thread")))

(defun condition-notify (cond &optional _all)
  "Notify COND: no other thread waits on it."
  (main-thread--held cond)
  nil)

(defun condition-wait (cond)
  "Wait for COND to be notified, which only another thread could do."
  (main-thread--held cond)
  (error "condition-wait: no other thread exists to notify it"))

(provide 'main-thread)

;;; main-thread.el ends here
