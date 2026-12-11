;;; romacs-input.el --- Window-anchored floating glass inputs  -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Public entry point for window-anchored floating glass inputs (doc/ui.org).
;; Re-exports `romacs-input-core' (faces, pure geometry/formatting) and
;; `romacs-input-read' (synchronous single-line `romacs-input-read-string'),
;; and implements the multi-line collapsible-pill `romacs-input-session' API.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-layer)
(require 'romacs-input-core)
(require 'romacs-input-read)

;;; Multi-line collapsible-pill session (`romacs-input-session')

(cl-defstruct (romacs-input-session (:constructor romacs-input--session-make))
  "Window-anchored floating input session with optional collapsed 1-line pill."
  owner buffer pill-buffer frame pill-frame window
  (min-lines 1) (max-lines 10) (align 'center)
  (side-inset 16) (bottom-inset 22) (top-inset 12)
  header-fn rim-fn pill-fn extra-lines-fn placeholder on-pill-click
  placeholder-ov dismiss-map last-geom last-rim pill-last-geom
  open-p pill-open-p pending-pill-p suspended-p destroyed-p)

(defvar romacs-input--sessions nil
  "Live `romacs-input-session' instances registered for lifecycle tracking.")

(defvar-local romacs-input--session nil
  "The `romacs-input-session' attached to this companion input buffer.")

(defvar-local romacs-input--pill-session nil
  "The `romacs-input-session' owning this internal pill buffer.")

(defun romacs-input-session-dismiss ()
  "Dismiss the active floating input session and return focus to its owner."
  (interactive)
  (when (romacs-input-session-p romacs-input--session)
    (romacs-input-hide romacs-input--session t)))

(defun romacs-input-session-quit ()
  "Dismiss the active floating input session via `C-g'."
  (interactive)
  (romacs-input-session-dismiss))

(defun romacs-input--session-on-change (_beg _end _len)
  "Sync placeholder and refit the attached floating input session after edits."
  (when-let* ((session romacs-input--session)
              ((not (romacs-input-session-destroyed-p session))))
    (romacs-input-sync-placeholder
     (current-buffer)
     (romacs-input-session-placeholder-ov session)
     (romacs-input-session-placeholder session))
    (when (romacs-input-session-open-p session)
      (romacs-input-fit session (romacs-input-session-window session)))))

(defun romacs-input--buffer-killed ()
  "Destroy the floating input session attached to this dying companion buffer."
  (save-current-buffer
    (when-let* ((session romacs-input--session)
                ((romacs-input-session-p session)))
      (romacs-input-destroy session))))

(defun romacs-input--attach-buffer (session)
  "Install placeholder, auto-refit, and fallback dismiss keys on SESSION's buffer."
  (when-let* ((buf (romacs-input-session-buffer session))
              ((buffer-live-p buf)))
    (with-current-buffer buf
      (setq-local romacs-input--session session)
      (when-let* ((text (romacs-input-session-placeholder session)))
        (let ((ov (make-overlay (point-min) (point-min) nil t nil)))
          (setf (romacs-input-session-placeholder-ov session) ov)
          (romacs-input-sync-placeholder buf ov text)))
      (add-hook 'after-change-functions #'romacs-input--session-on-change 50 t)
      (add-hook 'kill-buffer-hook #'romacs-input--buffer-killed -50 t)
      (let ((local (current-local-map))
            (map (make-sparse-keymap))
            (bound nil))
        (unless (and local (or (lookup-key local [escape]) (lookup-key local [?\e])))
          (define-key map [escape] #'romacs-input-session-dismiss)
          (setq bound t))
        (unless (and local (lookup-key local (kbd "C-g")))
          (define-key map (kbd "C-g") #'romacs-input-session-quit)
          (setq bound t))
        (when bound
          (let ((entry (cons 'romacs-input--session map)))
            (setf (romacs-input-session-dismiss-map session) entry)
            (setq-local minor-mode-overriding-map-alist
                        (cons entry minor-mode-overriding-map-alist))))))))

(defun romacs-input--detach-buffer (session)
  "Remove placeholder overlay, refit hook, and fallback dismiss keys from SESSION."
  (when-let* ((buf (romacs-input-session-buffer session))
              ((buffer-live-p buf)))
    (with-current-buffer buf
      (remove-hook 'after-change-functions #'romacs-input--session-on-change t)
      (remove-hook 'kill-buffer-hook #'romacs-input--buffer-killed t)
      (when-let* ((ov (romacs-input-session-placeholder-ov session))
                  ((overlayp ov)))
        (delete-overlay ov))
      (when-let* ((entry (romacs-input-session-dismiss-map session)))
        (setq-local minor-mode-overriding-map-alist
                    (delq entry minor-mode-overriding-map-alist)))
      (when (eq romacs-input--session session)
        (setq-local romacs-input--session nil))))
  (setf (romacs-input-session-placeholder-ov session) nil
        (romacs-input-session-dismiss-map session) nil))

(defun romacs-input--session-tracked-p (session)
  "Non-nil when SESSION still needs global window-tracking hooks."
  (and (not (romacs-input-session-destroyed-p session))
       (buffer-live-p (romacs-input-session-owner session))
       (or (romacs-input-session-open-p session)
           (romacs-input-session-pill-open-p session)
           (romacs-input-session-pending-pill-p session)
           (romacs-input-session-suspended-p session))))

(defun romacs-input--sync-hooks ()
  "Install global window-tracking hooks iff any live session needs tracking."
  (let ((on (cl-some #'romacs-input--session-tracked-p romacs-input--sessions)))
    (dolist (hook '(window-configuration-change-hook window-size-change-functions))
      (if on (add-hook hook #'romacs-input--follow) (remove-hook hook #'romacs-input--follow)))))

(defun romacs-input--owner-killed ()
  "Destroy all floating input sessions owned by the dying buffer."
  (let ((owner (current-buffer)))
    (dolist (s (copy-sequence romacs-input--sessions))
      (when (eq (romacs-input-session-owner s) owner)
        (romacs-input-destroy s)))))
(put 'romacs-input--owner-killed 'permanent-local-hook t)

(cl-defun romacs-input-create
    (&key owner buffer (min-lines 1) (max-lines 10)
          (align 'center) (side-inset 16) (bottom-inset 22) (top-inset 12)
          header-fn rim-fn pill-fn extra-lines-fn
          placeholder on-pill-click)
  "Create a floating input session anchored to OWNER for companion BUFFER."
  (let ((session (romacs-input--session-make
                  :owner owner :buffer buffer
                  :min-lines min-lines :max-lines max-lines
                  :align align :side-inset side-inset
                  :bottom-inset bottom-inset :top-inset top-inset
                  :header-fn header-fn :rim-fn rim-fn
                  :pill-fn pill-fn :extra-lines-fn extra-lines-fn
                  :placeholder placeholder :on-pill-click on-pill-click)))
    (cl-pushnew session romacs-input--sessions :test #'eq)
    (romacs-input--attach-buffer session)
    (when (buffer-live-p owner)
      (with-current-buffer owner
        (add-hook 'kill-buffer-hook #'romacs-input--owner-killed nil t)))
    session))

(defun romacs-input-buffer-session (&optional buffer)
  "Return the live `romacs-input-session' attached to BUFFER, or nil.
BUFFER defaults to the current buffer."
  (let* ((buf (or buffer (current-buffer)))
         (s (and (buffer-live-p buf) (buffer-local-value 'romacs-input--session buf))))
    (and (romacs-input-session-p s) (not (romacs-input-session-destroyed-p s)) s)))

(defun romacs-input-visible-p (session)
  "Non-nil when SESSION's input child frame is currently visible."
  (let ((frame (romacs-input-session-frame session)))
    (and (frame-live-p frame) (frame-visible-p frame))))

(defun romacs-input-pill-visible-p (session)
  "Non-nil when SESSION's collapsed pill child frame is currently visible."
  (let ((frame (romacs-input-session-pill-frame session)))
    (and (frame-live-p frame) (frame-visible-p frame))))

(defun romacs-input-window-for (session &optional window)
  "Resolve the live window showing SESSION's owner buffer, or nil."
  (let ((owner (romacs-input-session-owner session)))
    (when (buffer-live-p owner)
      (let ((shows (lambda (w) (and (window-live-p w) (eq (window-buffer w) owner) w))))
        (or (funcall shows window)
            (funcall shows (selected-window))
            (funcall shows (romacs-input-session-window session))
            (get-buffer-window owner t))))))

(defun romacs-input--position-spec (session window)
  "Layer placement form for SESSION over WINDOW."
  (list (if (eq (romacs-input-session-align session) 'left) 'window-bottom 'window-bottom-center)
        window
        (romacs-input-session-side-inset session)
        (romacs-input-session-bottom-inset session)
        (romacs-input-session-top-inset session)))

(defun romacs-input--pill-click (event)
  "Handle mouse click EVENT on a collapsed floating input pill."
  (interactive "e")
  (when-let* ((win (posn-window (event-start event)))
              (buf (and (window-live-p win) (window-buffer win)))
              (session (buffer-local-value 'romacs-input--pill-session buf))
              ((not (romacs-input-session-destroyed-p session))))
    (let ((target (romacs-input-window-for session (romacs-input-session-window session))))
      (if-let* ((cb (romacs-input-session-on-pill-click session)))
          (funcall cb session target)
        (romacs-input-open session target)))))
(put 'romacs-input--pill-click 'completion-predicate #'ignore)

(defvar-keymap romacs-input--pill-map
  :doc "Mouse keymap on a collapsed floating input pill."
  "<mouse-1>" #'romacs-input--pill-click)

(defun romacs-input--ensure-pill-buffer (session)
  "Return SESSION's internal pill buffer, creating it once."
  (let ((existing (romacs-input-session-pill-buffer session)))
    (if (buffer-live-p existing)
        existing
      (let ((buf (generate-new-buffer " *romacs-input-pill*")))
        (with-current-buffer buf
          (setq-local mode-line-format nil header-line-format nil
                      truncate-lines t cursor-type nil buffer-read-only t
                      romacs-input--pill-session session)
          (face-remap-add-relative 'default 'romacs-input-surface)
          (use-local-map romacs-input--pill-map))
        (setf (romacs-input-session-pill-buffer session) buf)
        buf))))

(defun romacs-input--pill-fits-p (window session)
  "Non-nil when at least 1 pill row fits inside WINDOW's text rectangle."
  (when (window-live-p window)
    (let* ((root (romacs-layer--root-of (window-frame window)))
           (edges (window-edges window t nil t))
           (border (if romacs-layer-glass romacs-input--pill-padding 1))
           (avail-h (- (nth 3 edges) (nth 1 edges)
                       (romacs-input-session-top-inset session)
                       (romacs-input-session-bottom-inset session)
                       (* 2 border)))
           (avail-w (- (nth 2 edges) (nth 0 edges)
                       (* 2 (romacs-input-session-side-inset session))
                       (* 2 border))))
      (and (>= avail-h (max 1 (frame-char-height root)))
           (>= avail-w (* 8 (max 1 (frame-char-width root))))))))

(defun romacs-input--pill-hide (session)
  "Hide SESSION's pill child frame without altering `pending-pill-p'."
  (romacs-input--hide-frame (romacs-input-session-pill-frame session))
  (setf (romacs-input-session-pill-open-p session) nil
        (romacs-input-session-pill-last-geom session) nil))

(defun romacs-input--pill-show (session window label rim)
  "Render SESSION's 1-line pill with LABEL and RIM over WINDOW."
  (let* ((pill (romacs-input--ensure-pill-buffer session))
         (text (propertize label 'mouse-face 'highlight 'keymap romacs-input--pill-map))
         (cols (max 16 (1+ (string-width label))))
         (edge (or rim 'romacs-layer-glow))
         (geom (list (window-edges window t nil t) edge cols))
         (changed (or (not (romacs-input-pill-visible-p session))
                      (not (equal geom (romacs-input-session-pill-last-geom session))))))
    (with-current-buffer pill
      (unless (equal-including-properties text (buffer-string))
        (let ((inhibit-read-only t)) (erase-buffer) (insert text) (goto-char (point-min)))))
    (setf (romacs-input-session-window session) window
          (romacs-input-session-pill-last-geom session) geom)
    (when changed
      (let ((frame (romacs-layer-show
                    pill :position (romacs-input--position-spec session window)
                    :columns cols :lines 1 :max-lines 1
                    :parameters (romacs-input--pill-parameters edge))))
        (setf (romacs-input-session-pill-frame session) frame)))
    (setf (romacs-input-session-pill-open-p session) t)))

(defun romacs-input-sync-pill (session &optional window)
  "Synchronise SESSION's collapsed 1-line pill over WINDOW."
  (unless (romacs-input-session-destroyed-p session)
    (let* ((owner (romacs-input-session-owner session))
           (pill-fn (romacs-input-session-pill-fn session))
           (spec (and (not (romacs-input-session-open-p session))
                      (buffer-live-p owner) pill-fn (funcall pill-fn)))
           (label (if (consp spec) (car spec) spec))
           (rim (and (consp spec) (cdr spec))))
      (if (not (and (stringp label) (not (string-empty-p label))))
          (progn
            (setf (romacs-input-session-pending-pill-p session) nil)
            (romacs-input--pill-hide session))
        (setf (romacs-input-session-pending-pill-p session) t)
        (let ((win (romacs-input-window-for session window)))
          (if (and (romacs-input-active-p) win (romacs-input--pill-fits-p win session))
              (romacs-input--pill-show session win label rim)
            (romacs-input--pill-hide session))))
      (romacs-input--sync-hooks))))

(defun romacs-input-refresh-header (session)
  "Refresh SESSION's header line and glass rim without a full refit."
  (let ((buf (romacs-input-session-buffer session)))
    (when (buffer-live-p buf)
      (let* ((frame (romacs-input-session-frame session))
             (rim (or (and (romacs-input-session-rim-fn session)
                           (funcall (romacs-input-session-rim-fn session)))
                      'romacs-layer-glow))
             (cols (or (and (frame-live-p frame) (frame-text-cols frame)) 72)))
        (when (and (frame-live-p frame) romacs-layer-glass
                   (not (eq rim (romacs-input-session-last-rim session))))
          (setf (romacs-input-session-last-rim session) rim)
          (modify-frame-parameters frame `((romacs-layer-outline-face . ,rim)
                                           (romacs-layer-glow-face . ,rim))))
        (when-let* ((hfn (romacs-input-session-header-fn session)))
          (with-current-buffer buf
            (setq-local header-line-format (funcall hfn cols))))))))

(defun romacs-input--session-root (session &optional window frame)
  "Return the top-level root frame owning SESSION."
  (or (and (window-live-p window) (romacs-layer--root-of (window-frame window)))
      (and (frame-live-p frame) (romacs-layer--root-of frame))
      (romacs-layer--root-frame)))

(defun romacs-input--suspend-for-room (session win)
  "Hide SESSION's input frame over WIN because WIN is `:too-small'."
  (let* ((frame (romacs-input-session-frame session))
         (root (romacs-input--session-root session win frame))
         (return-p (romacs-input-should-return-focus-p nil (romacs-floater-focused-frame) frame)))
    (romacs-input--hide-frame frame)
    (setf (romacs-input-session-window session) win
          (romacs-input-session-open-p session) nil
          (romacs-input-session-suspended-p session) t
          (romacs-input-session-last-geom session) nil)
    (when return-p
      (romacs-input--restore-focus (romacs-input-session-owner session) win root))
    (romacs-input-sync-pill session win)))

(defun romacs-input--session-geometry (session win root)
  "Compute `romacs-input-geometry' for SESSION over WIN on ROOT."
  (let ((edges (window-edges win t nil t))
        (border (if romacs-layer-glass romacs-input--padding 1)))
    (cons edges
          (romacs-input-geometry
           (- (nth 2 edges) (nth 0 edges)) (- (nth 3 edges) (nth 1 edges))
           (frame-char-width root) (frame-char-height root) border
           (romacs-input-session-buffer session)
           (romacs-input-session-min-lines session)
           (romacs-input-session-max-lines session)
           :side-inset (romacs-input-session-side-inset session)
           :bottom-inset (romacs-input-session-bottom-inset session)
           :top-inset (romacs-input-session-top-inset session)
           :header-lines (if (romacs-input-session-header-fn session) 1 0)
           :extra-lines-fn (romacs-input-session-extra-lines-fn session)))))

(defun romacs-input--apply-fit (session win root edges geom force)
  "Show or update SESSION's frame over WIN on ROOT for EDGES and GEOM."
  (let* ((buf (romacs-input-session-buffer session))
         (rim (or (and (romacs-input-session-rim-fn session)
                       (funcall (romacs-input-session-rim-fn session)))
                  'romacs-layer-glow))
          (sig (list edges geom rim))
          (changed (or force (not (romacs-input-visible-p session))
                       (not (equal sig (romacs-input-session-last-geom session))))))
    (setf (romacs-input-session-window session) win
          (romacs-input-session-suspended-p session) nil
          (romacs-input-session-last-geom session) sig)
    (when changed
      (setf (romacs-input-session-last-rim session) rim)
      (let ((frame (romacs-layer-show
                    buf :position (romacs-input--position-spec session win) :root root
                    :columns (plist-get geom :columns) :lines (plist-get geom :lines)
                    :max-lines (max 1 (plist-get geom :lines))
                    :parameters (romacs-input--frame-parameters rim))))
        (setf (romacs-input-session-frame session) frame)
        (when (frame-live-p frame)
          (set-window-margins (frame-root-window frame) 1 1)))
      (if (> (plist-get geom :header) 0)
          (romacs-input-refresh-header session)
        (with-current-buffer buf (setq-local header-line-format nil))))
    (when (and (frame-live-p (romacs-input-session-frame session)) (plist-get geom :fits))
      (romacs-input--show-top (frame-root-window (romacs-input-session-frame session))))
    (romacs-input-session-frame session)))

(defun romacs-input-fit (session &optional window force)
  "Position and size SESSION's floating input over WINDOW (skipping no-ops)."
  (let* ((buf (romacs-input-session-buffer session))
         (win (romacs-input-window-for session window)))
    (when (and (not (romacs-input-session-destroyed-p session))
               (buffer-live-p buf) win (romacs-input-active-p))
      (let* ((root (romacs-layer--root-of (window-frame win)))
             (pair (romacs-input--session-geometry session win root))
             (edges (car pair))
             (geom (cdr pair)))
        (if (plist-get geom :too-small)
            (progn (romacs-input--suspend-for-room session win) nil)
          (romacs-input--apply-fit session win root edges geom force))))))

(defun romacs-input-open (session &optional window initial-text)
  "Open and focus SESSION's floating input over WINDOW.
When INITIAL-TEXT is a character or string, insert it at the end of BUFFER."
  (unless (romacs-input-session-destroyed-p session)
    (let* ((win (or (romacs-input-window-for session window) (selected-window)))
           (buf (romacs-input-session-buffer session)))
      (setf (romacs-input-session-open-p session) t
            (romacs-input-session-suspended-p session) nil
            (romacs-input-session-pending-pill-p session) nil)
      (romacs-input--pill-hide session)
      (let ((frame (romacs-input-fit session win t)))
        (unless (or (frame-live-p frame) (romacs-input-session-suspended-p session))
          (setf (romacs-input-session-open-p session) nil))
        (romacs-input--sync-hooks)
        (when (frame-live-p frame)
          (select-frame-set-input-focus frame)
          (select-window (frame-root-window frame)))
        (when (and initial-text (buffer-live-p buf))
          (with-current-buffer buf
            (goto-char (point-max))
            (insert (if (characterp initial-text) (char-to-string initial-text) initial-text))))
        frame))))

(defun romacs-input-hide (session &optional return-focus)
  "Hide SESSION's floating input, conditionally restoring focus and syncing pill."
  (unless (romacs-input-session-destroyed-p session)
    (let* ((frame (romacs-input-session-frame session))
           (win (romacs-input-session-window session))
           (root (romacs-input--session-root session win frame))
           (return-p (romacs-input-should-return-focus-p return-focus (romacs-floater-focused-frame) frame)))
      (setf (romacs-input-session-open-p session) nil
            (romacs-input-session-suspended-p session) nil
            (romacs-input-session-last-geom session) nil)
      (romacs-input--hide-frame frame)
      (when return-p
        (romacs-input--restore-focus (romacs-input-session-owner session) win root))
      (romacs-input-sync-pill session win))))

(defun romacs-input-other-window (session count)
  "Focus SESSION's root frame and owner window, then call `(other-window COUNT)'."
  (let* ((win (romacs-input-session-window session))
         (root (romacs-input--session-root session win (romacs-input-session-frame session))))
    (when (frame-live-p root) (select-frame-set-input-focus root))
    (when (window-live-p win) (select-window win))
    (other-window count)))

(defun romacs-input-destroy (session)
  "Hide and tear down SESSION's frames, pill buffer, and tracking state."
  (unless (romacs-input-session-destroyed-p session)
    (let* ((frame (romacs-input-session-frame session))
           (win (romacs-input-session-window session))
           (root (romacs-input--session-root session win frame))
           (return-p (romacs-input-should-return-focus-p nil (romacs-floater-focused-frame) frame)))
      (setf (romacs-input-session-destroyed-p session) t
            (romacs-input-session-open-p session) nil
            (romacs-input-session-pill-open-p session) nil
            (romacs-input-session-pending-pill-p session) nil
            (romacs-input-session-suspended-p session) nil)
      (setq romacs-input--sessions (delq session romacs-input--sessions))
      (romacs-input--detach-buffer session)
      (romacs-input--hide-frame frame)
      (romacs-input--hide-frame (romacs-input-session-pill-frame session))
      (when-let* ((pbuf (romacs-input-session-pill-buffer session))
                  ((buffer-live-p pbuf)))
        (kill-buffer pbuf))
      (setf (romacs-input-session-pill-buffer session) nil
            (romacs-input-session-frame session) nil
            (romacs-input-session-pill-frame session) nil)
      (when return-p
        (romacs-input--restore-focus (romacs-input-session-owner session) win root))
      (romacs-input--sync-hooks))))

(defun romacs-input--follow (&optional _frame)
  "Reconcile all tracked floating input sessions after window changes."
  (dolist (s (copy-sequence romacs-input--sessions))
    (let ((owner (romacs-input-session-owner s)))
      (cond
       ((or (romacs-input-session-destroyed-p s) (not (buffer-live-p owner)))
        (romacs-input-destroy s))
       ((romacs-input-session-open-p s)
        (let ((win (romacs-input-session-window s)))
          (if (and (window-live-p win) (eq (window-buffer win) owner))
              (romacs-input-fit s win)
            (romacs-input-hide s nil))))
       ((romacs-input-session-suspended-p s)
        (let* ((kept (romacs-input-session-window s))
               (win (if (and (window-live-p kept) (eq (window-buffer kept) owner))
                        kept
                      (romacs-input-window-for s))))
          (if (not win)
              (romacs-input--pill-hide s)
            (let ((frame (romacs-input-fit s win t)))
              (when frame
                (setf (romacs-input-session-open-p s) t
                      (romacs-input-session-suspended-p s) nil)
                (romacs-input--pill-hide s))))))
       ((or (romacs-input-session-pill-open-p s) (romacs-input-session-pending-pill-p s))
        (let* ((kept (romacs-input-session-window s))
               (win (and (window-live-p kept) (eq (window-buffer kept) owner) kept)))
          (romacs-input-sync-pill s win))))))
  (romacs-input--sync-hooks))

(defun romacs-input--refresh-session-cursors (&rest _)
  "Refresh child-frame `cursor-color' on open sessions after face changes."
  (when-let* ((cursor (romacs-input--cursor-color)))
    (dolist (s romacs-input--sessions)
      (let ((frame (romacs-input-session-frame s)))
        (when (frame-live-p frame)
          (set-frame-parameter frame 'cursor-color cursor))))))

(add-hook 'romacs-chrome-faces-functions #'romacs-input--refresh-session-cursors 10)

(provide 'romacs-input)
;;; romacs-input.el ends here
