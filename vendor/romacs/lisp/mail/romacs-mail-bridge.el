;;; romacs-mail-bridge.el --- Public programmatic interface for Romacs mail -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:
;; Public entry points into the `mail' subsystem for external callers such
;; as `romacs-agent-mail': account maildir resolution, cached folders,
;; body/crypto decoding, and read-only inspection of open mail views.

;;; Code:

(require 'cl-lib)
(require 'romacs-mail)

(declare-function romacs-list-row "romacs-list" ())
(declare-function romacs-mail-show--compute-body-data "romacs-mail-show" (msg))
(declare-function romacs-mail-show-flat "romacs-mail-show" (thread-id &optional keep-unread))
(declare-function romacs-mail-show "romacs-mail-show" (thread-id &optional query))
(declare-function romacs-mail-send-context "romacs-mail-send" (&optional buf))

(defvar romacs-mail--folders)
(defvar romacs-mail-show--thread-id)
(defvar romacs-mail-show--message-id)
(defvar romacs-mail-show--messages)
(defvar romacs-mail-tree--thread-id)
(defvar romacs-mail-tree--filter)
(defvar romacs-mail-tree--query)
(defvar romacs-mail-tree--by-id)
(defvar romacs-mail-search--query)
(defvar romacs-mail-search--filter)
(defvar romacs-mail-compose-minor-mode)

(defun romacs-mail-account-maildir (name maildir &optional root)
  "Return normalized MAILDIR path for account NAME relative to ROOT."
  (romacs-mail--normalize-maildir name maildir (or root romacs-mail-root)))

(defun romacs-mail-known-folders ()
  "Return cached daemon mail folders list, or nil when not fetched yet."
  (and (boundp 'romacs-mail--folders) romacs-mail--folders))

(defun romacs-mail-decode-body (msg)
  "Return (:text :sig-status :sig-info) for daemon `show' message MSG."
  (require 'romacs-mail-show)
  (romacs-mail-show--compute-body-data msg))

(defun romacs-mail-view-context (buffer)
  "Return a read-only plist describing mail BUFFER, or nil if not a mail view."
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (cond
       ((derived-mode-p 'romacs-mail-show-mode)
        (let* ((msg (or (get-text-property (point) 'romacs-mail-message)
                        (car (last romacs-mail-show--messages))))
               (mid (or romacs-mail-show--message-id
                        (and (hash-table-p msg) (gethash "id" msg)))))
          (list :kind "show" :buffer (buffer-name buffer)
                :thread romacs-mail-show--thread-id :message mid
                :subject (and (hash-table-p msg) (gethash "subject" msg))
                :from (and (hash-table-p msg) (gethash "from" msg)))))
       ((derived-mode-p 'romacs-mail-tree-mode)
        (let* ((mid (get-text-property (pos-bol) 'romacs-list-id))
               (row (and mid romacs-mail-tree--by-id (gethash mid romacs-mail-tree--by-id))))
          (list :kind "tree" :buffer (buffer-name buffer)
                :thread romacs-mail-tree--thread-id :message mid
                :subject (and (hash-table-p row) (gethash "subject" row))
                :filter romacs-mail-tree--filter :query romacs-mail-tree--query)))
       ((derived-mode-p 'romacs-mail-search-mode)
        (let* ((row (ignore-errors (romacs-list-row)))
               (cells (and row (plist-get row :cells)))
               (meta (and (vectorp cells) (>= (length cells) 7) (aref cells 6))))
          (list :kind "search" :buffer (buffer-name buffer)
                :query romacs-mail-search--query :filter romacs-mail-search--filter
                :thread (plist-get meta :id) :subject (plist-get meta :subject))))
       ((derived-mode-p 'romacs-mail-home-mode)
        (list :kind "home" :buffer (buffer-name buffer)))
       ((bound-and-true-p romacs-mail-compose-minor-mode)
        (romacs-mail-send-context buffer))))))

(defun romacs-mail-find-view-buffer (thread-id &optional message-id)
  "Find a live mail view buffer displaying THREAD-ID or MESSAGE-ID, or nil."
  (cl-find-if
   (lambda (buf)
     (when-let* ((ctx (romacs-mail-view-context buf))
                 ((member (plist-get ctx :kind) '("show" "tree"))))
       (or (and thread-id (eql (plist-get ctx :thread) thread-id))
           (and message-id (eql (plist-get ctx :message) message-id)))))
   (buffer-list)))

(defun romacs-mail-open-thread-buffer (thread-id &optional query keep-unread)
  "Open THREAD-ID in a mail view buffer without changing windows, returning it.
QUERY marks matches in tree view; KEEP-UNREAD leaves unread messages unread."
  (require 'romacs-mail-show)
  (save-window-excursion
    (if keep-unread
        (romacs-mail-show-flat thread-id t)
      (romacs-mail-show thread-id query))
    (current-buffer)))

(provide 'romacs-mail-bridge)
;;; romacs-mail-bridge.el ends here
