;;; romacs-agent-providers.el --- Provider instances, model catalog and pickers -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Layer 2 of the `romacs-agent' DAG.  Owns provider instance resolution
;; (including T3 Code settings), model caching and background probing,
;; effort resolution, and instance/account picker rows.

;;; Code:
(require 'cl-lib)
(require 'json)
(require 'seq)
(require 'romacs-mcp)
(require 'romacs-agent-record)
(require 'romacs-agent-core)
(require 'romacs-agent-drivers)

(defun romacs-agent--harness-of (name)
  "The harness an instance NAME names by its leading word."
  (and (string-match "\\`[[:alpha:]]+" name) (intern (downcase (match-string 0 name)))))

(defun romacs-agent--provider (entry)
  "ENTRY of `romacs-agent-providers', (NAME . DIRECTORY) or (NAME . PLIST),
as an instance: a plist of :name :display :harness :config-dir :key
:enabled :program :arguments :model :effort :models :options :source
\(and :t3-id for one of T3's)."
  (let* ((name (car entry))
         (options (if (listp (cdr entry)) (cdr entry) (list :config-dir (cdr entry))))
         (harness (or (plist-get options :harness) (romacs-agent--harness-of name)))
         (known (cdr (gethash harness romacs-agent--driver-table))))
    (unless known
      (user-error "Agent provider %s: no harness %s" name harness))
    (list :name name :harness harness
          :display (or (plist-get options :display) (capitalize name))
          :config-dir (plist-get options :config-dir)
          ;; Its continuation key (T3's): what a switch keeps or changes.
          :key (cons harness (romacs-agent--home harness (plist-get options :config-dir)))
          :enabled (if (plist-member options :enabled) (plist-get options :enabled) t)
          :program (if (plist-member options :program) (plist-get options :program)
                     (symbol-value (plist-get known :program-option)))
          :arguments (if (plist-member options :arguments) (plist-get options :arguments)
                       (symbol-value (plist-get known :arguments-option)))
          :model (plist-get options :model) :effort (plist-get options :effort)
          :models (plist-get options :models) :options (plist-get options :options)
          :source (or (plist-get options :source) 'lisp) :t3-id (plist-get options :t3-id)
          :t3-store (plist-get options :t3-store))))

(defvar romacs-agent-t3-settings)
(declare-function romacs-agent-t3-read "romacs-agent-t3" (file harness-of generation))
(declare-function romacs-agent-t3-store "romacs-agent-t3" (settings))

(defun romacs-agent--t3-harnesses ()
  "A function from T3 Code's driver name to the harness running it, or
nil: its index built once, when first asked."
  (let ((index nil))
    (lambda (driver)
      (unless index
        (setq index (make-hash-table :test #'equal))
        (dolist (cell romacs-agent--drivers)
          (when-let* ((name (plist-get (cdr cell) :t3-driver))) (puthash name (car cell) index))))
      (gethash driver index))))

(defun romacs-agent--walk-instances (stop)
  "`romacs-agent-providers' as (INSTANCES . CONSTRAINTS), as
`romacs-agent-instances' says.  A non-nil STOP ends the walk at the first
instance it accepts: finding that need not read a long list."
  (let* ((taken (make-hash-table :test #'equal)) (instances nil) (problems nil) (unknown nil)
         (add (lambda (instance)
                (push instance instances)
                (when (and stop (funcall stop instance)) (throw 'romacs-agent--walked nil)))))
    (catch 'romacs-agent--walked
      (dolist (entry (romacs-agent--providers))
        (if (or (eq entry 't3) (eq (car-safe entry) 't3))
            (let ((settings (progn (require 'romacs-agent-t3)
                                   (or (plist-get (cdr-safe entry) :settings) romacs-agent-t3-settings))))
              (pcase-let ((`(,t3 . ,why)
                           (romacs-agent-t3-read settings (romacs-agent--t3-harnesses) romacs-agent--driver-generation)))
                (setq problems (append (reverse why) problems))
                (dolist (row t3)
                  (unless (gethash (car row) taken)
                    (puthash (car row) t taken)
                    ;; Its threads' titles are in the store beside these settings.
                    (funcall add (romacs-agent--provider
                                  (append row (list :t3-store (romacs-agent-t3-store settings)))))))))
          (unless (gethash (car entry) taken)
            (puthash (car entry) t taken)
            (condition-case err (funcall add (romacs-agent--provider entry))
              (user-error (push (list :source 'lisp :id (car entry) :reason (error-message-string err)) problems)
                          (setq unknown t)))))))
    ;; The harnesses there are, once.
    (when unknown
      (push (list :source 'lisp :id nil
                  :reason (format "Romacs runs: %s" (mapconcat (lambda (h) (symbol-name (car h))) romacs-agent--drivers ", ")))
            problems))
    (cons (nreverse instances) (nreverse problems))))

(defun romacs-agent-instances (&optional constraints)
  "The instances `romacs-agent-providers' names, in its order, each a plist
\=(`romacs-agent--provider'): the first entry of a name wins; the `t3'
entry, or (t3 :settings FILE), stands for T3 Code's instances there
\=(`romacs-agent-t3-settings').  Disabled ones are kept: they are not
offered, but their sessions still resume.  With CONSTRAINTS non-nil,
return (INSTANCES . CONSTRAINTS), the second saying, for each instance
Romacs cannot run, why."
  (let ((walked (romacs-agent--walk-instances nil)))
    (if constraints walked (car walked))))

(defun romacs-agent--configured (name)
  "The instance NAME, or whose T3 id is NAME, or nil."
  (let ((instances (romacs-agent-instances)))
    (or (cl-find name instances :key (lambda (i) (plist-get i :name)) :test #'equal)
        (cl-find name instances :key (lambda (i) (plist-get i :t3-id)) :test #'equal))))

(defun romacs-agent--instance (name harness)
  "The instance NAME as configured now, else HARNESS's defaults: what a
session recorded under NAME runs, its directory aside."
  (let ((provider (romacs-agent--configured name)))
    (if (eq (plist-get provider :harness) harness) provider
      (romacs-agent--provider (list name :harness harness)))))

(defun romacs-agent--config-dir (provider)
  "PROVIDER's configuration directory, absolute, or nil for its harness's
default (the harness then runs with its variable unset)."
  (let ((dir (plist-get provider :config-dir))
        (default (plist-get (romacs-agent--driver-of (plist-get provider :harness)) :config-default)))
    (when (and dir (not (string= (file-name-as-directory (expand-file-name dir))
                                 (file-name-as-directory (expand-file-name default)))))
      (directory-file-name (expand-file-name dir)))))

(defun romacs-agent--check-config-dir (provider dir)
  "Signal a clear error when PROVIDER's configuration directory DIR is
missing: the harness would start empty there, and could not resume."
  (when (and dir (not (file-directory-p (expand-file-name dir))))
    (user-error "Agent provider %s: configuration directory %s does not exist"
                provider (expand-file-name dir))))

(defun romacs-agent--check-session-config (session)
  "Refuse to run SESSION when its recorded configuration directory is gone."
  (romacs-agent--check-config-dir (romacs-agent-provider session) (romacs-agent-config-dir session)))

(defun romacs-agent--env-words (variable dir)
  "The `env' words setting VARIABLE to DIR, or unsetting it for nil:
whatever the editor's own environment and the user manager's say."
  (if dir (list "env" (concat variable "=" dir)) (list "env" "-u" variable)))

(defun romacs-agent--environment-words (session)
  "The `env' words giving SESSION's harness its configuration directory."
  (romacs-agent--env-words (romacs-agent--harness-get session :config-variable) (romacs-agent-config-dir session)))

(defun romacs-agent--default-provider ()
  (or (romacs-agent--default-provider-name)
      (let ((enabled (lambda (i) (plist-get i :enabled))))
        (plist-get (cl-find-if enabled (car (romacs-agent--walk-instances enabled))) :name))
      (user-error "No agent provider: `romacs-agent-providers' names no enabled instance")))

(defun romacs-agent--models-file (name)
  "Where the models instance NAME's harness reported are kept."
  (expand-file-name (concat "models/" (replace-regexp-in-string "[^[:alnum:]_.-]" "_" name) ".json")
                    (romacs-agent--state-root)))

(defun romacs-agent--models-stamp (instance)
  "What models kept for INSTANCE hold for: its program, resolved; nil when
it is not found.  Not the file's time: a version manager's shim keeps its
own while the harness behind it changes: an updated harness is asked
again, as nothing is kept for it."
  (when-let* ((found (executable-find (plist-get instance :program))))
    (file-truename found)))

(defun romacs-agent--models-stamp-matches-p (saved path)
  "Whether SAVED identifies PATH, including an older path-and-time stamp."
  (and path
       (or (equal saved path)
           ;; Older editors can still write the shared cache.
           (and (stringp saved)
                (string-prefix-p (concat path " ") saved)
                (when-let* ((attrs (file-attributes path)))
                  (equal saved (concat path " " (format-time-string
                                                 "%s.%N" (file-attribute-modification-time attrs)))))))))

(defun romacs-agent--models-kept (instance)
  "The rows INSTANCE's harness reported, if its present program did."
  (when-let* ((kept (romacs-agent--read-json (romacs-agent--models-file (plist-get instance :name))))
              ((hash-table-p kept))
              ((romacs-agent--models-stamp-matches-p (gethash "stamp" kept) (romacs-agent--models-stamp instance)))
              ((vectorp (gethash "models" kept))))
    (mapcar (lambda (row)
              (cons (gethash "id" row)
                    (append (list :label (gethash "label" row) :efforts (append (gethash "efforts" row) nil))
                            (when (eq (gethash "defaultModel" row) t) (list :default-model t))
                            (when-let* ((default (romacs-agent--value (gethash "defaultEffort" row))))
                              (list :default-effort default)))))
            (gethash "models" kept))))

(defvar romacs-agent--models-probes (make-hash-table :test #'equal)
  "Each instance's models asked for in this run, by its name: the probe's
process while it runs (`romacs-agent--probe-models'), else the time its
harness last answered or a session's reported them.")

(defvar romacs-agent-models-changed-functions nil
  "Functions called with an instance once the models its harness reports
are kept: a picker open shows them.")

(defun romacs-agent--keep-models (instance rows)
  "Keep ROWS, what INSTANCE's harness reports, none being an answer too.
A cache: one not written is reported, never in the way of the answer it
came in."
  (with-demoted-errors "romacs-agent: keeping models: %S"
    (let ((name (plist-get instance :name)))
      (unless (process-live-p (gethash name romacs-agent--models-probes))
        (puthash name (float-time) romacs-agent--models-probes))
      (when-let* ((stamp (romacs-agent--models-stamp instance)))
        (let ((file (romacs-agent--models-file name)))
          (make-directory (file-name-directory file) t)
          (romacs-agent--write-json
           file (romacs-mcp--object
                 "stamp" stamp
                 "models" (vconcat (mapcar (lambda (row)
                                             (romacs-mcp--object
                                              "id" (car row) "label" (plist-get (cdr row) :label)
                                              "efforts" (vconcat (plist-get (cdr row) :efforts))
                                              "defaultModel" (if (plist-get (cdr row) :default-model) t :false)
                                              "defaultEffort" (or (plist-get (cdr row) :default-effort) :null)))
                                           rows)))))
          (romacs-agent--run-hook 'romacs-agent-models-changed-functions instance)))))

(defconst romacs-agent--probe-timeout 30
  "Seconds a harness has to answer a models probe.")

(defun romacs-agent--probe-lines (pending text)
  "PENDING, a partial line, and TEXT as (LINES . REST): its whole lines,
and what follows the last."
  (let ((parts (split-string (concat pending text) "\n")))
    (cons (butlast parts) (car (last parts)))))

(defun romacs-agent--probe-read (read line)
  "What READ, a probe's :read, says of LINE, one it wrote, or nil."
  (when-let* ((object (ignore-errors (json-parse-string line :object-type 'hash-table
                                                        :null-object :null :false-object :false)))
              ((hash-table-p object)))
    (funcall read object)))

(defun romacs-agent--probe-models (instance &optional done)
  "Ask INSTANCE's program for its models in the background, keeping what
it reports (`romacs-agent--keep-models'), then call DONE, when given, with
\(:models ROWS) or (:error TEXT).  Nothing when its driver cannot be
asked, or a probe of it runs; the process otherwise.  One its driver
will not ask now is not asked, DONE told why, and stays due."
  (let* ((name (plist-get instance :name))
         (program (plist-get instance :program))
         (probe (plist-get (romacs-agent--driver-of (plist-get instance :harness)) :models-probe)))
    (when (and probe (stringp program) (executable-find program)
               (not (process-live-p (gethash name romacs-agent--models-probes))))
      (condition-case err
          (pcase (funcall probe instance)
            ((and (pred stringp) why) (when done (funcall done (list :error why))) nil)
            ((and (pred consp) asked)
             (puthash name (romacs-agent--probe-process instance asked done) romacs-agent--models-probes)))
        (error (puthash name (float-time) romacs-agent--models-probes)
               (when done (funcall done (list :error (error-message-string err))))
               nil)))))

(defun romacs-agent--probe-said (errors)
  "The last line ERRORS, a probe's stderr buffer, holds, or nil."
  (when (buffer-live-p errors)
    (with-current-buffer errors
      (let ((line (car (last (split-string (buffer-string) "\n" t "[ \t]+")))))
        (and line (truncate-string-to-width line 200))))))

(defun romacs-agent--probe-ended (instance outcome errors done)
  "INSTANCE's probe ended with OUTCOME, ERRORS its stderr pipe: what it
reported kept, then DONE called with OUTCOME."
  (puthash (plist-get instance :name) (float-time) romacs-agent--models-probes)
  (when (eq (car outcome) :models) (romacs-agent--keep-models instance (cadr outcome)))
  (let ((said (and (eq (car outcome) :error) (romacs-agent--probe-said (process-buffer errors)))))
    (when (buffer-live-p (process-buffer errors)) (kill-buffer (process-buffer errors)))
    (delete-process errors)
    (when done (funcall done (if said (list :error (format "%s: %s" (cadr outcome) said)) outcome)))))

(defun romacs-agent--probe-spawn (errors &rest arguments)
  "`make-process' of ARGUMENTS; ERRORS, its stderr pipe, gone with its
buffer should it not start."
  (condition-case err (apply #'make-process arguments)
    (error (kill-buffer (process-buffer errors))
           (delete-process errors)
           (signal (car err) (cdr err)))))

(defun romacs-agent--probe-process (instance probe done)
  "Run PROBE, of INSTANCE's driver, as `romacs-agent--probe-models' says."
  (let* ((process-environment (romacs-agent--harness-environment))
         (default-directory (expand-file-name "~/"))
         (variable (plist-get (romacs-agent--driver-of (plist-get instance :harness)) :config-variable))
         (errors (make-pipe-process :name "romacs-agent-models stderr" :noquery t
                                    :buffer (generate-new-buffer " *romacs-agent-models*" t)))
         (pending "") (over nil)
         (finish (lambda (process outcome)
                   (unless over
                     (setq over t)
                     (delete-process process)
                     (romacs-agent--probe-ended instance outcome errors done))))
         (process
          (romacs-agent--probe-spawn
           errors
           :name "romacs-agent-models" :connection-type 'pipe :noquery t :stderr errors
           :command (append (romacs-agent--env-words variable (romacs-agent--config-dir instance))
                            (plist-get probe :argv))
           :filter (lambda (process text)
                     (pcase-let ((`(,lines . ,rest) (romacs-agent--probe-lines pending text)))
                       (setq pending rest)
                       (when-let* ((outcome (cl-some (lambda (line) (romacs-agent--probe-read (plist-get probe :read) line))
                                                     lines)))
                         (funcall finish process outcome))))
           :sentinel (lambda (process _event)
                       (unless (process-live-p process)
                         (funcall finish process (list :error "ended unanswered")))))))
    (run-at-time romacs-agent--probe-timeout nil
                 (lambda () (when (process-live-p process) (funcall finish process (list :error "no answer")))))
    (process-send-string process (plist-get probe :input))
    process))

(defun romacs-agent--enabled-instances ()
  (cl-remove-if-not (lambda (i) (plist-get i :enabled)) (romacs-agent-instances)))

(defun romacs-agent--models-due (instances asked)
  "Those of INSTANCES to ask for their models: by ASKED
\(`romacs-agent--models-probes'), not asked in this run, and with nothing
kept for their present program (`romacs-agent--models-kept').  Sessions
report their models as they start; a harness is otherwise asked only
when asked to (`romacs-agent-refresh')."
  (cl-remove-if (lambda (instance)
                  (or (gethash (plist-get instance :name) asked)
                      (romacs-agent--models-kept instance)))
                instances))

(defun romacs-agent--want-models (&optional instances)
  "Ask each of INSTANCES (every enabled one when nil) for its models in
the background when it is due (`romacs-agent--models-due'): what is kept
is shown meanwhile, and a picker open shows what it reports."
  (mapc #'romacs-agent--probe-models
        (romacs-agent--models-due (or instances (romacs-agent--enabled-instances)) romacs-agent--models-probes)))

(defun romacs-agent--models (instance)
  "The models INSTANCE offers, each (ID . PLIST): its own :models, what
its harness reported, then `romacs-agent-models'.  The rows of one id
merge, the earlier's fields winning, and a default effort the efforts
that won do not hold is none."
  (let ((seen (make-hash-table :test #'equal)) (rows nil))
    (dolist (row (append (plist-get instance :models) (romacs-agent--models-kept instance)
                         (alist-get (plist-get instance :harness) romacs-agent-models)))
      (if-let* ((known (gethash (car row) seen)))
          (setcdr known (append (cdr known) (cdr row)))
        (push (puthash (car row) (cons (car row) (cdr row)) seen) rows)))
    (dolist (row rows)
      (let ((default (plist-get (cdr row) :default-effort)))
        (when (and default (not (member default (plist-get (cdr row) :efforts))))
          (setcdr row (append (list :default-effort nil) (cdr row))))))
    (nreverse rows)))

(defun romacs-agent--effort-fits-p (instance model effort)
  "Whether MODEL, as INSTANCE knows it, takes EFFORT: true of a model it
does not know, or of none named."
  (let ((row (and model (assoc model (romacs-agent--models instance)))))
    (or (null row) (member effort (plist-get (cdr row) :efforts)))))

(defun romacs-agent--model-row (models model)
  "Find MODEL in MODELS, or the reported default when MODEL is nil."
  (if model (assoc model models)
    (seq-find (lambda (row) (plist-get (cdr row) :default-model)) models)))

(defun romacs-agent--instance-default-effort (harness provider model)
  "The reported default effort for MODEL on HARNESS's PROVIDER instance,
or the instance's own model when MODEL is nil."
  (when-let* ((provider provider)
              ((gethash harness romacs-agent--driver-table))
              (instance (romacs-agent--instance provider harness)))
    (let ((model (or model (plist-get instance :model))))
      (plist-get (cdr (romacs-agent--model-row (romacs-agent--models instance) model)) :default-effort))))

(defun romacs-agent--model-default-effort (session selection)
  "The reported default effort for SELECTION's model in SESSION."
  (romacs-agent--instance-default-effort
   (romacs-agent-harness session) (plist-get selection :provider) (plist-get selection :model)))

(defun romacs-agent--efforts-of (instance model)
  "The efforts INSTANCE offers MODEL, its own model when nil; those of
every model it knows when it knows neither."
  (let* ((models (romacs-agent--models instance))
         (row (romacs-agent--model-row models (or model (plist-get instance :model)))))
    (if row (plist-get (cdr row) :efforts)
      (delete-dups (cl-loop for row in models append (copy-sequence (plist-get (cdr row) :efforts)))))))

(defun romacs-agent--instance-rows (instance label default)
  "The picker's rows of INSTANCE, called LABEL, the instance DEFAULT:
each (TEXT :provider NAME :model ID :efforts EFFORTS :default-effort EFFORT
:group HEADING :note NOTE).  The first takes the instance's own defaults."
  (let* ((models (romacs-agent--models instance))
         (model (plist-get instance :model)) (effort (plist-get instance :effort))
         (own-row (romacs-agent--model-row models model))
         (own (cdr own-row))
         (default-effort (or effort (plist-get own :default-effort)))
         (dir (or (plist-get instance :config-dir)
                  (plist-get (romacs-agent--driver-of (plist-get instance :harness)) :config-default)))
         (missing (and (plist-get instance :config-dir) (not (file-directory-p (expand-file-name dir)))
                       "dir missing"))
         (group (format "%s  %s%s" label (abbreviate-file-name dir) (if default "  default" "")))
         (common (list :provider (plist-get instance :name) :group group)))
    (cons (append (list (format "%s · default" label)
                        :efforts (romacs-agent--efforts-of instance nil)
                        :default-effort (plist-get own :default-effort)
                        :note (or missing
                                  (format "%s · effort %s" (or model (car own-row) "configured model")
                                          (or default-effort "unreported"))))
                  common)
          (mapcar (lambda (row)
                    (let ((efforts (plist-get (cdr row) :efforts)))
                      (append (list (format "%s · %s" label (or (plist-get (cdr row) :label) (car row)))
                                    :model (car row) :efforts efforts
                                    :default-effort (plist-get (cdr row) :default-effort)
                                    :note (or missing
                                              (and efforts (format "effort %s...%s" (car efforts) (car (last efforts))))
                                              ""))
                              common)))
                  models))))

(defun romacs-agent--account-rows ()
  "Every enabled instance's rows (`romacs-agent--instance-rows'), the
default instance's first."
  (let* ((default (plist-get (romacs-agent--configured (romacs-agent--default-provider)) :name))
         (labels (make-hash-table :test #'equal))
         (enabled (cl-remove-if-not (lambda (i) (plist-get i :enabled)) (romacs-agent-instances)))
         (first-p (lambda (i) (equal (plist-get i :name) default))))
    (cl-loop for instance in (append (cl-remove-if-not first-p enabled) (cl-remove-if first-p enabled))
             for display = (plist-get instance :display)
             ;; Two instances may be shown alike: rows must differ.
             for label = (if (gethash display labels) (format "%s (%s)" display (plist-get instance :name)) display)
             do (puthash display t labels)
             append (romacs-agent--instance-rows instance label (equal (plist-get instance :name) default)))))

(defun romacs-agent--read-ordered (prompt candidates properties &rest arguments)
  "Read one of CANDIDATES, a list, with PROMPT, in their order; PROPERTIES
is more of their metadata (`completion-extra-properties'), ARGUMENTS the
rest of `completing-read''s."
  (let ((completion-extra-properties
         (append '(:display-sort-function identity :cycle-sort-function identity) properties)))
    (apply #'completing-read prompt candidates arguments)))

(declare-function romacs-complete-refresh "romacs-complete" (minibuffer))

(defun romacs-agent--pick-row (rows-of &optional prompt)
  "One of the rows the function ROWS-OF returns (`romacs-agent--picker-rows'),
asked for, the first the default unless PROMPT names an explicit choice.
The models are those known: a harness
due is asked in the background (`romacs-agent--want-models'), and its
answer shows in the rows while they are asked for."
  (romacs-agent--want-models)
  (let* ((rows (funcall rows-of)) (default (unless prompt (caar rows))) (minibuffer nil)
         (fields (lambda (text) (cdr (assoc text rows))))
         (changed (lambda (_instance)
                    (setq rows (funcall rows-of))
                    (when (buffer-live-p minibuffer)
                      (with-current-buffer minibuffer
                        (setq-local minibuffer-completion-table (mapcar #'car rows))))
                    (when (fboundp 'romacs-complete-refresh) (romacs-complete-refresh minibuffer)))))
    (add-hook 'romacs-agent-models-changed-functions changed)
    (unwind-protect
        (let ((text (minibuffer-with-setup-hook (lambda () (setq minibuffer (current-buffer)))
                      (romacs-agent--read-ordered
                       (format-prompt (or prompt "Agent") default) (mapcar #'car rows)
                       ;; Grouped by instance, each with its note.
                       (list :group-function
                             (lambda (text transform) (if transform text (plist-get (funcall fields text) :group)))
                             :affixation-function
                             (lambda (texts)
                               (mapcar (lambda (text)
                                         (list text "" (propertize (concat "  " (plist-get (funcall fields text) :note))
                                                                   'face 'completions-annotations)))
                                       texts)))
                       nil t nil nil default))))
          (cons text (cdr (assoc text rows))))
      (remove-hook 'romacs-agent-models-changed-functions changed))))

(cl-defun romacs-agent--read-effort (efforts default &optional (inherited nil offer-default))
  "Read an effort from EFFORTS, starting at DEFAULT.
When OFFER-DEFAULT, offer nil as Default with the INHERITED level."
  (let* ((label (and offer-default (if inherited (format "Default (%s)" inherited) "Default")))
         (choices (if label (cons label efforts) efforts))
         (default (or default label))
         (answer (romacs-agent--read-ordered (format-prompt "Effort" default) choices nil nil t nil nil default)))
    (unless (or (equal label answer) (string-empty-p answer)) answer)))

(defun romacs-agent--instance-options (instance options)
  "A session's start OPTIONS on INSTANCE: what they ask for, else the
instance's model and effort (the effort only when it fits the model)."
  (append (and (not (plist-get options :model)) (plist-get instance :model)
               (list :model (plist-get instance :model)))
          (and (not (plist-get options :effort)) (plist-get instance :effort)
               (romacs-agent--effort-fits-p instance (plist-get options :model) (plist-get instance :effort))
               (list :effort (plist-get instance :effort)))
          options))

(provide 'romacs-agent-providers)
;;; romacs-agent-providers.el ends here
