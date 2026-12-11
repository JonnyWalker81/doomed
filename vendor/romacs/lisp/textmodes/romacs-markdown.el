;;; romacs-markdown.el --- Markdown, parsed in Rust -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Romacs's one Markdown: CommonMark with GFM tables, strikethrough and
;; task lists, parsed by pulldown-cmark in Rust (crates/romacs-vm/src/
;; markdown/).  Rust reads the text and writes the faces; this file holds
;; what users customise: the faces, and which face each kind of element
;; gets (`romacs-markdown-faces').
;;
;; - `romacs-markdown-fontify-region' faces a region as one document, in
;;   place.  Called again as text arrives at the region's end (a streamed
;;   reply), it rewrites only the last blocks.
;; - `romacs-markdown-blocks' returns a region's block structure: headings,
;;   code blocks with their language and body, tables, list items, quotes.
;; - `romacs-markdown-code-at' finds the fenced code block at a position,
;;   `romacs-markdown-code-text' its code and `romacs-markdown-code-mode' the
;;   major mode its language names (romacs-markdown-code.el edits it).
;; - `romacs-markdown-string' returns a string's fontified copy.
;; - `romacs-markdown-table-grid' draws a pipe table as a grid within a
;;   width, for text shown rather than edited (an agent's reply).
;;
;; A code block is coloured as its language: by the language's tree-sitter
;; mode (romacs-treesit-code.el), else by its lexical classes
;; (romacs-lexical.el).  No major mode runs for it.

;;; Code:

(declare-function romacs-markdown--fontify "markdown.rs" (beg end faces &optional from hide-links))
(declare-function romacs-markdown--labels "markdown.rs" (beg end))
(declare-function romacs-markdown--blocks "markdown.rs" (beg end))
(declare-function romacs-markdown--table-grid "markdown.rs" (source width faces &optional literal labels))
(declare-function romacs-treesit-code-language-p "romacs-treesit-code" (language))
(declare-function romacs-treesit-code-mode "romacs-treesit-code" (language))
(declare-function romacs-markdown--block-at "markdown.rs" (pos))
(declare-function romacs-treesit-fontify-code "romacs-treesit-code" (language block-beg block-end &optional start end replace))
(declare-function romacs-treesit-fontify-string "romacs-treesit-code" (language string))

(defvar romacs-treesit--mode-languages)

(require 'romacs-lexical)
(require 'seq)
(require 'romacs-theme)        ; `romacs-color-band'

(defgroup romacs-markdown nil
  "Markdown, parsed in Rust."
  :group 'text
  :prefix "romacs-markdown-")

;;; Faces

(defface romacs-markdown-markup '((t :inherit shadow :slant normal :weight normal))
  "Delimiters, fences, list and quote markers, and table pipes.")
(defface romacs-markdown-heading '((t :inherit bold))
  "Every heading; each level's face inherits it.")
(defface romacs-markdown-heading-1 '((t :inherit (romacs-markdown-heading outline-1)))
  "A level 1 heading.")
(defface romacs-markdown-heading-2 '((t :inherit (romacs-markdown-heading outline-2)))
  "A level 2 heading.")
(defface romacs-markdown-heading-3 '((t :inherit (romacs-markdown-heading outline-3)))
  "A level 3 heading.")
(defface romacs-markdown-heading-4 '((t :inherit (romacs-markdown-heading outline-4)))
  "A level 4 heading.")
(defface romacs-markdown-heading-5 '((t :inherit (romacs-markdown-heading outline-5)))
  "A level 5 heading.")
(defface romacs-markdown-heading-6 '((t :inherit (romacs-markdown-heading outline-6)))
  "A level 6 heading.")
(defface romacs-markdown-emphasis '((t :inherit italic))
  "Emphasis: *text*.")
(defface romacs-markdown-strong '((t :inherit bold))
  "Strong emphasis: **text**.")
(defface romacs-markdown-strike '((t :strike-through t))
  "Strikethrough: ~~text~~.")
(defface romacs-markdown-code-block
  '((((background dark)) :inherit fixed-pitch :background "#1f1f1f" :extend t)
    (((background light)) :inherit fixed-pitch :background "#efefef" :extend t)
    (t :inherit fixed-pitch :extend t))
  "A code block, fences included: a band to the window's edge, a little
apart from the text's background.")
(defface romacs-markdown-code '((t :inherit (fixed-pitch font-lock-constant-face)))
  "An inline code span.")
(defface romacs-markdown-language '((t :inherit font-lock-type-face))
  "A fenced code block's language.")
(defface romacs-markdown-link '((t :inherit link))
  "A link's text, or an autolink.")
(defface romacs-markdown-url '((t :inherit (shadow font-lock-string-face)))
  "A link's destination, or a link reference definition.")
(defface romacs-markdown-image '((t :inherit romacs-markdown-link))
  "An image.")
(defface romacs-markdown-list-marker '((t :inherit (romacs-markdown-markup font-lock-builtin-face)))
  "A list item's bullet or number.")
(defface romacs-markdown-task '((t :inherit font-lock-builtin-face))
  "A task list item's box.")
(defface romacs-markdown-quote '((t :inherit font-lock-doc-face))
  "A block quote.")
(defface romacs-markdown-table '((t :inherit fixed-pitch))
  "A table.")
(defface romacs-markdown-table-header '((t :inherit bold))
  "A table's header row.")
(defface romacs-markdown-rule '((t :inherit romacs-markdown-markup))
  "A thematic break.")
(defface romacs-markdown-html '((t :inherit font-lock-comment-face))
  "An HTML block or inline HTML.")

;; Its band where a theme gives none: from the theme's own background.
(defun romacs-markdown--derive (&rest _)
  "Make `romacs-markdown-code-block''s default spec a band: the text's
background mixed toward its colour until they stand 1.15:1 apart, as
`romacs-color-band' mixes, so lighter on a dark theme and darker on a
light one.  A theme that styles the face replaces this spec."
  (when-let* ((bg (romacs-color-hex (face-background 'default nil t)))
              (fg (romacs-color-hex (face-foreground 'default nil t)))
              (band (romacs-color-band bg fg)))
    (face-spec-set 'romacs-markdown-code-block
                   `((t :inherit fixed-pitch :background ,band :extend t))
                   'face-defface-spec)))

(add-hook 'enable-theme-functions #'romacs-markdown--derive)
(add-hook 'disable-theme-functions #'romacs-markdown--derive)
(romacs-markdown--derive)

(defcustom romacs-markdown-faces
  '((markup . romacs-markdown-markup)
    (heading-1 . romacs-markdown-heading-1) (heading-2 . romacs-markdown-heading-2)
    (heading-3 . romacs-markdown-heading-3) (heading-4 . romacs-markdown-heading-4)
    (heading-5 . romacs-markdown-heading-5) (heading-6 . romacs-markdown-heading-6)
    (emphasis . romacs-markdown-emphasis) (strong . romacs-markdown-strong)
    (strike . romacs-markdown-strike) (code . romacs-markdown-code)
    (code-block . romacs-markdown-code-block) (language . romacs-markdown-language)
    (link . romacs-markdown-link) (url . romacs-markdown-url) (image . romacs-markdown-image)
    (list-marker . romacs-markdown-list-marker) (task . romacs-markdown-task)
    (quote . romacs-markdown-quote) (table . romacs-markdown-table)
    (table-header . romacs-markdown-table-header) (rule . romacs-markdown-rule)
    (html . romacs-markdown-html))
  "The face of each kind of Markdown element.
Where elements nest, the inner one's face comes first in the text's
`face' list.  A kind left out, or given nil, gets no face."
  :type '(alist :key-type (choice (const markup)
                                  (const heading-1) (const heading-2) (const heading-3)
                                  (const heading-4) (const heading-5) (const heading-6)
                                  (const emphasis) (const strong) (const strike)
                                  (const code) (const code-block) (const language)
                                  (const link) (const url) (const image)
                                  (const list-marker) (const task) (const quote)
                                  (const table) (const table-header) (const rule) (const html))
                :value-type (choice face (const :tag "None" nil)))
  :group 'romacs-markdown)

(defvar-local romacs-markdown--link-display-managed nil
  "Non-nil in buffers whose link display follows
`romacs-markdown-link-descriptive'.")

(defvar romacs-markdown-link-display-hook nil
  "Normal hook run after `romacs-markdown-link-descriptive' is applied
to the current buffer.")

(defvar-local romacs-markdown-link-at-point-function nil
  "Function called with POS to return (START END LABEL DEST) for the
Markdown link at POS, or nil.  Set by Markdown and chat modes.")

(defvar romacs-markdown-follow-link-functions nil
  "Abnormal hook run by `romacs-markdown-open-link' with DEST.
The first function returning non-nil handles opening DEST.")

(defvar romacs-markdown-link-descriptive)

(defun romacs-markdown--apply-link-display ()
  "Sync `buffer-invisibility-spec' with `romacs-markdown-link-descriptive'."
  (remove-from-invisibility-spec 'romacs-markdown-link)
  (when romacs-markdown-link-descriptive
    (add-to-invisibility-spec 'romacs-markdown-link))
  (run-hooks 'romacs-markdown-link-display-hook))

(defun romacs-markdown--set-link-display (symbol value &optional local)
  "Set SYMBOL to VALUE and refresh buffers managed by
`romacs-markdown-setup-link-display'.  When LOCAL is non-nil, set
SYMBOL buffer-locally and refresh only the current buffer."
  (if local
      (progn
        (set (make-local-variable symbol) value)
        (when romacs-markdown--link-display-managed
          (romacs-markdown--apply-link-display)))
    (set-default symbol value)
    (dolist (buffer (buffer-list))
      (with-current-buffer buffer
        (when (and romacs-markdown--link-display-managed
                   (not (local-variable-p symbol)))
          (romacs-markdown--apply-link-display))))))

(defcustom romacs-markdown-link-descriptive t
  "When non-nil, show labelled Markdown links as their description alone.
For `[desc](dest)', `[desc][ref]', and shortcut `[desc]', the brackets
and destination carry `invisible' value `romacs-markdown-link', hidden
in buffers configured with `romacs-markdown-setup-link-display'.
Autolinks, empty-label links, link reference definitions, and images
stay visible.  Use `romacs-markdown-toggle-link-display' to toggle in
one buffer."
  :type 'boolean
  :safe #'booleanp
  :set #'romacs-markdown--set-link-display
  :group 'romacs-markdown)

(defun romacs-markdown--eldoc-link (callback &rest _)
  "Report the destination of the Markdown link at point to Eldoc CALLBACK."
  (when (and romacs-markdown-link-at-point-function (< (point) (point-max)))
    (let ((link-face (alist-get 'link romacs-markdown-faces)))
      (when (or (get-text-property (point) 'romacs-markdown-link-target)
                (null link-face)
                (memq link-face (ensure-list (get-text-property (point) 'face))))
        (when-let* ((link (funcall romacs-markdown-link-at-point-function (point)))
                    (label (nth 2 link))
                    (dest (nth 3 link))
                    ((not (string-empty-p dest)))
                    ((not (equal label dest))))
          (funcall callback (propertize dest 'face 'romacs-markdown-url)
                   :thing label :face 'romacs-markdown-link)
          t)))))

(defun romacs-markdown-setup-link-display ()
  "Manage `romacs-markdown-link' invisibility and link Eldoc in the
current buffer according to `romacs-markdown-link-descriptive'."
  (setq-local romacs-markdown--link-display-managed t)
  (add-hook 'hack-local-variables-hook #'romacs-markdown--apply-link-display nil t)
  (add-hook 'eldoc-documentation-functions #'romacs-markdown--eldoc-link nil t)
  (romacs-markdown--apply-link-display))

(defun romacs-markdown--link-display-managed-p (_symbol buffer)
  "Return non-nil when BUFFER manages descriptive Markdown links."
  (buffer-local-value 'romacs-markdown--link-display-managed buffer))

(defun romacs-markdown-toggle-link-display ()
  "Toggle descriptive or literal display of Markdown links in this buffer."
  (interactive)
  (setq-local romacs-markdown-link-descriptive (not romacs-markdown-link-descriptive))
  (romacs-markdown--apply-link-display)
  (message "Markdown links: %s" (if romacs-markdown-link-descriptive "descriptive" "literal")))

(put 'romacs-markdown-toggle-link-display 'completion-predicate
     #'romacs-markdown--link-display-managed-p)

(defcustom romacs-markdown-code-languages
  '(("rs" . rust) ("py" . python) ("python3" . python) ("sh" . bash) ("shell" . bash)
    ("zsh" . bash) ("console" . bash) ("js" . javascript) ("jsx" . javascript)
    ("ts" . typescript) ("c++" . cpp) ("cc" . cpp) ("hpp" . cpp) ("h" . c) ("yml" . yaml)
    ("elisp" . emacs-lisp) ("el" . emacs-lisp))
  "Fence language names, in lower case, to the language they mean.
A name not here means the language it names."
  :type '(alist :key-type string :value-type symbol)
  :group 'romacs-markdown)

;;; Code blocks

(defun romacs-markdown--language (name)
  "The language a fence's language NAME means, or nil for none."
  (when (and name (not (string-empty-p name)))
    (let ((key (downcase name)))
      (or (cdr (assoc key romacs-markdown-code-languages)) (intern key)))))

(defun romacs-markdown--lasting-buffer-p ()
  "Whether the current buffer outlives this command: not a temporary one,
whose hidden code buffers could not be killed with it."
  (not (string-prefix-p " *temp*" (buffer-name))))

(defun romacs-markdown--colour-code (language beg end)
  "Colour BEG..END of the current buffer, a code block's text, as LANGUAGE.
Its faces go in front of those already there."
  (require 'romacs-treesit-code)
  (cond ((not (romacs-treesit-code-language-p language)) (romacs-lexical-colour language beg end))
        ((romacs-markdown--lasting-buffer-p) (romacs-treesit-fontify-code language beg end))
        (t (let ((coloured (romacs-treesit-fontify-string language (buffer-substring-no-properties beg end)))
                 (at 0))
             (while (< at (length coloured))
               (let ((next (next-single-property-change at 'face coloured (length coloured))))
                 (when-let* ((face (get-text-property at 'face coloured)))
                   (add-face-text-property (+ beg at) (+ beg next) face))
                 (setq at next)))))))

(defun romacs-markdown--colour-grown (language beg end grown)
  "Colour BEG..END of the current buffer, a fence's text as LANGUAGE, when
it has changed only from GROWN on and is coloured before that."
  (require 'romacs-treesit-code)
  (let ((base (alist-get 'code-block romacs-markdown-faces)))
    (cond ((not (romacs-treesit-code-language-p language))
           (romacs-lexical-colour-grown language beg end grown base))
          ((romacs-markdown--lasting-buffer-p)
           (romacs-treesit-fontify-grown language beg end grown base))
          ;; Coloured whole, its own face first put back over what was.
          (t (put-text-property beg grown 'face base)
             (romacs-markdown--colour-code language beg end)))))

(defun romacs-markdown--colour-codes (codes)
  "Colour CODES, each (LANGUAGE BEG END GROWN) a code block's text in the
current buffer, as their languages; GROWN, when not nil, is where that
text has changed from since it was last coloured."
  (pcase-dolist (`(,name ,beg ,end ,grown) codes)
    (when-let* ((language (romacs-markdown--language name)) ((< beg end)))
      (cond ((not grown) (romacs-markdown--colour-code language beg end))
            ((< grown end) (romacs-markdown--colour-grown language beg end grown))))))

;;; Fontifying and structure

(defun romacs-markdown-fontify-region (beg end &optional from hide)
  "Face BEG..END of the current buffer as one Markdown document, in place.
Only `face' changes unless HIDE is non-nil, and no undo is recorded.
With FROM, a position or a marker, the text before FROM has not changed
since the last call on this region: the blocks from the one before FROM's
are refaced, the others are left as they are.  Code blocks are coloured
as their language.  With HIDE, labelled link syntax is marked with
`romacs-markdown-link' invisibility and `romacs-markdown-hide-markup'
hides inline marks in what FROM or a changed face leaves to hide or show;
HIDE a position or a marker stands for FROM in that alone.  Return the
position the faces were rewritten from: the start of a top-level block,
from which the region may be read again as a document of its own."
  (with-silent-modifications
    (pcase-let* ((from (if (markerp from) (marker-position from) from))
                 (`(,start ,changed . ,codes)
                  (romacs-markdown--fontify beg end romacs-markdown-faces from (and hide t))))
      (romacs-markdown--colour-codes codes)
      ;; What hides a character is its face and itself: those before are as
      ;; they were.  A language's colours are no marks.
      (when hide
        (let ((same (if (eq hide t) from hide)))
          (romacs-markdown-hide-markup (if same (max start (min same (or changed same))) start) end)))
      start)))

(defun romacs-markdown--hidden-faces ()
  "The faces of the elements whose marks `romacs-markdown-hide-markup'
hides: inline ones and headings."
  (delq nil (mapcar (lambda (kind) (alist-get kind romacs-markdown-faces))
                    '(emphasis strong strike code heading-1 heading-2 heading-3 heading-4 heading-5 heading-6))))

(defun romacs-markdown--hide-run (beg end hide hidden)
  "Make BEG..END hidden as a mark where HIDE wants it, shown elsewhere.
HIDDEN is its `invisible' now, nil or `romacs-markdown-markup', over all
of it; what is as it should be is not written."
  (save-excursion
    (goto-char beg)
    (let ((shown beg))
      (while (and hide (re-search-forward "[*_~`#=\t -]+" end t))
        (when (and hidden (< shown (match-beginning 0)))
          (remove-text-properties shown (match-beginning 0) '(invisible nil)))
        (unless hidden
          (put-text-property (match-beginning 0) (match-end 0) 'invisible 'romacs-markdown-markup))
        (setq shown (match-end 0)))
      (when (and hidden (< shown end))
        (remove-text-properties shown end '(invisible nil))))))

(defun romacs-markdown-clear-link-invisibility (beg end)
  "Remove `romacs-markdown-link' invisibility in BEG..END without
touching other `invisible' values."
  (with-silent-modifications
    (let ((at beg))
      (while (< at end)
        (let ((next (next-single-property-change at 'invisible nil end)))
          (when (eq (get-text-property at 'invisible) 'romacs-markdown-link)
            (remove-text-properties at next '(invisible nil)))
          (setq at next))))))

(defun romacs-markdown-hide-markup (beg end)
  "Make invisible, as `romacs-markdown-markup', the marks BEG..END is
written with around inline elements and before headings (`**', `_',
`~~', backticks, `#'), as `romacs-markdown-fontify-region' faced them:
the text reads as it renders.  Only those characters are hidden, never
a line break or another element's syntax nested in them (a quote's `>',
a link's brackets); marks of blocks (fences, quotes, tables) stay, as
structure.  Link brackets and destinations carry their own
`romacs-markdown-link' invisibility from `romacs-markdown-fontify-region'.
A mark hidden before that is a mark no more shows again; text another
property makes invisible is left alone.  A buffer hides them while its
`buffer-invisibility-spec' has `romacs-markdown-markup'."
  (let ((markup (alist-get 'markup romacs-markdown-faces))
        (hidden (romacs-markdown--hidden-faces)))
    (with-silent-modifications
      (let ((at beg))
        (while (< at end)
          (let* ((next (min (next-single-property-change at 'face nil end)
                            (next-single-property-change at 'invisible nil end)))
                 (faces (ensure-list (get-text-property at 'face)))
                 (invisible (get-text-property at 'invisible))
                 (hide (and markup (eq (car faces) markup) (seq-some (lambda (face) (memq face hidden)) (cdr faces)))))
            (when (if invisible (eq invisible 'romacs-markdown-markup) hide)
              (romacs-markdown--hide-run at next hide invisible))
            (setq at next)))))))

(defun romacs-markdown-plain-string (text)
  "TEXT, a line of Markdown, faced and without the marks
`romacs-markdown-hide-markup' hides (including link destinations when
`romacs-markdown-link-descriptive' is non-nil): as it reads rendered."
  (let ((descriptive romacs-markdown-link-descriptive))
    (with-temp-buffer
      (insert text)
      (romacs-markdown-fontify-region (point-min) (point-max) nil t)
      (unless descriptive
        (romacs-markdown-clear-link-invisibility (point-min) (point-max)))
      (let ((at (point-min))
            (drop (if descriptive
                      '(romacs-markdown-markup romacs-markdown-link)
                    '(romacs-markdown-markup)))
            (parts nil))
        (while (< at (point-max))
          (let ((next (next-single-property-change at 'invisible nil (point-max))))
            (unless (memq (get-text-property at 'invisible) drop)
              (push (buffer-substring at next) parts))
            (setq at next)))
        (apply #'concat (nreverse parts))))))

(defun romacs-markdown-blocks (beg end)
  "The blocks of BEG..END of the current buffer, one Markdown document.
Each is (KIND START END . PLIST), in document order, a nested block
after its container.  KIND is `heading', `code', `table', `item',
`quote', `rule' or `html'.  PLIST has `:depth', the block's nesting in
lists and quotes; a heading's `:level'; a code block's `:language' (a
string, or nil), `:body' (START . END) and `:lines' (list of
\(START . END) per line of code content); an item's `:ordered'."
  (romacs-markdown--blocks beg end))

;;; A code block as code

(defun romacs-markdown--fence-prefix (start)
  "What the lines of the code block whose opening fence starts at START
follow: the text before the fence on its line, a list item's marker as
the spaces it stands for (a quote's `> ' stays)."
  (replace-regexp-in-string
   "\\(?:[-*+]\\|[0-9]+[.)]\\)[ \t]"
   (lambda (marker) (make-string (length marker) ?\s))
   (buffer-substring-no-properties (save-excursion (goto-char start) (line-beginning-position)) start)))

(defun romacs-markdown--code-block (start stop plist)
  "The code block plist of `romacs-markdown-code-at' for the block of
`romacs-markdown-blocks' from START to STOP with PLIST."
  (let ((beg (save-excursion (goto-char start) (min (1+ (line-end-position)) (point-max)))))
    (list :language (plist-get plist :language) :start start :end stop
          :depth (plist-get plist :depth)
          :body (cons beg (max beg (cdr (plist-get plist :body))))
          :lines (plist-get plist :lines)
          :prefix (romacs-markdown--fence-prefix start))))

(defun romacs-markdown-code-at (pos &optional beg end)
  "The fenced code block of the current buffer that holds POS, its fences
included, or nil.  BEG..END is the document it is read in, by default
the top-level block holding POS.  The block is a plist: `:language', its
fence's language name or nil; `:start' and `:end', from its opening fence
to the end of its closing one, or of the text when it is not closed;
`:depth', its nesting depth in lists and quotes; `:body', the lines of
its code as written, (START . END), START at the line after the opening
fence, or the text's end when there is none; `:lines', each code line's
content range (START . END) as parsed; `:prefix', what each of those
lines follows (a quote's `> ', a list item's indentation)."
  (save-restriction
    (unless beg (widen))
    (pcase-let ((`(,beg . ,end) (if beg (cons beg end) (romacs-markdown--block-at pos))))
      (seq-some (pcase-lambda (`(,kind ,start ,stop . ,plist))
                  ;; Fenced: its code after its opening fence.
                  (and (eq kind 'code) (< start (car (plist-get plist :body))) (<= start pos) (<= pos stop)
                       (romacs-markdown--code-block start stop plist)))
                (romacs-markdown-blocks beg end)))))

(defun romacs-markdown-code-text (code)
  "CODE's code, a block `romacs-markdown-code-at' returned, as its
language reads it: without the prefix its lines are written after."
  (save-restriction
    (widen)
    (mapconcat (pcase-lambda (`(,beg . ,end)) (buffer-substring-no-properties beg end))
               (plist-get code :lines) "")))

(defconst romacs-markdown--fallback-modes
  '((bash . sh-mode) (cpp . c++-mode) (javascript . js-mode)
    (html . mhtml-mode) (toml . conf-toml-mode)
    (markdown . romacs-markdown-mode) (md . romacs-markdown-mode))
  "Major modes whose names do not match LANGUAGE-mode.")

(defun romacs-markdown--resolve-mode (mode)
  "Follow symbol aliases from MODE, loading an autoloaded target once."
  (let ((target mode) (seen nil))
    (while (and (symbolp target) (not (memq target seen)) (fboundp target)
                (symbolp (symbol-function target)))
      (push target seen)
      (setq target (symbol-function target)))
    (when (and (symbolp target) (fboundp target) (not (memq target minor-mode-list))
               (autoloadp (symbol-function target)))
      (ignore-errors (autoload-do-load (symbol-function target) target))
      (while (and (symbolp target) (not (memq target seen)) (fboundp target)
                  (symbolp (symbol-function target)))
        (push target seen)
        (setq target (symbol-function target))))
    target))

(defun romacs-markdown--major-mode-p (mode)
  "Whether MODE, resolved through aliases and autoloads, is a major mode."
  (when (and mode (fboundp mode))
    (let ((target (romacs-markdown--resolve-mode mode)))
      (and (symbolp target) (fboundp target)
           (not (memq target minor-mode-list))
           (or (get target 'derived-mode-parent)
               (memq target '(text-mode prog-mode special-mode)))
           t))))

(defun romacs-markdown-code-mode (name)
  "The major mode for code whose fence names language NAME: the
language's tree-sitter mode when its grammar is there, as the block is
coloured, else a fallback major mode resolved through `major-mode-remap',
aliases and autoloads, else `fundamental-mode'."
  (require 'romacs-treesit-code)
  (let* ((language (romacs-markdown--language name))
         (candidates (delq nil (list (alist-get language romacs-markdown--fallback-modes)
                                     (and language (intern-soft (format "%s-mode" language)))
                                     (and name (not (string-empty-p name))
                                          (intern-soft (format "%s-mode" (downcase name))))))))
    (or (and language (romacs-treesit-code-mode language))
        (seq-some (lambda (cand)
                    (let ((remapped (major-mode-remap cand)))
                      (when (and (not (eq remapped cand))
                                 (when-let* ((ts-lang (alist-get remapped romacs-treesit--mode-languages)))
                                   (not (treesit-language-available-p ts-lang))))
                        (setq remapped cand))
                      (and (romacs-markdown--major-mode-p remapped) remapped)))
                  candidates)
        'fundamental-mode)))

(defun romacs-markdown-string (text)
  "TEXT, a Markdown document, as a fontified copy."
  (with-temp-buffer
    (insert text)
    (romacs-markdown-fontify-region (point-min) (point-max))
    (buffer-string)))

(defun romacs-markdown-labels (beg end)
  "Return normalized link reference definition labels in BEG..END."
  (romacs-markdown--labels beg end))

(defun romacs-markdown-table-grid (source width &optional natural labels)
  "SOURCE, a pipe table, as a grid at most WIDTH columns wide, faced.
Columns share the width by what they hold and cells wrap at spaces; a
table too wide for its narrowest columns is drawn as panels of columns,
each with its header.  Labelled links render descriptively while
`romacs-markdown-link-descriptive' is non-nil; LABELS lists normalized
reference labels defined outside SOURCE.  With NATURAL, return
\(GRID . NATURAL-WIDTH).  Nil when SOURCE holds no table."
  (let ((grid (romacs-markdown--table-grid source width romacs-markdown-faces
                                           (not romacs-markdown-link-descriptive)
                                           labels)))
    (if natural grid (car grid))))

(provide 'romacs-markdown)
;;; romacs-markdown.el ends here
