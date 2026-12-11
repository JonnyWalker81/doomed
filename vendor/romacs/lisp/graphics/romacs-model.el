;;; romacs-model.el --- Native 3D model views -*- lexical-binding: t -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Romacs extension (experimental): OBJ scenes drawn natively by the GPU
;; renderer inside an ordinary buffer.  A MODEL is an opaque handle owning
;; one native surface: collecting the handle frees the surface (a
;; finalizer), as does `romacs-model-destroy'.  It is shown by a
;; `(surface :id ID ...)' display spec and loaded asynchronously.
;;
;;   (setq m (romacs-model-create
;;            :meshes '(("humerus" "/data/humerus.obj" SHA256-OR-NIL) ...)
;;            :view '(0 -90 1.1) :callback #'my-model-callback))
;;   (romacs-model-insert m)                 ; glyph at point
;;   (romacs-model-open MESHES :name "Arm")  ; standalone buffer
;;
;; Requests (`romacs-model-set-view', `-set-highlight', `-resize',
;; `-freeze') return a request number.  `romacs-model-current-p' is non-nil
;; once the renderer has settled the latest request and presents the latest
;; picture in every window showing MODEL.  The callback is called with
;; (MODEL EVENT PLIST) for the events `ready', `failed', `error', `view',
;; `readiness' and `pick'; a `pick' is delivered only when it names the
;; picture Lisp holds as current when the callback runs, with its hit
;; mesh given by ID.
;;
;; `romacs-model-set-highlight' paints either one target (or a selected
;; mesh) in the highlight colour, or up to
;; `romacs-model-max-highlight-layers' coloured :layers at once.  Clients
;; detect layer support with
;;   (and (fboundp 'romacs-model-capabilities)
;;        (memq 'highlight-layers (romacs-model-capabilities)))
;;
;; `romacs-model-set-display' draws each mesh solid, as a translucent
;; ghost (by default click-through) or not at all, in its own colour;
;; clients test for `display-state' in `romacs-model-capabilities'.
;;
;; Left-dragging a model orbits it, Shift-dragging pans it, a click picks
;; and the wheel zooms.  The library is three layers: romacs-model-core.el
;; (handles, requests, events), romacs-model-camera.el (camera commands)
;; and this file (glyph keymaps, insertion, standalone buffers).
;; Mesh IDs never reach the renderer: they are mapped to indices here.
;;
;; The renderer's events arrive as special events `(romacs-model ID TYPE
;; PLIST)', which `special-event-map' runs at once, inside a read too
;; (`romacs-model--handle-event').

;;; Code:

(require 'romacs-model-core)
(require 'romacs-model-camera)

;; Core's entry points load this whole library, keymaps and commands too.
;;;###autoload (autoload 'romacs-model-available-p "romacs-model")
;;;###autoload (autoload 'romacs-model-create "romacs-model")
;;;###autoload (autoload 'romacs-model-capabilities "romacs-model")

;;;; Keymaps and commands

(defvar romacs-model-mouse-map
  (let ((map (make-sparse-keymap)))
    (dolist (prefix '("" "S-"))
      (define-key map (vector (intern (concat prefix "down-mouse-1"))) #'romacs-model-mouse-select)
      (define-key map (vector (intern (concat prefix "mouse-1"))) #'ignore)
      (define-key map (vector (intern (concat prefix "drag-mouse-1"))) #'ignore))
    map)
  "Mouse bindings every model glyph has, searched before its keymap.")

(defvar romacs-model-view-map
  (let ((map (make-sparse-keymap)))
    (define-key map "f" #'romacs-model-yaw-forward)
    (define-key map "b" #'romacs-model-yaw-backward)
    (define-key map "n" #'romacs-model-pitch-next)
    (define-key map "p" #'romacs-model-pitch-previous)
    (define-key map "+" #'romacs-model-zoom-in)
    (define-key map "-" #'romacs-model-zoom-out)
    (define-key map "0" #'romacs-model-reset-view)
    (define-key map [S-left] #'romacs-model-pan-left)
    (define-key map [S-right] #'romacs-model-pan-right)
    (define-key map [S-up] #'romacs-model-pan-up)
    (define-key map [S-down] #'romacs-model-pan-down)
    map)
  "Default keymap of an inserted model glyph: camera keys.")

(defvar romacs-model-view-mode-map
  (let ((map (make-sparse-keymap)))
    (set-keymap-parent map (make-composed-keymap romacs-model-view-map
                                                 special-mode-map))
    (define-key map "q" #'quit-window)
    map)
  "Keymap of `romacs-model-view-mode': camera keys and `q'.")

(define-derived-mode romacs-model-view-mode special-mode "Model"
  "Major mode of a standalone native model buffer.
\\{romacs-model-view-mode-map}"
  :interactive nil)

;;;; Insertion

(defun romacs-model--detach (model entry)
  "Blank MODEL's glyphs in the buffer ENTRY attaches it to; forget it.
Nothing of MODEL stays there: a later resize cannot revive an old
glyph, and the camera keys no longer find MODEL in that buffer."
  (let ((old (romacs-model--entry-buffer entry)))
    (romacs-model--map-glyphs
     old model
     (lambda (start end)
       (with-silent-modifications
         (remove-text-properties start end
                                 '(display nil keymap nil romacs-model nil)))))
    (when (buffer-live-p old)
      (with-current-buffer old
        (when romacs-model--attached (remhash model romacs-model--attached))
        (when (eq romacs-model--buffer-model model)
          (setq romacs-model--buffer-model nil))))
    (setf (romacs-model--entry-buffer entry) nil)))

(defun romacs-model-insert (model &rest plist)
  "Insert MODEL's glyph at point and attach MODEL to the current buffer.
A model is attached to one buffer: inserting it elsewhere moves it,
and killing that buffer destroys MODEL.  PLIST keys:
:keymap  the glyph's keymap (default `romacs-model-view-map', nil
         for none); `romacs-model-mouse-map' always comes first.
:string  the text carrying the glyph, not empty (default \" \")."
  (let* ((entry (romacs-model--entry model))
         (keymap (if (plist-member plist :keymap)
                     (plist-get plist :keymap)
                   romacs-model-view-map))
         (string (or (plist-get plist :string) " ")))
    (when (eq (car (romacs-model--entry-status entry)) 'destroyed)
      (error "Model is destroyed"))
    (unless (and (stringp string) (> (length string) 0))
      (error "Model :string must be a non-empty string"))
    ;; Do not transfer attachment until insertion succeeds: a read-only
    ;; destination must leave the old glyph live.
    (insert (propertize string
                        'display (romacs-model--display-spec model entry)
                        'keymap (make-composed-keymap
                                 (delq nil (list romacs-model-mouse-map
                                                 keymap)))
                        'romacs-model model
                        'rear-nonsticky t))
    (unless (eq (romacs-model--entry-buffer entry) (current-buffer))
      (romacs-model--detach model entry)
      (romacs-model--attach model))
    (setf (romacs-model--entry-buffer entry) (current-buffer))
    (add-hook 'kill-buffer-hook #'romacs-model--kill-buffer nil t)
    nil))

;;;###autoload
(defun romacs-model-open (meshes &rest plist)
  "Show MESHES in a buffer *Model: NAME* in `romacs-model-view-mode'.
MESHES and PLIST are as for `romacs-model-create', plus :name
\(default: the first mesh ID).  Return the buffer."
  (let* ((name (or (plist-get plist :name) (car (car meshes))))
         (model (apply #'romacs-model-create :meshes meshes plist))
         (buffer (get-buffer-create (format "*Model: %s*" name))))
    (with-current-buffer buffer
      ;; A reused buffer drops the model it showed before.
      (romacs-model--kill-buffer)
      (romacs-model-view-mode)
      (setq romacs-model--buffer-model model)
      (let ((inhibit-read-only t))
        (erase-buffer)
        (romacs-model-insert model))
      (goto-char (point-min)))
    (pop-to-buffer buffer)
    buffer))

(provide 'romacs-model)
;;; romacs-model.el ends here
