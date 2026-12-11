;;; romacs-mail.el --- Built-in mail client and daemon protocol -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:
;; Core options, account configuration, theme-derived faces, formatting
;; helpers, and the asynchronous JSON-RPC 2.0 client for the `romacs-mail'
;; daemon (doc/mail-protocol.org).  Every daemon call is non-blocking;
;; thread lists are paged directly from the daemon's SQLite index.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-agent-rpc)
(require 'romacs-icons)
(require 'romacs-key-hint)
(require 'romacs-mail-look)

(declare-function romacs-layer-notify "romacs-layer" (text &optional kind))
(declare-function sqlite-open "sqlite.c")
(declare-function sqlite-close "sqlite.c")

(defgroup romacs-mail nil
  "Built-in mail client for Romacs."
  :group 'mail
  :prefix "romacs-mail-")

;;; Options

(defcustom romacs-mail-program nil
  "Path to the `romacs-mail' helper binary.
When nil, look beside `invocation-directory' and then on `exec-path'."
  :type '(choice (const :tag "Auto-detect" nil) file)
  :group 'romacs-mail)

(defcustom romacs-mail-root "~/Mail"
  "Root directory holding Maildirs indexed by `romacs-mail'."
  :type 'directory
  :group 'romacs-mail)

(defcustom romacs-mail-ignore '(".notmuch" "bin" "git")
  "Directory names under `romacs-mail-root' excluded from indexing."
  :type '(repeat string)
  :group 'romacs-mail)

(defcustom romacs-mail-readonly nil
  "When non-nil, tell the daemon never to modify files under `romacs-mail-root'."
  :type 'boolean
  :group 'romacs-mail)

(defcustom romacs-mail-autostart t
  "When non-nil, connect to the `romacs-mail' daemon once idle after startup.
Only connects when `romacs-mail-accounts' is non-nil; the SQLite index is
not opened until a mail view needs it."
  :type 'boolean
  :group 'romacs-mail)

(defcustom romacs-mail-accounts nil
  "Configured mail accounts, each (NAME . PLIST).
Use `romacs-mail-account' to add or replace entries.  Sent to the daemon
on every connect as `configure'."
  :type '(repeat (cons :tag "Account"
                       (string :tag "Account name")
                       (plist :key-type symbol :value-type sexp)))
  :group 'romacs-mail)

(defcustom romacs-mail-saved-searches
  '((:name "Inbox"  :query "tag:inbox"  :key "i" :icon mail-inbox  :face romacs-icons-blue)
    (:name "Unread" :query "tag:unread" :key "u" :icon mail-unread :face romacs-icons-cyan)
    (:name "Today"  :query "date:today" :key "t" :icon mail-today  :face romacs-working-waiting)
    (:name "Sent"   :query "tag:sent"   :key "S" :icon mail-sent   :face romacs-icons-green)
    (:name "Drafts" :query "tag:draft"  :key "d" :icon mail-draft  :face font-lock-constant-face)
    (:name "All"    :query "*"          :key "a" :icon mail-all    :face romacs-mail-muted))
  "Saved searches displayed in the `romacs-mail' home view.
Each element is a plist with :name, :query, :key, optional :icon and :face."
  :type '(repeat (plist :key-type symbol :value-type sexp))
  :group 'romacs-mail)

(defcustom romacs-mail-thread-view 'tree
  "How opening a thread shows it.
`tree': a tree of its messages; press RET to open a message in a buffer.
`flat': every message in one buffer, oldest first."
  :type '(choice (const :tag "Tree" tree)
                 (const :tag "All messages in one buffer" flat))
  :group 'romacs-mail)

;;; Faces

(defface romacs-mail-muted '((t :inherit font-lock-doc-face))
  "Face for legible secondary metadata in mail views."
  :group 'romacs-mail)

(defface romacs-mail-subject '((t :inherit default))
  "Face for a read thread's subject."
  :group 'romacs-mail)

(defface romacs-mail-subject-unread '((t :inherit bold))
  "Face for an unread thread's subject."
  :group 'romacs-mail)

(defface romacs-mail-author '((t :inherit font-lock-variable-name-face))
  "Face for an unread thread's authors."
  :group 'romacs-mail)

(defface romacs-mail-author-read '((t :inherit romacs-mail-muted))
  "Face for a read thread's authors."
  :group 'romacs-mail)

(defface romacs-mail-date '((t :inherit romacs-mail-snippet))
  "Face for dates in mail views."
  :group 'romacs-mail)

(defface romacs-mail-count '((t :inherit romacs-mail-muted))
  "Face for message counts in mail views."
  :group 'romacs-mail)

(defface romacs-mail-section '((t :inherit bold))
  "Face for section headings in mail views."
  :group 'romacs-mail)

(defface romacs-mail-header-label '((t :inherit romacs-mail-muted))
  "Face for message header field names."
  :group 'romacs-mail)

(defface romacs-mail-header-value '((t :inherit default))
  "Face for message header values."
  :group 'romacs-mail)

(defface romacs-mail-header-subject '((t :inherit (bold romacs-mail-subject) :height 1.1))
  "Face for the thread subject banner: the text's foreground, never the
grey of an unselected window's header line."
  :group 'romacs-mail)

(defface romacs-mail-header-strip '((t :inherit mode-line-inactive :box nil :extend t))
  "Full-width surface strip for collapsed message headers in thread view."
  :group 'romacs-mail)

(defface romacs-mail-header-strip-open '((t :inherit hl-line :box nil :extend t))
  "Full-width surface strip for expanded message headers in thread view."
  :group 'romacs-mail)

(defface romacs-mail-attachment '((t :inherit romacs-icons-blue :underline t))
  "Face for clickable attachment lines."
  :group 'romacs-mail)

(defface romacs-mail-flag-mark '((t :inherit warning))
  "Face for the flagged indicator icon."
  :group 'romacs-mail)

(defface romacs-mail-replied-mark '((t :inherit romacs-mail-muted))
  "Face for the replied indicator icon."
  :group 'romacs-mail)

(defface romacs-mail-spam-mark '((t :inherit error))
  "Face for the spam indicator icon."
  :group 'romacs-mail)

(defface romacs-mail-attach-mark '((t :inherit romacs-mail-muted))
  "Face for the attachment indicator icon."
  :group 'romacs-mail)

(defface romacs-mail-tag
  '((t :inherit romacs-layer-glass :box (:line-width (-1 . -1) :style flat-button)))
  "Base face for mail tag chips."
  :group 'romacs-mail)

(defface romacs-mail-tag-inbox '((t :inherit (romacs-icons-blue romacs-mail-tag)))
  "Tag chip face for `inbox'."
  :group 'romacs-mail)

(defface romacs-mail-tag-unread '((t :inherit (romacs-icons-blue romacs-mail-tag) :weight bold))
  "Tag chip face for `unread'."
  :group 'romacs-mail)

(defface romacs-mail-tag-flagged '((t :inherit (warning romacs-mail-tag)))
  "Tag chip face for `flagged'."
  :group 'romacs-mail)

(defface romacs-mail-tag-spam '((t :inherit (error romacs-mail-tag)))
  "Tag chip face for `spam'."
  :group 'romacs-mail)

(defface romacs-mail-tag-deleted '((t :inherit (error romacs-mail-tag) :strike-through t))
  "Tag chip face for `deleted'."
  :group 'romacs-mail)

(defface romacs-mail-tag-sent '((t :inherit (success romacs-mail-tag)))
  "Tag chip face for `sent'."
  :group 'romacs-mail)

(defface romacs-mail-tag-draft '((t :inherit (romacs-working-waiting romacs-mail-tag)))
  "Tag chip face for `draft'."
  :group 'romacs-mail)

(defface romacs-mail-tag-replied '((t :inherit (romacs-mail-muted romacs-mail-tag)))
  "Tag chip face for `replied'."
  :group 'romacs-mail)

(defface romacs-mail-tag-attachment '((t :inherit (font-lock-constant-face romacs-mail-tag)))
  "Tag chip face for `attachment'."
  :group 'romacs-mail)

(defface romacs-mail-tag-0 '((t :inherit (romacs-icons-blue romacs-mail-tag)))
  "Theme-derived palette chip face 0."
  :group 'romacs-mail)

(defface romacs-mail-tag-1 '((t :inherit (romacs-icons-cyan romacs-mail-tag)))
  "Theme-derived palette chip face 1."
  :group 'romacs-mail)

(defface romacs-mail-tag-2 '((t :inherit (romacs-icons-green romacs-mail-tag)))
  "Theme-derived palette chip face 2."
  :group 'romacs-mail)

(defface romacs-mail-tag-3 '((t :inherit (font-lock-constant-face romacs-mail-tag)))
  "Theme-derived palette chip face 3."
  :group 'romacs-mail)

(defface romacs-mail-tag-4 '((t :inherit (font-lock-type-face romacs-mail-tag)))
  "Theme-derived palette chip face 4."
  :group 'romacs-mail)

(defface romacs-mail-tag-5 '((t :inherit (romacs-working-waiting romacs-mail-tag)))
  "Theme-derived palette chip face 5."
  :group 'romacs-mail)

(defface romacs-mail-avatar
  '((t :inherit romacs-layer-glass :weight bold :box (:line-width (-1 . -1) :style flat-button)))
  "Base face for softened sender initial pills."
  :group 'romacs-mail)

(defconst romacs-mail--tag-faces
  '(("inbox" . romacs-mail-tag-inbox)
    ("unread" . romacs-mail-tag-unread)
    ("flagged" . romacs-mail-tag-flagged)
    ("spam" . romacs-mail-tag-spam)
    ("deleted" . romacs-mail-tag-deleted)
    ("sent" . romacs-mail-tag-sent)
    ("draft" . romacs-mail-tag-draft)
    ("replied" . romacs-mail-tag-replied)
    ("attachment" . romacs-mail-tag-attachment))
  "Built-in tag names mapped to semantic faces.")

(defconst romacs-mail--palette-faces
  [romacs-mail-tag-0 romacs-mail-tag-1 romacs-mail-tag-2
   romacs-mail-tag-3 romacs-mail-tag-4 romacs-mail-tag-5]
  "Theme-derived faces cycled for custom tags.")


;;; Account configuration (pure expansion)

(defun romacs-mail--provider-defaults (provider)
  "Return default plist keys for PROVIDER symbol, or nil."
  (pcase provider
    ('gmail '(:imap "imap.gmail.com:993"
              :smtp "smtp.gmail.com:465"
              :sent "[Gmail]/Sent Mail"))
    (_ nil)))

(defun romacs-mail--plist-get-or (plist key defaults &optional fallback)
  "Return KEY from PLIST if present, else from DEFAULTS, else FALLBACK."
  (cond ((plist-member plist key) (plist-get plist key))
        ((plist-member defaults key) (plist-get defaults key))
        (t fallback)))

(defun romacs-mail--parse-host-port (spec default-port)
  "Split SPEC (`\"host[:port]\"') into (HOST . PORT) using DEFAULT-PORT."
  (if (string-match "\\`\\(.+\\):\\([0-9]+\\)\\'" spec)
      (cons (match-string 1 spec) (string-to-number (match-string 2 spec)))
    (cons spec default-port)))

(defun romacs-mail--default-tls (port)
  "Return default TLS mode string for PORT."
  (if (memq port '(465 993)) "tls" "starttls"))

(defun romacs-mail--mode-string (mode)
  "Normalize sync MODE symbol or string to a JSON wire value."
  (cond ((null mode) :null)
        ((symbolp mode) (symbol-name mode))
        (t mode)))

(defun romacs-mail--expand-folders (folders)
  "Expand FOLDERS into a JSON array of [PATTERN MODE] pairs."
  (let ((items (cond ((null folders) '("*"))
                     ((stringp folders) (list folders))
                     (t folders))))
    (vconcat
     (mapcar (lambda (item)
               (if (consp item)
                   (vector (car item) (romacs-mail--mode-string (cdr item)))
                 (vector item :null)))
             items))))

(defun romacs-mail--normalize-maildir (name maildir root)
  "Return MAILDIR for account NAME relative to ROOT when under ROOT."
  (cond
   ((null maildir) name)
   ((file-name-absolute-p maildir)
    (let ((abs-dir (directory-file-name (expand-file-name maildir)))
          (abs-root (file-name-as-directory (expand-file-name root))))
      (if (string-prefix-p abs-root (file-name-as-directory abs-dir))
          (directory-file-name (file-relative-name abs-dir abs-root))
        abs-dir)))
   (t (directory-file-name maildir))))

(defun romacs-mail--expand-smtp (spec address user pass tls)
  "Expand SMTP endpoint SPEC into a JSON object or `:null'."
  (if (null spec)
      :null
    (pcase-let* ((`(,host . ,port) (romacs-mail--parse-host-port spec 587))
                 (tls-mode (or (and tls (romacs-mail--mode-string tls))
                               (romacs-mail--default-tls port))))
      (romacs-agent-rpc-object
       "host" host "port" port "tls" tls-mode
       "user" (or user address "")
       "pass" (or pass :null)))))

(defun romacs-mail--expand-imap (spec address user pass tls sync folders idle)
  "Expand IMAP endpoint SPEC into a JSON object or `:null'."
  (if (null spec)
      :null
    (pcase-let* ((`(,host . ,port) (romacs-mail--parse-host-port spec 993))
                 (tls-mode (or (and tls (romacs-mail--mode-string tls))
                               (romacs-mail--default-tls port))))
      (romacs-agent-rpc-object
       "host" host "port" port "tls" tls-mode
       "user" (or user address "")
       "pass" (or pass :null)
       "sync" (romacs-mail--mode-string (or sync 'two-way))
       "folders" (romacs-mail--expand-folders folders)
       "idle" (or idle :null)))))

(defun romacs-mail--expand-account (entry root)
  "Expand account ENTRY (NAME . PLIST) against ROOT into wire JSON."
  (let* ((name (car entry))
         (plist (cdr entry))
         (defs (romacs-mail--provider-defaults (plist-get plist :provider)))
         (address (or (plist-get plist :address) ""))
         (display (or (plist-get plist :name) ""))
         (maildir (romacs-mail--normalize-maildir name (plist-get plist :maildir) root))
         (pass (plist-get plist :pass))
         (imap-spec (romacs-mail--plist-get-or plist :imap defs))
         (smtp-spec (romacs-mail--plist-get-or plist :smtp defs))
         (sent (romacs-mail--plist-get-or plist :sent defs "Sent"))
         (idle (romacs-mail--plist-get-or plist :idle defs "INBOX")))
    (romacs-agent-rpc-object
     "name" name "address" address "display" display "maildir" maildir
     "smtp" (romacs-mail--expand-smtp smtp-spec address
                                      (plist-get plist :smtp-user)
                                      (or (plist-get plist :smtp-pass) pass)
                                      (plist-get plist :smtp-tls))
     "imap" (romacs-mail--expand-imap imap-spec address
                                      (plist-get plist :imap-user)
                                      (or (plist-get plist :imap-pass) pass)
                                      (plist-get plist :imap-tls)
                                      (plist-get plist :sync)
                                      (plist-get plist :folders)
                                      idle)
     "sent" sent)))

(defun romacs-mail--configure-params ()
  "Build the `configure' RPC parameter table from current options."
  (romacs-agent-rpc-object
   "root" romacs-mail-root
   "ignore" (vconcat romacs-mail-ignore)
   "readonly" (if romacs-mail-readonly t :false)
   "accounts" (vconcat (mapcar (lambda (entry)
                                 (romacs-mail--expand-account entry romacs-mail-root))
                               romacs-mail-accounts))))

(defvar romacs-mail--conn nil
  "Active `romacs-mail--conn' instance, or nil.")

(defvar romacs-mail--autostart-timer nil
  "Idle timer scheduled to connect to the `romacs-mail' daemon after startup.")

;;;###autoload
(defun romacs-mail-account (name &rest plist)
  "Register or replace mail account NAME in `romacs-mail-accounts' with PLIST.
PLIST accepts :address, :name (display name), :imap \"host[:port]\",
:smtp \"host[:port]\", :maildir, :sync (two-way, pull or pull-push),
:folders, :sent, :pass, :idle and :provider (gmail)."
  (let ((entry (cons name plist)))
    (setq romacs-mail-accounts
          (if (assoc name romacs-mail-accounts)
              (mapcar (lambda (old) (if (equal (car old) name) entry old))
                      romacs-mail-accounts)
            (append romacs-mail-accounts (list entry)))))
  (cond
   ((romacs-mail-connected-p)
    (romacs-mail--dispatch-request
     romacs-mail--conn "configure" (romacs-mail--configure-params) nil))
   (after-init-time
    (romacs-mail--schedule-autostart)))
  romacs-mail-accounts)

(defun romacs-mail-account-from (entry)
  "Format the RFC 5322 From string for account ENTRY."
  (let ((address (plist-get (cdr entry) :address))
        (display (plist-get (cdr entry) :name)))
    (if (and display (not (string-empty-p display)))
        (format "%s <%s>" display address)
      (or address ""))))

;;; Formatting helpers (pure)

(defun romacs-mail-tag-face (tag)
  "Return the theme-derived face symbol for TAG."
  (or (cdr (assoc tag romacs-mail--tag-faces))
      (aref romacs-mail--palette-faces
            (mod (sxhash-equal tag) (length romacs-mail--palette-faces)))))

(defconst romacs-mail-tag-chip-cols 18
  "Widest a tag chip is: a longer tag's name ends in `…'.")

(defun romacs-mail-format-tag (tag &optional cols)
  "Format TAG as a coloured chip string, at most COLS wide (by default
`romacs-mail-tag-chip-cols'; t for its whole name)."
  (let* ((cols (or cols romacs-mail-tag-chip-cols))
         (name (if (eq cols t) tag (romacs-mail-truncate-width tag (- cols 2)))))
    (propertize (concat " " name " ") 'face (romacs-mail-tag-face tag)
                'help-echo (and (not (equal name tag)) tag))))

(defun romacs-mail-format-tags (tags)
  "Format TAGS (a list or vector of strings) as space-separated chips."
  (mapconcat #'romacs-mail-format-tag (append tags nil) " "))

(defun romacs-mail-visible-tags (tags hidden)
  "Return deduplicated sorted TAGS excluding any string in HIDDEN."
  (let ((kept nil))
    (dolist (tag (append tags nil))
      (when (and (stringp tag) (not (string-empty-p tag))
                 (not (member tag hidden)) (not (member tag kept)))
        (push tag kept)))
    (sort kept #'string<)))

(defconst romacs-mail--chip-least 5
  "Fewest columns a cut chip takes: a space, two letters, `…', a space.")

(defun romacs-mail-format-tags-bounded (tags hidden max-cols)
  "Format visible TAGS (excluding HIDDEN), sorted, within MAX-COLS columns.
Chips keep their order at every width: whole ones while they fit, then
the next takes the room left, cut with `…', and a `+N' chip counts any
more.  A whole chip gives way when what follows it could not show."
  (let* ((tags (romacs-mail-visible-tags tags hidden))
         (chips (mapcar #'romacs-mail-format-tag tags))
         (whole 0) (used 0) (line nil))
    (while (and (< whole (length chips))
                (<= (+ used (if (> whole 0) 1 0) (string-width (nth whole chips))) max-cols))
      (setq used (+ used (if (> whole 0) 1 0) (string-width (nth whole chips)))
            whole (1+ whole)))
    (while (not (setq line (romacs-mail--chips-ending chips tags whole max-cols)))
      (setq whole (1- whole)))
    line))

(defun romacs-mail--chips-ending (chips tags whole max-cols)
  "The first WHOLE of CHIPS, then the next of TAGS cut to the room left and
a `+N' for the rest, in MAX-COLS; nil when what follows the whole chips
cannot show, unless there are none."
  (let* ((more (lambda (n) (propertize (format " +%d " n) 'face 'romacs-mail-tag)))
         (line (mapconcat #'identity (take whole chips) " "))
         (rest (nthcdr whole tags))
         (sep (if (> whole 0) 1 0))
         (reserve (if (cdr rest) (1+ (string-width (funcall more (length (cdr rest))))) 0))
         (room (- max-cols (string-width line) sep reserve)))
    (when (and rest (>= room romacs-mail--chip-least))
      (setq line (concat line (make-string sep ?\s)
                         (romacs-mail-format-tag (car rest) (min room romacs-mail-tag-chip-cols)))
            sep 1 rest (cdr rest)))
    (if (null rest)
        line
      (let ((tail (funcall more (length rest))))
        (cond ((<= (+ (string-width line) (if (string-empty-p line) 0 1) (string-width tail)) max-cols)
               (concat line (if (string-empty-p line) "" " ") tail))
              ((= whole 0) (if (string-empty-p line) "" line)))))))

(defun romacs-mail-truncate-width (text max-cols)
  "Truncate TEXT to at most MAX-COLS display columns using `…'.
Trims trailing comma, hyphen, or whitespace before `…'."
  (let ((s (or text "")))
    (cond
     ((<= (string-width s) max-cols) s)
     ((< max-cols 1) "")
     (t (let ((cut (string-trim-right (truncate-string-to-width s (1- max-cols)) "[,;: \t-]+")))
          (concat (if (string-empty-p cut) (truncate-string-to-width s (1- max-cols)) cut) "…"))))))

(defun romacs-mail-relative-ago (unix-seconds &optional now)
  "Format elapsed time since UNIX-SECONDS relative to NOW as e.g. `2m' or `1h'."
  (if (not (numberp unix-seconds))
      "idle"
    (let ((diff (max 0 (truncate (- (or now (float-time)) unix-seconds)))))
      (cond ((< diff 60) "now")
            ((< diff 3600) (format "%dm" (/ diff 60)))
            ((< diff 86400) (format "%dh" (/ diff 3600)))
            (t (format "%dd" (/ diff 86400)))))))

(defvar romacs-mail--date-cache nil
  "Cached date boundaries `(MINUTE . CTX)' for fast per-row formatting.")

(defun romacs-mail-date-context (&optional now)
  "Compute Unix-second day and year boundaries around NOW.
Returns a plist (:today :tomorrow :yesterday :year-start :year-end)."
  (let* ((now-sec (or now (float-time)))
         (d (decode-time (seconds-to-time now-sec)))
         (day (decoded-time-day d))
         (mon (decoded-time-month d))
         (yr (decoded-time-year d))
         (today (float-time (encode-time 0 0 0 day mon yr)))
         (tomorrow (float-time (encode-time 0 0 0 (1+ day) mon yr)))
         (yesterday (float-time (encode-time 0 0 0 (1- day) mon yr)))
         (year-start (float-time (encode-time 0 0 0 1 1 yr)))
         (year-end (float-time (encode-time 0 0 0 1 1 (1+ yr)))))
    (list :today today :tomorrow tomorrow :yesterday yesterday
          :year-start year-start :year-end year-end)))

(defun romacs-mail--current-date-context ()
  "Return a minute-cached `romacs-mail-date-context' for the current time."
  (let* ((now (float-time))
         (minute (truncate (/ now 60))))
    (if (and romacs-mail--date-cache (eql (car romacs-mail--date-cache) minute))
        (cdr romacs-mail--date-cache)
      (let ((ctx (romacs-mail-date-context now)))
        (setq romacs-mail--date-cache (cons minute ctx))
        ctx))))

(defun romacs-mail-relative-date (unix-seconds &optional ctx-or-now)
  "Format UNIX-SECONDS relative to CTX-OR-NOW.
CTX-OR-NOW may be a plist from `romacs-mail-date-context', Unix seconds,
or nil for a minute-cached current context."
  (if (not (numberp unix-seconds))
      ""
    (let* ((ctx (cond ((consp ctx-or-now) ctx-or-now)
                      ((numberp ctx-or-now) (romacs-mail-date-context ctx-or-now))
                      (t (romacs-mail--current-date-context))))
           (today (plist-get ctx :today))
           (tomorrow (plist-get ctx :tomorrow))
           (yesterday (plist-get ctx :yesterday)))
      (cond
       ((and (>= unix-seconds today) (< unix-seconds tomorrow))
        (format-time-string "%H:%M" (seconds-to-time unix-seconds)))
       ((and (>= unix-seconds yesterday) (< unix-seconds today))
        "Yesterday")
       ((and (>= unix-seconds (plist-get ctx :year-start))
             (< unix-seconds (plist-get ctx :year-end)))
        (format-time-string "%b %d" (seconds-to-time unix-seconds)))
       (t (format-time-string "%Y-%m-%d" (seconds-to-time unix-seconds)))))))

(defun romacs-mail-sender-chip (from &optional face)
  "Return a single-initial badge for sender FROM, in their colour or FACE."
  (let* ((clean (string-trim (replace-regexp-in-string "[\"'<>]" "" (or from ""))))
         (letter (if (string-empty-p clean) "?" (upcase (substring clean 0 1)))))
    (propertize (concat " " letter " ")
                'face (list (or face (romacs-mail-author-face from)) 'romacs-mail-avatar))))

(defun romacs-mail-icon (role &optional face)
  "Return the icon string for ROLE in FACE, or empty string."
  (or (romacs-icon role face) ""))

(defun romacs-mail--notify (text &optional kind icon-role icon-face)
  "Log TEXT in *Messages* and show a toast of KIND when layers are loaded.
When ICON-ROLE is non-nil (and KIND is not `error', which already renders
an error icon), prefix TEXT with that icon in ICON-FACE."
  (let* ((glyph (and icon-role (not (eq kind 'error))
                     (romacs-mail-icon icon-role icon-face)))
         (shown (if (and (stringp glyph) (not (string-empty-p glyph)))
                    (concat glyph " " text)
                  text))
         (inhibit-message (fboundp 'romacs-layer-notify)))
    (message "%s" shown)
    (when (fboundp 'romacs-layer-notify)
      (romacs-layer-notify shown kind))))

;;; Shared tagging helper

(defun romacs-mail-tag-thread (thread-id add remove)
  "Apply ADD and REMOVE tag lists to THREAD-ID via the daemon."
  (romacs-mail-tag-query (format "thread:%d" thread-id) add remove))

(defun romacs-mail-tag-message (message-id add remove)
  "Apply ADD and REMOVE tag lists to the message whose Message-ID is MESSAGE-ID."
  (romacs-mail-tag-query (format "id:\"%s\"" message-id) add remove))

(defun romacs-mail-tag-query (query add remove &optional shown)
  "Apply ADD and REMOVE tag lists to the messages QUERY matches.
SHOWN leaves out what a search does not show: spam, deleted and muted
mail QUERY does not name."
  (romacs-mail-request
   "tag" (romacs-agent-rpc-object
          "query" query
          "shown" (if shown t :false) "utc_offset" (or (car (current-time-zone)) 0)
          "add" (vconcat add)
          "remove" (vconcat remove))
   (lambda (_res err)
     (when err
       (romacs-mail--notify
        (format "Tag failed: %s" (or (gethash "message" err) "error"))
        'error)))))

;;; Daemon connection and RPC

(defvar romacs-mail-status-functions nil
  "Functions called with `status' event params (a hash table).")

(defvar romacs-mail-changed-functions nil
  "Functions called with `changed' event params (a hash table).")

(defvar romacs-mail-snippets-functions nil
  "Functions called with `snippets' event params (a hash table): a
thread's snippets by message id, read after its `tree' reply.")

(defvar romacs-mail-reconnect-functions nil
  "Functions called with no arguments after reconnecting to the daemon.")

(defvar romacs-mail--status nil
  "Most recent `status' event params received from the daemon.")

(cl-defstruct (romacs-mail--conn (:constructor romacs-mail--conn-make) (:copier nil))
  "State of the single connection to the `romacs-mail' daemon."
  rpc ready hello index-path db
  (next 0)
  (pending (make-hash-table :test #'eql))
  queued retry-timer (retry-left 0) spawned)

(defvar romacs-mail--reconnect-timer nil
  "Timer scheduling async daemon reconnect/respawn after an unexpected drop.")

(defvar romacs-mail--reconnect-delay 0.25
  "Current backoff seconds before attempting reconnect after daemon drop.")

(defvar romacs-mail--was-connected nil
  "Non-nil once a connection completed `hello' before a drop.")

(defconst romacs-mail--retry-interval 0.05
  "Seconds between async socket reconnect attempts after starting the daemon.")

(defconst romacs-mail--retry-max 200
  "Maximum async reconnect attempts (~10 s) before failing queued requests.")

(defun romacs-mail-socket-path ()
  "Return the Unix socket path of the `romacs-mail' daemon."
  (let ((runtime (or (getenv "XDG_RUNTIME_DIR") temporary-file-directory)))
    (expand-file-name "romacs/services/mail.sock" runtime)))

(defun romacs-mail-outbox-dir ()
  "Return the spool directory for outgoing messages."
  (let ((runtime (or (getenv "XDG_RUNTIME_DIR") temporary-file-directory)))
    (expand-file-name "romacs/mail/outbox" runtime)))

(defun romacs-mail--program ()
  "Locate the `romacs-mail' executable, or nil when not found."
  (or romacs-mail-program
      (let ((beside (and invocation-directory
                         (expand-file-name "romacs-mail" invocation-directory))))
        (and beside (file-executable-p beside) beside))
      (executable-find "romacs-mail")))

(defun romacs-mail-connected-p ()
  "Return non-nil when connected to the daemon and `hello' was received."
  (and romacs-mail--conn
       (romacs-mail--conn-ready romacs-mail--conn)
       (romacs-mail--conn-rpc romacs-mail--conn)
       (romacs-agent-rpc-live-p (romacs-mail--conn-rpc romacs-mail--conn))))

(defun romacs-mail-syncing-p ()
  "Return non-nil when any account is syncing or indexing is active."
  (when (hash-table-p romacs-mail--status)
    (let ((accounts (gethash "accounts" romacs-mail--status))
          (index (gethash "index" romacs-mail--status)))
      (or (and (hash-table-p index) (hash-table-p (gethash "indexing" index)))
          (and (vectorp accounts)
               (cl-some (lambda (acc) (equal (gethash "state" acc) "syncing"))
                        (append accounts nil)))))))

(defun romacs-mail-index-db ()
  "Return the read-only SQLite handle for the daemon's index, or nil."
  (when-let* ((conn romacs-mail--conn)
              (path (romacs-mail--conn-index-path conn)))
    (or (romacs-mail--conn-db conn)
        (when (file-readable-p path)
          (setf (romacs-mail--conn-db conn) (sqlite-open path t))))))

(defun romacs-mail--error (kind message)
  "Construct a synthetic JSON-RPC error hash table with KIND and MESSAGE."
  (romacs-agent-rpc-object
   "code" -32603 "message" message
   "data" (romacs-agent-rpc-object "kind" kind)))

(defun romacs-mail--fail-callbacks (callbacks err)
  "Invoke every callback in CALLBACKS with nil and ERR."
  (dolist (cb callbacks)
    (when (functionp cb)
      (ignore-errors (funcall cb nil err)))))

(defun romacs-mail--open-search-buffers-p ()
  "Return non-nil when any live `romacs-mail-search-mode' buffer exists."
  (cl-some (lambda (buf)
             (and (buffer-live-p buf)
                  (with-current-buffer buf
                    (derived-mode-p 'romacs-mail-search-mode))))
           (buffer-list)))

(defun romacs-mail--teardown (conn close-db)
  "Tear down CONN, failing pending requests and closing SQLite if CLOSE-DB."
  (when-let* ((timer (romacs-mail--conn-retry-timer conn)))
    (cancel-timer timer)
    (setf (romacs-mail--conn-retry-timer conn) nil))
  (when-let* ((db (romacs-mail--conn-db conn)))
    (setf (romacs-mail--conn-db conn) nil)
    (when (and close-db (not (romacs-mail--open-search-buffers-p)))
      (ignore-errors (sqlite-close db))))
  (let ((queued (mapcar #'caddr (nreverse (romacs-mail--conn-queued conn))))
        (pending (hash-table-values (romacs-mail--conn-pending conn))))
    (setf (romacs-mail--conn-queued conn) nil)
    (clrhash (romacs-mail--conn-pending conn))
    (when-let* ((rpc (romacs-mail--conn-rpc conn)))
      (romacs-agent-rpc-close rpc))
    (romacs-mail--fail-callbacks
     (append pending queued)
     (romacs-mail--error "disconnected" "Mail daemon disconnected"))))

(defun romacs-mail-disconnect ()
  "Close the daemon connection explicitly without scheduling auto-reconnect."
  (when romacs-mail--autostart-timer
    (cancel-timer romacs-mail--autostart-timer)
    (setq romacs-mail--autostart-timer nil))
  (when romacs-mail--reconnect-timer
    (cancel-timer romacs-mail--reconnect-timer)
    (setq romacs-mail--reconnect-timer nil))
  (setq romacs-mail--was-connected nil
        romacs-mail--reconnect-delay 0.25)
  (when-let* ((conn romacs-mail--conn))
    (setq romacs-mail--conn nil)
    (romacs-mail--teardown conn t)))

(defun romacs-mail--schedule-reconnect ()
  "Schedule an async reconnect/respawn with exponential backoff."
  (unless romacs-mail--reconnect-timer
    (let ((delay romacs-mail--reconnect-delay))
      (setq romacs-mail--reconnect-delay (min 5.0 (* 2.0 delay))
            romacs-mail--reconnect-timer
            (run-at-time delay nil #'romacs-mail--do-reconnect)))))

(defun romacs-mail--do-reconnect ()
  "Reconnect timer callback: clear timer and connect/respawn daemon."
  (setq romacs-mail--reconnect-timer nil)
  (unless (romacs-mail-connected-p)
    (romacs-mail-connect)))

(defun romacs-mail--spawn-daemon ()
  "Start `romacs-mail serve' detached without blocking the main loop."
  (when-let* ((program (romacs-mail--program)))
    (let ((cmd (if (executable-find "setsid")
                   (list "setsid" "--fork" program "serve")
                 (list program "serve"))))
      (ignore-errors
        (make-process :name "romacs-mail-serve" :command cmd
                      :connection-type 'pipe :noquery t
                      :buffer nil :sentinel #'ignore))
      t)))

(defun romacs-mail--try-socket (conn)
  "Attempt a non-blocking local socket connection for CONN; non-nil on success."
  (let ((socket (romacs-mail-socket-path)))
    (condition-case nil
        (let ((proc (make-network-process
                     :name "romacs-mail" :family 'local :service socket
                     :noquery t :coding 'no-conversion
                     :filter #'romacs-mail--filter
                     :sentinel #'romacs-mail--sentinel)))
          (process-put proc 'romacs-mail-conn conn)
          (setf (romacs-mail--conn-rpc conn) (romacs-agent-rpc-make proc conn))
          t)
      (error nil))))

(defun romacs-mail--retry-connect ()
  "Timer callback retrying socket connection after spawning the daemon."
  (when-let* ((conn romacs-mail--conn))
    (setf (romacs-mail--conn-retry-timer conn) nil)
    (cond
     ((romacs-mail--try-socket conn) nil)
     ((> (romacs-mail--conn-retry-left conn) 0)
      (cl-decf (romacs-mail--conn-retry-left conn))
      (setf (romacs-mail--conn-retry-timer conn)
            (run-at-time romacs-mail--retry-interval nil #'romacs-mail--retry-connect)))
     (t
      (let ((queued (mapcar #'caddr (nreverse (romacs-mail--conn-queued conn)))))
        (setf (romacs-mail--conn-queued conn) nil)
        (setq romacs-mail--conn nil)
        (romacs-mail--notify "Mail daemon did not answer" 'error)
        (romacs-mail--fail-callbacks
         queued (romacs-mail--error "unavailable" "Mail daemon did not answer"))
        (when romacs-mail--was-connected
          (romacs-mail--schedule-reconnect)))))))

(defun romacs-mail-connect ()
  "Ensure a non-blocking connection to the `romacs-mail' daemon is active."
  (if (and romacs-mail--conn
           (or (and (romacs-mail--conn-rpc romacs-mail--conn)
                    (romacs-agent-rpc-live-p (romacs-mail--conn-rpc romacs-mail--conn)))
               (romacs-mail--conn-retry-timer romacs-mail--conn)))
      romacs-mail--conn
    (let ((conn (romacs-mail--conn-make)))
      (setq romacs-mail--conn conn)
      (unless (romacs-mail--try-socket conn)
        (unless (romacs-mail--conn-spawned conn)
          (setf (romacs-mail--conn-spawned conn) t)
          (romacs-mail--spawn-daemon))
        (setf (romacs-mail--conn-retry-left conn) romacs-mail--retry-max
              (romacs-mail--conn-retry-timer conn)
              (run-at-time romacs-mail--retry-interval nil #'romacs-mail--retry-connect)))
      conn)))

(defun romacs-mail--dispatch-request (conn method params callback)
  "Write JSON-RPC request METHOD with PARAMS on CONN and record CALLBACK."
  (let ((id (cl-incf (romacs-mail--conn-next conn))))
    (when callback
      (puthash id callback (romacs-mail--conn-pending conn)))
    (romacs-agent-rpc-send
     (romacs-mail--conn-rpc conn)
     (romacs-agent-rpc-request id method (or params (romacs-agent-rpc-object))))
    id))

(defun romacs-mail-request (method params &optional callback)
  "Send async RPC METHOD with PARAMS; call CALLBACK with (RESULT ERROR).
Connects and queues the request if the handshake has not finished yet."
  (let ((conn (romacs-mail-connect)))
    (if (romacs-mail-connected-p)
        (romacs-mail--dispatch-request conn method params callback)
      (push (list method params callback) (romacs-mail--conn-queued conn))
      nil)))

(defun romacs-mail--handle-hello (conn msg)
  "Process daemon welcome MSG on CONN, send `configure', and flush queued calls."
  (let ((index (gethash "index" msg))
        (reconnected romacs-mail--was-connected))
    (setf (romacs-mail--conn-hello conn) msg
          (romacs-mail--conn-index-path conn) (and (stringp index) index)
          (romacs-mail--conn-ready conn) t)
    (setq romacs-mail--was-connected t
          romacs-mail--reconnect-delay 0.25)
    (romacs-mail--dispatch-request conn "configure" (romacs-mail--configure-params) nil)
    (let ((queued (nreverse (romacs-mail--conn-queued conn))))
      (setf (romacs-mail--conn-queued conn) nil)
      (dolist (req queued)
        (romacs-mail--dispatch-request conn (nth 0 req) (nth 1 req) (nth 2 req))))
    (when reconnected
      (run-hooks 'romacs-mail-reconnect-functions))))

(defun romacs-mail--notify-arrived (params)
  "Show a notification toast with mail icon for `arrived' event PARAMS."
  (let ((count (gethash "count" params))
        (folder (or (gethash "folder" params) "Inbox")))
    (when (and (integerp count) (> count 0))
      (romacs-mail--notify (format "%d new in %s" count folder)
                           nil 'mail-inbox 'romacs-working-running))))

(defun romacs-mail--handle-event (method params)
  "Dispatch daemon notification METHOD with PARAMS."
  (pcase method
    ("status"
     (setq romacs-mail--status params)
     (run-hook-with-args 'romacs-mail-status-functions params))
    ("changed"
     (run-hook-with-args 'romacs-mail-changed-functions params))
    ("snippets"
     (run-hook-with-args 'romacs-mail-snippets-functions params))
    ("arrived"
     (romacs-mail--notify-arrived params))))

(defun romacs-mail--receive (conn msg)
  "Route parsed JSON hash table MSG received on CONN."
  (let ((id (gethash "id" msg))
        (method (gethash "method" msg)))
    (cond
     ((gethash "hello" msg)
      (romacs-mail--handle-hello conn msg))
     ((integerp id)
      (when-let* ((cb (gethash id (romacs-mail--conn-pending conn))))
        (remhash id (romacs-mail--conn-pending conn))
        (funcall cb (gethash "result" msg) (gethash "error" msg))))
     ((stringp method)
      (romacs-mail--handle-event method (or (gethash "params" msg) (romacs-agent-rpc-object)))))))

(defun romacs-mail--drop (conn)
  "Handle an unexpected drop on CONN: keep open SQLite handles and reconnect."
  (when (eq conn romacs-mail--conn)
    (setq romacs-mail--conn nil)
    (romacs-mail--teardown conn nil)
    (romacs-mail--schedule-reconnect)))

(defun romacs-mail--filter (process chunk)
  "Process filter for the `romacs-mail' socket PROCESS receiving CHUNK."
  (when-let* ((conn (process-get process 'romacs-mail-conn)))
    (let ((lines (romacs-agent-rpc-lines (romacs-mail--conn-rpc conn) chunk)))
      (if (eq lines 'over)
          (romacs-mail--drop conn)
        (dolist (line lines)
          (when-let* ((msg (romacs-agent-rpc-parse line)))
            (romacs-mail--receive conn msg)))))))

(defun romacs-mail--sentinel (process _event)
  "Process sentinel for the `romacs-mail' socket PROCESS."
  (unless (process-live-p process)
    (when-let* ((conn (process-get process 'romacs-mail-conn)))
      (romacs-mail--drop conn))))

(defun romacs-mail--autostart-run ()
  "Connect to the `romacs-mail' daemon when autostart still applies."
  (setq romacs-mail--autostart-timer nil)
  (when (and romacs-mail-autostart romacs-mail-accounts (not noninteractive)
             (not (romacs-mail-connected-p)))
    (romacs-mail-connect)))

;;;###autoload
(defun romacs-mail--schedule-autostart ()
  "Schedule an async daemon connect after Emacs has been idle for 2 seconds."
  (when (and romacs-mail-autostart romacs-mail-accounts (not noninteractive)
             (not (romacs-mail-connected-p))
             (not romacs-mail--autostart-timer))
    (setq romacs-mail--autostart-timer
          (run-with-idle-timer 2 nil #'romacs-mail--autostart-run))))

(add-hook 'emacs-startup-hook #'romacs-mail--schedule-autostart)
;;;###autoload (add-hook 'emacs-startup-hook (lambda () (when (and (bound-and-true-p romacs-mail-accounts) (or (not (boundp 'romacs-mail-autostart)) romacs-mail-autostart) (not noninteractive)) (romacs-mail--schedule-autostart))))

(romacs-mail--derive-faces)             ; now the chip and quote faces exist

(provide 'romacs-mail)
;;; romacs-mail.el ends here
