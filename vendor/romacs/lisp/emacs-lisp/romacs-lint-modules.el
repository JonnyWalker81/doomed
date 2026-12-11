;;; romacs-lint-modules.el --- Module boundaries of Romacs's own Lisp  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Romacs's Lisp keeps one obarray, so a module's boundary is a rule this
;; file holds statically, from what the tree already says: lisp/bundled.json's
;; subsystem directories, each file's `provide's and `require's, and the
;; names its defining forms give.  No file declares anything for it.
;;
;;   error    a `require' that closes a cycle among Romacs's own files,
;;            given in each file of the cycle.
;;   warning  a `--' name another subsystem owns; a name a higher layer
;;            owns, one that requires this file directly or not, given in
;;            the lower file and in each higher one whose names it reads.
;;
;; A file owns the names it defines in its namespaces: `romacs-', and in a
;; subsystem directory the first word of its file name too (`lean-',
;; `documents-'), so a Romacs file that redefines a function of GNU's owns
;; nothing of GNU's.  A `defvar' with no value and a `declare-function'
;; define nothing: they name what another file owns.  A subsystem is the
;; directory under lisp/ a file is in, `lisp' for one directly there.
;; The edges of the require graph are the requires a file runs as it
;; loads: a `require' inside a function is a reach, not an edge.
;;
;; `romacs-lint' gives `romacs-lint-modules-findings' for each own file,
;; whose text holds no line number, so a finding the base also gives is
;; the same one (tools/romacs-lint).

;;; Code:

(require 'cl-lib)
(require 'subr-x)

;;;; Reading

(defun romacs-lint-modules-read (text)
  "TEXT's top-level forms as (FORMS . ERROR): each form (LINE . FORM),
ERROR what stopped the reader short of the end, or nil."
  (with-temp-buffer
    (insert text)
    (goto-char (point-min))
    (let (forms problem)
      (condition-case err
          (while (progn (while (progn (skip-chars-forward " \t\n\f\r") (eq (char-after) ?\;)) (forward-line))
                        (not (eobp)))
            (let ((line (line-number-at-pos)))
              (setq problem (format "the form at line %d: " line))
              (push (cons line (read (current-buffer))) forms)
              (setq problem nil)))
        (end-of-file (setq problem (concat problem "the file ends inside it")))
        (error (setq problem (concat problem (error-message-string err)))))
      (cons (nreverse forms) problem))))

(defun romacs-lint-modules--file-forms (file)
  "FILE's top-level forms as `romacs-lint-modules-read' gives them, those
before a form that does not read."
  (car (romacs-lint-modules-read (with-temp-buffer (insert-file-contents file) (buffer-string)))))

;;;; The tree's layout

(defun romacs-lint-modules--layout (root)
  "The tree at ROOT's lisp/bundled.json, as an alist, or nil."
  (let ((file (and root (expand-file-name "lisp/bundled.json" root))))
    (and file (file-readable-p file)
         (with-temp-buffer
           (insert-file-contents file)
           (json-parse-buffer :object-type 'alist :array-type 'list)))))

(defun romacs-lint-modules--relative (file root)
  "FILE's path from ROOT; for a base's copy outside ROOT, from its lisp/."
  (if (and root (file-in-directory-p file root))
      (file-relative-name file root)
    (and (string-match "/\\(lisp/.*\\)\\'" file) (match-string 1 file))))

(defun romacs-lint-modules--own-p (relative layout)
  "Non-nil when RELATIVE, a path from the tree's root, is Romacs's own Lisp
by LAYOUT, the tree's lisp/bundled.json (see `romacs-lint-modules-own-file-p')."
  (and relative layout (string-prefix-p "lisp/" relative)
       (let ((top (cadr (split-string relative "/"))))
         (and (not (member relative (alist-get 'files layout)))
              (not (equal top (alist-get 'packages layout)))
              (or (member top (append (alist-get 'directories layout) (alist-get 'off_path layout)))
                  (string-prefix-p "romacs-" (file-name-nondirectory relative)))))))

(defun romacs-lint-modules-own-file-p (file root)
  "Non-nil when FILE is Romacs's own Lisp, which documents every public
definition: a file of a subsystem directory or of the VM's halves, or a
`romacs-' file elsewhere on the load-path, as ROOT's lisp/bundled.json
lays the tree out (`romacs-bundled-autoloads' reads it so too).  Not a
bundled package's, nor a file that json names from outside (`files').
FILE may be a base's copy outside ROOT, at its path under a lisp/."
  (romacs-lint-modules--own-p (romacs-lint-modules--relative file root)
                              (romacs-lint-modules--layout root)))

(defun romacs-lint-modules--subsystem (relative)
  "The subsystem of own file RELATIVE: the directory under lisp/ it is
in, `lisp' for a file directly there."
  (let ((parts (split-string relative "/")))
    (if (cddr parts) (cadr parts) "lisp")))

(defun romacs-lint-modules--namespaces (relative layout)
  "The name prefixes own file RELATIVE owns: `romacs', and in a subsystem
directory of LAYOUT the first word of its file name."
  (delete-dups
   (cons "romacs" (and (member (romacs-lint-modules--subsystem relative) (alist-get 'directories layout))
                       (list (car (split-string (file-name-base relative) "-")))))))

(defun romacs-lint-modules--owns-p (name namespaces)
  "Non-nil when symbol NAME is in one of NAMESPACES, name prefixes."
  (let ((text (symbol-name name)))
    (cl-some (lambda (prefix) (string-prefix-p (concat prefix "-") text)) namespaces)))

;;;; What a form defines, loads and names

(defun romacs-lint-modules--suffixed (name suffixes)
  "NAME with each of SUFFIXES appended, as symbols."
  (mapcar (lambda (suffix) (intern (concat (symbol-name name) suffix))) suffixes))

(defun romacs-lint-modules--struct-names (head slots)
  "The names (cl-defstruct HEAD . SLOTS) defines: its type, constructors,
predicate, copier and slot accessors."
  (let ((name (if (consp head) (car head) head))
        (options (and (consp head) (cdr head))))
    (when (and name (symbolp name))
      (let* ((conc (assq :conc-name (cl-remove-if-not #'consp options)))
             (prefix (cond ((null conc) (format "%s-" name)) ((cadr conc) (format "%s" (cadr conc))) (t ""))))
        (append (cons name (romacs-lint-modules--suffixed name '("-p")))
                (list (intern (format "make-%s" name)) (intern (format "copy-%s" name)))
                (cl-loop for option in options
                         when (and (eq (car-safe option) :constructor) (cadr option) (symbolp (cadr option)))
                         collect (cadr option))
                (cl-loop for slot in (if (stringp (car slots)) (cdr slots) slots)
                         for slot-name = (if (consp slot) (car slot) slot)
                         when (and slot-name (symbolp slot-name) (not (keywordp slot-name)))
                         collect (intern (concat prefix (symbol-name slot-name)))))))))

(defun romacs-lint-modules--defined (form)
  "The names top-level FORM defines, those it generates too (a mode's
hook and map, a structure's accessors).  A `defvar' with no value, a
`declare-function' and a method define nothing.  A `progn' or an
`eval-and-compile' defines what its forms do."
  (pcase form
    (`(,(or 'progn 'eval-and-compile 'eval-when-compile) . ,body)
     (and (proper-list-p body) (mapcan #'romacs-lint-modules--defined body)))
    (`(,(or 'defun 'defmacro 'defsubst 'cl-defun 'cl-defmacro 'cl-defsubst 'cl-defgeneric 'define-inline
            'defconst 'defcustom 'defface 'defgroup 'defvar-local 'defvar-keymap)
       ,(and name (pred symbolp)) . ,_)
     (and name (list name)))
    (`(defvar ,(and name (pred symbolp)) ,_ . ,_) (and name (list name)))
    (`(defalias (quote ,(and name (pred symbolp))) . ,_) (list name))
    (`(,(or 'define-minor-mode 'define-globalized-minor-mode) ,(and name (pred symbolp)) . ,_)
     (romacs-lint-modules--suffixed name '("" "-hook" "-map")))
    (`(define-derived-mode ,(and name (pred symbolp)) . ,_)
     (romacs-lint-modules--suffixed name '("" "-hook" "-map" "-syntax-table" "-abbrev-table")))
    (`(cl-defstruct ,head . ,slots) (romacs-lint-modules--struct-names head slots))))

(defun romacs-lint-modules--features (head form)
  "The features top-level FORM gives to HEAD, `require' or `provide', as
it loads: at top level, or in a `progn' or an `eval-*-compile'."
  (pcase form
    (`(,(or 'progn 'eval-and-compile 'eval-when-compile) . ,body)
     (and (proper-list-p body) (mapcan (lambda (inner) (romacs-lint-modules--features head inner)) body)))
    (`(,(pred (eq head)) (quote ,(and feature (pred symbolp))) . ,_) (list feature))))

(defconst romacs-lint-modules--feature-heads
  '(require provide featurep with-eval-after-load eval-after-load)
  "Heads whose first argument names a feature.")

(defun romacs-lint-modules--mentions (form)
  "Every symbol FORM names, quoted ones too, each once, in order.
Neither nil, t nor a keyword is a name, nor a feature a form of
`romacs-lint-modules--feature-heads' names (a feature is no definition),
nor the group after a `:group', which files a definition for Customize."
  (let ((seen (make-hash-table :test #'eq)) found)
    (cl-labels ((walk (x)
                  (when (and (consp x) (memq (car x) romacs-lint-modules--feature-heads))
                    (setq x (cons (car x) (cdr-safe (cdr x)))))
                  (while (consp x)
                    (if (eq (car x) :group)
                        (setq x (cdr-safe (cdr x)))
                      (walk (car x))
                      (setq x (cdr x))))
                  (cond ((vectorp x) (mapc #'walk x))
                        ((and x (symbolp x) (not (eq x t)) (not (keywordp x)) (not (gethash x seen)))
                         (puthash x t seen)
                         (push x found)))))
      (walk form))
    (nreverse found)))

(defun romacs-lint-modules--form-name (form)
  "What top-level FORM defines or declares first, or nil."
  (or (car (romacs-lint-modules--defined form))
      (and (memq (car-safe form) '(cl-defmethod defvar)) (symbolp (cadr form)) (cadr form))))

(defun romacs-lint-modules--where (form)
  "How a finding in top-level FORM begins: \"in NAME: \", NAME what it
defines, or nothing."
  (let ((name (romacs-lint-modules--form-name form)))
    (if name (format "in %s: " name) "")))

(defun romacs-lint-modules--in (form)
  "\" (in NAME)\", NAME what top-level FORM defines, or nothing."
  (let ((name (romacs-lint-modules--form-name form)))
    (if name (format " (in %s)" name) "")))

;;;; The index of the tree

(cl-defstruct (romacs-lint-modules--node (:constructor romacs-lint-modules--make-node) (:copier nil))
  "One own file of the tree: its PATH from the root, its SUBSYSTEM, its
FORMS as (LINE . FORM), the features it PROVIDES, the (LINE . FEATURE)s
it REQUIRES as it loads, the names it DEFINES and the ones of those it OWNS."
  path subsystem forms provides requires defines owns)

(cl-defstruct (romacs-lint-modules--index (:constructor romacs-lint-modules--make-index) (:copier nil))
  "The own files of a tree: NODES by path, the path that PROVIDES each
feature, the paths that OWN each name, and the paths that require each
path as they load (REQUIRED-BY)."
  (nodes (make-hash-table :test #'equal))
  (provides (make-hash-table :test #'eq))
  (owners (make-hash-table :test #'eq))
  (required-by (make-hash-table :test #'equal)))

(defun romacs-lint-modules--node-of (path forms layout)
  "The node of own file PATH, whose top-level FORMS are (LINE . FORM), by
LAYOUT, the tree's lisp/bundled.json."
  (let ((namespaces (romacs-lint-modules--namespaces path layout))
        (defines (delete-dups (mapcan (lambda (entry) (romacs-lint-modules--defined (cdr entry))) forms))))
    (romacs-lint-modules--make-node
     :path path :subsystem (romacs-lint-modules--subsystem path) :forms forms
     :provides (mapcan (lambda (entry) (romacs-lint-modules--features 'provide (cdr entry))) forms)
     :requires (mapcan (lambda (entry)
                         (mapcar (lambda (feature) (cons (car entry) feature))
                                 (romacs-lint-modules--features 'require (cdr entry))))
                       forms)
     :defines defines
     :owns (cl-remove-if-not (lambda (name) (romacs-lint-modules--owns-p name namespaces)) defines))))

(defun romacs-lint-modules--tree (root layout)
  "The paths from ROOT of the tree's own Lisp files, by LAYOUT."
  (let ((packages (expand-file-name (concat "lisp/" (alist-get 'packages layout)) root)))
    (cl-loop for file in (directory-files-recursively
                          (expand-file-name "lisp" root) "\\.el\\'" nil
                          (lambda (directory) (not (file-equal-p directory packages))))
             for relative = (file-relative-name file root)
             when (romacs-lint-modules--own-p relative layout) collect relative)))

(defun romacs-lint-modules--edges (index path)
  "The (LINE . TARGET) of each own file TARGET that PATH requires as it
loads, by INDEX: a feature no own file provides is no edge.  PATH itself
is one when it requires a feature it provides, a cycle of one."
  (cl-loop for (line . feature) in (romacs-lint-modules--node-requires
                                    (gethash path (romacs-lint-modules--index-nodes index)))
           for target = (gethash feature (romacs-lint-modules--index-provides index))
           when target collect (cons line target)))

(defun romacs-lint-modules--index (path forms root layout)
  "The own Lisp of the tree at ROOT by LAYOUT, PATH's file read as FORMS."
  (let ((index (romacs-lint-modules--make-index)))
    (dolist (each (cons path (delete path (romacs-lint-modules--tree root layout))))
      (let ((node (romacs-lint-modules--node-of
                   each (if (equal each path) forms
                          (romacs-lint-modules--file-forms (expand-file-name each root)))
                   layout)))
        (puthash each node (romacs-lint-modules--index-nodes index))
        (dolist (feature (romacs-lint-modules--node-provides node))
          (puthash feature each (romacs-lint-modules--index-provides index)))
        (dolist (name (romacs-lint-modules--node-owns node))
          (cl-pushnew each (gethash name (romacs-lint-modules--index-owners index)) :test #'equal))))
    (maphash (lambda (each _node)
               (pcase-dolist (`(,_ . ,target) (romacs-lint-modules--edges index each))
                 (cl-pushnew each (gethash target (romacs-lint-modules--index-required-by index)) :test #'equal)))
             (romacs-lint-modules--index-nodes index))
    index))

;;;; The require graph

(defun romacs-lint-modules--search (from next)
  "What FROM reaches by NEXT, a function from a path to the paths after
it: a table from each path reached to the one before it on a shortest
way from FROM.  FROM is in it only when a way leads back to it."
  (let ((before (make-hash-table :test #'equal)) (queue (list from)))
    (while queue
      (let ((path (pop queue)) fresh)
        (dolist (target (funcall next path))
          (unless (gethash target before)
            (puthash target path before)
            (push target fresh)))
        (setq queue (append queue (nreverse fresh)))))
    before))

(defun romacs-lint-modules--below (index path)
  "The table `romacs-lint-modules--search' gives of the own files PATH
requires, directly or not, by INDEX."
  (romacs-lint-modules--search
   path (lambda (each) (mapcar #'cdr (romacs-lint-modules--edges index each)))))

(defun romacs-lint-modules--above (index path)
  "The table `romacs-lint-modules--search' gives of the own files that
require PATH, directly or not, by INDEX."
  (romacs-lint-modules--search
   path (lambda (each) (reverse (gethash each (romacs-lint-modules--index-required-by index))))))

(defun romacs-lint-modules--way (before from to)
  "The paths from FROM to TO, both included, by BEFORE, the table
`romacs-lint-modules--search' gave from FROM."
  (let ((way (list to)) (at to))
    (while (not (equal (setq at (gethash at before)) from))
      (push at way))
    (cons from way)))

(defun romacs-lint-modules--cycles (index path)
  "Errors (LINE error TEXT) for each `require' of PATH, by INDEX, that
closes a cycle back to it, each naming the cycle from PATH: a require
of PATH's own feature closes one directly."
  (cl-loop for (line . target) in (romacs-lint-modules--edges index path)
           for below = (romacs-lint-modules--below index target)
           when (gethash path below)
           collect (list line 'error
                         (format "requires %s, which closes a require cycle: %s; fix: move what the lower file takes from the higher one down into it or into a file both require, so the graph is a DAG"
                                 target (string-join (cons path (if (equal target path) (list path)
                                                                  (romacs-lint-modules--way below target path)))
                                                     " -> ")))))

;;;; Boundaries

(defun romacs-lint-modules--leaks (index path)
  "Each name the forms of PATH read upward, by INDEX: a name PATH does
not define whose every owner requires PATH, directly or not, while PATH
requires none of them.  Each is (LINE FORM NAME OWNERS)."
  (let* ((node (gethash path (romacs-lint-modules--index-nodes index)))
         (above (romacs-lint-modules--above index path))
         (below (romacs-lint-modules--below index path))
         (higher (lambda (owner) (and (gethash owner above) (not (gethash owner below)))))
         leaks)
    (pcase-dolist (`(,line . ,form) (romacs-lint-modules--node-forms node))
      (dolist (name (romacs-lint-modules--mentions form))
        (let ((owners (gethash name (romacs-lint-modules--index-owners index))))
          (when (and owners (not (memq name (romacs-lint-modules--node-defines node)))
                     (cl-every higher owners))
            (push (list line form name owners) leaks)))))
    (nreverse leaks)))

(defun romacs-lint-modules--foreign-internal (index node name)
  "The owner of `--' NAME when no owner of it shares NODE's subsystem and
NODE does not define it, by INDEX; else nil."
  (let ((owners (gethash name (romacs-lint-modules--index-owners index)))
        (nodes (romacs-lint-modules--index-nodes index)))
    (and owners (string-search "--" (symbol-name name))
         (not (memq name (romacs-lint-modules--node-defines node)))
         (cl-notany (lambda (owner)
                      (equal (romacs-lint-modules--node-subsystem (gethash owner nodes))
                             (romacs-lint-modules--node-subsystem node)))
                    owners)
         (car owners))))

(defun romacs-lint-modules--internals (index path)
  "Each `--' name of another subsystem the forms of PATH name, by INDEX,
as (LINE FORM NAME OWNER)."
  (let ((node (gethash path (romacs-lint-modules--index-nodes index))))
    (cl-loop for (line . form) in (romacs-lint-modules--node-forms node)
             nconc (cl-loop for name in (romacs-lint-modules--mentions form)
                            for owner = (romacs-lint-modules--foreign-internal index node name)
                            when owner collect (list line form name owner)))))

(defun romacs-lint-modules--internal-findings (index internals)
  "Warnings (LINE warning TEXT) for INTERNALS, `romacs-lint-modules--internals'
of a file, by INDEX."
  (cl-loop for (line form name owner) in internals
           for subsystem = (romacs-lint-modules--node-subsystem
                            (gethash owner (romacs-lint-modules--index-nodes index)))
           collect (list line 'warning
                         (format "%sreaches `%s', internal to %s of subsystem %s; fix: give %s a public entry point (a name without `--') and call that, or move the helper down to a shared lower layer"
                                 (romacs-lint-modules--where form) name owner subsystem subsystem))))

(defun romacs-lint-modules--upward (index path internals)
  "Warnings (LINE warning TEXT) for each name the forms of PATH read from
a higher layer, by INDEX, those of INTERNALS (`romacs-lint-modules--internals')
apart."
  (cl-loop for (line form name owners) in (romacs-lint-modules--leaks index path)
           unless (cl-find-if (lambda (internal) (and (eql (car internal) line) (eq (nth 2 internal) name)))
                              internals)
           collect (list line 'warning
                         (format "%snames `%s' of %s, a higher layer that requires this file; fix: move `%s' down into this file or a lower one both require, or have the higher layer pass it in (a hook, an argument, a variable it sets)"
                                 (romacs-lint-modules--where form) name (string-join owners ", ") name))))

(defun romacs-lint-modules--read-from-below (index path)
  "Warnings (LINE warning TEXT) for each name PATH owns that a file it
requires, directly or not, reads, by INDEX, at the `require' of PATH the
way to that file starts with."
  (let ((below (romacs-lint-modules--below index path)) (edges (romacs-lint-modules--edges index path)))
    (cl-loop for lower being the hash-keys of below
             unless (equal lower path)
             nconc (let ((first (cadr (romacs-lint-modules--way below path lower))))
                     (cl-loop for (_line form name owners) in (romacs-lint-modules--leaks index lower)
                              when (member path owners)
                              collect (list (car (rassoc first edges)) 'warning
                                            (format "%s, which this file requires, names its `%s'%s; fix: move `%s' down into %s or a lower file both require, or pass it in from here (a hook, an argument, a variable set here)"
                                                    lower name (romacs-lint-modules--in form) name lower)))))))

(defun romacs-lint-modules-findings (file forms root)
  "The module-boundary findings for FILE of the tree at ROOT, whose
top-level FORMS are (LINE . FORM), each (LINE LEVEL TEXT): `require'
cycles, `--' names of another subsystem and names of a higher layer
\(see the Commentary).  Nil for a file that is not Romacs's own Lisp."
  (let* ((layout (romacs-lint-modules--layout root))
         (path (romacs-lint-modules--relative file root)))
    (when (romacs-lint-modules--own-p path layout)
      (let* ((index (romacs-lint-modules--index path forms root layout))
             (internals (romacs-lint-modules--internals index path)))
        (append (romacs-lint-modules--cycles index path)
                (romacs-lint-modules--internal-findings index internals)
                (romacs-lint-modules--upward index path internals)
                (delete-dups (romacs-lint-modules--read-from-below index path)))))))

(provide 'romacs-lint-modules)
;;; romacs-lint-modules.el ends here
