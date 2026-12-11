;;; romacs-browser-kill.el --- Emacs kill-ring integration for browser pages  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; Native Emacs `kill-ring' integration for `romacs-browser-mode' buffers:
;; yanking into the focused field (including `<input type="password">' via
;; focus + CDP `Input.insertText'), choosing earlier kills with completion,
;; copying page or input selections, cutting from editable fields, and
;; killing to end of line.  Echo-area feedback reports only character counts
;; so secret or password text is never written to `*Messages*'.

;;; Code:

(require 'romacs-browser)

(declare-function romacs-browser--focus "prims/browser.rs" (id flag))
(declare-function romacs-browser--key "prims/browser.rs" (id event &optional editing))
(declare-function romacs-browser--text "prims/browser.rs" (id string))
(declare-function romacs-browser--page "romacs-browser-mode" ())
(declare-function romacs-browser--eval "romacs-browser-mode" (expression &optional timeout))

(defface romacs-browser-kill-feedback
  '((t :inherit shadow))
  "Face of echo-area feedback from browser copy and kill commands."
  :group 'romacs-browser)

(defconst romacs-browser--kill-active-js
  "const active = () => {
     let el = document.activeElement;
     while (el && el.shadowRoot && el.shadowRoot.activeElement)
       el = el.shadowRoot.activeElement;
     return el;
   };
   const isField = (el) => {
     if (!el || el.disabled) return false;
     if (el.tagName === 'TEXTAREA') return true;
     if (el.tagName !== 'INPUT') return false;
     try { return typeof el.selectionStart === 'number' && typeof el.selectionEnd === 'number'; }
     catch (_) { return false; }
   };
   const nodeEditable = (node) => {
     const elem = node ? (node.nodeType === 1 ? node : node.parentElement) : null;
     return !!(elem && elem.isContentEditable);
   };
   const rangeEditable = (sel) => {
     if (!sel || sel.rangeCount === 0) return false;
     const r = sel.getRangeAt(0);
     return nodeEditable(r.startContainer) && nodeEditable(r.endContainer);
   };"
  "Shared DOM helpers for browser selection, cut, and kill-line scripts.")

(defconst romacs-browser--kill-save-js
  (concat
   "(() => {\n"
   romacs-browser--kill-active-js
   "\n  const el = active();\n"
   "  if (isField(el) && el.selectionStart !== el.selectionEnd)\n"
   "    return el.value.slice(el.selectionStart, el.selectionEnd);\n"
   "  const sel = window.getSelection();\n"
   "  return sel ? sel.toString() : '';\n"
   "})()")
  "JavaScript returning the active input or page selection text.")

(defconst romacs-browser--kill-region-js
  (concat
   "(() => {\n"
   romacs-browser--kill-active-js
   "\n  const el = active();\n"
   "  if (isField(el) && el.selectionStart !== el.selectionEnd) {\n"
   "    const s = el.selectionStart, e = el.selectionEnd;\n"
   "    const text = el.value.slice(s, e);\n"
   "    if (el.readOnly) return {status: 'copied', text};\n"
   "    el.setRangeText('', s, e, 'start');\n"
   "    el.dispatchEvent(new InputEvent('input', {bubbles: true, inputType: 'deleteContentBackward'}));\n"
   "    return {status: 'killed', text};\n"
   "  }\n"
   "  const sel = window.getSelection();\n"
   "  const text = sel ? sel.toString() : '';\n"
   "  if (!text) return {status: 'empty', text: ''};\n"
   "  if (rangeEditable(sel) && typeof document.execCommand === 'function' && document.execCommand('delete'))\n"
   "    return {status: 'killed', text};\n"
   "  return {status: 'copied', text};\n"
   "})()")
  "JavaScript cutting an editable selection or copying a read-only selection.")

(defconst romacs-browser--kill-line-js
  (concat
   "(() => {\n"
   romacs-browser--kill-active-js
   "\n  const el = active();\n"
   "  if (isField(el) && !el.readOnly) {\n"
   "    const start = el.selectionStart;\n"
   "    const nl = el.value.indexOf('\\n', start);\n"
   "    const end = nl === -1 ? el.value.length : (nl === start ? start + 1 : nl);\n"
   "    if (end <= start) return {status: 'empty', text: ''};\n"
   "    const text = el.value.slice(start, end);\n"
   "    el.setRangeText('', start, end, 'start');\n"
   "    el.dispatchEvent(new InputEvent('input', {bubbles: true, inputType: 'deleteContentForward'}));\n"
   "    return {status: 'killed', text};\n"
   "  }\n"
   "  const sel = window.getSelection();\n"
   "  if (sel && sel.rangeCount > 0 ? rangeEditable(sel) : nodeEditable(el))\n"
   "    return {status: 'fallback', text: ''};\n"
   "  return {status: 'empty', text: ''};\n"
   "})()")
  "JavaScript killing from caret to end of line in an input or textarea.")

(defun romacs-browser--kill-message (fmt &rest args)
  "Display kill-ring feedback formatted from FMT and ARGS.
Uses `romacs-browser-kill-feedback' so echo styling follows the theme."
  (message "%s" (propertize (apply #'format fmt args) 'face 'romacs-browser-kill-feedback)))

(defun romacs-browser--kill-ring-candidates ()
  "Return deduplicated non-empty strings from `kill-ring', newest first."
  (let ((seen (make-hash-table :test #'equal))
        (result nil))
    (dolist (entry kill-ring)
      (when (stringp entry)
        (let ((plain (substring-no-properties entry)))
          (unless (or (string-empty-p plain) (gethash plain seen))
            (puthash plain t seen)
            (push plain result)))))
    (nreverse result)))

(defun romacs-browser--read-kill-ring ()
  "Read a non-empty entry from `kill-ring' with completion."
  (let ((candidates (romacs-browser--kill-ring-candidates)))
    (unless candidates
      (user-error "Kill ring is empty"))
    (completing-read "Yank from kill-ring: " candidates nil t)))

(defun romacs-browser-yank ()
  "Focus the browser page and insert the latest kill into its focused field."
  (interactive nil romacs-browser-mode)
  (let ((page (romacs-browser--page))
        (text (current-kill 0)))
    (romacs-browser--focus page t)
    (romacs-browser--text page text)))

(defun romacs-browser-yank-from-kill-ring (text)
  "Focus the browser page and insert TEXT chosen from `kill-ring'."
  (interactive (list (romacs-browser--read-kill-ring)) romacs-browser-mode)
  (let ((page (romacs-browser--page)))
    (romacs-browser--focus page t)
    (romacs-browser--text page text)))

(defun romacs-browser-kill-ring-save ()
  "Copy the active selection in the browser page to `kill-ring'.
Reports only the copied character count so secret text is never echoed."
  (interactive nil romacs-browser-mode)
  (let ((text (romacs-browser--eval romacs-browser--kill-save-js)))
    (if (and (stringp text) (not (string-empty-p text)))
        (progn
          (kill-new text)
          (romacs-browser--kill-message "Copied %d chars" (length text)))
      (romacs-browser--kill-message "No selection"))))

(defun romacs-browser-kill-region ()
  "Cut the active editable selection in the browser page into `kill-ring'.
When the selection is non-editable, copies it without mutating the page.
Reports only the character count so secret text is never echoed."
  (interactive nil romacs-browser-mode)
  (let* ((res (romacs-browser--eval romacs-browser--kill-region-js))
         (status (plist-get res :status))
         (text (plist-get res :text)))
    (cond
     ((and (equal status "killed") (stringp text) (not (string-empty-p text)))
      (kill-new text)
      (romacs-browser--kill-message "Killed %d chars" (length text)))
     ((and (equal status "copied") (stringp text) (not (string-empty-p text)))
      (kill-new text)
      (romacs-browser--kill-message "Copied %d chars" (length text)))
     (t
      (romacs-browser--kill-message "No selection")))))

(defun romacs-browser-kill-line ()
  "Kill from the caret to the end of the line in a focused field into `kill-ring'.
In `contenteditable' elements, delegates to Chromium's line-kill chord.
Reports only the character count so secret text is never echoed."
  (interactive nil romacs-browser-mode)
  (let* ((page (romacs-browser--page))
         (res (romacs-browser--eval romacs-browser--kill-line-js))
         (status (plist-get res :status))
         (text (plist-get res :text)))
    (cond
     ((and (equal status "killed") (stringp text) (not (string-empty-p text)))
      (kill-new text)
      (romacs-browser--kill-message "Killed %d chars" (length text)))
     ((equal status "fallback")
      (romacs-browser--key page ?\C-k t)))))

(provide 'romacs-browser-kill)
;;; romacs-browser-kill.el ends here
