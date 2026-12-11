;;; romacs-sections.el --- Foldable nested sections in a read-only buffer  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; A section is a heading line and a body below it, which may hold more
;; sections.  Its struct is the `romacs-section' text property of its text,
;; the innermost section's where sections nest; a body folds through the
;; `invisible' property, never by deleting and inserting it again.
;;
;; `romacs-sections-insert' inserts one at point.  A section made with a
;; FILL function gets its body the first time it expands: FILL runs once,
;; and inserts the body then or later, through `romacs-sections-fill'.
;; A mode lays its buffer out in `romacs-sections-mode', which folds,
;; moves between headings and goes to a section's parent.

;;; Code:

(require 'cl-lib)

(cl-defstruct (romacs-section (:constructor romacs-section--make) (:copier nil))
  "A heading line and its body: START and END markers, the heading the line
at START.  DATA is the owner's; PARENT and CHILDREN, oldest first, nest it;
HIDDEN folds the body; FILL, until it runs, makes the body.  HEADING, when
a function of whether the body shows, draws the heading line again each
time it folds or unfolds."
  data parent children hidden fill start end heading)

(defvar-local romacs-sections--roots nil
  "This buffer's top-level sections, oldest first.")

(defvar romacs-sections--parent nil
  "The section sections inserted now belong to, nil at top level.")

(defvar-local romacs-sections-fill-many-function nil
  "Nil, or a function filling several sections in one go.
`romacs-sections-expand-all' calls it with the sections whose FILL has not
run yet, in buffer order, before it expands them; their FILL never runs.")

;;;; Structure

(defun romacs-section-body (section)
  "Where SECTION's body starts: the line after its heading."
  (save-excursion (goto-char (romacs-section-start section)) (line-beginning-position 2)))

(defun romacs-sections-at (&optional pos)
  "The innermost section at POS (default point), or nil."
  (let ((pos (or pos (point))))
    (or (get-text-property pos 'romacs-section)
        (and (> pos (point-min)) (= pos (point-max)) (get-text-property (1- pos) 'romacs-section)))))

(defun romacs-sections-heading-p (section &optional pos)
  "Whether POS (default point) is on SECTION's heading line."
  (let ((pos (or pos (point))))
    (and (>= pos (romacs-section-start section)) (< pos (romacs-section-body section)))))

(defun romacs-sections-roots ()
  "This buffer's top-level sections, in order."
  romacs-sections--roots)

(defun romacs-sections--siblings (section)
  "SECTION and its siblings, in order."
  (if-let* ((parent (romacs-section-parent section)))
      (romacs-section-children parent)
    romacs-sections--roots))

(defun romacs-sections-top (section)
  "SECTION's top-level ancestor, or SECTION itself at top level."
  (while (romacs-section-parent section) (setq section (romacs-section-parent section)))
  section)

(defun romacs-sections--claim (start end section)
  "Mark the text between START and END no inner section has as SECTION's."
  (let ((pos start))
    (while (< pos end)
      (let ((next (next-single-property-change pos 'romacs-section nil end)))
        (unless (get-text-property pos 'romacs-section)
          (put-text-property pos next 'romacs-section section))
        (setq pos next)))))

(defun romacs-sections-reset ()
  "Forget this buffer's sections; the caller erases their text."
  (setq romacs-sections--roots nil))

;;;; Inserting

(cl-defun romacs-sections-insert (heading &key data hidden fill body)
  "Insert a section at point, heading line HEADING, and return it.
HEADING is a string, or a function of whether the body shows that
returns one, called again whenever the section folds or unfolds.  DATA
is kept in the section.  BODY, a function, inserts the body now, its
sections nested in this one; FILL, a function of the section, makes the
body when the section first expands (`romacs-sections-fill').  HIDDEN
folds it, as a section with FILL always starts."
  (let* ((inhibit-read-only t)
         (parent romacs-sections--parent)
         (begin (point))
         (section (romacs-section--make :data data :parent parent :fill fill
                                        :hidden (or hidden (and fill t))
                                        :heading (and (functionp heading) heading))))
    (insert (if (functionp heading) (funcall heading (not (romacs-section-hidden section))) heading) "\n")
    ;; A start advances past text inserted there: the end of the section
    ;; before it, which `romacs-sections-fill' may grow.
    (setf (romacs-section-start section) (copy-marker begin t))
    (when body
      (let ((romacs-sections--parent section)) (funcall body)))
    (setf (romacs-section-end section) (point-marker))
    (romacs-sections--claim (romacs-section-start section) (point) section)
    (if parent
        (setf (romacs-section-children parent) (nconc (romacs-section-children parent) (list section)))
      (setq romacs-sections--roots (nconc romacs-sections--roots (list section))))
    (romacs-sections--paint section)
    section))

(defun romacs-sections-live-p (section)
  "Whether SECTION's text is still in its buffer, not erased by a refresh."
  (let ((start (romacs-section-start section)))
    (and (marker-buffer start)
         (with-current-buffer (marker-buffer start)
           (eq (get-text-property start 'romacs-section) section)))))

(defun romacs-sections-fill (section insert)
  "Call INSERT to add to SECTION's body, at its end, nested in it.
SECTION and the sections around it grow to hold what INSERT inserts; it
shows or stays folded as SECTION and its parents are.  A SECTION whose
buffer was erased or killed since is left alone."
  (when (romacs-sections-live-p section)
    (with-current-buffer (marker-buffer (romacs-section-start section))
      (let ((inhibit-read-only t)
            (old (marker-position (romacs-section-end section))))
        (save-excursion
          (goto-char old)
          (let ((romacs-sections--parent section)) (funcall insert))
          (let ((new (point)))
            (cl-loop for s = section then (romacs-section-parent s) while s
                     when (= (romacs-section-end s) old) do (set-marker (romacs-section-end s) new))
            (romacs-sections--claim old new section)
            (if (romacs-sections--shown-p (romacs-section-parent section))
                (romacs-sections--paint section)
              (put-text-property old new 'invisible 'romacs-section))))))))

(defun romacs-sections-set-heading (section heading)
  "Make HEADING SECTION's heading line in place, keeping its body.
Point on the old line keeps its column there, as far as HEADING reaches."
  (let* ((inhibit-read-only t)
         (start (romacs-section-start section))
         (column (and (romacs-sections-heading-p section) (- (point) start)))
         (invisible (get-text-property start 'invisible)))
    (save-excursion
      (goto-char start)
      (let ((end (line-end-position)))
        (goto-char end)
        (insert heading)
        (delete-region start end)
        (add-text-properties start (+ start (length heading))
                             `(romacs-section ,section ,@(and invisible `(invisible ,invisible))))))
    (when column (goto-char (+ start (min column (length heading)))))))

(defun romacs-sections--redraw (section)
  "Draw SECTION's heading again for its fold state, when it has a function."
  (when-let* ((heading (romacs-section-heading section)))
    (romacs-sections-set-heading section (funcall heading (not (romacs-section-hidden section))))))

;;;; Folding

(defun romacs-sections--shown-p (section)
  "Whether SECTION and every parent of it are unfolded; nil is shown."
  (cl-loop for s = section then (romacs-section-parent s) while s
           never (romacs-section-hidden s)))

(defun romacs-sections--paint (section)
  "Make SECTION's body and the bodies in it show as their states say."
  (let ((inhibit-read-only t)
        (body (romacs-section-body section))
        (end (romacs-section-end section)))
    (when (< body end)
      (with-silent-modifications
        (if (romacs-section-hidden section)
            (put-text-property body end 'invisible 'romacs-section)
          (remove-text-properties body end '(invisible nil))
          (mapc #'romacs-sections--paint (romacs-section-children section)))))))

(defun romacs-sections--run-fill (section)
  "Run SECTION's FILL, once."
  (when-let* ((fill (romacs-section-fill section)))
    (setf (romacs-section-fill section) nil)
    (funcall fill section)))

(defun romacs-sections-expand (section)
  "Show SECTION's body, making it first if it has a FILL not run yet."
  (setf (romacs-section-hidden section) nil)
  (romacs-sections--paint section)
  (romacs-sections--redraw section)
  (romacs-sections--run-fill section))

(defun romacs-sections-collapse (section)
  "Fold SECTION's body, moving point to its heading if it was inside."
  (setf (romacs-section-hidden section) t)
  (romacs-sections--paint section)
  (romacs-sections--redraw section)
  (when (and (>= (point) (romacs-section-body section)) (< (point) (romacs-section-end section)))
    (goto-char (romacs-section-start section))))

(defun romacs-sections--all (sections)
  "SECTIONS and every section in them, in buffer order."
  (mapcan (lambda (s) (cons s (romacs-sections--all (romacs-section-children s)))) sections))

(defun romacs-sections-expand-all (&optional sections)
  "Unfold SECTIONS, by default every section, making the bodies not made yet.
With `romacs-sections-fill-many-function', those bodies are made in one go."
  (let* ((sections (or sections (romacs-sections--all romacs-sections--roots)))
         (unfilled (seq-filter #'romacs-section-fill sections)))
    (when (and unfilled romacs-sections-fill-many-function)
      (dolist (s unfilled) (setf (romacs-section-fill s) nil))
      (funcall romacs-sections-fill-many-function unfilled))
    (dolist (s sections) (romacs-sections-expand s))))

(defun romacs-sections-collapse-all ()
  "Fold every top-level section."
  (mapc #'romacs-sections-collapse romacs-sections--roots))

;;;; Motion

(defun romacs-sections--visible-heading (pos forward)
  "The start of the nearest visible heading past POS, FORWARD or back, or nil."
  (let ((found nil))
    (while (and (not found)
                (setq pos (if forward
                              (next-single-property-change pos 'romacs-section)
                            (previous-single-property-change pos 'romacs-section))))
      (let ((s (get-text-property pos 'romacs-section)))
        (when (and s (= pos (romacs-section-start s)) (not (invisible-p pos)))
          (setq found pos))))
    found))

(defun romacs-sections--move (n)
  "Go to the Nth visible heading after point, before it when N is negative."
  (dotimes (_ (abs n))
    (let* ((s (romacs-sections-at))
           (from (if (and s (< n 0) (> (point) (romacs-section-start s)))
                     (1+ (romacs-section-start s))
                   (point))))
      (goto-char (or (romacs-sections--visible-heading from (> n 0))
                     (user-error (if (> n 0) "No section after this" "No section before this")))))))

(defun romacs-sections-forward (&optional n)
  "Go to the next visible section heading, at any level; N times."
  (interactive "p" romacs-sections-mode)
  (romacs-sections--move (or n 1)))

(defun romacs-sections-backward (&optional n)
  "Go to the previous visible section heading, at any level; N times."
  (interactive "p" romacs-sections-mode)
  (romacs-sections--move (- (or n 1))))

(defun romacs-sections--sibling (forward)
  "Go to the section at point's next sibling, FORWARD or back."
  (let* ((s (or (romacs-sections-at) (user-error "No section here")))
         (siblings (romacs-sections--siblings s))
         (target (if forward (cadr (memq s siblings)) (car (last (seq-take-while (lambda (x) (not (eq x s))) siblings))))))
    (goto-char (romacs-section-start (or target (user-error "No sibling section there"))))))

(defun romacs-sections-forward-sibling ()
  "Go to the next section at the same level as the one at point."
  (interactive nil romacs-sections-mode)
  (romacs-sections--sibling t))

(defun romacs-sections-backward-sibling ()
  "Go to the previous section at the same level as the one at point."
  (interactive nil romacs-sections-mode)
  (romacs-sections--sibling nil))

(defun romacs-sections-up ()
  "Go to the heading of the section holding point's section."
  (interactive nil romacs-sections-mode)
  (let ((s (or (romacs-sections-at) (user-error "No section here"))))
    (goto-char (romacs-section-start (or (and (romacs-sections-heading-p s) (romacs-section-parent s))
                                         (and (not (romacs-sections-heading-p s)) s)
                                         (user-error "No parent section"))))))

;;;; Commands

(defun romacs-sections-toggle ()
  "Fold or unfold the section at point."
  (interactive nil romacs-sections-mode)
  (let ((s (or (romacs-sections-at) (user-error "No section here"))))
    (if (romacs-section-hidden s) (romacs-sections-expand s) (romacs-sections-collapse s))))

(defun romacs-sections-toggle-all ()
  "Unfold every section when a top-level one is folded, else fold them all."
  (interactive nil romacs-sections-mode)
  (if (seq-some #'romacs-section-hidden romacs-sections--roots)
      (romacs-sections-expand-all)
    (romacs-sections-collapse-all)))

(defvar-keymap romacs-sections-mode-map
  :doc "Keys of `romacs-sections-mode': fold, unfold and move between headings."
  "TAB" #'romacs-sections-toggle
  "<backtab>" #'romacs-sections-toggle-all
  "n" #'romacs-sections-forward
  "p" #'romacs-sections-backward
  "M-n" #'romacs-sections-forward-sibling
  "M-p" #'romacs-sections-backward-sibling
  "^" #'romacs-sections-up)

(define-derived-mode romacs-sections-mode special-mode "Sections"
  "A read-only buffer of foldable sections.
\\{romacs-sections-mode-map}"
  (add-to-invisibility-spec 'romacs-section)
  (setq-local line-move-ignore-invisible t))

(provide 'romacs-sections)
;;; romacs-sections.el ends here
