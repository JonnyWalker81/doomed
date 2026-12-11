;;; romacs-browser-url.el --- What to open: URLs, searches, history  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; The browser's URL prompt and what feeds it.  Text typed at the prompt
;; becomes a URL (`romacs-browser-url-from-input'): a URL or a host is
;; opened, `KEYWORD TERMS' searches an engine of
;; `romacs-browser-search-engines', and anything else searches the default
;; engine.
;;
;; History is one append-only file of `URL TAB TITLE' lines, a line per
;; finished load, shared by every session.  It is read on the first
;; prompt, deduplicated by URL (the newest visit wins) and capped at
;; `romacs-browser-history-max', each entry made a prompt candidate once.
;; A visit after that puts its candidate in front in constant time: a
;; hash table finds the URL's older one, which becomes a nil the prompt
;; skips.  Once a session has seen twice the cap in lines, it compacts:
;; it reads the file afresh, so other sessions' visits survive, writes
;; the kept entries to a temporary file and renames that over it, and
;; makes its candidates again from what it kept.

;;; Code:

(require 'url-util)
(require 'bookmark)

(defcustom romacs-browser-search-engines
  '(("w" . "https://en.wikipedia.org/wiki/Special:Search?search=%s")
    ("ddg" . "https://duckduckgo.com/?q=%s")
    ("gh" . "https://github.com/search?q=%s"))
  "Search engines by keyword: each (KEYWORD . FORMAT).
Typing `KEYWORD TERMS' at the URL prompt opens FORMAT with %s replaced
by TERMS, URL-encoded."
  :type '(alist :key-type (string :tag "Keyword") :value-type (string :tag "URL format"))
  :group 'romacs-browser)

(defcustom romacs-browser-default-search-engine "ddg"
  "Keyword of the engine in `romacs-browser-search-engines' that searches
text at the URL prompt that is neither a URL nor a host."
  :type 'string
  :group 'romacs-browser)

(defcustom romacs-browser-history-file (locate-user-emacs-file "browser-history")
  "File of the browser's history: one `URL TAB TITLE' line per visit."
  :type 'file
  :group 'romacs-browser)

(defcustom romacs-browser-history-max 10000
  "How many distinct URLs the browser's history keeps, newest first.
A session's history may hold as many again, visited since it was read,
until it compacts."
  :type 'natnum
  :group 'romacs-browser)

(defvar romacs-browser--history nil
  "The history's prompt candidates (`romacs-browser--candidate'), newest
first; nil in place of one whose URL was visited again since.")

(defvar romacs-browser--history-cells (make-hash-table :test #'equal)
  "Each URL in `romacs-browser--history', to its cell there.")

(defvar romacs-browser--history-loaded nil
  "Whether `romacs-browser--history' holds the history file's entries.")

(defvar romacs-browser--history-lines 0
  "The lines in the history file, as this session last read and appended.")

;;;; URLs

(defconst romacs-browser--scheme-regexp
  "\\`\\(?:[a-zA-Z][a-zA-Z0-9+.-]*://\\|\\(?:about\\|data\\|file\\|mailto\\|javascript\\|view-source\\|chrome\\):\\)"
  "A URL with a scheme.")

(defconst romacs-browser--host-regexp
  (concat "\\`\\(?:localhost\\|[0-9]+\\(?:\\.[0-9]+\\)\\{3\\}\\|\\[[0-9a-fA-F:]+\\]"
          "\\|\\(?:[[:alnum:]-]+\\.\\)+[[:alpha:]][[:alnum:]-]+\\)"
          "\\(?::[0-9]+\\)?\\(?:[/?#].*\\)?\\'")
  "A host, its port and path, without a scheme.")

(defun romacs-browser--local-host-p (text)
  "Whether TEXT names localhost or an IP address, served over plain HTTP."
  (string-match-p "\\`\\(?:localhost\\|[0-9.]+\\|\\[[0-9a-fA-F:]+\\]\\)\\(?:[:/?#]\\|\\'\\)" text))

(defun romacs-browser-search-url (keyword terms)
  "The URL that searches TERMS with the engine KEYWORD names, or nil
when `romacs-browser-search-engines' has no such engine."
  (let ((format (cdr (assoc keyword romacs-browser-search-engines))))
    (and format (format format (url-hexify-string terms)))))

(defun romacs-browser-url-from-input (input)
  "The URL to open for INPUT, text typed at the URL prompt.
Only text with no space in it is a URL or a host, but a data: URL.  A
URL with a scheme is itself.  A host (with a port or path) gets
https://, or http:// when it is localhost or an IP address.  `KEYWORD
TERMS' searches TERMS with the engine of `romacs-browser-search-engines'
KEYWORD names; any other text searches the default engine.  Signals a
`user-error' for blank INPUT."
  (let* ((text (string-trim input))
         (one-word (not (string-match-p "[[:space:]]" text))))
    (cond ((string-empty-p text) (user-error "No URL"))
          ((and (or one-word (string-prefix-p "data:" text t)) (string-match-p romacs-browser--scheme-regexp text)) text)
          ((and one-word (string-match-p romacs-browser--host-regexp text))
           (concat (if (romacs-browser--local-host-p text) "http://" "https://") text))
          ((and (string-match "\\`\\(\\S-+\\)\\s-+\\(.+\\)\\'" text)
                (romacs-browser-search-url (match-string 1 text) (match-string 2 text))))
          ((romacs-browser-search-url romacs-browser-default-search-engine text))
          (t (user-error "No search engine `%s' in `romacs-browser-search-engines'"
                         romacs-browser-default-search-engine)))))

;;;; History

(defun romacs-browser--sanitize-title (title)
  "TITLE as one history field: tabs, newlines and returns made spaces."
  (replace-regexp-in-string "[\t\n\r]" " " (or title "")))

(defun romacs-browser--sanitize-url (url)
  "URL as one history field: tabs, newlines and returns percent-encoded."
  (replace-regexp-in-string "[\t\n\r]" (lambda (c) (format "%%%02X" (aref c 0))) url t t))

(defun romacs-browser--history-line-entry (line)
  "The (URL . TITLE) of a history file LINE, or nil for a blank line."
  (unless (string-empty-p line)
    (let ((tab (string-search "\t" line)))
      (if tab (cons (substring line 0 tab) (substring line (1+ tab))) (cons line "")))))

(defun romacs-browser--history-dedupe (entries max)
  "ENTRIES, newest first, each URL kept once (its newest), at most MAX."
  (let ((seen (make-hash-table :test #'equal)) (kept nil) (count 0))
    (while (and entries (< count max))
      (let ((entry (pop entries)))
        (unless (gethash (car entry) seen)
          (puthash (car entry) t seen)
          (push entry kept)
          (setq count (1+ count)))))
    (nreverse kept)))

(defun romacs-browser--history-read (file)
  "FILE's history entries, newest first, and its line count: (ENTRIES . LINES).
A missing FILE has none."
  (if (not (file-readable-p file)) (cons nil 0)
    (with-temp-buffer
      (let ((coding-system-for-read 'utf-8-unix)) (insert-file-contents file))
      (let ((lines (split-string (buffer-string) "\n" t)))
        (cons (nreverse (delq nil (mapcar #'romacs-browser--history-line-entry lines)))
              (length lines))))))

(defun romacs-browser--history-format (entries)
  "ENTRIES, newest first, as the history file's text, oldest first."
  (mapconcat (lambda (entry) (concat (car entry) "\t" (cdr entry) "\n")) (reverse entries) ""))

(defun romacs-browser--history-size (file)
  "FILE's size in bytes, or nil when it does not exist."
  (file-attribute-size (file-attributes file)))

(defun romacs-browser--history-rewrite (file max)
  "Rewrite FILE as its entries deduplicated and capped at MAX, from a fresh
read: a temporary file beside it, renamed over it.  When FILE grew while
this ran (another session's visit), the temporary file is dropped and
it reads again, three times at most.  (ENTRIES . COUNT), the kept
entries newest first and their count, or nil when FILE kept growing."
  (let ((tries 3) (kept nil) (done nil)
        (coding-system-for-write 'utf-8-unix))
    (make-directory (file-name-directory (expand-file-name file)) t)
    (while (and (not done) (> tries 0))
      (let* ((size (romacs-browser--history-size file))
             (entries (romacs-browser--history-dedupe (car (romacs-browser--history-read file)) max))
             (temp (make-temp-file (expand-file-name ".browser-history-" (file-name-directory (expand-file-name file))))))
        (unwind-protect
            (progn
              (write-region (romacs-browser--history-format entries) nil temp nil 'silent)
              (when (equal size (romacs-browser--history-size file))
                (rename-file temp file t)
                (setq kept entries done t)))
          (when (file-exists-p temp)
            (ignore-errors (delete-file temp)))))
      (setq tries (1- tries)))
    (and done (cons kept (length kept)))))

(defun romacs-browser--history-set (entries lines)
  "Make ENTRIES, ((URL . TITLE) ...) newest first and each URL once, the
history's candidates, read from a file of LINES lines."
  (clrhash romacs-browser--history-cells)
  (setq romacs-browser--history (mapcar (lambda (entry) (romacs-browser--candidate entry "History")) entries)
        romacs-browser--history-lines lines
        romacs-browser--history-loaded t)
  (let ((cell romacs-browser--history))
    (while cell
      (puthash (get-text-property 0 'romacs-browser-url (car cell)) cell romacs-browser--history-cells)
      (setq cell (cdr cell)))))

(defun romacs-browser--history-compact ()
  "Once the history file has more than twice `romacs-browser-history-max'
lines, rewrite it from a fresh read (`romacs-browser--history-rewrite')
and make the candidates again from what it kept."
  (when (> romacs-browser--history-lines (* 2 romacs-browser-history-max))
    (when-let* ((kept (romacs-browser--history-rewrite romacs-browser-history-file romacs-browser-history-max)))
      (romacs-browser--history-set (car kept) (cdr kept)))))

(defun romacs-browser--history-candidates ()
  "The history's prompt candidates, newest first, nil in place of a stale
one: read from `romacs-browser-history-file' the first time, deduplicated
by URL and capped at `romacs-browser-history-max', compacting the file
when it has grown past twice the cap."
  (unless romacs-browser--history-loaded
    (let ((read (romacs-browser--history-read romacs-browser-history-file)))
      (romacs-browser--history-set (romacs-browser--history-dedupe (car read) romacs-browser-history-max) (cdr read))
      (romacs-browser--history-compact)))
  romacs-browser--history)

(defun romacs-browser-history ()
  "The browser's history, ((URL . TITLE) ...) newest first, each URL once
\(`romacs-browser--history-candidates')."
  (let ((entries nil))
    (dolist (candidate (romacs-browser--history-candidates))
      (when candidate
        (push (cons (get-text-property 0 'romacs-browser-url candidate)
                    (get-text-property 0 'romacs-browser-title candidate))
              entries)))
    (nreverse entries)))

(defun romacs-browser--history-recordable-p (url)
  "Whether a visit to URL belongs in the history: not about:, data:,
chrome: or devtools:."
  (and (stringp url) (not (string-empty-p url))
       (not (string-match-p "\\`\\(?:about\\|data\\|chrome\\|devtools\\):" url))))

(defun romacs-browser-history-add (url title)
  "Append a visit to URL titled TITLE to the history file, as one line.
A read history puts URL at its front; one not yet read stays unread."
  (when (romacs-browser--history-recordable-p url)
    (let ((entry (cons (romacs-browser--sanitize-url url) (romacs-browser--sanitize-title title))))
      (make-directory (file-name-directory (expand-file-name romacs-browser-history-file)) t)
      (let ((coding-system-for-write 'utf-8-unix))
        (write-region (concat (car entry) "\t" (cdr entry) "\n") nil romacs-browser-history-file 'append 'silent))
      (when romacs-browser--history-loaded
        (romacs-browser--history-push entry)
        (romacs-browser--history-compact)))))

(defun romacs-browser--history-push (entry)
  "Put ENTRY, (URL . TITLE), at the front of the read history as a new
candidate, the URL's older one made nil, and count its line."
  (let ((older (gethash (car entry) romacs-browser--history-cells)))
    (when older (setcar older nil))
    (push (romacs-browser--candidate entry "History") romacs-browser--history)
    (puthash (car entry) romacs-browser--history romacs-browser--history-cells)
    (setq romacs-browser--history-lines (1+ romacs-browser--history-lines))))

;;;; The prompt

(defun romacs-browser--bookmarks ()
  "The browser's bookmarks: ((URL . NAME) ...), in `bookmark-alist' order."
  (bookmark-maybe-load-default-file)
  (delq nil (mapcar (lambda (bookmark)
                      (let ((url (bookmark-prop-get bookmark 'location)))
                        (and url (eq (bookmark-prop-get bookmark 'handler) 'romacs-browser-bookmark-jump)
                             (cons url (car bookmark)))))
                    bookmark-alist)))

(defun romacs-browser--candidate (entry group)
  "ENTRY, (URL . TITLE), as a prompt candidate in GROUP: `URL  TITLE',
the title in a face, the URL, title and GROUP as properties."
  (let ((text (if (string-empty-p (cdr entry)) (car entry)
                (concat (car entry) "  " (propertize (cdr entry) 'face 'completions-annotations)))))
    (propertize text 'romacs-browser-url (car entry) 'romacs-browser-title (cdr entry)
                'romacs-browser-group group)))

(defun romacs-browser--candidates ()
  "The URL prompt's candidates: bookmarks, then history newest first,
whose list this shares (`romacs-browser--history-candidates'), so it has
nils in place of stale ones."
  (append (mapcar (lambda (entry) (romacs-browser--candidate entry "Bookmarks")) (romacs-browser--bookmarks))
          (romacs-browser--history-candidates)))

(defun romacs-browser--completion-table (candidates)
  "A completion table over CANDIDATES, kept in order, grouped by their
`romacs-browser-group' property, and skipping a nil."
  (lambda (string predicate action)
    (if (eq action 'metadata)
        `(metadata (display-sort-function . identity) (cycle-sort-function . identity)
                   (category . url)
                   (group-function . ,(lambda (candidate transform)
                                        (if transform candidate
                                          (get-text-property 0 'romacs-browser-group candidate)))))
      (complete-with-action action candidates string
                            (lambda (candidate) (and candidate (or (null predicate) (funcall predicate candidate))))))))

(defun romacs-browser--candidate-url (text)
  "The URL of TEXT when it is a candidate's text, `URL  TITLE' (as the
prompt's history recalls one whose title has changed since), else nil."
  (let ((field (car (split-string text "  "))))
    (and (not (equal field text))
         (not (string-match-p "[[:space:]]" field))
         (string-match-p romacs-browser--scheme-regexp field)
         field)))

(defvar romacs-browser-url-history nil
  "Text typed at the browser's URL prompt, for `completing-read'.")

(defvar romacs-complete-preselect)

(defun romacs-browser-read-url (prompt &optional initial)
  "Read what to open with PROMPT, completing over bookmarks and history,
and return its URL (`romacs-browser-url-from-input').  INITIAL is the
starting text.  The prompt itself starts selected, so RET opens or
searches the typed text unless a bookmark or history entry is chosen."
  (let* ((candidates (romacs-browser--candidates))
         (text (let ((romacs-complete-preselect 'prompt))
                 (completing-read prompt (romacs-browser--completion-table candidates) nil nil initial
                                  'romacs-browser-url-history)))
         (chosen (car (member text candidates))))
    (or (and chosen (get-text-property 0 'romacs-browser-url chosen))
        (romacs-browser--candidate-url text)
        (romacs-browser-url-from-input text))))

(provide 'romacs-browser-url)
;;; romacs-browser-url.el ends here
