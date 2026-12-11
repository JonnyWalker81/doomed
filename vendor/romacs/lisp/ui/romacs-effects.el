;;; romacs-effects.el --- Customization for Romacs visual effects  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Every renderer effect is configured through `defcustom', the way
;; `blink-cursor-interval' and friends are: one option per property, with a
;; type, a docstring and a group.  There is no public setter function.  Setting
;; an option with `setq' or through \\[customize] is the whole interface.
;;
;; The properties themselves are defined in Rust and published by
;; `romacs-effect-schema', which reports each property's kind, its bounds and,
;; for a symbol-valued property, the names it accepts.  Option
;; `romacs-EFFECT-PROPERTY' holds EFFECT's PROPERTY, and
;; `romacs-effects--connect' watches each one, so any way of setting it
;; reaches the renderer (`setq', `setopt', `let', \[customize]).  It also
;; warns at load time about a property with no option, so a property renamed
;; in Rust is a warning here rather than a value that is silently ignored.

;;; Code:

(defgroup romacs nil
  "The Romacs renderer."
  :group 'frames
  :prefix "romacs-")

(defgroup romacs-cursor nil
  "The cursor's appearance.
Blinking is GNU's `blink-cursor-mode'."
  :group 'romacs
  :prefix "romacs-cursor-")

;;;; Cursor

(defcustom romacs-cursor-look-style 'soft
  "How the cursor is drawn.

`soft' lights the selected window's cursor with a glow while the frame
has focus, and shows an unselected or unfocused cursor as a faint ghost
(`romacs-cursor-look-ghost-opacity').  `plain' draws GNU's shapes,
unlit.  Either way the cursor is drawn where it is, in the frame that
puts it there."
  :type '(choice (const :tag "Soft: lit, with a ghost" soft)
                 (const :tag "Plain: GNU's shapes" plain))
  :group 'romacs-cursor)

(defcustom romacs-cursor-look-glow-reach 6.0
  "How far, in pixels, the glow around a lit bar or hbar cursor reaches."
  :type 'number
  :group 'romacs-cursor)

(defcustom romacs-cursor-look-glow-opacity 0.35
  "How strong the glow around a lit cursor is, from 0.0 (none) to 1.0."
  :type 'number
  :group 'romacs-cursor)

(defcustom romacs-cursor-look-ghost-opacity 0.35
  "How visible an unselected window's or an unfocused frame's cursor is,
from 0.0 (not at all) to 1.0 (as the selected one)."
  :type 'number
  :group 'romacs-cursor)

(defcustom romacs-motion-reduced nil
  "Whether to turn every animation off: animated effects.  Set from the
desktop's own setting at startup when it asks for less motion."
  :type 'boolean
  :group 'romacs)

(defvar romacs-animation)

(defun romacs-effects--publish-motion (reduced animation)
  "Publish the motion allowed by REDUCED and ANIMATION to the display."
  (romacs--effect-set 'motion :reduced (or (not (null reduced)) (not (eq animation t)))))

(defun romacs-effects--motion-changed (symbol value operation where)
  "Publish global motion when SYMBOL receives VALUE under OPERATION in WHERE."
  (when (and (null where) (memq operation '(set let unlet makunbound)))
    (romacs-effects--publish-motion
     (if (eq symbol 'romacs-motion-reduced) value (bound-and-true-p romacs-motion-reduced))
     (if (eq symbol 'romacs-animation)
         (if (eq operation 'makunbound) t value)
       (if (boundp 'romacs-animation) romacs-animation t)))))

;;;; The desktop's motion

(defun romacs-motion--desktop-reduced-p ()
  "Whether the desktop asks for less motion: GNOME's and GTK's
`enable-animations' turned off."
  (and (executable-find "gsettings")
       (equal (car (ignore-errors
                     (process-lines "gsettings" "get" "org.gnome.desktop.interface"
                                    "enable-animations")))
              "false")))

(defcustom romacs-motion-follow-desktop t
  "Whether the desktop's own reduced-motion setting turns on
`romacs-motion-reduced' at startup.  Nil keeps the motion this session
chose, as an init file's (setopt romacs-motion-reduced nil) cannot say."
  :type 'boolean
  :group 'romacs)

(defun romacs-motion--follow-desktop ()
  "Reduce motion when the desktop asks for it and the user has not chosen.
The user's choice is `romacs-motion-follow-desktop' nil, or
`romacs-motion-reduced' saved, customized, or set non-nil."
  (unless (or (not romacs-motion-follow-desktop) romacs-motion-reduced
              (get 'romacs-motion-reduced 'saved-value)
              (get 'romacs-motion-reduced 'customized-value))
    (when (romacs-motion--desktop-reduced-p)
      ;; Not `setopt': running it loads cus-edit (through `setopt--set'),
      ;; which loads cus-start again where the session's world is being
      ;; built.  The watcher reaches the renderer either way.
      (set-default 'romacs-motion-reduced t))))

;;;; Reaching the renderer

(defconst romacs-effects--behavioural
  '(cursor-look)
  "The effects whose properties are written out above, one option each.")

(defun romacs-effects--watch (symbol value operation where)
  "Send VALUE, SYMBOL's new global value, to the renderer.
A watcher (`add-variable-watcher') for OPERATION in buffer WHERE.  SYMBOL's
`romacs-effect' property is (EFFECT PROPERTY), the property it holds.  A
value the renderer refuses is an error, before SYMBOL changes: the variable
never holds a value the renderer does not show."
  (when (and (memq operation '(set let unlet)) (null where))
    (pcase-let ((`(,effect ,property) (get symbol 'romacs-effect)))
      (condition-case failure
          (romacs--effect-set effect property value)
        (error (user-error "`%s': %s" symbol (error-message-string failure)))))))

(defun romacs-effects--connect ()
  "Watch each behavioural option, and warn about a property without one.
The options are written by hand, so a property renamed or removed in Rust
would leave an option that silently does nothing; this reports it instead."
  (dolist (effect romacs-effects--behavioural)
    (dolist (entry (romacs-effect-schema effect))
      (let ((symbol (intern (format "romacs-%s-%s" effect
                                    (substring (symbol-name (car entry)) 1)))))
        (if (not (boundp symbol))
            (display-warning
             'romacs
             (format "%s accepts %s but there is no `%s' to set it"
                     effect (car entry) symbol)
             :warning)
          (put symbol 'romacs-effect (list effect (car entry)))
          (add-variable-watcher symbol #'romacs-effects--watch))))))

(romacs-effects--connect)
(when (memq 'motion (romacs-effect-names))
  (romacs-effects--publish-motion (bound-and-true-p romacs-motion-reduced)
                                 (if (boundp 'romacs-animation) romacs-animation t))
  (dolist (option '(romacs-motion-reduced romacs-animation))
    (add-variable-watcher option #'romacs-effects--motion-changed)))

(provide 'romacs-effects)

;;; romacs-effects.el ends here
