;;; romacs-agent-events.el --- Old chats' records in SQLite, read  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; An earlier build moved sessions' records (what a journal.jsonl holds:
;; the harness's output, what was written to it, Romacs's notes, its
;; exits) into the `events' table of the agents' sessions.sqlite, a row a
;; record: its session, seq, time, kind and the record itself as JSON;
;; those it moved have a row in `imported'.  Nothing writes them now: a
;; session's host writes its journal or keeps a ring, numbering on past
;; them, and this reads what is there, read-only, for the chats that
;; begin in it.  Readers name places in a session's records the same way
;; for a journal and for SQLite: for a journal a byte, for SQLite a seq,
;; FROM inclusive and END exclusive, and pass them on without looking
;; inside.  A read that spans more than one statement is one read
;; transaction, so what it reads does not change under it.

;;; Code:

(require 'cl-lib)
(require 'romacs-agent)
(require 'romacs-agent-store)

(defun romacs-agent-events--db ()
  "The store, opened to read, when it holds imported records; else nil.
Whether it does is asked once for each version of its files
\(`romacs-agent-store--ids-in')."
  (and (romacs-agent-store--ids-in 'imported) (romacs-agent-store--open)))

(defun romacs-agent-events-p (session)
  "Whether SESSION's records are read from SQLite: it has been imported.
The sessions imported are read once for each version of the store's
files (`romacs-agent-store--ids-in'): one not among them asks no query,
and a store replaced or gone is asked anew."
  (when-let* ((ids (romacs-agent-store--ids-in 'imported)))
    (and (gethash (romacs-agent-id session) ids) t)))

(defun romacs-agent-events--parse (text)
  (ignore-errors (json-parse-string text :object-type 'hash-table :null-object :null :false-object :false)))

(defmacro romacs-agent-events--reading (db &rest body)
  "BODY in one snapshot of DB's records: a savepoint, so a read within a
read nests."
  (declare (indent 1))
  `(progn (sqlite-execute ,db "savepoint reading")
          (unwind-protect (progn ,@body) (ignore-errors (sqlite-execute ,db "release reading")))))

(defconst romacs-agent-events--page 500 "The records a page of `romacs-agent-events-pager' holds.")

(defun romacs-agent-events-pager (session &optional from)
  "Imported SESSION's records a page at a time: (FETCH . CLOSE), FETCH
called with a place, 0 for the first page, giving (LINES . NEXT) as
`romacs-agent--journal-lines' does: SQLite's before its seam
\(`romacs-agent-events-seam'), all from one snapshot, then its journal's
from there; a reader from seq FROM on is let skip the journal's records
before it.  The snapshot is a read transaction on a connection of its
own; CLOSE ends it."
  (pcase-let* ((`(,end . ,at) (romacs-agent-events-seam session))
               (journal (expand-file-name "journal.jsonl" (romacs-agent-dir session)))
               (size (file-attribute-size (file-attributes journal)))
               (at (or (and at from (> from end) (romacs-agent--journal-file-after session (1- from))) at))
               (db (and (file-exists-p (romacs-agent-store--file)) (ignore-errors (sqlite-open (romacs-agent-store--file) t))))
               (id (romacs-agent-id session)))
    (if (not db) (cons #'ignore #'ignore)
      (sqlite-pragma db "busy_timeout = 200")
      (sqlite-execute db "begin")
      ;; SQLite's cursor is the last row read, (SEQ . ROWID): two records
      ;; of one seq are never split from each other by a page's end.  The
      ;; journal's is (journal . BYTE).
      (cl-labels ((fetch (place)
                    (if (eq (car-safe place) 'journal)
                        (pcase (and size (romacs-agent--journal-lines journal (cdr place) size))
                          (`(,lines . ,next) (cons lines (and next (cons 'journal next)))))
                      (let* ((seq (if (consp place) (car place) -1)) (rowid (if (consp place) (cdr place) -1))
                             ;; seq >= ? bounds the index seek: the OR alone reads
                             ;; the session's records from its first on every page.
                             (rows (sqlite-select db (concat "select seq, record, rowid from events where session = ? and seq < ?"
                                                             " and seq >= ? and (seq > ? or (seq = ? and rowid > ?))"
                                                             " order by seq, rowid limit ?")
                                                  (list id end seq seq seq rowid romacs-agent-events--page)))
                             (journal (and at (cons 'journal at))))
                        (cond ((null rows) (and journal (fetch journal)))
                              ((= (length rows) romacs-agent-events--page)
                               (let ((last (car (last rows)))) (cons (mapcar #'cadr rows) (cons (nth 0 last) (nth 2 last)))))
                              (t (cons (mapcar #'cadr rows) journal)))))))
        (cons #'fetch
              (lambda () (ignore-errors (sqlite-execute db "commit")) (ignore-errors (sqlite-close db))))))))

;;; Reading

(defun romacs-agent-events-read (session function &optional from end skip)
  "Call FUNCTION with each of SESSION's records, in order, from seq FROM
\(inclusive) to seq END (exclusive) when given, but for those SKIP passes
over (`romacs-agent--read-journal'): with it they are all held at once."
  (when-let* ((db (romacs-agent-events--db)))
    (romacs-agent-events--reading db
      (let ((rows (sqlite-select db "select record from events where session = ? and seq >= ? and seq < ? order by seq, rowid"
                                 (list (romacs-agent-id session) (or from 0) (or end most-positive-fixnum)) 'set)))
        (unwind-protect
            (let (row)
              (if skip
                  (with-temp-buffer
                    (while (setq row (sqlite-next rows)) (insert (car row) "\n"))
                    (romacs-agent--read-lines function skip))
                (while (setq row (sqlite-next rows))
                  (when-let* ((record (romacs-agent-events--parse (car row))))
                    (when (hash-table-p record) (funcall function record))))))
          (sqlite-finalize rows))))))

(defun romacs-agent-events-after (session seq &optional limit)
  "The place after SESSION's record SEQ, or nil when it has none: before
its seam (`romacs-agent-events-seam') in SQLite, past it in its journal,
`beyond' with LIMIT as `romacs-agent--journal-file-after' says."
  (pcase-let ((`(,end . ,at) (romacs-agent-events-seam session)))
    (cond ((< seq end)
           (when-let* ((db (romacs-agent-events--db))
                       ((sqlite-select db "select 1 from events where session = ? and seq = ?" (list (romacs-agent-id session) seq))))
             (1+ seq)))
          (at (let ((after (romacs-agent--journal-file-after session seq limit)))
                (if (integerp after) (1+ seq) after))))))

(defun romacs-agent-events-end (session)
  "The place after SESSION's last record (1 when it has none)."
  (if-let* ((db (romacs-agent-events--db))
            (last (caar (sqlite-select db "select max(seq) from events where session = ?" (list (romacs-agent-id session))))))
      (1+ last)
    1))

(defun romacs-agent-events-last-prompt (session)
  "The seq of SESSION's last prompt, or nil: one indexed query."
  (when-let* ((db (romacs-agent-events--db)))
    (caar (sqlite-select db (concat "select seq from events where session = ? and kind = 'in'"
                                    " and json_extract(record, '$.in.romacsRequest') is not null"
                                    " order by seq desc limit 1")
                         (list (romacs-agent-id session))))))

(defun romacs-agent-events-turns (session &optional end)
  "The turns SESSION's records before seq END saw end, as
`romacs--journal-turn-count' counts a journal's
\(crates/romacs-agent-log/src/journal.rs), or nil."
  (when-let* ((db (romacs-agent-events--db)))
    (caar (sqlite-select
           db (concat "select count(*) from events where session = ? and seq < ? and kind = 'out' and ("
                      "instr(record, '\"id\":\"session/prompt:') or instr(record, '\"method\":\"turn/completed\"')"
                      " or instr(record, '\"type\":\"result\"') or instr(record, '\"type\":\"turn.completed\"')"
                      " or instr(record, '\"type\":\"turn.failed\"')"
                      " or (instr(record, '\"id\":\"turn/start:') and instr(record, '\"error\":')))")
           (list (romacs-agent-id session) (or end most-positive-fixnum))))))

(defvar romacs-agent-events--seams (make-hash-table :test #'equal)
  "Each seam found (`romacs-agent-events-seam') whose journal goes past
SQLite's records, by its journal's file and SQLite's end: an appended
journal moves it no more.")

(defun romacs-agent-events-seam (session)
  "Where SESSION's records in SQLite and in its journal meet, the one
place each reader of both asks: (END . AT), SQLite's records before seq
END, then its journal's from byte AT on (nil when none is there yet); or
nil when SESSION was never imported.  A journal begun anew is read from
its start; one its import kept that runs on from SQLite's last record
is read whole, SQLite's copy of it not at all; else the journal is read
from its first record past SQLite's.  Signals when the journal is there
but cannot be read."
  (when (romacs-agent-events-p session)
    (let* ((journal (expand-file-name "journal.jsonl" (romacs-agent-dir session)))
           (end (romacs-agent-events-end session))
           (key (cons journal end)))
      (or (gethash key romacs-agent-events--seams)
          (let* ((first (and (file-exists-p journal) (romacs-agent-events--first-seq journal)))
                 (last (and first (romacs-agent-store--last-seq journal)))
                 (seam (cond ((not (file-exists-p journal)) (cons end nil))
                             ((>= (or first 0) end) (cons end 0))
                             ;; Its last record read alone says, but for one past SQLite's.
                             ((eql last (1- end)) (cons first 0))
                             ((and last (< last end)) (cons end nil))
                             (t (pcase-let ((`(,at . ,before) (romacs-agent-events--past journal end)))
                                  (if (and first (eql before (1- end))) (cons first 0) (cons end at)))))))
            (when (cdr seam) (puthash key seam romacs-agent-events--seams))
            seam)))))

(defun romacs-agent-events--line-at (journal size from)
  "(START . SEQ): JOURNAL's first line from byte FROM on (SIZE its bytes),
the byte it starts at and its record's seq (nil when its line says
none); nil when no whole line starts there.  A record's line starts with
its seq or ends with its seq and time; only its ends are read."
  (with-temp-buffer
    (set-buffer-multibyte nil)
    (let ((base (max 0 (1- from))) (span 16384) (found nil))
      (while (not found)
        (erase-buffer)
        (insert-file-contents-literally journal nil base (min size (+ base span)))
        (goto-char (point-min))
        (let* ((start (if (= from 0) (point-min) (and (search-forward "\n" nil t) (point))))
               (end (and start (progn (goto-char start) (search-forward "\n" nil t)))))
          (cond
           (end (setq found (cons (+ base start -1)
                                  (and (progn (goto-char start)
                                              (or (looking-at "{\"seq\":\\([0-9]+\\),")
                                                  (progn (goto-char (max start (- end 80)))
                                                         (re-search-forward "\"seq\":\\([0-9]+\\),\"t\":[-+.0-9eE]+}$" end t))))
                                       (string-to-number (match-string 1))))))
           ((>= (+ base span) size) (setq found 'none))
           (t (setq span (* 4 span))))))
      (and (consp found) found))))

(defun romacs-agent-events--past (journal end)
  "(AT . BEFORE): the byte of JOURNAL's first record from seq END on, or
nil, and the seq of the record before it.  Its seqs rise through it, so
that record is found by halves, a few short reads however long it is."
  (let* ((size (file-attribute-size (file-attributes journal))) (lo 0) (hi size))
    (while (< lo hi)
      (let* ((mid (/ (+ lo hi) 2)) (line (romacs-agent-events--line-at journal size mid)))
        (if (or (null line) (>= (or (cdr line) end) end)) (setq hi mid) (setq lo (1+ mid)))))
    (let ((at (car (romacs-agent-events--line-at journal size lo))))
      (cons at (romacs-agent-store--last-seq journal at)))))

(defun romacs-agent-events-journal-page (session items more)
  "SESSION's journal page ITEMS, MORE when the journal goes on above them,
cut at its seam (`romacs-agent-events-seam'): (FROM . PAST), PAST those
of ITEMS past it, FROM the seq SQLite's records are drawn up to above
them once the page reaches it (nil when SQLite has none there, or while
the journal goes on above it); nil when SESSION was never imported."
  (when-let* ((seam (romacs-agent-events-seam session)))
    (let* ((at (cdr seam))
           (past (and at (seq-filter (lambda (item) (>= (nth 2 item) at)) items))))
      (if (and more at items (> (nth 2 (car items)) at))
          (cons nil past)
        ;; SQLite's records are numbered from 1.
        (cons (and (> (car seam) 1) (car seam)) past)))))

(defun romacs-agent-events--first-seq (journal)
  "The seq of JOURNAL's first record, read from its first line alone when
that is short, or nil."
  (with-temp-buffer
    (insert-file-contents-literally journal nil 0 65536)
    (goto-char (point-min))
    (when-let* (((search-forward "\n" nil t))
                (record (ignore-errors (json-parse-string (buffer-substring (point-min) (1- (point))))))
                ((hash-table-p record))
                (seq (gethash "seq" record))
                ((integerp seq)))
      seq)))

(defun romacs-agent-events-journal-records (items)
  "`journal.jsonl' Rust page ITEMS (`romacs--harness-log-fill') as records
to replay: a line's JSON hash table, a record too long to read its
`large' event."
  (delq nil (mapcar (lambda (item)
                      (pcase item
                        (`(line ,_ ,_ ,text)
                         (let ((rec (ignore-errors
                                      (json-parse-string text :object-type 'hash-table
                                                         :null-object :null :false-object :false))))
                           (and (hash-table-p rec) rec)))
                        (`(large ,seg ,off ,bytes) (list :type 'large :bytes bytes :at (cons seg off)))))
                    items)))

(defun romacs-agent-events-journal-turn-p (items)
  "Whether journal page ITEMS hold a prompt: an imported session's first
page read alone shows a turn (`romacs-agent-events-journal-page'), else
SQLite's last turns are read first, then its journal past them."
  (cl-some (lambda (item)
             (and (eq (car-safe item) 'line) (string-search "\"romacsRequest\"" (nth 3 item))
                  (let ((record (ignore-errors (json-parse-string (nth 3 item)))))
                    (and (hash-table-p record) (romacs-agent--record-request record)))))
           items))

(defun romacs-agent-events-notes (session type &optional end)
  "SESSION's notes of TYPE (a string) before place END, oldest first.
Uses the `events_kind' index, bounded by SESSION's note count."
  (when-let* ((db (romacs-agent-events--db)))
    (delq nil (mapcar (lambda (row) (let ((record (romacs-agent-events--parse (car row))))
                                      (and (hash-table-p record) (gethash "note" record))))
                      (sqlite-select db (concat "select record from events indexed by events_kind"
                                                " where session = ? and kind = 'note' and seq < ?"
                                                " and json_extract(record, '$.note.type') = ? order by seq, rowid")
                                     (list (romacs-agent-id session) (or end most-positive-fixnum) type))))))

(defun romacs-agent-events-last-note (session type end)
  "SESSION's last note of TYPE (a string) before seq END, or nil: one row
read and parsed, newest first by the `events_kind' index, however many
come before it."
  (when-let* ((db (romacs-agent-events--db))
              (row (car (sqlite-select db (concat "select record from events indexed by events_kind"
                                                  " where session = ? and kind = 'note' and seq < ?"
                                                  " and json_extract(record, '$.note.type') = ?"
                                                  " order by seq desc, rowid desc limit 1")
                                       (list (romacs-agent-id session) end type))))
              (record (romacs-agent-events--parse (car row)))
              ((hash-table-p record)))
    (gethash "note" record)))

(defun romacs-agent-events-note-seq (session type end)
  "The seq of SESSION's last note of TYPE (a string) before seq END, or nil."
  (when-let* ((db (romacs-agent-events--db)))
    (caar (sqlite-select db (concat "select max(seq) from events where session = ? and kind = 'note' and seq < ?"
                                    " and json_extract(record, '$.note.type') = ?")
                         (list (romacs-agent-id session) end type)))))

(defun romacs-agent-events-tail (session turns &optional end)
  "As `romacs-agent--journal-tail', in places that are seqs: its last
TURNS prompts before END looked for in its journal past its seam
\(`romacs-agent-events-seam') first, then in SQLite before it for those
still wanted.  Its journal is read back as far as those turns go, no
window standing in for them; none is cut at its journal's first prompt
there: what came before that prompt is SQLite's."
  (pcase-let* ((`(,seam . ,at) (romacs-agent-events-seam session))
               (journal (expand-file-name "journal.jsonl" (romacs-agent-dir session)))
               (size (file-attribute-size (file-attributes journal)))
               (stop (and at size (or (null end) (> end seam))
                          (or (and end (car (romacs-agent-events--past journal end))) size)))
               (`(,cut . ,seen) (if stop (romacs-agent--journal-file-tail session turns stop at 'none) (cons nil 0))))
    (if cut (cons (cdr (romacs-agent-events--line-at journal size cut)) seen)
      (pcase-let ((`(,from . ,prompts)
                   (romacs-agent-events--sqlite-tail session (max 1 (- turns seen)) (if end (min end seam) seam))))
        (cons from (+ prompts seen))))))

(defun romacs-agent-events--sqlite-tail (session turns end)
  "As `romacs-agent-events-tail', of SQLite's records before seq END alone."
  (if-let* ((db (romacs-agent-events--db)))
      (romacs-agent-events--reading db
        (let* ((id (romacs-agent-id session)) (probe (romacs-agent--scratch session))
               (prompts (mapcar #'car (sqlite-select
                                       db (concat "select seq from events where session = ? and kind = 'in' and seq < ?"
                                                  " and json_extract(record, '$.in.romacsRequest') is not null order by seq desc limit ?")
                                       (list id end (+ turns 16)))))
               (seen 0) (found nil))
          (while (and prompts (not found))
            (let ((seq (pop prompts)))
              (setq seen (1+ seen))
              (when (and (>= seen turns)
                         (let ((before (mapcar (lambda (row) (romacs-agent-events--parse (car row)))
                                               (sqlite-select db (concat "select record from events where session = ?"
                                                                         " and seq < ? order by seq desc limit ?")
                                                              (list id seq romacs-agent--turn-free-reach)))))
                           ;; Fewer than it looks at: it reached their start.
                           (romacs-agent--turn-free-records-p
                            session probe before (< (length before) romacs-agent--turn-free-reach))))
                ;; With no prompt before it, it is no cut.
                (setq found (and prompts (cons seq seen))))))
          (or found (cons nil (+ seen (length prompts))))))
    (cons nil 0)))

;; What a journal's readers find from its ends, from SQLite.

(defun romacs-agent-events-last (session needles predicate &optional end)
  "As `romacs-agent--journal-last': SESSION's last record before seq END
that PREDICATE holds for, only a record holding one of NEEDLES (strings)
parsed."
  (when-let* ((db (romacs-agent-events--db)))
    (romacs-agent-events--reading db
      (let ((rows (sqlite-select db (concat "select record from events where session = ? and seq < ? and ("
                                            (mapconcat (lambda (_) "instr(record, ?) > 0") needles " or ")
                                            ") order by seq desc, rowid desc")
                                 (cl-list* (romacs-agent-id session) (or end most-positive-fixnum) needles) 'set))
            (found nil))
        (unwind-protect
            (let (row)
              (while (and (not found) (setq row (sqlite-next rows)))
                (let ((record (romacs-agent-events--parse (car row))))
                  (when (and (hash-table-p record) (funcall predicate record)) (setq found record)))))
          (sqlite-finalize rows))
        found))))

(defun romacs-agent-events-ends (ids)
  "How far the records of the sessions IDS names go, in one read: each
\(ID . PLACE), PLACE the seq after its last (as `romacs-agent-events-end')."
  (when-let* ((db (romacs-agent-events--db)))
    ;; Each session's last seq by its own look into the index, not every
    ;; seq of it (a `group by' reads them all); a query for each 200, well
    ;; inside SQLite's limit on a compound select.
    (romacs-agent-events--reading db
      (mapcan (lambda (chunk)
              (delq nil (mapcar (lambda (row) (and (cadr row) (cons (car row) (1+ (cadr row)))))
                                (sqlite-select db (mapconcat (lambda (_) "select ?, (select max(seq) from events where session = ?)")
                                                             chunk " union all ")
                                               (mapcan (lambda (id) (list id id)) chunk)))))
              (seq-partition ids 200)))))

(provide 'romacs-agent-events)
;;; romacs-agent-events.el ends here
