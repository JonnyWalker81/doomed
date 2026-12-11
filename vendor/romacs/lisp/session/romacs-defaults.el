;;; romacs-defaults.el --- Romacs's interactive defaults  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The built-in modes and options an interactive Romacs session turns on
;; where GNU leaves them off, so that a new user needs no configuration
;; and no package for them: paired delimiters, minibuffer history, recent
;; files and places kept across sessions, key hints, a cursor that does not
;; blink, long lines wrapped at words in every buffer but tables and lists,
;; buffers that follow their files, relative line numbers in
;; programming buffers, tree-sitter modes for the languages whose
;; grammars Romacs ships, Org buffers styled by org-modern, backups kept
;; out of the directories being edited and no lock files written there,
;; unsaved buffers checkpointed while idle in place of auto-save files
;; and recovered after a crash (romacs-checkpoint.el), VC logs of the
;; whole history, which C-g stops while they arrive, secrets from the password store, and a
;; notmuch hello refreshed on demand only.
;; `romacs-defaults-settings' lists them.  ledger/divergences VM2-OOB-DEFAULTS.
;;
;; One switch, `romacs-defaults-mode', turns them all on or off.  An
;; interactive --loadup session turns it on before the user's init
;; (`romacs-defaults-start'), unless -Q, which keeps GNU's values; batch and
;; noninteractive runs never load this file.  While the mode is on, each
;; setting is its option's standard value, set through the option's :set
;; as `setopt' does, so the init overrides any one of them as it would a
;; GNU default and Custom shows it as the default.  Modes the first frame
;; does not need (minibuffer history kept across sessions,
;; auto-revert) turn on at the first idle moment or before
;; the first command, unless the init turned them on or off itself, so a
;; launch paints and answers first.  `(romacs-defaults-mode -1)' in the
;; init gives every option its GNU standard value back, unless the init
;; already gave the option a value of its own.
;;
;; This file only defines.  The GUI's world holds it with the libraries
;; the settings need (startup.rs `install_session_definitions'), so a
;; launch loads none of them; the options those libraries compute from
;; the per-user directory are computed again in each session, -Q's too
;; (`romacs-defaults-start').

;;; Code:

;; The options those libraries compute from the per-user directory
;; (`romacs-defaults--session-options') are bound before the libraries
;; load, so their `defcustom' computes nothing: the world ends before the
;; startup steps that name the per-user directory, and each session gives
;; them their standard value (`romacs-defaults-start').
(defvar savehist-file nil)
(defvar save-place-file nil)
(defvar recentf-save-file nil)

(require 'elec-pair)
(require 'savehist)
(require 'saveplace)
(require 'recentf)
(require 'autorevert)
(require 'which-key)
(require 'romacs-mode-menu)
(require 'imenu)
(require 'use-package-core)
(require 'display-line-numbers)
(require 'romacs-ram-files)
(require 'romacs-checkpoint)
(require 'romacs-search)
(require 'romacs-org-modern)
(require 'treesit)
(declare-function romacs-mail "romacs-mail-home" ())

;; vc.el stays out of the world: from source it loads dired, which runs tar
;; as it loads.  Its option is declared here, with GNU's standard value, for
;; the settings to find; vc.el's defcustom keeps whatever value it then has.
(defvar vc-log-show-limit 500)
(put 'vc-log-show-limit 'standard-value '(500))
(put 'vc-log-show-limit 'custom-type 'natnum)
;; auth-source.el stays out of the world too (it loads eieio); its option is
;; declared likewise.  The password store's backend parser is
;; auth-source-pass's, which loads with it.
(defvar auth-sources '("~/.authinfo" "~/.authinfo.gpg" "~/.netrc"))
(put 'auth-sources 'standard-value '('("~/.authinfo" "~/.authinfo.gpg" "~/.netrc")))
(with-eval-after-load 'auth-source (require 'auth-source-pass))
;; org.el stays out of the world as well; its option is declared likewise.
(defvar org-startup-truncated t
  "Non-nil means entering Org mode sets `truncate-lines' (org.el's option).")
(put 'org-startup-truncated 'standard-value '(t))
(put 'org-startup-truncated 'custom-type 'boolean)
;; notmuch is the user's package (site-lisp or a clone); its option is
;; declared likewise.
(defvar notmuch-hello-auto-refresh t
  "Non-nil means refresh the hello when returning to it (notmuch-hello.el's option).")
(put 'notmuch-hello-auto-refresh 'standard-value '(t))
(put 'notmuch-hello-auto-refresh 'custom-type 'boolean)
;; ibuffer.el stays out of the world as well; its formats are declared
;; likewise, with GNU's standard value.
(defvar ibuffer-formats
  '((mark modified read-only locked " " (name 18 18 :left :elide) " " (size 9 -1 :right)
          " " (mode 16 16 :left :elide) " " filename-and-process)
    (mark " " (name 16 -1) " " filename))
  "The ways ibuffer shows a buffer's line (ibuffer.el's option).")
(put 'ibuffer-formats 'standard-value (list (custom-quote ibuffer-formats)))
(put 'ibuffer-formats 'custom-type 'sexp)
(require 'romacs-omarchy)

(defconst romacs-defaults--session-options '(savehist-file save-place-file recentf-save-file)
  "Options of the libraries above whose standard value names a per-user file.")

(defgroup romacs-defaults nil
  "Romacs's interactive defaults."
  :group 'environment)

(defconst romacs-defaults-settings
  `((electric-pair-mode t)
    (savehist-mode t idle)
    ;; Before the init: a file the command line visits gets its place.
    (save-place-mode t)
    ;; Recent files are cleaned up when idle, not at startup, which would
    ;; check every listed file and say so in a message.
    (recentf-auto-cleanup 300)
    (recentf-mode t)
    (global-auto-revert-mode t idle)
    (column-number-mode t)
    ;; Long lines wrap at the window's edge, at word boundaries, in every
    ;; buffer, in side-by-side windows too: prose, mail, Org, agents and
    ;; code.  Editing commands act on the rows shown (`visual-line-mode').
    ;; A buffer that truncates its own lines (tables, lists, completion,
    ;; popups) or whose mode is in `romacs-wrap-excluded-modes' keeps
    ;; truncating (`romacs-wrap--turn-on'), and `toggle-truncate-lines'
    ;; still switches one buffer.
    (word-wrap t)
    (truncate-partial-width-windows nil)
    (org-startup-truncated nil)
    (global-visual-line-mode t)
    ;; A steady cursor, never blinked away while the eye looks for it.
    (blink-cursor-mode nil)
    ;; The bar cursor in every buffer (romacs-cursor.el).
    ,@(and (fboundp 'romacs-cursor-shape-mode) '((romacs-cursor-shape-mode t)))
    ;; Programming buffers number their lines (`romacs-defaults--line-numbers'),
    ;; counted from point, the current line by its own number.
    (display-line-numbers-type 'relative)
    ;; Key hints in a panel over the frame, which resizes no window
    ;; (lisp/ui/romacs-popup.el), where the window system has layers.
    ,@(and (fboundp 'romacs-popup-which-key-show)
           '((which-key-popup-type 'custom)
             (which-key-custom-show-popup-function #'romacs-popup-which-key-show)
             (which-key-custom-hide-popup-function #'romacs-popup-which-key-hide)
             (which-key-custom-popup-max-dimensions-function #'romacs-popup-which-key-max-dimensions)
             ;; Unmodified keys first, then C-, M-, C-M-: each group whole.
             (which-key-sort-order #'romacs-popup-key-order)))
    (which-key-mode t)
    ;; Universal mode menu (`C-c ?') and grouped prefix menus replacing
    ;; which-key's flat key list (lisp/ui/romacs-mode-menu.el).
    (romacs-mode-menu-mode t)
    ;; Follow the desktop's theme, where the desktop is Omarchy.
    (omarchy-mode (omarchy-detected-p) idle)
    (backup-directory-alist
     (list (cons "." (expand-file-name "backups/" user-emacs-directory))))
    ;; No `.#NAME' lock file beside an edited file: the supersession check
    ;; at a first change and at a save still runs, `file-locked-p' still
    ;; reads another editor's lock on a local file (Tramp's gives nil while
    ;; this is nil), and `lock-file-mode' turns locks on for one buffer.
    ;; Shadowfile and Type Break no longer see a second Romacs session.
    (create-lockfiles nil)
    ;; GNU's transforms first: a remote file's auto-save stays local, in
    ;; `temporary-file-directory'.
    (auto-save-file-name-transforms
     (append (eval (car (car (get 'auto-save-file-name-transforms 'romacs-defaults-gnu))) t)
             (list (list ".*" (expand-file-name "auto-save/" user-emacs-directory) t))))
    ;; No `#NAME#' auto-save files: an idle session checkpoints its unsaved
    ;; buffers in one private file instead, deleted once they are saved and
    ;; recovered after a crash (lisp/session/romacs-checkpoint.el).  A
    ;; buffer that turns `auto-save-mode' on saves into auto-save/, made
    ;; then (`romacs-defaults--auto-save-directory').
    (auto-save-default nil)
    (romacs-checkpoint-mode t idle)
    (save-interprogram-paste-before-kill t)
    (kill-do-not-save-duplicates t)
    (read-extended-command-predicate #'command-completion-default-include-p)
    ;; The tree-sitter modes are the modes for the shipped grammars
    ;; whatever this switch says: lisp/progmodes/romacs-ts-modes.el.
    ;; A search shows its matches in a floater (lisp/ui/romacs-search.el).
    (romacs-search-mode t)
    ;; Org buffers in org-modern's look (lisp/ui/romacs-org-modern.el),
    ;; which loads with the first Org buffer.
    (romacs-org-modern-mode t)
    (imenu-auto-rescan t)
    (imenu-flatten 'prefix)
    ;; `use-package' forms in a Lisp buffer's imenu, under "Packages".
    (use-package-enable-imenu-support t)
    ;; Logs show the whole history: it streams in behind the first screen.
    (vc-log-show-limit 0)
    ;; Secrets come from the password store first (romacs-pass.el), so the
    ;; packages that ask auth-source need no configuration (VM-PASS1).
    (auth-sources '(password-store "~/.authinfo" "~/.authinfo.gpg" "~/.netrc"))
    ;; The hello's counts refresh on `g' and when it is opened, not each time
    ;; its window shows it again: that rebuild runs every count through the
    ;; notmuch CLI while the keys meant for the hello wait.
    (notmuch-hello-auto-refresh nil)
    ;; Built-in mail (lisp/mail/romacs-mail*.el).
    (read-mail-command 'romacs-mail)
    (mail-user-agent 'romacs-mail-user-agent)
    ;; Each buffer's icon before its name (`romacs-icons-surfaces').
    (ibuffer-formats '((mark modified read-only locked " " (icon 1 1) " " (name 18 18 :left :elide)
                             " " (size 9 -1 :right) " " (mode 16 16 :left :elide) " " filename-and-process)
                       (mark " " (name 16 -1) " " filename))))
  "Romacs's defaults, each (OPTION FORM [idle]): FORM is OPTION's standard value.
They are set in this order while `romacs-defaults-mode' is on.  An `idle'
setting, a mode the first frame does not need, is set at the session's
first idle moment or before its first command, whichever comes first,
unless the user's init turned that mode on or off itself
\(`romacs-defaults--set-pending').  Only a mode whose turning off is
harmless before it was ever on can wait: turning `recentf-mode' off saves
its list, and `which-key-mode' restores what it saved when turned on.")

(defvar romacs-defaults--pending nil
  "The `idle' settings not set yet, each (OPTION FORM NOTE), last first.
NOTE, on OPTION's mode hook meanwhile, records that the mode was toggled.")

(defun romacs-defaults--set (option form)
  "Set OPTION to the value of FORM through OPTION's :set, as `setopt' does."
  (funcall (or (get option 'custom-set) #'set-default) option (eval form t)))

(defun romacs-defaults--set-ours (option form)
  "Set OPTION to FORM's value as Romacs's default, which the switch undoes."
  (romacs-defaults--set option form)
  (put option 'romacs-defaults-set t))

(defun romacs-defaults--defer (option form)
  "Set OPTION to FORM's value later, unless its mode is toggled meanwhile."
  (let ((note (lambda () (put option 'romacs-defaults-toggled t))))
    (add-hook (intern (format "%s-hook" option)) note)
    (push (list option form note) romacs-defaults--pending)))

(defun romacs-defaults--apply (settings)
  "Make each (OPTION FORM [idle]) of SETTINGS OPTION's standard value, and set it,
an `idle' one later.  OPTION's own standard value is kept, as its
`romacs-defaults-gnu' property."
  (dolist (setting settings)
    (let ((option (car setting)) (form (cadr setting)))
      (unless (get option 'romacs-defaults-gnu)
        (put option 'romacs-defaults-gnu
             (list (or (get option 'standard-value)
                       (list (custom-quote (default-value option)))))))
      (put option 'standard-value (list form))
      (if (eq (nth 2 setting) 'idle)
          (romacs-defaults--defer option form)
        (romacs-defaults--set-ours option form))))
  (when romacs-defaults--pending
    (add-hook 'pre-command-hook #'romacs-defaults--set-pending)
    (run-with-idle-timer 0 nil #'romacs-defaults--set-pending)))

(defun romacs-defaults--forget-pending ()
  "Set no pending setting: leave their modes' hooks and the triggers."
  (remove-hook 'pre-command-hook #'romacs-defaults--set-pending)
  (dolist (entry romacs-defaults--pending)
    (remove-hook (intern (format "%s-hook" (car entry))) (nth 2 entry))
    (put (car entry) 'romacs-defaults-toggled nil))
  (setq romacs-defaults--pending nil))

(defun romacs-defaults--set-pending ()
  "Set the pending `idle' settings whose modes the user left alone, once.
Run at the first idle moment or before the first command."
  (let ((pending (mapcar (lambda (entry) (cons (get (car entry) 'romacs-defaults-toggled) entry))
                         (reverse romacs-defaults--pending))))
    (romacs-defaults--forget-pending)
    (dolist (toggled-entry pending)
      (unless (or (car toggled-entry) (not romacs-defaults-mode))
        (romacs-defaults--set-ours (nth 1 toggled-entry) (nth 2 toggled-entry))))))

(defun romacs-defaults--restore (settings)
  "Give each option of SETTINGS its own standard value back, in reverse order.
An option this mode did not set, or whose value is no longer the
setting's, keeps its value."
  (romacs-defaults--forget-pending)
  (dolist (setting (reverse settings))
    (let* ((option (car setting))
           (gnu (car (get option 'romacs-defaults-gnu)))
           (ours (and gnu (get option 'romacs-defaults-set)
                      (equal (default-value option) (eval (cadr setting) t)))))
      (when gnu
        (put option 'standard-value gnu)
        (put option 'romacs-defaults-gnu nil)
        (put option 'romacs-defaults-set nil)
        (when ours (romacs-defaults--set option (car gnu)))))))

(defvar-local romacs-defaults--numbered nil
  "Whether `romacs-defaults--line-numbers' turned this buffer's numbers on.")

(defun romacs-defaults--line-numbers ()
  "Number a programming buffer's lines, on `prog-mode-hook' while the mode is on."
  (unless display-line-numbers-mode
    (display-line-numbers-mode 1)
    (setq romacs-defaults--numbered t)))

(defun romacs-defaults--line-numbers-off ()
  "Leave `prog-mode-hook', and turn off the numbers it turned on."
  (remove-hook 'prog-mode-hook #'romacs-defaults--line-numbers)
  (dolist (buffer (buffer-list))
    (with-current-buffer buffer
      (when romacs-defaults--numbered
        (setq romacs-defaults--numbered nil)
        (display-line-numbers-mode -1)))))

(defun romacs-defaults--auto-save-directory ()
  "On `auto-save-mode-hook': make auto-save/, where the setting puts the
current buffer's auto-save file, when that is where it goes.  GNU makes
backups' directory itself."
  (let ((directory (expand-file-name "auto-save/" user-emacs-directory)))
    (when (and buffer-auto-save-file-name
               (string-prefix-p directory (expand-file-name buffer-auto-save-file-name)))
      (ignore-error file-error (make-directory directory t)))))

(define-minor-mode romacs-defaults-mode
  "Toggle Romacs's interactive defaults, `romacs-defaults-settings'.
On, each setting is its option's standard value and the option has it.
Settings for modes the first frame does not need wait for the first idle
moment or command.  A file visited under a memory-only directory stays
off the disk (lisp/session/romacs-ram-files.el); a buffer turning
`auto-save-mode' on gets the auto-save directory made.  Off, each option
has its GNU standard value again, unless it was given another value while
the mode was on.  An interactive session turns this on before the user's
init, unless started with -Q."
  :global t
  :group 'romacs-defaults
  (if romacs-defaults-mode
      (progn (romacs-defaults--apply romacs-defaults-settings)
             (when (eq (lookup-key ctl-x-map "m") 'compose-mail)
               (define-key ctl-x-map "m" #'romacs-mail))
             (add-hook 'prog-mode-hook #'romacs-defaults--line-numbers)
             (add-hook 'find-file-hook #'romacs-ram-files-keep-off-disk)
             (add-hook 'after-change-major-mode-hook #'romacs-ram-files-keep-off-disk)
             (add-hook 'auto-save-mode-hook #'romacs-defaults--auto-save-directory))
    (romacs-defaults--line-numbers-off)
    (when (eq (lookup-key ctl-x-map "m") #'romacs-mail)
      (define-key ctl-x-map "m" 'compose-mail))
    (remove-hook 'find-file-hook #'romacs-ram-files-keep-off-disk)
    (remove-hook 'after-change-major-mode-hook #'romacs-ram-files-keep-off-disk)
    (remove-hook 'auto-save-mode-hook #'romacs-defaults--auto-save-directory)
    (romacs-defaults--restore romacs-defaults-settings)))

(defun romacs-defaults-log-stop ()
  "Stop the log still arriving in this buffer: kill its process, keep its text."
  (interactive nil log-view-mode)
  (let ((process (get-buffer-process (current-buffer))))
    (when (process-live-p process)
      (kill-process process)
      (message "Log stopped"))))

(defun romacs-defaults--log-arriving (command)
  "COMMAND, while this buffer's log arrives and `romacs-defaults-mode' is on."
  (and romacs-defaults-mode (process-live-p (get-buffer-process (current-buffer))) command))

(with-eval-after-load 'log-view
  (define-key log-view-mode-map [remap keyboard-quit]
    '(menu-item "" romacs-defaults-log-stop :filter romacs-defaults--log-arriving)))

(with-eval-after-load 'vc
  ;; Its defcustom gave the option GNU's standard value again.
  (when romacs-defaults-mode (put 'vc-log-show-limit 'standard-value '(0))))

(with-eval-after-load 'org
  ;; Likewise.
  (when romacs-defaults-mode (put 'org-startup-truncated 'standard-value '(nil))))

(with-eval-after-load 'notmuch-hello
  ;; Likewise.
  (when romacs-defaults-mode (put 'notmuch-hello-auto-refresh 'standard-value '(nil))))

(with-eval-after-load 'ibuffer
  ;; Likewise.
  (when romacs-defaults-mode
    (put 'ibuffer-formats 'standard-value (cdr (assq 'ibuffer-formats romacs-defaults-settings)))))

(defun romacs-defaults-start (quick)
  "Start this session's defaults; the GUI calls this before the user's init.
The per-user files of the libraries above follow this session's
`user-emacs-directory', as GNU computes them when it loads those libraries
in the session.  Unless QUICK (-Q), `romacs-defaults-mode' is on, as the
session's standard state."
  (mapc #'custom-reevaluate-setting romacs-defaults--session-options)
  ;; Less motion when the desktop asks for it, once, when idle: an
  ;; accessibility setting, so -Q follows it too.
  (when (fboundp 'romacs-motion--follow-desktop)
    (run-with-idle-timer 1 nil #'romacs-motion--follow-desktop))
  (unless quick
    (put 'romacs-defaults-mode 'standard-value '(t))
    (romacs-defaults-mode 1)))

(provide 'romacs-defaults)
;;; romacs-defaults.el ends here
