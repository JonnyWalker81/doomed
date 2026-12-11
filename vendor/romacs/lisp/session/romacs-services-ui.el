;;; romacs-services-ui.el --- Status list view for external Romacs services  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Native `M-x romacs-services' dashboard built on `romacs-list-mode'.
;; Displays registered `CONTRACT.md' external services, their connection
;; phase, version/epoch, queued/pending counts, and socket or error detail,
;; with live updates from `romacs-service-change-hook'.
;; Below them, read-only rows show the daemons Romacs runs itself
;; (`romacs-services-builtin-functions'): their state is read from what
;; their owner already keeps, never probed.

;;; Code:

(require 'romacs-keeper)
(require 'romacs-service)
(require 'romacs-list)
(require 'romacs-key-hint)

(declare-function romacs-mail-connected-p "romacs-mail" ())
(declare-function romacs-agent-host-count "romacs-agent-relay" ())

(defconst romacs-services-buffer-name "*Romacs Services*"
  "Name of the buffer displaying Romacs services and built-in daemons.")

(defface romacs-services-name
  '((t :inherit bold))
  "Face for service names in `romacs-services-mode'."
  :group 'romacs-service)

(defface romacs-services-ready
  '((t :inherit success))
  "Face for ready services in `romacs-services-mode'."
  :group 'romacs-service)

(defface romacs-services-connecting
  '((t :inherit warning))
  "Face for starting, connecting, handshaking, or reconnecting services."
  :group 'romacs-service)

(defface romacs-services-stopped
  '((t :inherit shadow))
  "Face for stopped services in `romacs-services-mode'."
  :group 'romacs-service)

(defface romacs-services-failed
  '((t :inherit error))
  "Face for failed services in `romacs-services-mode'."
  :group 'romacs-service)

(defface romacs-services-detail
  '((t :inherit shadow))
  "Face for secondary detail columns in `romacs-services-mode'."
  :group 'romacs-service)

(defface romacs-services-builtin
  '((t :inherit font-lock-builtin-face))
  "Face for the `built-in' label of daemons Romacs runs itself."
  :group 'romacs-service)

;;; Built-in daemons

(defun romacs-services--builtin-keeper ()
  "Status of this session's `romacs-keeper', from its attachment alone."
  (let ((pid (romacs-keeper-attached-p)))
    (list :name 'romacs-keeper :phase (if pid 'ready 'stopped)
          :description (cond (pid (format "Session keeper, pid %d" pid))
                             (romacs-keeper-enabled "Session keeper, not attached")
                             (t "Session keeper, disabled")))))

(defun romacs-services--builtin-mail ()
  "Status of the `romacs-mail' daemon connection, or nil before mail loads."
  (when (featurep 'romacs-mail)
    (let ((up (romacs-mail-connected-p)))
      (list :name 'romacs-mail :phase (if up 'ready 'stopped)
            :description (if up "Mail daemon, connected" "Mail daemon, not connected")))))

(defun romacs-services--builtin-agent-host ()
  "Status of the attached `romacs-agent-host's, or nil before agents load."
  (when (fboundp 'romacs-agent-host-count)
    (let ((count (romacs-agent-host-count)))
      (list :name 'romacs-agent-host :phase (if (> count 0) 'ready 'stopped)
            :description (format "Agent session hosts, %d attached" count)))))

(defvar romacs-services-builtin-functions
  (list #'romacs-services--builtin-keeper #'romacs-services--builtin-mail
        #'romacs-services--builtin-agent-host)
  "Functions of no arguments describing the daemons Romacs runs itself.
Each returns nil or a plist with :name (a symbol), :phase and
:description, read from state its owner keeps; `M-x romacs-services'
shows each as a read-only row, refreshed on each redraw.")

(defun romacs-services--builtin-row (fn)
  "The read-only row FN describes, or nil when FN returns nil."
  (when-let* ((st (funcall fn)))
    (list :id (cons 'built-in (plist-get st :name)) :kind 'builtin :provider fn
          :status (plist-put (copy-sequence st) :supervise 'built-in))))

(defun romacs-services--builtin-rows ()
  "The rows of `romacs-services-builtin-functions'."
  (delq nil (mapcar #'romacs-services--builtin-row romacs-services-builtin-functions)))

;;; Row rendering

(defun romacs-services--phase-face (phase)
  "Return the named face corresponding to service PHASE."
  (pcase phase
    ('ready 'romacs-services-ready)
    ((or 'starting 'connecting 'handshaking 'configuring 'reconnecting) 'romacs-services-connecting)
    ('failed 'romacs-services-failed)
    (_ 'romacs-services-stopped)))

(defun romacs-services--make-row (svc)
  "Build a `romacs-list' row plist from registered service SVC."
  (let ((st (romacs-service-status svc)))
    (list :id (plist-get st :name) :kind 'service :status st)))

(defun romacs-services--cell-name (row)
  "Format the service name column for ROW."
  (propertize (symbol-name (plist-get (plist-get row :status) :name))
              'face 'romacs-services-name))

(defun romacs-services--cell-phase (row)
  "Format the connection phase badge for ROW."
  (let ((phase (plist-get (plist-get row :status) :phase)))
    (propertize (symbol-name phase) 'face (romacs-services--phase-face phase))))

(defun romacs-services--cell-version (row)
  "Format version and epoch summary for ROW, `built-in' for Romacs's own daemons."
  (let* ((st (plist-get row :status))
         (ver (plist-get st :version))
         (epoch (plist-get st :epoch)))
    (if (eq (plist-get st :supervise) 'built-in)
        (propertize "built-in" 'face 'romacs-services-builtin)
      (propertize (cond ((and ver epoch) (format "%s (%s)" ver epoch))
                        (ver ver)
                        (epoch epoch)
                        (t "-"))
                  'face 'romacs-services-detail))))

(defun romacs-services--cell-counts (row)
  "Format pending/queued request counts for ROW, or - for a built-in daemon."
  (let* ((st (plist-get row :status))
         (pending (plist-get st :pending-count))
         (queued (plist-get st :queued-count)))
    (propertize (if pending (format "%d/%d" pending queued) "-") 'face 'romacs-services-detail)))

(put 'romacs-services--cell-counts 'romacs-list-live t)

(defun romacs-services--cell-detail (row)
  "Format error message, description, or socket path for ROW."
  (let* ((st (plist-get row :status))
         (err (plist-get st :last-error))
         (msg (and err (plist-get err :message))))
    (if msg
        (propertize msg 'face 'romacs-services-failed)
      (propertize (or (plist-get st :description) (plist-get st :socket) "")
                  'face 'romacs-services-detail))))

(defun romacs-services--format-line (row width)
  "Render service ROW into a single line of WIDTH columns."
  (romacs-list-cells
   (list (cons #'romacs-services--cell-name 17)
         (cons #'romacs-services--cell-phase 12)
         (cons #'romacs-services--cell-version 14)
         (cons #'romacs-services--cell-counts 6)
         (cons #'romacs-services--cell-detail 'fill))
   row width "  "))

(defun romacs-services--live-p (rows)
  "Return non-nil if any row in ROWS is connecting or has active requests."
  (cl-some (lambda (row)
             (let ((st (plist-get row :status)))
               (or (memq (plist-get st :phase)
                         '(starting connecting handshaking configuring reconnecting))
                   (> (or (plist-get st :pending-count) 0) 0)
                   (> (or (plist-get st :queued-count) 0) 0))))
           rows))

(defun romacs-services--fresh-row (row)
  "Recompute live status ROW for `romacs-list-fresh-function'."
  (cond ((eq (plist-get row :kind) 'builtin)
         (or (romacs-services--builtin-row (plist-get row :provider)) row))
        ((romacs-service-get (plist-get row :id))
         (romacs-services--make-row (romacs-service-get (plist-get row :id))))
        (t row)))

(defun romacs-services--empty ()
  "Return the empty-state message when no service or built-in daemon shows."
  (propertize "No Romacs services registered." 'face 'romacs-services-detail))

(defun romacs-services--hints (width)
  "Build command-based key hint line fitted to WIDTH columns."
  (romacs-key-hints
   '(romacs-services-connect
     romacs-services-close
     romacs-services-restart
     revert-buffer
     quit-window)
   'romacs-services-detail
   width))

(defun romacs-services--redraw (&optional _refresh)
  "Redraw `*Romacs Services*': registered services, then built-in daemons."
  (romacs-list-render (current-buffer)
                      (nconc (mapcar #'romacs-services--make-row (romacs-service-list))
                             (romacs-services--builtin-rows))))

(defun romacs-services--redraw-if-open (&rest _)
  "Redraw `*Romacs Services*' when it exists and uses `romacs-services-mode'."
  (when-let* ((buf (get-buffer romacs-services-buffer-name)))
    (when (buffer-live-p buf)
      (with-current-buffer buf
        (when (derived-mode-p 'romacs-services-mode)
          (romacs-services--redraw))))))

;;; Commands and mode

(defun romacs-services--current-name ()
  "Return the registered service name at point, or signal a `user-error'.
A built-in daemon's row refuses: Romacs runs that daemon itself."
  (let ((row (romacs-list-row)))
    (cond ((null row) (user-error "No service on this line"))
          ((eq (plist-get row :kind) 'builtin)
           (user-error "`%s' is built in: Romacs runs it, so this list only shows it"
                       (cdr (plist-get row :id))))
          (t (plist-get row :id)))))

(defun romacs-services-connect ()
  "Connect the external service on the current line."
  (interactive nil romacs-services-mode)
  (let ((name (romacs-services--current-name)))
    (romacs-service-connect name)
    (romacs-services--redraw)))

(defun romacs-services-close ()
  "Close the external service connection on the current line."
  (interactive nil romacs-services-mode)
  (let ((name (romacs-services--current-name)))
    (romacs-service-close name nil)
    (romacs-services--redraw)))

(defun romacs-services-restart ()
  "Restart the external service on the current line."
  (interactive nil romacs-services-mode)
  (let ((name (romacs-services--current-name)))
    (romacs-service-restart name)
    (romacs-services--redraw)))

(defvar-keymap romacs-services-mode-map
  :doc "Keymap for `romacs-services-mode'."
  :parent romacs-list-mode-map
  "c" #'romacs-services-connect
  "x" #'romacs-services-close
  "R" #'romacs-services-restart)

(define-derived-mode romacs-services-mode romacs-list-mode "Services"
  "Major mode for inspecting and controlling external Romacs services.
Rows of daemons Romacs runs itself are read-only.
\\{romacs-services-mode-map}"
  :interactive nil
  (setq-local romacs-list-redraw-function #'romacs-services--redraw
              romacs-list-line-function #'romacs-services--format-line
              romacs-list-empty-function #'romacs-services--empty
              romacs-list-hint-function #'romacs-services--hints
              romacs-list-live-function #'romacs-services--live-p
              romacs-list-fresh-function #'romacs-services--fresh-row
              romacs-list-banner t))

;;;###autoload
(defun romacs-services ()
  "Display registered external services and built-in daemons with their status."
  (interactive)
  (let ((buf (get-buffer-create romacs-services-buffer-name)))
    (with-current-buffer buf
      (unless (derived-mode-p 'romacs-services-mode)
        (romacs-services-mode))
      (romacs-services--redraw))
    (pop-to-buffer buf)))

(add-hook 'romacs-service-change-hook #'romacs-services--redraw-if-open)
(add-hook 'romacs-service-registry-hook #'romacs-services--redraw-if-open)
(add-hook 'romacs-service-activity-hook #'romacs-services--redraw-if-open)

(provide 'romacs-services-ui)
;;; romacs-services-ui.el ends here
