;;; romacs-browser-log.el --- Diagnostic log for browser buffers  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; Records page error and death edges (`crashed', `dead', `start-failed',
;; `load-failed') into the bounded `$XDG_STATE_HOME/romacs/browser.log'
;; diagnostic log shared with the browser service, and provides
;; `M-x romacs-browser-log' to inspect it in `*Romacs Browser Log*'.

;;; Code:

(require 'romacs-browser)
(require 'romacs-key-hint)

(declare-function romacs-browser-page-state "prims/browser.rs" (id))

(defconst romacs-browser-log-max-bytes (* 1024 1024)
  "Maximum size in bytes of `browser.log' before rotating to `browser.log.1'.")

(defconst romacs-browser-log-max-line-bytes 4096
  "Maximum size in bytes of one formatted diagnostic log line including newline.")

(defconst romacs-browser-log-buffer-name "*Romacs Browser Log*"
  "Name of the buffer displaying the browser diagnostic log.")

(defface romacs-browser-log-empty
  '((t :inherit shadow))
  "Face used in `*Romacs Browser Log*' when no log entries exist yet."
  :group 'romacs-browser)

(defun romacs-browser-log-file ()
  "Return the path to the browser diagnostic log file.
Honors `ROMACS_BROWSER_LOG', then `$XDG_STATE_HOME/romacs/browser.log',
falling back to `~/.local/state/romacs/browser.log'."
  (let ((override (getenv "ROMACS_BROWSER_LOG")))
    (if (and override (not (string-empty-p override)))
        (expand-file-name override)
      (let ((state (getenv "XDG_STATE_HOME")))
        (expand-file-name
         "romacs/browser.log"
         (if (and state (not (string-empty-p state)))
             state
           (expand-file-name "~/.local/state")))))))

(defun romacs-browser-log--single-line (text)
  "Collapse line breaks in TEXT into single spaces and trim outer whitespace."
  (string-trim (replace-regexp-in-string "[\r\n]+" " " (or text ""))))

(defun romacs-browser-log--page-url (page)
  "Return the current or last known URL for PAGE, or the empty string."
  (or (plist-get romacs-browser-state :url)
      (and page (plist-get (ignore-errors (romacs-browser-page-state page)) :url))
      ""))

(defun romacs-browser-log--format-event (page type plist)
  "Format PAGE's diagnostic event TYPE with PLIST as one timestamped log line."
  (let* ((ts (format-time-string "%Y-%m-%dT%H:%M:%SZ" nil t))
         (status (or (plist-get plist :status) 0))
         (url (romacs-browser-log--single-line (romacs-browser-log--page-url page)))
         (msg (romacs-browser-log--single-line (plist-get plist :message))))
    (if (string-empty-p msg)
        (format "%s [page:%s] %s status=%s url=%s" ts (or page "-") type status url)
      (format "%s [page:%s] %s status=%s url=%s %s" ts (or page "-") type status url msg))))

(defun romacs-browser-log--truncate (line)
  "Truncate LINE so its UTF-8 bytes plus newline fit the line byte cap."
  (let ((limit (1- romacs-browser-log-max-line-bytes)))
    (if (<= (string-bytes line) limit)
        line
      (let ((lo 0)
            (hi (min (length line) limit)))
        (while (< lo hi)
          (let ((mid (/ (+ lo hi 1) 2)))
            (if (<= (string-bytes (substring line 0 mid)) limit)
                (setq lo mid)
              (setq hi (1- mid)))))
        (substring line 0 lo)))))

(defun romacs-browser-log--append (line)
  "Append LINE to `romacs-browser-log-file', rotating to `.1' at 1 MiB.
Bounds each line to `romacs-browser-log-max-line-bytes', creates the file
owner-only (`#o600'), and ignores I/O errors so logging never disrupts browsing."
  (ignore-errors
    (let* ((file (romacs-browser-log-file))
           (dir (file-name-directory file))
           (entry (concat (romacs-browser-log--truncate line) "\n")))
      (unless (file-directory-p dir)
        (make-directory dir t)
        (set-file-modes dir #o700))
      (when (file-exists-p file)
        (let ((size (file-attribute-size (file-attributes file))))
          (when (and (integerp size)
                     (> size 0)
                     (> (+ size (string-bytes entry)) romacs-browser-log-max-bytes))
            (rename-file file (concat file ".1") t))))
      (with-file-modes #o600
        (let ((coding-system-for-write 'utf-8-unix))
          (write-region entry nil file t 'silent))))))

(defun romacs-browser-log--on-event (page type plist)
  "Log PAGE's event TYPE with PLIST when it is an error or death edge."
  (when (memq type '(crashed dead start-failed load-failed))
    (romacs-browser-log--append (romacs-browser-log--format-event page type plist))))

(defvar romacs-browser-log-mode-map
  (let ((map (make-sparse-keymap)))
    (define-key map (kbd "c") #'romacs-browser-log-clear)
    map)
  "Keymap for `romacs-browser-log-mode'.")

(define-derived-mode romacs-browser-log-mode special-mode "Browser-Log"
  "Major mode for viewing the Romacs browser diagnostic log.

\\{romacs-browser-log-mode-map}"
  (setq-local revert-buffer-function (lambda (&rest _) (romacs-browser-log-refresh))
              truncate-lines t))

(defun romacs-browser-log-refresh ()
  "Reload `romacs-browser-log-file' into the current log buffer and scroll to end."
  (interactive nil romacs-browser-log-mode)
  (let ((file (romacs-browser-log-file))
        (inhibit-read-only t))
    (erase-buffer)
    (if (and (file-exists-p file)
             (> (or (file-attribute-size (file-attributes file)) 0) 0))
        (let ((coding-system-for-read 'utf-8-unix))
          (insert-file-contents file))
      (insert (propertize (format "No browser diagnostic log yet (%s).\n" file)
                          'face 'romacs-browser-log-empty))
      (insert (romacs-key-hint "Press \\[revert-buffer] to refresh or \\[quit-window] to quit.\n"
                               'romacs-browser-log-empty)))
    (goto-char (point-max))
    (dolist (win (get-buffer-window-list (current-buffer) nil t))
      (set-window-point win (point-max)))))

(defun romacs-browser-log-clear ()
  "Clear `romacs-browser-log-file' and refresh `*Romacs Browser Log*'."
  (interactive nil romacs-browser-log-mode)
  (let ((file (romacs-browser-log-file)))
    (when (file-exists-p file)
      (delete-file file)))
  (romacs-browser-log-refresh))

;;;###autoload
(defun romacs-browser-log ()
  "Open the Romacs browser diagnostic log in `*Romacs Browser Log*'."
  (interactive)
  (let ((buf (get-buffer-create romacs-browser-log-buffer-name)))
    (with-current-buffer buf
      (unless (derived-mode-p 'romacs-browser-log-mode)
        (romacs-browser-log-mode))
      (romacs-browser-log-refresh))
    (pop-to-buffer buf)
    buf))

(provide 'romacs-browser-log)
;;; romacs-browser-log.el ends here
