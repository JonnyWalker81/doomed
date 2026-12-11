;;; romacs-agent-core.el --- Core options, struct, registry and paths for agent sessions -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Base layer (Layer 0) of the `romacs-agent' DAG:
;;   core -> drivers -> providers -> transport -> journal -> romacs-agent.
;; Owns the `romacs-agent' customization group and core options, the
;; `romacs-agent' struct, session registry tables and pure predicates,
;; observer-deferral primitives, and low-level path, UUID and JSON helpers.

;;; Code:
(require 'cl-lib)
(require 'json)
(require 'romacs-mcp)

(defgroup romacs-agent nil
  "Agent sessions in Romacs."
  :group 'external)

(defcustom romacs-agent-providers '(("claude" . "~/.claude"))
  "The harness instances sessions run under, the first enabled being the
default.  Each entry is (NAME . CONFIG-DIR), or (NAME . PLIST) of
  :harness HARNESS   default NAME's leading word (\"claude2\" and
                     \"claude-work\" are Claude Code, \"codex\" is Codex,
                     \"agy\" is Antigravity)
  :display NAME      default NAME capitalised
  :config-dir DIR    the harness's configuration directory
  :enabled BOOLEAN   nil: not offered, not started; its sessions still resume
  :program PROGRAM, :arguments ARGUMENTS
                     default the harness's own options
                     (`romacs-agent-claude-program', ...)
  :model MODEL, :effort EFFORT
                     what its new sessions run, unless their start says
or the symbol `t3', or (t3 :settings FILE): T3 Code's instances, read
from its settings (`romacs-agent-t3-settings').  The first entry of a
name wins, so entries after `t3' are what runs without T3.

CONFIG-DIR is where the harness keeps its account, settings and
conversations (Claude Code's CLAUDE_CONFIG_DIR, Codex's CODEX_HOME).  It
is given to the harness alone; the harness's default directory, or none,
runs it with that variable unset, as the harness runs by default.  A
session records its instance's directory, and resumes there."
  :type '(repeat (choice (const :tag "T3 Code's instances" t3)
                         (cons :tag "Name and directory" string directory)
                         (cons :tag "Name and options" string plist)
                         (cons :tag "T3 Code's, from a file" (const t3) plist)))
  :group 'romacs-agent)

(defcustom romacs-agent-default-provider nil
  "The name of the instance `romacs-agent-start' offers first, or nil for
the first of `romacs-agent-providers'."
  :type '(choice (const nil) string) :group 'romacs-agent)

(defcustom romacs-agent-machines nil
  "The machines agents run on, one init for all of them: each entry is
\(NAME . PLIST), NAME how the machine is called here and the ssh
destination it is reached at unless PLIST says otherwise, with
  :ssh DESTINATION   what ssh takes (a host, USER@HOST, a Host of its
                     configuration); NAME by default
  :relay COMMAND     how its shell runs `romacs-relay', its shell no
                     login shell (`romacs-agent-remote-relay-command'
                     by default)
  :system NAME       the `system-name' it runs as, NAME by default
  :providers, :default-provider, :pools
                     what `romacs-agent-providers',
                     `romacs-agent-default-provider' and
                     `romacs-agent-pools' are on that machine, each
                     left out leaving that variable's value.
The entry whose :system (else NAME) is this machine's `system-name' is
this machine: its settings are the ones its sessions start under.  Every
other is a machine this editor connects to in the background, whose
sessions it starts and shows (on the board, \\[romacs-agents] then c
asks which machine), reaching the agents service of the Romacs running
there.  Startup reads it once init is done (`after-init-hook'): set it
in init, in `use-package''s :config of a library loaded then (not
deferred), or call `romacs-agent-machines-start' after setting it later."
  :type '(alist :key-type (string :tag "Machine")
                :value-type (plist :options ((:ssh string) (:relay string) (:system string)
                                             (:providers sexp) (:default-provider string)
                                             (:pools sexp))))
  :group 'romacs-agent)

(defun romacs-agent-machine-here ()
  "This machine's entry of `romacs-agent-machines', or nil."
  (let ((system (system-name)))
    (cl-find-if (lambda (entry) (equal (or (plist-get (cdr entry) :system) (car entry)) system))
                romacs-agent-machines)))

(defun romacs-agent-machines-other ()
  "Every entry of `romacs-agent-machines' but this machine's."
  (remq (romacs-agent-machine-here) romacs-agent-machines))

(defun romacs-agent--here (key value)
  "KEY's setting on this machine: its entry's, when it has KEY, else VALUE."
  (let ((plist (cdr (romacs-agent-machine-here))))
    (if (plist-member plist key) (plist-get plist key) value)))

(defun romacs-agent--providers ()
  "`romacs-agent-providers' as this machine has them (`romacs-agent-machines')."
  (romacs-agent--here :providers romacs-agent-providers))

(defun romacs-agent--default-provider-name ()
  "`romacs-agent-default-provider' as this machine has it."
  (romacs-agent--here :default-provider romacs-agent-default-provider))

(defcustom romacs-agent-models nil
  "Models to offer beside those each harness reports of itself, as
\(HARNESS ROW...), a ROW being (ID :label LABEL :efforts EFFORTS
:default-effort EFFORT).  A row of an id the harness reports fills in what
the report leaves out: a label, a default effort.  Each harness reports its
own models (`romacs-agent-refresh'), and an instance's own :models go
before both (`romacs-agent--models').  Starting one names its ID to the
harness; no model named leaves the choice to the harness's configuration."
  :type '(alist :key-type symbol :value-type (repeat sexp)) :group 'romacs-agent)

(defcustom romacs-agent-select-timeout 10
  "Seconds a harness has to confirm a new model or effort before the
session is restarted on it instead."
  :type 'number :group 'romacs-agent)

(defcustom romacs-agent-reply-timeout 3900
  "Seconds a Romacs tool call may take: a session's relay waits that long
for its answer before it withdraws the call (`not executed' when it had
not started, `outcome unknown' when it had), and each harness gives the
call 15 s more, so the relay's answer is the one.  65 minutes, as T3
Code gives its own tools: a delegated task waited on, or a long
evaluation, finishes.  A harness's relay takes it at its launch."
  :type 'number :group 'romacs-agent)

(defcustom romacs-agent-extra-mcp-servers nil
  "MCP servers every agent session gets beside Romacs's own, each a list
\(NAME :command PROGRAM :args ARGS :env ENV): NAME a string of letters,
digits, `-' and `_', PROGRAM the server's executable, ARGS a list of
strings, ENV an alist of (VARIABLE . VALUE) strings, each VARIABLE an
environment variable's name.  Each harness takes
them at a session's launch, in the config Romacs gives it: Claude Code's
mcp.json, Codex's mcp_servers settings.  An entry named romacs, or one
not of that shape, is left out: Romacs's own server is never replaced."
  :type '(repeat (cons :tag "Server" (string :tag "Name")
                       (plist :tag "How it starts" :options ((:command string) (:args (repeat string))
                                                             (:env (alist :key-type string :value-type string))))))
  :group 'romacs-agent)

(defvar romacs-agent-directory-functions nil
  "Functions giving an agent session what its directory calls for, each
called with the directory, local and absolute, as the session's harness
launches, and returning a plist or nil: :mcp-servers, entries shaped as
`romacs-agent-extra-mcp-servers'' that the session gets after those, and
:note, a line its harness is told after `romacs-agent--runtime-note'.
A function that signals is said, and given nothing.")

(defun romacs-agent--directory-call (function dir)
  "FUNCTION's plist for DIR (`romacs-agent-directory-functions'), or nil
when it gives none or signals, which is said."
  (let ((plist (condition-case err (funcall function dir)
                 (error (message "romacs-agent: %s: %s" function (error-message-string err))
                        nil))))
    (and (proper-list-p plist) plist)))

(defun romacs-agent--directory-extras (session key)
  "The KEY values that `romacs-agent-directory-functions' give SESSION's
directory, each function's in order, nil ones left out; none for a
remote directory."
  (let ((dir (and (romacs-agent-p session) (romacs-agent-cwd session))) values)
    (when (and (stringp dir) (not (file-remote-p dir)))
      (run-hook-wrapped 'romacs-agent-directory-functions
                        (lambda (function)
                          (when-let* ((value (plist-get (romacs-agent--directory-call
                                                         function (expand-file-name dir))
                                                        key)))
                            (push value values))
                          nil)))
    (nreverse values)))

(defun romacs-agent--extra-mcp-servers (session)
  "`romacs-agent-extra-mcp-servers', then the servers SESSION's directory
calls for (`romacs-agent-directory-functions'), as (NAME COMMAND ARGS ENV),
each part checked: the ones not of its shape, one named romacs, and a
second of one name left out."
  (let (servers)
    (dolist (entry (append romacs-agent-extra-mcp-servers
                           (apply #'append (seq-filter #'proper-list-p
                                                       (romacs-agent--directory-extras session :mcp-servers))))
                   (nreverse servers))
      (let* ((name (car-safe entry)) (spec (cdr-safe entry))
             (command (and (proper-list-p spec) (plist-get spec :command)))
             (args (and (proper-list-p spec) (plist-get spec :args)))
             (env (and (proper-list-p spec) (plist-get spec :env))))
        (when (and (stringp name) (string-match-p "\\`[A-Za-z0-9_-]+\\'" name) (not (equal name "romacs"))
                   (not (assoc name servers))
                   (stringp command) (proper-list-p args) (cl-every #'stringp args)
                   (proper-list-p env)
                   (cl-every (lambda (pair)
                               (and (consp pair) (stringp (car pair)) (stringp (cdr pair))
                                    (string-match-p "\\`[A-Za-z_][A-Za-z0-9_]*\\'" (car pair))))
                             env))
          (push (list name command args env) servers))))))

(defcustom romacs-agent-unit-properties nil
  "Additional systemd properties applied to each session's unit.
Nil imposes no resource cap so sessions can use the full machine.
Set a list of `KEY=VALUE' strings (for example, `'(\"MemoryMax=8G\")')
to cap a session's unit explicitly."
  :type '(repeat string) :group 'romacs-agent)

(defvar romacs-agent-event-functions nil
  "Functions called with a session and each event it raises.")

(defvar romacs-agent--held nil
  "While drafts are admitted, and until their answers have gone out,
\(SESSIONS OBSERVERS ANSWERS RELEASE): the sessions whose `changed'
waits, the calls of observers that would have run, and (CALLBACK .
ANSWER) for each submit answered, each the newest first; and the one
timer set to let it go, `romacs-agent--release', from when the outermost
admission's answer is kept until that release ends.  No observer runs
inside an admission: the first admission makes it.")

(defvar romacs-agent--releasing nil
  "The hold (`romacs-agent--held') whose release is running, or nil: its
timer has fired, and it is not set again meanwhile.")

(defvar romacs-agent--admitting 0
  "How many admissions are under way, one within another: the hold
\(`romacs-agent--held') is let go only when none is.")

(defun romacs-agent--observe (function)
  "Call FUNCTION, an observer's call: now, or, while drafts are admitted
and answered, once their answers have gone out (`romacs-agent--held')."
  (if romacs-agent--held
      (push function (nth 1 romacs-agent--held))
    (funcall function)))

(defun romacs-agent--run-hook (hook &rest args)
  "Run HOOK, one of the module's observers' hooks, with ARGS: the one way
they are run, now or once the answers held have gone out
\(`romacs-agent--observe').  Hooks whose value is needed at once, or that
are run below the module, are run directly; the test
`romacs-agent-submit-admission-every-hook-goes-through-the-runner' names
them."
  (if romacs-agent--held
      (push (lambda () (apply #'run-hook-with-args hook args)) (nth 1 romacs-agent--held))
    (apply #'run-hook-with-args hook args)))

(defun romacs-agent--call-guarded (what function &rest args)
  "Call FUNCTION with ARGS, WHAT's call (an answer, an observer): its
error or quit said, not passed on."
  (condition-case-unless-debug err (apply function args)
    ((error quit) (message "romacs-agent: %s: %s" what (error-message-string err)))))

(defun romacs-agent--run-held (functions)
  "Call FUNCTIONS, observers' calls held, in order, each one's error or
quit said, not passed on; should one leave by a throw, the rest are
called from a timer, so none is lost."
  (let ((rest functions))
    (unwind-protect
        (while rest (romacs-agent--call-guarded "an observer" (pop rest)))
      (when rest (run-at-time 0 nil #'romacs-agent--run-held rest)))))

(defvar romacs-agent--summaries (make-hash-table :test #'equal)
  "Each session's summary as last made (`romacs-agent-summary'), by id:
\(STAMP KNOWN . SUMMARY), STAMP what it was made from, KNOWN whether its
parent was known.  Dropped when a fact of
the session changes (`romacs-agent--summary-stale'), and made again when
next read.")

(defun romacs-agent--summary-stale (id)
  "Session ID's summary no longer says it: made again when next read."
  (remhash id romacs-agent--summaries))

(defcustom romacs-agent-approval-policy 'allow
  "What Romacs answers when a harness asks to run a tool: `allow', every
tool call, at once, the user never asked (full permissions, as T3 Code's
full access), whatever permission mode the harness was started in; `ask',
the user is asked.  What only the user can answer (a question, a plan to
approve) always comes to the user."
  :type '(choice (const :tag "Allow every tool call" allow) (const :tag "Ask" ask))
  :group 'romacs-agent)

(defvar romacs-agent-input-functions nil
  "Functions called with a session and a request id once a user's message
is written to its harness: before the harness has acted on it, whenever
its journal's record is read back.  The message's `input' event carries
the id as :request.  One written as a draft is admitted
\(`romacs-agent-submit') is told once the draft's answer and state are
kept, not as the line is written.")

(cl-defstruct (romacs-agent (:constructor romacs-agent--make))
  "One agent session."
  id harness provider config-dir cwd dir host-socket connection (seq 0) (state 'starting)
  title model harness-session cost unit buffer
  ;; What it was started with: :model :effort :role :parent :request.
  options
  (approvals (make-hash-table :test #'equal))
  (streamed (make-hash-table :test #'equal))
  (tools (make-hash-table :test #'equal))
  message input (requests 0)
  ;; The last reply, the turns done, and messages waiting for a turn to
  ;; end: (TEXT DELIVERED VALID), DELIVERED called once TEXT reaches the
  ;; harness, and VALID, when given, asked first (nil drops the message).
  reply (turns 0) queue queue-tail (queue-length 0) dispatch cancelled
  ;; The seq of its last prompt, and whether its harness ended in the
  ;; middle of a turn (a resume then takes that turn up again).
  input-seq interrupted
  ;; The seq of its last turn's real end (a done; an exit mid-turn is none).
  (completed-seq 0)
  ;; A delegated session's turn ends its parent has not had, newest
  ;; first: (SEQ RESULT FAILED).
  ends
  ;; The journal seq of its last turn's end, and whether that end failed
  ;; (an error, or the harness exiting mid-turn).
  (done-seq 0) failed
  ;; The journal's size when its last supervisor started.
  journal-start
  ;; What its views show, kept as its events arrive: the harness's permission
  ;; mode, the tokens of its last prompt and its model's window, the last
  ;; record's time, when the running turn began, whether the title is
  ;; generated (the first prompt replaces it), the last turn end its
  ;; chat has shown (nil, recorded before these were kept: every turn end
  ;; it catches up with), and the turn activity the user settled (nil:
  ;; none), both kept in its manifest.
  permission-mode context-used context-window last-time turn-start
  title-auto (seen-seq 0) settled-seq
  ;; The tool its running turn called last.
  activity
  ;; The plan it offers to proceed with by leaving plan mode, by its
  ;; event's seq, or nil (`romacs-agent-proceed').
  plan-offer
  ;; The harness's own transcript this session continues, when it was
  ;; imported from the harness's history: (:path PATH :size BYTES), the
  ;; bytes the harness had written before this session went on with it.
  imported
  ;; Its harness's driver (`romacs-agent-define-harness'), looked up once.
  driver
  ;; The driver's startup state, folded from this run's journal records
  ;; (:run, the seq the run started at, then `handshake' events; an exit
  ;; clears it), the startup line written and
  ;; not yet journaled back, whether the records seen are the live ones
  ;; (the supervisor's replay acknowledged), and the lines written to the
  ;; harness so far, every run's (request ids count on from them).
  driver-state startup-pending caught-up (inputs 0) models-request pending-selection
  ;; Whether the last line was a compaction's boundary: its summary is next.
  compacting
  ;; What runs under it, for its views: its harness's own subagents by tool
  ;; id, then those and its delegated tasks as rows and as a line.
  subagents children-rows children-summary
  ;; When its last turn ended at its instance's usage limit: the report,
  ;; a plist of :provider :text :window :resets.
  limited
  ;; The messages from other sessions it received last, newest first, each
  ;; a plist (`romacs-agent-make-message'), the
  ;; id of the one its running or last turn began with (what it answers),
  ;; and the messages a per-turn harness's next prompt is, with its text
  ;; (:text :messages).
  received answering incoming
  ;; A renewal's brief (romacs-agent-renew.el), carried by its next
  ;; message to the new conversation: folded from the note, the message
  ;; written clears it.  And the seq of a renewal journaled that no run of
  ;; its harness has followed yet: until one does, messages wait.
  brief renewing
  ;; What Romacs asked of it itself, when its last turn began with such a
  ;; prompt (`romacs-agent--input''s OWN, e.g. a renewal's note): that
  ;; turn's end is no one's answer.
  own-turn)

(defvar romacs-agent--sessions (make-hash-table :test #'equal)
  "Session id to session.")

(defvar romacs-agent--requests (make-hash-table :test #'equal)
  "A delegating session's id and a client request id, to the session it
started: a request repeated after a lost reply finds its session.")

(defvar romacs-agent--children (make-hash-table :test #'equal)
  "A session's id to the sessions delegated from it.")

(defvar romacs-agent-requested-functions nil
  "Functions called with a parent's id and a client request id for the id
of the session it started so, when no loaded session is indexed by them:
one a start left a row (`romacs-agent-store-requested').")

(defun romacs-agent-sessions ()
  "Every known session, newest first."
  (sort (hash-table-values romacs-agent--sessions)
        (lambda (a b) (string> (or (romacs-agent-dir a) "") (or (romacs-agent-dir b) "")))))

(defun romacs-agent-loaded (id)
  "The session ID names when this process has it loaded, else nil: for a
check of whether a session in hand is the registered one, and for labels
that should not load a session to be drawn.  `romacs-agent-get' is the
lookup that finds any session."
  (gethash id romacs-agent--sessions))

(put 'romacs-agent-loaded 'romacs-lint-hint
     "only a session already loaded: for identity checks and labels; `romacs-agent-get' finds any session, loading a row")

(defun romacs-agent-children (session)
  "The sessions SESSION delegated."
  (cl-remove-if-not (lambda (child) (eq (romacs-agent-loaded (romacs-agent-id child)) child))
                    (gethash (romacs-agent-id session) romacs-agent--children)))

(defun romacs-agent--index (session)
  "Record SESSION in parent-child and client-request lookup tables."
  (let ((options (romacs-agent-options session)))
    (when-let* ((parent (plist-get options :parent)))
      (push session (gethash parent romacs-agent--children)))
    (when (plist-get options :request)
      (puthash (cons (plist-get options :parent) (plist-get options :request))
               (romacs-agent-id session) romacs-agent--requests))))

(defun romacs-agent--unindex (session)
  "Take SESSION out of the tables `romacs-agent--index' records it in."
  (let ((options (romacs-agent-options session)))
    (when-let* ((parent (plist-get options :parent)))
      (puthash parent (delq session (gethash parent romacs-agent--children)) romacs-agent--children))
    (when-let* ((request (plist-get options :request))
                (key (cons (plist-get options :parent) request))
                ((equal (gethash key romacs-agent--requests) (romacs-agent-id session))))
      (remhash key romacs-agent--requests))))

(defvar romacs-agent--copies (make-hash-table :test #'eq :weakness 'key)
  "Sessions created by `romacs-agent--scratch' for read-only replay.")

(defun romacs-agent--replay-copy-p (session)
  "Whether SESSION is a copy for replaying a recorded conversation."
  (gethash session romacs-agent--copies))

(defun romacs-agent--without (options keys)
  "OPTIONS, a plist, without KEYS."
  (cl-loop for (key value) on options by #'cddr unless (memq key keys) append (list key value)))

(defun romacs-agent-plan-offered (session)
  "The plan SESSION offers to proceed with, its event's seq, or nil: an
offer stands only in plan mode, whatever its records, kept state or row
kept of it."
  (and (plist-get (romacs-agent-options session) :plan) (romacs-agent-plan-offer session)))

(defun romacs-agent-plan-offer-waits (session)
  "The plan SESSION offers (`romacs-agent-plan-offered') while it waits
on its user: SESSION neither put aside (settled, cancelled) nor ended or
detached.  What its state, its summary and its chat say waits on the
user."
  (and (not (romacs-agent-settled-p session)) (not (romacs-agent-cancelled session))
       (not (memq (romacs-agent-state session) '(ended detached)))
       (romacs-agent-plan-offered session)))

(defun romacs-agent--read-through-p (session)
  "Whether SESSION's records are all read into it: the registered session,
its supervisor's replay over (`romacs-agent--live-p'), or none attached."
  (let ((id (romacs-agent-id session)))
    (and (eq (romacs-agent-loaded id) session)
         (or (romacs-agent-caught-up session)
             (not (process-live-p (romacs-agent-connection session)))))))

(defun romacs-agent-asks (session)
  "The approvals SESSION's run waits on that only the user can answer
\(questions, a plan), by request id: the rest the `allow' policy answers.
Its run's, kept in the driver's state."
  (plist-get (romacs-agent-driver-state session) :asks))

(defun romacs-agent--set-asks (session asks)
  (setf (romacs-agent-driver-state session) (plist-put (romacs-agent-driver-state session) :asks asks)))

(defun romacs-agent-questions (session)
  "The asks of SESSION's run (`romacs-agent-asks') that put questions to
the user, not a tool call to approve."
  (plist-get (romacs-agent-driver-state session) :questions))

(defun romacs-agent--set-questions (session questions)
  (setf (romacs-agent-driver-state session) (plist-put (romacs-agent-driver-state session) :questions questions)))

(defun romacs-agent--user-answers-p (session id)
  "Whether SESSION's request ID is its user's to answer: any under a
policy but `allow', else one its run asks (`romacs-agent-asks')."
  (or (not (eq romacs-agent-approval-policy 'allow)) (member id (romacs-agent-asks session))))

(defun romacs-agent--auto-answer-p (_session event)
  "Whether Romacs answers a session's approval EVENT itself: a tool call,
under the `allow' policy, in plan mode as out of it (plan mode is the
harness's own).  A plan presented or a question is the user's to answer."
  (and (eq romacs-agent-approval-policy 'allow)
       (not (plist-get event :user)) (not (plist-get event :plan))))

(defun romacs-agent--live-p (session)
  "Whether SESSION's records are its live ones: the registered session,
its replay over.  A copy drawn again, or a replay, answers nothing."
  (and (eq (romacs-agent-loaded (romacs-agent-id session)) session) (romacs-agent-caught-up session)))

(defun romacs-agent--replaying-p (session)
  "Whether SESSION's supervisor is still replaying it records already
journaled: attached, its replay not yet acknowledged.  What answers only
live records (a redraw, a parent's wake, a manifest write) waits for its
end, `romacs-agent-caught-up-functions', and is done once then."
  (and (process-live-p (romacs-agent-connection session)) (not (romacs-agent-caught-up session))))

(defvar romacs-agent--recovering-ends (make-hash-table :test #'eq :weakness 'key)
  "Sessions whose older turn ends owed their parent are still being read
back from their journal (`romacs-agent--recover-owed-ends').")

(defun romacs-agent--recovering-ends-p (session)
  "Whether SESSION's older owed turn ends are still being read back: its
ends wait to go to its parent till they are all there, in order."
  (and (gethash session romacs-agent--recovering-ends) t))

;;;###autoload
(progn
  (defun romacs-agent--state-root ()
    "Return the root directory for persisted agent session state."
    (expand-file-name "romacs/agents/" (or (getenv "XDG_STATE_HOME") "~/.local/state")))

  (defun romacs-agent--runtime-root ()
    "Return the runtime directory for live agent sockets."
    (expand-file-name "romacs/agents/" (or (getenv "XDG_RUNTIME_DIR") (format "/tmp/romacs%d" (user-uid)))))

  (defun romacs-agent--marks-dir ()
    "Return the directory holding agent obligation marks."
    (expand-file-name "marks" (romacs-agent--state-root)))

  (defun romacs-agent--mark-files (dir &optional count)
    "List up to COUNT obligation mark names in DIR, or all if COUNT is nil."
    (directory-files dir nil "\\`[0-9a-f]" count count)))

(defun romacs-agent--short (id) (substring id 0 (min 8 (length id))))

(defun romacs-agent--key (id)
  "ID's name for its supervisor's socket directory and unit: its short
form, readable, and a digest of all of it, since ids made close together
\(Codex's time-ordered threads) share their first characters."
  (concat (romacs-agent--short id) "-" (substring (secure-hash 'sha256 id) 0 8)))

(defun romacs-agent--host-socket (id)
  "Where the supervisor of session ID listens: under this process's
runtime directory, named by ID alone.  Never read from a record: a copy
of the state under another runtime directory reaches no supervisor
outside it."
  (expand-file-name (concat (romacs-agent--key id) "/host.sock") (romacs-agent--runtime-root)))

(defun romacs-agent--program (name)
  "Romacs's own program NAME, beside the running binary, else on PATH,
else NAME (`romacs-agent--check-companions' refuses that first)."
  (or (romacs-agent--found-program name) name))

(defun romacs-agent--found-program (name)
  (let ((beside (expand-file-name name invocation-directory)))
    (if (file-executable-p beside) beside (executable-find name))))

(defun romacs-agent--check-companions ()
  "Signal a `user-error' unless the supervisor and the relay a session's
harness runs are found: checked before a session is made, so a build
without them starts nothing rather than a session that never comes up."
  (dolist (name '("romacs-agent-host" "romacs-mcp"))
    (unless (romacs-agent--found-program name)
      (user-error "%s is neither beside %s nor on PATH: this build lacks it" name
                  (directory-file-name invocation-directory)))))

(defconst romacs-agent--launch-tries 300
  "How many times, 0.1 s apart, a new supervisor is looked for before its
session is taken never to have started: a loaded host starts a unit
slowly.")

(defun romacs-agent--uuid ()
  "A random version 4 UUID, as Claude Code's --session-id takes it."
  (format "%04x%04x-%04x-4%03x-%04x-%04x%04x%04x"
          (random 65536) (random 65536) (random 65536) (random 4096)
          (logior #x8000 (random 16384)) (random 65536) (random 65536) (random 65536)))

(defun romacs-agent--json (object)
  "OBJECT as JSON text: `json-serialize' gives UTF-8 bytes, this the
characters they encode, to put in a buffer, a string or more JSON.
A `(:raw . STRING)' cell returns STRING as already-encoded JSON."
  (if (eq (car-safe object) :raw)
      (cdr object)
    (decode-coding-string (json-serialize object :false-object :false :null-object :null) 'utf-8)))

(defun romacs-agent--write-json (file object)
  "Write OBJECT as JSON to FILE in UTF-8, atomically, readable only by the user.
Through a temporary file of this write's own, beside FILE: two processes
writing FILE at once (a session's harness answering in each) never take
each other's."
  (let ((coding-system-for-write 'utf-8-unix))
    (romacs-mcp-write-private file (lambda () (insert (romacs-agent--json object))))))

(defun romacs-agent--keep-json (file object)
  "Write OBJECT as JSON to FILE as `romacs-agent--write-json' does, unless
FILE holds it already: a file written again at every launch costs the
editor a write and a rename, which a loaded disk makes long."
  (let ((text (romacs-agent--json object)))
    (unless (and (file-readable-p file)
                 (equal text (with-temp-buffer
                               (let ((coding-system-for-read 'utf-8)) (insert-file-contents file))
                               (buffer-string))))
      (romacs-agent--write-json file object))))

(defun romacs-agent--read-json (file)
  (when (file-readable-p file)
    (with-temp-buffer
      (let ((coding-system-for-read 'utf-8)) (insert-file-contents file))
      (ignore-errors (json-parse-buffer :object-type 'hash-table :null-object nil :false-object nil)))))

(defun romacs-agent--private-directory (directory)
  (make-directory directory t)
  (set-file-modes directory #o700)
  directory)

(defcustom romacs-agent-pick-accounts nil
  "Non-nil: pickers list each account (instance) of a harness, to pin
one.  nil: each harness once, its pool choosing the account
\(`romacs-agent-pools'); \\[universal-argument] \\[universal-argument]
lists the accounts once."
  :type 'boolean :group 'romacs-agent)

(defcustom romacs-agent-image-max-bytes nil
  "Largest image that may be attached or sent, in bytes, or nil for no cap."
  :type '(choice (const :tag "Unlimited" nil) natnum) :group 'romacs-agent)

(defun romacs-agent--uuid-p (id)
  "Whether ID is a UUID, as Claude Code's and Codex's conversations are named."
  (and (stringp id)
       (string-match-p "\\`[0-9a-f]\\{8\\}\\(?:-[0-9a-f]\\{4\\}\\)\\{3\\}-[0-9a-f]\\{12\\}\\'" id)))

(defun romacs-agent--native-id (session)
  "The harness's name for SESSION's conversation: an imported or a
per-turn harness's own id, else the session's."
  (or (romacs-agent-harness-session session) (romacs-agent-id session)))

(defcustom romacs-agent-preambles
  '("\\`Act as the [[:alnum:] -]+ sub-agent for this task\\.?\\'"
    "\\`Context handoff ([[:alnum:]_ -]+):?\\'")
  "Regexps of the first lines an orchestrator (T3 Code) puts before a
delegated task: a title is the task's first line after them."
  :type '(repeat regexp) :group 'romacs-agent)

(defun romacs-agent--task-line (text)
  "TEXT's first line that says what it is about: an orchestrator's
preamble lines (`romacs-agent-preambles') skipped, unless there is no
other; empty for none."
  (let ((lines (split-string (or text "") "\n" t "[ \t]+")))
    (while (and (cdr lines)
                (cl-some (lambda (regexp) (string-match-p regexp (car lines))) romacs-agent-preambles))
      (setq lines (cdr lines)))
    (or (car lines) "")))

(defun romacs-agent--title-auto-json (value)
  "Encode `romacs-agent-title-auto' VALUE for `manifest.json'."
  (cond ((eq value t) t)
        ((memq value '(prompt harness)) (symbol-name value))
        (t :false)))

(defun romacs-agent--title-auto-of (raw id title)
  "Decode manifest `titleAuto' RAW for session ID and TITLE."
  (pcase raw
    (:absent (string-suffix-p (romacs-agent--short id) (or title "")))
    ('t t)
    ("prompt" 'prompt)
    ("harness" 'harness)
    (_ nil)))

(defun romacs-agent-activity-seq (session)
  "The seq of SESSION's last turn activity: its last prompt or turn end."
  (max (or (romacs-agent-input-seq session) 0) (romacs-agent-done-seq session)))

(defun romacs-agent-unseen-p (session)
  "Whether SESSION's last turn end is one its chat has not shown."
  (romacs-agent--unseen-p (romacs-agent-seen-seq session) (romacs-agent-done-seq session)))

(defun romacs-agent--unseen-p (seen done)
  "Whether a session's last turn end, at seq DONE, is past SEEN, the last
its chat has shown (nil: recorded before it was kept)."
  (and seen (> done seen)))

(defconst romacs-agent--inactive-settlement -1
  "A settledSeq that stays settled until explicitly undone.
Nonnegative values in older records acknowledge activity through that seq.")

(defun romacs-agent-settled-p (session)
  "Whether SESSION is inactive or its last activity was acknowledged."
  (let ((settled (romacs-agent-settled-seq session)))
    (and settled (or (eql settled romacs-agent--inactive-settlement)
                     (>= settled (romacs-agent-activity-seq session))))))

(defun romacs-agent--goes-on-p (session)
  "Whether SESSION may still go on by itself: neither cancelled nor settled."
  (not (or (romacs-agent-cancelled session) (romacs-agent-settled-p session))))

(defconst romacs-agent--received-limit 64
  "How many of the messages a session received it keeps to answer.")

(defun romacs-agent--received (session messages)
  "Keep MESSAGES (`romacs-agent-make-message'), one delivery's to SESSION,
to be answered: all of them, however many, and the latest of those
before while `romacs-agent--received-limit' lasts."
  (let* ((ids (mapcar (lambda (m) (plist-get m :id)) messages))
         (earlier (cl-remove-if (lambda (m) (member (plist-get m :id) ids)) (romacs-agent-received session))))
    (setf (romacs-agent-received session)
          (append (reverse messages)
                  (seq-take earlier (max 0 (- romacs-agent--received-limit (length messages))))))))

(defun romacs-agent-received-message (session id)
  "The message SESSION received under ID (`romacs-agent-make-message'), or nil."
  (cl-find id (romacs-agent-received session) :key (lambda (m) (plist-get m :id)) :test #'equal))

(defcustom romacs-agent-start-deadline 120
  "Seconds a session launching may stay `starting' before it is ended
failed, saying so: a launch never leaves a session starting for ever,
whether no run of its harness began (no `run' record from its
supervisor) or one began and never came up (its startup unanswered),
which is left to come up later or be stopped by hand.  Counted from the
launch itself."
  :type 'number :group 'romacs-agent)

(defvar romacs-agent-caught-up-functions nil
  "Functions of a session whose journal's replay is over: what its records
say is all there, what comes now is live.")

(defvar romacs-agent-replay-aborted-functions nil
  "Functions of a session whose attachment ended before its replay was
over: what its replay put off for its catching up is done now, with what
it folded, as no catching up may come.")

(provide 'romacs-agent-core)
;;; romacs-agent-core.el ends here
