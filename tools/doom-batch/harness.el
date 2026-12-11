;;; harness.el --- load Doom and a user config in batch, recording every failure  -*- lexical-binding: t -*-

;; Driven by tools/doom-batch.py, which sets the environment:
;;   DOOM_HARNESS_OUT     records file (TSV, one failure per line)
;;   DOOM_HARNESS_STRICT  "1": plain `load' (a failure aborts its file), for gate verdicts
;;   DOOM_HARNESS_PLANT   path of a file of planted failures, loaded after the config
;;   DOOM_HARNESS_STAGES  stages to run: "ac" (core, then modules + user config)
;;   EMACSDIR, DOOMDIR    the Doom install and the user config
;;
;; Tolerant mode (the default) loads Doom's own files and the user's config
;; files form by form: a form that signals is recorded with its error, the
;; innermost file being loaded when it signalled, and a backtrace, and the
;; next form runs.  Package files load with the real `load'; their errors
;; surface at the config form that required them.

(defvar doom-harness--out (getenv "DOOM_HARNESS_OUT"))
(defvar doom-harness--strict (equal (getenv "DOOM_HARNESS_STRICT") "1"))
(defvar doom-harness--stage "?")
(defvar doom-harness--context nil "Innermost load file and backtrace at the last signal.")
(defvar doom-harness--per-form-roots nil "Truenames under which files load form by form.")
(defvar doom-harness--per-form-files nil "Truenames of the files loaded form by form.")
(defvar doom-harness--per-form-names nil "Names of the files loaded form by form.")

(defun doom-harness--clean (s)
  (let ((s (if (stringp s) s (format "%S" s))))
    (setq s (replace-regexp-in-string "[\t\n\r]+" " " s))
    (if (> (length s) 400) (concat (substring s 0 400) "...") s)))

(defun doom-harness--emit (&rest fields)
  "Append one record of FIELDS to the records file."
  (when doom-harness--out
    (let ((line (concat (mapconcat #'doom-harness--clean fields "\t") "\n"))
          (coding-system-for-write 'utf-8-unix))
      (write-region line nil doom-harness--out 'append 'silent))))

(defun doom-harness--backtrace ()
  "Function names on the stack, innermost first, harness frames dropped."
  (let (names)
    (mapbacktrace
     (lambda (_evald fun _args _flags)
       (push (if (symbolp fun) (symbol-name fun) "<fn>") names)))
    (setq names (nreverse names))
    ;; Frames above the signal are the handler's own.
    (let ((tail (member "doom-harness--note-signal" names)))
      (when tail (setq names (cdr tail))))
    (setq names (seq-remove (lambda (n) (member n '("<fn>" "handler-bind-1"))) names))
    (while (and names (member (car names) '("signal" "error" "user-error")))
      (pop names))
    (string-join (seq-take names 14) " < ")))

(defun doom-harness--note-signal (_err)
  (setq doom-harness--context (list (or load-file-name "") (doom-harness--backtrace))))

(defun doom-harness--record (file form err)
  "Record ERR, signalled by FORM of FILE.
Doom's wrappers (`doom-module-error' (FILE INNER) and kin) are unwrapped."
  (while (and (memq (car err) '(doom-module-error doom-user-error doom-core-error
                                doom-profile-error doom-cli-error))
              (consp (nth 2 err)) (symbolp (car (nth 2 err))))
    (setq err (nth 2 err)))
  (doom-harness--emit "error" doom-harness--stage file
                      (let ((print-length 4) (print-level 2)) (format "%S" form))
                      (car err) (cdr err)
                      (or (car doom-harness--context) "")
                      (or (cadr doom-harness--context) "")))

(defmacro doom-harness--guard (file form &rest body)
  "Run BODY; record a signal from it against FILE and FORM."
  (declare (indent 2))
  `(condition-case err
       (handler-bind ((t #'doom-harness--note-signal))
         (setq doom-harness--context nil)
         ,@body)
     (t (doom-harness--record ,file ,form err) nil)))

(defun doom-harness--read-forms (file)
  "FILE's top-level forms and its lexical-binding cookie."
  (with-temp-buffer
    (let ((coding-system-for-read 'utf-8))
      (insert-file-contents file))
    (let ((lexical (save-excursion
                     (goto-char (point-min))
                     (re-search-forward "lexical-binding: *t" (line-end-position 2) t)))
          forms)
      (goto-char (point-min))
      (condition-case err
          (while t
            (push (read (current-buffer)) forms))
        (end-of-file nil)
        (t (doom-harness--emit "error" doom-harness--stage file
                               (format "read at %d" (point)) (car err) (cdr err) file "read")))
      (cons (and lexical t) (nreverse forms)))))

(defun doom-harness--load-per-form (file)
  "Load the source FILE one top-level form at a time."
  (push (file-truename file) doom-harness--per-form-files)
  (push file doom-harness--per-form-names)
  (let* ((parsed (doom-harness--read-forms file))
         (load-file-name file)
         (load-true-file-name file)
         (load-in-progress t)
         (lexical-binding (car parsed)))
    (dolist (form (cdr parsed))
      (doom-harness--guard file form
        (eval (internal-macroexpand-for-load form t) lexical-binding)))
    (do-after-load-evaluation file)
    t))

(defun doom-harness--source-for (file nosuffix must-suffix)
  "The .el file `load' would read for FILE, when it lies under a per-form root."
  (let* ((base (expand-file-name file))
         (candidates (cond (nosuffix (list base))
                           ((string-suffix-p ".el" base) (list base))
                           (must-suffix (list (concat base ".el")))
                           (t (list (concat base ".el") base)))))
    (seq-find (lambda (f)
                (and (file-regular-p f)
                     (string-suffix-p ".el" f)
                     ;; By name as well as truename: ~/.doom.d holds one store
                     ;; symlink per file, whose truename lies elsewhere.
                     (let ((true (file-truename f)))
                       (seq-some (lambda (root) (or (string-prefix-p root true) (string-prefix-p root f)))
                                 doom-harness--per-form-roots))))
              candidates)))

(defun doom-harness--load (orig file &optional noerror nomessage nosuffix must-suffix)
  (let ((source (and (file-name-absolute-p (expand-file-name file))
                     (doom-harness--source-for file nosuffix must-suffix))))
    (if source
        (doom-harness--load-per-form source)
      (funcall orig file noerror nomessage nosuffix must-suffix))))

;; Outside effects the config would have; recorded instead of run.
(defun doom-harness--skip (name)
  (lambda (&rest _) (doom-harness--emit "skipped" doom-harness--stage name "safety" "" "" "" "")))
(advice-add 'keychain-refresh-environment :override (doom-harness--skip "keychain-refresh-environment"))

(defun doom-harness--stage-run (stage label thunk)
  (setq doom-harness--stage stage)
  (let ((start (float-time)))
    (doom-harness--guard label label (funcall thunk))
    (doom-harness--emit "stage" stage label (format "%.3f" (- (float-time) start)) "" "" "" "")))

(let* ((emacsdir (file-name-as-directory (expand-file-name (getenv "EMACSDIR"))))
       (doomdir (file-name-as-directory (expand-file-name (getenv "DOOMDIR"))))
       (plant (getenv "DOOM_HARNESS_PLANT"))
       (stages (or (getenv "DOOM_HARNESS_STAGES") "ac"))
       (start (float-time)))
  (setq doom-harness--per-form-roots
        (append
         (list doomdir)
         (mapcar #'file-truename
                (delq nil (list (expand-file-name "modules/" emacsdir)
                                (expand-file-name "sources/" emacsdir)
                                (expand-file-name ".local/etc/" emacsdir)
                                (expand-file-name "early-init.el" emacsdir)
                                doomdir
                                (expand-file-name "daily.el" (file-name-directory load-file-name))
                                (and plant (expand-file-name plant)))))))
  (unless doom-harness--strict
    (advice-add 'load :around #'doom-harness--load))
  (doom-harness--emit "start" "" (format "%s %s" (if (featurep 'romacs) "neomacs" "gnu") emacs-version)
                      (if doom-harness--strict "strict" "tolerant") "" "" "" "")
  ;; GNU batch makes `trusted-content' :all; Doom's doom-emacs.el, which only
  ;; interactive sessions load, adds to it as the list it is there.
  (when (eq (bound-and-true-p trusted-content) :all)
    (setq trusted-content nil))
  (when (string-match-p "a" stages)
    ;; An interactive session's startup: early-init.el calls
    ;; (doom-initialize PROFILE (not noninteractive)), whose interactive branch
    ;; pushes the `emacs' context and requires doom-emacs.  The CLI branch is
    ;; bin/doom's, with its own error handler that exits.  Only early-init runs
    ;; with `noninteractive' nil; packages still see a batch session.
    (doom-harness--stage-run "a" "early-init+doom-initialize"
                             (lambda () (let ((noninteractive nil))
                                          (load (expand-file-name "early-init.el" emacsdir) nil t))))
    (unless (fboundp 'doom--startup-modules)
      (doom-harness--emit "error" "a" "profile init" "doom--startup-modules" "doom-profile-not-loaded"
                          "the profile init file did not define its startup functions" "" ""))
    (doom-harness--stage-run "a" "require doom-emacs" (lambda () (require 'doom-emacs))))
  (when (string-match-p "c" stages)
    (doom-harness--stage-run "c" "doom-startup" (lambda () (doom-startup)))
    (doom-harness--stage-run "c" "doom-finalize" (lambda () (doom-finalize)))
    ;; What loaded: module files and the user's config files, by `load-history'
    ;; (strict mode; tolerant loads them form by form, outside it), plus what the
    ;; per-form loader read.
    (let* ((files (mapcar #'car load-history))
           (under (lambda (dir) (seq-count (lambda (f) (and (stringp f) (string-prefix-p (file-truename dir) (file-truename f)))) files))))
      (doom-harness--emit "info" "c" "modules enabled" (hash-table-count doom-modules) "" "" "" "")
      (doom-harness--emit "info" "c" "module files loaded"
                          (+ (funcall under (expand-file-name "sources/" emacsdir))
                             (funcall under (expand-file-name "modules/" emacsdir))
                             (seq-count (lambda (f) (string-match-p "/modules/" f)) doom-harness--per-form-files))
                          "" "" "" "")
      ;; ~/.doom.d holds one store symlink per file: match names, not truenames.
      (unless (or (seq-some (lambda (f) (and (stringp f) (string-suffix-p "/.doom.d/config.el" f))) files)
                  (member (expand-file-name "config.el" doomdir) doom-harness--per-form-names))
        (doom-harness--emit "error" "c" (expand-file-name "config.el" doomdir) "load to the end"
                            "user-config-unfinished"
                            "config.el's load never completed, and no error reached top level (doom-load drops errors in files whose truename is outside DOOMDIR)"
                            "" ""))
      (doom-harness--emit "info" "c" "user config files loaded"
                          (let ((user (seq-filter (lambda (f) (and (stringp f) (string-match-p "/\\.doom\\.d/" f)))
                                                  (append files doom-harness--per-form-names))))
                            (format "%d %S" (length user) (sort (mapcar #'file-name-nondirectory user) #'string<)))
                          "" "" "" "")
      (with-temp-file (concat doom-harness--out ".loaded")
        (dolist (f files) (when (stringp f) (insert f "\n"))))
      (doom-harness--emit "info" "c" "features evil/org/magit after startup"
                          (list (featurep 'evil) (featurep 'org) (featurep 'magit)) "" "" "" "")))
  (when (string-match-p "d" stages)
    (doom-harness--stage-run "d" "daily packages"
                             (lambda () (load (expand-file-name "daily.el" (file-name-directory load-file-name)) nil t))))
  (when plant
    (doom-harness--stage-run "p" "planted" (lambda () (load plant nil t))))
  (doom-harness--emit "end" "" (format "%.3f" (- (float-time) start)) "" "" "" "" ""))
