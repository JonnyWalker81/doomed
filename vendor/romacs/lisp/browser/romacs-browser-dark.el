;;; romacs-browser-dark.el --- Native CDP dark mode for browser buffers  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; Drives Chromium's native dark mode via CDP `Emulation.setEmulatedMedia'
;; (`prefers-color-scheme') and `Emulation.setAutoDarkModeOverride'.
;; Follows the current Romacs theme by default and updates open browser
;; buffers whenever `enable-theme-functions' fires or the option changes.

;;; Code:

(require 'romacs-browser)

(declare-function romacs-browser-page-state "prims/browser.rs" (id))
(declare-function romacs-browser-status "prims/browser.rs" ())
(declare-function romacs-browser--page "romacs-browser-mode" ())

(defface romacs-browser-dark-badge
  '((t :inherit mode-line-emphasis))
  "Face of status messages announcing browser dark-mode changes."
  :group 'romacs-browser)

(defvar-local romacs-browser--dark-mode-override nil
  "Buffer-local dark-mode override: `dark', `light', or nil.
When nil, follow `romacs-browser-dark-mode'.")

(defvar-local romacs-browser-dark--applied nil
  "Cons (PAGE . DARK-P) last pushed to this buffer's page, or nil.")

(defun romacs-browser-dark--set-option (symbol value)
  "Set dark-mode option SYMBOL to VALUE and reapply to all live browser buffers."
  (set-default symbol value)
  (when (fboundp 'romacs-browser-dark--apply-all)
    (romacs-browser-dark--apply-all)))

(defcustom romacs-browser-dark-mode 'theme
  "Whether browser pages use dark mode via Chromium's native CDP emulation.
When `theme', follows the frame's `background-mode' parameter and updates
automatically when themes change.  Set to t for always dark or nil for
always light."
  :type '(choice (const :tag "Follow Romacs theme" theme)
                 (const :tag "Always dark" t)
                 (const :tag "Always light" nil))
  :set #'romacs-browser-dark--set-option
  :group 'romacs-browser)

(defun romacs-browser-dark--global-effective-p (&optional frame)
  "Return non-nil when global `romacs-browser-dark-mode' resolves to dark on FRAME."
  (pcase romacs-browser-dark-mode
    ('theme (eq (frame-parameter frame 'background-mode) 'dark))
    (val (and val t))))

(defun romacs-browser-dark--effective-p (&optional frame)
  "Return non-nil when dark mode should be active for the current buffer.
Uses buffer-local `romacs-browser--dark-mode-override' if set; otherwise
consults `romacs-browser-dark-mode' (checking FRAME's `background-mode'
when set to `theme')."
  (pcase romacs-browser--dark-mode-override
    ('dark t)
    ('light nil)
    (_ (romacs-browser-dark--global-effective-p frame))))

(defun romacs-browser-dark--apply-page (page dark-p)
  "Push `prefers-color-scheme' and auto dark mode override DARK-P to PAGE."
  (let ((scheme (if dark-p "dark" "light"))
        (enabled (if dark-p t :false)))
    (ignore-errors
      (romacs-browser-call page "Emulation.setEmulatedMedia"
                           (list :features (vector (list :name "prefers-color-scheme" :value scheme)))
                           2))
    (ignore-errors
      (romacs-browser-call page "Emulation.setAutoDarkModeOverride"
                           (list :enabled enabled)
                           2))))

(defun romacs-browser-dark--apply-buffer (&optional force)
  "Apply the effective dark mode to the current browser buffer's live page.
With FORCE non-nil, sends the CDP calls even if the same state was sent."
  (when-let* ((page romacs-browser-page)
              ((fboundp 'romacs-browser-status))
              ((plist-get (romacs-browser-status) :running))
              ;; A page closed meanwhile has no state.
              (state (ignore-errors (romacs-browser-page-state page)))
              ((not (plist-get state :dead))))
    (let* ((dark-p (romacs-browser-dark--effective-p))
           (key (cons romacs-browser-page dark-p)))
      (when (or force (not (equal romacs-browser-dark--applied key)))
        (setq romacs-browser-dark--applied key)
        (romacs-browser-dark--apply-page romacs-browser-page dark-p)))))

(defun romacs-browser-dark--apply-all (&optional _theme)
  "Reapply dark mode to every live `romacs-browser-mode' buffer."
  (maphash (lambda (_page buffer)
             (when (buffer-live-p buffer)
               (with-current-buffer buffer
                 (when (derived-mode-p 'romacs-browser-mode)
                   (romacs-browser-dark--apply-buffer)))))
           romacs-browser--buffers))

(defun romacs-browser-dark--on-theme (_theme)
  "Reapply dark mode to open browser buffers after a theme change."
  (when (eq romacs-browser-dark-mode 'theme)
    (romacs-browser-dark--apply-all)))

(add-hook 'enable-theme-functions #'romacs-browser-dark--on-theme)

(defun romacs-browser-dark--on-event (page type _plist)
  "React to PAGE's event TYPE by applying or resetting dark mode state."
  (pcase type
    ((or 'crashed 'dead 'start-failed)
     (setq romacs-browser-dark--applied nil))
    ('state
     (when (eq page romacs-browser-page)
       (romacs-browser-dark--apply-buffer)))
    ('load-finished
     (when (eq page romacs-browser-page)
       (romacs-browser-dark--apply-buffer t)))))

(defun romacs-browser-toggle-dark-mode (&optional global)
  "Toggle dark mode for the current browser buffer.
With prefix argument GLOBAL, toggle `romacs-browser-dark-mode' globally
for all browser buffers based on its current global value."
  (interactive "P" romacs-browser-mode)
  (romacs-browser--page)
  (if global
      (let ((next (not (romacs-browser-dark--global-effective-p))))
        (setq romacs-browser--dark-mode-override nil
              romacs-browser-dark-mode next)
        (romacs-browser-dark--apply-all)
        (message "%s"
                 (propertize (format "Browser dark mode %s globally"
                                     (if next "enabled" "disabled"))
                             'face 'romacs-browser-dark-badge)))
    (let ((next (not (romacs-browser-dark--effective-p))))
      (setq romacs-browser--dark-mode-override (if next 'dark 'light))
      (romacs-browser-dark--apply-buffer t)
      (message "%s"
               (propertize (format "Browser dark mode %s for this buffer"
                                   (if next "enabled" "disabled"))
                           'face 'romacs-browser-dark-badge)))))

(provide 'romacs-browser-dark)
;;; romacs-browser-dark.el ends here
