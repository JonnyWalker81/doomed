;;; romacs-loadup-bootstrap.el --- GNU loadup as source, for package suites  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The files GNU's loadup.el preloads on GNU/Linux, as source, in loadup's
;; order (of its window-system blocks, fringe.el and the PGTK one), then the steps of
;; startup.el's `command-line' a batch session depends on.  Romacs's own display and
;; keymap layers load where GNU's C would already be in place.  Each Romacs
;; adaptation is commented where it happens.
;;
;; This is the regime for package suites (Gnosis, emacs-hermes) and for
;; GNU's own test suite (test/gnu/run.py, the gnu-ert regime), which
;; assume a dumped GNU Emacs.

;;; Code:

;; Romacs, as GNU's C provides `emacs' (fns.c:6827): `(featurep 'romacs)'
;; and `(use-package romacs ...)' name the editor itself.
(provide 'romacs)
(load "emacs-lisp/debug-early.el" nil t t)
(load "emacs-lisp/byte-run.el" nil t t)
(load "emacs-lisp/backquote.el" nil t t)
;; Every load expands its templates, so the walk is native, and while
;; these two stay as they are here the compiler takes its answer without
;; calling the macro (ledger/divergences VM2-BACKQUOTE).
(defalias 'backquote-process (symbol-function 'romacs--backquote-process))
(put 'backquote 'romacs--standard-macro (cdr (symbol-function 'backquote)))
;; subr.el's defvars own these maps in GNU; the native bare-VM skeleton
;; binds them on first keymap use, so yield them before subr.el runs.  The
;; C-level keymaps (function-key-map and friends) stay native.
(current-global-map)
(dolist (map '(global-map esc-map ctl-x-map)) (makunbound map))
(load "subr.el" nil t t)
(defconst romacs-standard-obarray obarray
  "The obarray `obarray' holds when no binding changes it, which `intern'
and the reader use by default.")
;; Romacs's definitions of some GNU files' functions follow each load of
;; those files (`romacs-follow-gnu-file').
(load "romacs-follow.el" nil t t)
(load "keymap.el" nil t t)
(load "version.el" nil t t)
(load "widget.el" nil t t)
(load "custom.el" nil t t)
;; GNU preloads no project.el: `project-list-file' takes its standard
;; value when the library first loads, after startup named the per-user
;; directory.  The chain loads it (flymake's `(require 'project)'), so the
;; variable is bound first, which its defcustom keeps, and delayed, which
;; startup computes in each process (startup.el:1479).
(defvar project-list-file nil)
(push 'project-list-file custom-delayed-init-variables)
(load "emacs-lisp/map-ynp.el" nil t t)
(load "international/mule.el" nil t t)
;; mule.el's translation tables, built over Lisp vectors
;; (ledger/divergences LISP-TRANSLATION-TABLE).
(romacs-follow-gnu-file 'mule "international/romacs-mule")
(load "international/mule-conf.el" nil t t)
;; loadup.el:143.
(setq load-source-file-function #'load-with-code-conversion)
(load "env.el" nil t t)
(load "format.el" nil t t)
(load "bindings.el" nil t t)
(load "window.el" nil t t)
;; loadup.el: mini-windows can resize now, so the variable takes its
;; advertised default (xdisp.c starts it as nil).
(setq resize-mini-windows 'grow-only)
(load "files.el" nil t t)
(load "emacs-lisp/macroexp.el" nil t t)
(load "cus-face.el" nil t t)
(load "faces.el" nil t t)
(load "loaddefs.el" nil t t)
;; Autoloads of the GNU libraries neomacs restores (tools/restore-gnu-lisp.py).
(load "neomacs-restored-loaddefs.el" nil t t)
(load "button.el" nil t t)
;; loadup.el: add-hook is interpreted here, so gv is required now.
(require 'gv)
(load "emacs-lisp/cl-preloaded.el" nil t t)
;; cl-preloaded.el's `eval-when-compile' requires cl-macs from source
;; before it defines `cl--define-derived-type', so cl-macs's `static-if'
;; left out its derived types (`character', `base-char', `extended-char',
;; `real').  GNU's cl-macs.elc took that branch when it was compiled, so
;; cl-macs loads again now that the function exists.
(load "emacs-lisp/cl-macs.el" nil t t)
(load "emacs-lisp/oclosure.el" nil t t)
(load "obarray.el" nil t t)
(load "abbrev.el" nil t t)
(load "help.el" nil t t)
(load "jka-cmpr-hook.el" nil t t)
(load "epa-hook.el" nil t t)
(load "international/mule-cmds.el" nil t t)
(load "case-table.el" nil t t)
(load "international/charprop.el" t t t)
(load "international/characters.el" nil t t)
(load "composite.el" nil t t)
(load "language/chinese.el" nil t t)
(load "language/cyrillic.el" nil t t)
(load "language/indian.el" nil t t)
(load "language/sinhala.el" nil t t)
(load "language/english.el" nil t t)
(load "language/ethiopic.el" nil t t)
(load "language/european.el" nil t t)
(load "language/czech.el" nil t t)
(load "language/slovak.el" nil t t)
(load "language/romanian.el" nil t t)
(load "language/greek.el" nil t t)
(load "language/hebrew.el" nil t t)
(load "international/cp51932.el" nil t t)
(load "international/eucjp-ms.el" nil t t)
(load "language/japanese.el" nil t t)
(load "language/korean.el" nil t t)
(load "language/lao.el" nil t t)
(load "language/tai-viet.el" nil t t)
(load "language/thai.el" nil t t)
(load "language/tibetan.el" nil t t)
(load "language/vietnamese.el" nil t t)
(load "language/misc-lang.el" nil t t)
(load "language/utf-8-lang.el" nil t t)
(load "language/georgian.el" nil t t)
(load "language/khmer.el" nil t t)
(load "language/burmese.el" nil t t)
(load "language/cham.el" nil t t)
(load "language/philippine.el" nil t t)
(load "language/indonesian.el" nil t t)
(load "indent.el" nil t t)
;; GNU cl-generic, loaded through Romacs's type-query bridge.
(require 'romacs-cl-generic)
;; cl-print's closure method walks body slots VM2 closures do not expose
;; (VM2-CLOSEQ1).
(with-eval-after-load 'cl-print (require 'romacs-cl-print))
;; One walk for every frame's locals (ledger/divergences DBG-GET-FRAMES).
(with-eval-after-load 'backtrace (require 'romacs-backtrace))
;; SCRAM's key derivation natively (VM2-SCRAM1).
(with-eval-after-load 'sasl-scram-rfc (require 'romacs-sasl-scram))
;; Gnus's shipped data is in `data-directory' (VM2-ETC1).
(with-eval-after-load 'nnheader (require 'romacs-nnheader))
;; json.el's reader through the native parser (ledger/divergences LISP-JSON-READ).
(romacs-follow-gnu-file 'json "romacs-json")
;; treesit.el's font-lock loop, run natively (LISP-TREESIT-FONTIFY).
(romacs-follow-gnu-file 'treesit "romacs-treesit-font-lock")
;; auth-source-pass reads the password store through the password manager
;; (VM-PASS1).
(romacs-follow-gnu-file 'auth-source-pass "romacs-auth-source-pass")
(load "simple.el" nil t t)
;; The region is drawn natively (`snapshot_region'): no overlay for it.
(setq redisplay-highlight-region-function #'romacs--native-region)
(require 'romacs-function-documentation)
(load "emacs-lisp/seq.el" nil t t)
(load "emacs-lisp/nadvice.el" nil t t)
;; VM2 code is compiled when defined: `byte-compile' of a function value
;; returns it (VM2-BYTECOMP1).
(require 'romacs-bytecomp)
;; GNU cl-print reads an interpreted function's slots, which Romacs's
;; closures keep private (VM2-ERT-BATCH1): whenever cl-print loads (debug.el's
;; *Backtrace*, ERT), they print through the owned method instead.
(with-eval-after-load 'cl-print (require 'romacs-cl-print))
;; One walk for every frame's locals (ledger/divergences DBG-GET-FRAMES).
(with-eval-after-load 'backtrace (require 'romacs-backtrace))
;; SCRAM's key derivation natively (VM2-SCRAM1).
(with-eval-after-load 'sasl-scram-rfc (require 'romacs-sasl-scram))
;; Gnus's shipped data is in `data-directory' (VM2-ETC1).
(with-eval-after-load 'nnheader (require 'romacs-nnheader))
;; package.el and package-vc.el install; their long work runs in a worker VM
;; in a session (romacs-package.el).  GNU's own test suite, which
;; `EMACS_TEST_DIRECTORY' marks, tests them as they are.
(unless (getenv "EMACS_TEST_DIRECTORY")
  (with-eval-after-load 'package (require 'romacs-package)))

(defun romacs--activate-packages ()
  "startup.el's step before the init: activate packages if any is installed,
and load nothing when none is."
  (and package-enable-at-startup
       (not (bound-and-true-p package--activated))
       (catch 'found
         (dolist (dir (cons package-user-dir package-directory-list))
           (when (file-directory-p dir)
             (dolist (name (directory-files dir))
               (let ((subdir (expand-file-name name dir)))
                 (when (and (file-directory-p subdir)
                            (file-exists-p (expand-file-name (package--description-file subdir) subdir)))
                   (throw 'found t)))))))
       (package-activate-all)))
(load "minibuffer.el" nil t t)
;; minibuffer.el's candidate sorts, natively: through `sort' with a Lisp
;; predicate they cost most of a completion key over thousands of
;; candidates (ledger/divergences VM2-COMPLETION-SORT).
(defalias 'minibuffer--sort-by-length-alpha #'romacs--sort-by-length-alpha)
(defalias 'minibuffer--sort-by-position #'romacs--sort-by-history)
;; M-x completes over the command set the runtime keeps, not the obarray
;; (MX-COMMAND-SET); a later load of simple.el gets it again.
(romacs-follow-gnu-file 'simple "completion/romacs-commands")
;; Help's completion lists symbols once a prompt and loads no file.
(romacs-follow-gnu-file 'help-fns "completion/romacs-help-completion")
(load "frame.el" nil t t)
(load "startup.el" nil t t)
;; Romacs owns the display layer of frame.el and faces.el (VM2-DISPLAY1).
(load "romacs-frame.el" nil t t)
;; ... and `enable-theme' and `disable-theme' loop over faces natively.
(load "romacs-custom.el" nil t t)
;; GNU computes the active keymaps in C; Romacs in Lisp.
(load "romacs-keymap.el" nil t t)
;; GNU describes keymaps, char-tables and syntax in C; Romacs in Lisp.
(load "romacs-help.el" nil t t)
;; GNU's eval.c `funcall-with-delayed-message', over a timer.
(load "romacs-eval.el" nil t t)
(load "font-core.el" nil t t)
(load "emacs-lisp/syntax.el" nil t t)
;; The syntax summaries' switches (ledger/divergences VM2-SYNTAX-SUMMARIES).
(load "romacs-syntax.el" nil t t)
;; Redisplay's switches.
(load "romacs-display.el" nil t t)
(load "font-lock.el" nil t t)
(load "jit-lock.el" nil t t)
(load "mouse.el" nil t t)
;; loadup.el:268: a toolkit build (pinned GNU's PGTK) defines scroll bars.
(load "scroll-bar.el" nil t t)
(load "select.el" nil t t)
(load "emacs-lisp/timer.el" nil t t)
(load "emacs-lisp/easymenu.el" nil t t)
(load "isearch.el" nil t t)
(load "rfn-eshadow.el" nil t t)
(load "menu-bar.el" nil t t)
(load "tab-bar.el" nil t t)
(load "emacs-lisp/lisp.el" nil t t)
(load "textmodes/page.el" nil t t)
(load "register.el" nil t t)
(load "textmodes/paragraphs.el" nil t t)
(load "progmodes/prog-mode.el" nil t t)
(load "emacs-lisp/lisp-mode.el" nil t t)
(load "textmodes/text-mode.el" nil t t)
;; Romacs preloads spell checking, on by default (`global-flyspell-mode').
(load "textmodes/ispell.el" nil t t)
(load "textmodes/flyspell.el" nil t t)
(load "textmodes/fill.el" nil t t)
(load "newcomment.el" nil t t)
(load "replace.el" nil t t)
(load "emacs-lisp/tabulated-list.el" nil t t)
;; GNU preloads buff-menu next (loadup.el); packages assume its
;; `Buffer-menu-mode-map' and friends.  Taken from GNU 31.2 (neomacs).
(load "buff-menu.el" nil t t)
;; GNU's mutexes and condition variables, for the one thread (neomacs).
(load "emacs-lisp/main-thread.el" nil t t)
;; loadup.el's window-system block (loadup.el:290-298): Romacs is a
;; graphical machine, and pinned GNU, a graphical build, preloads it in
;; batch too.  Then dynamic-setting (loadup.el:300), which GNU's
;; xsettings.c provides in that build.
(load "fringe.el" nil t t)
(load "emacs-lisp/regexp-opt.el" nil t t)
(load "image.el" nil t t)
(load "international/fontset.el" nil t t)
(load "dnd.el" nil t t)
(load "tool-bar.el" nil t t)
(load "dynamic-setting.el" nil t t)
;; loadup.el's PGTK block (loadup.el:357).  GNU's C provides `pgtk' in a
;; pure-GTK build (pgtkterm.c:7550), which pinned GNU is; Romacs's
;; Wayland-native display stands where that window system would.  Its
;; frames are `pgtk' frames once the GUI session opens it (VM2-WIN5), so
;; pgtk-win.el's backend methods run there, over the pgtk primitives
;; romacs-pgtk.el provides; the display queries are Romacs's own
;; (VM2-WINSYS1).
(provide 'pgtk)
(load "pgtk-dnd.el" nil t t)
(load "term/common-win.el" nil t t)
(load "term/pgtk-win.el" nil t t)
(load "romacs-pgtk.el" nil t t)
;; menu.c's popup menus and dialogs, as GNU's text menus (VM2-MENU1).
(load "romacs-menu.el" nil t t)
;; loadup.el:363, after the window system's file.
(load "mwheel.el" nil t t)
(load "progmodes/elisp-mode.el" nil t t)
(load "emacs-lisp/float-sup.el" nil t t)
(load "vc/vc-hooks.el" nil t t)
(load "vc/ediff-hook.el" nil t t)
(load "uniquify.el" nil t t)
(load "electric.el" nil t t)
(load "paren.el" nil t t)
(load "emacs-lisp/shorthands.el" nil t t)
(load "emacs-lisp/eldoc.el" nil t t)
(load "emacs-lisp/cconv.el" nil t t)
;; loadup.el preloads cus-start with this flag bound, under `dump-mode',
;; where it does not provide itself: Custom's `(require 'cus-start)'
;; then loads the types and groups the preload skips.
(dlet ((cus-start--preload t)) (load "cus-start.el" nil t t))
(setq features (delq 'cus-start features))
(load "tooltip.el" nil t t)
(load "international/iso-transl.el" nil t t)
(load "emacs-lisp/rmc.el" nil t t)
(load "leim/leim-list.el" nil t t)
;; loadup.el:476: Snarf-documentation (doc.c:500), as loadup runs it when
;; it does not dump: the C variables' docstrings, from DOC, for the help
;; commands.  DOC's functions need nothing here: a primitive finds its own
;; record when asked (`internal-subr-documentation').
(defun Snarf-documentation (filename)
  "Scan the DOC file FILENAME, in `doc-directory', for variable docstrings.
Each variable it documents that is bound, or whose initialization
Custom delayed, gets its record's position as `variable-documentation'."
  (let ((delayed (and (consp custom-delayed-init-variables) custom-delayed-init-variables)))
    (setq internal-doc-file-name filename)
    (dolist (record (romacs--doc-variable-records filename))
      (let ((symbol (intern-soft (car record))))
        (when (and symbol (or (boundp symbol) (memq symbol delayed)))
          (put symbol 'variable-documentation (cdr record)))))))
(condition-case nil
    (Snarf-documentation "DOC")
  (error nil))
;; loadup.el:569: with the preloaded files in, `debug-early' gives way to
;; the full debugger.
(setq debugger #'debug)
;; loadup.el:391.
(setq internal-make-interpreted-closure-function #'cconv-make-interpreted-closure)
;; lread.c Fload keeps the name of each file the dump loads, newest first:
;; GNU's Lisp in this chain, relative to its directory.
(setq preloaded-file-list
      (let ((root (file-name-directory (locate-file "simple" load-path '(".el")))))
        (setq lisp-directory root)
        (delq nil (mapcar (lambda (entry)
                            (and (stringp (car entry)) (string-prefix-p root (car entry))
                                 (file-name-sans-extension (substring (car entry) (length root)))))
                          load-history))))

;; The locale step changes the language and coding state the chain left; a
;; later step, as a VM restored from a world takes in its own process,
;; starts again from that state, as a fresh process starts from its dump's.
(defconst romacs--locale-variables
  '(current-language-environment current-locale-environment current-iso639-language
    system-messages-locale system-time-locale locale-coding-system
    default-sendmail-coding-system default-process-coding-system
    default-file-name-coding-system default-terminal-coding-system
    default-keyboard-coding-system keyboard-coding-system default-input-method
    buffer-file-coding-system coding-category-list char-width-table)
  "The variables `set-locale-environment' sets, directly or through
`set-language-environment' and `prefer-coding-system', besides each coding
category's (`coding-category-list').")
(defvar romacs--locale-defaults nil
  "The language and coding state before this session's first locale step
\(`romacs--locale-state'), which each later step starts from.")
(defvar romacs--locale-initialized nil
  "Non-nil once `romacs--startup-environment' has applied a locale step in
this process.  Nil in a saved world image so the first startup step skips
restoring the state the image already holds.")
(defun romacs--locale-state ()
  "What the locale step changes: each of `romacs--locale-variables' and
of the coding categories by its default value (a bare symbol when void;
a char-table copied), the display table, the coding system and charset
priorities, and the terminal and keyboard coding systems."
  (list (mapcar (lambda (variable)
                  (if (default-boundp variable)
                      (let ((value (default-value variable)))
                        (cons variable (if (char-table-p value) (copy-sequence value) value)))
                    variable))
                (append romacs--locale-variables coding-category-list))
        (and standard-display-table (copy-sequence standard-display-table))
        (coding-system-priority-list)
        (charset-priority-list)
        (terminal-coding-system)
        (keyboard-coding-system)))
(defun romacs--restore-locale-state (state)
  "Give the language and coding state STATE (`romacs--locale-state') back.
A language environment other than STATE's is left first, as
`set-language-environment' leaves it.  Only startup's own replay, before
the user's init, may call this: it discards their coding and language
settings."
  (let ((variables (nth 0 state)))
    (unless (equal current-language-environment
                   (cdr (assq 'current-language-environment variables)))
      (run-hooks 'exit-language-environment-hook)
      (let ((func (get-language-info current-language-environment 'exit-function)))
        (if (functionp func) (funcall func))))
    (apply #'set-coding-system-priority (nth 2 state))
    ;; The whole order, categories with no coding system included.
    (apply #'romacs--set-coding-category-order (cdr (assq 'coding-category-list variables)))
    (apply #'set-charset-priority (nth 3 state))
    (set-terminal-coding-system-internal (nth 4 state))
    (set-keyboard-coding-system-internal (nth 5 state))
    ;; After the priorities, which set the coding categories' variables too.
    (dolist (variable variables)
      (if (consp variable)
          (set-default (car variable) (if (char-table-p (cdr variable)) (copy-sequence (cdr variable)) (cdr variable)))
        (makunbound variable)))
    (setq standard-display-table (and (nth 1 state) (copy-sequence (nth 1 state))))))
;; The per-process steps startup.el takes before the init file, in batch
;; and in an interactive session alike.
(defun romacs--startup-environment ()
  "Take the per-process steps startup.el takes before the init file.
`normal-top-level' (startup.el:639-668) sets Unix's end-of-line
mnemonics, then the language environment and coding systems from this
process's LANG and LC_* (`set-locale-environment'), from the state the
chain left (`romacs--locale-defaults'); `command-line' \(startup.el:1300)
then begins initialization, in the directory the process started in."
  (setq eol-mnemonic-dos "(DOS)"
        eol-mnemonic-mac "(Mac)")
  ;; startup.el command-line (startup.el:1343): where this process's Lisp is.
  ;; Loadup already resolved `lisp-directory' for this Lisp tree.
  (unless lisp-directory
    (setq lisp-directory (file-name-directory (locate-file "simple" load-path '(".el")))))
  ;; The replay is startup's, before the user's init only.  A freshly
  ;; restored world already holds `romacs--locale-defaults', so only a
  ;; replay after a prior locale step needs to restore it.
  (if romacs--locale-initialized
      (romacs--restore-locale-state romacs--locale-defaults)
    (unless romacs--locale-defaults
      (setq romacs--locale-defaults (romacs--locale-state)))
    (setq romacs--locale-initialized t))
  (set-locale-environment nil)
  (setq before-init-time (current-time) after-init-time nil
        command-line-default-directory default-directory))
;; Romacs computed `project-list-file' against the working directory until
;; it took its per-user value (`romacs-loadup-delayed-init-variables'), so a
;; session started in the home directory kept its list at ~/projects.eld.
(defun romacs--migrate-project-list (old new)
  "Copy the project list OLD to NEW when NEW does not exist and OLD is a readable file.
OLD stays where it is.  The interactive startup takes this step once the
per-user directory names NEW (lisp/session/romacs-gui-loadup.el); a batch
session does not, as its startup also runs in a world build, which may
write no file.  A failure is said and leaves both files as they were."
  (when (and (not (file-exists-p new))
             (file-regular-p old)
             (file-readable-p old))
    (condition-case err
        (progn
          (make-directory (file-name-directory new) t)
          (copy-file old new nil t))
      (file-error
       (message "Project list not copied from %s: %s" old (error-message-string err))))))
;; The steps of startup.el's `command-line' a batch session takes in each
;; process.  `romacs--startup-phase' marks their extent: a world build may
;; read per-process host facts only inside it, and a VM restored from a
;; world runs them again (`romacs-world-restart').
(defvar romacs--delayed-init-evaluators nil
  "Alist of (SYMBOL . THUNK) for delayed init variables, populated at loadup.")
(defun romacs--reevaluate-delayed-setting (symbol)
  "Re-evaluate delayed option SYMBOL as `custom-reevaluate-setting' does,
calling its precompiled loadup thunk when available so startup compiles
no wrapper forms."
  (let* ((saved (get symbol 'saved-value))
         (thunk (and (null saved) (cdr (assq symbol romacs--delayed-init-evaluators))))
         (val (if thunk
                  (funcall thunk)
                (eval (car (or saved (get symbol 'standard-value)))))))
    (funcall (or (get symbol 'custom-set) #'set-default) symbol val)))
(defun romacs-batch-startup ()
  "Take the per-process steps of startup.el's `command-line', as batch does.
The per-user directory is found as `normal-top-level' finds it, then the
locale and the start of initialization (`romacs--startup-environment'),
the delayed variables get their standard values in this process's context,
and `after-init-time' its clock."
  (unwind-protect
      (progn
        (romacs--startup-phase t)
        ;; startup.el normal-top-level (startup.el:585-592), before
        ;; command-line: the per-user directory, which
        ;; `locate-user-emacs-file' and the delayed standard values build on.
        ;; A GUI session then names its own (lisp/session/romacs-gui-loadup.el).
        (setq startup--xdg-config-home-emacs
              (let ((xdg-config-home (getenv-internal "XDG_CONFIG_HOME")))
                (if xdg-config-home
                    (concat xdg-config-home "/emacs/")
                  startup--xdg-config-default)))
        (setq user-emacs-directory
              (startup--xdg-or-homedot startup--xdg-config-home-emacs nil))
        ;; The frame init_display made; a window session has none
        ;; (lisp/session/romacs-gui-loadup.el).
        (setq terminal-frame (selected-frame))
        (romacs--startup-environment)
        (let ((user-emacs-directory-warning nil))
          (mapc #'romacs--reevaluate-delayed-setting romacs-loadup-delayed-init-variables))
        (setq custom-delayed-init-variables t)
        ;; startup.el command-line (startup.el:1717): initialization is over.
        (setq after-init-time (current-time)))
    (romacs--startup-phase nil)))
(defvar romacs-startup-function #'romacs-batch-startup
  "The per-process startup steps this session took last.
A session that takes its own after the chain's sets it to them
\(lisp/session/romacs-gui-loadup.el); `romacs-world-restart' takes them again.")
(declare-function romacs-site-lisp-start "romacs-site-lisp" (&optional directories))
(defun romacs--batch-top-level (quick args)
  "Run a GNU `--batch' session with QUICK and command-line ARGS.
Preloaded so batch invocations avoid compiling the top-level wrapper form
on every process start."
  (catch 'top-level
    (setq command-line-args (cons (expand-file-name invocation-name invocation-directory) (copy-sequence args))
          command-line-default-directory default-directory)
    (if quick
        (progn (setq init-file-user nil site-run-file nil inhibit-x-resources t)
               (put 'site-run-file 'standard-value '(nil)))
      (require 'romacs-site-lisp)
      (romacs-site-lisp-start))
    (romacs--after-init)
    (condition-case err (command-line-1 (cdr command-line-args))
      ((debug t) (funcall command-error-function err "" nil) (kill-emacs -1)))
    (kill-emacs t))
  (catch 'top-level (romacs--run-command-loop))
  (kill-emacs t))
(defun romacs--after-init ()
  "End initialization as startup.el `command-line' does after the init file.
`after-init-time' takes the clock, `after-init-hook' and
`delayed-warnings-hook' run, and *scratch*, while it is still in
`fundamental-mode', takes `initial-major-mode' (startup.el:1717-1727).
A batch session takes this step before its command-line arguments, the
GUI once the user's init has loaded (`romacs-gui-loadup-after-init')."
  (setq after-init-time (current-time))
  (run-hooks 'after-init-hook 'delayed-warnings-hook)
  (when (get-buffer "*scratch*")
    (with-current-buffer "*scratch*"
      (when (eq major-mode 'fundamental-mode)
        (funcall initial-major-mode)))))
;; startup.el normal-top-level (startup.el:843): the initial frame's faces
;; for its background mode and display type.  It reads no per-process fact
;; in batch, and GNU calls it idempotent, so it is loadup's, not startup's:
;; a world keeps its result.
(frame-set-background-mode (selected-frame))

(defconst romacs--world-reseed
  '((cl-extra "emacs-lisp/cl-extra.el"
     (setq cl--random-state (cl--make-random-state (cl--random-time)))
     "GNU dumps no cl- library but cl-preloaded, so each process seeds the state from its clock when cl-extra loads")
    (find-func "emacs-lisp/find-func.el"
     (setq find-function-C-source-directory
           (let ((dir (expand-file-name "src" source-directory)))
             (if (file-accessible-directory-p dir) dir)))
     "GNU dumps no find-func.el, so each process computes the directory, against its default-directory, when find-func loads")
    (org-persist "org/org-persist.el"
     ;; org-persist.el's last form: the timer is this process's.
     (unless (and org-persist--disable-when-emacs-Q (not user-init-file))
       (when (timerp org-persist--refresh-gc-lock-timer)
         (cancel-timer org-persist--refresh-gc-lock-timer))
       (setq org-persist--refresh-gc-lock-timer
             (run-at-time nil org-persist-gc-lock-interval #'org-persist--refresh-gc-lock)))
     "the lock-refresh timer org-persist starts when it loads runs in each process"))
  "Load-time forms outside startup that read a per-process fact.
Each entry is (FEATURE FILE FORM REASON): FILE's FORM, which
`romacs-world-restart' evaluates again when FEATURE is loaded.")

(defun romacs-world-restart ()
  "Make a VM restored from a world what a fresh process makes at this point.
Take the session's last per-process startup steps again
\(`romacs-startup-function'), then evaluate each `romacs--world-reseed'
form whose feature is loaded."
  ;; A GUI launch attaches its display host (`pgtk-backend-display-class')
  ;; before `romacs-world-restart' and immediately runs `romacs-gui-startup',
  ;; which supersedes `romacs-batch-startup'.
  (unless (and (eq romacs-startup-function #'romacs-batch-startup)
               (fboundp 'pgtk-backend-display-class)
               (pgtk-backend-display-class))
    (funcall romacs-startup-function))
  (dolist (entry romacs--world-reseed)
    (when (featurep (car entry))
      (eval (nth 2 entry) t))))

;; The stock look is a theme: `default' (etc/themes/default-theme.el),
;; enabled once Custom and the faces are loaded, so every world built from
;; this chain starts in it and `disable-theme' gives GNU's faces.  A colour
;; scheme enabled over it replaces it (romacs-theme.el).
(require 'romacs-theme)
(romacs-theme-start)

;; The default fontsets are data for the window system's initialization
;; (`romacs--setup-fontsets'), made once here so no launch pays for them.
(romacs--make-default-fontsets)
(romacs--stage-fontsets)

;; startup.el command-line (startup.el:1479): variables whose standard value
;; depends on the runtime (user-mail-address and friends) get it once the
;; preloaded files are in.  Romacs does not run command-line in this
;; bootstrap, so it takes this one step itself, in batch.  A session that
;; starts in another context evaluates the same list again in its own
;; (lisp/session/romacs-gui-loadup.el).
;; `project-list-file' is delayed for project.el, which the chain loads: a
;; chain that stops loading it must drop the delay, or the variable keeps nil.
(unless (featurep 'project)
  (error "The chain no longer loads project.el: drop `project-list-file' from the delayed variables"))
(defvar romacs-loadup-delayed-init-variables
  (and (listp custom-delayed-init-variables)
       (delete-dups (reverse custom-delayed-init-variables)))
  "The preloaded variables whose standard value depends on the runtime, in load order.
These are `custom-delayed-init-variables' as the preloaded files left it.")
(setq romacs--delayed-init-evaluators
      (mapcar (lambda (sym)
                (let ((sv (car (get sym 'standard-value))))
                  (cons sym
                        (if (and (consp sv) (eq (car sv) 'funcall)
                                 (consp (cdr sv)) (null (cddr sv))
                                 (consp (cadr sv)) (eq (caadr sv) 'function)
                                 (functionp (cadadr sv)))
                            (cadadr sv)
                          (eval `(lambda () ,sv))))))
              romacs-loadup-delayed-init-variables))
;; Snapshot the pristine dump-point locale state once at loadup so every
;; restored process already holds it and skips copying `char-width-table'.
(setq romacs--locale-defaults (romacs--locale-state))
;; loadup.el's end (loadup.el:607-680): a dump stops here, and a process
;; that does not dump evaluates `top-level', whose startup takes the
;; per-process steps.  A batch world is built so (`romacs--dumping'): it
;; holds loadup alone, nothing of its builder's HOME, per-user directory or
;; locale, and each restored process takes the steps itself
;; (`romacs-world-restart').
(unless (romacs--dumping)
  (romacs-batch-startup))

(provide 'romacs-loadup-bootstrap)
;;; romacs-loadup-bootstrap.el ends here
