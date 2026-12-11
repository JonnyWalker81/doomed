;;; romacs-agent-mail-read.el --- Read and attachment handlers for agent mail -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; `mail_read' (messages and reply-tree modes with snippets, in-thread word
;; filtering, and unread filtering) and `mail_attachment' (MIME part
;; extraction with optional inline text) for `romacs-agent-mail'.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-mcp)
(require 'romacs-agent-mail-query)
(require 'romacs-agent-mail-compose)
(require 'romacs-agent-mail-ops)

(declare-function romacs-agent-rpc-object "romacs-agent-rpc" (&rest pairs))
(declare-function romacs-mail-index-db "romacs-mail" ())
(declare-function romacs-mail-find-view-buffer "romacs-mail-bridge" (thread-id &optional message-id))
(declare-function romacs-mail-open-thread-buffer "romacs-mail-bridge" (thread-id &optional query keep-unread))

(defvar romacs-mail-snippets-functions)

(defconst romacs-agent-mail--total-body-budget 60000
  "Maximum total body characters across all messages in one `mail_read' reply.")

(defconst romacs-agent-mail--snippet-wait 0.4
  "Maximum seconds `mail_read' tree mode waits for the daemon's `snippets' event.")

(defun romacs-agent-mail--resolve-read-target (arguments)
  "Return (:thread TID :message MID) from ARGUMENTS or the visible mail buffer."
  (let* ((tid (romacs-agent-mail--arg arguments "thread"))
         (mid (romacs-agent-mail--arg arguments "message"))
         (rfc-id (romacs-agent-mail--nonempty-arg arguments "message_id")))
    (when (and (null mid) rfc-id)
      (setq mid (or (romacs-agent-mail--db-row-id (romacs-mail-index-db) rfc-id)
                    (user-error "No indexed message with Message-ID %s" rfc-id))))
    (when (and (null tid) (null mid))
      (let* ((ctx (romacs-agent-mail--live-context))
             (active (and ctx (gethash "active" ctx))))
        (when (hash-table-p active)
          (let ((ct (gethash "thread" active))
                (cm (gethash "message" active)))
            (when (integerp ct) (setq tid ct))
            (when (and (null tid) (integerp cm)) (setq mid cm))))))
    (unless (or (integerp tid) (integerp mid))
      (user-error "Specify thread, message, or message_id (or open a mail view first)"))
    (list :thread tid :message mid)))

(defun romacs-agent-mail--show-read-ui (tid mid query)
  "Open TID or MID in a Romacs mail view beside the user without marking read."
  (require 'romacs-mail-bridge)
  (when (integerp tid)
    (let ((buf (or (romacs-mail-find-view-buffer tid mid)
                   (romacs-mail-open-thread-buffer tid query t))))
      (when (buffer-live-p buf)
        (romacs-agent-mail--show-beside buf)))))

(defun romacs-agent-mail--row-unread-p (row)
  "Return non-nil when message or tree ROW carries the `unread' tag."
  (let ((tags (gethash "tags" row)))
    (and (vectorp tags) (seq-contains-p tags "unread" #'equal))))

(defun romacs-agent-mail--slice-messages (msgs unread-only match-ids offset limit)
  "Filter MSGS by UNREAD-ONLY and MATCH-IDS, then return `(SLICE . TOTAL)'."
  (let* ((filtered
          (cl-loop for m in msgs
                   when (and (or (null match-ids) (gethash (gethash "id" m) match-ids))
                             (or (not unread-only) (romacs-agent-mail--row-unread-p m)))
                   collect m))
         (total (length filtered))
         (tail (if (< offset total) (nthcdr offset filtered) nil)))
    (cons (take limit tail) total)))

(defun romacs-agent-mail--format-message-slice (slice max-body decrypt)
  "Format message SLICE within per-message MAX-BODY and total output budget."
  (let ((budget romacs-agent-mail--total-body-budget)
        (out nil))
    (dolist (m slice)
      (let* ((cap (max 1 (min max-body budget)))
             (formatted (romacs-agent-mail--format-message m cap decrypt)))
        (setq budget (max 0 (- budget (length (gethash "body" formatted)))))
        (push formatted out)))
    (vconcat (nreverse out))))

(defun romacs-agent-mail--apply-snippets (rows snippets)
  "Populate empty `snippet' fields in ROWS from daemon SNIPPETS hash table."
  (when (hash-table-p snippets)
    (let ((by-id (make-hash-table :test #'eql)))
      (dolist (row rows) (puthash (gethash "id" row) row by-id))
      (maphash (lambda (id text)
                 (when-let* ((row (gethash (if (stringp id) (string-to-number id) id) by-id)))
                   (when (stringp text) (puthash "snippet" text row))))
               snippets))))

(defun romacs-agent-mail--tree-reply (tid rows res match-map only-matches unread-only offset limit)
  "Format a `mail_read' tree response for TID from ROWS, RES, and MATCH-MAP."
  (let* ((kept (cl-loop for r in rows
                        when (and (or (not only-matches) (gethash (gethash "id" r) match-map))
                                  (or (not unread-only) (romacs-agent-mail--row-unread-p r)))
                        collect r))
         (total (length kept))
         (slice (take limit (if (< offset total) (nthcdr offset kept) nil))))
    (romacs-mcp--object
     "mode" "tree" "thread" tid "total" total "offset" offset "limit" limit
     "next_offset" (if (< (+ offset (length slice)) total) (+ offset (length slice)) :null)
     "truncated" (if (eq (gethash "truncated" res) t) t :false)
     "rows" (vconcat (mapcar (lambda (r) (romacs-agent-mail--format-tree-row r match-map)) slice)))))

(defun romacs-agent-mail--await-snippets (tid rows on-ready)
  "Wait briefly for daemon `snippets' event for TID, merge into ROWS,
and call ON-READY."
  (if (or (null rows)
          (cl-some (lambda (r) (let ((s (gethash "snippet" r))) (and (stringp s) (not (string-empty-p s)))))
                   rows))
      (funcall on-ready)
    (let ((done nil) (timer nil) (hook-fn nil))
      (cl-flet ((finish ()
                  (unless done
                    (setq done t)
                    (when timer (cancel-timer timer) (setq timer nil))
                    (remove-hook 'romacs-mail-snippets-functions hook-fn)
                    (funcall on-ready))))
        (setq hook-fn (lambda (params)
                        (when (and (hash-table-p params) (eql (gethash "thread" params) tid))
                          (romacs-agent-mail--apply-snippets rows (gethash "snippets" params))
                          (finish))))
        (add-hook 'romacs-mail-snippets-functions hook-fn)
        (setq timer (run-at-time romacs-agent-mail--snippet-wait nil #'finish))))))

(defun romacs-agent-mail--read-tree (tid arguments opts resolve reject)
  "Handle `mail_read' in `tree' mode for thread TID with OPTS."
  (let* ((query (romacs-agent-mail--nonempty-arg arguments "query"))
         (words (plist-get opts :words))
         (unread-only (plist-get opts :unread-only))
         (limit (max 1 (min 200 (or (romacs-agent-mail--arg arguments "limit") 50))))
         (offset (plist-get opts :offset))
         (params (if query
                     (romacs-agent-rpc-object "thread" tid "query" query
                                              "utc_offset" (romacs-agent-mail--utc-offset))
                   (romacs-agent-rpc-object "thread" tid))))
    (romacs-agent-mail--rpc
     "tree" params
     (lambda (res)
       (let ((rows (append (or (gethash "rows" res) []) nil))
             (qmatches (gethash "matches" res)))
         (romacs-agent-mail--await-snippets
          tid rows
          (lambda ()
            (if words
                (romacs-agent-mail--rpc
                 "filter" (romacs-agent-rpc-object "thread" tid "words" (vconcat words))
                 (lambda (fres)
                   (let ((map (make-hash-table :test #'eql)))
                     (seq-doseq (m (or (gethash "matches" fres) [])) (puthash (gethash "id" m) m map))
                     (funcall resolve (romacs-agent-mail--tree-reply
                                       tid rows res map t unread-only offset limit))))
                 reject)
              (let ((map (when (vectorp qmatches)
                           (let ((tbl (make-hash-table :test #'eql)))
                             (seq-doseq (id qmatches) (puthash id t tbl))
                             tbl))))
                (funcall resolve (romacs-agent-mail--tree-reply
                                  tid rows res map nil unread-only offset limit))))))))
     reject)))

(defun romacs-agent-mail--read-messages (tid mid opts resolve reject)
  "Handle `mail_read' in `messages' mode for TID or MID with OPTS plist."
  (let ((params (if (integerp mid)
                    (romacs-agent-rpc-object "message" mid)
                  (romacs-agent-rpc-object "thread" tid)))
        (words (plist-get opts :words)))
    (romacs-agent-mail--rpc
     "show" params
     (lambda (res)
       (let ((msgs (append (or (gethash "messages" res) []) nil)))
         (cl-flet ((answer (match-ids)
                     (pcase-let* ((offset (plist-get opts :offset))
                                  (limit (plist-get opts :limit))
                                  (`(,slice . ,total)
                                   (romacs-agent-mail--slice-messages
                                    msgs (plist-get opts :unread-only) match-ids offset limit))
                                  (cap (max 1 (or (plist-get opts :max-body)
                                                    (if (= (length slice) 1) 32000 8000)))))
                       (funcall resolve
                                (romacs-mcp--object
                                 "mode" "messages" "thread" (or tid :null)
                                 "total" total "offset" offset "limit" limit
                                 "next_offset" (if (< (+ offset (length slice)) total)
                                                   (+ offset (length slice)) :null)
                                 "messages" (romacs-agent-mail--format-message-slice
                                             slice cap (plist-get opts :decrypt)))))))
           (if (and words (integerp tid))
               (romacs-agent-mail--rpc
                "filter" (romacs-agent-rpc-object "thread" tid "words" (vconcat words))
                (lambda (fres)
                  (let ((ids (make-hash-table :test #'eql)))
                    (seq-doseq (m (or (gethash "matches" fres) [])) (puthash (gethash "id" m) t ids))
                    (answer ids)))
                reject)
             (answer nil)))))
     reject)))

(defun romacs-agent-mail--read (arguments)
  "Read messages or reply tree of a mail thread or single message."
  (require 'romacs-mail)
  (let* ((mode (or (romacs-agent-mail--arg arguments "mode") "messages"))
         (filter (romacs-agent-mail--arg arguments "filter"))
         (opts (list :words (and (stringp filter) (split-string filter nil t))
                     :unread-only (eq (romacs-agent-mail--bool-arg arguments "unread_only") t)
                     :decrypt (not (eq (romacs-agent-mail--bool-arg arguments "decrypt") :false))
                     :limit (max 1 (min 100 (or (romacs-agent-mail--arg arguments "limit") 20)))
                     :offset (max 0 (or (romacs-agent-mail--arg arguments "offset") 0))
                     :max-body (romacs-agent-mail--arg arguments "max_body_chars")))
         (show (eq (romacs-agent-mail--bool-arg arguments "show") t)))
    (unless (member mode '("messages" "tree"))
      (user-error "mode must be \"messages\" or \"tree\""))
    (romacs-agent-mail--defer
     romacs-agent-mail--rpc-timeout
     (lambda (resolve reject)
       (let* ((target (romacs-agent-mail--resolve-read-target arguments))
              (tid (plist-get target :thread))
              (mid (plist-get target :message)))
         (when show (romacs-agent-mail--show-read-ui tid mid (romacs-agent-mail--arg arguments "query")))
         (if (equal mode "tree")
             (if (integerp tid)
                 (romacs-agent-mail--read-tree tid arguments opts resolve reject)
               (funcall reject "tree mode requires a thread id"))
           (romacs-agent-mail--read-messages tid mid opts resolve reject)))))))

;;;; mail_attachment

(defun romacs-agent-mail--pick-attachment (atts part name)
  "Select attachment hash table from vector ATTS by PART number or NAME."
  (let ((items (and (vectorp atts) (append atts nil))))
    (unless items (user-error "Message has no attachments"))
    (cond
     ((integerp part)
      (or (cl-find part items :key (lambda (a) (gethash "part" a)))
          (user-error "No attachment part %d; available: %s"
                      part (mapconcat (lambda (a) (format "%s (%s)" (gethash "part" a) (gethash "name" a)))
                                      items ", "))))
     ((and (stringp name) (not (string-empty-p name)))
      (or (cl-find name items :key (lambda (a) (gethash "name" a)) :test #'equal)
          (cl-find (downcase name) items :key (lambda (a) (downcase (or (gethash "name" a) ""))) :test #'equal)
          (user-error "No attachment named %S; available: %s"
                      name (mapconcat (lambda (a) (or (gethash "name" a) "")) items ", "))))
     ((null (cdr items)) (car items))
     (t (user-error "Message has %d attachments; specify part or name (%s)"
                    (length items) (mapconcat (lambda (a) (format "%s: %s" (gethash "part" a) (gethash "name" a)))
                                              items ", "))))))

(defun romacs-agent-mail--text-mime-p (ctype)
  "Return non-nil when MIME content type CTYPE is safely readable as UTF-8 text."
  (let ((low (downcase (or ctype ""))))
    (or (string-prefix-p "text/" low)
        (member low '("application/json" "application/xml" "application/javascript"
                      "application/x-sh" "message/rfc822")))))

(defun romacs-agent-mail--read-file-text (path max-chars)
  "Read UTF-8 text from PATH up to MAX-CHARS; return (TEXT . TRUNCATED)."
  (with-temp-buffer
    (insert-file-contents path)
    (let* ((full (replace-regexp-in-string "\r\n?" "\n" (buffer-string) t t))
           (trunc (> (length full) max-chars)))
      (cons (if trunc (substring full 0 max-chars) full) trunc))))

(defun romacs-agent-mail--attachment-result (msg-id att path save-to inc-text max-chars)
  "Build `mail_attachment' JSON reply for ATT at PATH, copying to SAVE-TO if set."
  (let* ((att-part (gethash "part" att))
         (att-name (or (gethash "name" att) (format "part-%s" att-part)))
         (ctype (or (gethash "type" att) "application/octet-stream"))
         (saved (when save-to
                  (let* ((dest (expand-file-name save-to))
                         (target (if (file-directory-p dest) (expand-file-name att-name dest) dest)))
                    (make-directory (file-name-directory target) t)
                    (copy-file path target t)
                    target)))
         (obj (romacs-mcp--object
               "message" msg-id "part" att-part "name" att-name "type" ctype
               "size" (or (gethash "size" att) :null)
               "path" (or saved path) "temp_path" path)))
    (when (or (eq inc-text t) (and (null inc-text) (romacs-agent-mail--text-mime-p ctype)))
      (pcase-let ((`(,txt . ,trunc) (romacs-agent-mail--read-file-text path max-chars)))
        (puthash "text" txt obj)
        (puthash "text_truncated" (if trunc t :false) obj)))
    obj))

(defun romacs-agent-mail--attachment (arguments)
  "Extract an attachment from a message, optionally copying and returning text."
  (require 'romacs-mail)
  (let ((mid (romacs-agent-mail--arg arguments "message"))
        (rfc-id (romacs-agent-mail--nonempty-arg arguments "message_id"))
        (part (romacs-agent-mail--arg arguments "part"))
        (name (romacs-agent-mail--arg arguments "name"))
        (save-to (romacs-agent-mail--nonempty-arg arguments "save_to"))
        (inc-text (romacs-agent-mail--bool-arg arguments "include_text"))
        (max-chars (max 1 (min 65536 (or (romacs-agent-mail--arg arguments "max_chars") 16000)))))
    (romacs-agent-mail--defer
     romacs-agent-mail--rpc-timeout
     (lambda (resolve reject)
       (let ((msg-id (or mid (and rfc-id (romacs-agent-mail--db-row-id (romacs-mail-index-db) rfc-id)))))
         (unless (integerp msg-id)
           (user-error "Specify message (integer id) or an indexed message_id"))
         (romacs-agent-mail--rpc
          "show" (romacs-agent-rpc-object "message" msg-id)
          (lambda (res)
            (let* ((msgs (gethash "messages" res))
                   (msg (and (vectorp msgs) (> (length msgs) 0) (aref msgs 0)))
                   (att (romacs-agent-mail--pick-attachment (and msg (gethash "attachments" msg)) part name)))
              (romacs-agent-mail--rpc
               "part" (romacs-agent-rpc-object "message" msg-id "part" (gethash "part" att))
               (lambda (pres)
                 (let ((path (or (gethash "path" pres) (error "Daemon returned no part path"))))
                   (funcall resolve
                            (romacs-agent-mail--attachment-result
                             msg-id att path save-to inc-text max-chars))))
               reject)))
          reject))))))

(provide 'romacs-agent-mail-read)
;;; romacs-agent-mail-read.el ends here
