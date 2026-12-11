;;; romacs-agent-mail-compose.el --- Compose, draft, and send helpers for agent mail -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Compose, reply, reply-all, forward, draft inspection, and non-interactive
;; MIME/MML spool encoding for `romacs-agent-mail', reusing `romacs-mail-send'.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-mcp)
(require 'romacs-agent-mail-query)

(declare-function romacs-mail-account-from "romacs-mail" (entry))
(declare-function romacs-mail-compose "romacs-mail-send" (&optional to subject other-headers continue switch-function yank-action send-actions return-action))
(declare-function romacs-mail-reply "romacs-mail-send" (msg &optional all))
(declare-function romacs-mail-forward "romacs-mail-send" (msg))
(declare-function romacs-mail-send-extract-from "romacs-mail-send" (buf))
(declare-function romacs-mail-send-spool-buffer "romacs-mail-send" (buf))
(declare-function romacs-mail-send-context "romacs-mail-send" (&optional buf))
(declare-function message-mode "message" ())
(declare-function message-send "message" (&optional arg))
(declare-function message-goto-body "message" (&optional interactive))
(declare-function message-fetch-field "message" (header &optional not-all))
(declare-function message-replace-header "message" (header new-value &optional after force))
(declare-function message-remove-header "message" (header &optional is-regexp first reverse))
(declare-function message-narrow-to-headers "message" ())
(declare-function mml-attach-file "mml" (file &optional type description disposition))
(declare-function mml-secure-message-sign-pgpmime "mml-sec" ())
(declare-function mml-secure-message-encrypt-pgpmime "mml-sec" (&optional dontsign))
(declare-function mm-default-file-type "mm-encode" (file))
(declare-function mail-header-parse-addresses "mail-parse" (string &optional noerror))

(defvar mail-header-separator)
(defvar message-confirm-send)
(defvar message-interactive)
(defvar message-send-mail-function)
(defvar message-fcc-handler-function)
(defvar gnus-message-archive-group)

(defun romacs-agent-mail--show-beside (buffer)
  "Display BUFFER beside the current window without moving focus."
  (unless (get-buffer-window buffer 'visible)
    (save-selected-window
      (display-buffer
       buffer
       '((display-buffer-reuse-window display-buffer-use-some-window display-buffer-pop-up-window)
         (inhibit-same-window . t))))))

(defun romacs-agent-mail--default-account ()
  "Return the first account with `:smtp' configured, else the first account."
  (or (cl-find-if (lambda (e) (plist-get (cdr e) :smtp)) romacs-mail-accounts)
      (car romacs-mail-accounts)))

(defun romacs-agent-mail--resolve-from (from-spec)
  "Resolve optional FROM-SPEC (account name or address) to an RFC 5322 From string."
  (cond
   ((or (null from-spec) (string-empty-p (string-trim from-spec)))
    (when-let* ((acc (romacs-agent-mail--default-account)))
      (romacs-mail-account-from acc)))
   ((when-let* ((acc (romacs-agent-mail--find-account from-spec romacs-mail-accounts)))
      (if (string-match-p "<[^>]+>" from-spec)
          (string-trim from-spec)
        (romacs-mail-account-from acc))))
   (t (user-error "Unknown sender account or address: %s" from-spec))))

(defun romacs-agent-mail--join-addrs (arguments name)
  "Return comma-separated recipient string from ARGUMENTS field NAME, or nil."
  (when-let* ((items (romacs-agent-mail--string-list arguments name)))
    (string-join items ", ")))

(defun romacs-agent-mail--validate-attachments (paths)
  "Expand and validate every file path in PATHS is a readable regular file."
  (mapcar (lambda (path)
            (let ((abs (expand-file-name path)))
              (unless (and (file-regular-p abs) (file-readable-p abs))
                (user-error "Attachment file is not readable: %s" path))
              abs))
          paths))

(defun romacs-agent-mail--replace-or-remove-header (arguments key header)
  "Update HEADER from ARGUMENTS KEY: set value when nonempty, remove when empty."
  (let ((raw (gethash key arguments :absent)))
    (unless (eq raw :absent)
      (let ((joined (romacs-agent-mail--join-addrs arguments key)))
        (save-excursion
          (if joined
              (message-replace-header header joined)
            (save-restriction
              (message-narrow-to-headers)
              (message-remove-header header))))))))

(defun romacs-agent-mail--apply-headers (arguments)
  "Apply explicit header overrides from ARGUMENTS in the current compose buffer."
  (when-let* ((from (romacs-agent-mail--arg arguments "from")))
    (save-excursion (message-replace-header "From" (romacs-agent-mail--resolve-from from))))
  (romacs-agent-mail--replace-or-remove-header arguments "to" "To")
  (romacs-agent-mail--replace-or-remove-header arguments "cc" "Cc")
  (romacs-agent-mail--replace-or-remove-header arguments "bcc" "Bcc")
  (when-let* ((subject (romacs-agent-mail--arg arguments "subject")))
    (save-excursion (message-replace-header "Subject" subject)))
  (when-let* ((extra (romacs-agent-mail--arg arguments "headers")))
    (unless (hash-table-p extra)
      (user-error "headers must be a JSON object of header name to string value"))
    (maphash (lambda (k v)
               (unless (and (stringp k) (stringp v))
                 (user-error "Extra header %S must map to a string" k))
               (save-excursion (message-replace-header k v)))
             extra)))

(defun romacs-agent-mail--insert-body (mode body quote)
  "Insert BODY into the current compose buffer for MODE and QUOTE flag."
  (when (and (stringp body) (not (string-empty-p body)))
    (pcase mode
      ((or "reply" "reply_all")
       (unless quote
         (message-goto-body)
         (delete-region (point) (point-max)))
       (insert body)
       (unless (string-suffix-p "\n" body) (insert "\n")))
      ("forward"
       (message-goto-body)
       (insert body (if (string-suffix-p "\n" body) "\n" "\n\n")))
      (_
       (message-goto-body)
       (delete-region (point) (point-max))
       (insert body)
       (unless (string-suffix-p "\n" body) (insert "\n")))))
  (when (and (member mode '("reply" "reply_all")) (not quote)
             (or (null body) (string-empty-p body)))
    (message-goto-body)
    (delete-region (point) (point-max))))

(defun romacs-agent-mail--attach-files (paths)
  "Attach validated file PATHS as MML parts in the current compose buffer."
  (when paths
    (require 'mml)
    (require 'mm-encode)
    (save-excursion
      (goto-char (point-max))
      (unless (bolp) (insert "\n"))
      (dolist (path paths)
        (let ((ctype (or (mm-default-file-type path) "application/octet-stream")))
          (mml-attach-file path ctype nil "attachment"))))))

(defun romacs-agent-mail--apply-crypto (arguments)
  "Insert MML PGP security directives when `sign' or `encrypt' is requested."
  (let ((sign (eq (romacs-agent-mail--bool-arg arguments "sign") t))
        (encrypt (eq (romacs-agent-mail--bool-arg arguments "encrypt") t)))
    (when (or sign encrypt)
      (require 'mml-sec)
      (cond (encrypt (mml-secure-message-encrypt-pgpmime (not sign)))
            (sign (mml-secure-message-sign-pgpmime))))))

(defun romacs-agent-mail--compose-new (arguments)
  "Build a fresh compose buffer from ARGUMENTS without changing windows."
  (require 'romacs-mail-send)
  (let* ((to (romacs-agent-mail--join-addrs arguments "to"))
         (subject (or (romacs-agent-mail--arg arguments "subject") ""))
         (from (romacs-agent-mail--resolve-from (romacs-agent-mail--arg arguments "from")))
         (other (delq nil
                      (list (and from (cons "From" from))
                            (when-let* ((cc (romacs-agent-mail--join-addrs arguments "cc")))
                              (cons "Cc" cc))
                            (when-let* ((bcc (romacs-agent-mail--join-addrs arguments "bcc")))
                              (cons "Bcc" bcc)))))
         (buf nil))
    (save-window-excursion
      (romacs-mail-compose to subject other)
      (setq buf (current-buffer)))
    buf))

(defun romacs-agent-mail--build-compose (mode arguments &optional orig-msg)
  "Create a styled `message-mode' buffer for MODE, ARGUMENTS, and ORIG-MSG."
  (require 'romacs-mail-send)
  (let* ((attachments (romacs-agent-mail--validate-attachments
                       (romacs-agent-mail--string-list arguments "attachments")))
         (quote (not (eq (romacs-agent-mail--bool-arg arguments "quote") :false)))
         (buf nil))
    (save-window-excursion
      (pcase mode
        ("reply"
         (unless orig-msg (user-error "reply requires a target message or thread"))
         (romacs-mail-reply orig-msg nil)
         (setq buf (current-buffer)))
        ("reply_all"
         (unless orig-msg (user-error "reply_all requires a target message or thread"))
         (romacs-mail-reply orig-msg t)
         (setq buf (current-buffer)))
        ("forward"
         (unless orig-msg (user-error "forward requires a target message or thread"))
         (romacs-mail-forward orig-msg)
         (setq buf (current-buffer)))
        ("compose"
         (setq buf (romacs-agent-mail--compose-new arguments)))
        (_ (user-error "Unknown compose mode %S; expected compose, reply, reply_all, or forward" mode))))
    (with-current-buffer buf
      (romacs-agent-mail--apply-headers arguments)
      (romacs-agent-mail--insert-body mode (romacs-agent-mail--arg arguments "body") quote)
      (romacs-agent-mail--attach-files attachments)
      (romacs-agent-mail--apply-crypto arguments))
    buf))

(defun romacs-agent-mail--compose-attachments (buf)
  "Return vector of attachment file paths found in MML tags of BUF."
  (with-current-buffer buf
    (save-excursion
      (goto-char (point-min))
      (let (files)
        (while (re-search-forward "<#part[^>]*filename=\"\\([^\"]+\\)\"" nil t)
          (push (match-string-no-properties 1) files))
        (vconcat (nreverse files))))))

(defun romacs-agent-mail--header-field (name)
  "Fetch header NAME strictly from the current compose buffer's header block."
  (save-excursion
    (save-restriction
      (message-narrow-to-headers)
      (message-fetch-field name))))

(defun romacs-agent-mail--normalize-mode (mode)
  "Normalize compose MODE string (turning `reply-all' into `reply_all')."
  (if (equal mode "reply-all") "reply_all" (or mode "compose")))

(defun romacs-agent-mail--compose-summary (buf)
  "Return a structured JSON summary of compose buffer BUF."
  (require 'romacs-mail-send)
  (with-current-buffer buf
    (let* ((ctx (romacs-mail-send-context buf))
           (body (save-excursion
                   (message-goto-body)
                   (buffer-substring-no-properties (point) (point-max))))
           (trim-body (if (> (length body) 4000) (substring body 0 4000) body)))
      (romacs-mcp--object
       "draft" (buffer-name buf)
       "mode" (romacs-agent-mail--normalize-mode (plist-get ctx :mode))
       "from" (or (romacs-agent-mail--header-field "from") :null)
       "to" (or (romacs-agent-mail--header-field "to") :null)
       "cc" (or (romacs-agent-mail--header-field "cc") :null)
       "bcc" (or (romacs-agent-mail--header-field "bcc") :null)
       "subject" (or (romacs-agent-mail--header-field "subject") "")
       "in_reply_to" (or (romacs-agent-mail--header-field "in-reply-to") :null)
       "attachments" (romacs-agent-mail--compose-attachments buf)
       "body" trim-body
       "body_truncated" (if (> (length body) 4000) t :false)))))

(defun romacs-agent-mail--recipient-addresses (buf)
  "Return deduplicated lowercase recipient addresses from To, Cc, and Bcc of BUF."
  (require 'mail-parse)
  (with-current-buffer buf
    (let (addrs)
      (dolist (hdr '("to" "cc" "bcc"))
        (when-let* ((val (romacs-agent-mail--header-field hdr)))
          (dolist (pair (ignore-errors (mail-header-parse-addresses val)))
            (when (and (stringp (car pair)) (not (string-empty-p (car pair))))
              (let ((addr (downcase (car pair))))
                (unless (member addr addrs) (push addr addrs)))))))
      (nreverse addrs))))

(defun romacs-agent-mail--recipient-policy (buf)
  "Evaluate `ROMACS_MAIL_ALLOW_RCPT' against recipients of compose buffer BUF."
  (let ((env (getenv "ROMACS_MAIL_ALLOW_RCPT")))
    (if (null env)
        (romacs-mcp--object "allowed" t "allowlist_active" :false "refused" [])
      (let* ((allowed (delq nil
                            (mapcar (lambda (s)
                                      (let* ((p (car (ignore-errors (mail-header-parse-addresses s))))
                                             (a (string-trim (or (car-safe p) s) "[ \t<>]+" "[ \t<>]+")))
                                        (unless (string-empty-p a) (downcase a))))
                                    (split-string env ","))))
             (refused (cl-remove-if (lambda (addr) (member addr allowed))
                                    (romacs-agent-mail--recipient-addresses buf))))
        (romacs-mcp--object
         "allowed" (if refused :false t)
         "allowlist_active" t
         "refused" (vconcat refused))))))

(defun romacs-agent-mail--validate-before-send (buf)
  "Verify compose buffer BUF has at least one recipient and a valid sender account."
  (require 'romacs-mail-send)
  (with-current-buffer buf
    (let* ((to (romacs-agent-mail--header-field "to"))
           (cc (romacs-agent-mail--header-field "cc"))
           (bcc (romacs-agent-mail--header-field "bcc"))
           (from (romacs-mail-send-extract-from buf)))
      (unless (cl-some (lambda (v) (and (stringp v) (not (string-empty-p (string-trim v)))))
                       (list to cc bcc))
        (user-error "Message has no recipients (set To, Cc, or Bcc)"))
      (when (or (null from) (string-empty-p from))
        (user-error "Message has no From address and no mail accounts are configured"))
      (when romacs-mail-accounts
        (let ((acc (romacs-agent-mail--find-account from romacs-mail-accounts)))
          (unless acc
            (user-error "Sender %s does not match any configured account in romacs-mail-accounts" from))
          (unless (plist-get (cdr acc) :smtp)
            (user-error "Account %s has no SMTP server configured" (car acc)))))
      from)))

(defun romacs-agent-mail--encode-to-spool (buf)
  "Encode compose buffer BUF non-interactively into a fresh spool file.
Leaves BUF untouched and returns a plist with :spool, :from, :size,
:replied-id, and :summary."
  (require 'romacs-mail-send)
  (let* ((from (romacs-agent-mail--validate-before-send buf))
         (summary (romacs-agent-mail--compose-summary buf))
         (replied-id (plist-get (romacs-mail-send-context buf) :replied-id))
         (raw-text (with-current-buffer buf (buffer-substring-no-properties (point-min) (point-max))))
         (spool nil)
         (work (generate-new-buffer " *romacs-agent-mail-encode*")))
    (unwind-protect
        (with-current-buffer work
          (insert raw-text)
          (message-mode)
          (let ((message-confirm-send nil)
                (message-interactive nil)
                (inhibit-message t)
                (message-fcc-handler-function #'ignore)
                (gnus-message-archive-group nil)
                (message-send-mail-function
                 (lambda ()
                   (setq spool (romacs-mail-send-spool-buffer (current-buffer)))
                   t)))
            (cl-letf (((symbol-function 'y-or-n-p)
                       (lambda (prompt) (user-error "%s" (string-trim prompt))))
                      ((symbol-function 'yes-or-no-p)
                       (lambda (prompt) (user-error "%s" (string-trim prompt))))
                      ((symbol-function 'read-multiple-choice)
                       (lambda (prompt &rest _) (user-error "%s" (string-trim prompt)))))
              (message-send))))
      (when (buffer-live-p work)
        (let ((kill-buffer-query-functions nil))
          (kill-buffer work))))
    (unless (and (stringp spool) (file-readable-p spool))
      (user-error "Failed to encode message to spool file"))
    (list :spool spool
          :from from
          :size (file-attribute-size (file-attributes spool))
          :replied-id replied-id
          :policy (romacs-agent-mail--recipient-policy buf)
          :summary summary)))

(defun romacs-agent-mail--find-draft-buffer (name)
  "Return the live compose buffer named NAME, or signal `user-error'."
  (let ((buf (get-buffer name)))
    (unless (buffer-live-p buf)
      (user-error "No draft buffer named %S" name))
    (with-current-buffer buf
      (unless (derived-mode-p 'message-mode)
        (user-error "Buffer %S is not a mail compose buffer" name)))
    buf))

(defun romacs-agent-mail--list-drafts ()
  "Return a vector of summaries for all live `message-mode' draft buffers."
  (vconcat
   (cl-loop for buf in (buffer-list)
            when (and (buffer-live-p buf)
                      (not (string-prefix-p " " (buffer-name buf)))
                      (with-current-buffer buf (derived-mode-p 'message-mode)))
            collect (romacs-agent-mail--compose-summary buf))))

(defun romacs-agent-mail--extract-mml-parts ()
  "Extract and remove existing MML `<#part ...><#/part>' blocks from body."
  (let (parts)
    (save-excursion
      (message-goto-body)
      (while (re-search-forward "^<#part\\b[^>]*>\\(?:.\\|\n\\)*?<#/part>[ \t]*\n?" nil t)
        (push (match-string-no-properties 0) parts)
        (delete-region (match-beginning 0) (match-end 0))))
    (nreverse parts)))

(defun romacs-agent-mail--extract-mml-secure ()
  "Extract and remove any leading `<#secure ...>' line from the body."
  (save-excursion
    (message-goto-body)
    (when (re-search-forward "^<#secure\\b[^>]*>[ \t]*\n?" nil t)
      (prog1 (match-string-no-properties 0)
        (delete-region (match-beginning 0) (match-end 0))))))

(defun romacs-agent-mail--update-draft (buf arguments)
  "Update headers, body, attachments, or crypto directives on draft BUF.
Preserves existing attachments unless `attachments' is explicitly passed."
  (let* ((has-atts (not (eq (gethash "attachments" arguments :absent) :absent)))
         (attachments (and has-atts
                           (romacs-agent-mail--validate-attachments
                            (romacs-agent-mail--string-list arguments "attachments"))))
         (body (romacs-agent-mail--arg arguments "body")))
    (with-current-buffer buf
      (romacs-agent-mail--apply-headers arguments)
      (let ((kept-parts (romacs-agent-mail--extract-mml-parts))
            (kept-secure (romacs-agent-mail--extract-mml-secure)))
        (when (stringp body)
          (message-goto-body)
          (delete-region (point) (point-max))
          (insert body)
          (unless (or (string-empty-p body) (string-suffix-p "\n" body)) (insert "\n")))
        (when kept-secure
          (save-excursion (message-goto-body) (insert kept-secure)))
        (if has-atts
            (romacs-agent-mail--attach-files attachments)
          (when kept-parts
            (save-excursion
              (goto-char (point-max))
              (unless (bolp) (insert "\n"))
              (dolist (p kept-parts) (insert p))))))
      (romacs-agent-mail--apply-crypto arguments)))
  (romacs-agent-mail--compose-summary buf))

(defun romacs-agent-mail--discard-draft (name)
  "Kill live draft buffer NAME and return confirmation JSON object."
  (let ((buf (romacs-agent-mail--find-draft-buffer name)))
    (let ((kill-buffer-query-functions nil))
      (kill-buffer buf))
    (romacs-mcp--object "status" "discarded" "draft" name)))

(provide 'romacs-agent-mail-compose)
;;; romacs-agent-mail-compose.el ends here
