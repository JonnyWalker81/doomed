;;; romacs-search-floater.el --- A search's matches over its window  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The floater of `romacs-search-mode': a menu (romacs-popup.el) at the
;; bottom of the searched window, which takes no focus and resizes
;; nothing.  Its first line is the query and the current match's number;
;; then a row a match: its line's number, the line in its faces with the
;; match marked, and the definition or heading it is in, where that is
;; known at once (a parse tree, an index already made, a heading close
;; above).  Only the rows shown are made.

;;; Code:

(eval-when-compile (require 'cl-lib))
(require 'romacs-search)
(require 'romacs-popup)
(require 'romacs-truncate)

(declare-function treesit-defun-at-point "treesit" ())
(declare-function treesit-defun-name "treesit" (node))

(defface romacs-search-match '((t :inherit romacs-popup-key))
  "The match in a row.")

(defface romacs-search-selected '((t :inherit romacs-layer-selection :extend t))
  "The row of the current match: the band the display draws under it.")

(defface romacs-search-number '((t :inherit romacs-popup-also))
  "A row's line number.")

(defface romacs-search-context '((t :inherit romacs-popup-also))
  "The definition or heading a row's match is in.")

(defface romacs-search-count '((t :inherit romacs-popup-also))
  "The current match's number, and how many there are.")

(defface romacs-search-query '((t :inherit romacs-popup-title))
  "The query, in the floater's first line.")

(defface romacs-search-terms '((t :inherit romacs-popup-key))
  "The terms that narrow the matches, in the floater's first line.")

(defface romacs-search-rule '((t :inherit romacs-popup-key))
  "The rule before the current match's row.")

(defcustom romacs-search-glyphs '((rule . "▎") (narrow . "›") (unknown . "?") (more . "+") (hidden . "⋯"))
  "The floater's glyphs, by role.
`rule' leads the current row, `narrow' stands before the terms, `unknown'
for a number not known yet, `more' after a count that still grows, and
`hidden' before the line of a match in folded text."
  :type '(alist :key-type symbol :value-type string)
  :group 'romacs-search)

(defconst romacs-search-floater--buffer " *romacs-search*" "The floater's buffer.")

(defun romacs-search-floater--glyph (role)
  "The glyph of ROLE."
  (alist-get role romacs-search-glyphs ""))

;;; What a match is in

(defconst romacs-search-floater--reach 20000
  "Characters above a match its heading is looked for in.")

(defun romacs-search-floater--context (position)
  "The name of what POSITION is in, or nil when that is not known at once."
  (save-excursion
    (save-match-data
      (goto-char position)
      (ignore-errors
        (cond ((and (bound-and-true-p treesit-primary-parser) (treesit-defun-at-point))
               (treesit-defun-name (treesit-defun-at-point)))
              ((derived-mode-p 'lisp-data-mode) (romacs-search-floater--lisp-context))
              ((derived-mode-p 'org-mode 'outline-mode 'markdown-mode 'romacs-markdown-mode)
               (let ((heading "^\\(?:\\*+\\|#+\\)[ \t]+\\(.+\\)$"))
                 (unless (save-excursion (goto-char (pos-bol)) (looking-at-p heading))
                   (romacs-search-floater--above heading)))))))))

(defun romacs-search-floater--lisp-context ()
  "The name the top-level form above point defines."
  (unless (eq (char-after (pos-bol)) ?\;)
    (and (romacs-search-floater--above "^(.*")
         (looking-at "(\\S-*def\\S-*\\s-+['(]?\\([^][()\"' \t\n]+\\)")
         (match-string-no-properties 1))))

(defun romacs-search-floater--above (regexp)
  "Go to REGEXP's last match up to point's line, not far above.
Return its first group, or the match."
  (let ((limit (max (point-min) (- (point) romacs-search-floater--reach))) (case-fold-search nil))
    (goto-char (pos-eol))
    (and (re-search-backward regexp limit t) (or (match-string-no-properties 1) t))))

;;; Rows

(cl-defstruct (romacs-search-floater-row (:copier nil))
  "A match as it is drawn: its line's NUMBER, what it is in (CONTEXT, or
nil) and the COLUMNS that has, its line's TEXT with the match from FROM
to TO, and whether it is
the CURRENT one, or a REPEAT of the line above it."
  number context (columns 0) text from to current repeat)

(defun romacs-search-floater--text (start end room)
  "The line START is on as (TEXT FROM TO): about ROOM columns of it, with
the match up to END at FROM to TO."
  (let* ((bol (save-excursion (goto-char start) (pos-bol)))
         (eol (save-excursion (goto-char start) (pos-eol)))
         (indent (save-excursion (goto-char bol) (skip-chars-forward " \t" eol) (min start (point))))
         (match (min end eol))
         (left (romacs-search-floater--left indent start match eol room))
         (cut (if (> left indent) (truncate-string-ellipsis) ""))
         (text (concat cut (romacs-search-floater--plain (buffer-substring left (min eol (+ left room 1))))))
         (shift (- (length cut) left)))
    (list text (min (length text) (+ start shift)) (min (length text) (+ match shift)))))

(defun romacs-search-floater--left (indent start end eol room)
  "Where a line's excerpt begins so that its match, START to END, shows.
The line is INDENT to EOL, and ROOM the columns there are: INDENT if the
match ends within them, else what leaves the match its columns."
  (let ((ends (string-width (truncate-string-ellipsis))))
    (cl-flet ((columns (from to) (string-width (buffer-substring-no-properties from to))))
      (if (and (<= (- end indent) room)
               (<= (columns indent end)
                   (if (and (<= (- eol indent) room) (<= (columns indent eol) room)) room (- room ends))))
          indent
        (let* ((match (if (< (- end start) room) (columns start end) room))
               (spare (min (/ room 3) (- room match (* 2 ends)))) (left start))
          (while (and (> left indent) (>= (setq spare (- spare (char-width (char-before left)))) 0))
            (setq left (1- left)))
          left)))))

(defun romacs-search-floater--plain (text)
  "TEXT with no property but its faces, and each control character a space."
  (let ((faces nil) (at 0))
    (while (< at (length text))
      (let ((next (next-single-property-change at 'face text (length text))))
        (when-let* ((face (get-text-property at 'face text))) (push (list at next face) faces))
        (setq at next)))
    (let ((plain (replace-regexp-in-string "[[:cntrl:]]" " " (substring-no-properties text) t t)))
      (pcase-dolist (`(,from ,to ,face) faces) (put-text-property from to 'face face plain))
      plain)))

(defvar romacs-search-floater--legible (make-hash-table :test 'equal)
  "(FOREGROUND . BACKGROUND) -> FOREGROUND as it reads on BACKGROUND.")

(defun romacs-search-floater--on (foreground background)
  "FOREGROUND moved until it reads on BACKGROUND, or as it is if either is unknown."
  (if (not (and (stringp foreground) (stringp background))) foreground
    (with-memoization (gethash (cons foreground background) romacs-search-floater--legible)
      (or (romacs-color-legible foreground background romacs-popup-key-contrast) foreground))))

(defun romacs-search-floater--legibly (line background)
  "Make each face of LINE read on BACKGROUND, and return it."
  (let ((at 0))
    (while (< at (length line))
      (let* ((next (next-single-property-change at 'face line (length line)))
             (face (get-text-property at 'face line))
             (foreground (or (romacs-search-floater--foreground face) (face-foreground 'romacs-popup nil t)
                             (face-foreground 'default nil t)))
             (legible (romacs-search-floater--on foreground background)))
        (unless (equal foreground legible)
          (add-face-text-property at next (list :foreground legible) nil line))
        (setq at next))))
  line)

(defun romacs-search-floater--foreground (face)
  "The foreground FACE, a `face' property's value, gives text."
  (cond ((null face) nil)
        ((symbolp face) (and (facep face) (face-foreground face nil t)))
        ((keywordp (car-safe face))
         (or (plist-get face :foreground)
             (romacs-search-floater--foreground (plist-get face :inherit))))
        ((consp face) (seq-some #'romacs-search-floater--foreground face))))

(defconst romacs-search-floater--context-width 72
  "The columns a floater must have for its rows to say what they are in.")

(defun romacs-search-floater-rows (session width)
  "The rows SESSION's floater, WIDTH columns wide, shows, in the searched buffer."
  (let* ((set (romacs-search--shown session)) (top (romacs-search-session-top session))
         (index (romacs-search--index session))
         (matches (cl-loop for at from top below (+ top (romacs-search--rows session))
                           for match = (romacs-search-set-ref set at)
                           while match collect (cons (eql at index) match)))
         (rows (mapcar (lambda (match)
                         (make-romacs-search-floater-row
                          :current (car match)
                          :number (romacs-search-floater--line-number (cadr match))
                          :context (and (>= width romacs-search-floater--context-width)
                                        (romacs-search-floater--context (cadr match)))))
                       matches))
         (digits (romacs-search-floater--digits rows)))
    (cl-loop for (row next) on rows while next
             when (and (not (romacs-search-floater-row-current next))
                       (eql (romacs-search-floater-row-number row) (romacs-search-floater-row-number next)))
             do (setf (romacs-search-floater-row-repeat next) t))
    (cl-loop for row in rows for (_ start . end) in matches
             do (let ((room (- width digits 2)))
                  (setf (romacs-search-floater-row-columns row) (romacs-search-floater--context-columns row start room))
                  (setq room (- room (romacs-search-floater-row-columns row)))
                  (pcase-let* ((mark (if (invisible-p start)
                                        (propertize (concat (romacs-search-floater--glyph 'hidden) " ")
                                                    'face 'romacs-search-number)
                                      ""))
                               (`(,text ,from ,to)
                                (romacs-search-floater--text start end (max 1 (- room (string-width mark))))))
                    (setf (romacs-search-floater-row-text row) (concat mark text)
                          (romacs-search-floater-row-from row) (+ from (length mark))
                          (romacs-search-floater-row-to row) (+ to (length mark))))))
    rows))

(defconst romacs-search-floater--fontify-limit 4000000
  "Characters a buffer may have for its rows to be given their faces.")

(defun romacs-search-floater-fontify (session)
  "Give the lines SESSION's rows show the faces their mode gives them.
Return whether any had none, stopping when input comes."
  (let* ((set (romacs-search--shown session)) (top (romacs-search-session-top session)) (some nil))
    (when (and jit-lock-mode (< (buffer-size) romacs-search-floater--fontify-limit))
      (while-no-input
        (save-excursion
          (cl-loop with inhibit-message = t with message-log-max = nil
                   for at from top below (+ top (romacs-search--rows session))
                   for match = (romacs-search-set-ref set at)
                   while match
                   do (goto-char (car match))
                      (let ((start (pos-bol)) (end (pos-eol)))
                        (when (and (< (- end start) 2000) (text-property-any start end 'fontified nil))
                          (setq some t)
                          (jit-lock-fontify-now start end)))))))
    some))

(defun romacs-search-floater--digits (rows)
  "The columns the line numbers of ROWS take."
  (length (number-to-string (apply #'max 1 (mapcar #'romacs-search-floater-row-number rows)))))

(defconst romacs-search-floater--context-least 12
  "The columns a context keeps beside a line that needs the room.")

(defun romacs-search-floater--context-columns (row start room)
  "The columns of ROOM that ROW's context takes, with the gap before it.
The line at START comes first; the context has what it leaves."
  (if-let* ((context (and (not (romacs-search-floater-row-repeat row)) (romacs-search-floater-row-context row))))
      (let ((line (save-excursion (goto-char start) (- (pos-eol) (progn (back-to-indentation) (point))))))
        (+ 2 (min (string-width context) (/ room 3)
                  (max romacs-search-floater--context-least (- room 2 line)))))
    0))

(defun romacs-search-floater--line-number (position)
  "The number of POSITION's line among the accessible ones, from the text's
index of lines, which the mode line reads, where a window shows it."
  (save-excursion
    (goto-char position)
    (let ((number (if (eq (current-buffer) (window-buffer)) (string-to-number (format-mode-line "%l")) 0)))
      (if (> number 0) number (line-number-at-pos)))))

(defun romacs-search-floater--scroll (session)
  "Put SESSION's top row where the current one shows, away from the edges."
  (let* ((set (romacs-search--shown session)) (index (or (romacs-search--index session) 0))
         (first (romacs-search-set-first set)) (last (romacs-search-set-last set))
         (rows (romacs-search--rows session))
         (margin (min 2 (/ (1- rows) 2)))
         (top (romacs-search-session-top session)))
    (setf (romacs-search-session-top session)
          (max first
               (min (max first (- (1+ last) rows))
                    (min (- index margin) (max top (- (+ index margin 1) rows))))))))

;;; Drawing

(defun romacs-search-floater--count (session)
  "SESSION's current match's number and how many there are, as far as known."
  (let* ((set (romacs-search--shown session)) (index (romacs-search--index session))
         (place (and index (romacs-search-set-place set index))))
    (format "%s/%s%s" (or place (if (= (romacs-search-set-count set) 0) 0 (romacs-search-floater--glyph 'unknown)))
            (romacs-search-floater--number (romacs-search-set-count set))
            (if (romacs-search-set-done-p set) "" (romacs-search-floater--glyph 'more)))))

(defun romacs-search-floater--number (n)
  "N, shortened from a million on."
  (if (< n 1000000) (number-to-string n) (format "%.1fM" (/ n 1000000.0))))

(defun romacs-search-floater--head (session width)
  "The floater's first line, WIDTH columns: SESSION's query and count."
  (let* ((count (propertize (romacs-search-floater--count session) 'face 'romacs-search-count))
         (terms (romacs-search-session-terms session))
         (query (concat (propertize (romacs-search-floater--plain isearch-string) 'face 'romacs-search-query)
                        (and terms (concat (propertize (format " %s " (romacs-search-floater--glyph 'narrow))
                                                       'face 'romacs-search-count)
                                           (propertize terms 'face 'romacs-search-terms)))))
         (room (max 1 (- width (string-width count) 1)))
         (query (if (> (string-width query) room) (romacs-truncate query room) query)))
    (concat query (make-string (max 1 (- width (string-width query) (string-width count))) ?\s) count)))

(defun romacs-search-floater--line (row digits width)
  "ROW as a line WIDTH columns wide, its number DIGITS long, after its gutter."
  (let* ((rule (if (romacs-search-floater-row-current row)
                   (propertize (romacs-search-floater--glyph 'rule) 'face 'romacs-search-rule)
                 " "))
         (text (copy-sequence (romacs-search-floater-row-text row)))
         (number (propertize (format (format "%%%ds  " digits)
                                     (if (romacs-search-floater-row-repeat row) "" (romacs-search-floater-row-number row)))
                             'face 'romacs-search-number))
         (columns (romacs-search-floater-row-columns row))
         (context (and (> columns 2) (propertize (romacs-truncate-middle (romacs-search-floater-row-context row) (- columns 2))
                                                 'face 'romacs-search-context)))
         (room (- width (string-width number) columns)))
    (add-face-text-property (romacs-search-floater-row-from row) (romacs-search-floater-row-to row)
                            'romacs-search-match nil text)
    (when (> (string-width text) room) (setq text (romacs-truncate text room)))
    (let ((line (concat rule number text
                        (and context (concat (make-string (- width (string-width number) (string-width text) (string-width context)) ?\s) context)))))
      (when (romacs-search-floater-row-current row)
        (add-face-text-property 0 (length line) 'romacs-search-selected t line))
      (romacs-search-floater--legibly
       line (face-background (if (romacs-search-floater-row-current row) 'romacs-search-selected 'romacs-popup) nil t))
      ;; A heading's size or family would make its row taller than the others.
      (add-face-text-property 0 (length line) (romacs-search-floater--size) nil line)
      line)))

(defun romacs-search-floater--size ()
  "The size and family every row is drawn in, as a face."
  (list :height (face-attribute 'default :height) :family (face-attribute 'default :family)))

(defun romacs-search-floater--width (window)
  "The columns of the floater's text at WINDOW's bottom, inside its gutters."
  (pcase-let ((`(,left ,_ ,right ,_) (window-edges window t nil t)))
    (max 20 (- (/ (- right left 24 (* 2 (plist-get (alist-get 'hints romacs-popup-look) :padding)))
                  (frame-char-width (window-frame window)))
               3))))

(defun romacs-search-floater-show (session)
  "Show SESSION's floater at its window's bottom, as its state has it."
  (let ((window (romacs-search-session-window session)))
    (when (and (window-live-p window) (display-graphic-p)
               (> (window-body-height window) 6))
      (romacs-search-floater--scroll session)
      (let* ((width (romacs-search-floater--width window))
             (rows (with-current-buffer (romacs-search-session-buffer session)
                     (romacs-search-floater-rows session width)))
             (digits (romacs-search-floater--digits rows))
             (head (romacs-search-floater--head session width))
             (buffer (get-buffer-create romacs-search-floater--buffer)))
        (with-current-buffer buffer
          (let ((inhibit-modification-hooks t))
            (setq-local truncate-lines t mode-line-format nil buffer-undo-list t)
            (erase-buffer)
            (insert " " head)
            (dolist (row rows) (insert "\n" (romacs-search-floater--line row digits width)))
            (goto-char (point-min))))
        (let ((frame (romacs-popup-show 'hints buffer :anchor window :columns (+ width 3)
                                        :lines (1+ (length rows)) :max-lines (1+ romacs-search-rows)))
              (selection (cl-position-if #'romacs-search-floater-row-current rows)))
          (when frame
            (set-frame-parameter frame 'romacs-layer-selection (and selection (1+ selection)))
            (unless (memq #'romacs-search-floater--claim romacs-layer-echo-claim-functions)
              (add-hook 'romacs-layer-echo-claim-functions #'romacs-search-floater--claim)
              (romacs-layer-toast-clear))
            (romacs-search-floater--clear window frame)))))))

(defun romacs-search-floater-hide ()
  "Hide the floater."
  (remove-hook 'romacs-layer-echo-claim-functions #'romacs-search-floater--claim)
  (when (get-buffer romacs-search-floater--buffer)
    (romacs-popup-hide romacs-search-floater--buffer)))

(defun romacs-search-floater--claim (text)
  "Claim TEXT, the echo area's message, when the floater says it already."
  (and romacs-search--session (string-prefix-p (substring-no-properties (isearch-message-prefix)) text)))

(defun romacs-search-floater--clear (window frame)
  "Scroll WINDOW until its point shows above FRAME, if FRAME covers it."
  (let* ((top (nth 1 (window-edges window t nil t)))
         (line (default-line-height))
         (above (- (cdr (frame-position frame)) top))
         (place (pos-visible-in-window-p (window-point window) window t)))
    ;; Covered, it moves up as far as it must; out of sight, to the middle.
    (when (or (null place) (> (+ (nth 1 place) (* 2 line)) above))
      (with-selected-window window
        (recenter (max 0 (if place (- (/ above line) 3) (/ (- above line) line 2))))))))

(provide 'romacs-search-floater)
;;; romacs-search-floater.el ends here
