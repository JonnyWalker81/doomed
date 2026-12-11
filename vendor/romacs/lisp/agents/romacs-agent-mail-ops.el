;;; romacs-agent-mail-ops.el --- Async mail operations for agent MCP tools -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Non-blocking `romacs-mcp-defer' RPC bridge and tool handlers for
;; `romacs-agent-mail': status, search, read, attachment, contacts, tag,
;; draft, send, and sync.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-mcp)
(require 'romacs-agent-mail-query)
(require 'romacs-agent-mail-compose)

(declare-function romacs-agent-rpc-object "romacs-agent-rpc" (&rest pairs))
(declare-function romacs-mail-request "romacs-mail" (method params &optional callback))
(declare-function romacs-mail-index-db "romacs-mail" ())
(declare-function romacs-mail-tag-message "romacs-mail" (message-id add remove))
(declare-function romacs-mail-search "romacs-mail-search" (query))
(declare-function romacs-mail-account-maildir "romacs-mail-bridge" (name maildir &optional root))
(declare-function romacs-mail-known-folders "romacs-mail-bridge" ())
(declare-function romacs-mail-view-context "romacs-mail-bridge" (buffer))

(defvar romacs-mail-accounts)
(defvar romacs-mail-root)
(defvar romacs-mail-saved-searches)
(defvar romacs-mail-reconnect-functions)

(defconst romacs-agent-mail--rpc-timeout 30
  "Default timeout in seconds for a `romacs-mail' daemon RPC.")

(defconst romacs-agent-mail--long-timeout 90
  "Timeout in seconds for network RPCs (`send' and `sync' dry-run).")

(defvar romacs-agent-mail--free-slots nil
  "Reusable daemon `search_results' slot ids for agent searches.")

(defun romacs-agent-mail--reset-slots ()
  "Forget pooled daemon search slots after a daemon reconnect."
  (setq romacs-agent-mail--free-slots nil))

(with-eval-after-load 'romacs-mail
  (add-hook 'romacs-mail-reconnect-functions #'romacs-agent-mail--reset-slots))

(defun romacs-agent-mail--acquire-slot ()
  "Pop a reusable daemon search slot id, or nil."
  (pop romacs-agent-mail--free-slots))

(defun romacs-agent-mail--release-slot (slot)
  "Return integer daemon search SLOT to the free pool."
  (when (and (integerp slot) (not (memq slot romacs-agent-mail--free-slots)))
    (push slot romacs-agent-mail--free-slots)))

(defun romacs-agent-mail--utc-offset ()
  "Return local UTC offset in seconds east of UTC."
  (or (car (current-time-zone)) 0))

;;;; Deferred async RPC bridge

(defun romacs-agent-mail--err-text (err)
  "Format daemon JSON-RPC error hash table ERR into a concise string."
  (let* ((msg (and (hash-table-p err) (gethash "message" err)))
         (data (and (hash-table-p err) (gethash "data" err)))
         (kind (and (hash-table-p data) (gethash "kind" data))))
    (cond ((and (stringp kind) (stringp msg)) (format "%s (%s)" msg kind))
          ((stringp msg) msg)
          (t "Mail daemon request failed"))))

(defun romacs-agent-mail--defer (timeout start &optional cleanup)
  "Run async START with `(RESOLVE REJECT)', deferring up to TIMEOUT seconds.
CLEANUP runs with no arguments when the deferred request retires."
  (let ((state nil)
        (deadline (+ (float-time) timeout)))
    (cl-labels ((resolve (value)
                  (unless state
                    (setq state (list 'ok value))
                    (romacs-mcp-deferred-wake)))
                (reject (msg)
                  (unless state
                    (setq state (list 'err msg))
                    (romacs-mcp-deferred-wake))))
      (funcall start #'resolve #'reject)
      (pcase state
        (`(ok ,val) val)
        (`(err ,msg) (user-error "%s" msg))
        (_ (romacs-mcp-defer
            (lambda ()
              (pcase state
                (`(ok ,val) (list val))
                (`(err ,msg) (user-error "%s" msg))
                (_ (when (>= (float-time) deadline)
                     (user-error "Mail daemon did not answer within %ds" timeout)))))
            deadline
            (lambda ()
              (unless state (setq state 'cancelled))
              (when cleanup (funcall cleanup)))))))))

(defun romacs-agent-mail--rpc (method params on-ok on-err)
  "Send daemon RPC METHOD with PARAMS, calling ON-OK or ON-ERR."
  (require 'romacs-mail)
  (romacs-mail-request
   method (or params (romacs-agent-rpc-object))
   (lambda (result err)
     (if err
         (funcall on-err (romacs-agent-mail--err-text err))
       (condition-case failure
           (funcall on-ok result)
         ((error quit) (funcall on-err (error-message-string failure))))))))

;;;; Live view inspection

(defun romacs-agent-mail--plist-json (plist)
  "Convert keyword PLIST to a JSON hash table, mapping nil to `:null'."
  (let ((obj (romacs-mcp--object)))
    (cl-loop for (k v) on plist by #'cddr
             when (keywordp k)
             do (puthash (substring (symbol-name k) 1) (if (null v) :null v) obj))
    obj))

(defun romacs-agent-mail--live-context ()
  "Return visible Romacs mail view state for `romacs_context', or nil.
Never loads `romacs-mail' when it is not already loaded."
  (when (featurep 'romacs-mail)
    (require 'romacs-mail-bridge)
    (let* ((bufs (delete-dups
                  (cl-loop for win in (cons (frame-selected-window)
                                            (cl-mapcan (lambda (f) (window-list f 'no-minibuffer))
                                                       (cons (selected-frame) (visible-frame-list))))
                           collect (window-buffer win))))
           (views (cl-loop for buf in bufs
                           for ctx = (romacs-mail-view-context buf)
                           when ctx collect (romacs-agent-mail--plist-json ctx))))
      (when views
        (romacs-mcp--object "active" (car views) "views" (vconcat views))))))

;;;; mail_status

(defun romacs-agent-mail--merge-accounts (status-res)
  "Combine `romacs-mail-accounts' metadata with daemon STATUS-RES account states."
  (require 'romacs-mail-bridge)
  (let ((by-name (make-hash-table :test #'equal))
        (from-daemon (and (hash-table-p status-res) (gethash "accounts" status-res))))
    (when (vectorp from-daemon)
      (seq-doseq (a from-daemon) (puthash (gethash "name" a) a by-name)))
    (vconcat
     (mapcar (lambda (entry)
               (let* ((name (car entry))
                      (plist (cdr entry))
                      (st (gethash name by-name))
                      (last (and (hash-table-p st) (gethash "last" st))))
                 (romacs-mcp--object
                  "name" name "address" (or (plist-get plist :address) "")
                  "display" (or (plist-get plist :name) "")
                  "maildir" (romacs-mail-account-maildir name (plist-get plist :maildir) romacs-mail-root)
                  "can_send" (if (plist-get plist :smtp) t :false)
                  "can_sync" (if (plist-get plist :imap) t :false)
                  "state" (or (and (hash-table-p st) (gethash "state" st)) "idle")
                  "error" (or (and (hash-table-p st) (gethash "error" st)) :null)
                  "last" (or last :null)
                  "last_iso" (romacs-agent-mail--iso-date last))))
             romacs-mail-accounts))))

(defun romacs-agent-mail--saved-searches ()
  "Return configured `romacs-mail-saved-searches' as a JSON vector."
  (vconcat
   (mapcar (lambda (entry)
             (romacs-mcp--object
              "name" (or (plist-get entry :name) "")
              "query" (or (plist-get entry :query) "")
              "key" (or (plist-get entry :key) :null)))
           romacs-mail-saved-searches)))

(defun romacs-agent-mail--status (_arguments)
  "Return accounts, index stats, tags, folders, saved searches, and active view."
  (require 'romacs-mail)
  (romacs-agent-mail--defer
   romacs-agent-mail--rpc-timeout
   (lambda (resolve reject)
     (let ((status-res :pending)
           (tags-res :pending))
       (cl-flet ((finish ()
                   (when (and (not (eq status-res :pending)) (not (eq tags-res :pending)))
                     (let ((view (romacs-agent-mail--live-context)))
                       (funcall resolve
                                (romacs-mcp--object
                                 "accounts" (romacs-agent-mail--merge-accounts status-res)
                                 "index" (or (and (hash-table-p status-res) (gethash "index" status-res)) :null)
                                 "tags" (or (and (hash-table-p tags-res) (gethash "tags" tags-res)) [])
                                 "folders" (or (and (hash-table-p tags-res) (gethash "folders" tags-res)) [])
                                 "saved_searches" (romacs-agent-mail--saved-searches)
                                 "view" (or (and view (gethash "active" view)) :null)))))))
         (romacs-agent-mail--rpc "status" nil (lambda (r) (setq status-res r) (finish)) reject)
         (romacs-agent-mail--rpc
          "tags" (romacs-agent-rpc-object "utc_offset" (romacs-agent-mail--utc-offset))
          (lambda (r) (setq tags-res r) (finish)) reject))))))

;;;; mail_search

(defun romacs-agent-mail--with-folders (need-p fn on-err)
  "Call FN with known daemon folders; fetch `tags' first when NEED-P and empty."
  (require 'romacs-mail-bridge)
  (if (not need-p)
      (funcall fn nil)
    (if-let* ((cached (romacs-mail-known-folders)))
        (funcall fn cached)
      (romacs-agent-mail--rpc
       "tags" (romacs-agent-rpc-object "utc_offset" (romacs-agent-mail--utc-offset))
       (lambda (res)
         (funcall fn (and (hash-table-p res) (append (gethash "folders" res) nil))))
       on-err))))

(defun romacs-agent-mail--finish-search (query rows total offset limit terms want-hits show resolve)
  "Optionally fetch `hits' for ROWS, show UI if SHOW, and RESOLVE search answer."
  (when show
    (require 'romacs-mail-search)
    (save-window-excursion (romacs-mail-search query))
    (when-let* ((buf (get-buffer (format "*romacs-mail-search: %s*" query))))
      (romacs-agent-mail--show-beside buf)))
  (let ((next-off (if (< (+ offset (length rows)) total) (+ offset (length rows)) :null)))
    (cl-flet ((answer (hit-map)
                (funcall resolve
                         (romacs-mcp--object
                          "query" query "total" total "offset" offset
                          "limit" limit "next_offset" next-off
                          "threads" (vconcat
                                     (mapcar (lambda (raw)
                                               (romacs-agent-mail--format-thread
                                                raw (and hit-map (gethash (nth 0 raw) hit-map))))
                                             rows))))))
      (if (and want-hits rows (vectorp terms) (> (length terms) 0))
          (romacs-agent-mail--rpc
           "hits" (romacs-agent-rpc-object "query" query
                                           "threads" (vconcat (mapcar #'car rows))
                                           "utc_offset" (romacs-agent-mail--utc-offset))
           (lambda (res)
             (let ((map (make-hash-table :test #'eql)))
               (when (and (hash-table-p res) (vectorp (gethash "hits" res)))
                 (seq-doseq (h (gethash "hits" res))
                   (puthash (gethash "thread" h) h map)))
               (answer map)))
           (lambda (_err) (answer nil)))
        (answer nil)))))

(defun romacs-agent-mail--run-search (query opts resolve reject)
  "Execute daemon search or count for QUERY with OPTS plist."
  (let ((limit (plist-get opts :limit))
        (offset (plist-get opts :offset))
        (has-attach (plist-get opts :has-attach))
        (count-only (plist-get opts :count-only)))
    (if (and count-only (null has-attach))
        (romacs-agent-mail--rpc
         "count" (romacs-agent-rpc-object "query" query "utc_offset" (romacs-agent-mail--utc-offset))
         (lambda (res)
           (funcall resolve (romacs-mcp--object "query" query "total" (or (gethash "count" res) 0))))
         reject)
      (let* ((slot (romacs-agent-mail--acquire-slot))
             (params (apply #'romacs-agent-rpc-object
                            "query" query "utc_offset" (romacs-agent-mail--utc-offset)
                            (append (and (integerp slot) (list "replace" slot))
                                    (and (null has-attach) (not count-only)
                                         (list "limit" (+ offset limit)))))))
        (romacs-agent-mail--rpc
         "search" params
         (lambda (res)
           (let ((used (or (and (integerp (gethash "search" res)) (gethash "search" res)) slot)))
             (unwind-protect
                 (pcase-let ((`(,rows . ,total)
                              (romacs-agent-mail--read-search-page
                               (romacs-mail-index-db) res offset (if count-only 0 limit) has-attach)))
                   (if count-only
                       (funcall resolve (romacs-mcp--object "query" query "total" total))
                     (romacs-agent-mail--finish-search
                      query rows total offset limit (gethash "terms" res)
                      (plist-get opts :want-hits) (plist-get opts :show) resolve)))
               (romacs-agent-mail--release-slot used))))
         (lambda (err) (romacs-agent-mail--release-slot slot) (funcall reject err)))))))

(defun romacs-agent-mail--search (arguments)
  "Search, filter, or count mail threads according to ARGUMENTS."
  (require 'romacs-mail)
  (let ((opts (list :limit (max 1 (min 100 (or (romacs-agent-mail--arg arguments "limit") 20)))
                    :offset (max 0 (or (romacs-agent-mail--arg arguments "offset") 0))
                    :has-attach (romacs-agent-mail--bool-arg arguments "has_attachment")
                    :count-only (eq (romacs-agent-mail--bool-arg arguments "count_only") t)
                    :want-hits (not (eq (romacs-agent-mail--bool-arg arguments "hits") :false))
                    :show (eq (romacs-agent-mail--bool-arg arguments "show") t)))
        (need-folders (not (null (romacs-agent-mail--arg arguments "account")))))
    (romacs-agent-mail--defer
     romacs-agent-mail--rpc-timeout
     (lambda (resolve reject)
       (romacs-agent-mail--with-folders
        need-folders
        (lambda (folders)
          (romacs-agent-mail--run-search (romacs-agent-mail--build-query arguments folders) opts resolve reject))
        reject)))))

;;;; mail_contacts

(defun romacs-agent-mail--contacts (arguments)
  "Search known contacts in the mail index by name or address."
  (require 'romacs-mail)
  (let ((query (or (romacs-agent-mail--arg arguments "query") ""))
        (limit (max 1 (min 50 (or (romacs-agent-mail--arg arguments "limit") 20)))))
    (romacs-agent-mail--defer
     romacs-agent-mail--rpc-timeout
     (lambda (resolve reject)
       (romacs-agent-mail--rpc
        "addresses" (romacs-agent-rpc-object "text" query "limit" limit)
        (lambda (res)
          (funcall resolve
                   (romacs-mcp--object
                    "query" query
                    "contacts" (or (and (hash-table-p res) (gethash "addresses" res)) []))))
        reject)))))

;;;; mail_tag

(defun romacs-agent-mail--tag-target (arguments folders)
  "Return `(QUERY . DEFAULT-SHOWN)' for `mail_tag' ARGUMENTS and FOLDERS."
  (let* ((tids (append (romacs-agent-mail--int-list arguments "thread")
                       (romacs-agent-mail--int-list arguments "threads")))
         (mid (romacs-agent-mail--arg arguments "message"))
         (rfc-id (romacs-agent-mail--nonempty-arg arguments "message_id"))
         (has-filter (cl-some (lambda (k) (not (null (romacs-agent-mail--arg arguments k))))
                              '("query" "from" "to" "subject" "text" "tags" "exclude_tags"
                                "folder" "account" "date" "unread" "flagged"))))
    (cond
     (tids (cons (mapconcat (lambda (id) (format "thread:%d" id)) (delete-dups tids) " or ") nil))
     ((integerp mid)
      (let ((resolved (or (romacs-agent-mail--db-message-id (romacs-mail-index-db) mid)
                          (user-error "No indexed message with id %d" mid))))
        (cons (romacs-agent-mail--prefixed "id" resolved) nil)))
     (rfc-id (cons (romacs-agent-mail--prefixed "id" (romacs-agent-mail--strip-angle-brackets rfc-id)) nil))
     (has-filter (cons (romacs-agent-mail--build-query arguments folders) t))
     (t (user-error "Specify target: thread, threads, message, message_id, query, or filter fields")))))

(defun romacs-agent-mail--tag-dry-run (query shown add remove resolve reject)
  "Preview threads matching QUERY for `mail_tag' dry-run without mutating tags."
  (let* ((slot (romacs-agent-mail--acquire-slot))
         (params (apply #'romacs-agent-rpc-object
                        "query" query "utc_offset" (romacs-agent-mail--utc-offset)
                        "limit" 10
                        (and (integerp slot) (list "replace" slot)))))
    (romacs-agent-mail--rpc
     "search" params
     (lambda (res)
       (let ((used (or (and (integerp (gethash "search" res)) (gethash "search" res)) slot)))
         (unwind-protect
             (pcase-let ((`(,rows . ,total)
                          (romacs-agent-mail--read-search-page (romacs-mail-index-db) res 0 10 nil)))
               (funcall resolve
                        (romacs-mcp--object
                         "dry_run" t "query" query "shown" (if shown t :false)
                         "add" (vconcat add) "remove" (vconcat remove)
                         "matching_threads" total
                         "preview" (vconcat (mapcar #'romacs-agent-mail--format-thread rows)))))
           (romacs-agent-mail--release-slot used))))
     (lambda (err) (romacs-agent-mail--release-slot slot) (funcall reject err)))))

(defun romacs-agent-mail--tag (arguments)
  "Apply tag actions or add/remove lists to matching mail, with optional dry-run."
  (require 'romacs-mail)
  (pcase-let* ((`(,add . ,remove) (romacs-agent-mail--action-tags arguments))
               (dry-run (eq (romacs-agent-mail--bool-arg arguments "dry_run") t))
               (shown-arg (romacs-agent-mail--bool-arg arguments "shown"))
               (need-folders (not (null (romacs-agent-mail--arg arguments "account")))))
    (romacs-agent-mail--defer
     romacs-agent-mail--rpc-timeout
     (lambda (resolve reject)
       (romacs-agent-mail--with-folders
        need-folders
        (lambda (folders)
          (pcase-let* ((`(,query . ,default-shown) (romacs-agent-mail--tag-target arguments folders))
                       (shown (if shown-arg (eq shown-arg t) default-shown)))
            (if dry-run
                (romacs-agent-mail--tag-dry-run query shown add remove resolve reject)
              (romacs-agent-mail--rpc
               "tag" (romacs-agent-rpc-object
                      "query" query "shown" (if shown t :false)
                      "utc_offset" (romacs-agent-mail--utc-offset)
                      "add" (vconcat add) "remove" (vconcat remove))
               (lambda (res)
                 (funcall resolve
                          (romacs-mcp--object
                           "messages_changed" (or (and (hash-table-p res) (gethash "messages" res)) 0)
                           "query" query "shown" (if shown t :false)
                           "add" (vconcat add) "remove" (vconcat remove))))
               reject))))
        reject)))))

;;;; mail_draft, mail_send, mail_sync

(defun romacs-agent-mail--fetch-target-message (arguments on-msg on-err)
  "Fetch the target message for reply/forward in ARGUMENTS and pass it to ON-MSG."
  (let* ((mid (romacs-agent-mail--arg arguments "message"))
         (rfc-id (romacs-agent-mail--nonempty-arg arguments "message_id"))
         (tid (romacs-agent-mail--arg arguments "thread")))
    (when (and (null mid) rfc-id)
      (setq mid (or (romacs-agent-mail--db-row-id (romacs-mail-index-db) rfc-id)
                    (user-error "No indexed message with Message-ID %s" rfc-id))))
    (unless (or (integerp mid) (integerp tid))
      (user-error "Specify message, message_id, or thread to reply to or forward"))
    (romacs-agent-mail--rpc
     "show" (if (integerp mid) (romacs-agent-rpc-object "message" mid)
              (romacs-agent-rpc-object "thread" tid))
     (lambda (res)
       (let* ((msgs (and (hash-table-p res) (gethash "messages" res)))
              (msg (and (vectorp msgs) (> (length msgs) 0) (aref msgs (1- (length msgs))))))
         (if msg (funcall on-msg msg) (funcall on-err "Target thread has no messages"))))
     on-err)))

(defun romacs-agent-mail--draft (arguments)
  "Create, list, get, update, or discard a Romacs mail draft buffer."
  (require 'romacs-mail)
  (let ((action (or (romacs-agent-mail--arg arguments "action") "create"))
        (draft-name (romacs-agent-mail--nonempty-arg arguments "draft"))
        (mode (or (romacs-agent-mail--arg arguments "mode") "compose"))
        (show (not (eq (romacs-agent-mail--bool-arg arguments "show") :false))))
    (pcase action
      ("list" (romacs-mcp--object "drafts" (romacs-agent-mail--list-drafts)))
      ("get"
       (unless draft-name (user-error "action \"get\" requires draft buffer name"))
       (romacs-agent-mail--compose-summary (romacs-agent-mail--find-draft-buffer draft-name)))
      ("update"
       (unless draft-name (user-error "action \"update\" requires draft buffer name"))
       (let* ((buf (romacs-agent-mail--find-draft-buffer draft-name))
              (summary (romacs-agent-mail--update-draft buf arguments)))
         (when (eq (romacs-agent-mail--bool-arg arguments "show") t)
           (romacs-agent-mail--show-beside buf))
         summary))
      ("discard"
       (unless draft-name (user-error "action \"discard\" requires draft buffer name"))
       (romacs-agent-mail--discard-draft draft-name))
      ("create"
       (romacs-agent-mail--defer
        romacs-agent-mail--rpc-timeout
        (lambda (resolve reject)
          (cl-flet ((finish (orig-msg)
                      (let* ((buf (romacs-agent-mail--build-compose mode arguments orig-msg))
                             (summary (romacs-agent-mail--compose-summary buf)))
                        (when show (romacs-agent-mail--show-beside buf))
                        (puthash "shown" (if show t :false) summary)
                        (funcall resolve summary))))
            (if (equal mode "compose")
                (finish nil)
              (romacs-agent-mail--fetch-target-message arguments #'finish reject))))))
      (_ (user-error "Unknown mail_draft action %S; expected create, list, get, update, or discard" action)))))

(defun romacs-agent-mail--send-encoded (encoded draft-buf owned-buf dry-run resolve reject)
  "Send ENCODED plist via daemon (or return dry-run) and clean up buffers.
DRAFT-BUF is a caller-owned draft; OWNED-BUF is a transient compose buffer."
  (let ((spool (plist-get encoded :spool))
        (from (plist-get encoded :from))
        (replied-id (plist-get encoded :replied-id))
        (summary (plist-get encoded :summary)))
    (if dry-run
        (progn
          (ignore-errors (delete-file spool))
          (when (and owned-buf (buffer-live-p owned-buf))
            (let ((kill-buffer-query-functions nil)) (kill-buffer owned-buf))
            (remhash "draft" summary))
          (puthash "status" "dry_run" summary)
          (puthash "size_bytes" (plist-get encoded :size) summary)
          (puthash "recipient_policy" (plist-get encoded :policy) summary)
          (funcall resolve summary))
      (romacs-agent-mail--rpc
       "send" (romacs-agent-rpc-object "path" spool "from" from)
       (lambda (res)
         (when (and (stringp replied-id) (not (string-empty-p replied-id)))
           (romacs-mail-tag-message replied-id '("replied") nil))
         (when (buffer-live-p (or owned-buf draft-buf))
           (let ((kill-buffer-query-functions nil)) (kill-buffer (or owned-buf draft-buf))))
         (remhash "draft" summary)
         (puthash "status" "sent" summary)
         (puthash "message_id" (or (and (hash-table-p res) (gethash "message_id" res)) "") summary)
         (funcall resolve summary))
       (lambda (err)
         (when (and owned-buf (buffer-live-p owned-buf))
           (ignore-errors (delete-file spool))
           (let ((kill-buffer-query-functions nil)) (kill-buffer owned-buf)))
         (funcall reject err))))))

(defun romacs-agent-mail--send (arguments)
  "Send a draft buffer or compose/reply/forward and send through `romacs-mail'."
  (require 'romacs-mail)
  (let* ((draft-name (romacs-agent-mail--nonempty-arg arguments "draft"))
         (mode (or (romacs-agent-mail--arg arguments "mode") "compose"))
         (dry-run (eq (romacs-agent-mail--bool-arg arguments "dry_run") t)))
    (romacs-agent-mail--defer
     romacs-agent-mail--long-timeout
     (lambda (resolve reject)
       (if draft-name
           (let* ((buf (romacs-agent-mail--find-draft-buffer draft-name))
                  (encoded (romacs-agent-mail--encode-to-spool buf)))
             (romacs-agent-mail--send-encoded encoded buf nil dry-run resolve reject))
         (cl-flet ((finish (orig-msg)
                     (let ((buf (romacs-agent-mail--build-compose mode arguments orig-msg)))
                       (condition-case err
                           (let ((encoded (romacs-agent-mail--encode-to-spool buf)))
                             (romacs-agent-mail--send-encoded encoded nil buf dry-run resolve reject))
                         ((error quit)
                          (when (buffer-live-p buf)
                            (let ((kill-buffer-query-functions nil)) (kill-buffer buf)))
                          (funcall reject (error-message-string err)))))))
           (if (equal mode "compose")
               (finish nil)
             (romacs-agent-mail--fetch-target-message arguments #'finish reject))))))))

(defun romacs-agent-mail--syncable-accounts ()
  "Return names of configured accounts in `romacs-mail-accounts' with `:imap'."
  (cl-loop for entry in romacs-mail-accounts
           when (plist-get (cdr entry) :imap)
           collect (car entry)))

(defun romacs-agent-mail--sync (arguments)
  "Trigger background IMAP sync or inspect a dry-run sync plan."
  (require 'romacs-mail)
  (let* ((account (romacs-agent-mail--nonempty-arg arguments "account"))
         (dry-run (eq (romacs-agent-mail--bool-arg arguments "dry_run") t))
         (syncable (romacs-agent-mail--syncable-accounts))
         (params (apply #'romacs-agent-rpc-object
                        (append (and account (list "account" account))
                                (and dry-run (list "dry_run" t))))))
    (if (and (null account) (not dry-run) (null syncable))
        (romacs-mcp--object "status" "noop" "account" "all"
                            "syncable_accounts" []
                            "message" "No configured accounts have IMAP sync enabled")
      (romacs-agent-mail--defer
       (if dry-run romacs-agent-mail--long-timeout romacs-agent-mail--rpc-timeout)
       (lambda (resolve reject)
         (romacs-agent-mail--rpc
          "sync" params
          (lambda (res)
            (if dry-run
                (funcall resolve
                         (romacs-mcp--object
                          "dry_run" t
                          "accounts" (or (and (hash-table-p res) (gethash "accounts" res)) [])))
              (funcall resolve
                       (romacs-mcp--object "status" "started" "account" (or account "all")
                                           "syncable_accounts" (vconcat (if account (list account) syncable))))))
          reject))))))

(provide 'romacs-agent-mail-ops)
;;; romacs-agent-mail-ops.el ends here
