;;; cus-edit.el --- tools for customizing Emacs and Lisp packages -*- lexical-binding:t -*-

;; Copyright (C) 1996-2026 Free Software Foundation, Inc.

;; Author: Per Abrahamsen <abraham@dina.kvl.dk>
;; Maintainer: emacs-devel@gnu.org
;; Keywords: help, faces
;; Package: emacs

;; This file is part of Romacs.

;; Romacs is free software: you can redistribute it and/or modify
;; it under the terms of the GNU General Public License as published by
;; the Free Software Foundation, either version 3 of the License, or
;; (at your option) any later version.

;; Romacs is distributed in the hope that it will be useful,
;; but WITHOUT ANY WARRANTY; without even the implied warranty of
;; MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
;; GNU General Public License for more details.

;; You should have received a copy of the GNU General Public License
;; along with Romacs.  If not, see <https://www.gnu.org/licenses/>.

;;; Commentary:

;; Romacs has no Customize interface: no customization buffers, no
;; widget editor, and nothing here writes the init or `custom-file'.
;; The live image keeps a session's settings, and the init the user
;; writes reproduces them.
;;
;; What stays is what Lisp calls:
;; - the setters, `customize-set-variable', `customize-set-value',
;;   `setopt' and `setopt-local', which run an option's `:set';
;; - `customize-save-variable' and `customize-push-and-save', which set
;;   the value and save nothing;
;; - the `face', `hook' and `fringe-bitmap' types that `:type' names;
;; - the root customization groups, as data;
;; - the `customize-*' commands, which describe: an option or a face in
;;   its help buffer, a group as a list of its members.

;;; Code:

(require 'cus-face)
(require 'wid-edit)
(require 'help-mode)

(condition-case nil
    (require 'cus-load)
  (error nil))

(condition-case nil
    (require 'cus-start)
  (error nil))

(put 'custom-define-hook 'custom-type 'hook)
(put 'custom-define-hook 'standard-value '(nil))
(custom-add-to-group 'customize 'custom-define-hook 'custom-variable)

;;; Customization Groups.

(defgroup emacs nil
  "Customization of the One True Editor."
  :link '(custom-manual "(emacs)Top"))

;; Most of these groups are stolen from `finder.el',
(defgroup editing nil
  "Basic text editing facilities."
  :group 'emacs)

(defgroup convenience nil
  "Convenience features for faster editing."
  :group 'emacs)

(defgroup files nil
  "Support for editing files."
  :group 'emacs)

(defgroup text nil
  "Support for editing text files."
  :group 'emacs)

(defgroup data nil
  "Support for editing binary data files."
  :group 'emacs)

(defgroup abbrev nil
  "Abbreviation handling, typing shortcuts, macros."
  :tag "Abbreviations"
  :group 'convenience)

(defgroup matching nil
  "Various sorts of searching and matching."
  :group 'editing)

(defgroup emulations nil
  "Emulations of other editors."
  :link '(custom-manual "(emacs)Emulation")
  :group 'editing)

(defgroup external nil
  "Interfacing to external utilities."
  :group 'emacs)

(defgroup comm nil
  "Communications, networking, and remote access to files."
  :tag "Communication"
  :group 'emacs)

(defgroup processes nil
  "Process, subshell, compilation, and job control support."
  :group 'external)

(defgroup programming nil
  "Support for programming in other languages."
  :group 'emacs)

(defgroup languages nil
  "Modes for editing programming languages."
  :group 'programming)

(defgroup lisp nil
  "Lisp support, including Emacs Lisp."
  :link '(custom-group-link :tag "Font Lock Faces group" font-lock-faces)
  :group 'languages
  :group 'development)

(defgroup c nil
  "Support for the C language and related languages."
  :link '(custom-group-link :tag "Font Lock Faces group" font-lock-faces)
  :link '(custom-manual "(ccmode)")
  :group 'languages)

(defgroup tools nil
  "Programming tools."
  :group 'programming)

(defgroup applications nil
  "Applications written in Emacs."
  :group 'emacs)

(defgroup calendar nil
  "Calendar and time management support."
  :group 'applications)

(defgroup mail nil
  "Modes for electronic-mail handling."
  :group 'applications)

(defgroup news nil
  "Reading and posting to newsgroups."
  :link '(custom-manual "(gnus)")
  :group 'applications)

(defgroup games nil
  "Games, jokes and amusements."
  :group 'applications)

(defgroup development nil
  "Support for further development of Emacs."
  :group 'emacs)

(defgroup docs nil
  "Support for Emacs documentation."
  :group 'development)

(defgroup extensions nil
  "Emacs Lisp language extensions."
  :group 'development)

(defgroup internal nil
  "Code for Emacs internals, build process, defaults."
  :group 'development)

(defgroup maint nil
  "Maintenance aids for the Emacs development group."
  :tag "Maintenance"
  :group 'development)

(defgroup environment nil
  "Fitting Emacs with its environment."
  :group 'emacs)

(defgroup system-interface nil
  "Interaction with the host system."
  :group 'environment)

(defgroup hardware nil
  "Support for interfacing with miscellaneous hardware."
  :group 'environment)

(defgroup terminals nil
  "Support for terminal types."
  :group 'environment)

(defgroup unix nil
  "Interfaces, assistants, and emulators for UNIX features."
  :group 'environment)

(defgroup i18n nil
  "Internationalization and alternate character-set support."
  :link '(custom-manual "(emacs)International")
  :group 'environment
  :group 'editing)

(defgroup x nil
  "The X Window system."
  :group 'environment)

(defgroup frames nil
  "Support for Emacs frames and window systems."
  :group 'environment)

(defgroup tex nil
  "Code related to the TeX formatter."
  :link '(custom-group-link :tag "Font Lock Faces group" font-lock-faces)
  :group 'text)

(defgroup faces nil
  "Support for multiple fonts."
  :group 'emacs)

(defgroup help nil
  "Support for Emacs help systems."
  :group 'emacs)

(defgroup multimedia nil
  "Non-textual support, specifically images and sound."
  :group 'emacs)

(defgroup local nil
  "Code local to your site."
  :group 'emacs)

(defgroup customize nil
  "User options as data: their types, setters and groups."
  :prefix "custom-"
  :group 'help)

(defgroup alloc nil
  "Storage allocation and gc for GNU Emacs Lisp interpreter."
  :tag "Storage Allocation"
  :group 'internal)

(defgroup undo nil
  "Undoing changes in buffers."
  :link '(custom-manual "(emacs)Undo")
  :group 'editing)

(defgroup mode-line nil
  "Contents of the mode line."
  :group 'environment)

(defgroup editing-basics nil
  "Most basic editing facilities."
  :group 'editing)

(defgroup display nil
  "How characters are displayed in buffers."
  :group 'environment)

(defgroup execute nil
  "Executing external commands."
  :group 'processes)

(defgroup installation nil
  "The Emacs installation."
  :group 'environment)

(defgroup dired nil
  "Directory editing."
  :group 'environment)

(defgroup limits nil
  "Internal Emacs limits."
  :group 'internal)

(defgroup debug nil
  "Debugging Emacs itself."
  :group 'development)

(defgroup keyboard nil
  "Input from the keyboard."
  :group 'environment)

(defgroup menu nil
  "Input from the menus."
  :group 'environment)

(defgroup auto-save nil
  "Preventing accidental loss of data."
  :group 'files)

(defgroup processes-basics nil
  "Basic stuff dealing with processes."
  :group 'processes)

(defgroup mule nil
  "MULE Emacs internationalization."
  :group 'i18n)

(defgroup windows nil
  "Windows within a frame."
  :link '(custom-manual "(emacs)Windows")
  :group 'environment)


;;; Utilities.

(defun custom-split-regexp-maybe (regexp)
  "If REGEXP is a string, split it to a list at `\\|'.
You can get the original back from the result with:
  (mapconcat \\='identity result \"\\|\")

IF REGEXP is not a string, return it unchanged."
  (if (stringp regexp)
      (split-string regexp "\\\\|")
    regexp))

(defun custom-unlispify-tag-name (symbol)
  "SYMBOL's `custom-tag', or its name as capitalized words."
  (or (get symbol 'custom-tag)
      (capitalize (replace-regexp-in-string "[-:/]+" " " (symbol-name symbol)))))

(defun custom-variable-prompt ()
  "Prompt for a user option, defaulting to the variable at point.
Return a list suitable for use in `interactive'."
  (let* ((v (variable-at-point))
         (default (and (symbolp v) (custom-variable-p v) (symbol-name v)))
         (enable-recursive-minibuffers t)
         (val (completing-read (format-prompt "Option" default)
                               obarray 'custom-variable-p t nil nil default)))
    (list (if (equal val "")
              (if (symbolp v) v nil)
            (intern val)))))

;;; Setting options.

(defun custom-prompt-variable (prompt-var prompt-val &optional comment)
  "Prompt for a variable and a value and return them as a list.
PROMPT-VAR is the prompt for the variable, and PROMPT-VAL is the
prompt for the value.  The %s escape in PROMPT-VAL is replaced with
the name of the variable.

If the variable has a `variable-interactive' property, that is used as if
it were the arg to `interactive' (which see) to interactively read the value.

If the variable has a `custom-type' property, it must be a widget and the
`:prompt-value' property of that widget will be used for reading the value.
If the variable also has a `custom-get' property, that is used for finding
the current value of the variable, otherwise `symbol-value' is used.

If optional COMMENT argument is non-nil, also prompt for a comment and return
it as the third element in the list."
  (let* ((var (read-variable prompt-var))
	 (minibuffer-help-form `(describe-variable ',var))
	 (val
	  (let ((prop (get var 'variable-interactive))
		(type (get var 'custom-type))
		(prompt (format prompt-val var)))
            (setq type (ensure-list type))
	    (cond (prop
		   (call-interactively `(lambda (arg)
					  (interactive ,prop)
					  arg)))
		  (type
		   (widget-prompt-value type
					prompt
					(if (boundp var)
                                            (funcall
                                             (or (get var 'custom-get) 'symbol-value)
                                             var))
					(not (boundp var))))
		  (t
		   (eval-minibuffer prompt))))))
    (if comment
 	(list var val
 	      (read-string "Comment: " (get var 'variable-comment)))
      (list var val))))

;;;###autoload
(defun customize-set-value (variable value &optional comment)
  "Set VARIABLE to VALUE, and return VALUE.  VALUE is a Lisp object.

If VARIABLE has a `variable-interactive' property, that is used as if
it were the arg to `interactive' (which see) to interactively read the value.

If VARIABLE has a `custom-type' property, it must be a widget and the
`:prompt-value' property of that widget will be used for reading the value.

If given a prefix (or a COMMENT argument), also prompt for a comment."
  (interactive (custom-prompt-variable "Set variable: "
				       "Set %s to value: "
				       current-prefix-arg))
  (cond ((string= comment "")
 	 (put variable 'variable-comment nil))
 	(comment
 	 (put variable 'variable-comment comment)))
  (set variable value))

;;;###autoload
(defun customize-set-variable (variable value &optional comment)
  "Set the default for VARIABLE to VALUE, and return VALUE.
VALUE is a Lisp object.

If VARIABLE has a `custom-set' property, that is used for setting
VARIABLE, otherwise `set-default' is used.

If VARIABLE has a `variable-interactive' property, that is used as if
it were the arg to `interactive' (which see) to interactively read the value.

If VARIABLE has a `custom-type' property, it must be a widget and the
`:prompt-value' property of that widget will be used for reading the value.

If given a prefix (or a COMMENT argument), also prompt for a comment."
  (interactive (custom-prompt-variable "Set variable: "
				       "Set customized value for %s to: "
				       current-prefix-arg))
  (custom-load-symbol variable)
  (custom-push-theme 'theme-value variable 'user 'set (custom-quote value))
  (funcall (or (get variable 'custom-set) #'set-default) variable value)
  (put variable 'customized-value (list (custom-quote value)))
  (cond ((string= comment "")
 	 (put variable 'variable-comment nil)
 	 (put variable 'customized-variable-comment nil))
 	(comment
 	 (put variable 'variable-comment comment)
 	 (put variable 'customized-variable-comment comment)))
  value)

;;;###autoload
(defun setopt--set (variable value)
  "Set VARIABLE to VALUE through its `:set'.
Warn when VALUE does not fit its `:type'."
  (custom-load-symbol variable)
  (let* ((type (get variable 'custom-type)))
    (if (not (or type (get variable 'standard-value)))
        ;; `custom-declare-variable' has not run yet.  Postpone the check.
        (push value (get variable 'custom-check-values))
      (unless (widget-apply (widget-convert type) :match value)
        (warn "Value does not match %S's type `%S': %S" variable type value))))
  (funcall (or (get variable 'custom-set) #'set-default) variable value))

;;;###autoload
(defcustom setopt-local-type-mismatch nil
  "Behavior of `setopt-local’ if value's type doesn't match its definition.
If nil, emit a warning, but accept the mismatched value.
If the symbol `accept', ignore type mismatch warning and assign the value.
If the symbol `discard', ignore warning and discard the mismatched value.
If any other non-nil value, prompt whether to accept or discard the value.
Note: Accepting mismatched values may result in unexpected behavior."
  :type '(choice (const :tag "Emit a warning and accept the type value" nil)
                 (const :tag "Prompt to accept or discard the value" t)
                 (const :tag "Ignore the warning and accept the value" accept)
                 (const :tag "Ignore the warning and discard the value" discard))
  :version "32.1"
  :safe #'symbolp
  :group 'customize)

;;;###autoload
(defmacro setopt-local (&rest pairs)
  "Set buffer local VARIABLE/VALUE pairs, and return the final VALUE.
This is like `setq-local', but is meant for user options instead of
plain variables.  This means that `setopt-local' will execute any
`custom-set' form associated with VARIABLE.  Unlike `setopt',
`setopt-local' does not affect a user option's global value.

Note that `setopt-local' will emit a warning if the type of a VALUE does
not match the type of the corresponding VARIABLE as declared by
`defcustom'.  (VARIABLE will be assigned the value even if it doesn't
match the type.)

Signal an error if a `custom-set' form does not support the
`buffer-local' argument.

\(fn [VARIABLE VALUE]...)"
  (declare (debug setq))
  (unless (evenp (length pairs))
    (signal 'wrong-number-of-arguments (list 'setopt-local (length pairs))))
  (let ((expr nil))
    (while pairs
      (unless (symbolp (car pairs))
        (error "Attempting to set a non-symbol: %s" (car pairs)))
      (push `(setopt--set-local ',(car pairs) ,(cadr pairs))
            expr)
      (setq pairs (cddr pairs)))
    (macroexp-progn (nreverse expr))))

(defun setopt--local-accept-p (variable value)
  "Whether VALUE may go to VARIABLE's local value, by `setopt-local-type-mismatch'."
  (let ((type (get variable 'custom-type)))
    (or (null type)
        (widget-apply (widget-convert type) :match value)
        (let ((msg (format-message "Value does not match %S's type `%S': %S"
                                   variable type value)))
          (pcase setopt-local-type-mismatch
            ('accept t)
            ('discard nil)
            ('nil (warn msg) t)
            (_ (eq ?a (car (read-multiple-choice
                            msg '((?a "accept" "Accept") (?d "discard" "Discard")))))))))))

;;;###autoload
(defun setopt--set-local (variable value)
  "Set a buffer local VARIABLE to VALUE.
Consult `setopt-local-type-mismatch'."
  (custom-load-symbol variable)
  (when (setopt--local-accept-p variable value)
    (condition-case _
        (funcall (or (get variable 'custom-set)
                     (lambda (x v &optional _) (set-local x v)))
                 variable value 'buffer-local)
      (wrong-number-of-arguments
       (warn "The setter of %S lacks support for setopt-local" variable)
       (set-local variable value)))))

;;;###autoload
(defun customize-save-variable (variable value &optional comment)
  "Set the default for VARIABLE to VALUE, as `customize-set-variable' does.
Return VALUE.  Nothing is written: the live image keeps the value, and
a value meant to outlive the image goes in the init, by its owner.
VARIABLE is marked saved, as GNU marks it, with COMMENT as its comment."
  (interactive (custom-prompt-variable "Set variable: "
				       "Set value for %s to: "
				       current-prefix-arg))
  (funcall (or (get variable 'custom-set) 'set-default) variable value)
  (put variable 'saved-value (list (custom-quote value)))
  (custom-push-theme 'theme-value variable 'user 'set (custom-quote value))
  (cond ((string= comment "")
 	 (put variable 'variable-comment nil)
 	 (put variable 'saved-variable-comment nil))
 	(comment
 	 (put variable 'variable-comment comment)
 	 (put variable 'saved-variable-comment comment)))
  (put variable 'customized-value nil)
  (put variable 'customized-variable-comment nil)
  value)

;;;###autoload
(defun customize-push-and-save (list-var elts)
  "Add ELTS to LIST-VAR with `add-to-list', then `customize-save-variable' it.
Nothing is written to a file."
  (dolist (entry elts)
    (add-to-list list-var entry))
  (customize-save-variable list-var (symbol-value list-var)))

;;;###autoload
(defun custom-save-all ()
  "Do nothing: settings live in the image, and the init is its owner's.
Kept for packages that call it after setting options."
  nil)

;;;###autoload
(defun customize-save-customized ()
  "Do nothing, as `custom-save-all': the image keeps what was set."
  (interactive)
  (custom-save-all))

;;;###autoload
(defun customize-toggle-option (symbol)
  "Toggle the value of boolean option SYMBOL for this session."
  (interactive (let ((prompt "Toggle boolean option: ") opts)
                 (mapatoms
                  (lambda (sym)
                    (when (eq (get sym 'custom-type) 'boolean)
                      (push sym opts))))
                 (list (intern (completing-read prompt opts nil nil nil nil
                                                (symbol-at-point))))))
  (let* ((setter (or (get symbol 'custom-set) #'set-default))
         (getter (or (get symbol 'custom-get) #'symbol-value))
         (value (condition-case nil
                    (funcall getter symbol)
                  (void-variable (error "`%s' is not bound" symbol))))
         (type (get symbol 'custom-type)))
    (cond
     ((eq type 'boolean))
     ((and (null type)
           (yes-or-no-p
            (format "`%s' doesn't have a type, and has the value %S.  \
Proceed to toggle?" symbol value))))
     ((yes-or-no-p
       (format "`%s' is of type %s, and has the value %S.  \
Proceed to toggle?"
               symbol type value)))
     ((error "Abort toggling of option `%s'" symbol)))
    (message "%s user options `%s'."
             (if (funcall setter symbol (not value))
                 "Enabled" "Disabled")
             symbol)))

;;;###autoload
(defalias 'toggle-option #'customize-toggle-option)

;;; Option and face state, as data.

(defun custom-variable-state (symbol val)
  "Return the state of SYMBOL if its value is VAL.
If SYMBOL has a non-nil `custom-get' property, it overrides VAL.
Possible return values are `standard', `saved', `set', `themed',
`changed', and `rogue'."
  (let* ((get (or (get symbol 'custom-get) 'default-value))
	 (value (if (default-boundp symbol)
		    (funcall get symbol)
		  val))
	 (comment (get symbol 'variable-comment))
	 tmp
	 temp)
    (cond ((progn (setq tmp (get symbol 'customized-value))
		  (setq temp
			(get symbol 'customized-variable-comment))
		  (or tmp temp))
	   (if (condition-case nil
		   (and (equal value (eval (car tmp)))
			(equal comment temp))
		 (error nil))
               (if (custom--standard-value-p symbol value)
                   'standard
	         'set)
	     'changed))
	  ((progn (setq tmp (get symbol 'theme-value))
		  (setq temp (get symbol 'saved-variable-comment))
		  (or tmp temp))
	   (if (condition-case nil
		   (and (equal comment temp)
			(equal value
			       (eval
				(car (custom-variable-theme-value
				      symbol)))))
		 (error nil))
	       (cond
		((eq (caar tmp) 'user) 'saved)
		((eq (caar tmp) 'changed)
		 (if (condition-case nil
			 (and (null comment)
			      (equal value
				     (eval
				      (car (get symbol 'standard-value)))))
		       (error nil))
		     ;; The value was originally set outside
		     ;; custom, but it was set to the standard
		     ;; value (probably an autoloaded defcustom).
		     'standard
		   'changed))
		(t 'themed))
	     'changed))
	  ((setq tmp (get symbol 'standard-value))
	   (if (condition-case nil
		   (and (equal value (eval (car tmp)))
			(equal comment nil))
		 (error nil))
	       'standard
	     'changed))
	  (t 'rogue))))

(defun custom-face-state (face)
  "Return the current state of the face FACE.
This is one of `set', `saved', `changed', `themed', or `rogue'."
  (let* ((comment (get face 'face-comment))
	 (state
	  (cond
	   ((or (get face 'customized-face)
		(get face 'customized-face-comment))
	    (if (equal (get face 'customized-face-comment) comment)
		'set
	      'changed))
	   ((or (get face 'saved-face)
		(get face 'saved-face-comment))
	    (cond ((not (equal (get face 'saved-face-comment) comment))
		   'changed)
		  ((eq 'user (caar (get face 'theme-face)))
		   'saved)
		  ((eq 'changed (caar (get face 'theme-face)))
		   'changed)
		  (t 'themed)))
	   ((get face 'face-defface-spec)
	    (cond (comment 'changed)
		  ((get face 'theme-face) 'themed)
		  (t 'standard)))
	   (t 'rogue))))
    ;; If the user called set-face-attribute to change the default for
    ;; new frames, this face is "set outside of Customize".
    (if (and (not (eq state 'rogue))
	     (get face 'face-modified))
	'changed
      state)))

;;; Versions.

;; Packages will update this variable, so make it available.
;;;###autoload
(defvar customize-package-emacs-version-alist nil
  "Alist mapping versions of a package to Emacs versions.
We use this for packages that have their own names, but are released
as part of Emacs itself.

Each elements looks like this:

     (PACKAGE (PVERSION . EVERSION)...)

Here PACKAGE is the name of a package, as a symbol.  After
PACKAGE come one or more elements, each associating a
package version PVERSION with the first Emacs version
EVERSION in which it (or a subsequent version of PACKAGE)
was first released.  Both PVERSION and EVERSION are strings.
PVERSION should be a string that this package used in
the :package-version keyword for `defcustom', `defgroup',
and `defface'.

For example, the MH-E package updates this alist as follows:

     (add-to-list \\='customize-package-emacs-version-alist
                  \\='(MH-E (\"6.0\" . \"22.1\") (\"6.1\" . \"22.1\")
                         (\"7.0\" . \"22.1\") (\"7.1\" . \"22.1\")
                         (\"7.2\" . \"22.1\") (\"7.3\" . \"22.1\")
                         (\"7.4\" . \"22.1\") (\"8.0\" . \"22.1\")))

The value of PACKAGE needs to be unique and it needs to match the
PACKAGE value appearing in the :package-version keyword.  Since
the user might see the value in an error message, a good choice is
the official name of the package, such as MH-E or Gnus.")

(defun customize-package-emacs-version (symbol package-version)
  "Return the Emacs version in which SYMBOL's meaning last changed.
PACKAGE-VERSION has the form (PACKAGE . VERSION).  We use
`customize-package-emacs-version-alist' to find the version of
Emacs that is associated with version VERSION of PACKAGE."
  (let (package-versions emacs-version)
    (cond ((not (listp package-version))
           (message "Invalid package-version value for %s" symbol))
          ((setq package-versions (assq (car package-version)
                                        customize-package-emacs-version-alist))
           (setq emacs-version
                 (cdr (assoc (cdr package-version) package-versions)))
           (unless emacs-version
             (message "%s version %s not found in %s" symbol
                      (cdr package-version)
                      "customize-package-emacs-version-alist")))
          (t
           (message "Package %s version %s lists no corresponding Emacs version"
                    (car package-version)
                    (cdr package-version))))
    emacs-version))

(defun customize-version-lessp (version1 version2)
  "Whether VERSION1 is before VERSION2, comparing major and minor numbers."
  (if (numberp version2)
      (setq version2 (prin1-to-string version2)))
  (let (major1 major2 minor1 minor2)
    (string-match "\\([0-9]+\\)\\(\\.\\([0-9]+\\)\\)?" version1)
    (setq major1 (read (or (match-string 1 version1) "0")))
    (setq minor1 (read (or (match-string 3 version1) "0")))
    (string-match "\\([0-9]+\\)\\(\\.\\([0-9]+\\)\\)?" version2)
    (setq major2 (read (or (match-string 1 version2) "0")))
    (setq minor2 (read (or (match-string 3 version2) "0")))
    (or (< major1 major2)
	(and (= major1 major2)
	     (< minor1 minor2)))))

;;; The types `:type' names.

(defvar widget-face-prompt-value-history nil
  "History of input to `widget-face-prompt-value'.")

(define-widget 'face 'symbol
  "A Lisp face name."
  :tag "Face"
  :value 'default
  :match (lambda (_widget value) (facep value))
  :completions (apply-partially #'completion-table-with-predicate
                                obarray #'facep 'strict)
  :prompt-match 'facep
  :prompt-history 'widget-face-prompt-value-history
  :validate (lambda (widget)
	      (unless (facep (widget-value widget))
		(widget-put widget
			    :error (format "Invalid face: %S"
					   (widget-value widget)))
		widget)))

(define-widget 'hook 'list
  "An Emacs Lisp hook."
  :value-to-internal (lambda (_widget value)
		       (if (and value (symbolp value))
			   (list value)
			 value))
  :match (lambda (widget value)
	   (or (symbolp value)
	       (widget-group-match widget value)))
  ;; Avoid adding undefined functions to the hook, especially for
  ;; things like `find-file-hook' or even more basic ones, to avoid
  ;; chaos.
  :set (lambda (symbol value)
	 (dolist (elt value)
	   (if (fboundp elt)
	       (add-hook symbol elt))))
  :convert-widget 'custom-hook-convert-widget
  :tag "Hook")

(defun custom-hook-convert-widget (widget)
  "Give the `hook' WIDGET its arguments, a checklist of its `:options' first."
  (let* ((options (widget-get widget :options))
	 (other '(editable-list :inline t
				:entry-format "%i %d%v"
				(function :format " %v")))
	 (args (if options
		   (list `(checklist :inline t
				     ,@(mapcar (lambda (entry)
						 `(function-item ,entry))
					       options))
			 other)
		 (list other))))
    (widget-put widget :args args)
    widget))

(defvar widget-fringe-bitmap-prompt-value-history nil
  "History of input to `widget-fringe-bitmap-prompt-value'.")

;; In no-X builds, fringe.el isn't preloaded.
(autoload 'fringe-bitmap-p "fringe")

(define-widget 'fringe-bitmap 'symbol
  "A Lisp fringe bitmap name."
  :format "%v"
  :tag "Fringe bitmap"
  :match (lambda (_widget value)
           (or (not (boundp 'fringe-bitmaps))
               (fringe-bitmap-p value)))
  :completions (apply-partially #'completion-table-with-predicate
                                obarray #'fringe-bitmap-p 'strict)
  :prompt-match 'fringe-bitmap-p
  :prompt-history 'widget-fringe-bitmap-prompt-value-history
  :validate (lambda (widget)
	      (unless (fringe-bitmap-p (widget-value widget))
		(widget-put widget
			    :error (format "Invalid fringe bitmap: %S"
					   (widget-value widget)))
		widget)))

;;; Icons.

;;;###autoload
(defun custom-theme-set-icons (theme &rest specs)
  "Apply a list of icon specs associated with THEME.
THEME should be a symbol, and SPECS are icon name/spec pairs.
See `define-icon' for details."
  (custom-check-theme theme)
  (pcase-dolist (`(,icon ,spec) specs)
    (custom-push-theme 'theme-icon icon theme 'set spec)))

;;;###autoload
(defun custom-set-icons (&rest args)
  "Install user customizations of icon specs specified in ARGS.
These settings are registered as theme `user'.
The arguments should each be a list of the form:

  (SYMBOL EXP)

This stores EXP (without evaluating it) as the saved spec for SYMBOL."
  (apply #'custom-theme-set-icons 'user args))

;;; The custom file, read and never written.

;;;###autoload
(defcustom custom-file nil
  "A file of settings that a session may load at startup.
Nothing writes it: settings live in the image, and the ones meant to
outlive it go in the init.  A file named here holds what the user put
there, usually `custom-set-variables' and `custom-set-faces' forms."
  :type '(choice (const :tag "None" nil) file)
  :group 'customize)

(defun custom-file (&optional no-error)
  "The file named by the variable `custom-file', expanded, or the init.
With no init and NO-ERROR nil, signal; with NO-ERROR, return nil."
  (cond ((or custom-file user-init-file)
         (file-chase-links (expand-file-name (or custom-file user-init-file))))
        (no-error nil)
        (t (user-error "No custom file: the session loaded no init"))))

;;; The `customize-*' commands, which describe.

(define-button-type 'help-customize-group
  :supertype 'help-xref
  'help-function #'customize-group
  'help-echo "mouse-2, RET: describe this group")

(defun custom--image-only (what)
  "Say that WHAT is gone, and where settings live instead."
  (message "%s is gone: settings live in the image; write lasting ones in your init"
           what))

(defun custom--member-button (symbol kind)
  "The button type that describes SYMBOL, a group member of KIND."
  (pcase kind
    ('custom-group 'help-customize-group)
    ('custom-face 'help-face)
    (_ (and (boundp symbol) 'help-variable))))

(defun custom--member-summary (symbol kind)
  "The first line of SYMBOL's documentation, as a member of KIND."
  (let ((doc (pcase kind
               ('custom-group (get symbol 'group-documentation))
               ('custom-face (face-documentation symbol))
               (_ (documentation-property symbol 'variable-documentation t)))))
    (if doc (car (split-string doc "\n")) "")))

(defun custom--describe-members (title doc members)
  "Show TITLE, DOC and MEMBERS, each (SYMBOL KIND), as buttons in a help buffer."
  (with-help-window (help-buffer)
    (with-current-buffer standard-output
      (insert title "\n\n" (or doc "Not documented.") "\n\n")
      (pcase-dolist (`(,symbol ,kind) (sort (copy-sequence members)
                                            (lambda (a b) (string< (car a) (car b)))))
        (let ((button (custom--member-button symbol kind)))
          (if button
              (help-insert-xref-button (symbol-name symbol) button symbol)
            (insert (symbol-name symbol))))
        (insert "  " (custom--member-summary symbol kind) "\n")))))

(defun customize-read-group ()
  "Read the name of a customization group, as a string."
  (let ((completion-ignore-case t))
    (completing-read (format-prompt "Group" "emacs")
                     obarray
                     (lambda (symbol)
                       (or (and (get symbol 'custom-loads)
                                (not (get symbol 'custom-autoload)))
                           (get symbol 'custom-group)))
                     t)))

;;;###autoload
(defun customize-group (&optional group _other-window)
  "Describe GROUP: its documentation, and its members as help buttons.
GROUP is a symbol or its name; it defaults to `emacs'."
  (interactive (list (customize-read-group)))
  (let ((group (if (or (null group) (equal group "")) 'emacs (intern-soft group))))
    (unless (and group (or (get group 'custom-loads) (get group 'custom-group)))
      (user-error "No group %s" group))
    (custom-load-symbol group)
    (help-setup-xref (list #'customize-group group) (called-interactively-p 'interactive))
    (custom--describe-members (format-message "`%s' is a group of user options." group)
                              (get group 'group-documentation)
                              (get group 'custom-group))))

;;;###autoload
(defun customize-group-other-window (&optional group)
  "Describe GROUP, as `customize-group' does."
  (interactive (list (customize-read-group)))
  (customize-group group))

;;;###autoload
(defun customize ()
  "Describe the root group, `emacs'."
  (interactive)
  (customize-group 'emacs))

;;;###autoload
(defalias 'customize-browse #'customize)

;;;###autoload
(defun customize-mode (mode)
  "Describe the group of options of MODE, the current major mode by default."
  (interactive (list (if current-prefix-arg
                         (intern (completing-read (format-prompt "Mode" major-mode)
                                                  obarray #'custom-group-of-mode
                                                  t nil nil (symbol-name major-mode)))
                       major-mode)))
  (let ((group (custom-group-of-mode mode)))
    (unless group (user-error "No group for %s" mode))
    (customize-group group)))

;;;###autoload
(defun customize-option (symbol)
  "Describe the user option SYMBOL."
  (interactive (custom-variable-prompt))
  (unless symbol (user-error "No option named"))
  (describe-variable symbol))

;;;###autoload
(defalias 'customize-variable #'customize-option)

;;;###autoload
(defalias 'customize-option-other-window #'customize-option)

;;;###autoload
(defalias 'customize-variable-other-window #'customize-option)

;;;###autoload
(defun customize-face (&optional face _other-window)
  "Describe FACE, or the face at point."
  (interactive (list (read-face-name "Describe face" (or (face-at-point t t) 'default) t)))
  (describe-face (or face 'default)))

;;;###autoload
(defalias 'customize-face-other-window #'customize-face)

;;;###autoload
(defun customize-icon (icon &optional _other-window)
  "Describe ICON."
  (interactive (list (intern (completing-read "Describe icon: " obarray
                                              (lambda (s) (get s 'icon--properties)) t))))
  (describe-icon icon))

;;;###autoload
(defun customize-apropos (pattern &optional _type)
  "List the user options whose names match PATTERN, as `apropos-user-option' does."
  (interactive (list (read-string "Options matching (word list or regexp): ")))
  (apropos-user-option pattern))

;;;###autoload
(defalias 'customize-apropos-options #'customize-apropos)

;;;###autoload
(defalias 'customize-apropos-groups #'customize-apropos)

;;;###autoload
(defun customize-apropos-faces (pattern)
  "List the faces whose names match PATTERN, as `list-faces-display' does."
  (interactive (list (read-regexp "Faces matching: ")))
  (list-faces-display pattern))

;;;###autoload
(defun custom-buffer-create (options &optional name _description)
  "Describe OPTIONS, a list of (SYMBOL KIND), in a help buffer titled NAME."
  (custom--describe-members (or name "Options") nil options))

;;;###autoload
(defalias 'custom-buffer-create-other-window #'custom-buffer-create)

(defun custom--menu (name symbol)
  "A menu named NAME whose one item describes the group SYMBOL."
  (list name (vector "Describe Options..." `(customize-group ',symbol) t)))

;;;###autoload
(defun customize-menu-create (symbol &optional name)
  "A menu, named NAME or \"Customize\", whose one item describes the group SYMBOL."
  (custom--menu (or name "Customize") symbol))

;;;###autoload
(defun custom-menu-create (symbol)
  "A menu named after the group SYMBOL, whose one item describes it."
  (custom--menu (custom-unlispify-tag-name symbol) symbol))

;;;###autoload
(defun customize-changed (&optional _since-version)
  "Say that listing options by version is gone: settings live in the image."
  (interactive)
  (custom--image-only "Listing options by version"))

;;;###autoload
(defun customize-saved ()
  "Say that listing saved options is gone: settings live in the image."
  (interactive)
  (custom--image-only "Listing saved options"))

;;;###autoload
(defun customize-unsaved ()
  "Say that listing unsaved options is gone: settings live in the image."
  (interactive)
  (custom--image-only "Listing unsaved options"))

;;;###autoload
(defun customize-rogue ()
  "Say that listing rogue options is gone: settings live in the image."
  (interactive)
  (custom--image-only "Listing rogue options"))

;;;###autoload
(defun customize-dirlocals (&optional _filename)
  "Say that customize for directory variables is gone: settings live in the image."
  (interactive)
  (custom--image-only "Customize for directory variables"))

;;;###autoload
(defalias 'customize-changed-options #'customize-changed)

;;;###autoload
(defalias 'customize-customized #'customize-unsaved)

(provide 'cus-edit)

;;; cus-edit.el ends here
