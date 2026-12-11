;;; romacs-agent-log-blocks.el --- Streaming, reasoning fold, and tool/task blocks  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Second layer of the `romacs-agent-log' DAG
;; (core -> blocks -> render -> source -> draft -> log).
;; Owns streaming text and reasoning fold display, subagent block
;; flushing, and tool/task call block rendering.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-agent-glyphs)
(require 'romacs-agent-log-core)
(require 'romacs-markdown-links)

(declare-function romacs-agent--harness-get "romacs-agent-drivers" (session key))
(declare-function romacs-agent-rows-glimpse "romacs-agent-rows" (text limit &optional width blanks))
(declare-function romacs-agent-rows-size "romacs-agent-rows" (text))
(declare-function romacs-agent-rows-readable-p "romacs-agent-rows" (text))
(declare-function romacs-agent-rows-get "romacs-agent-rows" (name))
(declare-function romacs-agent-rows--brief "romacs-agent-rows" (input))
(declare-function romacs-agent-rows-ended "romacs-agent-rows" (name input row output))
(declare-function romacs-agent-rows-clip "romacs-agent-rows" (text))
(declare-function romacs-agent-rows-name "romacs-agent-rows" (name))
(declare-function romacs-agent-rows-texts "romacs-agent-rows" (name input output))
(declare-function romacs-agent-rows-outcome "romacs-agent-rows" (output))
(declare-function romacs-agent-log-faces-soon "romacs-agent-log-faces" ())
(declare-function romacs-agent-log-faces-output "romacs-agent-log-faces" (text))
(declare-function romacs-agent-ui-worker "romacs-agent-ui" (session id))
(declare-function romacs-agent-ui--subagent-meta "romacs-agent-ui" (session event))

;;; Streaming and reasoning

(defun romacs-agent-log--stream-split (text)
  "TEXT as (LEAD BODY TRAIL): the count of line breaks before its body,
its body, and the count after."
  (let* ((lead (or (string-match-p "[^\n]" text) (length text)))
         (end (if (= lead (length text)) lead (string-match-p "\n*\\'" text lead))))
    (list lead (substring text lead end) (- (length text) end))))

(defun romacs-agent-log--whole-lines (text)
  "TEXT as (LINES . REST): its whole lines without their last newline, nil
if none ended, and the start of a line after them."
  (if-let* ((cut (string-match-p "\n[^\n]*\\'" text)))
      (cons (substring text 0 cut) (substring text (1+ cut)))
    (cons nil text)))

(defun romacs-agent-log--thinking-marks (body opens)
  "BODY, thinking, in its face, each paragraph after its first opened with
the mark, its first too if it OPENS one: none reads as the answer."
  (propertize (let* ((mark (concat (romacs-agent-glyph 'thinking) " "))
                     (hang (romacs-agent-glyph-hang mark)))
                (concat (if opens mark "")
                        ;; A paragraph's later lines hang under its first's words.
                        (replace-regexp-in-string "\n\n?" (lambda (breaks) (concat breaks (if (= (length breaks) 2) mark hang)))
                                                  body t t)))
              'face 'romacs-agent-log-thinking))

(defun romacs-agent-log--stream-chunk (kind first held body)
  "What BODY, a stream's text of KIND, puts at its end after HELD line
breaks: at most one blank line parts paragraphs, and its FIRST text,
the entry's start, has none before it."
  (let ((parted (cond (first "")
                      ;; A thinking paragraph's line goes on under its words.
                      ((and (eq kind 'thinking) (= held 1))
                       (concat "\n" (romacs-agent-glyph-hang (concat (romacs-agent-glyph 'thinking) " "))))
                      (t (make-string (min held 2) ?\n))))
        (body (replace-regexp-in-string "\n\n\n+" "\n\n" body)))
    (let ((chunk (concat parted (if (eq kind 'thinking)
                                    (romacs-agent-log--thinking-marks body (or first (>= held 2)))
                                  body))))
      (when first (put-text-property 0 1 'romacs-agent-log-entry kind chunk))
      chunk)))

(defun romacs-agent-log--stream-of (kind)
  "The stream of KIND at the end: the one there, or a new one, the other
kind's closed."
  (let ((stream romacs-agent-log--stream))
    (if (and stream (eq (romacs-agent-log-stream-kind stream) kind)) stream
      (romacs-agent-log--close-stream)
      (setq romacs-agent-log--stream (romacs-agent-log-stream--make :kind kind)))))

(defconst romacs-agent-log--thinking-preview-invis '(romacs-agent-log-thinking-all)
  "Invisibility tags on the preview prefix and newline of a reasoning block.")

(defconst romacs-agent-log--thinking-tail-invis
  '(romacs-agent-log-thinking-body romacs-agent-log-thinking-all)
  "Invisibility tags on the folded tail of a reasoning block.")

(defconst romacs-agent-log--thinking-collapsed-invis
  '(romacs-agent-log-thinking-body romacs-agent-log-thinking-all romacs-agent-log-thinking-collapsed)
  "Invisibility tags on a reasoning block explicitly collapsed inline.")

(defun romacs-agent-log--thinking-line-cutoff (text start end max-width)
  "Return the character offset where line START..END of TEXT exceeds MAX-WIDTH,
or nil when the whole line fits."
  (let ((line (substring text start end)))
    (when (> (string-width line) max-width)
      (let* ((cut (truncate-string-to-width line max-width))
             (len (length cut))
             (word (and (< len (length line))
                        (not (memq (aref line len) '(?\s ?\t)))
                        (string-match "[ \t]+[^ \t]*\\'" cut)))
             (trimmed (if (and word (> word 0)) (substring cut 0 word) cut))
             (pos (string-trim-right trimmed "[ \t]+")))
        (+ start (if (> (length pos) 0) (length pos) len))))))

(defun romacs-agent-log--thinking-cutoff (text max-lines max-width)
  "Return the character offset in TEXT where its reasoning summary ends,
or nil when TEXT fits within MAX-LINES lines and MAX-WIDTH columns."
  (let ((len (length text)) (pos 0) (lines 0) (limit (max 1 max-lines)) (cutoff nil))
    (while (and (< pos len) (not cutoff))
      (let* ((nl (string-search "\n" text pos))
             (end (or nl len)))
        (setq lines (1+ lines))
        (cond
         ((setq cutoff (romacs-agent-log--thinking-line-cutoff text pos end max-width)))
         ((and nl (>= lines limit))
          (setq cutoff nl))
         (t (setq pos (if nl (1+ nl) len))))))
    cutoff))

(defun romacs-agent-log--apply-thinking-display ()
  "Apply `romacs-agent-log--thinking-display' to `buffer-invisibility-spec'."
  (setq romacs-agent-log--thinking-applied t)
  (remove-from-invisibility-spec '(romacs-agent-log-thinking-body . t))
  (remove-from-invisibility-spec 'romacs-agent-log-thinking-all)
  (remove-from-invisibility-spec '(romacs-agent-log-thinking-collapsed . t))
  (when romacs-agent-log--thinking-overrides
    (add-to-invisibility-spec '(romacs-agent-log-thinking-collapsed . t)))
  (pcase (or romacs-agent-log--thinking-display romacs-agent-log-thinking-display)
    ('summary (add-to-invisibility-spec '(romacs-agent-log-thinking-body . t)))
    ('hide (add-to-invisibility-spec 'romacs-agent-log-thinking-all))))

(defun romacs-agent-log--ensure-thinking-display ()
  "Install reasoning invisibility rules once a chat carries or toggles reasoning."
  (unless romacs-agent-log--thinking-applied
    (romacs-agent-log--apply-thinking-display)))

(defun romacs-agent-log--stream-open (stream)
  "Give STREAM its line at the end, a blank line apart from thinking or
work that the agent's words follow."
  (when (and (eq (romacs-agent-log-stream-kind stream) 'text)
             (memq romacs-agent-log--root-kind '(thinking tool))
             (not (romacs-agent-log--blank-p)))
    (romacs-agent-log--put "\n"))
  ;; Its text goes before its line's newline: the separator is never on it.
  (let* ((thinking (eq (romacs-agent-log-stream-kind stream) 'thinking))
         (start (copy-marker romacs-agent-log--end))
         (nl (if thinking
                 (progn
                   (romacs-agent-log--ensure-thinking-display)
                   (propertize "\n" 'romacs-agent-log-thinking t
                               'invisible romacs-agent-log--thinking-preview-invis))
               "\n")))
    (romacs-agent-log--put nl)
    (setf (romacs-agent-log-stream-start stream) start
          (romacs-agent-log-stream-at stream) (copy-marker start t)))
  (setq romacs-agent-log--root-kind (romacs-agent-log-stream-kind stream)))

(defun romacs-agent-log--fold-thinking-stream (stream)
  "Fold STREAM's thinking text past its summary cutoff in the buffer."
  (let* ((start (marker-position (romacs-agent-log-stream-start stream)))
         (at (marker-position (romacs-agent-log-stream-at stream)))
         (cutoff (romacs-agent-log--thinking-cutoff
                  (buffer-substring-no-properties start at)
                  romacs-agent-log-thinking-lines romacs-agent-log-thinking-width)))
    (when cutoff
      (add-text-properties (+ start cutoff) at
                           (list 'invisible romacs-agent-log--thinking-tail-invis
                                 'romacs-agent-log-thinking-tail t))
      (setf (romacs-agent-log-stream-thinking-folded stream) t))))

(defun romacs-agent-log--stream-root (kind text &optional at)
  "Stream TEXT of KIND at the transcript's end, tagged with transcript
coordinate AT when given."
  (pcase-let* ((`(,lead ,body ,trail) (romacs-agent-log--stream-split text))
               (stream (romacs-agent-log--stream-of kind))
               (held (+ (romacs-agent-log-stream-held stream) lead)))
    (if (string-empty-p body)
        (setf (romacs-agent-log-stream-held stream) held)
      (let* ((first (not (romacs-agent-log-stream-start stream)))
             (chunk (romacs-agent-log--stream-chunk kind first held body))
             (thinking (eq kind 'thinking)))
        (when at (put-text-property 0 (length chunk) 'romacs-agent-log-at at chunk))
        (when thinking
          (add-text-properties 0 (length chunk)
                               (if (romacs-agent-log-stream-thinking-folded stream)
                                   (list 'romacs-agent-log-thinking t
                                         'romacs-agent-log-thinking-tail t
                                         'invisible romacs-agent-log--thinking-tail-invis)
                                 (list 'romacs-agent-log-thinking t
                                       'invisible romacs-agent-log--thinking-preview-invis))
                               chunk))
        (when first (romacs-agent-log--stream-open stream))
        (romacs-agent-log--writing
          (save-excursion (goto-char (romacs-agent-log-stream-at stream))
                          (insert (romacs-agent-log--sealed chunk)))
          (when (and thinking (not (romacs-agent-log-stream-thinking-folded stream)))
            (romacs-agent-log--fold-thinking-stream stream)))
        (when (eq kind 'text) (romacs-agent-log-faces-soon))
        (setf (romacs-agent-log-stream-held stream) trail)))))

(defun romacs-agent-log--subagent-state (block)
  "Return or create the current text-message state for subagent BLOCK."
  (unless romacs-agent-log--subagent-msgs
    (setq romacs-agent-log--subagent-msgs (make-hash-table :test #'eq)))
  (or (gethash block romacs-agent-log--subagent-msgs)
      (puthash block (list nil 0 0 nil nil nil) romacs-agent-log--subagent-msgs)))

(defun romacs-agent-log--subagent-record (state text raw-base insert-pos rendered depth)
  "Record (RAW-BEG RAW-END BUF-BEG BUF-END) spans for RENDERED from TEXT."
  (let ((bar-len (if (zerop depth) 0 (+ (* 2 (1- depth)) (length (romacs-agent-glyph 'subagent)) 1)))
        (raw-lines nil) (buf-lines nil) (pos 0))
    (dolist (line (split-string text "\n"))
      (unless (string-blank-p line)
        (push (cons (+ raw-base pos) (+ raw-base pos (length line))) raw-lines))
      (setq pos (+ pos (length line) 1)))
    (setq raw-lines (nreverse raw-lines) pos 0)
    (dolist (line (split-string rendered "\n"))
      (when (> (length line) bar-len)
        (unless (string-blank-p (substring line bar-len))
          (push (cons (+ insert-pos pos bar-len) (+ insert-pos pos (length line))) buf-lines)))
      (setq pos (+ pos (length line) 1)))
    (setq buf-lines (nreverse buf-lines))
    (let ((spans (nth 3 state)))
      (while (and raw-lines buf-lines)
        (pcase-let* ((`(,rb . ,re) (pop raw-lines))
                     (`(,bb . ,be) (pop buf-lines))
                     (len (min (- re rb) (- be bb))))
          (when (> len 0)
            (push (list rb (+ rb len) (copy-marker bb) (copy-marker (+ bb len))) spans))))
      (setf (nth 3 state) spans
            (nth 4 state) t))))

(defun romacs-agent-log--subagent-annotate (state)
  "Sync `romacs-markdown-link-target' across STATE's spans in linear time."
  (pcase-let ((`(,chunks ,_ ,_ ,spans ,dirty ,has-link) state))
    (when (and dirty spans has-link)
      (let ((raw (apply #'concat (reverse chunks)))
            (ordered (reverse spans)))
        (save-restriction
          (widen)
          (romacs-agent-log--writing
            (pcase-dolist (`(,_ ,_ ,mb ,me) ordered)
              (let ((b (marker-position mb)) (e (marker-position me)))
                (when (and b e (< b e))
                  (remove-text-properties b e '(romacs-markdown-link-target nil)))))
            (let ((tail ordered))
              (pcase-dolist (`(,lbeg ,lend ,label ,dest) (romacs-markdown-links-in-string raw))
                (unless (string-empty-p dest)
                  (while (and tail (<= (nth 1 (car tail)) lbeg))
                    (setq tail (cdr tail)))
                  (let ((target (cons label dest))
                        (cur tail))
                    (while (and cur (< (nth 0 (car cur)) lend))
                      (pcase-let* ((`(,rb ,re ,mb ,_me) (car cur))
                                   (b (marker-position mb))
                                   (s (and b (+ b (max 0 (- lbeg rb)))))
                                   (e (and b (+ b (- (min lend re) rb)))))
                        (when (and s e (< s e))
                          (put-text-property s e 'romacs-markdown-link-target target)))
                      (setq cur (cdr cur))))))))))
      (setf (nth 4 state) nil))))

(defun romacs-agent-log--subagent-sync (&optional beg end)
  "Sync dirty in-progress subagent messages overlapping BEG..END (or all if nil)."
  (when romacs-agent-log--subagent-msgs
    (maphash (lambda (block state)
               (when (nth 4 state)
                 (let ((bstart (marker-position (romacs-agent-log-call-start block)))
                       (bunder (marker-position (romacs-agent-log-call-under block))))
                   (when (or (not (and beg end))
                             (and bstart bunder (< bstart end) (> bunder beg)))
                     (romacs-agent-log--subagent-annotate state)))))
             romacs-agent-log--subagent-msgs)))

(setq romacs-agent-log--subagent-sync-function #'romacs-agent-log--subagent-sync)

(defun romacs-agent-log--stream-under (block kind text depth)
  "Stream TEXT of KIND under BLOCK's call, DEPTH deep, in whole lines,
the rest held for what follows."
  (let ((same (eq (romacs-agent-log-call-kind block) kind)))
    (unless same (romacs-agent-log--flush block))
    (let* ((state (and (eq kind 'text) (romacs-agent-log--subagent-state block)))
           (raw-base (and state (nth 2 state))))
      (when state
        (push text (nth 0 state))
        (setf (nth 1 state) (+ (nth 1 state) (length text))
              (nth 4 state) t)
        (when (and (not (nth 5 state)) (or (string-search "[" text) (string-search "<" text)))
          (setf (nth 5 state) t)))
      (pcase-let ((`(,lines . ,rest) (romacs-agent-log--whole-lines
                                      (concat (if same (romacs-agent-log-call-held block) "") text))))
        (setf (romacs-agent-log-call-kind block) kind
              (romacs-agent-log-call-held block) rest)
        (when lines
          (when state (setf (nth 2 state) (- (nth 1 state) (length rest))))
          (romacs-agent-log--under block kind lines depth state raw-base))))))

(defun romacs-agent-log--stream (event kind text)
  "Stream TEXT, KIND `text' or `thinking', at the end, or under EVENT's
parent call."
  (pcase-let ((`(,block . ,depth) (romacs-agent-log--where event)))
    (if block (romacs-agent-log--stream-under block kind text depth)
      (romacs-agent-log--stream-root kind text (plist-get event :at)))))

(defun romacs-agent-log--put-subagent-thinking (block rendered)
  "Insert subagent thinking batch RENDERED under BLOCK, folding the whole run."
  (romacs-agent-log--ensure-thinking-display)
  (let* ((under (romacs-agent-log-call-under block))
         (before (marker-position under))
         (len (length rendered))
         (body-end (if (and (> len 0) (= (aref rendered (1- len)) ?\n)) (1- len) len)))
    (if (romacs-agent-log-call-thinking-folded block)
        (progn
          (add-text-properties 0 len (list 'romacs-agent-log-thinking t
                                           'invisible romacs-agent-log--thinking-preview-invis)
                               rendered)
          (add-text-properties 0 body-end (list 'romacs-agent-log-thinking-tail t
                                                'invisible romacs-agent-log--thinking-tail-invis)
                               rendered)
          (when (and (> before (point-min)) (get-text-property (1- before) 'romacs-agent-log-thinking))
            (romacs-agent-log--writing
              (add-text-properties (1- before) before (list 'romacs-agent-log-thinking-tail t
                                                            'invisible romacs-agent-log--thinking-tail-invis))))
          (romacs-agent-log--put rendered block))
      (unless (romacs-agent-log-call-thinking-start block)
        (setf (romacs-agent-log-call-thinking-start block) (copy-marker before)))
      (add-text-properties 0 len (list 'romacs-agent-log-thinking t
                                       'invisible romacs-agent-log--thinking-preview-invis)
                           rendered)
      (romacs-agent-log--put rendered block)
      (let* ((start (marker-position (romacs-agent-log-call-thinking-start block)))
             (after-body (1- (marker-position under)))
             (cutoff (and (< start after-body)
                          (romacs-agent-log--thinking-cutoff
                           (buffer-substring-no-properties start after-body)
                           romacs-agent-log-thinking-lines romacs-agent-log-thinking-width))))
        (when cutoff
          (romacs-agent-log--writing
            (add-text-properties (+ start cutoff) after-body
                                 (list 'romacs-agent-log-thinking-tail t
                                       'invisible romacs-agent-log--thinking-tail-invis)))
          (setf (romacs-agent-log-call-thinking-folded block) t))))))

(defun romacs-agent-log--under (block kind text depth &optional state raw-base)
  "Put TEXT, whole lines of KIND, under BLOCK, DEPTH deep."
  (unless (string-blank-p text)
    (let ((insert-pos (marker-position (romacs-agent-log-call-under block)))
          (rendered (romacs-agent-log--indent
                     (concat (propertize (replace-regexp-in-string "\n\n\n+" "\n\n" (string-trim text "\n+" "[ \t\n]+"))
                                         'face (and (eq kind 'thinking) 'romacs-agent-log-thinking))
                             "\n")
                     depth)))
      (if (eq kind 'thinking)
          (romacs-agent-log--put-subagent-thinking block rendered)
        (romacs-agent-log--put rendered block)
        (when (and state raw-base)
          (romacs-agent-log--subagent-record state text raw-base insert-pos rendered depth))))))

(defun romacs-agent-log--flush (block)
  "Put what BLOCK holds of a subagent's text under it."
  (let* ((held (romacs-agent-log-call-held block))
         (state (and romacs-agent-log--subagent-msgs (gethash block romacs-agent-log--subagent-msgs)))
         (raw-base (and state (nth 2 state))))
    (unless (string-empty-p held)
      (setf (romacs-agent-log-call-held block) "")
      (when state (setf (nth 2 state) (nth 1 state)))
      (romacs-agent-log--under block (romacs-agent-log-call-kind block) held
                               (1+ (romacs-agent-log-call-depth block)) state raw-base))
    (when state (romacs-agent-log--subagent-annotate state)))
  (romacs-agent-log--close-subagent-msg block)
  (romacs-agent-log--close-subagent-thinking block))

(defun romacs-agent-log--line (event kind text &optional face)
  "Draw TEXT, in FACE, as EVENT's entry of KIND, where EVENT goes."
  (pcase-let ((`(,at . ,depth) (romacs-agent-log--where event)))
    (if at (romacs-agent-log--flush at) (romacs-agent-log--close-stream))
    (romacs-agent-log--put (romacs-agent-log--indent
                            (romacs-agent-log--entry (if face (propertize text 'face face) text) kind event)
                            depth)
                           at)))

(defun romacs-agent-log--note (event text)
  "Draw note line TEXT for EVENT, marking it openable when EVENT has `:journal'."
  (if (plist-get event :journal)
      (romacs-agent-log--line event 'note
                              (propertize (concat "· " text)
                                          'face 'romacs-agent-log-note
                                          'romacs-agent-log-journal t))
    (romacs-agent-log--line event 'note (concat "· " text) 'romacs-agent-log-note)))

;;; Tool and task blocks

(defun romacs-agent-log--lines (text limit)
  "TEXT's first LIMIT lines, each cut to
`romacs-agent-log-output-width' columns, and how many it has:
\(SHOWN . COUNT)."
  (pcase-let ((`(,lines . ,count)
               ;; A character is a column at least: read no more of a line
               ;; than its width needs, and one more for the ellipsis.
               (romacs-agent-rows-glimpse (or text "") limit (1+ romacs-agent-log-output-width) " \t\n\r")))
    (cons (mapconcat (lambda (line) (truncate-string-to-width line romacs-agent-log-output-width nil nil (truncate-string-ellipsis)))
                     lines "\n")
          count)))

(defun romacs-agent-log--more (count limit whole)
  "What a preview of LIMIT lines of WHOLE leaves out, in the note face:
how many more lines of its COUNT, or its size when COUNT is nil (past
what the chat reads), and the key that shows all; nil when nothing is
left out."
  (when (or (not count) (> count limit))
    (propertize (concat (if count
                            (let ((n (- count limit)))
                              (format "... %d more line%s" n (if (= n 1) "" "s")))
                          (format "... %s in all" (romacs-agent-rows-size whole)))
                        (format " · %s shows all" (romacs-agent-log--key 'romacs-agent-log-open)))
                'face 'romacs-agent-log-note)))

(defconst romacs-agent-log--tool-indent "  "
  "Indent of a tool row within its turn, after any subagent bars.")

(defun romacs-agent-log--output (output face full)
  "OUTPUT under its call, its mark first, its first lines in FACE, then how
many more there are.  FULL, (INPUT . OUTPUT), is what RET on it shows."
  (pcase-let ((`(,shown . ,count) (romacs-agent-log--lines output romacs-agent-log-output-lines)))
    ;; OUTPUT may be part of what the call answered: past what the chat
    ;; reads, the answer's size, never the part's count.
    (unless (romacs-agent-rows-readable-p (cdr full)) (setq count nil))
    (let* ((more (romacs-agent-log--more count romacs-agent-log-output-lines (cdr full)))
           (prefix (concat romacs-agent-log--tool-indent "  " (romacs-agent-glyph 'output) " "))
           (hang (concat "\n" (romacs-agent-glyph-hang prefix)))
           (shown (propertize (replace-regexp-in-string "\n" hang (if (string-empty-p shown) "(no output)" shown) t t)
                              'face face))
           (shown (if (eq face 'romacs-agent-log-output) (romacs-agent-log-faces-output shown) shown))
           (text (concat (propertize prefix 'face 'romacs-agent-log-rule)
                         shown
                         (if more (concat hang more) "")
                         "\n")))
      (propertize text 'romacs-agent-log-full full))))

(defun romacs-agent-log--call-row (name input &optional failed)
  "The row of a call of tool NAME with INPUT, a table, as it starts: its
renderer's, else its name and a brief.  FAILED leaves the fallback mark off."
  (let* ((input (if (hash-table-p input) input (make-hash-table :test #'equal)))
         (renderer (romacs-agent-rows-get name))
         (row (and renderer
                   (condition-case err (funcall (plist-get renderer :row) input)
                     (error (message "The row of %s failed: %s" name (error-message-string err)) nil)))))
    (or row (concat (unless failed (concat (romacs-agent-glyph 'tool) " ")) name
                    ;; One line of it, its own description when it gives
                    ;; one: RET shows all of it.
                    (let* ((described (gethash "description" input))
                           (brief (truncate-string-to-width
                                   (car (split-string (if (stringp described) described (romacs-agent-rows--brief input)) "\n"))
                                   48 nil nil (truncate-string-ellipsis))))
                      (cond ((string-empty-p brief) "")
                            ((stringp described) (concat " " brief))
                            (t (concat "(" brief ")"))))))))

(defconst romacs-agent-log--row-chars 240
  "The most characters a call's row holds, whatever its renderer says:
RET shows the rest.")

(defun romacs-agent-log--one-line (text limit)
  "TEXT on one line, cut to LIMIT characters.
Read only a bounded prefix.  RET shows the whole text."
  (and text
       (let* ((read (min (length text) (* 2 limit)))
              (row (replace-regexp-in-string "[ \t]*[\n\r]+[ \t]*" " " (substring text 0 read) t t))
              (ellipsis (truncate-string-ellipsis)))
         (if (or (< read (length text)) (> (length row) limit))
             (concat (substring row 0 (min (length row) (- limit (length ellipsis)))) ellipsis)
           row))))

(defun romacs-agent-log--style-tool-row (row &optional failed)
  "Dim ROW while keeping the renderer's outcome faces.
Mark FAILED calls in the error face."
  (let ((text (romacs-agent-log--one-line
               (if failed (concat (romacs-agent-glyph 'denied) " " row) row)
               (- romacs-agent-log--row-chars (length romacs-agent-log--tool-indent)))))
    (add-face-text-property 0 (length text)
                            (if failed 'romacs-agent-log-tool-failed 'romacs-agent-log-tool)
                            (not failed) text)
    text))

(defun romacs-agent-log--call (name input)
  "The first line of tool NAME with INPUT, indented within the turn."
  (concat romacs-agent-log--tool-indent
          (romacs-agent-log--style-tool-row (romacs-agent-log--call-row name input))))

(defun romacs-agent-log--replace-tool-row (block row &optional failed)
  "Replace BLOCK's row text with ROW, styling it for FAILED."
  (save-excursion
    (let* ((start (romacs-agent-log-call-start block))
           (at (+ start (romacs-agent-log-call-indent block)))
           (mark (romacs-agent-log-call-mark block))
           (prefix (if mark (concat mark " ") romacs-agent-log--tool-indent))
           (body (+ at (length prefix)))
           (end (progn (goto-char at) (line-end-position))))
      (when (and (<= body end) (equal (buffer-substring-no-properties at body) prefix))
        (let ((text (romacs-agent-log--style-tool-row row failed))
              (properties (list 'romacs-agent-log-seq (get-text-property at 'romacs-agent-log-seq)
                                'romacs-agent-log-full (get-text-property at 'romacs-agent-log-full)
                                'romacs-agent-log-tool (get-text-property at 'romacs-agent-log-tool))))
          (romacs-agent-log--writing
            (goto-char body)
            (delete-region body end)
            (insert (romacs-agent-log--sealed (apply #'propertize text properties)))))))))

(defun romacs-agent-log--ended-row (block output)
  "BLOCK's row, its call ended well with OUTPUT, rewritten to say what came
of it (`romacs-agent-rows-ended'), after its mark."
  (let* ((name (romacs-agent-log-call-name block))
         (input (let ((input (romacs-agent-log-call-input block))) (if (hash-table-p input) input (make-hash-table :test #'equal))))
         (ended (condition-case err (romacs-agent-rows-ended name input (romacs-agent-log--call-row name input) output)
                  (error (message "The row of %s failed: %s" name (error-message-string err)) nil))))
    (when ended (romacs-agent-log--replace-tool-row block ended))))

(defun romacs-agent-log--failure (output)
  "A failed call's OUTPUT as its error says it, normalized by its driver."
  (let* ((text (or output ""))
         (cleaner (and romacs-agent-log--session
                       (romacs-agent--harness-get romacs-agent-log--session :tool-error))))
    (string-trim (if cleaner (funcall cleaner text) text))))

(defun romacs-agent-log--failed-text (output full)
  "What goes under a call that failed with OUTPUT: why, RET showing FULL.
Anything else, a command's output or a subagent's report, is RET away:
a call that ended well is its row (while a command runs, its last lines
show)."
  (romacs-agent-log--output (romacs-agent-log--failure (romacs-agent-rows-clip output)) 'romacs-agent-log-denied full))

(defun romacs-agent-log--live (block text)
  "BLOCK's output streamed so far grows by TEXT: its last lines show under
its call, in place of those shown before."
  (let* ((streamed (concat (romacs-agent-log-call-streamed block) text))
         (streamed (substring streamed (max 0 (- (length streamed) 65536))))
         (count (+ (romacs-agent-log-call-count block) (cl-count ?\n text)))
         ;; Lines whole and the one under way.
         (total (+ count (if (string-suffix-p "\n" streamed) 0 1)))
         (shown (last (let ((lines (split-string streamed "\n")))
                        ;; The empty piece after a final newline is no line.
                        (if (string-suffix-p "\n" streamed) (butlast lines) lines))
                      romacs-agent-log-output-lines))
         (prefix (concat romacs-agent-log--tool-indent "  " (romacs-agent-glyph 'running) " "))
         (hang (romacs-agent-glyph-hang prefix))
         (under (romacs-agent-log-call-under block))
         (live (or (romacs-agent-log-call-live block) (copy-marker under))))
    (setf (romacs-agent-log-call-streamed block) streamed
          (romacs-agent-log-call-live block) live
          (romacs-agent-log-call-count block) count)
    (romacs-agent-log--writing (delete-region live under))
    (romacs-agent-log--put (romacs-agent-log--indent
                            (concat (propertize (concat prefix
                                                        (if (> total (length shown))
                                                            (format "running: %d lines so far, the last %d\n" total (length shown))
                                                          (format "running: %d line%s so far\n" total (if (= total 1) "" "s"))))
                                                'face 'romacs-agent-log-note)
                                    (propertize (concat hang (string-join shown (concat "\n" hang)) "\n") 'face 'romacs-agent-log-output))
                            (romacs-agent-log-call-depth block))
                           block)))

(defun romacs-agent-log--tool (event)
  "Draw tool EVENT: its call as it starts, its output under it as it ends."
  (pcase (plist-get event :state)
    ('started (romacs-agent-log--tool-started event))
    ((or 'completed 'failed)
     (let ((block (romacs-agent-log--block (plist-get event :id))))
       (when (equal (plist-get event :id) romacs-agent-log--current) (setq romacs-agent-log--current nil))
       (if (and block (not (romacs-agent-log-call-ended block)))
           (romacs-agent-log--tool-ended block event)
         (romacs-agent-log--tool-unseen event))))))

(defun romacs-agent-log--tool-started (event)
  "Draw EVENT's call as it starts, open for what comes under it."
  (pcase-let ((`(,parent . ,depth) (romacs-agent-log--where event)))
    (if parent (romacs-agent-log--flush parent) (romacs-agent-log--close-stream))
    (let* ((id (plist-get event :id))
           (input (plist-get event :input))
           (name (romacs-agent-rows-name (plist-get event :name)))
           (place (lambda () (copy-marker (if parent (romacs-agent-log-call-under parent) romacs-agent-log--end))))
           (start (funcall place)))
      (romacs-agent-log--put (romacs-agent-log--indent
                              (propertize (romacs-agent-log--entry (romacs-agent-log--call name input) 'tool event)
                                          'romacs-agent-log-full (list input) 'romacs-agent-log-tool name)
                              depth)
                             parent)
      ;; Its row in place: what an earlier call puts after it, at the
      ;; same place, goes before it.
      (set-marker-insertion-type start t)
      (when (zerop depth) (setq romacs-agent-log--current id))
      (unless romacs-agent-log--blocks (setq romacs-agent-log--blocks (make-hash-table :test #'equal)))
      (puthash id (romacs-agent-log-call--make :id id :name name :input input :depth depth
                                               :parent (and parent (romacs-agent-log-call-id parent))
                                               :start start :under (funcall place)
                                               :indent (1- (length (romacs-agent-log--indent "x" depth))))
               romacs-agent-log--blocks)
      (when-let* ((subagent (romacs-agent-ui--subagent-meta romacs-agent-log--session event)))
        (unless romacs-agent-log--subagents
          (setq romacs-agent-log--subagents (make-hash-table :test #'equal)))
        (puthash id subagent romacs-agent-log--subagents))
      (when-let* ((early (alist-get id romacs-agent-log--early nil nil #'equal)))
        (setf (alist-get id romacs-agent-log--early nil t #'equal) nil)
        (romacs-agent-log--live (romacs-agent-log--block id) early)))))

(defun romacs-agent-log--goes-on-p (block)
  "Whether BLOCK's call stays open as it ends: work its harness runs under
it (a subagent, a command in the background) goes on."
  (and (or (romacs-agent-log--block-subagent block)
           (romacs-agent-log-call-task block))
       (not (romacs-agent-log-call-task-ended block))))

(defun romacs-agent-log--tool-ended (block event)
  "Draw BLOCK's call ended, as EVENT says: its row says what came of it,
RET on it shows all."
  (let ((output (or (plist-get event :output) ""))
        (failed (eq (plist-get event :state) 'failed))
        (start (romacs-agent-log-call-start block)))
    (romacs-agent-log--flush block)
    ;; What streamed as it ran gives way to the whole output.
    (when-let* ((live (romacs-agent-log-call-live block)))
      (romacs-agent-log--writing (delete-region live (romacs-agent-log-call-under block)))
      (set-marker live nil))
    ;; Some calls fill their input in only as they end.
    (when-let* ((input (plist-get event :input))) (setf (romacs-agent-log-call-input block) input))
    (let ((full (cons (romacs-agent-log-call-input block) output)))
      (romacs-agent-log--writing
        (put-text-property start (save-excursion (goto-char start) (line-end-position)) 'romacs-agent-log-full full))
      (if failed
          (progn
            (romacs-agent-log--replace-tool-row
             block (romacs-agent-log--call-row (romacs-agent-log-call-name block) (car full) t) t)
            (romacs-agent-log--put (romacs-agent-log--indent (romacs-agent-log--failed-text output full)
                                                             (romacs-agent-log-call-depth block))
                                   block))
        (romacs-agent-log--ended-row block output)))
    (if (romacs-agent-log--goes-on-p block)
        (setf (romacs-agent-log-call-ended block) t)
      (romacs-agent-log--close-block block))))

(defun romacs-agent-log--unseen-row (name output failed)
  "The row of a call of NAME never drawn, ended with OUTPUT, FAILED or not."
  (let ((row (if failed (format "%s failed" name)
               (or (plist-get (romacs-agent-rows-texts name nil output) :ended)
                   (concat (romacs-agent-glyph 'tool) " " name " ended" (romacs-agent-rows-outcome output))))))
    (concat romacs-agent-log--tool-indent
            (romacs-agent-log--style-tool-row row failed))))

(defun romacs-agent-log--tool-unseen (event)
  "Draw EVENT's call, ended but never drawn (it ended after the turn, or
before this chat's first record): at the end, with its output."
  (romacs-agent-log--close-stream)
  (let* ((output (or (plist-get event :output) ""))
         (failed (eq (plist-get event :state) 'failed))
         (full (cons nil output)))
    (romacs-agent-log--put
     (propertize (concat (romacs-agent-log--entry
                          (romacs-agent-log--unseen-row (romacs-agent-rows-name (plist-get event :name)) output failed)
                          'tool event)
                         (if failed (romacs-agent-log--failed-text output full) ""))
                 'romacs-agent-log-full full))))

(defun romacs-agent-log--task-block (event)
  "The call EVENT, a task's, is under: by its tool's id, else its task's."
  (or (romacs-agent-log--block (plist-get event :id))
      (when-let* ((task (plist-get event :task)) (blocks romacs-agent-log--blocks))
        (catch 'found
          (maphash (lambda (_ block) (when (equal (romacs-agent-log-call-task block) task) (throw 'found block))) blocks)
          nil))))

(defun romacs-agent-log--task-text (event block subagent)
  "What task EVENT says in the transcript under BLOCK, its call, if any.
SUBAGENT progress belongs to the live view."
  (let ((state (plist-get event :state)))
    (pcase state
      ('backgrounded "moved to the background")
      ('progress (let ((activity (plist-get event :activity)))
                   (and activity (not subagent)
                        (not (and block (equal activity (romacs-agent-log-call-activity block))))
                        (format "now: %s" activity))))
      ;; Its summary, but a subagent's: its call's output, drawn, is its report.
      ((or 'completed 'failed 'stopped)
       (unless (and subagent (not block) (not (plist-get event :summary)))
         (concat (symbol-name state)
                 (when-let* ((summary (and (not (and subagent block (romacs-agent-log-call-ended block)))
                                           (plist-get event :summary))))
                   (concat ": " summary))))))))

(defun romacs-agent-log--task (session event)
  "Draw SESSION's task EVENT, what work under a call says
of itself, under that call; with its call gone, at the end.  Its work
over, a call already ended closes; one still running closes as it ends."
  (let* ((block (romacs-agent-log--task-block event))
         (state (plist-get event :state))
         (subagent (or (plist-get event :subagent)
                       (and block (romacs-agent-log--block-subagent block))
                       (plist-get (romacs-agent-ui-worker session (plist-get event :id)) :subagent)))
         (text (romacs-agent-log--task-text event block subagent)))
    (when block
      (when (and text (eq state 'progress)) (setf (romacs-agent-log-call-activity block) (plist-get event :activity)))
      (when (and (eq state 'started) (plist-get event :task)) (setf (romacs-agent-log-call-task block) (plist-get event :task))))
    (cond ((not text))
          ((not block) (romacs-agent-log--note event (concat (if subagent "subagent " "task ") text)))
          (t (romacs-agent-log--flush block)
             (romacs-agent-log--put (romacs-agent-log--indent (propertize (concat "· " text "\n") 'face 'romacs-agent-log-note)
                                                              (1+ (romacs-agent-log-call-depth block)))
                                    block)))
    (when (and block (memq state '(completed failed stopped)))
      (if (romacs-agent-log-call-ended block)
          (romacs-agent-log--close-block block)
        (setf (romacs-agent-log-call-task-ended block) t)))))

(defun romacs-agent-log--tool-output (event)
  "Draw EVENT, output a call streams as it runs, under its call; before
its call (Codex's first line can be), held for it, its last 64K, until
its turn ends."
  (when-let* ((text (plist-get event :text)))
    (if-let* ((block (romacs-agent-log--block (plist-get event :id))))
        (romacs-agent-log--live block text)
      (let* ((id (plist-get event :id))
             (held (concat (alist-get id romacs-agent-log--early nil nil #'equal) text)))
        (setf (alist-get id romacs-agent-log--early nil nil #'equal)
              (substring held (max 0 (- (length held) 65536))))))))

(provide 'romacs-agent-log-blocks)
;;; romacs-agent-log-blocks.el ends here
