;;; romacs-agent-documents-rows.el --- How a chat draws the document tools' calls  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Each call of a document tool (romacs-agent-documents.el) as one row of
;; words in a chat: what the agent does to which page, and once it ends
;; what came of it, never the payload (romacs-agent-rows.el).  It loads
;; with the chat's rows.

;;; Code:

(require 'romacs-agent-rows)

(defconst romacs-agent-documents-rows--answer-limit 65536 "The longest answer a row reads.")

(defun romacs-agent-documents-rows--said (output key)
  "KEY of OUTPUT, a tool's JSON answer, or nil: unread when it is long."
  (when (and (stringp output) (< (length output) romacs-agent-documents-rows--answer-limit))
    (let ((answer (ignore-errors (json-parse-string output :null-object nil :false-object nil))))
      (and (hash-table-p answer) (gethash key answer)))))

(defun romacs-agent-documents-rows--in (input key)
  "INPUT's KEY, INPUT a tool's arguments, or nil."
  (and (hash-table-p input) (gethash key input)))

(defun romacs-agent-documents-rows--where (input)
  "Where INPUT, a tool's arguments, points: a page of a document, in words."
  (let* ((page (romacs-agent-documents-rows--in input "page"))
         (label (romacs-agent-documents-rows--in input "label"))
         (file (romacs-agent-documents-rows--in input "file"))
         (page (cond ((integerp page) (format "p. %d" page)) ((stringp label) (format "p. %s" label)))))
    (string-join (delq nil (list page (if (stringp file) (file-name-nondirectory file) "the document shown")))
                 " of ")))

(defun romacs-agent-documents-rows--quoted (input key)
  "INPUT's KEY in quotes, cut short, or nil."
  (let ((text (romacs-agent-documents-rows--in input key)))
    (and (stringp text) (format "\"%s\"" (truncate-string-to-width (string-replace "\n" " " text) 48 nil nil "...")))))

(defun romacs-agent-documents-rows--counted (n thing)
  "N THINGs in words."
  (format "%d %s%s" (or n 0) thing (if (eql n 1) "" "s")))

(defun romacs-agent-documents-rows--many (key thing)
  "A row's ending: how many items its answer's KEY lists, as THINGs."
  (lambda (_in out) (romacs-agent-documents-rows--counted (length (romacs-agent-documents-rows--said out key)) thing)))

(defun romacs-agent-documents-rows--read-row (input)
  "A document_read call's INPUT in words."
  (let ((pages (romacs-agent-documents-rows--in input "pages")))
    (concat "read " (if (stringp pages) (concat "pp. " pages) (romacs-agent-documents-rows--where input)))))

(defun romacs-agent-documents-rows--picture-ended (_input output)
  "A document_page_image call's OUTPUT in words."
  (format "%sx%s picture%s" (romacs-agent-documents-rows--said output "width") (romacs-agent-documents-rows--said output "height")
          (let ((lines (romacs-agent-documents-rows--said output "lines")))
            (if lines (concat ", " (romacs-agent-documents-rows--counted (length lines) "line")) ""))))

(defun romacs-agent-documents-rows--define-rows ()
  "Tell the chat how each document tool's call reads."
  (romacs-agent-rows-define
   "document_open" :row (lambda (in) (concat "show " (romacs-agent-documents-rows--where in)))
   :ended (lambda (_in out) (format "showing %s, p. %s" (or (romacs-agent-documents-rows--said out "title") "a document")
                                    (or (romacs-agent-documents-rows--said out "page") "?"))))
  (romacs-agent-rows-define "document_view" :row (lambda (_in) "look at the documents shown")
                            :ended (romacs-agent-documents-rows--many "documents" "document shown"))
  (romacs-agent-rows-define "document_read" :row #'romacs-agent-documents-rows--read-row)
  (romacs-agent-rows-define
   "document_page_image" :ended #'romacs-agent-documents-rows--picture-ended
   :row (lambda (in) (concat "picture " (if (romacs-agent-documents-rows--in in "rect") "an area of " "")
                             (romacs-agent-documents-rows--where in))))
  (romacs-agent-rows-define
   "document_search" :row (lambda (in) (concat "search " (romacs-agent-documents-rows--quoted in "text")))
   :ended (romacs-agent-documents-rows--many "hits" "page"))
  (romacs-agent-rows-define "document_outline" :row (lambda (_in) "read the outline")
                            :ended (romacs-agent-documents-rows--many "headings" "heading"))
  (romacs-agent-rows-define
   "document_mark" :row (lambda (in) (if (romacs-agent-documents-rows--in in "text")
                                         (concat "point at " (romacs-agent-documents-rows--quoted in "text"))
                                       "drop the marks")))
  (romacs-agent-rows-define
   "document_note" :row (lambda (in) (concat "note on " (romacs-agent-documents-rows--where in)))
   :ended (lambda (_in out) (if (romacs-agent-documents-rows--said out "found") "note kept on its quote" "note kept")))
  (romacs-agent-rows-define "document_notes" :row (lambda (_in) "read the notes")
                            :ended (romacs-agent-documents-rows--many "notes" "note")))

(romacs-agent-documents-rows--define-rows)

(provide 'romacs-agent-documents-rows)

;;;###autoload (with-eval-after-load 'romacs-agent-rows (require 'romacs-agent-documents-rows))

;;; romacs-agent-documents-rows.el ends here
