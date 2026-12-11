;;; gnosis-model-explore.el --- Study a model scene -*- lexical-binding: t; -*-

;; Copyright (C) 2026 Free Software Foundation, Inc.
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; A study viewer over a managed model scene: orbit, pan and zoom it,
;; click a structure to see which targets contain the click, and turn the
;; picked target into an ordinary Find or Name card.  Dissect it too:
;; isolate, hide or fade (ghost) the picked structure, recolour the scene
;; from a palette, and undo each step.  The dissection is plain data,
;; (:hidden IDS :ghost IDS :colors ((ID . COLOR) ...) :palette N) over
;; mesh IDs, kept per viewer and drawn through
;; `gnosis-model-backend-display'.  A click is an observation of where
;; the learner pointed, never a submitted answer: nothing here grades,
;; schedules or records practice.  Agents address a viewer by its
;; id (`gnosis-model-explore-open', `-aim', `-observe', `-close'); a closed
;; or replaced viewer refuses, so a stale id never reads its successor.

;;; Code:

(require 'color)
(require 'gnosis-model)
(require 'romacs-key-hint)

(declare-function gnosis-agent-model-card-preview "gnosis-agent-model" (spec))
(declare-function gnosis-agent-model-card-save "gnosis-agent-model" (plan))
(declare-function gnosis-get-tags--unique "gnosis-tags")

(defface gnosis-model-explore-label
  '((t :inherit bold))
  "Face of the picked structure's name in the explorer header."
  :group 'gnosis)

(defface gnosis-model-explore-hint
  '((t :inherit shadow))
  "Face of the explorer header's hints."
  :group 'gnosis)

(defvar gnosis-model-explore--viewers (make-hash-table :test 'equal)
  "Viewer id -> its buffer, for the open explorers.")

(defvar gnosis-model-explore--count 0 "Viewers opened, for fresh ids.")

(defvar-local gnosis-model-explore--state nil
  "The explorer's plist: :id, :resource, :scene, :points, :owner, :labels,
:picks (a count), :pick (the latest observation), :highlight (cue target
IDs), :layers ((TARGET-ID . COLOR) ...), :dissection (see the
Commentary) and :undo (earlier dissections, latest first).")

(defcustom gnosis-model-explore-palettes
  '(nil ("#e8a87c" "#85b7e0" "#9fd49a" "#e9cf72" "#c6a1db" "#ef8e8e" "#79d0c4" "#d6b28a"))
  "Colour palettes `gnosis-model-explore-palette' cycles through.
Each palette is a list of colours given to the scene's meshes in turn,
or nil for every mesh in the bone colour."
  :type '(repeat (choice (const :tag "Bone" nil) (repeat color)))
  :group 'gnosis)

(defconst gnosis-model-explore--undo-depth 50
  "How many earlier dissections a viewer keeps for undo.")

(defconst gnosis-model-explore--whole '(:hidden nil :ghost nil :colors nil :palette 0)
  "The dissection of an untouched scene: every mesh solid and bone-coloured.")

(defun gnosis-model-explore--verified (resource)
  "Return (PATH VIEW SCENE POINTS) of managed scene RESOURCE, validated."
  (let* ((manifest (or (gnosis-model--manifest resource)
                       (user-error "Model scene unavailable: %s" resource)))
         (first (alist-get 'id (car (gnosis-model--targets manifest))))
         (resolved (gnosis-model-resolve
                    (cons resource (mapcar (lambda (n) (format "%s" n))
                                           (alist-get 'initial_view manifest)))
                    (list first)))
         (verified (nth 2 resolved)))
    (list (car resolved) (cadr resolved) (plist-get verified :manifest) (plist-get verified :points))))

(defun gnosis-model-explore--target-record (target)
  "Return TARGET alist as a plist record."
  (list :id (alist-get 'id target) :label (alist-get 'label target)
        :kind (format "%s" (alist-get 'kind target))))

(defun gnosis-model-explore--selection (selection)
  "Record surface SELECTION as the viewer's latest pick observation."
  (let ((state gnosis-model-explore--state))
    (when (and state (eq (plist-get selection :owner) (plist-get state :owner)))
      (let ((hit (and (plist-get selection :mesh) selection)))
        (setf (plist-get state :picks) (1+ (plist-get state :picks))
              (plist-get state :pick)
              (list :serial (plist-get state :picks)
                    :frame (plist-get selection :frame)
                    :mesh (plist-get hit :mesh) :face (plist-get hit :face)
                    :point (plist-get hit :point)
                    :targets (and hit (mapcar #'gnosis-model-explore--target-record
                                              (gnosis-model-hit-targets
                                               (plist-get state :scene) hit
                                               (plist-get state :points))))))
        (force-mode-line-update)))))

(defun gnosis-model-explore--header ()
  "Return the explorer's header line."
  (let* ((state gnosis-model-explore--state)
         (pick (plist-get state :pick))
         (targets (plist-get pick :targets))
         (status (gnosis-model-backend-get :status)))
    (concat " "
            (cond ((not (gnosis-model-backend-get :live))
                   (propertize (format "Unavailable: %s" status) 'face 'error))
                  ((null pick) (propertize "Drag to orbit, shift-drag to pan, wheel to zoom, click a structure"
                                           'face 'gnosis-model-explore-hint))
                  ((null targets) "No target here")
                  ((plist-get state :labels)
                   (propertize (mapconcat (lambda (target) (plist-get target :label)) targets ", ")
                               'face 'gnosis-model-explore-label))
                  (t (format "%d target%s here" (length targets) (if (cdr targets) "s" ""))))
            "  ")))

(defconst gnosis-model-explore--hints
  '((gnosis-model-explore-isolate . "isolate") (gnosis-model-explore-hide . "hide")
    (gnosis-model-explore-fade . "fade") (gnosis-model-explore-undo . "undo")
    (gnosis-model-explore-show-all . "show all") (gnosis-model-explore-palette . "colours")
    (gnosis-model-explore-save-find . "find card") (gnosis-model-explore-save-name . "name card")
    (gnosis-model-explore-author . "author targets") (gnosis-model-explore-quit . "quit"))
  "Commands the explorer header names, most useful first, with their labels.")

(defun gnosis-model-explore--header-line ()
  "Return the explorer's header line: its state, then the key hints that fit."
  (romacs-key-hints-after (gnosis-model-explore--header) gnosis-model-explore--hints
                          'gnosis-model-explore-hint))

(defvar-keymap gnosis-model-explore-mode-map
  :doc "Keys of a Gnosis model explorer, over the camera keys."
  "F" #'gnosis-model-explore-save-find
  "N" #'gnosis-model-explore-save-name
  "A" #'gnosis-model-explore-author
  "l" #'gnosis-model-explore-toggle-labels
  "i" #'gnosis-model-explore-isolate
  "h" #'gnosis-model-explore-hide
  "f" #'gnosis-model-explore-fade
  "u" #'gnosis-model-explore-undo
  "s" #'gnosis-model-explore-show-all
  "t" #'gnosis-model-explore-palette
  "q" #'gnosis-model-explore-quit)

(define-minor-mode gnosis-model-explore-mode
  "Study a Gnosis model scene: orbit, pan, zoom, click and dissect it.
A click shows which targets contain it; it is never an answer.
\\{gnosis-model-explore-mode-map}"
  :lighter " Explore"
  :interactive nil)

(defun gnosis-model-explore--retire ()
  "Forget the current buffer's viewer."
  (when-let* ((id (plist-get gnosis-model-explore--state :id)))
    (when (eq (gethash id gnosis-model-explore--viewers) (current-buffer))
      (remhash id gnosis-model-explore--viewers))))

(defconst gnosis-model-explore--beside-width 0.4
  "Fraction of the frame's width a viewer shown beside takes.")

(defconst gnosis-model-explore--beside
  `((display-buffer-reuse-window display-buffer-in-side-window display-buffer-no-window)
    (side . right) (slot . 1) (window-width . ,gnosis-model-explore--beside-width)
    (inhibit-same-window . t) (allow-no-window . t))
  "Display action of a viewer shown beside the learner's windows.
A right side window in a slot of its own, else none at all: display
never falls through to the learner's windows, such as a review beside
a chat, so none is ever covered or replaced.")

(defun gnosis-model-explore--beside-size ()
  "Return a canvas size fitting a viewer shown beside, in pixels."
  (let ((size (min 768 (floor (* gnosis-model-explore--beside-width (frame-pixel-width)))
                   (- (frame-pixel-height) (* 4 (frame-char-height))))))
    (when (< size 128) (user-error "Enlarge the frame to display a model canvas"))
    size))

(defun gnosis-model-explore--show (path view beside)
  "Open scene PATH at VIEW in a new viewer buffer and return it.
BESIDE shows it in a side window and keeps the selected one, so it
never takes the learner's focus or windows; otherwise it replaces the
selected window's buffer."
  (if beside
      (let* ((display-buffer-overriding-action gnosis-model-explore--beside)
             (buffer (save-selected-window
                       (gnosis-model-open path view (gnosis-model-explore--beside-size)))))
        (unless (get-buffer-window buffer)
          (kill-buffer buffer)
          (user-error "No room for a model viewer beside these windows"))
        buffer)
    (let ((display-buffer-overriding-action '(display-buffer-same-window)))
      (gnosis-model-open path view (gnosis-model--canvas-size)))))

(cl-defun gnosis-model-explore-open (resource &key view (labels t) highlight beside)
  "Open an explorer of managed scene RESOURCE; return its viewer id.
VIEW is (YAW PITCH ZOOM), default the scene's; LABELS nil hides the
picked structures' names (for unaided probes); HIGHLIGHT lists target
IDs painted as cues, refused when more than the viewer paints.  BESIDE
shows the viewer in a side window without selecting it, as an agent's
viewer opens beside the learner's work.  Signal if the native renderer
is unavailable."
  (pcase-let* ((`(,path ,initial ,scene ,points) (gnosis-model-explore--verified resource))
               (view (gnosis-model--view (or view initial)))
               (highlight (gnosis-model-explore--check-cues
                           (mapcar (lambda (id) (gnosis-model-target scene id)) highlight)))
               (buffer (gnosis-model-explore--show path view beside))
               (id (format "model-viewer-%d" (setq gnosis-model-explore--count
                                                   (1+ gnosis-model-explore--count)))))
    (with-current-buffer buffer
      (rename-buffer (format "*Gnosis model: %s*"
                             (or (alist-get 'label (car (alist-get 'objects scene))) id))
                     t)
      (setq gnosis-model-explore--state
            (list :id id :resource resource :scene scene :points points
                  :owner (gnosis-model-backend-get :owner) :labels labels
                  :picks 0 :pick nil :highlight (mapcar (lambda (target) (alist-get 'id target)) highlight)
                  :layers nil :dissection gnosis-model-explore--whole :undo nil))
      (gnosis-model-explore-mode 1)
      (setq-local header-line-format '(:eval (gnosis-model-explore--header-line)))
      (add-hook 'gnosis-model-backend-selection-hook #'gnosis-model-explore--selection nil t)
      (add-hook 'kill-buffer-hook #'gnosis-model-explore--retire nil t)
      ;; A new major mode tears the native attachment down: the viewer goes.
      (add-hook 'change-major-mode-hook #'gnosis-model-explore--retire nil t)
      (when highlight (gnosis-model-backend-cue highlight))
      (puthash id buffer gnosis-model-explore--viewers))
    id))

(defun gnosis-model-explore--buffer (id)
  "Return viewer ID's live buffer whose renderer is still its own, or signal."
  (let ((buffer (gethash id gnosis-model-explore--viewers)))
    (unless (and (buffer-live-p buffer)
                 (with-current-buffer buffer
                   (and (equal id (plist-get gnosis-model-explore--state :id))
                        (eq (plist-get gnosis-model-explore--state :owner)
                            (gnosis-model-backend-get :owner))
                        (gnosis-model-backend-get :owner))))
      (user-error "Model viewer %s is closed or replaced; open it again" id))
    buffer))

(defun gnosis-model-explore-observe (id)
  "Return what viewer ID shows now: its scene, renderer state and picks.
:pick is the learner's latest click as an observation, with :current
nil once the picture changed since or is not current yet; :targets lists the targets that
contain it.  No answer is submitted or graded."
  (with-current-buffer (gnosis-model-explore--buffer id)
    (let* ((state gnosis-model-explore--state)
           (pick (plist-get state :pick)))
      (list :viewer id :resource (plist-get state :resource)
            :live (and (gnosis-model-backend-get :live) t)
            :ready (and (gnosis-model-backend-get :ready) t)
            :status (gnosis-model-backend-get :status)
            :view (gnosis-model-backend-get :view)
            :target (gnosis-model-backend-get :target)
            :labels (and (plist-get state :labels) t)
            :highlight (plist-get state :highlight)
            :layers (plist-get state :layers)
            :display (plist-get state :dissection)
            :picks (plist-get state :picks)
            ;; A pick is current only on the picture shown now: the same
            ;; frame, with no request or renderer loss pending since.
            :pick (and pick (append (list :current (and (gnosis-model-backend-get :ready)
                                                        (equal (plist-get pick :frame)
                                                               (gnosis-model-backend-get :frame))
                                                        t))
                                    pick))))))

(defun gnosis-model-explore-close (id)
  "Close viewer ID, freeing its renderer resources."
  (kill-buffer (gnosis-model-explore--buffer id))
  t)

(defun gnosis-model-explore-viewers ()
  "Return the ids of the open viewers."
  (let (ids)
    (maphash (lambda (id buffer) (when (buffer-live-p buffer) (push id ids)))
             gnosis-model-explore--viewers)
    (sort ids #'string<)))

;;;; Dissection

(defun gnosis-model-explore--meshes (scene)
  "Return the mesh IDs of SCENE, in its order."
  (mapcar (lambda (object) (alist-get 'id object)) (alist-get 'objects scene)))

(defun gnosis-model-explore--with (dissection &rest pairs)
  "Return a copy of DISSECTION with the keys and values of PAIRS set."
  (let ((copy (copy-sequence dissection)))
    (while pairs
      (setq copy (plist-put copy (pop pairs) (pop pairs))))
    copy))

(defun gnosis-model-explore--dissect (dissection op meshes all)
  "Return DISSECTION after OP on mesh IDs MESHES; ALL lists every mesh.
OP is `hide', `ghost', `isolate' (ghost every other unhidden mesh),
`isolate-hide' (hide every other mesh) or `show-all'.  Lists keep the
scene's order.  Pure: DISSECTION is not changed."
  (let* ((in (lambda (ids) (seq-filter (lambda (mesh) (member mesh ids)) all)))
         (out (lambda (ids drop) (funcall in (seq-difference ids drop))))
         (hidden (plist-get dissection :hidden))
         (ghost (plist-get dissection :ghost))
         (rest (seq-difference all meshes)))
    (pcase-exhaustive op
      ('hide (setq hidden (funcall in (append hidden meshes)) ghost (funcall out ghost meshes)))
      ('ghost (setq ghost (funcall in (append ghost meshes)) hidden (funcall out hidden meshes)))
      ('isolate (setq ghost (funcall out rest hidden) hidden (funcall out hidden meshes)))
      ('isolate-hide (setq hidden (funcall in rest) ghost nil))
      ('show-all (setq hidden nil ghost nil)))
    (gnosis-model-explore--with dissection :hidden hidden :ghost ghost)))

(defun gnosis-model-explore--palette (dissection all)
  "Return DISSECTION coloured by the next of `gnosis-model-explore-palettes'.
Its meshes ALL take the palette's colours in turn."
  (let* ((index (mod (1+ (or (plist-get dissection :palette) 0))
                     (max 1 (length gnosis-model-explore-palettes))))
         (palette (nth index gnosis-model-explore-palettes)))
    (gnosis-model-explore--with
     dissection
     :colors (and palette (cl-loop for mesh in all for i from 0
                                   collect (cons mesh (nth (mod i (length palette)) palette))))
     :palette index)))

(defun gnosis-model-explore--display (dissection all)
  "Return `gnosis-model-backend-display' specs drawing DISSECTION on meshes ALL."
  (let ((colors (plist-get dissection :colors)))
    (cl-loop for mesh in all
             for mode = (cond ((member mesh (plist-get dissection :hidden)) 'hidden)
                              ((member mesh (plist-get dissection :ghost)) 'ghost))
             for color = (cdr (assoc mesh colors))
             when (or mode color)
             collect (append (list :mesh mesh :mode (or mode 'visible))
                             (and color (list :color color))))))

(defun gnosis-model-explore--apply (dissection &optional undo)
  "Draw DISSECTION in this viewer and make it current.
Unless UNDO, the dissection it replaces joins the undo ring.  Return
non-nil if the renderer drew it."
  (let* ((state gnosis-model-explore--state)
         (current (plist-get state :dissection)))
    (unless (or undo (equal current dissection))
      (setf (plist-get state :undo)
            (seq-take (cons current (plist-get state :undo)) gnosis-model-explore--undo-depth)))
    (setf (plist-get state :dissection) dissection)
    (force-mode-line-update)
    (gnosis-model-backend-display
     (gnosis-model-explore--display
      dissection (gnosis-model-explore--meshes (plist-get state :scene))))))

(defun gnosis-model-explore--mesh (scene id)
  "Return ID when it names a mesh of SCENE, else its target ID's mesh.
A mesh ID wins over a target of the same ID, so a dissection read from
a viewer's observation means the same meshes when sent back.  Signal
if ID names neither."
  (or (car (member id (gnosis-model-explore--meshes scene)))
      (alist-get 'mesh (seq-find (lambda (target) (equal id (alist-get 'id target)))
                                 (gnosis-model--targets scene)))
      (user-error "Unknown mesh or target: %s" id)))

(defun gnosis-model-explore--color (color)
  "Return COLOR, a colour name or #RRGGBB spec, or signal if unknown."
  (if (and (stringp color) (ignore-errors (or (color-values-from-color-spec color)
                                              (color-name-to-rgb color))))
      color
    (user-error "Unknown colour: %S" color)))

(defun gnosis-model-explore--resolve (scene display)
  "Return dissection DISPLAY with its target IDs resolved to SCENE's meshes.
DISPLAY is (:hidden IDS :ghost IDS :colors ((ID . COLOR) ...)); an ID
names a target or a mesh.  The palette index restarts at zero."
  (let* ((all (gnosis-model-explore--meshes scene))
         (meshes (lambda (ids) (mapcar (lambda (id) (gnosis-model-explore--mesh scene id)) ids)))
         (in (lambda (ids) (seq-filter (lambda (mesh) (member mesh ids)) all)))
         (hidden (funcall in (funcall meshes (plist-get display :hidden)))))
    (list :hidden hidden
          :ghost (funcall in (seq-difference (funcall meshes (plist-get display :ghost)) hidden))
          :colors (mapcar (lambda (pair) (cons (gnosis-model-explore--mesh scene (car pair))
                                               (gnosis-model-explore--color (cdr pair))))
                          (plist-get display :colors))
          :palette 0)))

(defun gnosis-model-explore--cues (scene highlight layers)
  "Return the cue targets of SCENE for HIGHLIGHT IDs and coloured LAYERS.
LAYERS is ((TARGET-ID . COLOR) ...); each of its targets carries a
`color' entry the backend paints it in."
  (append (mapcar (lambda (id) (gnosis-model-target scene id)) highlight)
          (mapcar (lambda (layer)
                    (cons (cons 'color (gnosis-model-explore--color (cdr layer)))
                          (gnosis-model-target scene (car layer))))
                  layers)))

(defun gnosis-model-explore--check-cues (cues)
  "Return CUES, or signal unless the attachment paints every one of them.
The backend observation's :cue-room says how many it paints."
  (let ((room (or (gnosis-model-backend-get :cue-room) 0)))
    (when (> (length cues) room)
      (user-error "This viewer paints at most %d highlighted targets, not %d"
                  room (length cues)))
    cues))

(defun gnosis-model-explore-aim (id &rest aim)
  "Re-aim open viewer ID in place by the plist AIM; return its observation.
Keys: :view (YAW PITCH ZOOM), looked at from the centre; :labels;
:highlight, target IDs painted as cues; :layers ((TARGET-ID . COLOR)
...), targets painted in their own colours beside the highlights;
:display, a dissection (:hidden IDS :ghost IDS :colors ((ID . COLOR)
...)) whose IDs name meshes, or targets standing for their meshes.
Keys left out keep their state.  Everything is checked before anything
changes, including that the highlights and layers fit the viewer."
  (with-current-buffer (gnosis-model-explore--buffer id)
    (let* ((state gnosis-model-explore--state)
           (scene (plist-get state :scene))
           (view (and (plist-get aim :view) (gnosis-model--view (plist-get aim :view))))
           (cues-p (or (plist-member aim :highlight) (plist-member aim :layers)))
           (highlight (plist-get (if (plist-member aim :highlight) aim state) :highlight))
           (layers (plist-get (if (plist-member aim :layers) aim state) :layers))
           (cues (and cues-p (gnosis-model-explore--cues scene highlight layers)))
           (display (and (plist-member aim :display)
                         (gnosis-model-explore--resolve scene (plist-get aim :display)))))
      (when cues-p (gnosis-model-explore--check-cues cues))
      (when view (gnosis-model-backend-set-view view (list 0 0 0)))
      (when (plist-member aim :labels)
        (setf (plist-get state :labels) (and (plist-get aim :labels) t)))
      (when cues-p
        (setf (plist-get state :highlight) highlight
              (plist-get state :layers) layers)
        (gnosis-model-backend-cue cues))
      (when display (gnosis-model-explore--apply display))
      (force-mode-line-update)))
  (gnosis-model-explore-observe id))

;;;; Commands

(defun gnosis-model-explore--dissect-picked (op)
  "Apply dissection OP (`gnosis-model-explore--dissect') to the picked mesh."
  (let* ((state gnosis-model-explore--state)
         (mesh (or (plist-get (plist-get state :pick) :mesh)
                   (user-error "Click a structure first"))))
    (gnosis-model-explore--apply
     (gnosis-model-explore--dissect (plist-get state :dissection) op (list mesh)
                                    (gnosis-model-explore--meshes (plist-get state :scene))))))

(defun gnosis-model-explore-isolate (&optional hide)
  "Isolate the picked structure: fade every other one to a ghost.
With prefix argument HIDE, hide the others instead."
  (interactive "P" gnosis-model-explore-mode)
  (gnosis-model-explore--dissect-picked (if hide 'isolate-hide 'isolate)))

(defun gnosis-model-explore-hide ()
  "Hide the picked structure."
  (interactive nil gnosis-model-explore-mode)
  (gnosis-model-explore--dissect-picked 'hide))

(defun gnosis-model-explore-fade ()
  "Fade the picked structure to a ghost that clicks pass through."
  (interactive nil gnosis-model-explore-mode)
  (gnosis-model-explore--dissect-picked 'ghost))

(defun gnosis-model-explore-show-all ()
  "Show every structure again, keeping their colours."
  (interactive nil gnosis-model-explore-mode)
  (let ((state gnosis-model-explore--state))
    (gnosis-model-explore--apply
     (gnosis-model-explore--dissect (plist-get state :dissection) 'show-all nil
                                    (gnosis-model-explore--meshes (plist-get state :scene))))))

(defun gnosis-model-explore-palette ()
  "Colour the structures from the next of `gnosis-model-explore-palettes'."
  (interactive nil gnosis-model-explore-mode)
  (let ((state gnosis-model-explore--state))
    (gnosis-model-explore--apply
     (gnosis-model-explore--palette (plist-get state :dissection)
                                    (gnosis-model-explore--meshes (plist-get state :scene))))))

(defun gnosis-model-explore-undo ()
  "Undo the latest dissection step."
  (interactive nil gnosis-model-explore-mode)
  (let ((state gnosis-model-explore--state))
    (unless (plist-get state :undo) (user-error "Nothing to undo"))
    (gnosis-model-explore--apply (pop (plist-get state :undo)) t)))

(defun gnosis-model-explore--picked ()
  "Return the picked target record, asking when the click hit several."
  (let* ((pick (or (plist-get gnosis-model-explore--state :pick)
                   (user-error "Click a structure first")))
         (targets (or (plist-get pick :targets) (user-error "No target where you clicked"))))
    (if (null (cdr targets)) (car targets)
      (let ((choices (mapcar (lambda (target) (cons (plist-get target :label) target)) targets)))
        (cdr (assoc (completing-read "Target: " choices nil t) choices))))))

(defun gnosis-model-explore--save (type)
  "Save a TYPE (\"find\" or \"name\") card for the picked target."
  (require 'gnosis-agent-model)
  (let* ((target (gnosis-model-explore--picked))
         (view (or (and (gnosis-model-backend-get :ready) (gnosis-model--card-view))
                   (user-error "Wait for the view to be ready")))
         (find (equal type "find"))
         (text (read-string (if find "Find card question: " "Name card answer: ")
                            (if find (format "Click the %s." (gnosis-model--label-phrase
                                                            (plist-get target :label)))
                              (plist-get target :label))))
         (tags (completing-read-multiple "Tags (separated by ,): " (gnosis-get-tags--unique)))
         (plan (gnosis-agent-model-card-preview
                (append (list :resource (plist-get gnosis-model-explore--state :resource)
                              :type type :target (plist-get target :id)
                              :view (vconcat view)
                              :tags (vconcat tags))
                        (if find (list :question text) (list :answer text))))))
    (when (y-or-n-p (format "Save %s card \"%s\" on %s? " (if find "Find" "Name")
                            (if find (plist-get plan :question) (aref (plist-get plan :answers) 0))
                            (plist-get target :label)))
      (let ((receipt (gnosis-agent-model-card-save plan)))
        (message "Saved thema %s" (plist-get receipt :thema-id))
        receipt))))

(defun gnosis-model-explore-save-find ()
  "Save a Find card asking for the picked structure at the current view."
  (interactive nil gnosis-model-explore-mode)
  (gnosis-model-explore--save "find"))

(defun gnosis-model-explore-save-name ()
  "Save a Name card for the picked structure at the current view."
  (interactive nil gnosis-model-explore-mode)
  (gnosis-model-explore--save "name"))

(defun gnosis-model-explore-toggle-labels ()
  "Show or hide the picked structures' names."
  (interactive nil gnosis-model-explore-mode)
  (setf (plist-get gnosis-model-explore--state :labels)
        (not (plist-get gnosis-model-explore--state :labels)))
  (force-mode-line-update))

(defun gnosis-model-explore-author ()
  "Author point and region targets and cards on this scene natively."
  (interactive nil gnosis-model-explore-mode)
  (let ((resource (plist-get gnosis-model-explore--state :resource)))
    (kill-buffer)
    (gnosis-model-author-scene resource
                               (completing-read-multiple "Tags (separated by ,): "
                                                         (gnosis-get-tags--unique)))))

(defun gnosis-model-explore-quit ()
  "Close the explorer and free its renderer resources."
  (interactive nil gnosis-model-explore-mode)
  (kill-buffer))

;;;###autoload
(defun gnosis-model-explore (resource)
  "Study model scene RESOURCE: orbit, zoom and click its structures.
Interactively, choose a managed scene."
  (interactive
   (list (let* ((choices (gnosis-model-explore--choices))
                (choice (completing-read "Scene: " choices nil t)))
           (cdr (assoc choice choices)))))
  (gnosis-model-explore-open resource))

(defun gnosis-model-explore--choices ()
  "Return (LABEL . RESOURCE) for every managed scene."
  (or (mapcar (pcase-lambda (`(,resource . ,manifest))
                (cons (format "%s (%d objects, %s)"
                              (alist-get 'label (car (alist-get 'objects manifest)))
                              (length (alist-get 'objects manifest))
                              (substring resource 0 8))
                      resource))
              (gnosis-model-managed-scenes))
      (user-error "No model scenes yet: import one with `gnosis-model-author-scene'")))

(provide 'gnosis-model-explore)
;;; gnosis-model-explore.el ends here
