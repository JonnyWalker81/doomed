;;; romacs-treesit-code.el --- Code in any buffer, coloured by its tree-sitter mode -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; A buffer that holds code in another language, a Markdown code block or
;; an agent's reply, colours it with `romacs-treesit-fontify-code': the
;; faces that language's tree-sitter mode gives the code, added to the
;; faces already there.  Each block is its own document, so an unclosed
;; brace in one cannot reach the next: it is parsed alone, in a hidden
;; buffer in the language's mode (its hooks held back), one such buffer
;; per buffer and language.  A block that only grew since the last call, as
;; a reply streams in, is parsed again from what it was.
;; `romacs-treesit-fontify-string' does the same for text in no buffer.

;;; Code:

(declare-function treesit-font-lock-fontify-region "treesit" (start end &optional loudly))

(require 'romacs-treesit)    ; `romacs-treesit--mode-languages'

(defvar-local romacs-treesit--code-buffers nil
  "This buffer's hidden code buffers, as (LANGUAGE . BUFFER).
They die with the buffer, or when its major mode changes.")

(defvar sh-set-shell-hook)

(defvar romacs-treesit--string-buffers nil
  "The hidden code buffers `romacs-treesit-fontify-string' uses, as
\(LANGUAGE . BUFFER).")

(defun romacs-treesit-code-mode (language)
  "The tree-sitter mode for LANGUAGE, when its grammar is available."
  (let ((mode (car (rassq language romacs-treesit--mode-languages))))
    (and mode (fboundp mode) (treesit-language-available-p language) mode)))

(defun romacs-treesit-code-language-p (language)
  "Whether LANGUAGE has a grammar and a tree-sitter mode, so that
`romacs-treesit-fontify-code' colours its code."
  (and (romacs-treesit-code-mode language) t))

(defun romacs-treesit--kill-code-buffers ()
  "Kill this buffer's hidden code buffers."
  (dolist (entry romacs-treesit--code-buffers)
    (when (buffer-live-p (cdr entry)) (kill-buffer (cdr entry)))))


(defun romacs-treesit--code-buffer (language mode owners)
  "The live hidden buffer for LANGUAGE in OWNERS's alist, made in MODE.
OWNERS is a symbol whose value is the alist."
  (let ((entry (assq language (symbol-value owners))))
    (if (buffer-live-p (cdr entry))
        (cdr entry)
      (let ((buffer (generate-new-buffer (format " *romacs-code %s*" language) t)))
        ;; No hook of the user's runs for a buffer no one sees: the mode's
        ;; own are held back, and these run as a mode starts.  Nor is what
        ;; the mode says as it starts (a guessed offset, a shell) shown.
        (with-current-buffer buffer
          (let ((change-major-mode-hook nil) (after-change-major-mode-hook nil)
                (sh-set-shell-hook nil) (inhibit-message t))
            (delay-mode-hooks (funcall mode))))
        (set owners (cons (cons language buffer) (assq-delete-all language (symbol-value owners))))
        buffer))))

(defun romacs-treesit--code-text (text)
  "Make the current buffer hold TEXT, by appending when it holds the
start of TEXT already."
  (let ((size (buffer-size)))
    (if (and (<= size (length text))
             (string= (buffer-substring-no-properties 1 (1+ size)) (substring text 0 size)))
        (progn (goto-char (point-max)) (insert (substring text size)))
      (erase-buffer)
      (insert text))))

(defun romacs-treesit--fontify-in (code text from to)
  "Fontify FROM..TO of TEXT in the hidden buffer CODE: its face runs,
as (START END FACE), offsets from 0."
  (with-current-buffer code
    (let ((inhibit-read-only t))
      (romacs-treesit--code-text text)
      (let ((start (1+ from)) (end (1+ to)) runs)
        (with-silent-modifications
          (treesit-font-lock-fontify-region start end))
        (while (< start end)
          (let ((next (next-single-property-change start 'face nil end)))
            (push (list (1- start) (1- next) (get-text-property start 'face)) runs)
            (setq start next)))
        (nreverse runs)))))

(defun romacs-treesit-fontify-code (language block-beg block-end &optional start end replace)
  "Colour START..END of the code block BLOCK-BEG..BLOCK-END as LANGUAGE.
START and END default to the block's bounds.  The faces are those
LANGUAGE's tree-sitter mode gives the text in a buffer that holds only
the block, at `treesit-font-lock-level'; each is added in front of the
faces already there, as `add-face-text-property' does, or with REPLACE
non-nil put in their place.  LANGUAGE is a tree-sitter language symbol,
such as `python'; one with no grammar or mode leaves the text as it is.
The block is parsed in a hidden buffer that dies with this one, which a
buffer made with its hooks inhibited (`with-temp-buffer') cannot see to:
there, use `romacs-treesit-fontify-string'.  Returns nil."
  (let ((mode (romacs-treesit-code-mode language))
        (start (or start block-beg)) (end (or end block-end)))
    (when (and mode (< start end))
      (let ((code (romacs-treesit--code-buffer language mode 'romacs-treesit--code-buffers))
            (text (buffer-substring-no-properties block-beg block-end)))
        (romacs-treesit--code-hold code block-beg)
        (add-hook 'kill-buffer-hook #'romacs-treesit--kill-code-buffers nil t)
        (add-hook 'change-major-mode-hook #'romacs-treesit--kill-code-buffers nil t)
        (pcase-dolist (`(,from ,to ,face) (romacs-treesit--fontify-in code text (- start block-beg) (- end block-beg)))
          (let ((from (+ block-beg from)) (to (+ block-beg to)))
            (cond (replace (put-text-property from to 'face face))
                  (face (add-face-text-property from to face)))))))
    nil))

;; A growing block's hidden buffer is known by the block, not by its text:
;; comparing that would cost the block's length at every append.

(defvar-local romacs-treesit--code-block nil
  "In a hidden code buffer, the block whose text it holds, as a marker at
its start, nil when none is known.")

(defun romacs-treesit--code-hold (code block-beg)
  "Note that the hidden buffer CODE holds the current buffer's block at
BLOCK-BEG."
  (let ((marker (copy-marker block-beg)))
    (with-current-buffer code
      (when romacs-treesit--code-block (set-marker romacs-treesit--code-block nil))
      (setq romacs-treesit--code-block marker))))

(defun romacs-treesit--code-grow (code block-beg block-end grown)
  "Make the hidden buffer CODE hold the current buffer's block
BLOCK-BEG..BLOCK-END, whose text before GROWN is as it was when CODE last
held it.  Return where CODE's text now differs from what it was, or nil,
CODE as it was, when it holds another block's."
  (let* ((held (buffer-local-value 'romacs-treesit--code-block code))
         (size (buffer-size code))
         (keep (- grown block-beg)))
    (when (and held (eq (marker-buffer held) (current-buffer)) (= held block-beg) (<= keep size))
      ;; The line that grew: its start is as it was, the rest is put anew.
      (let ((text (buffer-substring-no-properties grown block-end)))
        (with-current-buffer code
          (let* ((inhibit-read-only t) (at (1+ keep)) (had (buffer-substring-no-properties at (point-max)))
                 (same (if (string-prefix-p had text) (length had) 0)))
            (unless (= same (length had)) (delete-region (+ at same) (point-max)))
            (goto-char (point-max))
            (insert (substring text same))
            (+ at same)))))))

(defun romacs-treesit--code-lines (range)
  "RANGE, (START . END) positions, as whole lines."
  (save-excursion
    (cons (progn (goto-char (min (car range) (point-max))) (line-beginning-position))
          (progn (goto-char (min (cdr range) (point-max))) (line-end-position)))))

(defun romacs-treesit--code-changed (code from)
  "Fontify what changed in the hidden buffer CODE, whose text from FROM on
is new: that, and what its parse says the new text changed before it, in
whole lines.  Return the ranges, as (START . END) positions there."
  (with-current-buffer code
    (let ((ranges nil))
      (pcase-dolist (`(,start . ,end)
                     (sort (mapcar #'romacs-treesit--code-lines
                                   (cons (cons from (point-max))
                                         (treesit-parser-changed-regions treesit-primary-parser)))
                           (lambda (a b) (< (car a) (car b)))))
        (if (and ranges (<= start (cdar ranges)))
            (setcdr (car ranges) (max end (cdar ranges)))
          (push (cons start end) ranges)))
      (with-silent-modifications
        (pcase-dolist (`(,start . ,end) ranges)
          (treesit-font-lock-fontify-region start end)))
      (nreverse ranges))))

(defun romacs-treesit--code-replay (code block-beg ranges base)
  "Write the faces of the hidden buffer CODE's RANGES over BASE in the
current buffer's block at BLOCK-BEG."
  (pcase-dolist (`(,start . ,end) ranges)
    (put-text-property (+ block-beg (1- start)) (+ block-beg (1- end)) 'face base)
    (while (< start end)
      (let ((next (next-single-property-change start 'face code end))
            (face (get-text-property start 'face code)))
        (when face
          (add-face-text-property (+ block-beg (1- start)) (+ block-beg (1- next)) face))
        (setq start next)))))

(defun romacs-treesit-fontify-grown (language block-beg block-end grown base)
  "Colour the code block BLOCK-BEG..BLOCK-END as LANGUAGE, coloured as that
already but for its text from GROWN on.  BASE is the face all of it has
under its colours.  Only the text that came and what it changed before it
is written: its faces come out as `romacs-treesit-fontify-code' over all
of it, with BASE there first, would leave them.  Returns nil."
  (when-let* ((mode (romacs-treesit-code-mode language)))
    (let* ((code (romacs-treesit--code-buffer language mode 'romacs-treesit--code-buffers))
           (from (romacs-treesit--code-grow code block-beg block-end grown)))
      (if from
          (romacs-treesit--code-replay code block-beg (romacs-treesit--code-changed code from) base)
        ;; Another block's text there since: all of it again.
        (put-text-property block-beg block-end 'face base)
        (romacs-treesit-fontify-code language block-beg block-end))))
  nil)

(defun romacs-treesit-fontify-string (language string)
  "A copy of STRING with the faces LANGUAGE's tree-sitter mode gives it.
STRING's own faces stay behind them.  LANGUAGE is as
`romacs-treesit-fontify-code' takes it; with no grammar or mode, the copy
is plain."
  (with-temp-buffer
    (insert string)
    (let ((mode (romacs-treesit-code-mode language)))
      (when (and mode (> (buffer-size) 0))
        (let ((code (romacs-treesit--code-buffer language mode 'romacs-treesit--string-buffers)))
          (pcase-dolist (`(,from ,to ,face) (romacs-treesit--fontify-in code string 0 (length string)))
            (when face (add-face-text-property (1+ from) (1+ to) face))))))
    (buffer-string)))

(provide 'romacs-treesit-code)
;;; romacs-treesit-code.el ends here
