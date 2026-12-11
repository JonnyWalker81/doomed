;;; gnosis-model-camera.el --- Model camera geometry -*- lexical-binding: t; -*-

;; Copyright (C) 2026 Free Software Foundation, Inc.
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Pure camera helpers shared by review and scene authoring.  A view is
;; (YAW PITCH ZOOM) in degrees.  The native renderer and validator rotate
;; a normalized scene point P = (world - CENTRE) / RADIUS by
;; Ry(YAW) Rx(PITCH) into Q and project Q's x and y at clip coordinates
;; Q * ZOOM * 0.8; larger Q z is nearer.
;;
;; 9-view occlusion and visibility testing runs natively in Rust via
;; `romacs-model-validate-scene' (`romacs_display_protocol::model::camera').

;;; Code:

(require 'cl-lib)
(require 'seq)

(defcustom gnosis-model-camera-variation '(25 15 0.1)
  "Bounds of the starting camera varied on each model review, or nil.
A list (YAW PITCH ZOOM): each review starts within YAW and PITCH degrees
and a ZOOM fraction of the authored camera, at a view that keeps the
target about as visible as the authored camera does.  The choice is
deterministic for a thema and its number of reviews.  Nil always starts
at the authored camera.  Authoring and feedback are never varied.
Cameras are prepared with the card for the bounds then in effect; a card
prepared under other bounds starts at the authored camera."
  :type '(choice (const :tag "Authored camera" nil)
                 (list (number :tag "Yaw degrees")
                       (number :tag "Pitch degrees")
                       (number :tag "Zoom fraction")))
  :group 'gnosis)

(defconst gnosis-model-camera--offsets
  '((1 0 0) (-1 0 0) (0.6 1 0.5) (-0.6 -1 -0.5)
    (1 -0.6 -1) (-1 0.6 1) (0.4 -1 1) (-0.4 1 -1))
  "Candidate offsets as fractions of the variation bounds, in a fixed order.")

(defun gnosis-model-camera-unwrap (view reference)
  "Return VIEW with angles shifted by whole revolutions toward REFERENCE.
Renderers report angles wrapped to 0..360; authored cameras keep the
author's sign, so -30 stays -30 rather than becoming 330."
  (append (cl-mapcar (lambda (angle initial)
                       (+ angle (* 360 (round (/ (- initial angle) 360.0)))))
                     (seq-take view 2) (seq-take reference 2))
          (list (nth 2 view))))

(defun gnosis-model-camera--rotation (view)
  "Return the rows of Ry(yaw) Rx(pitch) for VIEW as a nine-float vector."
  (let* ((yaw (degrees-to-radians (float (nth 0 view))))
         (pitch (degrees-to-radians (float (nth 1 view))))
         (cy (cos yaw)) (sy (sin yaw)) (cp (cos pitch)) (sp (sin pitch)))
    (vector cy (* sy sp) (* sy cp)
            0.0 cp (- sp)
            (- sy) (* cy sp) (* cy cp))))

(defun gnosis-model-camera-project (view point)
  "Return clip (X Y DEPTH) of normalized POINT seen from VIEW.
X and Y lie in -1..1 on the picture; larger DEPTH is nearer."
  (let ((r (gnosis-model-camera--rotation view))
        (scale (* 0.8 (nth 2 view)))
        (x (nth 0 point)) (y (nth 1 point)) (z (nth 2 point)))
    (list (* scale (+ (* (aref r 0) x) (* (aref r 1) y) (* (aref r 2) z)))
          (* scale (+ (* (aref r 3) x) (* (aref r 4) y) (* (aref r 5) z)))
          (+ (* (aref r 6) x) (* (aref r 7) y) (* (aref r 8) z)))))

(defun gnosis-model-camera-candidates (view bounds)
  "Return varied cameras around VIEW within BOUNDS, a (YAW PITCH ZOOM) list.
Each candidate moves VIEW by fixed fractions of BOUNDS, never further:
yaw and pitch by at most their bounds in degrees and zoom by at most its
bound as a fraction of VIEW's zoom, kept within 0.1..64.  VIEW itself is
not listed, so zero bounds give no candidates."
  (pcase-let ((`(,yaw ,pitch ,zoom) view)
              (`(,dyaw ,dpitch ,dzoom) bounds))
    (seq-filter
     (lambda (candidate)
       (pcase-let ((`(,y ,p ,z) candidate))
         (and (not (and (= y yaw) (= p pitch) (= z zoom)))
              ;; Guard against rounding past a bound.
              (<= (abs (- y yaw)) dyaw)
              (<= (abs (- p pitch)) dpitch)
              (<= (abs (- z zoom)) (* dzoom zoom)))))
     (delete-dups
      (mapcar (lambda (offset)
                (list (float (+ yaw (* dyaw (nth 0 offset))))
                      (float (+ pitch (* dpitch (nth 1 offset))))
                      (float (max 0.1 (min 64 (+ zoom (* zoom dzoom (nth 2 offset))))))))
              gnosis-model-camera--offsets)))))

(defun gnosis-model-camera-choose (views id count)
  "Return the view among VIEWS for thema ID's COUNTth review, or nil.
Successive counts step through VIEWS from an ID-specific offset."
  (when views
    (let ((offset (string-to-number
                   (substring (secure-hash 'sha256 (format "%s" id)) 0 6) 16)))
      (nth (mod (+ offset count) (length views)) views))))

(provide 'gnosis-model-camera)
;;; gnosis-model-camera.el ends here
