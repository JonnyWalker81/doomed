;;; romacs-foreign.el --- C libraries from Lisp  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Call any C library's functions, over the primitives of
;; crates/romacs-vm/src/prims/foreign.rs:
;;
;;   (define-foreign-library libm "libm.so.6")
;;   (define-foreign my-cos (libm "cos") :double "X's cosine." (x :double))
;;   (my-cos 0.0) => 1.0
;;
;; A binding is data: the library is opened and the symbol found where the
;; function is called, in this process, so a binding lives in images and
;; worker processes as any function does.  An address is an integer, nil
;; the null one.  No binding is checked: a wrong signature or address can
;; end the process, as in C.  What may hang or crash runs in an external
;; service (`CONTRACT.md`) or a worker isolate (`lisp/vm/isolate.el`).

;;; Code:

(eval-when-compile (require 'cl-lib))

(defmacro define-foreign-library (name &rest files)
  "Define NAME as the C library in the first of FILES that opens.
Each is a file name, or a soname the dynamic linker finds."
  (declare (indent 1))
  `(defconst ,name ',files ,(format "The C library %s, by its file names." (car files))))

(defmacro define-foreign (name function result &optional doc &rest arguments)
  "Define NAME as a Lisp function that calls the C function FUNCTION.
FUNCTION is (LIBRARY C-NAME), LIBRARY a variable `define-foreign-library'
defined or nil for a function of Romacs's own process.  It returns RESULT
and takes ARGUMENTS, each (VARIABLE TYPE); types are `foreign-call''s.
DOC is NAME's docstring."
  (declare (indent 3) (doc-string 4))
  (pcase-let ((`(,library ,c-name) function))
    (let ((variables (mapcar #'car arguments)))
      `(defun ,name ,variables
         ,(or doc (format "Call the C function %s." c-name))
         (car (foreign-call (cons ,library ,c-name) ',result ',(vconcat (mapcar #'cadr arguments))
                            ,@variables))))))

(define-foreign foreign-allocate (nil "malloc") :pointer
  "The address of SIZE fresh bytes; `foreign-free' frees them." (size :size))

(define-foreign foreign-free (nil "free") :void
  "Free ADDRESS, which `foreign-allocate' or C's malloc gave." (address :pointer))

(defmacro with-foreign-memory (bindings &rest body)
  "Evaluate BODY with BINDINGS, each (VARIABLE SIZE), to fresh zeroed memory.
SIZE is a C type or a number of bytes.  The memory is freed as BODY ends."
  (declare (indent 1) (debug ((&rest (symbolp form)) body)))
  (pcase bindings
    ('nil (macroexp-progn body))
    (`((,variable ,size) . ,rest)
     `(let ((,variable (foreign--zeroed ,(if (keywordp size) `(foreign-size ,size) size))))
        (unwind-protect (with-foreign-memory ,rest ,@body)
          (foreign-free ,variable))))))

(defun foreign--zeroed (size)
  "The address of SIZE fresh zero bytes."
  (or (car (foreign-call '(nil . "calloc") :pointer [:size :size] (max size 1) 1))
      (error "No memory for %d foreign bytes" size)))

(provide 'romacs-foreign)
;;; romacs-foreign.el ends here
