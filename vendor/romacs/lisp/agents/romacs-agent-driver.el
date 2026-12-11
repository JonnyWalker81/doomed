;;; romacs-agent-driver.el --- Shared helpers for harness drivers -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Pure wire, approval, mode, and image helpers shared by harness drivers
;; (`romacs-agent-claude', `romacs-agent-codex', `romacs-agent-agy', and
;; future harnesses).

;;; Code:

(require 'cl-lib)
(require 'romacs-agent-record)
(require 'romacs-mcp)

;;; JSON-RPC wire helpers

(defun romacs-agent-driver-rpc-request (method number params &optional version)
  "Build a JSON-RPC request for METHOD with PARAMS, keyed by NUMBER.
When VERSION is non-nil (e.g. \"2.0\"), include a \"jsonrpc\" field."
  (let ((obj (romacs-mcp--object "id" (format "%s:%d" method number)
                                 "method" method "params" params)))
    (when version (puthash "jsonrpc" version obj))
    obj))

(defun romacs-agent-driver-rpc-notification (method params &optional version)
  "Build a JSON-RPC notification for METHOD with PARAMS.
When VERSION is non-nil (e.g. \"2.0\"), include a \"jsonrpc\" field."
  (let ((obj (romacs-mcp--object "method" method "params" params)))
    (when version (puthash "jsonrpc" version obj))
    obj))

(defun romacs-agent-driver-rpc-method (id)
  "Return the method name carried by request ID (\"METHOD:NUMBER\"), or nil."
  (and (stringp id) (string-match "\\`\\([^:]+\\):[0-9]+\\'" id) (match-string 1 id)))

(defun romacs-agent-driver-rpc-error (object)
  "Return the error message of JSON-RPC OBJECT, or nil."
  (let ((err (romacs-agent--value (gethash "error" object))))
    (cond ((hash-table-p err) (or (romacs-agent--value (gethash "message" err)) "error"))
          ((stringp err) err))))

(defun romacs-agent-driver-rpc-error-code (object)
  "Return the integer error code of JSON-RPC OBJECT, or nil."
  (let ((err (romacs-agent--value (gethash "error" object))))
    (and (hash-table-p err) (integerp (gethash "code" err)) (gethash "code" err))))

(defun romacs-agent-driver-rpc-refuse (id method &optional version)
  "Build a JSON-RPC -32601 refusal response for server request ID and METHOD.
When VERSION is non-nil, include a \"jsonrpc\" field."
  (let ((obj (romacs-mcp--object
              "id" id
              "error" (romacs-mcp--object "code" -32601
                                          "message" (format "Romacs does not answer %s" method)))))
    (when version (puthash "jsonrpc" version obj))
    obj))

;;; Approvals, owed lines, and modes

(defun romacs-agent-driver-approval-id (run wire)
  "Return the approval handle for WIRE request id in RUN."
  (format "%s:%s" (or run 0) wire))

(defun romacs-agent-driver-paid (owed test)
  "Return a handshake event dropping the first element of OWED matching TEST."
  (when-let* ((done (cl-find-if test owed)))
    (list (list :type 'handshake :state (list :owed (remove done owed))))))

(defun romacs-agent-driver-mode-kind (modes mode)
  "Look up canonical mode kind for MODE in static MODES table."
  (and (stringp mode) (listp modes) (plist-get (cdr (assoc mode modes)) :kind)))

;;; Images

(defun romacs-agent-driver--sniff-image-mime (file)
  "Sniff image MIME type from FILE's leading magic bytes, or nil."
  (when (and (stringp file) (file-readable-p file) (not (file-directory-p file)))
    (ignore-errors
      (with-temp-buffer
        (set-buffer-multibyte nil)
        (insert-file-contents-literally file nil 0 12)
        (let ((bytes (buffer-string)))
          (cond
           ((string-prefix-p "\x89PNG\r\n\x1a\n" bytes) "image/png")
           ((string-prefix-p "\xff\xd8\xff" bytes) "image/jpeg")
           ((or (string-prefix-p "GIF87a" bytes) (string-prefix-p "GIF89a" bytes)) "image/gif")
           ((and (>= (length bytes) 12)
                 (string-prefix-p "RIFF" bytes)
                 (equal (substring bytes 8 12) "WEBP"))
            "image/webp")))))))

(defun romacs-agent-driver-image-mime (file)
  "Return the MIME media type for image FILE.
Sniffs leading magic bytes when FILE is readable, falling back to extension."
  (or (romacs-agent-driver--sniff-image-mime file)
      (pcase (downcase (or (file-name-extension file) ""))
        ((or "jpg" "jpeg") "image/jpeg")
        ("gif" "image/gif")
        ("webp" "image/webp")
        (_ "image/png"))))

(defun romacs-agent-driver-image-base64 (file)
  "Read image FILE literally and return its base64 encoding without line breaks."
  (with-temp-buffer
    (set-buffer-multibyte nil)
    (insert-file-contents-literally file)
    (base64-encode-region (point-min) (point-max) t)
    (buffer-string)))

(provide 'romacs-agent-driver)
;;; romacs-agent-driver.el ends here
