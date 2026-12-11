;;; ispell.el --- spell checking commands  -*- lexical-binding:t -*-

;; Copyright (C) 1994-1995, 1997-2026 Free Software Foundation, Inc.

;; Author: Ken Stevens <k.stevens@ieee.org>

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

;; Romacs checks spelling in process, against hunspell dictionaries, on
;; its spell thread (the `romacs-spell-*' primitives): no spell checker
;; runs as a subprocess.  This file keeps the ispell commands and
;; options.  It finds the dictionaries `ispell-local-dictionary' and
;; `ispell-dictionary' name, checks a word, a region or a message with
;; them, and offers corrections in the minibuffer: a suggestion, the
;; word saved to the personal dictionary, or accepted for the session.
;; Checking as text shows is `flyspell-mode''s.
;;
;; A dictionary is a hunspell NAME.aff and NAME.dic, found through
;; `ispell-hunspell-dict-paths-alist', then the directories of the
;; DICPATH environment variable, then
;; `ispell-hunspell-dictionary-directories'.  A dictionary name may list
;; several, separated by commas ("en_US,el_GR"): a word is asked only of
;; those of its script.

;;; Code:

(eval-when-compile (require 'subr-x))

(defgroup ispell nil
  "Spell checking."
  :group 'applications)

;;; Dictionaries

(defcustom ispell-dictionary nil
  "Default dictionary to use if `ispell-local-dictionary' is nil.
Nil means the locale's language when a dictionary of it is found, else
\"en_US\".  Several dictionaries may be named, separated by commas."
  :type '(choice string (const :tag "default" nil)))

(defcustom ispell-local-dictionary nil
  "If non-nil, the dictionary to use in the current buffer.
It overrides `ispell-dictionary'; set it with `ispell-change-dictionary'
or as a file local variable."
  :type '(choice string (const :tag "default" nil)))
(make-variable-buffer-local 'ispell-local-dictionary)
;;;###autoload
(put 'ispell-local-dictionary 'safe-local-variable #'string-or-null-p)

(defvar-local ispell-local-dictionary-overridden nil
  "Non-nil means the user has explicitly set this buffer's dictionary.")

(defcustom ispell-personal-dictionary nil
  "File of your personal word list, or nil for ~/.hunspell_NAME.
NAME is the dictionary's; one word per line.  Saving a word appends it."
  :type '(choice file (const :tag "default" nil)))

(defcustom ispell-hunspell-dict-paths-alist nil
  "Alist of (DICTIONARY AFF-FILE): where a dictionary's affix file is.
Its word list is the file beside it with the extension \".dic\".  An
entry here takes precedence over the directories searched."
  :type '(alist :key-type string :value-type (list file)))

(defcustom ispell-hunspell-dictionary-directories
  '("~/.local/share/hunspell" "/usr/local/share/hunspell" "/usr/share/hunspell"
    "/usr/share/myspell" "/usr/share/myspell/dicts" "~/Library/Spelling"
    "/Library/Spelling")
  "Directories searched for hunspell dictionaries after those of DICPATH."
  :type '(repeat directory))

(defcustom ispell-change-dictionary-hook nil
  "Normal hook run after `ispell-change-dictionary'."
  :type 'hook)

(defcustom ispell-program-name "hunspell"
  "Unused: Romacs checks spelling in process, with no spell program."
  :type 'string)

(defvar ispell-current-dictionary nil
  "The dictionary last checked with.")

(defun ispell--directories ()
  "The directories searched for dictionaries, DICPATH's first."
  (append (and (getenv "DICPATH") (parse-colon-path (getenv "DICPATH")))
          ispell-hunspell-dictionary-directories))

(defun ispell--aff (name)
  "The affix file of the hunspell dictionary NAME, or nil if not found."
  (let ((aff (or (cadr (assoc name ispell-hunspell-dict-paths-alist))
                 (locate-file name (ispell--directories) '(".aff")))))
    (and aff (file-readable-p aff)
         (file-readable-p (concat (file-name-sans-extension aff) ".dic"))
         (expand-file-name aff))))

(defun ispell--locale-language ()
  "The language of the locale, as a dictionary name (\"el_GR\"), or nil."
  (let ((locale (or (getenv "LC_ALL") (getenv "LC_MESSAGES") (getenv "LANG"))))
    (and locale (string-match "\\`[a-z]+_[A-Z]+" locale) (match-string 0 locale))))

(defun ispell--dictionary ()
  "The name of the dictionary the current buffer is checked with."
  (or ispell-local-dictionary ispell-dictionary
      (when-let* ((language (ispell--locale-language)))
        (and (ispell--aff language) language))
      "en_US"))

(defun ispell--personal (name)
  "The personal word list of the dictionary NAME."
  (expand-file-name (or ispell-personal-dictionary (concat "~/.hunspell_" name))))

(defun ispell--languages (&optional dictionary)
  "The languages DICTIONARY (default the buffer's) names.
Each is (NAME AFF DIC PERSONAL), as `romacs-spell-set-languages' takes
it.  Signal a `user-error' when one is not found."
  (let* ((dictionary (or dictionary (ispell--dictionary)))
         (names (or (split-string dictionary "[, ]+" t)
                    (user-error "No dictionary named in \"%s\"" dictionary))))
    (prog1 (mapcar (lambda (name)
                     (let ((aff (or (ispell--aff name)
                                    (user-error "No hunspell dictionary named %s" name))))
                       (list name aff (concat (file-name-sans-extension aff) ".dic")
                             (ispell--personal name))))
                   names)
      (setq ispell-current-dictionary dictionary))))

(defun ispell-valid-dictionary-list ()
  "The names of the hunspell dictionaries found."
  (let (names)
    (dolist (entry ispell-hunspell-dict-paths-alist) (push (car entry) names))
    (dolist (directory (ispell--directories))
      (when (file-directory-p directory)
        (dolist (aff (directory-files directory nil "\\.aff\\'"))
          (let ((name (file-name-sans-extension aff)))
            (when (ispell--aff name) (push name names))))))
    (sort (delete-dups names) #'string<)))

;;;###autoload
(defun ispell-change-dictionary (dict &optional arg)
  "Check the current buffer with the dictionary DICT from now on.
With a prefix ARG, set the default dictionary, `ispell-dictionary',
instead of the buffer's.  \"default\" goes back to the default."
  (interactive
   ;; Not a required match: a comma list names several.
   (list (completing-read "Use new dictionary (RET for current, SPC to complete): "
                          (cons "default" (ispell-valid-dictionary-list)))
         current-prefix-arg))
  (if (equal dict "")
      (message "Using %s dictionary" (ispell--dictionary))
    (let ((dict (unless (equal dict "default") dict)))
      (when dict (ispell--languages dict))
      (if arg
          (setq ispell-dictionary dict)
        (setq ispell-local-dictionary dict
              ispell-local-dictionary-overridden t))
      (run-hooks 'ispell-change-dictionary-hook)
      (message "%s dictionary set to %s" (if arg "Default" "Local") (or dict "default")))))

(defun ispell-kill-ispell (&optional _no-error _clear)
  "Do nothing: Romacs runs no spell checker process."
  (interactive)
  nil)

(defun ispell-pdict-save (&optional _no-query _force-save)
  "Do nothing: a word saved is written to the personal dictionary at once."
  (interactive)
  nil)

;;; Correcting

(defcustom ispell-highlight-face 'isearch
  "Face of the word being corrected."
  :type 'face)

(defcustom ispell-following-word nil
  "Non-nil means `ispell-word' checks the word around or after point.
Otherwise `ispell-word' checks the preceding word."
  :type 'boolean)

(defcustom ispell-quietly nil
  "Non-nil means suppress messages in `ispell-word'."
  :type 'boolean)

(defcustom ispell-update-post-hook nil
  "Hook run after a correction replaces a word."
  :type 'hook)

(defun ispell-get-word (following &optional extra-otherchars)
  "Return (WORD START END) for the word at or before point.
If FOLLOWING is non-nil, the word at or after point.  A word is letters
with apostrophes inside; EXTRA-OTHERCHARS, a regexp of single
characters such as \"\\\\*\", may be in it too."
  (let ((chars (concat "[:alpha:]'’" (and extra-otherchars
                                          (replace-regexp-in-string "\\\\" "" extra-otherchars)))))
    (save-excursion
      (unless (looking-at-p "[[:alpha:]]")
        (unless (if following
                    (re-search-forward "[[:alpha:]]" nil t)
                  (re-search-backward "[[:alpha:]]" nil t))
          (user-error "No word found to check!"))
        (when following (backward-char)))
      (skip-chars-backward chars)
      (skip-chars-forward "'’")
      (let ((start (point)))
        (skip-chars-forward chars)
        (skip-chars-backward "'’")
        (list (buffer-substring-no-properties start (point)) start (point))))))

(defun ispell--table (suggestions actions)
  "A completion table of SUGGESTIONS, then ACTIONS under a title of their
own, kept in their order."
  (let ((candidates (append suggestions actions))
        (group (lambda (candidate transform)
                 (cond (transform candidate)
                       ((member candidate actions) "dictionary")))))
    (lambda (string predicate action)
      (if (eq action 'metadata)
          `(metadata (category . ispell)
                     (group-function . ,group)
                     (display-sort-function . identity)
                     (cycle-sort-function . identity))
        (complete-with-action action candidates string predicate)))))

(defun ispell--replace (start end replacement)
  "Replace START..END with REPLACEMENT; point after it stays after it."
  (let ((after (>= (point) end)))
    (save-excursion
      (goto-char start)
      (delete-region start end)
      (insert replacement))
    (when after (goto-char (max (point) (+ start (length replacement)))))
    (run-hooks 'ispell-update-post-hook)))

(defun ispell--save (word languages)
  "Save WORD to the personal dictionary of LANGUAGES of its script.
That is the first of LANGUAGES that checks words of WORD's script.
WORD is accepted at once, in every buffer."
  (let ((language (or (seq-find (lambda (l) (romacs-spell-misspelled word (list l)))
                                languages)
                      (car languages))))
    (with-temp-buffer
      (insert word "\n")
      (write-region nil nil (nth 3 language) t 'silent))
    (romacs-spell-accept word)
    (message "Saved “%s” to %s" word (abbreviate-file-name (nth 3 language)))))

(defun ispell--correct (word start end suggestions languages)
  "Ask what to do with WORD, misspelled at START..END, and do it.
SUGGESTIONS are the replacements offered first; the others are saving
WORD to the personal dictionary of LANGUAGES and accepting it for the
session.  Return the replacement, or nil if WORD stays."
  (let* ((save (format "Save “%s” to the personal dictionary" word))
         (accept (format "Accept “%s” for this session" word))
         (overlay (make-overlay start end)))
    (overlay-put overlay 'face ispell-highlight-face)
    (unwind-protect
        (let ((choice (completing-read
                       (format "Correct “%s”: " word)
                       (ispell--table suggestions (list save accept))
                       nil nil nil nil (car suggestions))))
          (cond ((equal choice save) (ispell--save word languages) nil)
                ((equal choice accept) (romacs-spell-accept word) nil)
                ((member choice (list "" word)) nil)
                (t (ispell--replace start end choice) choice)))
      (delete-overlay overlay))))

;;;###autoload
(defun ispell-word (&optional following quietly _continue region)
  "Check the spelling of the word at or before point, offering corrections.
With FOLLOWING, or `ispell-following-word', the word at or after point.
QUIETLY, or `ispell-quietly', says nothing of a word spelled right.
Called interactively with an active region, check the region instead
\(REGION)."
  (interactive (list ispell-following-word ispell-quietly current-prefix-arg t))
  (if (and region (use-region-p))
      (ispell-region (region-beginning) (region-end))
    (pcase-let* ((`(,word ,start ,end) (ispell-get-word following))
                 (languages (ispell--languages))
                 (found (romacs-spell-suggest word languages)))
      (if (eq found t)
          (progn (unless quietly (message "%s is correct" word)) t)
        (ispell--correct word start end found languages)))))

(defun ispell--check-region (start end &optional skip)
  "Correct the misspelled words of START..END one by one.
SKIP, when given, is a predicate on a word's start: the words it is
true of are left alone.  Return how many were misspelled."
  (let* ((languages (ispell--languages))
         (found (romacs-spell-misspelled (buffer-substring-no-properties start end) languages))
         (marks (mapcar (lambda (r) (cons (copy-marker (+ start (car r)))
                                          (copy-marker (+ start (cdr r)) t)))
                        found))
         (count 0))
    (unwind-protect
        (save-excursion
          (pcase-dolist (`(,s . ,e) marks)
            (unless (or (>= s e) (and skip (funcall skip (marker-position s))))
              (let* ((word (buffer-substring-no-properties s e))
                     (suggestions (romacs-spell-suggest word languages)))
                ;; A word saved or accepted earlier in the run is right now.
                (unless (eq suggestions t)
                  (setq count (1+ count))
                  (goto-char s)
                  (ispell--correct word s e suggestions languages))))))
      (pcase-dolist (`(,s . ,e) marks) (set-marker s nil) (set-marker e nil)))
    (message "Spell-checking done: %s"
             (if (zerop count) "no misspelled words" (format "%d misspelled" count)))
    count))

;;;###autoload
(defun ispell-region (reg-start reg-end &optional _recheckp _shift)
  "Check the spelling of the region REG-START..REG-END, word by word."
  (interactive "r")
  (ispell--check-region reg-start reg-end))

;;;###autoload
(defun ispell-buffer ()
  "Check the spelling of the buffer, word by word."
  (interactive)
  (ispell--check-region (point-min) (point-max)))

;;;###autoload
(defun ispell ()
  "Check the spelling of the region when it is active, else of the buffer."
  (interactive)
  (if (use-region-p)
      (ispell-region (region-beginning) (region-end))
    (ispell-buffer)))

;;;###autoload
(defun ispell-comments-and-strings (&optional start end)
  "Check the spelling of the comments and strings of the buffer.
With START and END, or an active region, of that part of it."
  (interactive (and (use-region-p) (list (region-beginning) (region-end))))
  (ispell--check-region (or start (point-min)) (or end (point-max))
                        (lambda (pos) (not (nth 8 (save-excursion (syntax-ppss pos)))))))

;;;###autoload
(defun ispell-comment-or-string-at-point ()
  "Check the spelling of the comment or string at point."
  (interactive)
  (let* ((state (syntax-ppss))
         (start (or (nth 8 state) (user-error "Not inside a string or comment"))))
    (ispell-region start (save-excursion
                           (goto-char start)
                           (if (nth 3 state) (forward-sexp) (forward-comment 1))
                           (point)))))

(defcustom ispell-message-dictionary-alist nil
  "Alist of (REGEXP . DICTIONARY) `ispell-message' picks a dictionary by.
If REGEXP is found in the message headers, the message is checked with
DICTIONARY."
  :type '(repeat (cons regexp string)))

(defvar mail-header-separator)
(defvar message-signature-separator)
(defvar mail-yank-prefix)

;;;###autoload
(defun ispell-message ()
  "Check the spelling of the mail message being composed.
The headers, the signature and cited lines are left alone."
  (interactive)
  (save-excursion
    (goto-char (point-min))
    (let* ((start (if (and (boundp 'mail-header-separator)
                           (re-search-forward (concat "^" (regexp-quote mail-header-separator) "$")
                                              nil t))
                      (min (1+ (point)) (point-max))
                    (if (re-search-forward "^$" nil t) (point) (point-min))))
           (headers (buffer-substring-no-properties (point-min) start))
           (end (progn (goto-char (point-max))
                       (if (re-search-backward (if (boundp 'message-signature-separator)
                                                   message-signature-separator
                                                 "^-- $")
                                               start t)
                           (point)
                         (point-max))))
           (cited (concat "[ \t]*\\(?:>\\|" (regexp-quote (or (bound-and-true-p mail-yank-prefix) ">"))
                          "\\)"))
           (ispell-local-dictionary
            (or (cdr (seq-find (lambda (entry) (string-match-p (car entry) headers))
                               ispell-message-dictionary-alist))
                ispell-local-dictionary)))
      (ispell--check-region start end
                            (lambda (pos)
                              (save-excursion
                                (goto-char pos)
                                (forward-line 0)
                                (looking-at-p cited)))))))

;;; Word completion from a word list

(defcustom ispell-alternate-dictionary
  (seq-find #'file-readable-p
            '("/usr/dict/web2" "/usr/share/dict/web2" "/usr/dict/words"
              "/usr/lib/dict/words" "/usr/share/dict/words" "/usr/share/lib/dict/words"
              "/sys/dict"))
  "Plain word-list file for word completion, one word per line."
  :initialize #'custom-initialize-delay
  :type '(choice file (const :tag "None" nil)))

(defcustom ispell-complete-word-dict nil
  "Plain word-list file for word completion, over `ispell-alternate-dictionary'."
  :type '(choice file (const :tag "None" nil)))

(defcustom ispell-grep-command "grep"
  "The grep command word completion searches the word list with."
  :type 'string)

(defcustom ispell-grep-options "-Ei"
  "Options of `ispell-grep-command'."
  :type 'string)

(defcustom ispell-look-command (executable-find "look")
  "Absolute file name of the look command, which finds words by prefix."
  :initialize #'custom-initialize-delay
  :type '(choice (const :tag "None" nil) file))

(defcustom ispell-look-options "-df"
  "Options of `ispell-look-command'."
  :type 'string)

;;;###autoload
(defun ispell-lookup-words (word &optional lookup-dict)
  "The words of the word list LOOKUP-DICT that start with WORD.
A `*' in WORD is a wild card.  LOOKUP-DICT defaults to
`ispell-complete-word-dict', then `ispell-alternate-dictionary'."
  (let ((lookup-dict (or lookup-dict ispell-complete-word-dict ispell-alternate-dictionary)))
    (unless (and lookup-dict (file-readable-p lookup-dict))
      (error "ispell-lookup-words: No readable word list; set `ispell-alternate-dictionary'"))
    (let* ((wild (string-search "*" word))
           (look (and ispell-look-command (file-exists-p ispell-look-command) (not wild)))
           (pattern (if look word
                      (concat "^" (replace-regexp-in-string "\\*" ".*" word t t)
                              (unless wild ".*") "$")))
           (options (if look ispell-look-options ispell-grep-options))
           (default-directory (expand-file-name "~/")))
      (with-temp-buffer
        (let ((status (apply #'call-process (if look ispell-look-command ispell-grep-command)
                             nil t nil
                             (append (if (string-empty-p options) (unless look '("-e")) (list options))
                                     (list pattern lookup-dict)))))
          (when (stringp status)
            (error "Word lookup exited with signal %s" status)))
        (split-string (buffer-string) "\n" t)))))

;;;###autoload
(defun ispell-completion-at-point ()
  "Word completion function for use in `completion-at-point-functions'."
  (pcase (bounds-of-thing-at-point 'word)
    (`(,beg . ,end)
     (when (and (< beg (point)) (<= (point) end))
       (let* ((word (buffer-substring-no-properties beg end))
              (len (length word))
              (inhibit-message t)
              (all (cons word (ignore-errors (ispell-lookup-words word))))
              (cur all))
         (while cur
           (unless (string-prefix-p word (car cur))
             (setcar cur (concat word (substring (car cur) len))))
           (while (when-let* ((next (cadr cur)))
                    (not (string-prefix-p word next t)))
             (setcdr cur (cddr cur)))
           (setq cur (cdr cur)))
         (list beg end (cdr all) :exclusive 'no))))))

;;;###autoload
(defun ispell-complete-word (&optional interior-frag)
  "Complete the word before or at point from the word list.
With INTERIOR-FRAG, the word may be a fragment inside a longer one.
The word list is `ispell-complete-word-dict' or
`ispell-alternate-dictionary'."
  (interactive "P")
  (pcase-let* ((`(,word ,start ,end) (ispell-get-word nil "\\*"))
               (found (ispell-lookup-words (concat (and interior-frag "*") word
                                                   (and interior-frag "*")))))
    (cond ((null found) (message "No match for \"%s\"" word))
          ;; Keep the word's case.
          ((string-equal (upcase word) word)
           (completion-in-region start end (mapcar #'upcase found)))
          ((and (not (string-empty-p word)) (eq (upcase (aref word 0)) (aref word 0)))
           (completion-in-region start end (mapcar #'capitalize found)))
          (t (completion-in-region start end found)))))

;;;###autoload
(defun ispell-complete-word-interior-frag ()
  "Complete the word fragment at point from the word list."
  (interactive)
  (ispell-complete-word t))

;;; Menu

;;;###autoload
(defconst ispell-menu-map
  (let ((map (make-sparse-keymap "Spell")))
    (define-key map [ispell-change-dictionary]
      '(menu-item "Change Dictionary..." ispell-change-dictionary
                  :help "Check with another dictionary"))
    (define-key map [ispell-customize]
      `(menu-item "Customize..." ,(lambda () (interactive) (customize-group 'ispell))
                  :help "Customize spell checking options"))
    (define-key map [flyspell-mode]
      '(menu-item "Automatic spell checking (Flyspell)" flyspell-mode
                  :help "Check spelling while you edit the text"
                  :button (:toggle . (bound-and-true-p flyspell-mode))))
    (define-key map [ispell-complete-word]
      '(menu-item "Complete Word" ispell-complete-word
                  :help "Complete word at cursor using the word list"))
    (define-key map [ispell-complete-word-interior-frag]
      '(menu-item "Complete Word Fragment" ispell-complete-word-interior-frag
                  :help "Complete word fragment at cursor"))
    (define-key map [ispell-word]
      '(menu-item "Spell-Check Word" ispell-word :help "Spell-check word at cursor"))
    (define-key map [ispell-comments-and-strings]
      '(menu-item "Spell-Check Comments" ispell-comments-and-strings
                  :help "Spell-check only comments and strings"))
    (define-key map [ispell-region]
      '(menu-item "Spell-Check Region" ispell-region :enable mark-active
                  :help "Spell-check text in marked region"))
    (define-key map [ispell-message]
      '(menu-item "Spell-Check Message" ispell-message
                  :visible (derived-mode-p 'mail-mode 'message-mode)
                  :help "Skip headers and included message text"))
    (define-key map [ispell-buffer]
      '(menu-item "Spell-Check Buffer" ispell-buffer
                  :help "Check spelling of selected buffer"))
    map)
  "Key map for the spell menu.")
;;;###autoload
(fset 'ispell-menu-map (symbol-value 'ispell-menu-map))

(keymap-set esc-map "$" #'ispell-word)

(provide 'ispell)

;;; ispell.el ends here
