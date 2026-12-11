;;; documents-store.el --- Where documents' notes and places are kept  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; One SQLite database holds each document's place and its notes.  A
;; document is known by what is in it (`documents-store-identity'), so one
;; moved or renamed keeps them, and every file it was seen at is kept, so a
;; link to where it was finds where it is (`documents-store-locate').  The
;; document's own file is never written.

;;; Code:

(require 'cl-lib)
(require 'sqlite)

(defcustom documents-database (locate-user-emacs-file "documents.sqlite")
  "The database of documents' places and notes."
  :type 'file :group 'documents)

(defconst documents-store--schema
  '("CREATE TABLE IF NOT EXISTS documents (id TEXT PRIMARY KEY, file TEXT NOT NULL, title TEXT,
       page INTEGER NOT NULL DEFAULT 1, opened REAL NOT NULL)"
    "CREATE TABLE IF NOT EXISTS notes (id INTEGER PRIMARY KEY, document TEXT NOT NULL REFERENCES documents(id),
       page INTEGER NOT NULL, label TEXT, quote TEXT, note TEXT, areas TEXT, author TEXT, created REAL NOT NULL)"
    "CREATE INDEX IF NOT EXISTS notes_document ON notes (document, page)"
    "CREATE TABLE IF NOT EXISTS paths (file TEXT PRIMARY KEY, document TEXT NOT NULL REFERENCES documents(id))"
    "INSERT OR IGNORE INTO paths (file, document) SELECT file, id FROM documents")
  "The database's tables, and each document's file among its paths.
A database made before paths were kept had only the file each document
was last seen at; it becomes a path before a visit elsewhere replaces it.")

(defvar documents-store--connection nil "The open database: (FILE . CONNECTION), or nil.")

(defun documents-store--database ()
  "The open database `documents-database' names."
  (unless (and (equal (car documents-store--connection) documents-database)
               (sqlitep (cdr documents-store--connection)))
    (make-directory (file-name-directory (expand-file-name documents-database)) t)
    (let ((database (sqlite-open documents-database)))
      (sqlite-pragma database "journal_mode = WAL")
      (dolist (form documents-store--schema) (sqlite-execute database form))
      (setq documents-store--connection (cons documents-database database))))
  (cdr documents-store--connection))

(defun documents-store-identity (file)
  "What FILE is wherever it lies: a digest of its size and its two ends.
A symbolic link is what it points to."
  (let ((file (file-truename file)))
    (documents-store--digest file (file-attribute-size (file-attributes file)))))

(defun documents-store--digest (file size)
  "A digest of SIZE and FILE's first and last 64 KiB, as if it were SIZE bytes."
  (let ((end 65536))
    (with-temp-buffer
      (set-buffer-multibyte nil)
      (insert (number-to-string size) "\n")
      (insert-file-contents-literally file nil 0 (min end size))
      (goto-char (point-max))
      (when (> size end)
        (insert-file-contents-literally file nil (max end (- size end)) size))
      (secure-hash 'sha256 (current-buffer)))))

(defun documents-store-adopt (file id)
  "Keep under ID what was kept under FILE's identity before links were followed.
Then a FILE that is a symbolic link was known by the link's own size, so
its place, notes and paths move to ID, joining what ID has."
  (when (file-symlink-p file)
    (let ((old (documents-store--digest file (file-attribute-size (file-attributes file)))))
      (unless (equal old id) (documents-store--move old id)))))

(defun documents-store--move (old id)
  "Move what document OLD has to document ID; ID's own place wins."
  (let ((database (documents-store--database)))
    (when (sqlite-select database "SELECT 1 FROM documents WHERE id = ?" (list old))
      (with-sqlite-transaction database
        (sqlite-execute database "INSERT OR IGNORE INTO documents (id, file, title, page, opened)
                                  SELECT ?, file, title, page, opened FROM documents WHERE id = ?"
                        (list id old))
        (sqlite-execute database "UPDATE notes SET document = ? WHERE document = ?" (list id old))
        (sqlite-execute database "UPDATE paths SET document = ? WHERE document = ?" (list id old))
        (sqlite-execute database "DELETE FROM documents WHERE id = ?" (list old))))))

(defun documents-store-page (id)
  "The page document ID was last left at, or nil."
  (caar (sqlite-select (documents-store--database) "SELECT page FROM documents WHERE id = ?" (list id))))

(defun documents-store-know (id file title)
  "Record document ID, TITLE, as in FILE, and that it was seen there.
A document known already keeps the page it was left at."
  (let ((database (documents-store--database)) (file (expand-file-name file)))
    (sqlite-execute database
                    "INSERT INTO documents (id, file, title, page, opened) VALUES (?, ?, ?, 1, ?)
                     ON CONFLICT (id) DO UPDATE SET file = excluded.file, title = excluded.title"
                    (list id file title (float-time)))
    (sqlite-execute database "INSERT OR REPLACE INTO paths (file, document) VALUES (?, ?)" (list file id))))

(defun documents-store-visit (id file title page)
  "Record that document ID, TITLE in FILE, is at PAGE, and was seen at FILE."
  (documents-store-know id file title)
  (sqlite-execute (documents-store--database) "UPDATE documents SET page = ?, opened = ? WHERE id = ?"
                  (list page (float-time) id)))

(defun documents-store-locate (file)
  "Where the document once seen at FILE is now, or nil.
The file its identity was last recorded at, when it is not FILE and
still holds that document: it was moved or renamed and opened there
since, and not replaced by another edition after."
  (pcase-let* ((file (expand-file-name file))
               (`(,now ,id) (car (sqlite-select (documents-store--database)
                                                "SELECT d.file, d.id FROM documents d
                                                 JOIN paths p ON p.document = d.id WHERE p.file = ?"
                                                (list file)))))
    (and now (not (equal now file)) (file-readable-p now)
         (equal (documents-store-identity now) id)
         now)))

(cl-defun documents-store-add-note (id page &key label quote note areas author)
  "Keep a note on PAGE, labelled LABEL, of document ID: its id.
ID must be known (`documents-store-know').
QUOTE is the text it is about, over AREAS; NOTE what it says; AUTHOR who
wrote it, nil the user."
  (caar (sqlite-select (documents-store--database)
                       "INSERT INTO notes (document, page, label, quote, note, areas, author, created)
                        VALUES (?, ?, ?, ?, ?, ?, ?, ?) RETURNING id"
                       (list id page label quote note (prin1-to-string areas) author (float-time)))))

(defun documents-store-notes (id)
  "Document ID's notes by page.
Each is (:id :page :label :quote :note :areas :author)."
  (mapcar (pcase-lambda (`(,note ,page ,label ,quote ,text ,areas ,author))
            (list :id note :page page :label label :quote quote :note text
                  :areas (and areas (read areas)) :author author))
          (sqlite-select (documents-store--database)
                         "SELECT id, page, label, quote, note, areas, author FROM notes
                          WHERE document = ? ORDER BY page, id" (list id))))

(defun documents-store-delete-note (note)
  "Delete the note with id NOTE."
  (sqlite-execute (documents-store--database) "DELETE FROM notes WHERE id = ?" (list note)))

(provide 'documents-store)
;;; documents-store.el ends here
