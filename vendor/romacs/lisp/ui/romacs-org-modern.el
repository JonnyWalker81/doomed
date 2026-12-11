;;; romacs-org-modern.el --- org-modern in every Org buffer  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; `romacs-org-modern-mode' turns the bundled `org-modern-mode'
;; (lisp/packages/org-modern) on in each Org buffer as it opens, and styles
;; each agenda with `org-modern-agenda'.  Unlike `global-org-modern-mode',
;; which loads org-modern and with it Org, turning it on loads neither:
;; only hooks are set, and org-modern loads with the first Org buffer.
;;
;; The mode owns only what it turned on: its own hook functions, and the
;; buffers whose styling it started (`romacs-org-modern--owned').  A user's
;; own `org-modern-mode' or `org-modern-agenda', on a hook or by hand, is
;; left alone when the mode turns off, and a buffer whose `org-modern-mode'
;; the user turns off is no longer the mode's.
;;
;; `org-modern-agenda' overwrites the faces Org gave an agenda, and Org
;; then copies them around, so only a rebuild gives an agenda back plain.
;; Turning the mode off rebuilds each owned agenda, except one with remote
;; undo pending or its Columns view on: a rebuild (`org-agenda-redo') would
;; lose those, so that agenda keeps its styling until its next rebuild.
;;
;; org-modern's horizontal rules are crisp GPU hairlines in
;; `romacs-ui-rule''s colour, and its tags are the kit's chips at body
;; height (lisp/ui/romacs-ui-faces.el).  In a buffer it styles, a checked
;; box is in the kit's success colour and an open one in the text's own,
;; never its heading's; every level folds behind one filled triangle; and
;; `#+title:' hides, leaving the title, sized above level 1 there
;; (`romacs-org-modern-title-height'); where a theme draws level 1 in
;; the text's colour and level 2 in a colour, level 1 takes the accent
;; there (`romacs-org-modern-level-1'), so it leads.  Each option only while the user
;; keeps its standard value (`romacs-org-modern--option-values').
;;
;; `romacs-defaults-mode' turns it on (`romacs-defaults-settings');
;; `(romacs-org-modern-mode -1)' in the init, or Customize, turns it off.

;;; Code:

;; The package's own autoloads come only with --loadup's bundled ones;
;; its directory is on every launch's `load-path', -Q's and batch's too.
(autoload 'org-modern-mode "org-modern" "Modern looks for Org." t)
(autoload 'org-modern-agenda "org-modern" "Finalize Org agenda highlighting.")
(declare-function org-modern--pre-redisplay "org-modern" (_))
(defvar org-modern-mode)
(defvar org-modern-mode-hook)
(defvar org-agenda-finalize-hook)
(defvar org-agenda-undo-list)
(defvar org-agenda-pending-undo-list)
(defvar org-agenda-columns-active)
(declare-function org-agenda-redo "org-agenda" (&optional all))
(defvar org-modern--checkbox-cache)
(require 'romacs-ui-faces)
(require 'face-remap)

(defcustom romacs-org-modern-title-height 1.45
  "How much larger than its theme makes it a styled buffer's title is
drawn (`org-document-title'): above the first heading level."
  :type 'number
  :group 'org-modern)

(defvar-local romacs-org-modern--remaps nil
  "The remaps that size this buffer's title and lead its level 1 headings
\=(`romacs-org-modern-level-1'), while the mode styles it.")

(defvar-local romacs-org-modern--owned nil
  "Non-nil when `romacs-org-modern-mode' started this buffer's org-modern styling.")

;;;; The kit's faces

(defun romacs-org-modern--faces ()
  "Draw org-modern's horizontal rules in the kit's rule colour
\=(`romacs-ui-rule') and its tags as the kit's chips (`romacs-ui-chip'),
both following every theme."
  (face-spec-set 'org-modern-horizontal-rule '((t :inherit romacs-ui-rule :extend t)) 'face-defface-spec)
  (face-spec-set 'org-modern-tag '((t :inherit romacs-ui-chip)) 'face-defface-spec)
  (romacs-org-modern--lead))

(defface romacs-org-modern-level-1 '((t))
  "What a styled buffer's level 1 headings take over their theme's face:
nothing, or the accent where the theme would let level 2 lead them
\=(`romacs-org-modern--lead').")

(defun romacs-org-modern--lead (&rest _)
  "Give `romacs-org-modern-level-1' the kit's accent, bold, while the theme
draws level 1 headings in the text's own colour and level 2 in a colour
of their own, so level 1 leads; else nothing.  The theme's faces stay."
  (when (facep 'org-level-2)
    (let* ((hex (lambda (face) (romacs-color-hex (face-foreground face nil t))))
           (text (funcall hex 'default))
           (spec (if (and text (equal (funcall hex 'org-level-1) text)
                          (not (equal (funcall hex 'org-level-2) text)))
                     '((t :inherit romacs-ui-accent :weight bold))
                   '((t)))))
      (unless (equal spec (get 'romacs-org-modern-level-1 'face-defface-spec))
        (face-spec-set 'romacs-org-modern-level-1 spec 'face-defface-spec)))))

(add-hook 'romacs-chrome-faces-functions #'romacs-org-modern--lead)
(with-eval-after-load 'org-modern (romacs-org-modern--faces))

(defface romacs-org-modern-checkbox '((t :inherit romacs-ui-section-heading :weight normal))
  "An open or partly checked box: the text's own colour, not its heading's.")

(defface romacs-org-modern-checkbox-done '((t :inherit romacs-ui-success))
  "A checked box, in the kit's success colour.")

;;;; Org buffers

(defconst romacs-org-modern--option-values
  '((org-modern-fold-stars . (("▶" . "▼")))
    (org-hidden-keywords . (title)))
  "What the mode gives a buffer it styles, (OPTION . VALUE), each only
while the user keeps OPTION's standard value: one filled fold triangle at
every level, its heading's colour and size telling levels apart, and
`#+title:' hidden before the title.")

(defun romacs-org-modern--options (on)
  "Give this buffer `romacs-org-modern--option-values', its title's size
\=(`romacs-org-modern-title-height') and its level 1 headings' lead
\=(`romacs-org-modern-level-1') when ON, else take them back."
  (mapc #'face-remap-remove-relative romacs-org-modern--remaps)
  (setq romacs-org-modern--remaps nil)
  (when on
    (require 'org-modern)
    (setq romacs-org-modern--remaps
          (list (face-remap-add-relative 'org-document-title :height romacs-org-modern-title-height)
                (face-remap-add-relative 'org-level-1 'romacs-org-modern-level-1))))
  (pcase-dolist (`(,option . ,value) romacs-org-modern--option-values)
    (cond ((not on) (kill-local-variable option))
          ((and (boundp option) (get option 'standard-value)
                (equal (default-value option) (eval (car (get option 'standard-value)) t)))
           (set (make-local-variable option) value)))))

(defun romacs-org-modern--checkbox-faces ()
  "Colour this buffer's styled boxes: checked in `romacs-org-modern-checkbox-done',
others in `romacs-org-modern-checkbox', over their own faces."
  (setq-local org-modern--checkbox-cache
              (mapcar (pcase-lambda (`(,char . ,box))
                        (let ((box (copy-sequence box)))
                          (add-face-text-property 0 (length box) (if (eq char ?X) 'romacs-org-modern-checkbox-done
                                                                   'romacs-org-modern-checkbox)
                                                  nil box)
                          (cons char box)))
                      org-modern--checkbox-cache)))

(defun romacs-org-modern--maybe-enable ()
  "Turn `org-modern-mode' on in this Org buffer, as owned, unless it is on."
  (unless (bound-and-true-p org-modern-mode)
    (romacs-org-modern--options t)
    (org-modern-mode 1)
    (romacs-org-modern--checkbox-faces)
    (setq romacs-org-modern--owned t)))

(defun romacs-org-modern--disown ()
  "Give up this buffer once `org-modern-mode' is off in it.
Turned on again, by hand, it is the user's."
  (unless org-modern-mode
    (when romacs-org-modern--owned (romacs-org-modern--options nil))
    (setq romacs-org-modern--owned nil)))

;;;; Agendas

(defun romacs-org-modern--maybe-enable-agenda ()
  "Style this agenda, as owned, unless someone else's org-modern styling is on.
An owned agenda is styled again: `org-agenda-finalize' runs this for a
line Org rebuilt as well as for the whole agenda.  The styling stays off
the agenda's undo list, which `org-agenda-undo' walks."
  (when (or romacs-org-modern--owned
            (not (memq #'org-modern--pre-redisplay pre-redisplay-functions)))
    (with-silent-modifications (org-modern-agenda))
    (setq romacs-org-modern--owned t)))

(defun romacs-org-modern--release-agenda ()
  "Give up this owned agenda: rebuild it plain, unless that would lose state.
An agenda with remote undo pending, or showing its Columns view, keeps its
styling, its undo and its columns until its next rebuild, which comes up
plain: a rebuild empties the undo, and closes the columns unless the user
asked for it.  One that cannot be rebuilt (its files gone, say) only warns."
  (setq romacs-org-modern--owned nil)
  (unless (or org-agenda-undo-list org-agenda-pending-undo-list
              org-agenda-columns-active)
    (remove-hook 'pre-redisplay-functions #'org-modern--pre-redisplay t)
    (with-demoted-errors "romacs-org-modern: agenda not rebuilt: %S"
      (org-agenda-redo t))))

;;;; The mode

(defun romacs-org-modern--buffers (mode)
  "The live buffers whose major mode derives from MODE."
  (seq-filter (lambda (buffer)
                (provided-mode-derived-p (buffer-local-value 'major-mode buffer) mode))
              (buffer-list)))

(defun romacs-org-modern--sync (on)
  "Style the open Org buffers and agendas when ON; else unstyle the owned ones."
  (dolist (buffer (romacs-org-modern--buffers 'org-mode))
    (with-current-buffer buffer
      (cond (on (romacs-org-modern--maybe-enable))
            (romacs-org-modern--owned
             (setq romacs-org-modern--owned nil)
             (romacs-org-modern--options nil)
             (org-modern-mode -1)))))
  (dolist (buffer (romacs-org-modern--buffers 'org-agenda-mode))
    (with-current-buffer buffer
      (cond ((and on (not romacs-org-modern--owned)) (romacs-org-modern--maybe-enable-agenda))
            ((and (not on) romacs-org-modern--owned) (romacs-org-modern--release-agenda))))))

;;;###autoload
(define-minor-mode romacs-org-modern-mode
  "Toggle `org-modern-mode' in every Org buffer and the agenda's styling.
On, `romacs-org-modern--maybe-enable' is on `org-mode-hook' and
`romacs-org-modern--maybe-enable-agenda' on `org-agenda-finalize-hook',
both after the user's own entries, and the Org buffers and agendas already
open are styled.  Off, both leave their hooks, and the buffers this mode
styled are unstyled; a user's own org-modern styling stays.  An agenda is
unstyled by rebuilding it, unless it has remote undo pending
(`org-agenda-undo') or shows its Columns view (`org-agenda-columns'): a
rebuild would lose those, so it stays styled until its next rebuild
\(\\<org-agenda-mode-map>\\[org-agenda-redo]), which comes up plain.
Neither Org nor org-modern loads until an Org buffer opens."
  :global t
  :group 'org-modern
  (if romacs-org-modern-mode
      (progn (add-hook 'org-mode-hook #'romacs-org-modern--maybe-enable 90)
             (add-hook 'org-modern-mode-hook #'romacs-org-modern--disown)
             (add-hook 'org-agenda-finalize-hook #'romacs-org-modern--maybe-enable-agenda 90))
    (remove-hook 'org-mode-hook #'romacs-org-modern--maybe-enable)
    (remove-hook 'org-modern-mode-hook #'romacs-org-modern--disown)
    (remove-hook 'org-agenda-finalize-hook #'romacs-org-modern--maybe-enable-agenda))
  (romacs-org-modern--sync romacs-org-modern-mode))

(provide 'romacs-org-modern)
;;; romacs-org-modern.el ends here
