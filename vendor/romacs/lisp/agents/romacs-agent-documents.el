;;; romacs-agent-documents.el --- Documents for agents  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; MCP tools over documents.el: an agent shows the user a page, reads what
;; the user sees, and points at it.  A tool with no file acts on the
;; document the user is looking at.  `page' is a page's number in the file,
;; `label' what the file calls it; every answer gives both.  Questions go
;; to the document engine (`romacs-document-query'), which answers on its
;; own threads in milliseconds.  What a document's buffer shows is
;; `documents-context'.  How a chat draws the tools' calls is
;; romacs-agent-documents-rows.el's.

;;; Code:

(require 'cl-lib)
(require 'romacs-mcp)

(declare-function documents-viewable-p "documents" (file))
(declare-function documents-goto-page "documents" (page &optional y center))
(declare-function documents-mark "documents" (hits))
(declare-function documents-cancel "documents" ())
(declare-function documents-keep-note "documents" (page &rest note))
(declare-function documents-label-page "documents" (label labels))
(declare-function documents-label "documents" (page))
(declare-function documents-labels "documents" ())
(declare-function documents-outline "documents" ())
(declare-function documents-query "documents" (query))
(declare-function documents-parse-pages "documents" (text pages))
(declare-function documents-context "documents" ())
(declare-function documents-shown "documents" ())
(declare-function documents-kept-notes "documents" ())
(declare-function romacs-agent-register-context-provider "romacs-agent-context" (name fn))

(defcustom documents-ocr-language "eng"
  "The languages tesseract reads a page in, as its -l takes them."
  :type 'string :group 'documents)

(defconst romacs-agent-documents--search-time 20 "Seconds a search reads before it answers what it has.")
(defconst romacs-agent-documents--search-step 64 "Pages a search reads at a time.")

;;;; Arguments and buffers

(defun romacs-agent-documents--arg (arguments name)
  "ARGUMENTS' NAME, JSON null as nil."
  (let ((value (gethash name arguments)))
    (unless (eq value :null) value)))

(defun romacs-agent-documents--seen ()
  "The documents' buffers windows show, the selected window's first."
  (delete-dups
   (cl-loop for window in (cons (frame-selected-window)
                                (cl-mapcan (lambda (frame) (window-list frame 'no-minibuffer))
                                           (cons (selected-frame) (visible-frame-list))))
            for buffer = (window-buffer window)
            when (eq (buffer-local-value 'major-mode buffer) 'documents-mode)
            collect buffer)))

(defun romacs-agent-documents--visit (file)
  "The buffer that views the document FILE."
  (unless (documents-viewable-p file) (user-error "Not a document Romacs views: %s" file))
  (with-current-buffer (find-file-noselect file t)
    (unless (derived-mode-p 'documents-mode) (user-error "%s is open otherwise, in %s" file (buffer-name)))
    (current-buffer)))

(defun romacs-agent-documents--buffer (arguments)
  "The buffer of the document ARGUMENTS name, or the one the user looks at."
  (require 'documents)
  (if-let* ((file (romacs-agent-documents--arg arguments "file")))
      (romacs-agent-documents--visit (expand-file-name file))
    (or (car (romacs-agent-documents--seen))
        (user-error "The user is looking at no document; give a file"))))

(defun romacs-agent-documents--context (buffer)
  "What BUFFER's document shows (`documents-context')."
  (with-current-buffer buffer (documents-context)))

(defun romacs-agent-documents--live-context ()
  "The document the user looks at, for `romacs_context', or nil.
Only what its buffer holds (`documents-shown'): nothing is opened or
read, and nil without loading documents.el when no document was opened."
  (when-let* (((featurep 'documents))
              (buffer (car (romacs-agent-documents--seen))))
    (with-current-buffer buffer (documents-shown))))

(with-eval-after-load 'romacs-agent-context
  (romacs-agent-register-context-provider 'documents #'romacs-agent-documents--live-context))

(defun romacs-agent-documents--page (buffer arguments)
  "The page ARGUMENTS name in BUFFER, the one shown if none."
  (let ((page (romacs-agent-documents--arg arguments "page"))
        (label (romacs-agent-documents--arg arguments "label"))
        (context (romacs-agent-documents--context buffer)))
    (cond ((integerp page)
           (unless (<= 1 page (plist-get context :pages)) (user-error "It has pages 1 to %d" (plist-get context :pages)))
           page)
          (label (with-current-buffer buffer
                   (or (documents-label-page label (documents-labels)) (user-error "No page is labelled %s" label))))
          (t (plist-get context :page)))))

;;;; Results

(defun romacs-agent-documents--state (buffer &optional page)
  "What BUFFER's document is, at PAGE or the page it shows."
  (let* ((context (romacs-agent-documents--context buffer))
         (page (or page (plist-get context :page))))
    (romacs-mcp--object
     "file" (plist-get context :file) "title" (plist-get context :title)
     "page" page "label" (or (with-current-buffer buffer (documents-label page)) :null)
     "pages" (plist-get context :pages)
     "problem" (or (plist-get context :problem) :null)
     "selection" (or (plist-get (plist-get context :selection) :text) :null)
     "notes" (plist-get context :notes))))

(defun romacs-agent-documents--text (buffer page text)
  "TEXT of PAGE of BUFFER's document as an object."
  (with-current-buffer buffer
    (romacs-mcp--object "page" page "label" (or (documents-label page) :null) "text" text)))

(defun romacs-agent-documents--snippet (text sought)
  "Where TEXT has SOUGHT, the words around it, or nil."
  (let ((case-fold-search t) (flat (replace-regexp-in-string "[ \t\n\f]+" " " text)))
    (when (string-match (regexp-quote (replace-regexp-in-string "[ \t\n]+" " " sought)) flat)
      (substring flat (max 0 (- (match-beginning 0) 80)) (min (length flat) (+ (match-end 0) 120))))))

(defun romacs-agent-documents--show (buffer)
  "Show BUFFER in a window, beside what the user is in."
  (unless (get-buffer-window buffer 'visible)
    (save-selected-window
      (display-buffer buffer '((display-buffer-reuse-window display-buffer-use-some-window display-buffer-pop-up-window)
                               (inhibit-same-window . t))))))

(defun romacs-agent-documents--point-at (buffer page text)
  "Point at TEXT on PAGE of BUFFER's document, or go to PAGE.
Answer how often TEXT is there."
  (with-current-buffer buffer
    (let ((hits (and text (documents-query (list 'search page page text)))))
      (if hits (documents-mark hits) (documents-goto-page page))
      (length hits))))

;;;; The tools' work

(defun romacs-agent-documents--open (arguments)
  "Show the page ARGUMENTS name, and the passage they quote on it."
  (let* ((buffer (romacs-agent-documents--buffer arguments))
         (page (romacs-agent-documents--page buffer arguments))
         (named (or (romacs-agent-documents--arg arguments "page") (romacs-agent-documents--arg arguments "label")
                    (romacs-agent-documents--arg arguments "mark")))
         (marked (and named (romacs-agent-documents--point-at buffer page (romacs-agent-documents--arg arguments "mark")))))
    (romacs-agent-documents--show buffer)
    (let ((state (romacs-agent-documents--state buffer page)))
      (puthash "marked" (if (romacs-agent-documents--arg arguments "mark") marked :null) state)
      state)))

(defun romacs-agent-documents--view (_arguments)
  "What documents the user sees, and the text of the page in the first."
  (require 'documents)
  (let ((states (mapcar #'romacs-agent-documents--state (romacs-agent-documents--seen))))
    (when states
      (with-current-buffer (car (romacs-agent-documents--seen))
        (puthash "text" (documents-query (list 'text (gethash "page" (car states)))) (car states))))
    (romacs-mcp--object "documents" (vconcat states))))

(defun romacs-agent-documents--read (arguments)
  "The text of the pages ARGUMENTS name."
  (let* ((buffer (romacs-agent-documents--buffer arguments))
         (context (romacs-agent-documents--context buffer))
         (pages (plist-get context :pages))
         (range (documents-parse-pages (or (romacs-agent-documents--arg arguments "pages")
                                           (number-to-string (plist-get context :page)))
                                       pages)))
    (if (eq (romacs-agent-documents--arg arguments "ocr") t)
        (romacs-agent-documents--ocr buffer (car range))
      (romacs-mcp--object
       "pages" (vconcat (cl-loop for page from (car range) to (cdr range)
                                 collect (romacs-agent-documents--text
                                          buffer page (with-current-buffer buffer (documents-query (list 'text page))))))
       "of" pages))))

(defun romacs-agent-documents--picture (buffer page width &optional rect)
  "A PNG of PAGE of BUFFER's document, or of RECT of it, WIDTH pixels wide:
its file and (:width :height :area)."
  (let ((file (make-temp-file "romacs-page-" nil ".png")))
    (condition-case err
        (cons file (with-current-buffer buffer (documents-query (list 'picture page width file rect))))
      (error (delete-file file) (signal (car err) (cdr err))))))

(defun romacs-agent-documents--rect (arguments)
  "The area ARGUMENTS' rect names, (X0 Y0 X1 Y1) in points, or nil."
  (when-let* ((rect (romacs-agent-documents--arg arguments "rect")))
    (unless (and (vectorp rect) (= (length rect) 4) (cl-every #'numberp rect) (< (aref rect 0) (aref rect 2))
                 (< (aref rect 1) (aref rect 3)))
      (user-error "A rect is [x0, y0, x1, y1], points from the page's top left, x0 < x1 and y0 < y1"))
    (append rect nil)))

(defun romacs-agent-documents--lines (buffer page rect)
  "The text on PAGE of BUFFER's document in RECT (all of it when nil) as
lines of words, each its text and box."
  (vconcat (cl-loop for (text box) in (plist-get (with-current-buffer buffer (documents-query (list 'words page rect))) :lines)
                    collect (romacs-mcp--object "text" text "rect" (vconcat box)))))

(defun romacs-agent-documents--page-image (arguments)
  "The path of a picture of the page, or the area of it, ARGUMENTS name."
  (let* ((buffer (romacs-agent-documents--buffer arguments))
         (page (romacs-agent-documents--page buffer arguments))
         (rect (romacs-agent-documents--rect arguments))
         (width (max 100 (or (romacs-agent-documents--arg arguments "width") 1400)))
         (made (romacs-agent-documents--picture buffer page width rect))
         (answer (romacs-mcp--object "page" page "path" (car made) "width" (plist-get (cdr made) :width)
                                     "height" (plist-get (cdr made) :height) "area" (vconcat (plist-get (cdr made) :area)))))
    (when (eq (romacs-agent-documents--arg arguments "words") t)
      (puthash "lines" (romacs-agent-documents--lines buffer page rect) answer))
    answer))

(defun romacs-agent-documents--ocr (buffer page)
  "Read PAGE of BUFFER's document with tesseract: a deferred result."
  (unless (executable-find "tesseract") (user-error "Tesseract is not installed"))
  (let* ((file (car (romacs-agent-documents--picture buffer page 2400)))
         (output (generate-new-buffer " *document ocr*" t))
         result
         (process (make-process
                   :name "document-ocr" :buffer output :noquery t
                   :stderr (get-buffer-create " *document ocr errors*" t)
                   :command (list "tesseract" file "-" "-l" documents-ocr-language)
                   :sentinel (lambda (process _event)
                               (unless (process-live-p process)
                                 (setq result (if (= 0 (process-exit-status process))
                                                  (list (with-current-buffer output (buffer-string)))
                                                (list 'error (process-exit-status process))))
                                 (romacs-mcp-deferred-wake))))))
    (romacs-mcp-defer
     (lambda ()
       (pcase result
         (`(error ,status) (user-error "Tesseract failed (%s)" status))
         (`(,text) (list (romacs-mcp--object "pages" (vector (romacs-agent-documents--text buffer page text)) "ocr" t)))))
     (+ (float-time) 120)
     (lambda ()
       (when (process-live-p process) (delete-process process))
       (when (buffer-live-p output) (kill-buffer output))
       (ignore-errors (delete-file file))))))

(defun romacs-agent-documents--search (arguments)
  "The pages with the text ARGUMENTS name, from a page on, for a while."
  (let* ((buffer (romacs-agent-documents--buffer arguments))
         (text (romacs-agent-documents--arg arguments "text"))
         (pages (plist-get (romacs-agent-documents--context buffer) :pages))
         (limit (max 1 (or (romacs-agent-documents--arg arguments "limit") 20)))
         (until (+ (float-time) romacs-agent-documents--search-time))
         (page (max 1 (or (romacs-agent-documents--arg arguments "from") 1)))
         hits)
    (with-current-buffer buffer
      (while (and (<= page pages) (< (length hits) limit) (< (float-time) until))
        (let ((last (min pages (+ page romacs-agent-documents--search-step -1))))
          (setq hits (append hits (delete-dups (mapcar #'car (documents-query (list 'search page last text)))))
                page (1+ last))))
      (romacs-mcp--object
       "hits" (vconcat (cl-loop for hit in (take limit hits)
                                collect (romacs-mcp--object
                                         "page" hit "label" (or (documents-label hit) :null)
                                         "snippet" (or (romacs-agent-documents--snippet (documents-query (list 'text hit)) text) :null))))
       "next" (cond ((> (length hits) limit) (1+ (nth (1- limit) hits)))
                    ((> page pages) :null)
                    (t page))
       "pages" pages))))

(defun romacs-agent-documents--outline (arguments)
  "The outline of the document ARGUMENTS name."
  (let ((buffer (romacs-agent-documents--buffer arguments))
        (depth (or (romacs-agent-documents--arg arguments "depth") 2)))
    (with-current-buffer buffer
      (romacs-mcp--object
       "headings" (vconcat (cl-loop for entry in (documents-outline)
                                    when (<= (plist-get entry :level) depth)
                                    collect (romacs-mcp--object "level" (plist-get entry :level) "title" (plist-get entry :title)
                                                                "page" (or (plist-get entry :page) :null))))))))

(defun romacs-agent-documents--mark (arguments)
  "Point at the text ARGUMENTS quote, or at nothing."
  (let ((buffer (romacs-agent-documents--buffer arguments))
        (text (romacs-agent-documents--arg arguments "text")))
    (if (null text)
        (progn (with-current-buffer buffer (documents-cancel)) (romacs-agent-documents--state buffer))
      (let* ((page (romacs-agent-documents--page buffer arguments))
             (marked (romacs-agent-documents--point-at buffer page text))
             (state (romacs-agent-documents--state buffer page)))
        (puthash "marked" marked state)
        state))))

(defun romacs-agent-documents--first-hit (hits)
  "The boxes of the first of HITS, each (PAGE RECT HIT): one per line it covers."
  (cl-loop with first = (nth 2 (car hits))
           for (_page rect hit) in hits while (eql hit first) collect rect))

(defun romacs-agent-documents--note (arguments)
  "Keep the note ARGUMENTS hold."
  (let* ((buffer (romacs-agent-documents--buffer arguments))
         (page (romacs-agent-documents--page buffer arguments))
         (quoted (romacs-agent-documents--arg arguments "quote")))
    (with-current-buffer buffer
      (let ((areas (and quoted (romacs-agent-documents--first-hit (documents-query (list 'search page page quoted))))))
        (romacs-mcp--object
         "id" (documents-keep-note page :quote quoted :areas areas :author "agent"
                                   :note (romacs-agent-documents--arg arguments "note"))
         "page" page "found" (if areas t :false))))))

(defun romacs-agent-documents--notes (arguments)
  "The notes of the document ARGUMENTS name."
  (let ((buffer (romacs-agent-documents--buffer arguments)))
    (with-current-buffer buffer
      (romacs-mcp--object
       "notes" (vconcat (cl-loop for note in (documents-kept-notes)
                                 collect (romacs-mcp--object
                                          "id" (plist-get note :id) "page" (plist-get note :page)
                                          "quote" (or (plist-get note :quote) :null) "note" (or (plist-get note :note) :null)
                                          "author" (or (plist-get note :author) "user"))))))))

;;;; The tools

(defmacro romacs-agent-documents--tool (name description properties required function &rest annotations)
  "Register document tool NAME, which FUNCTION answers."
  (declare (indent 1))
  `(romacs-mcp-register-tool
    ,name ,description
    (romacs-mcp--schema (append '(("instance" . "string")) ,properties) ,required)
    (lambda (arguments) (romacs-mcp--instance arguments) (,function arguments))
    ,@annotations))

(defconst romacs-agent-documents--place '(("file" . "string") ("page" . "integer") ("label" . "string"))
  "How a tool names a page.")

(romacs-agent-documents--tool "document_open"
  "Show the user a page of a document (PDF, EPUB, XPS, CBZ) beside what they are doing, without moving their \
focus. page is its number in the file from 1, label the file's own name for it, often but not always the number \
printed on it; neither: where the user left it. mark: text on that page to point at. Answers what is shown."
  (append romacs-agent-documents--place '(("mark" . "string"))) nil romacs-agent-documents--open)

(romacs-agent-documents--tool "document_view"
  "What documents the user is looking at now, the selected window's first: file, page, label, the text they \
selected, and the first one's page text."
  nil nil romacs-agent-documents--view (romacs-mcp--object "readOnlyHint" t))

(romacs-agent-documents--tool "document_read"
  "The text of pages of a document, \"N\" or \"N-M\" (numbers in the file; default the page shown), \
without showing it. file: default the one the user looks at. Empty text means a scan: ocr true reads page N with \
tesseract, or look at document_page_image."
  '(("file" . "string") ("pages" . "string") ("ocr" . "boolean")) nil romacs-agent-documents--read
  (romacs-mcp--object "readOnlyHint" t))

(romacs-agent-documents--tool "document_page_image"
  "Make a PNG of a page and answer its path, for you to look at: figures, atlases, scans. width in pixels \
(default 1400). rect [x0, y0, x1, y1], points from the page's top left, crops it to that area, drawn width \
pixels wide: far sharper than the whole page, to read a plate's small labels. area answers the part of the page \
shown, in points, to map the picture's pixels back. words true adds lines: the text in the picture, words joined \
into lines as labels read, each with its rect in points."
  (append romacs-agent-documents--place '(("width" . "integer") ("rect" . "array") ("words" . "boolean")))
  nil romacs-agent-documents--page-image)

(romacs-agent-documents--tool "document_search"
  "Pages of one document that have text, whatever its case, with the words around it, from page from (default 1), \
at most limit (20). next is where to go on, null at the end."
  '(("file" . "string") ("text" . "string") ("from" . "integer") ("limit" . "integer")) '("text")
  romacs-agent-documents--search (romacs-mcp--object "readOnlyHint" t))

(romacs-agent-documents--tool "document_outline"
  "A document's headings with their pages, to depth levels (default 2). Many books have none."
  '(("file" . "string") ("depth" . "integer")) nil romacs-agent-documents--outline
  (romacs-mcp--object "readOnlyHint" t))

(romacs-agent-documents--tool "document_mark"
  "Point at text on a page of the document, going there; without text, drop the marks. Nothing is kept."
  (append romacs-agent-documents--place '(("text" . "string"))) nil romacs-agent-documents--mark)

(romacs-agent-documents--tool "document_note"
  "Keep a note on a page in the user's notes, optionally on quote, text of that page, which stays highlighted."
  (append romacs-agent-documents--place '(("quote" . "string") ("note" . "string"))) '("note")
  romacs-agent-documents--note)

(romacs-agent-documents--tool "document_notes"
  "The notes kept on a document, the user's and agents'."
  '(("file" . "string")) nil romacs-agent-documents--notes (romacs-mcp--object "readOnlyHint" t))

(provide 'romacs-agent-documents)
;;; romacs-agent-documents.el ends here
