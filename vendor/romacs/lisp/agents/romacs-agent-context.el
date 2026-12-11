;;; romacs-agent-context.el --- Live context registry for agent sessions -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Leaf registry of live, read-only context providers for agent sessions.
;; Domain bridges register synchronous 0-argument snapshot functions via
;; `romacs-agent-register-context-provider' (stored in
;; `romacs-agent-context-providers').  Each provider returns nil when its
;; domain has nothing active to report, or a small JSON-serializable plist
;; or value, and must never force-load unloaded subsystems.  The
;; `romacs_context' MCP tool collects active snapshots into one JSON object.

;;; Code:
(require 'cl-lib)
(require 'romacs-mcp)

(defvar romacs-agent-context-providers nil
  "Alist of (NAME . FUNCTION) synchronous live context snapshot providers.
NAME is a lowercase domain string (such as \"gnosis\") and FUNCTION is a
0-argument read-only function returning nil or a small JSON-serializable
plist/value.  Register providers via `romacs-agent-register-context-provider'.
Providers must never force-load unloaded subsystems; errors and unbound
functions are ignored so one broken or unloaded provider never breaks
`romacs_context'.")

(defun romacs-agent-register-context-provider (name fn)
  "Register synchronous context snapshot provider FN for domain NAME.
NAME is a nonempty string or symbol.  Re-registering NAME replaces its
existing provider in `romacs-agent-context-providers'."
  (let ((key (cond ((stringp name) (downcase name))
                   ((symbolp name) (downcase (symbol-name name)))
                   (t (user-error "Context provider name must be a string or symbol")))))
    (when (string-empty-p key)
      (user-error "Context provider name must be nonempty"))
    (setf (alist-get key romacs-agent-context-providers nil nil #'equal) fn)
    key))

(defun romacs-agent-context--plist-p (value)
  "Return non-nil when VALUE is a nonempty keyword plist."
  (and (consp value)
       (keywordp (car value))
       (proper-list-p value)
       (cl-evenp (length value))))

(defun romacs-agent-context--json-value (value)
  "Convert Lisp context VALUE to a JSON-encodable structure."
  (cond ((null value) :null)
        ((memq value '(t :false :null)) value)
        ((hash-table-p value) value)
        ((keywordp value) (substring (symbol-name value) 1))
        ((symbolp value) (symbol-name value))
        ((romacs-agent-context--plist-p value)
         (let ((obj (romacs-mcp--object)))
           (cl-loop for (k v) on value by #'cddr
                    when (keywordp k)
                    do (puthash (substring (symbol-name k) 1)
                                (romacs-agent-context--json-value v)
                                obj))
           obj))
        ((or (vectorp value) (consp value))
         (vconcat (mapcar #'romacs-agent-context--json-value value)))
        (t value)))

(defun romacs-agent-context--call (function)
  "Call context provider FUNCTION safely, returning a plist or hash table, or nil."
  (when (and function
             (or (functionp function) (and (symbolp function) (fboundp function))))
    (let ((val (condition-case nil (funcall function) (error nil))))
      (when (or (romacs-agent-context--plist-p val) (hash-table-p val))
        val))))

(defun romacs-agent-context-collect (&optional domain)
  "Collect live context snapshots from `romacs-agent-context-providers'.
Return an alist of (NAME . VALUE) for each active domain in registration
order.  When DOMAIN is a nonempty string, query only that domain."
  (let* ((wanted (and (stringp domain) (not (string-empty-p domain)) (downcase domain)))
         (entries (if wanted
                      (when-let* ((cell (assoc wanted romacs-agent-context-providers)))
                        (list cell))
                    romacs-agent-context-providers))
         (out nil))
    (pcase-dolist (`(,name . ,fn) entries)
      (when (stringp name)
        (when-let* ((val (romacs-agent-context--call fn)))
          (push (cons name val) out))))
    (nreverse out)))

(defun romacs-agent-context--tool (arguments)
  "Handle the `romacs_context' MCP tool call with JSON ARGUMENTS."
  (romacs-mcp--instance arguments)
  (let* ((domain (let ((d (gethash "domain" arguments)))
                   (unless (eq d :null) d)))
         (collected (romacs-agent-context-collect domain))
         (context (romacs-mcp--object))
         (domains nil))
    (pcase-dolist (`(,name . ,val) collected)
      (push name domains)
      (puthash name (romacs-agent-context--json-value val) context))
    (romacs-mcp--object "domains" (vconcat (nreverse domains))
                        "context" context)))

(romacs-mcp-register-tool
 "romacs_context"
 "Live read-only context snapshots from active Romacs domain bridges (e.g. active Org/Gnosis \
node, running review encounter metadata without answers, open 3D model viewers). Optional \
domain restricts the snapshot to one named domain."
 (romacs-mcp--schema '(("instance" . "string") ("domain" . "string")) nil)
 #'romacs-agent-context--tool
 (romacs-mcp--object "readOnlyHint" t))

(provide 'romacs-agent-context)
;;; romacs-agent-context.el ends here
