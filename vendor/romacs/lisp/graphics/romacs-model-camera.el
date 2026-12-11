;;; romacs-model-camera.el --- Camera commands for native models -*- lexical-binding: t -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Romacs extension (experimental): the commands `romacs-model-view-map'
;; and `romacs-model-mouse-map' bind over a native model: turn, tilt,
;; zoom, pan and reset its camera, and the mouse press that hands a drag
;; to the renderer.  romacs-model.el, which binds them, requires this.

;;; Code:

(require 'cl-lib)
(require 'romacs-model-core)

(defvar-local romacs-model--buffer-model nil
  "The model of a `romacs-model-view-mode' buffer.")

(defun romacs-model-mouse-select (event)
  "Select the window of mouse EVENT and move point to its position.
Bound on `down-mouse-1' over a model so the press never starts
`mouse-drag-region': the renderer owns the drag (orbit and pick)."
  (interactive "e")
  (let* ((posn (event-start event))
         (window (posn-window posn))
         (pos (posn-point posn)))
    (when (window-live-p window)
      (select-window window)
      (when (integer-or-marker-p pos)
        (goto-char pos)))))

(defun romacs-model--at-point ()
  "Return the model at point, or the current buffer's model."
  (or (get-char-property (point) 'romacs-model)
      (and (> (point) (point-min))
           (get-char-property (1- (point)) 'romacs-model))
      romacs-model--buffer-model
      (user-error "No model here")))

(defun romacs-model--nudge (dyaw dpitch zoom-factor)
  "Turn the model at point by DYAW, DPITCH degrees; scale zoom by ZOOM-FACTOR."
  (let* ((model (romacs-model--at-point))
         (view (romacs-model-view model)))
    (romacs-model-set-view model
                            (+ (nth 0 view) dyaw)
                            (+ (nth 1 view) dpitch)
                            (min (cdr romacs-model-zoom-range)
                                 (max (car romacs-model-zoom-range)
                                      (* (nth 2 view) zoom-factor))))))

(defun romacs-model-yaw-forward ()
  "Turn the model at point by 15 degrees of yaw."
  (interactive)
  (romacs-model--nudge 15 0 1))

(defun romacs-model-yaw-backward ()
  "Turn the model at point by -15 degrees of yaw."
  (interactive)
  (romacs-model--nudge -15 0 1))

(defun romacs-model-pitch-next ()
  "Tilt the model at point by 15 degrees of pitch."
  (interactive)
  (romacs-model--nudge 0 15 1))

(defun romacs-model-pitch-previous ()
  "Tilt the model at point by -15 degrees of pitch."
  (interactive)
  (romacs-model--nudge 0 -15 1))

(defun romacs-model-zoom-in ()
  "Zoom the model at point in by 10%."
  (interactive)
  (romacs-model--nudge 0 0 1.1))

(defun romacs-model-zoom-out ()
  "Zoom the model at point out by 10%."
  (interactive)
  (romacs-model--nudge 0 0 (/ 1 1.1)))

(defun romacs-model-reset-view ()
  "Return the model at point to the view it was created with, centred."
  (interactive)
  (let ((model (romacs-model--at-point)))
    (apply #'romacs-model-set-view model
           (append (romacs-model--entry-initial-view (romacs-model--entry model))
                   (list (list 0 0 0))))))

(defcustom romacs-model-pan-step 0.1
  "Fraction of a model's frame a pan command moves the view by."
  :type 'number
  :group 'romacs-model)

(defun romacs-model--panned (view target dx dy)
  "Return TARGET moved by DX, DY across the screen for camera VIEW.
VIEW is (YAW PITCH ZOOM); DX and DY are fractions of the frame's
short edge, positive right and up, so the model follows: it moves
the way a pointer drag does.  Each coordinate stays within 2."
  (let* ((yaw (degrees-to-radians (nth 0 view)))
         (pitch (degrees-to-radians (nth 1 view)))
         (scale (/ 1.0 (* 0.8 (nth 2 view))))
         (cx (* -2 dx scale))
         (cy (* -2 dy scale))
         (step (list (* (cos yaw) cx)
                     (+ (* (sin yaw) (sin pitch) cx) (* (cos pitch) cy))
                     (- (* (sin yaw) (cos pitch) cx) (* (sin pitch) cy)))))
    (cl-mapcar (lambda (p d) (max -2.0 (min 2.0 (+ p d)))) target step)))

(defun romacs-model-pan (model dx dy)
  "Pan MODEL by DX, DY times `romacs-model-pan-step', as a drag would.
Positive DX moves the model right and positive DY up.  Return the
request number."
  (let ((view (romacs-model-view model)))
    (apply #'romacs-model-set-view model
           (append view (list (romacs-model--panned
                               view (romacs-model-target model)
                               (* dx romacs-model-pan-step)
                               (* dy romacs-model-pan-step)))))))

(defun romacs-model-pan-left ()
  "Move the model at point left by `romacs-model-pan-step'."
  (interactive)
  (romacs-model-pan (romacs-model--at-point) -1 0))

(defun romacs-model-pan-right ()
  "Move the model at point right by `romacs-model-pan-step'."
  (interactive)
  (romacs-model-pan (romacs-model--at-point) 1 0))

(defun romacs-model-pan-up ()
  "Move the model at point up by `romacs-model-pan-step'."
  (interactive)
  (romacs-model-pan (romacs-model--at-point) 0 1))

(defun romacs-model-pan-down ()
  "Move the model at point down by `romacs-model-pan-step'."
  (interactive)
  (romacs-model-pan (romacs-model--at-point) 0 -1))

(defun romacs-model--command-p (_symbol buffer)
  "Whether BUFFER has a model at point for the camera commands."
  (with-current-buffer buffer (ignore-error user-error (romacs-model--at-point))))

(dolist (command '( romacs-model-yaw-forward romacs-model-yaw-backward romacs-model-pitch-next
                    romacs-model-pitch-previous romacs-model-zoom-in romacs-model-zoom-out
                    romacs-model-reset-view romacs-model-pan-left romacs-model-pan-right
                    romacs-model-pan-up romacs-model-pan-down))
  (put command 'completion-predicate #'romacs-model--command-p))

;; Its press on a glyph is what it needs: M-x has no event to give it.
(put 'romacs-model-mouse-select 'completion-predicate #'ignore)

(provide 'romacs-model-camera)
;;; romacs-model-camera.el ends here
