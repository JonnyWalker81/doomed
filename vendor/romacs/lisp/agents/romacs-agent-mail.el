;;; romacs-agent-mail.el --- Mail MCP tools for agents -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; MCP tool registrations and live `romacs_context' integration over
;; Romacs's built-in `romacs-mail' daemon and UI: `mail_status',
;; `mail_search', `mail_read', `mail_attachment', `mail_contacts',
;; `mail_tag', `mail_draft', `mail_send', and `mail_sync'.
;; `romacs-mail' is loaded lazily on first tool call, never at startup.

;;; Code:

(require 'cl-lib)
(require 'romacs-mcp)
(require 'romacs-agent-mail-ops)
(require 'romacs-agent-mail-read)

(declare-function romacs-agent-register-context-provider "romacs-agent-context" (name fn))

(with-eval-after-load 'romacs-agent-context
  (romacs-agent-register-context-provider 'mail #'romacs-agent-mail--live-context))

(defconst romacs-agent-mail--str-or-list
  (romacs-mcp--object
   "anyOf" (vector (romacs-mcp--object "type" "string")
                   (romacs-mcp--object "type" "array" "items" (romacs-mcp--object "type" "string"))))
  "JSON schema accepting either a single string or an array of strings.")

(defconst romacs-agent-mail--int-array
  (romacs-mcp--object "type" "array" "items" (romacs-mcp--object "type" "integer"))
  "JSON schema for an array of integers.")

(defconst romacs-agent-mail--headers-schema
  (romacs-mcp--object "type" "object" "additionalProperties" (romacs-mcp--object "type" "string"))
  "JSON schema for extra RFC 5322 headers.")

(defconst romacs-agent-mail--filter-props
  `(("query" . "string") ("from" . "string") ("to" . "string") ("subject" . "string")
    ("text" . "string") ("tags" . ,romacs-agent-mail--str-or-list)
    ("exclude_tags" . ,romacs-agent-mail--str-or-list)
    ("folder" . "string") ("account" . "string") ("date" . "string")
    ("unread" . "boolean") ("flagged" . "boolean") ("include_excluded" . "boolean"))
  "Shared structured filter properties for `mail_search' and `mail_tag'.")

(defconst romacs-agent-mail--compose-props
  `(("mode" . ,(romacs-mcp--object "type" "string" "enum" ["compose" "reply" "reply_all" "forward"]))
    ("thread" . "integer") ("message" . "integer") ("message_id" . "string")
    ("from" . "string") ("to" . ,romacs-agent-mail--str-or-list)
    ("cc" . ,romacs-agent-mail--str-or-list) ("bcc" . ,romacs-agent-mail--str-or-list)
    ("subject" . "string") ("body" . "string") ("quote" . "boolean")
    ("attachments" . ,romacs-agent-mail--str-or-list)
    ("sign" . "boolean") ("encrypt" . "boolean")
    ("headers" . ,romacs-agent-mail--headers-schema))
  "Shared compose/reply/forward properties for `mail_draft' and `mail_send'.")

(defun romacs-agent-mail--schema (properties &optional required)
  "Build a closed object JSON schema from PROPERTIES alist and REQUIRED list."
  (romacs-mcp--object
   "type" "object"
   "properties" (apply #'romacs-mcp--object
                       "instance" (romacs-mcp--object "type" "string")
                       (cl-loop for (name . spec) in properties
                                append (list name (if (hash-table-p spec) spec
                                                    (romacs-mcp--object "type" spec)))))
   "required" (vconcat required)
   "additionalProperties" :false))

(defmacro romacs-agent-mail--tool (name description properties required fn &rest annotations)
  "Register mail MCP tool NAME with DESCRIPTION, PROPERTIES, REQUIRED, and FN.
Optional ANNOTATIONS are descriptive MCP tool hints."
  (declare (indent 1))
  `(romacs-mcp-register-tool
    ,name ,description
    (romacs-agent-mail--schema ,properties ,required)
    (lambda (arguments) (romacs-mcp--instance arguments) (,fn arguments))
    ,@annotations))

(romacs-agent-mail--tool "mail_status"
  "Overview of Romacs mail: configured accounts (name, address, can_send, sync state), index counts, \
all tags with thread counts, folders, saved searches, and the active mail buffer if any."
  nil nil romacs-agent-mail--status (romacs-mcp--object "readOnlyHint" t))

(romacs-agent-mail--tool "mail_search"
  "Search, filter, or count mail threads (newest first). Combine raw notmuch query syntax \
(tag:, is:, from:, to:, subject:, date:today|7d..|YYYY-MM-DD..YYYY-MM-DD, folder:, id:, thread:, and/or/not, \
\"phrases\") with structured filters (from, to, subject, text, tags, exclude_tags, folder, account, date, \
unread, flagged, has_attachment, include_excluded). Default excludes spam/deleted/muted unless named or \
include_excluded is true. hits (default true) includes matching body excerpts for text queries. count_only \
returns only total. Paginate with limit (default 20, max 100) and offset. show true opens the search beside the user."
  (append romacs-agent-mail--filter-props
          '(("has_attachment" . "boolean") ("hits" . "boolean") ("count_only" . "boolean")
            ("limit" . "integer") ("offset" . "integer") ("show" . "boolean")))
  nil romacs-agent-mail--search (romacs-mcp--object "readOnlyHint" t))

(romacs-agent-mail--tool "mail_read"
  "Read a mail thread or single message (by thread id, message id, RFC message_id, or the user's visible mail view). \
mode \"messages\" (default) returns decoded headers, bodies (bounded by max_body_chars), crypto verification, and \
attachments; mode \"tree\" (requires thread) returns the reply graph with snippets. filter narrows to messages \
matching words in author, subject, or own written lines; unread_only keeps unread messages (works in both modes); \
paginate with limit and offset. show true opens the view beside the user. Read-only: never marks messages read."
  `(("thread" . "integer") ("message" . "integer") ("message_id" . "string")
    ("mode" . ,(romacs-mcp--object "type" "string" "enum" ["messages" "tree"]))
    ("filter" . "string") ("query" . "string") ("unread_only" . "boolean")
    ("decrypt" . "boolean") ("max_body_chars" . "integer")
    ("limit" . "integer") ("offset" . "integer") ("show" . "boolean"))
  nil romacs-agent-mail--read (romacs-mcp--object "readOnlyHint" t))

(romacs-agent-mail--tool "mail_attachment"
  "Extract a MIME attachment from a message (requires message integer id or RFC message_id) into a local file and \
return its path. For text/JSON/XML attachments, also returns inline text (capped at max_chars, default 16000; set \
include_text false to omit or true to force). Pick by 1-based part number or filename name (optional when the \
message has only one attachment). save_to copies it to a chosen destination file or directory."
  '(("message" . "integer") ("message_id" . "string") ("part" . "integer")
    ("name" . "string") ("save_to" . "string")
    ("include_text" . "boolean") ("max_chars" . "integer"))
  nil romacs-agent-mail--attachment)

(romacs-agent-mail--tool "mail_contacts"
  "Find people in the mail index by name or email address (case and accent folded), ranked by message count. \
Useful for resolving recipient addresses before composing or filtering."
  '(("query" . "string") ("limit" . "integer"))
  nil romacs-agent-mail--contacts (romacs-mcp--object "readOnlyHint" t))

(romacs-agent-mail--tool "mail_tag"
  "Organize and filter mail by adding/removing tags or running a preset action (archive [+archived -inbox -unread], \
mark_read [-unread], mark_unread [+unread], flag [+flagged], unflag [-flagged], spam [+spam -inbox], not_spam [-spam], \
delete [+deleted -inbox], undelete [-deleted], mute [+muted -inbox], unmute [-muted]). Requires a target (thread, \
threads, message, message_id, query, or structured filter) and at least one of action, add, or remove. Mirrors \
unread/flagged/replied/deleted to Maildir flags and retrains spam on +spam/-spam. dry_run true previews matching \
threads without changing anything."
  (append `(("thread" . "integer") ("threads" . ,romacs-agent-mail--int-array)
            ("message" . "integer") ("message_id" . "string")
            ("action" . ,(romacs-mcp--object
                          "type" "string"
                          "enum" ["archive" "mark_read" "mark_unread" "flag" "unflag"
                                  "spam" "not_spam" "delete" "undelete" "mute" "unmute"]))
            ("add" . ,romacs-agent-mail--str-or-list)
            ("remove" . ,romacs-agent-mail--str-or-list)
            ("shown" . "boolean") ("dry_run" . "boolean"))
          romacs-agent-mail--filter-props)
  nil romacs-agent-mail--tag)

(romacs-agent-mail--tool "mail_draft"
  "Manage editable Romacs mail draft buffers without sending. action: \"create\" (default), \"list\" (all open \
drafts), \"get\" (requires draft), \"update\" (requires draft; edits headers/body/attachments in place, preserving \
existing attachments unless attachments is passed, and clearing Cc/Bcc when passed as \"\" or []), or \"discard\" \
(requires draft; kills buffer). For create: mode is compose, reply, reply_all, or forward (reply/forward require \
message, message_id, or thread, auto-matching account and threading headers; forward copies message text plus any \
attachments you pass; quote false omits the cited original). Displays new drafts beside the user unless show is false."
  (append `(("action" . ,(romacs-mcp--object "type" "string" "enum" ["create" "list" "get" "update" "discard"]))
            ("draft" . "string") ("show" . "boolean"))
          romacs-agent-mail--compose-props)
  nil romacs-agent-mail--draft)

(romacs-agent-mail--tool "mail_send"
  "Send an email via the romacs-mail daemon over SMTP and wait for delivery confirmation (message_id). \
Pass either draft (buffer name from mail_draft or an open compose buffer) OR compose/reply/reply_all/forward \
directly (compose/forward require to/cc/bcc; reply/reply_all require message, message_id, or thread and infer \
recipients from it unless overridden). Automatically tags replied messages +replied on success. dry_run true \
validates headers, account, MIME encoding, and ROMACS_MAIL_ALLOW_RCPT recipient_policy without connecting to SMTP."
  (append '(("draft" . "string") ("dry_run" . "boolean")) romacs-agent-mail--compose-props)
  nil romacs-agent-mail--send)

(romacs-agent-mail--tool "mail_sync"
  "Start a background IMAP sync for one account or all accounts (returns status \"noop\" when no accounts have IMAP \
configured). With dry_run true, plans every folder against the server and returns the sync report without writing."
  '(("account" . "string") ("dry_run" . "boolean"))
  nil romacs-agent-mail--sync)

(provide 'romacs-agent-mail)
;;; romacs-agent-mail.el ends here
