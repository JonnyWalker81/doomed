(progn
;;; keyboard.el --- VM2: the Lisp half of the command loop  -*- lexical-binding: t -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Evaluated once per VM, with its prelude (prims/mod.rs `PRELUDES'). The command
;; loop's step (keyboard.c command_loop_1), its prologue and the turn each
;; command runs in, and the key reader (read_key_sequence, read_char), are
;; Rust (crates/romacs-vm/src/command_loop/), as are this command's keys
;; (the input stream's); they call the hooks, waits, echo and reader hooks
;; below.  The shells that catch errors and throws around the step (the
;; host's command, command_loop_2, the recursive edit) and keyboard macros
;; (macros.c Fexecute_kbd_macro) are Lisp; the GNU primitives are Rust
;; entry points into these functions.
;;
;; Events come from `unread-command-events', then the executing keyboard
;; macro, then the host keyboard (host_input.rs) when one is attached.
;; Without one, a read that would wait signals end of file; see
;; ledger/divergences VM2-KBD1 for this and the other limits of this port.
;; This whole file is compiled as one form before its defvars run, so its
;; own variables are only ever set, never let-bound.

;;; Code:

(defvar romacs--command-loop-level 0 "keyboard.c command_loop_level.")
(defvar romacs--executing-macro nil
  "macros.c executing_kbd_macro: the macro under way, for error messages.")
(defvar romacs--macro-iterations 0 "macros.c executing_kbd_macro_iterations.")
(defvar romacs--key-sequence-command nil "keyboard.c read_key_sequence_cmd.")
(defvar romacs--key-sequence-remapped nil "keyboard.c read_key_sequence_remapped.")

;; BOOTSTRAP STAND-INS (ledger/divergences VM2-KBD1). The command loop calls
;; `command-execute' (simple.el) and `undefined' (subr.el), which a bare VM
;; has not loaded. These minimal copies are installed only where nothing is
;; defined; loading GNU's files replaces them.
(unless (fboundp 'command-execute)
  (defun command-execute (cmd &optional record-flag keys special)
    "Execute CMD as an editor command (simple.el:2794, without disabled
commands and autoloads)."
    (let ((prefixarg (unless special
                       (prog1 prefix-arg
                         (setq current-prefix-arg prefix-arg prefix-arg nil)))))
      (if (arrayp (indirect-function cmd))
          (execute-kbd-macro (indirect-function cmd) prefixarg)
        (call-interactively cmd record-flag keys)))))
(defvar romacs--undefined-stand-in nil
  "The stand-in `undefined' below, when it is the one installed: a launch
that defines GNU's later replaces what is still this.")
(unless (fboundp 'undefined)
  (defun undefined ()
    "Beep to tell the user this binding is undefined (subr.el:1297)."
    (interactive)
    (ding)
    (message "%s is undefined" (key-description (this-single-command-keys)))
    (setq prefix-arg nil))
  (setq romacs--undefined-stand-in (symbol-function 'undefined)))

(defun romacs--host-input-p ()
  "Non-nil when the embedder attached a keyboard (Vm::set_host_input)."
  (and (boundp 'romacs--host-input) romacs--host-input))

;;;; read_char

;; The host wait's rounds (background callbacks, special events, process
;; output, worker messages, timers, auto-saves, idle collection) are Rust:
;; crates/romacs-vm/src/command_loop/idle.rs, for read_char's wait and for
;; the GUI's idle pass (`romacs--idle-round').  They call the functions
;; below only for the work they find, and read the variables below on
;; every round.

(defvar romacs--reading-command-keys nil
  "Non-nil while the command loop reads a command's key sequence, between
commands: completed background commands may run their callbacks then.")

(defun romacs--wait-state ()
  "What a host wait's deadline depends on besides the clock: whether input
is requeued, and when each ordinary and idle timer fires.  A redisplay
inside the wait that changes it (a mode-line `:eval' that schedules a
timer) ends the wait, so the deadline is computed again (host_input.rs)."
  (let ((times nil)
        (lists (list (and (boundp 'timer-list) timer-list)
                     (and (boundp 'timer-idle-list) timer-idle-list))))
    (while lists
      (let ((timers (car lists)))
        (while timers
          (setq times (cons (romacs--timer-time (car timers)) times)
                timers (cdr timers))))
      (setq times (cons 'idle times) lists (cdr lists)))
    (cons (romacs--unread-p) times)))

(defvar romacs-batch-read-horizon 1.0
  "Seconds a batch read with nothing queued waits for a timer to queue input.
With no live process or file watch, the read ends in end of input once
no timer or idle timer is due within this many seconds, or once it has
waited this long since the last one went quiet: batch GNU would block
for the terminal forever.")

(defun romacs--batch-live-p ()
  "Non-nil while a file watch or a live process could still queue input."
  (or (and (fboundp 'romacs--file-notify-watching-p) (romacs--file-notify-watching-p))
      (and (fboundp 'process-list)
           (catch 'found
             (dolist (process (process-list))
               ;; `process-live-p' is subr.el's: a bare VM has not loaded it.
               (when (memq (process-status process) '(run stop open listen connect))
                 (throw 'found t)))))))

(defun romacs--batch-input-soon-p ()
  "Non-nil while something could queue input for a batch read soon.
That is a live file watch or process, or a timer or idle timer due within
`romacs-batch-read-horizon'.  Idle timers count once Emacs is idle."
  (or (romacs--batch-live-p)
      (let ((delay (romacs--timer-delay)))
        (and delay (<= delay romacs-batch-read-horizon)))))

(defun romacs--read-batch-wait (seconds)
  "kbd_buffer_get_event's wait with no terminal to read: run timers, idle
timers, process output and file notification events until input is
requeued, or SECONDS pass, or, without SECONDS, until no input may come
soon: none queued within `romacs-batch-read-horizon' of the last live
process or watch, and no timer due within it.  Return a user signal
that wakes the wait, or nil.  Without SECONDS it idles for the wait,
as GNU's read_char does before it blocks."
  (let* ((pump (fboundp 'romacs--wait-reading-process-output))
         (start (float-time))
         (end (and seconds (+ start seconds)))
         (deadline (+ start romacs-batch-read-horizon))
         (waiting t)
         event)
    (unwind-protect
        (progn
          (unless seconds (romacs--timer-start-idle))
          (while (and waiting (not (setq event (romacs--take-user-signal))))
            (when (fboundp 'romacs--file-notify-dispatch) (romacs--file-notify-dispatch))
            (let ((now (float-time)))
              (when (and pump (romacs--batch-live-p))
                (setq deadline (+ now romacs-batch-read-horizon)))
              (if (or (romacs--unread-p)
                      (if end (>= now end)
                        (or (> now deadline) (not (romacs--batch-input-soon-p)))))
                  (setq waiting nil)
                (let ((slice (if end (min 0.1 (- end now)) 0.1)))
                  (if pump (romacs--wait-reading-process-output slice nil 0 t)
                    (romacs--proc-select nil nil slice t))))))
          ;; A slice may oversleep past the deadline: what fell due runs once
          ;; more before the read gives up.
          (unless (or event seconds (romacs--unread-p)) (romacs--timer-check)))
      (unless seconds (romacs--timer-stop-idle)))
    event))

(defun romacs--batch-end-of-input ()
  "Signal end of input as a batch read does with nothing left to read.
Batch GNU blocks for the terminal here.  With no input left, VM2 leaves
the innermost recursive edit or minibuffer instead, so a command loop
that reports errors cannot spin on this one."
  (if (> (recursion-depth) 0)
      (throw 'exit (lambda () (signal 'end-of-file '("Error reading from stdin"))))
    (signal 'end-of-file '("Error reading from stdin"))))

(defun romacs--host-event-quit ()
  "The host's wait's `quit' once the frame has closed (the quit's data says
so; read_char's wait in Rust takes a C-g's for the read's key).  It leaves the
innermost recursive edit first, as end of input does: the command loop there
reports every signal (GNU's C `error' handler), so it would read, and quit,
again.  Each level quits in turn, down to the host's command."
  (if (> (recursion-depth) 0)
      (throw 'exit (lambda () (signal 'quit nil)))
    (signal 'quit nil)))

(defvar romacs--last-auto-save 0
  "keyboard.c last_auto_save: `num-nonmacro-input-events' at the command
loop's last auto-save.")
(defvar romacs--last-non-minibuffer-size 0
  "keyboard.c last_non_minibuf_size: the size of the last buffer read_char
saw outside the minibuffer, which slows idle auto-saves.")

(defun romacs--auto-save ()
  "read_char's auto-save: `do-auto-save', quietly with
`auto-save-no-message', then record_auto_save.  The subr is fileio.c's.
Value: whether it ran."
  (prog1 (when (fboundp 'do-auto-save)
           (do-auto-save auto-save-no-message nil)
           t)
    (setq romacs--last-auto-save num-nonmacro-input-events)))

(defvar romacs-gc-idle-delay 2
  "Seconds of idleness after which the command loop collects garbage,
once `romacs-gc-idle-factor' says enough was allocated since the last
collection; nil never collects at idle.  Collecting while idle keeps the
pauses off commands; the automatic trigger, `gc-cons-threshold' and
`gc-cons-percentage' with the request code compiled, still governs
collection while commands run.")

(defvar romacs-gc-idle-factor 4
  "The idle collection waits for more than 1/FACTOR of what makes an
automatic collection due, as `garbage-collect-maybe' with FACTOR does.")

(defun romacs--unread-p ()
  "Whether read_char has a requeued event: in any of its unread queues, or
a `switch-frame' a focus change queued (`unread_switch_frame')."
  (or (consp unread-post-input-method-events)
      (consp unread-command-events)
      (consp unread-input-method-events)
      (romacs--unread-switch-frame-p)))

(defvar input-method-exit-on-first-char nil
  "keyboard.c `Fset's this: non-nil when the input method is to return its
first character at once, as a `read-key-sequence' outside the command loop
binds it.")

(defvar input-method-use-echo-area nil
  "keyboard.c `Fset's this: non-nil when the input method is to show its
guidance through the prompt of its own reads, as every read that is not a
command's binds it.")

;; keyboard.c make_lispy_event's buttons and wheel: the host reads
;; (romacs-pointer PREFIX BASE X Y LINES AGE) from the pointer
;; (command.rs `PointerEvent'), and these make it GNU's event.

(defvar romacs--pointer-last nil
  "The last button press or wheel turn, for counting clicks: (BASE FRAME X
Y TIME COUNT), keyboard.c's button_down_time and double_click_count.")
(defvar romacs--pointer-pressed nil
  "The position of each button now down, by its base name: keyboard.c's
button_down_location.")

(defun romacs--pointer-count (base x y time)
  "The click count of BASE at X, Y at TIME, in milliseconds: one more than
the last such press's while it came within `double-click-time' of it and
within `double-click-fuzz' pixels, else 1; now the last."
  (let* ((last romacs--pointer-last)
         (fuzz double-click-fuzz)
         (frame (romacs--pointer-frame))
         (count (if (and last
                         (eq (nth 0 last) base) (eq (nth 1 last) frame)
                         (<= (abs (- x (nth 2 last))) fuzz) (<= (abs (- y (nth 3 last))) fuzz)
                         (or (eq double-click-time t)
                             (and (integerp double-click-time) (< (- time (nth 4 last)) double-click-time))))
                    (1+ (nth 5 last))
                  1)))
    (setq romacs--pointer-last (list base frame x y time count))
    count))

(defun romacs--pointer-frame ()
  "The top-level frame of the selected one: where the host's X and Y are."
  (let ((frame (selected-frame)))
    (while (frame-parent frame) (setq frame (frame-parent frame)))
    frame))

(defun romacs--pointer-name (prefix count base)
  "The event symbol of BASE, clicked COUNT times, after modifiers PREFIX."
  (let ((name (intern (concat (and prefix (symbol-name prefix))
                              (cond ((= count 2) "double-") ((> count 2) "triple-"))
                              base))))
    (put name 'event-kind 'mouse-click)
    name))

(defun romacs--band-string-at (position)
  "The (STRING . INDEX) of POSITION, a place in a window's pane header,
mode line or header line, as its `posn-string': the line's text and the
character under X, the position's X, or nil past it.  A pane header is
the window's tab line; Rust keeps its text as painted
\(`romacs--pane-header-string-at')."
  (if (eq (nth 1 position) 'tab-line)
      (romacs--pane-header-string-at (nth 0 position) (car (nth 2 position)))
    (romacs--line-string-at position)))

(defun romacs--line-string-at (position)
  "The (STRING . INDEX) of POSITION in a window's mode line or header
line (`romacs--band-string-at')."
  (let* ((window (nth 0 position)) (x (car (nth 2 position)))
         (format (window-parameter window (if (eq (nth 1 position) 'mode-line) 'mode-line-format 'header-line-format)))
         (string (format-mode-line (or format (buffer-local-value (if (eq (nth 1 position) 'mode-line) 'mode-line-format 'header-line-format)
                                                                   (window-buffer window)))
                                   t window))
         (low 0) (high (length string)))
    ;; The largest index whose text before it is no wider than X.
    (while (> (- high low) 1)
      (let ((middle (/ (+ low high) 2)))
        (if (<= (string-pixel-width (substring string 0 middle) (window-buffer window)) x) (setq low middle) (setq high middle))))
    (and (< 0 (length string)) (<= x (string-pixel-width string (window-buffer window))) (cons string low))))

(defun romacs--pointer-event (pointer)
  "The mouse event of host event POINTER, (romacs-pointer PREFIX BASE X Y
LINES AGE), or nil where no window shows: GNU's (NAME POSITION [COUNT
[LINES]]).  A release where its press was is a click, a drag elsewhere; a
wheel counts its turns in the same time as clicks."
  (let* ((prefix (nth 1 pointer)) (base (nth 2 pointer))
         (x (nth 3 pointer)) (y (nth 4 pointer)) (lines (nth 5 pointer))
         (time (- (truncate (* 1000 (float-time))) (or (nth 6 pointer) 0)))
         (text (symbol-name base))
         (press (cdr (assoc text romacs--pointer-pressed)))
         (position (progn
                     ;; A release ends its press, wherever it comes.
                     (when press (setq romacs--pointer-pressed (assoc-delete-all text romacs--pointer-pressed)))
                     (posn-at-x-y (max -1 x) (max -1 y) (romacs--pointer-frame)))))
    (when (nth 1 position)
      (setcar (nthcdr 3 position) time)
      ;; A wheel over a band has no use for its string.
      (when (and (memq (nth 1 position) '(tab-line mode-line header-line)) (not (string-prefix-p "wheel-" text)))
        (setcar (nthcdr 4 position) (condition-case nil (romacs--band-string-at position) (error nil))))
      (cond
       ((string-prefix-p "down-" text)
        (let ((count (romacs--pointer-count base x y time))
              (button (substring text 5)))
          (setq romacs--pointer-pressed (cons (cons button (list position x y count)) (assoc-delete-all button romacs--pointer-pressed)))
          (if (= count 1)
              (list (romacs--pointer-name prefix 1 text) position)
            (list (romacs--pointer-name prefix count text) position count))))
       ((string-prefix-p "wheel-" text)
        (let ((count (romacs--pointer-count base x y time)))
          (append (list (romacs--pointer-name prefix count text) position)
                  (and (or (> count 1) (> lines 1)) (list count))
                  (and (> lines 1) (list lines)))))
       (t
        (let ((count (or (nth 3 press) 1)))
          (cond
           ;; A press elsewhere (a bar's): the button came up, as GNU
           ;; ignores it.
           ((null press) nil)
           ((or (>= (abs (- x (nth 1 press))) double-click-fuzz)
                (>= (abs (- y (nth 2 press))) double-click-fuzz))
            (list (romacs--pointer-name prefix count (concat "drag-" text)) (car press) position count))
           (t (append (list (romacs--pointer-name prefix count text) position)
                      (and (> count 1) (list count)))))))))))

(defvar romacs--queue-transport nil
  "Non-nil while an embedder's transport runs a command from the events it
queued (`romacs--transport-command'): with no host keyboard, a read that
finds the queues empty ends input at once, as if no more could come.")

(defun romacs--read-batch-input (seconds)
  "read_char's sources without a host keyboard, for the Rust reader: a user
signal is an event (kbd_buffer_get_event), a special one running its
binding; else batch GNU's wait in kbd_buffer_get_event, which runs
timers, process output and file notification events until SECONDS pass
or, without SECONDS, for as long as one of them could queue input
\=(`romacs--read-batch-wait'), then ends input.  Under an embedder's
transport (`romacs--queue-transport') there is no wait: SECONDS have
passed, or input ends.  Value: the event, t to read the queues again, or
nil when SECONDS passed."
  (let ((c (romacs--take-user-signal)))
    (cond (c (if (romacs--special-event c) t c))
          (romacs--queue-transport (unless seconds (romacs--batch-end-of-input)))
          ((or seconds (fboundp 'romacs--wait-reading-process-output))
           (let ((event (romacs--read-batch-wait seconds)))
             (cond (event (if (romacs--special-event event) t event))
                   ((romacs--unread-p) t)
                   ((null seconds) (romacs--batch-end-of-input)))))
          (t (romacs--batch-end-of-input)))))

(defun romacs--clear-echo ()
  "read_char's wipe of the echo area, `echo-area-clear-hook' first."
  (romacs--safe-run-hooks 'echo-area-clear-hook)
  (message nil))

;;;; read_key_sequence

(defvar romacs--sequence-start-functions nil
  "Functions run with no arguments once per key sequence, after its first
event is read and before it is looked up: a choice of keymaps made here
holds for the whole sequence, whatever arrives between its keys.")

(defvar romacs--key-read-functions nil
  "Functions called with each event a key sequence's read reads, as
it reads it.  They only observe: what the read reads, records and
returns is as without them (key hints hide on the next key).")

(defvar romacs--prefix-help-functions nil
  "Functions offered a prefix's unbound help key in a command read, each
called with the prefix (the sequence before it, translated) and the
event; one returning non-nil has taken it: the read goes on with the
prefix pending, as if the key had not come.  Offered only where taking
it changes nothing else (`romacs--read-key-sequence').")

(defvar romacs--sequence-end-functions nil
  "Functions run with no arguments when a read whose sequence started
ends, normally or not: a choice made at its start is undone here, so a
read nested in another's restores the outer one's.")

;;;; command_loop_1 (the step, its prologue and its turn are Rust)

(defun romacs--special-event (event)
  "keyboard.c read_char for a special EVENT such as (focus-in FRAME): run
its `special-event-map' binding at once, outside any key sequence, with
EVENT as its keys.  Value: whether EVENT ran a command.  A VM without
GNU's preloaded Lisp has the bindings but not frame.el's handlers.  A
keymap primitive comes first: a VM's first one binds `special-event-map'
(keymap.rs `ensure_keymaps'), and a VM that reads no key has run none."
  (current-global-map)
  (let ((command (lookup-key special-event-map (vector (if (consp event) (car event) event)))))
    (when (commandp command)
      (setq last-input-event event)
      (command-execute command nil (vector event) t)
      t)))

(defun romacs--transport-command ()
  "`romacs--host-command' for an embedder with no host keyboard, whose
command's keys it queued (Vm::command_keys): a read past them ends input
at once (`romacs--queue-transport')."
  (let ((romacs--queue-transport t))
    (romacs--host-command)))

(defun romacs--command-execute ()
  "keyboard.c command_loop_1's dispatch of `this-command', one request
from the Rust step: the display's delete-selection policy
(romacs-editing.el), a command it supersedes running as `ignore', as
delsel.el's `pre-command-hook' makes it, so it still consumes the prefix
argument; then `command-execute'."
  (when (and (fboundp 'romacs-delete-selection-before-command)
             (romacs-delete-selection-before-command this-command))
    (setq this-command 'ignore))
  (command-execute this-command))

(defun romacs--top-level-1 ()
  "keyboard.c top_level_1 under its catch, which the command loop runs on
reaching its outer level: evaluate `top-level', reporting an error as
cmd_error does.  After a throw to `top-level', startup.el's
`normal-top-level' says so."
  (catch 'top-level
    (when top-level
      (condition-case data (eval top-level t)
        ((debug t) (romacs--cmd-error data))))))

(defvar romacs--signaling-function nil
  "eval.c Vsignaling_function: the function whose call signalled the error
the command loop handles, for `command-error-function'.")

(defun romacs--note-signals (function)
  "Call FUNCTION, noting for cmd_error which function signals out of it."
  (handler-bind-1 function '(t) #'romacs--note-signaling-function))

(defun romacs--c-half-p (function)
  "Whether FUNCTION is a private `romacs--' function: the Lisp half of
something GNU writes in C, whose frames GNU never records."
  (and (symbolp function)
       (eq t (compare-strings "romacs--" nil nil (symbol-name function) 0 8))))

(defun romacs--note-signaling-function (_error)
  "eval.c signal_or_quit's Vsignaling_function, from the frames below this
handler: past the top one, and past `error' after it.  A `signal' frame
whose caller is `error' or `user-error' is dropped first: pinned GNU runs
subr.el native-compiled, whose call to `signal' records no frame.  A frame
called by a C half, and the run of C halves under it, are dropped too:
they are C in GNU, so its top frame is the primitive that called them."
  (let ((frames nil) (n 0))
    (mapbacktrace (lambda (_evald function _args _flags)
                    (when (< n 16) (setq frames (cons function frames) n (1+ n))))
                  #'romacs--note-signaling-function)
    (setq frames (cdr (nreverse frames)))
    (if (and (eq (car frames) 'signal) (memq (car (cdr frames)) '(error user-error)))
        (setq frames (cdr frames)))
    (when (romacs--c-half-p (car (cdr frames)))
      (setq frames (cdr frames))
      (while (romacs--c-half-p (car frames)) (setq frames (cdr frames))))
    (setq frames (cdr frames))
    (if (eq (car frames) 'error) (setq frames (cdr frames)))
    (setq romacs--signaling-function (car frames))))

(defun romacs--cmd-error (data)
  "keyboard.c cmd_error and cmd_error_internal: report DATA through
`command-error-function' and resume the command loop.  Any error but
`minibuffer-quit' ends the macro."
  (let ((context (cond ((null romacs--executing-macro) "")
                       ((= romacs--macro-iterations 1) "After 1 kbd macro iteration: ")
                       (t (format "After %d kbd macro iterations: "
                                  romacs--macro-iterations))))
        (signal (if (memq 'quit (get (car data) 'error-conditions)) nil romacs--signaling-function)))
    (setq romacs--signaling-function nil)
    (if (not (memq 'minibuffer-quit (get (car data) 'error-conditions)))
        (setq executing-kbd-macro nil romacs--executing-macro nil)
      ;; An M-x that quit its minibuffer is part of the macro being defined.
      (when defining-kbd-macro (romacs--finalize-kbd-macro-chars)))
    (setq prefix-arg nil last-prefix-arg nil quit-flag nil)
    (let ((standard-output t) (standard-input t)
          (print-level 10) (print-length 10) (inhibit-quit t))
      (when command-error-function
        (funcall command-error-function data context signal))))
  (setq quit-flag nil inhibit-quit nil)
  0)

;; keyboard.c Fcommand_error_default_function, entered from Rust
;; (prims/keyboard.rs) so that batch reports reach it before the rest of
;; the command loop is in use.
(defun romacs--command-error-default-function (data context signal)
  "Produce default output for unhandled error message.
In batch, print it to stderr and exit; a `minibuffer-quit' rings the bell
and is printed to standard output instead.  Interactively, ring the bell
and show it in the echo area; *Messages* logs it with SIGNAL, the function
that signalled, as print_error_message logs its caller."
  (or (stringp context) (signal 'wrong-type-argument (list 'stringp context)))
  (let ((text (concat context (error-message-string data)))
        (minibuffer-quit (memq 'minibuffer-quit (get (car-safe data) 'error-conditions))))
    (cond ((and noninteractive (not minibuffer-quit))
           (message "%s" text) (kill-emacs -1))
          (noninteractive (ding t) (princ text t))
          ((and signal (symbolp signal))
           (if minibuffer-quit (ding t) (discard-input) (ding))
           (let ((inhibit-message t))
             (message "%s" (concat context (symbol-name signal) ": " (error-message-string data))))
           (let ((message-log-max nil)) (message "%s" text)))
          (t (if minibuffer-quit (ding t) (discard-input) (ding))
             (message "%s" text))))
  nil)

(defun romacs--command-loop-steps ()
  "keyboard.c command_loop_1 past its start: steps until an executing
keyboard macro ends.  Value: nil."
  (while (romacs--command-loop-step))
  nil)

(defun romacs--command-loop-2 (errors)
  "keyboard.c command_loop_2: run the command loop until it returns.
Each round enters it by its prologue turn, outside the handler; with
ERRORS, any signal is reported by the next round's prologue and the loop
goes on (a recursive edit, whose handler is GNU's C `error', which also
lets the debugger in); else only `minibuffer-quit' is (a keyboard macro),
so any other signal leaves through the caller.  As GNU's cmd_error is the
handler itself, a signal out of the report leaves the loop."
  (let ((entry nil) (again t))
    (while again
      (romacs--command-loop-prologue entry)
      (setq entry (if errors
                      (condition-case data
                          (progn (romacs--note-signals #'romacs--command-loop-steps) nil)
                        ((debug t) (list 'error data)))
                    (condition-case data (progn (romacs--command-loop-steps) nil)
                      (minibuffer-quit (list 'error data))))
            again entry)))
  nil)

;;;; Recursive edits

(defun romacs--recursive-edit-1 ()
  "keyboard.c recursive_edit_1: run a command loop until a throw to `exit'.
Its value t quits, a string is an error, a function is called."
  (let ((val (let ((standard-output (if (> romacs--command-loop-level 0) t standard-output))
                   (standard-input (if (> romacs--command-loop-level 0) t standard-input))
                   (inhibit-redisplay nil))
               (prog1 (catch 'exit (romacs--command-loop-2 t))
                 (setq romacs--executing-macro nil)))))
    (cond ((eq val t) (signal 'quit nil))
          ((stringp val) (signal 'error (list val)))
          ((functionp val) (funcall val)))
    nil))

(defun romacs--recursive-edit ()
  "keyboard.c Frecursive_edit."
  (let ((buffer (and (not (eq (current-buffer) (window-buffer (selected-window))))
                     (current-buffer))))
    (setq romacs--command-loop-level (1+ romacs--command-loop-level))
    (unwind-protect (romacs--recursive-edit-1)
      (setq romacs--command-loop-level (1- romacs--command-loop-level))
      (when buffer (set-buffer buffer))))
  nil)

(defun romacs--exit-recursive-edit (abort)
  "keyboard.c Fexit_recursive_edit, or with ABORT Fabort_recursive_edit."
  (if (or (> romacs--command-loop-level 0) (> (minibuffer-depth) 0))
      (throw 'exit abort)
    (signal 'user-error '("No recursive edit is in progress"))))

(defun romacs--top-level ()
  "keyboard.c Ftop_level."
  (throw 'top-level nil))

;;;; Keyboard macros

(defvar romacs--kbd-macro-events nil
  "macros.c kbd_macro_buffer up to kbd_macro_ptr: the events stored while
a macro is defined, newest first.")
(defvar romacs--kbd-macro-end 0
  "macros.c kbd_macro_end: how many of `romacs--kbd-macro-events', oldest
first, belong to the macro; later ones are the current command's.")

(defun romacs--store-kbd-macro-char (event)
  "macros.c store_kbd_macro_char: store EVENT in the macro being defined."
  (when defining-kbd-macro
    (setq romacs--kbd-macro-events (cons event romacs--kbd-macro-events)))
  nil)

(defun romacs--finalize-kbd-macro-chars ()
  "macros.c finalize_kbd_macro_chars: the events stored so far belong to
the macro."
  (setq romacs--kbd-macro-end (length romacs--kbd-macro-events)))

(defun romacs--cancel-kbd-macro-events ()
  "macros.c Fcancel_kbd_macro_events: drop this command's stored events."
  (setq romacs--kbd-macro-events
        (nthcdr (- (length romacs--kbd-macro-events) romacs--kbd-macro-end)
                romacs--kbd-macro-events))
  nil)

(defun romacs--end-kbd-macro ()
  "macros.c end_kbd_macro: stop defining; the events that belong to the
macro become `last-kbd-macro'."
  (romacs--cancel-kbd-macro-events)
  (setq defining-kbd-macro nil
        last-kbd-macro (vconcat (reverse romacs--kbd-macro-events))))

(defun romacs--start-kbd-macro (append no-exec)
  "macros.c Fstart_kbd_macro."
  (if defining-kbd-macro (error "Already defining kbd macro"))
  (if (null append)
      (progn (setq romacs--kbd-macro-events nil romacs--kbd-macro-end 0)
             (message "Defining kbd macro..."))
    (let ((macro last-kbd-macro) (events nil) (i 0))
      (or (stringp macro) (vectorp macro) (signal 'wrong-type-argument (list 'arrayp macro)))
      ;; A string's 0x80 bit is the meta modifier.
      (while (< i (length macro))
        (let ((c (aref macro i)))
          (if (and (stringp macro) (natnump c) (/= 0 (logand c #x80)))
              (setq c (logior #x8000000 (logand c (lognot #x80)))))
          (setq events (cons c events) i (1+ i))))
      (setq romacs--kbd-macro-events events romacs--kbd-macro-end (length events))
      (unless no-exec (execute-kbd-macro macro 1))
      (message "Appending to kbd macro...")))
  (setq defining-kbd-macro t)
  nil)

(defun romacs--end-kbd-macro-command (repeat loopfunc)
  "macros.c Fend_kbd_macro."
  (unless defining-kbd-macro (error "Not defining kbd macro"))
  (if (null repeat) (setq repeat 1)
    (or (integerp repeat) (signal 'wrong-type-argument (list 'fixnump repeat))))
  (romacs--end-kbd-macro)
  (message "Keyboard macro defined")
  (cond ((= repeat 0) (execute-kbd-macro last-kbd-macro repeat loopfunc))
        ((> repeat 1) (execute-kbd-macro last-kbd-macro (1- repeat) loopfunc)))
  nil)

(defun romacs--call-last-kbd-macro (prefix loopfunc)
  "macros.c Fcall_last_kbd_macro: the macro runs as the commands before it
see it, and its last command stays `this-command'."
  (setq this-command last-command real-this-command last-kbd-macro)
  (cond (defining-kbd-macro (error "Can't execute anonymous macro while defining one"))
        ((null last-kbd-macro) (error "No kbd macro has been defined"))
        (t (execute-kbd-macro last-kbd-macro prefix loopfunc)))
  (setq this-command last-command)
  nil)

(defun romacs--discard-input ()
  "keyboard.c Fdiscard_input: end the macro being defined, without the
current command's keys, and drop requeued input."
  (when defining-kbd-macro
    (romacs--end-kbd-macro))
  (setq unread-command-events nil)
  nil)

(defun romacs--execute-kbd-macro (macro count loopfunc)
  "macros.c Fexecute_kbd_macro."
  (let ((repeat 1) (success 0) (continue t) final)
    (setq romacs--macro-iterations 0)
    (when count (setq repeat (prefix-numeric-value count)))
    (setq final (indirect-function macro))
    (unless (or (stringp final) (vectorp final))
      (error "Keyboard macros must be strings or vectors"))
    (let ((outer-macro executing-kbd-macro)
          (outer-index executing-kbd-macro-index)
          (outer-command real-this-command))
      ;; pop_kbd_macro restores the outer macro on every exit.
      (unwind-protect
          (progn
            (while continue
              (setq executing-kbd-macro final romacs--executing-macro final
                    executing-kbd-macro-index 0 prefix-arg nil)
              (if (and loopfunc (null (funcall loopfunc)))
                  (setq continue nil)
                (romacs--command-loop-2 nil)
                (setq success (1+ success) romacs--macro-iterations success)
                (setq repeat (1- repeat))
                (setq continue (and (/= repeat 0)
                                    (or (stringp executing-kbd-macro)
                                        (vectorp executing-kbd-macro))))))
            (setq romacs--executing-macro nil
                  real-this-command executing-kbd-macro))
        (setq executing-kbd-macro outer-macro
              executing-kbd-macro-index outer-index
              real-this-command outer-command)
        (run-hooks 'kbd-macro-termination-hook))))
  nil)

;; The command loop's turn hooks (`crates/romacs-vm/src/command_loop/turn.rs`):
;; no-ops by default (`turn.rs` skips calling a hook that is still `ignore`;
;; replacing or advising them enables turn tracing).
(defalias 'owner--turn-start #'ignore
  "Called with KIND and OBJECT as a command turn opens.")
(defalias 'romacs-turn-end #'ignore
  "Called with KIND and OUTCOME as a command turn closes.")

(provide 'romacs-keyboard)
)
