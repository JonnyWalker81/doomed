;;; romacs-ui-showcase.el --- Every romacs-ui component in one buffer  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; `romacs-ui-showcase' opens *Romacs UI Showcase*: the in-buffer UI kit
;; (lisp/ui/romacs-ui.el) and its GPU motion (lisp/ui/romacs-ui-motion.el)
;; laid out together in foldable sections, so one look across themes
;; judges the whole visual language: the animated mark, rules in every
;; style, pills, chips, the hue wheel, a key-value block, callouts,
;; beacons, sweeps, a flash and the floating badge.

;;; Code:

(require 'romacs-ui)
(require 'romacs-ui-motion)
(require 'romacs-sections)
(require 'romacs-key-hint)

(defconst romacs-ui-showcase-buffer "*Romacs UI Showcase*"
  "The showcase's buffer name.")

(defvar-local romacs-ui-showcase--badge-style nil
  "The mark style the floating badge last showed, nil while it is hidden.")

(defconst romacs-ui-showcase--styles '(glitch fade spin)
  "The mark's styles, in the order the badge cycles through them.")

(defun romacs-ui-showcase--muted (text)
  "TEXT in the kit's muted label face."
  (propertize text 'face 'romacs-ui-rule-label))

(defun romacs-ui-showcase--beside (start lines)
  "Append LINES, strings, one to each line from START on."
  (save-excursion
    (goto-char start)
    (dolist (line lines)
      (end-of-line)
      (insert line)
      (forward-line 1))))

(defun romacs-ui-showcase--hints ()
  "The showcase's commands as a live key-hint line."
  (romacs-key-hints '((romacs-ui-showcase-flash . "flash line")
                      (romacs-ui-showcase-sweep . "sweep")
                      (romacs-ui-showcase-badge . "badge")
                      (romacs-sections-toggle . "fold")
                      (revert-buffer . "refresh"))
                    'romacs-ui-rule-label))

(defun romacs-ui-showcase--header ()
  "Insert the header: the glitching mark beside the title, then hints."
  (let ((start (point)))
    (insert "  ")
    (romacs-ui-mark-insert 'romacs-ui-showcase-mark :style 'glitch)
    (insert "\n")
    (romacs-ui-showcase--beside
     start (list (concat "  " (propertize "Romacs UI Kit" 'face 'romacs-ui-section-heading) "  "
                         (romacs-ui-pill "GPU motion" :tone 'accent) " " (romacs-ui-chip "every theme" :tone 'muted))
                 (concat "  " (romacs-ui-showcase--muted "Rules, pills, chips, callouts and marks: one face language."))))
    (insert "  " (romacs-ui-showcase--hints) "\n"
            (romacs-ui-rule :style 'accent) "\n\n")))

(defun romacs-ui-showcase--marks ()
  "Insert one 3 by 2 mark per style, each beside its name and use."
  (pcase-dolist (`(,style . ,use) '((glitch . "A signature: launches, the header of a page.")
                                     (fade . "Calm: a view coming up, a quiet empty state.")
                                     (spin . "Working: a long read, an agent thinking.")))
    (let ((start (point)))
      (insert "    ")
      (romacs-ui-mark-insert (list 'romacs-ui-showcase-mark style) :style style)
      (insert "\n")
      (romacs-ui-showcase--beside
       start (list (concat "  " (propertize (capitalize (symbol-name style)) 'face 'romacs-ui-section-heading))
                   (concat "  " (romacs-ui-showcase--muted use)))))))

(defun romacs-ui-showcase--beacons ()
  "Insert a line of status beacons, one per state: the live ones pulse,
the settled ones are still dots."
  (insert "    ")
  (pcase-dolist (`(,label ,face ,still) '(("Running" romacs-ui-beacon) ("Waiting" romacs-ui-warning)
                                           ("Failed" romacs-ui-error t) ("Idle" romacs-ui-muted t)))
    (romacs-ui-beacon-insert (list 'romacs-ui-showcase-beacon label) :face face :still still)
    (insert " " label "    "))
  (insert "\n"))

(defun romacs-ui-showcase--motion ()
  "Insert the Motion section's body: marks, beacons, sweeps and a flash."
  (romacs-ui-showcase--marks)
  (insert "\n")
  (romacs-ui-showcase--beacons)
  (insert "\n    " (romacs-ui-showcase--muted "Loading "))
  (romacs-ui-rule-sweep-insert 'romacs-ui-showcase-loading :looping t :cols 40)
  (insert "\n    " (romacs-ui-showcase--muted "Refresh "))
  (romacs-ui-rule-sweep-insert 'romacs-ui-showcase-sweep :cols 40)
  (insert "\n"))

(defun romacs-ui-showcase--rules ()
  "Insert the Rules section's body: every style, labelled, then an inset one."
  (pcase-dolist (`(,style . ,meta) '((hairline . "1px") (accent . "accent") (double . "2 × 1px") (dashed . "dashes")))
    (insert (romacs-ui-rule :label (capitalize (symbol-name style)) :meta meta :style style) "\n"))
  (insert "    " (romacs-ui-rule :label "Inset" :meta "40 columns" :width 40) "\n"))

(defun romacs-ui-showcase--badges ()
  "Insert the Pills and chips section's body, the hue wheel and an overflow."
  (let ((icons '((accent . vc-branch) (info . note) (success . check)
                 (warning . warning) (error . error) (muted . tag))))
    (insert "    " (mapconcat (lambda (tone) (romacs-ui-pill (symbol-name tone) :tone tone
                                                           :icon (alist-get tone icons)))
                              romacs-ui-tones " ")
            "\n    " (mapconcat (lambda (tone) (romacs-ui-chip (symbol-name tone) :tone tone))
                                  romacs-ui-tones " ")
            "\n\n    " (mapconcat (lambda (i) (propertize (format "● hue %d" i) 'face (aref romacs-ui-hue-faces i)))
                                  (number-sequence 0 (1- (length romacs-ui-hue-faces))) "  ")
            "\n\n    " (romacs-ui-showcase--muted "Fitted to 36 columns  ")
            (romacs-ui-fit-chips (mapcar (lambda (ref) (concat (romacs-ui-chip ref :tone 'accent :icon 'vc-branch) " "))
                                         '("main" "beta" "feat/ui-kit" "v0.1.1" "origin/main" "review"))
                                 36)
            "\n")))

(defun romacs-ui-showcase--kv ()
  "Insert the Key-value section's body: a VC-style header block."
  (insert (mapconcat
           (lambda (line) (concat "    " line "\n"))
           (split-string
            (romacs-ui-kv-block
            (list (cons "Head" (concat (romacs-ui-pill "feat/ui-kit" :tone 'accent :icon 'vc-branch)
                                       "  Shared romacs-ui kit"))
                  (cons "Upstream" (concat (romacs-ui-pill "origin/beta" :tone 'info) "  "
                                           (romacs-ui-showcase--muted "↑2 ↓0")))
                  (cons "Tag" (romacs-ui-pill "v0.1.1" :tone 'muted :icon 'tag))
                  (cons "Review" (romacs-ui-pill "approved" :tone 'success :icon 'check))))
            "\n" t)
           "")))

(defun romacs-ui-showcase--callouts ()
  "Insert the Callouts section's body, one per tone."
  (pcase-dolist (`(,tone ,title ,text) '((info "Info" "Rules are 1px lines the GPU draws, crisp at any scale.")
                                         (note "Note" "Every colour here is derived from the theme.")
                                         (warning "Warning" "Motion stops when the frame loses focus.")
                                         (error "Error" "A failed read says what failed, in Lisp terms.")))
    (insert (romacs-ui-callout text :tone tone :title title) "\n")))

(defconst romacs-ui-showcase--sections
  '(("Motion" vc-agent romacs-ui-showcase--motion "mark · beacon · sweep · flash")
    ("Rules" narrow romacs-ui-showcase--rules "5 styles")
    ("Pills and chips" tag romacs-ui-showcase--badges "6 tones · 8 hues")
    ("Key-value" commit romacs-ui-showcase--kv nil)
    ("Callouts" note romacs-ui-showcase--callouts "4 tones"))
  "The showcase's sections: (TITLE ICON BODY-FUNCTION META).")

(defun romacs-ui-showcase--heading (section)
  "SECTION's heading, an entry of `romacs-ui-showcase--sections', as a
function of whether it is open."
  (pcase-let ((`(,title ,icon ,_ ,meta) section))
    (lambda (open) (romacs-ui-section-heading title :icon icon :open open :meta meta :rule t))))

(defun romacs-ui-showcase--render ()
  "Draw the whole showcase in the current buffer."
  (let ((inhibit-read-only t))
    (erase-buffer)
    (romacs-sections-reset)
    (insert "\n")
    (romacs-ui-showcase--header)
    (dolist (section romacs-ui-showcase--sections)
      (romacs-sections-insert (romacs-ui-showcase--heading section)
                              :body (lambda () (funcall (nth 2 section)) (insert "\n"))))
    (goto-char (point-min))))

;;;; Commands

(defun romacs-ui-showcase-flash ()
  "Wash the line at point once (`romacs-ui-flash')."
  (interactive nil romacs-ui-showcase-mode)
  (romacs-ui-flash (line-beginning-position) (max (1+ (line-beginning-position)) (line-end-position))))

(defun romacs-ui-showcase-sweep ()
  "Run the one-shot sweep's light along its rule again."
  (interactive nil romacs-ui-showcase-mode)
  (romacs-ui-rule-sweep-trigger 'romacs-ui-showcase-sweep))

(defun romacs-ui-showcase-badge ()
  "Show the floating badge in the next mark style, or hide it after the last."
  (interactive nil romacs-ui-showcase-mode)
  (let ((next (cadr (memq romacs-ui-showcase--badge-style (cons nil romacs-ui-showcase--styles)))))
    (setq romacs-ui-showcase--badge-style next)
    (if (null next)
        (romacs-ui-floating-badge-hide)
      (romacs-ui-floating-badge (format "Romacs · %s" next)
                                :body "Floating glass, eased in;\nthe mark moves on the GPU."
                                :style next))))

(defvar-keymap romacs-ui-showcase-mode-map
  :doc "Keys of `romacs-ui-showcase-mode'."
  :parent romacs-sections-mode-map
  "f" #'romacs-ui-showcase-flash
  "s" #'romacs-ui-showcase-sweep
  "b" #'romacs-ui-showcase-badge)

(define-derived-mode romacs-ui-showcase-mode romacs-sections-mode "UI Showcase"
  "Every component of the romacs-ui kit, live, in foldable sections.
\\{romacs-ui-showcase-mode-map}"
  :interactive nil
  (setq-local revert-buffer-function (lambda (&rest _) (romacs-ui-showcase--render))
              truncate-lines t)
  (add-hook 'kill-buffer-hook #'romacs-ui-floating-badge-hide nil t))

;;;###autoload
(defun romacs-ui-showcase ()
  "Open *Romacs UI Showcase*: every romacs-ui component and motion at once."
  (interactive)
  (let ((buffer (get-buffer-create romacs-ui-showcase-buffer)))
    (with-current-buffer buffer
      (unless (derived-mode-p 'romacs-ui-showcase-mode) (romacs-ui-showcase-mode))
      (romacs-ui-showcase--render))
    (pop-to-buffer-same-window buffer)
    buffer))

(provide 'romacs-ui-showcase)
;;; romacs-ui-showcase.el ends here
