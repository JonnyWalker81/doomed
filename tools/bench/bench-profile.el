;;; bench-profile.el --- CPU profile of a live session, as plain text  -*- lexical-binding: t -*-

;; tools/bench/profile.py loads this into a running neomacs or GNU Emacs
;; session through M-:, starts the sampling profiler, drives the editor,
;; then writes the samples aggregated per function: self (leaf frame) and
;; inclusive (anywhere on the stack), heaviest first.

(require (quote cl-lib))
(require (quote seq))

(defun bench-profile-start (&optional interval-ns)
  (when (profiler-cpu-running-p) (profiler-cpu-stop))
  (setq profiler-max-stack-depth 64)
  (profiler-cpu-start (or interval-ns 1000000)))

(defun bench-profile--name (frame)
  (cond ((symbolp frame) (symbol-name frame))
        ((byte-code-function-p frame) "<compiled lambda>")
        ((and (consp frame) (memq (car frame) '(lambda closure))) "<lambda>")
        ((functionp frame) "<function>")
        (t (format "%.60S" frame))))

(defun bench-profile-stop (file &optional top)
  "Stop the profiler and write FILE: total samples, then TOP functions by self and inclusive samples."
  (let ((log (profiler-cpu-log))
        (self (make-hash-table :test 'equal))
        (incl (make-hash-table :test 'equal))
        (total 0) (top (or top 60)))
    (profiler-cpu-stop)
    (maphash
     (lambda (bt count)
       (setq total (+ total count))
       (let ((seen nil) (first t))
         (when (vectorp bt)
           (dotimes (i (length bt))
             (let ((f (aref bt i)))
               (when f
                 (let ((n (bench-profile--name f)))
                   (when first
                     (puthash n (+ count (gethash n self 0)) self)
                     (setq first nil))
                   (unless (member n seen)
                     (push n seen)
                     (puthash n (+ count (gethash n incl 0)) incl)))))))))
     log)
    (cl-flet ((sorted (h) (let (l) (maphash (lambda (k v) (push (cons k v) l)) h)
                            (seq-take (sort l (lambda (a b) (> (cdr a) (cdr b)))) top))))
      (with-temp-file file
        (insert (format "total-samples %d\n\n== self\n" total))
        (dolist (e (sorted self)) (insert (format "%7d %5.1f%% %s\n" (cdr e) (/ (* 100.0 (cdr e)) (max total 1)) (car e))))
        (insert "\n== inclusive\n")
        (dolist (e (sorted incl)) (insert (format "%7d %5.1f%% %s\n" (cdr e) (/ (* 100.0 (cdr e)) (max total 1)) (car e))))
        (insert "\n== heaviest stacks (leaf first)\n")
        (let ((stacks (make-hash-table :test 'equal)))
          (maphash (lambda (bt count)
                     (when (vectorp bt)
                       (let ((key (mapconcat #'bench-profile--name (seq-filter #'identity (append bt nil)) " < ")))
                         (puthash key (+ count (gethash key stacks 0)) stacks))))
                   log)
          (dolist (e (seq-take (sorted stacks) 25))
            (insert (format "%7d %s\n" (cdr e) (car e)))))))))

(provide 'bench-profile)
