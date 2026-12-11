;;; romacs-browser-adblock.el --- Ad blocking for browser buffers  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; Controls the browser helper's `adblock-rust' engine over internal
;; `Romacs.adblock.*' RPC calls: configuration sync, per-site toggle,
;; manual list refresh, status reporting, and mode-line badge.

;;; Code:

(require 'seq)
(require 'romacs-browser)

(declare-function romacs-browser--go "prims/browser.rs" (id how))
(declare-function romacs-browser-page-state "prims/browser.rs" (id))
(declare-function romacs-browser-status "prims/browser.rs" ())
(declare-function romacs-browser--page "romacs-browser-mode" ())

(defgroup romacs-browser-adblock nil
  "Ad blocking in Romacs browser buffers."
  :group 'romacs-browser
  :prefix "romacs-browser-adblock-")

(defface romacs-browser-adblock-badge
  '((t :inherit shadow))
  "Face of the mode line's adblock indicator when blocking is active."
  :group 'romacs-browser-adblock)

(defface romacs-browser-adblock-off
  '((t :inherit warning))
  "Face of the mode line's adblock indicator when blocking is off."
  :group 'romacs-browser-adblock)

(defvar romacs-browser-adblock--synced nil
  "Non-nil once adblock configuration has been pushed to the live helper.")

(defvar-local romacs-browser-adblock--page-status nil
  "Last `Romacs.adblock.status' plist observed for this buffer's page.")

(defun romacs-browser-adblock--set-option (symbol value)
  "Set adblock option SYMBOL to VALUE and sync with the live helper if running."
  (set-default symbol value)
  (when (and (fboundp 'romacs-browser-adblock--sync)
             (fboundp 'romacs-browser-status)
             (plist-get (romacs-browser-status) :running))
    (ignore-errors (romacs-browser-adblock--sync))))

(defcustom romacs-browser-adblock-enabled t
  "Non-nil to enable network and cosmetic ad blocking in browser pages."
  :type 'boolean
  :set #'romacs-browser-adblock--set-option
  :group 'romacs-browser-adblock)

(defcustom romacs-browser-adblock-lists
  '("https://easylist.to/easylist/easylist.txt"
    "https://easylist.to/easylist/easyprivacy.txt"
    "https://ublockorigin.github.io/uAssetsCDN/filters/filters.min.txt"
    "https://ublockorigin.github.io/uAssetsCDN/filters/quick-fixes.min.txt"
    "https://ublockorigin.github.io/uAssetsCDN/filters/privacy.min.txt"
    "https://ublockorigin.github.io/uAssetsCDN/filters/badware.min.txt"
    "https://ublockorigin.github.io/uAssetsCDN/filters/unbreak.min.txt")
  "Filter list URLs loaded by the browser helper's ad blocker.
Lists hosted under uBlock Origin's uAssets CDN or GitHub repository are
parsed with trusted scriptlet permissions."
  :type '(repeat string)
  :set #'romacs-browser-adblock--set-option
  :group 'romacs-browser-adblock)

(defcustom romacs-browser-adblock-disabled-sites nil
  "Hostnames where ad blocking is disabled, including their subdomains."
  :type '(repeat string)
  :set #'romacs-browser-adblock--set-option
  :group 'romacs-browser-adblock)

(defcustom romacs-browser-adblock-refresh-interval 86400
  "Seconds between automatic background filter list refreshes (0 disables)."
  :type 'natnum
  :set #'romacs-browser-adblock--set-option
  :group 'romacs-browser-adblock)

(defcustom romacs-browser-adblock-cache-directory nil
  "Directory for compiled adblock cache files, or nil for the XDG default."
  :type '(choice (const :tag "Default cache directory" nil) directory)
  :set #'romacs-browser-adblock--set-option
  :group 'romacs-browser-adblock)

(defun romacs-browser-adblock--normalize-host (host)
  "Return HOST lowercased with surrounding whitespace and dots removed."
  (let ((trimmed (string-trim (downcase (or host "")))))
    (string-trim trimmed "\\.+" "\\.+")))

(defun romacs-browser-adblock--host (url)
  "Extract the normalized hostname from an HTTP(S) URL, or nil."
  (when (and (stringp url)
             (string-match "\\`https?://\\(?:[^/@?#]+@\\)?\\(\\[[^]]+\\]\\|[^/:?#]+\\)" url))
    (let* ((raw (match-string 1 url))
           (bare (if (and (string-prefix-p "[" raw) (string-suffix-p "]" raw))
                     (substring raw 1 -1)
                   raw))
           (host (romacs-browser-adblock--normalize-host bare)))
      (unless (string-empty-p host) host))))

(defun romacs-browser-adblock--resources-file ()
  "Return the bundled uBO scriptlet catalogue path if it exists on disk."
  (let ((path (expand-file-name "browser/adblock-resources.json" data-directory)))
    (and (file-exists-p path) path)))

(defun romacs-browser-adblock--any-live-page ()
  "Return this buffer's live page, or any live page registered in the session."
  (or (and romacs-browser-page
           (not (plist-get (romacs-browser-page-state romacs-browser-page) :dead))
           romacs-browser-page)
      (let (found)
        (maphash (lambda (page _buf)
                   (when (and (not found)
                              (not (plist-get (romacs-browser-page-state page) :dead)))
                     (setq found page)))
                 romacs-browser--buffers)
        found)))

(defun romacs-browser-adblock--config-params ()
  "Build the JSON-serializable plist for `Romacs.adblock.configure'."
  (let ((params (list :enabled (if romacs-browser-adblock-enabled t :false)
                      :lists (vconcat romacs-browser-adblock-lists)
                      :disabledSites (vconcat romacs-browser-adblock-disabled-sites)
                      :refreshSeconds romacs-browser-adblock-refresh-interval))
        (resources (romacs-browser-adblock--resources-file)))
    (when romacs-browser-adblock-cache-directory
      (setq params (plist-put params :cacheDir (expand-file-name romacs-browser-adblock-cache-directory))))
    (when resources
      (setq params (plist-put params :resourcesPath resources)))
    params))

(defun romacs-browser-adblock--sync (&optional page)
  "Push the current adblock configuration to the helper through PAGE."
  (when-let* ((target (or page (romacs-browser-adblock--any-live-page))))
    (let ((reply (romacs-browser-call target "Romacs.adblock.configure"
                                      (romacs-browser-adblock--config-params) 5)))
      (setq romacs-browser-adblock--synced t)
      reply)))

(defun romacs-browser-adblock--ensure-synced (page)
  "Push adblock configuration to PAGE's helper once per helper start."
  (when (and (not romacs-browser-adblock--synced)
             (plist-get (romacs-browser-status) :running))
    (when (ignore-errors
            (romacs-browser-call page "Romacs.adblock.configure"
                                 (romacs-browser-adblock--config-params) 5))
      (setq romacs-browser-adblock--synced t))))

(defun romacs-browser-adblock--refresh-badge (page)
  "Query PAGE's adblock status and refresh this buffer's mode-line badge."
  (let ((status (ignore-errors
                  (romacs-browser-call page "Romacs.adblock.status" (list :page page) 2))))
    (when status
      (setq romacs-browser-adblock--page-status status)
      (force-mode-line-update))))

(defun romacs-browser-adblock--on-event (page type _plist)
  "React to PAGE's event TYPE for adblock sync and mode-line updates."
  (pcase type
    ((or 'dead 'start-failed)
     (setq romacs-browser-adblock--synced nil
           romacs-browser-adblock--page-status nil))
    ('state
     (romacs-browser-adblock--ensure-synced page))
    ('load-finished
     (when (eq page romacs-browser-page)
       (romacs-browser-adblock--refresh-badge page)))))

(defun romacs-browser-adblock--badge ()
  "Return the mode-line adblock badge string for this browser buffer."
  (let ((st romacs-browser-adblock--page-status))
    (if (null st)
        ""
      (if (or (not (plist-get st :enabled)) (plist-get st :siteDisabled))
          (propertize " Ad:off" 'face 'romacs-browser-adblock-off)
        (let ((blocked (or (plist-get st :blocked) 0)))
          (propertize (if (> blocked 0) (format " Ad:%d" blocked) " Ad")
                      'face 'romacs-browser-adblock-badge))))))

(defun romacs-browser-adblock--site-matches-p (host entry)
  "Return non-nil when HOST matches disabled-site ENTRY exactly or as a subdomain."
  (let ((h (romacs-browser-adblock--normalize-host host))
        (e (romacs-browser-adblock--normalize-host entry)))
    (and (not (string-empty-p h))
         (not (string-empty-p e))
         (or (equal h e)
             (string-suffix-p (concat "." e) h)))))

(defun romacs-browser-adblock--host-disabled-p (host)
  "Return non-nil when HOST matches any exact or parent entry in disabled sites."
  (seq-some (lambda (entry) (romacs-browser-adblock--site-matches-p host entry))
            romacs-browser-adblock-disabled-sites))

(defun romacs-browser-toggle-adblock ()
  "Toggle ad blocking for the current page's host, sync, and reload."
  (interactive nil romacs-browser-mode)
  (let* ((page (romacs-browser--page))
         (url (plist-get (romacs-browser-page-state page) :url))
         (host (romacs-browser-adblock--host url)))
    (unless host (user-error "No web host on this page"))
    (let ((disabling (not (romacs-browser-adblock--host-disabled-p host))))
      (setq romacs-browser-adblock-disabled-sites
            (if disabling
                (cons host romacs-browser-adblock-disabled-sites)
              (seq-remove (lambda (entry)
                            (romacs-browser-adblock--site-matches-p host entry))
                          romacs-browser-adblock-disabled-sites)))
      (romacs-browser-adblock--sync page)
      (romacs-browser--go page 'reload)
      (message "%s"
               (propertize (format "Ad blocking %s for %s"
                                   (if disabling "disabled" "enabled") host)
                           'face (if disabling
                                     'romacs-browser-adblock-off
                                   'romacs-browser-adblock-badge))))))

;;;###autoload
(defun romacs-browser-adblock-update (&optional wait)
  "Refresh adblock filter lists from their configured URLs.
By default queues the refresh in the background without blocking the editor.
With non-nil WAIT, waits for completion and reports the updated rule counts."
  (interactive)
  (let ((page (or (romacs-browser-adblock--any-live-page)
                  (user-error "No live browser page"))))
    (romacs-browser-adblock--sync page)
    (let ((status (romacs-browser-call page "Romacs.adblock.refresh"
                                       (list :wait (if wait t :false))
                                       (if wait 120 5))))
      (message "%s"
               (propertize
                (if wait
                    (format "Adblock updated: %d network, %d cosmetic rules, %d resources"
                            (or (plist-get status :networkRules) 0)
                            (or (plist-get status :cosmeticRules) 0)
                            (or (plist-get status :resources) 0))
                  "Adblock filter list refresh queued in background")
                'face 'romacs-browser-adblock-badge))
      status)))

;;;###autoload
(defun romacs-browser-adblock-status (&optional page)
  "Return the adblock status plist for PAGE, reporting a summary interactively."
  (interactive)
  (let* ((target (or page (romacs-browser-adblock--any-live-page)
                     (user-error "No live browser page")))
         (status (romacs-browser-call target "Romacs.adblock.status" (list :page target) 5)))
    (when (called-interactively-p 'any)
      (let* ((off (or (not (plist-get status :enabled)) (plist-get status :siteDisabled)))
             (label (cond ((not (plist-get status :enabled)) "disabled globally")
                          ((plist-get status :siteDisabled) "disabled on this site")
                          (t "enabled"))))
        (message "%s"
                 (propertize
                  (format "Adblock %s: %d blocked on page (%d network, %d cosmetic rules, %d resources%s)"
                          label
                          (or (plist-get status :blocked) 0)
                          (or (plist-get status :networkRules) 0)
                          (or (plist-get status :cosmeticRules) 0)
                          (or (plist-get status :resources) 0)
                          (if (plist-get status :updating) ", updating" ""))
                  'face (if off 'romacs-browser-adblock-off 'romacs-browser-adblock-badge)))))
    status))

(provide 'romacs-browser-adblock)
;;; romacs-browser-adblock.el ends here
