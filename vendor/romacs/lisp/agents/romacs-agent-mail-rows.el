;;; romacs-agent-mail-rows.el --- Chat rows for the mail MCP tools -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Text-only chat row renderers for the `mail_*' MCP tools registered by
;; `romacs-agent-mail.el'.  Loaded lazily when `romacs-agent-rows' loads,
;; and never loads `romacs-mail'.

;;; Code:

(require 'cl-lib)
(require 'romacs-agent-rows)

(defun romacs-agent-mail-rows--in (input key)
  "Return INPUT field KEY when INPUT is a hash table."
  (and (hash-table-p input) (gethash key input)))

(defun romacs-agent-mail-rows--out (output key)
  "Return OUTPUT JSON object field KEY, or nil."
  (when-let* ((rec (romacs-agent-rows--json output)))
    (gethash key rec)))

(defun romacs-agent-mail-rows--count (n one &optional many)
  "Format integer N with singular ONE or plural MANY."
  (format "%d %s" (or n 0) (if (eql n 1) one (or many (concat one "s")))))

(defun romacs-agent-mail-rows--search-row (input)
  "Format starting row for `mail_search' INPUT."
  (let ((q (or (romacs-agent-mail-rows--in input "query")
               (romacs-agent-mail-rows--in input "from")
               (romacs-agent-mail-rows--in input "subject")
               (romacs-agent-mail-rows--in input "text")
               (and (eq (romacs-agent-mail-rows--in input "unread") t) "unread")
               "*")))
    (format "search mail · %s" (truncate-string-to-width (format "%s" q) 56 nil nil "…"))))

(defun romacs-agent-mail-rows--search-ended (input output)
  "Format ended row for `mail_search' INPUT and OUTPUT."
  (let ((total (romacs-agent-mail-rows--out output "total"))
        (q (or (romacs-agent-mail-rows--out output "query")
               (romacs-agent-mail-rows--in input "query") "*")))
    (concat "search mail"
            (romacs-agent-rows--dim (format " · %s · %s"
                                            (truncate-string-to-width (format "%s" q) 44 nil nil "…")
                                            (romacs-agent-mail-rows--count total "thread"))))))

(defun romacs-agent-mail-rows--read-row (input)
  "Format starting row for `mail_read' INPUT."
  (let ((tid (romacs-agent-mail-rows--in input "thread"))
        (mid (romacs-agent-mail-rows--in input "message")))
    (cond (tid (format "read thread %s" tid))
          (mid (format "read message %s" mid))
          (t "read current mail"))))

(defun romacs-agent-mail-rows--read-ended (_input output)
  "Format ended row for `mail_read' OUTPUT."
  (let* ((msgs (romacs-agent-mail-rows--out output "messages"))
         (rows (romacs-agent-mail-rows--out output "rows"))
         (vec (or (and (vectorp msgs) msgs) (and (vectorp rows) rows)))
         (subj (and vec (> (length vec) 0) (gethash "subject" (aref vec 0)))))
    (concat "read mail"
            (romacs-agent-rows--dim
             (concat " · " (romacs-agent-mail-rows--count (length vec) "message")
                     (if (and (stringp subj) (not (string-empty-p subj)))
                         (concat " · " (truncate-string-to-width subj 42 nil nil "…"))
                       ""))))))

(defun romacs-agent-mail-rows--tag-row (input)
  "Format starting row for `mail_tag' INPUT."
  (let ((act (romacs-agent-mail-rows--in input "action"))
        (dry (eq (romacs-agent-mail-rows--in input "dry_run") t)))
    (format "%s mail%s" (if dry "preview tag" "tag")
            (if (stringp act) (concat " · " act) ""))))

(defun romacs-agent-mail-rows--tag-ended (_input output)
  "Format ended row for `mail_tag' OUTPUT."
  (let ((dry (eq (romacs-agent-mail-rows--out output "dry_run") t))
        (n (or (romacs-agent-mail-rows--out output "messages_changed")
               (romacs-agent-mail-rows--out output "matching_threads") 0)))
    (concat (if dry "preview tag" "tagged mail")
            (romacs-agent-rows--dim
             (format " · %s" (romacs-agent-mail-rows--count n (if dry "thread" "message")))))))

(defun romacs-agent-mail-rows--compose-row (verb input)
  "Format starting row for VERB (`draft' or `send') from INPUT."
  (let ((mode (or (romacs-agent-mail-rows--in input "mode")
                  (and (romacs-agent-mail-rows--in input "draft") "draft")
                  "compose"))
        (to (romacs-agent-mail-rows--in input "to"))
        (subj (romacs-agent-mail-rows--in input "subject")))
    (concat verb " mail"
            (romacs-agent-rows--dim
             (concat " · " mode
                     (when (stringp to) (concat " · " (truncate-string-to-width to 28 nil nil "…")))
                     (when (stringp subj) (concat " · " (truncate-string-to-width subj 32 nil nil "…"))))))))

(defun romacs-agent-mail-rows--draft-row (input)
  "Format starting row for `mail_draft' INPUT."
  (let ((act (romacs-agent-mail-rows--in input "action"))
        (draft (romacs-agent-mail-rows--in input "draft")))
    (if (and (stringp act) (not (equal act "create")))
        (concat "draft " act
                (when (stringp draft) (romacs-agent-rows--dim (concat " · " draft))))
      (romacs-agent-mail-rows--compose-row "draft" input))))

(defun romacs-agent-mail-rows--draft-ended (input output)
  "Format ended row for `mail_draft' INPUT and OUTPUT."
  (let ((act (or (romacs-agent-mail-rows--in input "action") "create")))
    (pcase act
      ("list"
       (let ((ds (romacs-agent-mail-rows--out output "drafts")))
         (concat "drafts" (romacs-agent-rows--dim (format " · %s" (romacs-agent-mail-rows--count
                                                                   (and (vectorp ds) (length ds)) "draft"))))))
      ("discard" (concat "discarded draft"
                         (if-let* ((d (romacs-agent-mail-rows--out output "draft")))
                             (romacs-agent-rows--dim (concat " · " d)) "")))
      ("update" (concat "updated draft"
                        (if-let* ((d (romacs-agent-mail-rows--out output "draft")))
                            (romacs-agent-rows--dim (concat " · " d)) "")))
      (_ (concat "drafted mail"
                 (if-let* ((d (romacs-agent-mail-rows--out output "draft")))
                     (romacs-agent-rows--dim (concat " · " d)) ""))))))

(defun romacs-agent-mail-rows--send-ended (input output)
  "Format ended row for `mail_send' INPUT and OUTPUT."
  (let ((status (or (romacs-agent-mail-rows--out output "status") "sent"))
        (to (or (romacs-agent-mail-rows--out output "to") (romacs-agent-mail-rows--in input "to")))
        (subj (or (romacs-agent-mail-rows--out output "subject") (romacs-agent-mail-rows--in input "subject"))))
    (concat (if (equal status "dry_run") "dry-run send" "sent mail")
            (romacs-agent-rows--dim
             (concat (when (stringp to) (concat " · " (truncate-string-to-width to 28 nil nil "…")))
                     (when (stringp subj) (concat " · " (truncate-string-to-width subj 36 nil nil "…"))))))))

(defun romacs-agent-mail-rows--status-ended (_input output)
  "Format ended row for `mail_status' OUTPUT."
  (let* ((idx (romacs-agent-mail-rows--out output "index"))
         (threads (and (hash-table-p idx) (gethash "threads" idx))))
    (concat "mail status"
            (if (integerp threads)
                (romacs-agent-rows--dim (format " · %s" (romacs-agent-mail-rows--count threads "thread")))
              ""))))

(defun romacs-agent-mail-rows--attachment-ended (_input output)
  "Format ended row for `mail_attachment' OUTPUT."
  (concat "extracted attachment"
          (if-let* ((p (romacs-agent-mail-rows--out output "path")))
              (romacs-agent-rows--dim (concat " · " (file-name-nondirectory p)))
            "")))

(defun romacs-agent-mail-rows--contacts-ended (_input output)
  "Format ended row for `mail_contacts' OUTPUT."
  (let ((cs (romacs-agent-mail-rows--out output "contacts")))
    (concat "contacts"
            (romacs-agent-rows--dim
             (format " · %s" (romacs-agent-mail-rows--count (and (vectorp cs) (length cs)) "contact"))))))

(defun romacs-agent-mail-rows--define ()
  "Register text-only chat row renderers for all `mail_*' MCP tools."
  (romacs-agent-rows-define "mail_status" :row (lambda (_in) "check mail status")
                            :ended #'romacs-agent-mail-rows--status-ended)
  (romacs-agent-rows-define "mail_search" :row #'romacs-agent-mail-rows--search-row
                            :ended #'romacs-agent-mail-rows--search-ended)
  (romacs-agent-rows-define "mail_read" :row #'romacs-agent-mail-rows--read-row
                            :ended #'romacs-agent-mail-rows--read-ended)
  (romacs-agent-rows-define "mail_attachment"
                            :row (lambda (in) (format "extract attachment%s"
                                                      (if-let* ((n (romacs-agent-mail-rows--in in "name")))
                                                          (concat " · " n) "")))
                            :ended #'romacs-agent-mail-rows--attachment-ended)
  (romacs-agent-rows-define "mail_contacts"
                            :row (lambda (in) (format "find contacts · %s"
                                                      (or (romacs-agent-mail-rows--in in "query") "")))
                            :ended #'romacs-agent-mail-rows--contacts-ended)
  (romacs-agent-rows-define "mail_tag" :row #'romacs-agent-mail-rows--tag-row
                            :ended #'romacs-agent-mail-rows--tag-ended)
  (romacs-agent-mail-rows--define-draft-send))

(defun romacs-agent-mail-rows--define-draft-send ()
  "Register row renderers for `mail_draft', `mail_send', and `mail_sync'."
  (romacs-agent-rows-define "mail_draft"
                            :row #'romacs-agent-mail-rows--draft-row
                            :ended #'romacs-agent-mail-rows--draft-ended)
  (romacs-agent-rows-define "mail_send"
                            :row (lambda (in) (romacs-agent-mail-rows--compose-row "send" in))
                            :ended #'romacs-agent-mail-rows--send-ended)
  (romacs-agent-rows-define "mail_sync"
                            :row (lambda (in) (format "sync mail%s"
                                                      (if-let* ((a (romacs-agent-mail-rows--in in "account")))
                                                          (concat " · " a) "")))
                            :ended (lambda (in out)
                                     (cond ((eq (romacs-agent-mail-rows--in in "dry_run") t) "mail sync dry-run")
                                           ((equal (romacs-agent-mail-rows--out out "status") "noop") "mail sync noop")
                                           (t "started mail sync")))))

(romacs-agent-mail-rows--define)

(provide 'romacs-agent-mail-rows)

;;;###autoload (with-eval-after-load 'romacs-agent-rows (require 'romacs-agent-mail-rows))

;;; romacs-agent-mail-rows.el ends here
