;;; romacs-agent-mail-query.el --- Pure query and row helpers for agent mail -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Pure query building, structured filter composition, tag action presets,
;; SQLite page reading, and JSON formatting helpers for `romacs-agent-mail'.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-mcp)

(declare-function sqlite-select "sqlite.c" (db query &optional values return-type))
(declare-function romacs-mail-account-maildir "romacs-mail-bridge" (name maildir &optional root))
(declare-function romacs-mail-decode-body "romacs-mail-bridge" (msg))

(defvar romacs-mail-accounts)
(defvar romacs-mail-root)

(defconst romacs-agent-mail--action-presets
  '(("archive"     ("archived") ("inbox" "unread"))
    ("mark_read"   nil          ("unread"))
    ("mark_unread" ("unread")   nil)
    ("flag"        ("flagged")  nil)
    ("unflag"      nil          ("flagged"))
    ("spam"        ("spam")     ("inbox"))
    ("not_spam"    nil          ("spam"))
    ("delete"      ("deleted")  ("inbox"))
    ("undelete"    nil          ("deleted"))
    ("mute"        ("muted")    ("inbox"))
    ("unmute"      nil          ("muted")))
  "Tag workflow presets mapping action names to (ADD REMOVE) tag lists.")

(defun romacs-agent-mail--arg (arguments name)
  "Return ARGUMENTS field NAME, converting JSON `:null' to nil."
  (let ((value (gethash name arguments)))
    (unless (eq value :null) value)))

(defun romacs-agent-mail--bool-arg (arguments name)
  "Return ARGUMENTS boolean field NAME as `t', `:false', or nil when absent."
  (let ((value (gethash name arguments :absent)))
    (cond ((memq value '(:absent :null nil)) nil)
          ((memq value '(t :false)) value)
          (t (user-error "%s must be a boolean" name)))))

(defun romacs-agent-mail--string-list (arguments name)
  "Return ARGUMENTS field NAME as a list of nonempty strings.
Accepts a single string or an array of strings; nil when absent."
  (let ((value (romacs-agent-mail--arg arguments name)))
    (cond
     ((null value) nil)
     ((stringp value)
      (let ((trimmed (string-trim value)))
        (unless (string-empty-p trimmed) (list trimmed))))
     ((vectorp value)
      (cl-loop for item across value
               unless (stringp item) do (user-error "%s items must be strings" name)
               for trimmed = (string-trim item)
               unless (string-empty-p trimmed) collect trimmed))
     (t (user-error "%s must be a string or an array of strings" name)))))

(defun romacs-agent-mail--int-list (arguments name)
  "Return ARGUMENTS field NAME as a list of integers, or nil when absent."
  (let ((value (romacs-agent-mail--arg arguments name)))
    (cond
     ((null value) nil)
     ((integerp value) (list value))
     ((vectorp value)
      (cl-loop for item across value
               unless (integerp item) do (user-error "%s items must be integers" name)
               collect item))
     (t (user-error "%s must be an integer or an array of integers" name)))))

(defun romacs-agent-mail--quote-value (value)
  "Quote VALUE for a notmuch prefixed term when it contains special characters."
  (if (string-match-p "[[:space:]()\"]" value)
      (concat "\"" (replace-regexp-in-string "[\\\"]" "\\\\\\&" value) "\"")
    value))

(defun romacs-agent-mail--prefixed (prefix value)
  "Format a notmuch term PREFIX:VALUE with safe quoting."
  (concat prefix ":" (romacs-agent-mail--quote-value (string-trim value))))

(defun romacs-agent-mail--find-account (spec accounts)
  "Find account entry (NAME . PLIST) in ACCOUNTS matching SPEC by name or address."
  (when (and (stringp spec) (not (string-empty-p (string-trim spec))))
    (let* ((needle (downcase (string-trim spec)))
           (bare (if (string-match "<\\([^>]+\\)>" needle) (match-string 1 needle) needle)))
      (or (cl-find-if (lambda (e) (equal (downcase (car e)) needle)) accounts)
          (cl-find-if (lambda (e)
                        (let ((addr (plist-get (cdr e) :address)))
                          (and (stringp addr) (equal (downcase addr) bare))))
                      accounts)))))

(defun romacs-agent-mail--account-folders (account-spec folders)
  "Return FOLDERS belonging to ACCOUNT-SPEC's maildir."
  (require 'romacs-mail-bridge)
  (let ((entry (romacs-agent-mail--find-account account-spec romacs-mail-accounts)))
    (unless entry
      (user-error "Unknown mail account: %s" account-spec))
    (let* ((maildir (romacs-mail-account-maildir
                     (car entry) (plist-get (cdr entry) :maildir) romacs-mail-root))
           (prefix (concat maildir "/")))
      (cl-remove-if-not
       (lambda (f) (or (equal f maildir) (string-prefix-p prefix f)))
       folders))))

(defun romacs-agent-mail--append-flag-term (clauses flag tag)
  "Append TAG or negated TAG to CLAUSES when FLAG is `t' or `:false'."
  (cond ((eq flag t) (cons (concat "tag:" tag) clauses))
        ((eq flag :false) (cons (concat "not tag:" tag) clauses))
        (t clauses)))

(defun romacs-agent-mail--account-clause (account folders)
  "Build a notmuch folder disjunction for ACCOUNT over FOLDERS."
  (let ((acct-folders (romacs-agent-mail--account-folders account folders)))
    (unless acct-folders
      (user-error "No indexed folders found for account %s" account))
    (format "(%s)" (mapconcat (lambda (f) (romacs-agent-mail--prefixed "folder" f))
                              acct-folders " or "))))

(defun romacs-agent-mail--nonempty-arg (arguments name)
  "Return trimmed nonempty string field NAME from ARGUMENTS, or nil."
  (let ((val (romacs-agent-mail--arg arguments name)))
    (when (stringp val)
      (let ((trimmed (string-trim val)))
        (unless (string-empty-p trimmed) trimmed)))))

(defun romacs-agent-mail--build-query (arguments &optional folders)
  "Compose a notmuch query string from structured filter fields in ARGUMENTS.
FOLDERS is the list of known daemon folders used to expand `account'."
  (let ((clauses nil)
        (raw (romacs-agent-mail--nonempty-arg arguments "query")))
    (when raw (push (format "(%s)" raw) clauses))
    (dolist (pair '(("from" . "from") ("to" . "to") ("subject" . "subject")
                    ("folder" . "folder") ("date" . "date")))
      (when-let* ((val (romacs-agent-mail--nonempty-arg arguments (car pair))))
        (push (romacs-agent-mail--prefixed (cdr pair) val) clauses)))
    (when-let* ((text (romacs-agent-mail--nonempty-arg arguments "text")))
      (push (format "(%s)" text) clauses))
    (dolist (tag (romacs-agent-mail--string-list arguments "tags"))
      (push (romacs-agent-mail--prefixed "tag" tag) clauses))
    (dolist (tag (romacs-agent-mail--string-list arguments "exclude_tags"))
      (push (concat "not " (romacs-agent-mail--prefixed "tag" tag)) clauses))
    (when-let* ((account (romacs-agent-mail--nonempty-arg arguments "account")))
      (push (romacs-agent-mail--account-clause account folders) clauses))
    (setq clauses (romacs-agent-mail--append-flag-term
                   clauses (romacs-agent-mail--bool-arg arguments "unread") "unread"))
    (setq clauses (romacs-agent-mail--append-flag-term
                   clauses (romacs-agent-mail--bool-arg arguments "flagged") "flagged"))
    (when (eq (romacs-agent-mail--bool-arg arguments "include_excluded") t)
      (dolist (tag '("spam" "deleted" "muted"))
        (push (format "(tag:%s or not tag:%s)" tag tag) clauses)))
    (cond ((null clauses) "*")
          ((and (null (cdr clauses)) raw) raw)
          (t (string-join (nreverse clauses) " and ")))))

(defun romacs-agent-mail--action-tags (arguments)
  "Resolve `action', `add', and `remove' in ARGUMENTS to (ADD . REMOVE)."
  (let* ((action (romacs-agent-mail--arg arguments "action"))
         (preset (when action
                   (or (assoc action romacs-agent-mail--action-presets)
                       (user-error "Unknown mail_tag action %S; expected one of: %s"
                                   action (mapconcat #'car romacs-agent-mail--action-presets ", ")))))
         (add (delete-dups (append (nth 1 preset) (romacs-agent-mail--string-list arguments "add"))))
         (remove (delete-dups (append (nth 2 preset) (romacs-agent-mail--string-list arguments "remove")))))
    (unless (or add remove)
      (user-error "Specify action, add, or remove tags"))
    (cons add remove)))

(defun romacs-agent-mail--strip-angle-brackets (mid)
  "Return RFC Message-ID MID with surrounding angle brackets removed."
  (string-trim (or mid "") "[ \t\n<]+" "[ \t\n>]+"))

(defun romacs-agent-mail--db-message-id (db msg-db-id)
  "Look up RFC Message-ID for numeric DB row MSG-DB-ID in SQLite DB, or nil."
  (when (and db (integerp msg-db-id))
    (caar (sqlite-select db "SELECT message_id FROM messages WHERE id = ?" (list msg-db-id)))))

(defun romacs-agent-mail--db-row-id (db message-id)
  "Look up numeric DB row id for RFC MESSAGE-ID in SQLite DB, or nil."
  (when (and db (stringp message-id))
    (let ((clean (romacs-agent-mail--strip-angle-brackets message-id)))
      (caar (sqlite-select db "SELECT id FROM messages WHERE message_id = ?" (list clean))))))

(defun romacs-agent-mail--read-search-page (db result offset limit &optional has-attachment)
  "Read `(ROWS . TOTAL)' from SQLite DB for daemon `search' RESULT.
Applies OFFSET, LIMIT, and optional HAS-ATTACHMENT (`t' or `:false')."
  (unless db (user-error "Mail SQLite index is not available"))
  (let* ((from (gethash "from" result))
         (raw-where (gethash "where" result))
         (base-where (and (stringp raw-where) (not (string-empty-p raw-where)) raw-where))
         (raw-args (gethash "args" result))
         (args (and (vectorp raw-args) (append raw-args nil)))
         (attach-cond (cond ((eq has-attachment t) "attach = 1")
                            ((eq has-attachment :false) "attach = 0")))
         (where (cond ((and base-where attach-cond) (format "(%s) AND %s" base-where attach-cond))
                      (base-where base-where)
                      (attach-cond attach-cond)))
         (where-sql (if where (concat " WHERE " where) ""))
         (rows (sqlite-select
                db
                (format "SELECT id, newest, subject, authors, total, unread, tags, attach \
FROM %s%s ORDER BY newest DESC, id ASC LIMIT ? OFFSET ?" from where-sql)
                (append args (list limit offset))))
         (daemon-total (and (null attach-cond) (gethash "total" result)))
         (total (if (integerp daemon-total)
                    daemon-total
                  (or (caar (sqlite-select db (format "SELECT COUNT(*) FROM %s%s" from where-sql) args))
                      0))))
    (cons rows total)))

(defun romacs-agent-mail--iso-date (unix-seconds)
  "Format UNIX-SECONDS as an ISO-8601 timestamp string, or `:null'."
  (if (numberp unix-seconds)
      (format-time-string "%Y-%m-%dT%H:%M:%S%z" (seconds-to-time unix-seconds))
    :null))

(defun romacs-agent-mail--format-thread (raw &optional hit)
  "Format SQLite thread row RAW and optional HIT hash table as a JSON object."
  (let* ((id (nth 0 raw))
         (newest (nth 1 raw))
         (tags (vconcat (split-string (or (nth 6 raw) "") " " t)))
         (obj (romacs-mcp--object
               "thread" id
               "date" newest
               "date_iso" (romacs-agent-mail--iso-date newest)
               "subject" (or (nth 2 raw) "")
               "authors" (or (nth 3 raw) "")
               "total" (or (nth 4 raw) 0)
               "unread" (or (nth 5 raw) 0)
               "tags" tags
               "has_attachment" (if (and (integerp (nth 7 raw)) (> (nth 7 raw) 0)) t :false))))
    (when (hash-table-p hit)
      (puthash "hit"
               (romacs-mcp--object
                "message" (or (gethash "message" hit) :null)
                "author" (or (gethash "author" hit) :null)
                "snippet" (or (gethash "snippet" hit) :null))
               obj))
    obj))

(defun romacs-agent-mail--format-tree-row (row &optional match-map)
  "Format daemon `tree' ROW hash table for MCP output, noting MATCH-MAP hits."
  (let* ((id (gethash "id" row))
         (date (gethash "date" row))
         (obj (romacs-mcp--object
               "message" id
               "message_id" (or (gethash "message_id" row) :null)
               "parent" (or (gethash "parent" row) :null)
               "depth" (or (gethash "depth" row) 0)
               "name" (or (gethash "name" row) "")
               "from" (or (gethash "from" row) "")
               "date" date
               "date_iso" (romacs-agent-mail--iso-date date)
               "tags" (or (gethash "tags" row) [])
               "subject" (or (gethash "subject" row) "")
               "subject_changed" (if (eq (gethash "subject_changed" row) t) t :false)
               "snippet" (or (gethash "snippet" row) ""))))
    (when (hash-table-p match-map)
      (let ((m (gethash id match-map)))
        (puthash "matched" (if m t :false) obj)
        (when (and (hash-table-p m) (stringp (gethash "snippet" m)))
          (puthash "match_snippet" (gethash "snippet" m) obj))))
    obj))

(defun romacs-agent-mail--resolve-body (msg decrypt)
  "Return (:text :sig-status :sig-info) for daemon `show' MSG; decrypt if DECRYPT."
  (let* ((raw (if (and decrypt (or (eq (gethash "encrypted" msg) t) (eq (gethash "signed" msg) t)))
                  (progn
                    (require 'romacs-mail-bridge)
                    (romacs-mail-decode-body msg))
                (let* ((body (gethash "body" msg))
                       (body-file (gethash "body_file" msg))
                       (text (or (and (stringp body) body)
                                 (and (stringp body-file) (file-readable-p body-file)
                                      (with-temp-buffer
                                        (insert-file-contents body-file)
                                        (buffer-string)))
                                 "")))
                  (list :text text :sig-status nil :sig-info nil))))
         (clean (replace-regexp-in-string "\r\n?" "\n" (or (plist-get raw :text) "") t t)))
    (list :text clean
          :sig-status (plist-get raw :sig-status)
          :sig-info (plist-get raw :sig-info))))

(defun romacs-agent-mail--format-message (msg max-chars decrypt)
  "Format daemon `show' MSG as a JSON object with body capped at MAX-CHARS."
  (let* ((data (romacs-agent-mail--resolve-body msg decrypt))
         (full (or (plist-get data :text) ""))
         (len (length full))
         (truncated (> len max-chars))
         (body (if truncated (substring full 0 max-chars) full))
         (date (gethash "date" msg))
         (sig-status (plist-get data :sig-status))
         (sig-info (plist-get data :sig-info))
         (obj (romacs-mcp--object
               "message" (gethash "id" msg)
               "message_id" (or (gethash "message_id" msg) :null)
               "date" date
               "date_iso" (romacs-agent-mail--iso-date date)
               "from" (or (gethash "from" msg) "")
               "to" (or (gethash "to" msg) "")
               "cc" (or (gethash "cc" msg) "")
               "subject" (or (gethash "subject" msg) "")
               "tags" (or (gethash "tags" msg) [])
               "encrypted" (if (eq (gethash "encrypted" msg) t) t :false)
               "signed" (if (eq (gethash "signed" msg) t) t :false)
               "attachments" (or (gethash "attachments" msg) [])
               "body" body
               "body_length" len
               "body_truncated" (if truncated t :false))))
    (when (and sig-status (not (eq sig-status 'unknown)))
      (puthash "sig_status" (symbol-name sig-status) obj))
    (when (and (stringp sig-info) (not (string-empty-p sig-info)))
      (puthash "sig_info" sig-info obj))
    obj))

(provide 'romacs-agent-mail-query)
;;; romacs-agent-mail-query.el ends here
