;;; flyspell.el --- On-the-fly spell checker  -*- lexical-binding:t -*-

;; Copyright (C) 1998, 2000-2026 Free Software Foundation, Inc.

;; Author: Manuel Serrano <Manuel.Serrano@sophia.inria.fr>
;; Maintainer: emacs-devel@gnu.org
;; Keywords: convenience

;; This file is part of Romacs.

;; Romacs is free software: you can redistribute it and/or modify
;; it under the terms of the GNU General Public License as published by
;; the Free Software Foundation, either version 3 of the License, or
;; (at your option) any later version.

;; Romacs is distributed in the hope that it will be useful,
;; but WITHOUT ANY WARRANTY; without even the implied warranty of
;; MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
;; GNU General Public License for more details.

;; You should have received a copy of the GNU General Public License
;; along with Romacs.  If not, see <https://www.gnu.org/licenses/>.

;;; Commentary:

;; `flyspell-mode' checks spelling as text shows.  It hands the buffer's
;; dictionaries (`ispell-dictionary', `ispell-local-dictionary') to
;; Romacs's spell thread, which checks what windows show, in process
;; and off the command loop, as edits and scrolling bring it into view;
;; redisplay draws the misspelled words in `flyspell-incorrect'.  A key
;; never waits on a check, and its cost follows what changed or shows,
;; not the size of the buffer.
;;
;; What shows a misspelling follows faces: `flyspell-prog-mode' marks
;; only text in `flyspell-prog-text-faces' (comments, strings, doc
;; strings), and `flyspell-exclude-faces' leaves out text such as code
;; and links in the modes it lists.
;;
;; `global-flyspell-mode', on by default, turns `flyspell-mode' on in
;; text modes and `flyspell-prog-mode' in programming modes.
;;
;; Keys: C-, goes to the next misspelled word, C-. corrects the word
;; before point in place (again: the next suggestion), C-c C-; the last
;; misspelled word before point, and C-c $ offers the corrections of the
;; word before point in the minibuffer.

;;; Code:

(require 'ispell)

(defgroup flyspell nil
  "Spell checking on the fly."
  :tag "FlySpell"
  :prefix "flyspell-"
  :group 'ispell)

(defcustom flyspell-mode-line-string " Fly"
  "String displayed on the mode line when flyspell is active.
Set this to nil if you don't want a mode line indicator."
  :type '(choice string (const :tag "None" nil)))

(defcustom flyspell-prog-text-faces
  '(font-lock-string-face font-lock-comment-face font-lock-doc-face)
  "Faces of the text `flyspell-prog-mode' checks."
  :type '(set (const font-lock-string-face)
              (const font-lock-comment-face)
              (const font-lock-doc-face)
              (face :tag "Face")))

(defcustom flyspell-exclude-faces
  '((romacs-markdown-mode
     romacs-markdown-code romacs-markdown-code-block romacs-markdown-html
     romacs-markdown-image romacs-markdown-language romacs-markdown-link
     romacs-markdown-markup romacs-markdown-url)
    (markdown-mode
     markdown-code-face markdown-html-attr-name-face markdown-html-attr-value-face
     markdown-html-tag-name-face markdown-inline-code-face markdown-link-face
     markdown-markup-face markdown-plain-url-face markdown-reference-face markdown-url-face)
    (org-mode
     org-block org-block-begin-line org-block-end-line org-code org-cite org-cite-key
     org-date org-document-info-keyword org-done org-drawer org-footnote org-formula
     org-latex-and-related org-link org-macro org-meta-line org-property-value
     org-special-keyword org-tag org-todo org-verbatim org-warning)
    (tex-mode
     tex-math font-latex-math-face font-latex-sedate-face font-latex-verbatim-face
     font-lock-function-name-face font-lock-keyword-face font-lock-variable-name-face)
    (texinfo-mode
     font-lock-function-name-face font-lock-keyword-face font-lock-variable-name-face)
    (rst-mode
     rst-literal rst-external rst-directive rst-definition rst-reference)
    (message-mode
     message-header-name message-header-other message-header-to message-header-cc
     message-header-xheader message-cited-text-1 message-cited-text-2
     message-cited-text-3 message-cited-text-4 message-separator))
  "Alist of (MODE FACE...): in MODE, text in any FACE shows no misspelling.
MODE is a major mode, matched with its derived modes, or a minor mode."
  :type '(alist :key-type symbol :value-type (repeat face)))

(defcustom flyspell-use-meta-tab nil
  "Non-nil means that M-TAB corrects the word before point in `flyspell-mode'.
Off, M-TAB completes as without Flyspell, and
\\[flyspell-auto-correct-word] corrects."
  :type 'boolean)

(defcustom flyspell-auto-correct-binding [(control ?c) (control ?\;)]
  "The key `flyspell-auto-correct-previous-word' is bound to."
  :type 'key-sequence)

(defvar-local flyspell-generic-check-word-predicate nil
  "Unused: what Romacs checks follows faces.
See `flyspell-prog-text-faces' and `flyspell-exclude-faces'.")

(defvar flyspell-delayed-commands nil
  "Unused: checking never waits on a command.")

(defface flyspell-incorrect
  '((((class color) (min-colors 88) (background dark)
      (supports :underline (:style wave)))
     :underline (:style wave :color "#d2b580"))
    (((class color) (min-colors 88) (background light)
      (supports :underline (:style wave)))
     :underline (:style wave :color "#5f4400"))
    (t :underline t :inherit error))
  "Face for words flyspell finds misspelled.
Amber, as jinx's: a misspelling is no error, and red links and code
stay apart from it."
  :group 'flyspell)

(defface flyspell-duplicate
  '((((supports :underline (:style wave)))
     :underline (:style wave :color "DarkOrange"))
    (t :underline t :inherit warning))
  "Face for a misspelled word seen more than once; unused by Romacs."
  :group 'flyspell)

(defvar-keymap flyspell-mode-map
  :doc "Keymap of `flyspell-mode'."
  "C-," #'flyspell-goto-next-error
  "C-." #'flyspell-auto-correct-word
  "C-c $" #'flyspell-correct-word-before-point)
(define-key flyspell-mode-map flyspell-auto-correct-binding #'flyspell-auto-correct-previous-word)
(define-key flyspell-mode-map [?\M-\t]
            `(menu-item "" flyspell-auto-correct-word :filter ,(lambda (cmd) (and flyspell-use-meta-tab cmd))))

;;; The mode

(defvar-local flyspell--prog nil
  "Non-nil when only text in `flyspell-prog-text-faces' is checked.")

(defvar romacs-spell-include-faces)
(defvar romacs-spell-exclude-faces)

(defun flyspell--mode-faces ()
  "The faces `flyspell-exclude-faces' lists for the current buffer's modes."
  (let (faces)
    (pcase-dolist (`(,mode . ,listed) flyspell-exclude-faces)
      (when (or (derived-mode-p mode) (and (boundp mode) (symbol-value mode)))
        (setq faces (append listed faces))))
    faces))

(defun flyspell--set-languages ()
  "Check the current buffer against its dictionaries from now on.
A dictionary not found turns `flyspell-mode' off, saying why."
  (condition-case err
      (romacs-spell-set-languages (ispell--languages))
    (error (flyspell-mode -1)
           (message "Flyspell: %s" (error-message-string err)))))

(defun flyspell--on ()
  "Start checking the current buffer."
  (let ((include (and flyspell--prog flyspell-prog-text-faces))
        (exclude (flyspell--mode-faces)))
    ;; Marks already painted under other faces paint again.
    (unless (and (equal include (bound-and-true-p romacs-spell-include-faces))
                 (equal exclude (bound-and-true-p romacs-spell-exclude-faces)))
      (ignore-errors (romacs-spell-set-languages nil)))
    (setq-local romacs-spell-include-faces include
                romacs-spell-exclude-faces exclude))
  ;; A file's local variables may name its dictionary.
  (add-hook 'hack-local-variables-hook #'flyspell--set-languages nil t)
  ;; A new major mode starts unchecked; `global-flyspell-mode' may check again.
  (add-hook 'change-major-mode-hook #'flyspell--off nil t)
  (add-hook 'kill-buffer-hook #'flyspell--killed nil t)
  (flyspell--set-languages))

(defun flyspell--sibling-on-p ()
  "Whether another buffer sharing the current one's text checks it."
  (let ((base (or (buffer-base-buffer) (current-buffer))))
    (seq-some (lambda (b)
                (and (not (eq b (current-buffer)))
                     (eq (or (buffer-base-buffer b) b) base)
                     (buffer-local-value 'flyspell-mode b)))
              (buffer-list))))

(defun flyspell--killed ()
  "Stop checking the text of an indirect buffer being killed, unless
another buffer on it checks it.  A base buffer's kill takes its text."
  (when (buffer-base-buffer) (flyspell--off)))

(defun flyspell--off ()
  "Stop checking the current buffer, and its text unless an indirect
buffer or its base still checks it."
  (remove-hook 'hack-local-variables-hook #'flyspell--set-languages t)
  (remove-hook 'change-major-mode-hook #'flyspell--off t)
  (remove-hook 'kill-buffer-hook #'flyspell--killed t)
  (unless (flyspell--sibling-on-p)
    (ignore-errors (romacs-spell-set-languages nil)))
  (kill-local-variable 'romacs-spell-include-faces)
  (kill-local-variable 'romacs-spell-exclude-faces)
  (setq flyspell--prog nil))

;;;###autoload
(define-minor-mode flyspell-mode
  "Toggle on-the-fly spell checking (Flyspell mode).

Words misspelled in the text the buffer's windows show are underlined
in `flyspell-incorrect', checked against the buffer's dictionary (see
`ispell-change-dictionary') off the command loop.

\\<flyspell-mode-map>\\[flyspell-goto-next-error] goes to the next \
misspelled word, \\[flyspell-auto-correct-word] corrects the word \
before point in place, and \\[flyspell-correct-word-before-point] offers \
its corrections, among them saving it to the personal dictionary or \
accepting it for the session."
  :lighter flyspell-mode-line-string
  :keymap flyspell-mode-map
  :group 'flyspell
  (if flyspell-mode (flyspell--on) (flyspell--off)))

;;;###autoload
(defun flyspell-prog-mode ()
  "Turn on `flyspell-mode' for comments and strings."
  (interactive)
  (setq flyspell--prog t)
  (flyspell-mode 1))

;;;###autoload
(defun turn-on-flyspell ()
  "Unconditionally turn on Flyspell mode."
  (flyspell-mode 1))

;;;###autoload
(defun turn-off-flyspell ()
  "Unconditionally turn off Flyspell mode."
  (flyspell-mode -1))

(defun flyspell--turn-on ()
  "Turn on the spell checking the current buffer's mode calls for.
Not in hidden, indirect or read-only buffers, as jinx."
  (unless (or (minibufferp) buffer-read-only (buffer-base-buffer)
              (string-prefix-p " " (buffer-name)))
    (if (derived-mode-p 'prog-mode 'conf-mode) (flyspell-prog-mode) (flyspell-mode 1))))

;;;###autoload
(define-globalized-minor-mode global-flyspell-mode flyspell-mode flyspell--turn-on
  :initialize #'custom-initialize-delay
  :init-value (not noninteractive)
  :predicate '(text-mode prog-mode conf-mode romacs-agent-composer-mode)
  :group 'flyspell)

(defun flyspell--follow-dictionary ()
  "Check every Flyspell buffer against its dictionary as now set."
  (dolist (buffer (buffer-list))
    (with-current-buffer buffer
      (when flyspell-mode (flyspell--set-languages)))))

(add-hook 'ispell-change-dictionary-hook #'flyspell--follow-dictionary)

;;; Checking now

(defun flyspell--shown-p (pos)
  "Whether a misspelling at POS shows, by the face of its text."
  (let ((faces (ensure-list (get-char-property pos 'face))))
    (and (or (null romacs-spell-include-faces)
             (seq-some (lambda (f) (memq f romacs-spell-include-faces)) faces))
         (not (seq-some (lambda (f) (memq f romacs-spell-exclude-faces)) faces)))))

(defun flyspell--errors (start end)
  "The misspelled words of START..END known so far, that show."
  (seq-filter (lambda (r) (flyspell--shown-p (car r))) (romacs-spell-errors start end)))

;;;###autoload
(defun flyspell-region (beg end)
  "Check the spelling of BEG..END now, turning `flyspell-mode' on."
  (interactive "r")
  (unless flyspell-mode (flyspell-mode 1))
  (when flyspell-mode
    (let ((found (romacs-spell-check-region beg end)))
      (message "Spell checking done: %s"
               (if found (format "%d misspelled" (length found)) "no misspelled words")))))

;;;###autoload
(defun flyspell-buffer ()
  "Check the spelling of the whole buffer now, turning `flyspell-mode' on."
  (interactive)
  (flyspell-region (point-min) (point-max)))

(defun flyspell-goto-next-error (&optional previous)
  "Go to the next misspelled word, wrapping at the end of the buffer.
With PREVIOUS (a prefix argument), the previous one."
  (interactive "P")
  (let* ((errors (flyspell--errors (point-min) (point-max)))
         (next (if previous
                   (or (seq-find (lambda (r) (< (car r) (point))) (reverse errors))
                       (car (last errors)))
                 (or (seq-find (lambda (r) (> (car r) (point))) errors)
                     (car errors)))))
    (if next
        (goto-char (car next))
      (message "No more misspelled words"))))

(defun flyspell--word-before-point ()
  "(WORD START END) of the word at or before point."
  (ispell-get-word nil))

;;;###autoload
(defun flyspell-correct-word-before-point (&optional _event _opoint)
  "Offer the corrections of the word before point in the minibuffer.
Among them: saving the word to the personal dictionary, or accepting it
for the session."
  (interactive)
  (pcase-let* ((`(,word ,start ,end) (flyspell--word-before-point))
               (languages (ispell--languages))
               (found (romacs-spell-suggest word languages)))
    (if (eq found t)
        (message "%s is correct" word)
      (ispell--correct word start end found languages))))

(defvar-local flyspell--cycle nil
  "The in-place correction under way: (START END WORD SUGGESTIONS INDEX),
START..END the replacement in the buffer, which may be several words.")

(defun flyspell--auto-correct (start end)
  "Replace the word at START..END with its next suggestion, cycling on repeats."
  (pcase-let* ((`(,_ ,_ ,word ,suggestions ,index)
                (if (and (eq last-command this-command) flyspell--cycle)
                    flyspell--cycle
                  ;; A fresh correction: one before it is over.
                  (setq flyspell--cycle nil)
                  (let ((word (buffer-substring-no-properties start end)))
                    (list start end word
                          (let ((found (romacs-spell-suggest word (ispell--languages))))
                            (if (eq found t) nil found))
                          -1))))
               (index (1+ index)))
    (if (null suggestions)
        (message "No correction for %s" word)
      ;; Past the last suggestion, the word as it was.
      (let ((replacement (if (< index (length suggestions)) (nth index suggestions) word)))
        (ispell--replace start end replacement)
        (setq flyspell--cycle (list start (+ start (length replacement)) word suggestions
                                    (if (equal replacement word) -1 index)))
        (message "%s → %s" word replacement)))))

(defun flyspell--repeated-span ()
  "START..END of the correction under way, when this command repeats it."
  (and (eq last-command this-command) flyspell--cycle
       (cons (nth 0 flyspell--cycle) (nth 1 flyspell--cycle))))

(defun flyspell-auto-correct-word ()
  "Correct the word before point with its first suggestion.
Again, right away: the next suggestion, then the word as it was."
  (interactive)
  (let ((span (or (flyspell--repeated-span)
                  (pcase-let ((`(,_ ,start ,end) (flyspell--word-before-point)))
                    (cons start end)))))
    (flyspell--auto-correct (car span) (cdr span))))

(defun flyspell-auto-correct-previous-word (&optional _position)
  "Correct the last misspelled word before point, as `flyspell-auto-correct-word'."
  (interactive)
  (let ((span (or (flyspell--repeated-span)
                  (car (last (flyspell--errors (point-min) (point)))))))
    (if (null span)
        (message "No misspelled word before point")
      (save-excursion (flyspell--auto-correct (car span) (cdr span))))))

(provide 'flyspell)

;;; flyspell.el ends here
