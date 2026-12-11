;;; romacs-agent-agy-usage.el --- Antigravity quota, error-step, and usage polling -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Pure parsers for Antigravity quota/rate-limit notices, JSON/Go-map reset
;; durations and timestamps, and native SQLite `ERROR_MESSAGE' step payloads,
;; plus the asynchronous `agy usage --json' headroom poller.

;;; Code:

(require 'cl-lib)
(require 'iso8601)
(require 'json)
(require 'subr-x)
(require 'romacs-agent-driver)
(require 'romacs-agent-usage)

(defvar romacs-agent-agy-program)
(declare-function romacs-agent--value "romacs-agent-record" (value))
(declare-function romacs-agent--driver-of "romacs-agent-drivers" (harness))
(declare-function romacs-agent--file-stamp "romacs-agent-pools" (file))

(defconst romacs-agent--agy-limit-regexp
  "\\(?:quota reached\\|quota exceeded\\|quota_exhausted\\|usage limit\\|rate limit\\|resource_exhausted\\|exhausted.*capacity\\|capacity.*exhausted\\)"
  "Case-insensitive regexp matching Antigravity quota or rate-limit notices.")

(defconst romacs-agent--agy-duration-unit-seconds
  '(("d" . 86400.0) ("h" . 3600.0) ("m" . 60.0) ("s" . 1.0)
    ("ms" . 0.001) ("us" . 1e-6) ("µs" . 1e-6) ("μs" . 1e-6) ("ns" . 1e-9))
  "Seconds per Go/Antigravity duration unit.")

(defconst romacs-agent--agy-usage-timeout 25
  "Seconds before an `agy usage --json' poll is aborted.")

(defconst romacs-agent--agy-effort-order '("low" "medium" "high" "xhigh" "max")
  "Canonical order of Antigravity thinking levels.")

;;; Models and config options

(defun romacs-agent--agy-config-option (options id)
  "Find config option ID in ACP configOptions vector OPTIONS."
  (when (vectorp options)
    (cl-loop for opt across options
             when (and (hash-table-p opt) (equal (gethash "id" opt) id))
             return opt)))

(defun romacs-agent--agy-model-efforts (base available)
  "Supported effort levels for BASE model id from AVAILABLE model rows."
  (let ((prefix (concat base "-"))
        (found nil))
    (when (vectorp available)
      (cl-loop for item across available
               for mid = (and (hash-table-p item) (gethash "modelId" item))
               when (and (stringp mid) (string-prefix-p prefix mid))
               do (let ((suffix (substring mid (length prefix))))
                    (when (member suffix romacs-agent--agy-effort-order)
                      (cl-pushnew suffix found :test #'equal)))))
    (cl-remove-if-not (lambda (level) (member level found)) romacs-agent--agy-effort-order)))

(defun romacs-agent--agy-models (result)
  "Model rows from ACP `session/new', `session/resume' or
`config_option_update' RESULT."
  (let* ((config-options (romacs-agent--value (gethash "configOptions" result)))
         (model-opt (romacs-agent--agy-config-option config-options "model"))
         (thought-opt (romacs-agent--agy-config-option config-options "thought_level"))
         (models-obj (romacs-agent--value (gethash "models" result)))
         (available (and (hash-table-p models-obj) (romacs-agent--value (gethash "availableModels" models-obj))))
         (current-model (and (hash-table-p model-opt) (romacs-agent--value (gethash "currentValue" model-opt))))
         (current-effort (and (hash-table-p thought-opt) (romacs-agent--value (gethash "currentValue" thought-opt))))
         (model-choices (and (hash-table-p model-opt) (romacs-agent--value (gethash "options" model-opt)))))
    (cond
     ((and (vectorp model-choices) (> (length model-choices) 0))
      (cl-loop for choice across model-choices
               for id = (and (hash-table-p choice) (gethash "value" choice))
               for label = (and (hash-table-p choice) (romacs-agent--value (gethash "name" choice)))
               when (stringp id)
               collect (let* ((efforts (romacs-agent--agy-model-efforts id available))
                              (default-effort (and (member current-effort efforts) current-effort)))
                         (cons id (append (list :label (or label id) :efforts efforts)
                                          (when (equal id current-model) (list :default-model t))
                                          (when default-effort (list :default-effort default-effort)))))))
     ((and (vectorp available) (> (length available) 0))
      (let ((cur (and (hash-table-p models-obj) (romacs-agent--value (gethash "currentModelId" models-obj)))))
        (cl-loop for item across available
                 for id = (and (hash-table-p item) (gethash "modelId" item))
                 when (stringp id)
                 collect (cons id (append (list :label (or (romacs-agent--value (gethash "name" item)) id)
                                                :efforts nil)
                                          (when (equal id cur) (list :default-model t))))))))))

;;; Quota and error-step parsing

(defun romacs-agent--agy-iso-time (text)
  "Parse ISO-8601 timestamp TEXT to positive epoch seconds, or nil."
  (when (and (stringp text) (not (string-empty-p text)))
    (let ((sec (ignore-errors (float-time (parse-iso8601-time-string text)))))
      (and (numberp sec) (> sec 0) sec))))

(defun romacs-agent--agy-duration-seconds (spec)
  "Parse Go-style duration SPEC (`3h27m24s', `1.5s', `500ms') to seconds, or nil."
  (when (stringp spec)
    (let ((pos 0) (total 0.0))
      (while (string-match "\\([0-9]+\\(?:\\.[0-9]+\\)?\\)\\(ns\\|us\\|µs\\|μs\\|ms\\|[dhms]\\)" spec pos)
        (setq pos (match-end 0)
              total (+ total (* (string-to-number (match-string 1 spec))
                                (or (cdr (assoc (downcase (match-string 2 spec))
                                                romacs-agent--agy-duration-unit-seconds))
                                    0.0)))))
      (when (> total 0.0)
        (if (= total (truncate total)) (truncate total) total)))))

(defun romacs-agent--agy-reset-seconds (text)
  "Seconds until quota reset stated in TEXT, or nil.
Prefers `quotaResetDelay', falling back to `retryDelay' and `Resets in ...'."
  (when (stringp text)
    (let ((case-fold-search t)
          (dur "\\(\\(?:[0-9]+\\(?:\\.[0-9]+\\)?\\(?:ns\\|us\\|µs\\|μs\\|ms\\|[dhms]\\)\\)+\\)"))
      (cond
       ((string-match (concat "\\bquotaResetDelay\"?[ \t]*:[ \t]*\"?" dur) text)
        (romacs-agent--agy-duration-seconds (match-string 1 text)))
       ((string-match (concat "\\bretryDelay\"?[ \t]*:[ \t]*\"?" dur) text)
        (romacs-agent--agy-duration-seconds (match-string 1 text)))
       ((string-match
         "\\bresets[ \t]+in[ \t]+\\(\\(?:[0-9]+\\(?:\\.[0-9]+\\)?\\(?:ns\\|us\\|µs\\|μs\\|ms\\|[dhms]\\)[ \t]*\\)+\\)"
         text)
        (romacs-agent--agy-duration-seconds (match-string 1 text)))))))

(defun romacs-agent--agy-reset-timestamp (text)
  "Absolute epoch seconds from `quotaResetTimeStamp' in TEXT, or nil."
  (when (and (stringp text)
             (let ((case-fold-search t))
               (string-match "\\bquotaResetTimeStamp\"?[ \t]*:[ \t]*\"?\\([^] \t\r\n\",}]+\\)" text)))
    (romacs-agent--agy-iso-time (match-string 1 text))))

(defun romacs-agent--agy-limit-text-p (text)
  "Whether TEXT describes an Antigravity quota or rate limit."
  (and (stringp text)
       (let ((case-fold-search t))
         (and (string-match-p romacs-agent--agy-limit-regexp text) t))))

(defun romacs-agent--agy-quota-notice (text)
  "Parse an Antigravity server quota warning chunk TEXT into a plist, or nil.
Only standalone single-line warning chunks prefixed with `⚠ ' match, so
normal assistant prose discussing limits does not trigger a limit."
  (when (stringp text)
    (let ((trimmed (string-trim text)))
      (when (and (not (string-match-p "\n" trimmed))
                 (string-match "\\`⚠\ufe0f?[ \t]+\\(.+\\)\\'" trimmed))
        (let ((body (match-string 1 trimmed)))
          (when (romacs-agent--agy-limit-text-p body)
            (list :text body
                  :resets (romacs-agent--agy-reset-timestamp body)
                  :resets-in (romacs-agent--agy-reset-seconds body))))))))

(defun romacs-agent--agy-limit-error (err object)
  "Parse a JSON-RPC prompt error ERR/OBJECT as a quota limit plist, or nil."
  (let ((code (romacs-agent-driver-rpc-error-code object)))
    (when (or (eql code 429)
              (romacs-agent--agy-limit-text-p err)
              (and (stringp err)
                   (let ((case-fold-search t)) (string-match-p "\\(?:http\\|code\\)[ \t]+429\\b" err))))
      (list :text err
            :resets (romacs-agent--agy-reset-timestamp err)
            :resets-in (romacs-agent--agy-reset-seconds err)))))

(defun romacs-agent--agy-api-error-match (text)
  "Extract (HTTP-CODE MESSAGE STATUS) from an API error line in TEXT, or nil."
  (let ((case-fold-search nil))
    (cond
     ((string-match "Error \\([0-9]\\{3\\}\\), Message: \\([^\r\n]+?\\), Status: \\([A-Z_]+\\|[0-9]\\{3\\}[^,\r\n]*\\)" text)
      (list (match-string 1 text) (string-trim (match-string 2 text)) (match-string 3 text)))
     ((string-match "\\b\\([A-Z_]+\\) (code \\([0-9]\\{3\\}\\)): \\([^\r\n]+\\)" text)
      (list (match-string 2 text) (string-trim (match-string 3 text)) (match-string 1 text))))))

(defun romacs-agent--agy-parse-error-step (text)
  "Classify an Antigravity SQLite `ERROR_MESSAGE' step payload TEXT.
Returns a plist with either `:limit LIMIT-PLIST' or `:error MESSAGE', or nil."
  (when (and (stringp text) (not (string-blank-p text)))
    (let ((case-fold-search nil)
          (resets (romacs-agent--agy-reset-timestamp text))
          (resets-in (romacs-agent--agy-reset-seconds text))
          (api (romacs-agent--agy-api-error-match text)))
      (cond
       ((string-match-p "\\breason\"?[ \t]*:[ \t]*\"?QUOTA_EXHAUSTED\\b" text)
        (list :limit (list :text "You have reached your Antigravity quota for this period."
                           :resets resets :resets-in resets-in)))
       ((string-match-p "\\bmessages\\.[0-9]+\\.content\\.[0-9]+\\(?:\\.thinking\\.signature: Field required\\|: Invalid `signature` in `thinking` block\\)" text)
        (list :error "Antigravity's saved conversation has an invalid thinking signature; renew the session to continue."))
       ((string-match-p "\"reason\"[ \t]*:[ \t]*\"VALIDATION_REQUIRED\"" text)
        (let ((url (and (string-match "\"validation_url\"[ \t]*:[ \t]*\"\\([^\"]+\\)\"" text)
                        (match-string 1 text))))
          (list :error (if url (format "Verify your Google account (%s), then retry this turn." url)
                         "Verify your Google account, then retry this turn."))))
       (api
        (pcase-let ((`(,http ,msg ,status) api))
          (if (or (equal http "429") (equal status "RESOURCE_EXHAUSTED"))
              (list :limit (list :text msg :resets resets :resets-in resets-in))
            (list :error msg))))
       (t (list :error "Antigravity stopped this turn because of an error."))))))

(defun romacs-agent--agy-rate-limit-event (limit plan)
  "Build a `rate-limit' event from Antigravity LIMIT plist and PLAN, or nil.
Only emitted when `:resets' or `:resets-in' is known, so an indefinite
rejection never permanently locks an account."
  (let ((resets (plist-get limit :resets))
        (resets-in (plist-get limit :resets-in)))
    (when (or (and (numberp resets) (> resets 0))
              (and (numberp resets-in) (> resets-in 0)))
      (append
       (list :type 'rate-limit :status 'rejected :window "quota"
             :windows (list (apply #'romacs-agent-usage-window
                                   "quota" 1.0 (and (numberp resets) (> resets 0) resets)
                                   :kind 'session :label "Quota"
                                   (when (and (not (and (numberp resets) (> resets 0)))
                                              (numberp resets-in) (> resets-in 0))
                                     (list :resets-in resets-in)))))
       (when plan (list :plan plan))))))

(defun romacs-agent--agy-tier-plan (result)
  "Extract the Antigravity subscription tier name from session RESULT, or nil."
  (let* ((meta (and (hash-table-p result) (gethash "_meta" result)))
         (agy (and (hash-table-p meta) (gethash "antigravity" meta)))
         (tier (and (hash-table-p agy) (gethash "tier" agy)))
         (name (and (hash-table-p tier) (romacs-agent--value (gethash "name" tier)))))
    (and (stringp name) (not (string-empty-p name)) name)))

;;; Usage polling (`agy usage --json')

(defun romacs-agent--agy-usage-scope (group-name)
  "Model-family scope and short label suffix for GROUP-NAME: (SCOPE . SHORT)."
  (let ((name (if (stringp group-name) (string-trim group-name) "")))
    (cond ((let ((case-fold-search t)) (string-match-p "claude.*gpt\\|gpt.*claude" name))
           '("Claude & GPT" . "3P"))
          (t (let ((trimmed (replace-regexp-in-string "[ \t]+[Mm]odels\\'" "" name)))
               (cons (if (string-empty-p trimmed) "Other" trimmed)
                     (if (string-empty-p trimmed) "Other" trimmed)))))))

(defun romacs-agent--agy-usage-bucket (bucket primary-p group-name)
  "Convert one `/usage' BUCKET hash table into a usage window, or nil."
  (let* ((id (and (hash-table-p bucket) (romacs-agent--value (gethash "id" bucket))))
         (rem (and (hash-table-p bucket) (romacs-agent--value (gethash "remaining_fraction" bucket))))
         (win (and (hash-table-p bucket) (romacs-agent--value (gethash "window" bucket))))
         (resets (and (hash-table-p bucket) (romacs-agent--agy-iso-time (gethash "reset_time" bucket)))))
    (when (and (stringp id) (numberp rem))
      (let* ((minutes (pcase win ("5h" 300) ("weekly" 10080) ("monthly" 43200)))
             (kind (pcase win ("5h" 'session) ("weekly" 'weekly) ("monthly" 'monthly) (_ 'other)))
             (base (pcase kind ('session "Session") ('weekly "Weekly") ('monthly "Monthly") (_ id)))
             (scoped (unless primary-p (romacs-agent--agy-usage-scope group-name)))
             (label (if scoped (format "%s · %s" base (cdr scoped)) base)))
        (romacs-agent-usage-window id (- 1.0 (float rem)) resets
                                   :minutes minutes :kind kind :label label :scope (car scoped))))))

(defun romacs-agent--agy-usage-report (object time)
  "Decode `agy usage --json' OBJECT into a `rate-limit' snapshot as of TIME."
  (when (and (hash-table-p object) (equal (gethash "status" object) "SUCCESS"))
    (let* ((cmd (gethash "command" object))
           (data (and (hash-table-p cmd) (gethash "data" cmd)))
           (groups (and (hash-table-p data) (gethash "groups" data))))
      (when (vectorp groups)
        (let* ((has-gemini (cl-some (lambda (g)
                                      (and (hash-table-p g) (stringp (gethash "name" g))
                                           (let ((case-fold-search t))
                                             (string-match-p "\\bgemini\\b" (gethash "name" g)))))
                                    groups))
               (windows
                (cl-loop for g across groups
                         for idx from 0
                         when (hash-table-p g)
                         for gname = (romacs-agent--value (gethash "name" g))
                         for primary-p = (if has-gemini
                                             (and (stringp gname)
                                                  (let ((case-fold-search t)) (string-match-p "\\bgemini\\b" gname)))
                                           (zerop idx))
                         for buckets = (gethash "buckets" g)
                         when (vectorp buckets)
                         append (cl-loop for b across buckets
                                         for w = (romacs-agent--agy-usage-bucket b primary-p gname)
                                         when w collect w))))
          (when windows
            (list :type 'rate-limit :snapshot t :time time :windows windows)))))))

(defun romacs-agent--agy-usage-token (home)
  "Return the newest OAuth token file under Antigravity HOME, or nil."
  (when (stringp home)
    (let ((best-path nil) (best-mtime nil))
      (dolist (rel '("antigravity-cli/antigravity-oauth-token"
                     "antigravity-acp/antigravity-oauth-token")
                   best-path)
        (let* ((path (expand-file-name rel home))
               (attrs (and (file-regular-p path) (file-attributes path)))
               (mtime (and attrs (file-attribute-modification-time attrs))))
          (when (and mtime (or (null best-mtime) (time-less-p best-mtime mtime)))
            (setq best-path path best-mtime mtime)))))))

(defun romacs-agent--agy-credentials-stamp (home)
  "The stamp of the Antigravity OAuth token file kept under HOME, or nil.
When both CLI and ACP token files exist, uses the most recently modified."
  (when-let* ((token (romacs-agent--agy-usage-token home)))
    (romacs-agent--file-stamp token)))

(defun romacs-agent--agy-non-default-home (home)
  "Expanded HOME when it differs from Antigravity's default profile, else nil."
  (let* ((driver (romacs-agent--driver-of 'agy))
         (default (expand-file-name (or (plist-get driver :config-default) "~/.gemini")))
         (expanded (and (stringp home) (expand-file-name home))))
    (when (and expanded (not (equal expanded default))) expanded)))

(defun romacs-agent--agy-usage-home (home)
  "Create a private temp HOME linking non-default HOME's OAuth token, or nil."
  (when-let* ((expanded (romacs-agent--agy-non-default-home home))
              (token (romacs-agent--agy-usage-token expanded)))
    (let* ((tmp (make-temp-file "romacs-agy-usage-" t))
           (dst (expand-file-name ".gemini/antigravity-cli/antigravity-oauth-token" tmp)))
      (make-directory (file-name-directory dst) t)
      (make-symbolic-link token dst)
      tmp)))

(defconst romacs-agent--agy-usage-desktop
  '("DISPLAY" "WAYLAND_DISPLAY" "DE" "XDG_CURRENT_DESKTOP" "DESKTOP_SESSION" "DESKTOP"
    "GNOME_DESKTOP_SESSION_ID" "KDE_FULL_SESSION" "MATE_DESKTOP_SESSION_ID" "LXQT_SESSION_CONFIG")
  "Variables by which `xdg-open' finds a display or desktop to open a page on.")

(defconst romacs-agent--agy-usage-headless
  (append '("AGY_CLI_DISABLE_AUTO_UPDATE=true" "BROWSER=false" "NO_BROWSER=1")
          romacs-agent--agy-usage-desktop)
  "Environment that keeps a background `agy usage' from opening a browser.
The bare names unset `romacs-agent--agy-usage-desktop' in the child (a
removed `DISPLAY' would come back from the session's own), so the
`xdg-open' agy opens a page with finds no display or desktop opener such
as `gio open' and falls back to `BROWSER', which fails.  `NO_BROWSER'
asks the same of other tools.")

(defun romacs-agent--agy-usage-env (home &optional usage-home)
  "Environment list for running `agy usage --json' for config dir HOME.
No display and no working browser: `romacs-agent--agy-usage-headless'.
When USAGE-HOME is non-nil, point `HOME' there and force file token storage."
  (let* ((driver (romacs-agent--driver-of 'agy))
         (scrub (append '("GEMINI_HOME" "AGY_CLI_DISABLE_AUTO_UPDATE" "BROWSER" "NO_BROWSER")
                        romacs-agent--agy-usage-desktop
                        (when usage-home '("HOME" "SSH_CONNECTION" "AGY_ACP_FORCE_FILE_STORAGE"))
                        (plist-get driver :scrub)))
         (clean (cl-remove-if (lambda (entry)
                                (cl-some (lambda (var) (string-prefix-p (concat var "=") entry)) scrub))
                              process-environment))
         (default (expand-file-name (or (plist-get driver :config-default) "~/.gemini")))
         (expanded (and home (expand-file-name home)))
         (extra (append romacs-agent--agy-usage-headless
                        (when (and expanded (not (equal expanded default)))
                          (list (format "GEMINI_HOME=%s" expanded)))
                        (when usage-home
                          (list (format "HOME=%s" usage-home)
                                "SSH_CONNECTION=127.0.0.1 0 127.0.0.1 0"
                                "AGY_ACP_FORCE_FILE_STORAGE=1")))))
    (append extra clean)))

(defun romacs-agent--agy-usage-failure (status object stderr-text)
  "Return failure reason for `agy usage --json' STATUS, OBJECT, STDERR-TEXT."
  (let ((case-fold-search t))
    (cond
     ((and (hash-table-p object) (romacs-agent--value (gethash "error" object))))
     ((and (stringp stderr-text) (string-match-p "please sign in" stderr-text))
      "not signed in")
     ((and (stringp stderr-text) (string-match-p "unexpected argument \"usage\"" stderr-text))
      "update agy to 1.5.22+ for usage")
     ((eql status 0) "no limit reported")
     (t (format "agy exited %d" status)))))

(defun romacs-agent--agy-usage-finish (process out err asked finish)
  "Read finished `agy usage --json' PROCESS from OUT/ERR at ASKED and call FINISH."
  (unless (process-live-p process)
    (let* ((status (process-exit-status process))
           (text (if (buffer-live-p out) (with-current-buffer out (string-trim (buffer-string))) ""))
           (err-text (if (buffer-live-p err) (with-current-buffer err (string-trim (buffer-string))) ""))
           (object (and (eql status 0) (not (string-empty-p text))
                        (ignore-errors (json-parse-string text :object-type 'hash-table
                                                          :null-object nil :false-object nil))))
           (report (romacs-agent--agy-usage-report object asked)))
      (funcall finish report
               (unless report (romacs-agent--agy-usage-failure status object err-text))))))

(defun romacs-agent--agy-usage (home callback)
  "Ask Antigravity account usage at HOME via `agy usage --json'.
Calls CALLBACK with a `rate-limit' snapshot report, or nil and a reason."
  (let* ((non-default (romacs-agent--agy-non-default-home home))
         (usage-home (and non-default (romacs-agent--agy-usage-home non-default))))
    (if (and non-default (null usage-home))
        (progn (funcall callback nil "not signed in") nil)
      (let* ((asked (float-time))
             (out (generate-new-buffer " *romacs-agent-agy-usage*" t))
             (err (generate-new-buffer " *romacs-agent-agy-usage-err*" t))
             (process-environment (romacs-agent--agy-usage-env home usage-home))
             (done nil) (timer nil)
             (finish (lambda (report &optional why)
                       (unless done
                         (setq done t)
                         (when timer (cancel-timer timer) (setq timer nil))
                         (when (buffer-live-p out) (kill-buffer out))
                         (when (buffer-live-p err) (kill-buffer err))
                         (when (and usage-home (file-directory-p usage-home))
                           (ignore-errors (delete-directory usage-home t)))
                         (funcall callback report why))))
             (proc (condition-case failure
                       (make-process
                        :name "romacs-agent-agy-usage" :buffer out :stderr err :connection-type 'pipe :noquery t
                        :command (list romacs-agent-agy-program "usage" "--json")
                        :sentinel (lambda (process _event)
                                    (romacs-agent--agy-usage-finish process out err asked finish)))
                     (error (funcall finish nil (error-message-string failure)) nil))))
        (when proc
          ;; A sign-in prompt reads stdin: an end there fails it at once.
          ;; A process that already exited has no stdin to end.
          (ignore-errors (process-send-eof proc))
          (setq timer (run-at-time romacs-agent--agy-usage-timeout nil
                                   (lambda ()
                                     (when (process-live-p proc) (delete-process proc))
                                     (funcall finish nil "usage check timed out")))))
        proc))))

(provide 'romacs-agent-agy-usage)
;;; romacs-agent-agy-usage.el ends here
