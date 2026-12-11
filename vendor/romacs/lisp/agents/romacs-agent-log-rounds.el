;;; romacs-agent-log-rounds.el --- An agent chat's rounds, told at a glance  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; A chat (romacs-agent-log.el) is a run of rounds: a message, and all
;; the agent did in answer.  Who each block is reads by shape and colour,
;; before any word:
;;
;; - the user's message opens a round: its lines behind a thick bar in
;;   the colour that means the user everywhere (`romacs-working-waiting',
;;   what waits on them on the board);
;; - a message from elsewhere (another session's, a delegated task's
;;   result, a background task's notice) opens one too, but is not the
;;   user: quoted behind a bar from its head, ← and whom it is from, to
;;   its first lines, dim, a blank line after;
;; - the agent's work keeps its rows; its reply is the text as it is.
;; A round opens after a blank line more than its parts have between
;; them: air, not a rule.  A rule, a surface or a hairline would each be
;; another face run on every line they mark, and each run costs every
;; redraw of the chat (romacs#377).
;; When a round ends, the agent's words before its last are dimmed: its
;; answer stands out by what recedes, as in T3 Code's timeline (design:
;; the chat lane's rounds-design.md).

;;; Code:

(require 'cl-lib)
(require 'romacs-agent-log)
(require 'romacs-agent-glyphs)
(require 'romacs-markdown)
(require 'romacs-markdown-links)

(defface romacs-agent-log-you-bar '((t :inherit romacs-working-waiting))
  "The bar the user's messages stand behind: the colour that means the
user, what waits on them, on every view of agents.")
(defface romacs-agent-log-other-mark '((t :inherit romacs-working-running))
  "The mark of what came from elsewhere, and the bar it is quoted behind:
the theme's colour for work.")
(defface romacs-agent-log-other '((t :inherit romacs-agent-log-note))
  "The text of what came from elsewhere: dim, never the user's or the
agent's own.")
(defface romacs-agent-log-other-head '((t :inherit romacs-working-running :weight bold))
  "Whom a message from elsewhere is from: the theme's colour for work.")

(defcustom romacs-agent-log-rounds-other-lines 2
  "How many lines of a message from elsewhere show; RET shows all."
  :type 'natnum
  :group 'romacs-agent)


(defun romacs-agent-log-rounds--you-line (line)
  "LINE of the user's message behind its bar, in two runs: its bar, and
its words in the prompt's face, its mark's too (a note keeps its own).
Each run is a face realized and a run shaped on every redraw of the
chat (romacs#377): the fewer, the cheaper."
  (let ((line (copy-sequence line)) (at 0) (end (length line)))
    (while (< at end)
      (let ((next (next-single-property-change at 'face line end)))
        (unless (eq (get-text-property at 'face line) 'romacs-agent-log-note)
          (put-text-property at next 'face 'romacs-agent-log-prompt line))
        (setq at next)))
    (concat (propertize (concat (romacs-agent-glyph 'you-bar) " ") 'face 'romacs-agent-log-you-bar 'romacs-agent-decor t) line)))

(defun romacs-agent-log-rounds-you (text)
  "TEXT, the user's message as a chat draws it, as its round's opener:
each of its lines behind its bar, a blank line more before it than
between a round's parts, the air a round begins with.  The round
before it ends."
  (romacs-agent-log-rounds-end)
  (let* ((text (string-trim-right text "\n"))
         (first (or (string-match "[^\n]" text) 0))
         (text (concat (romacs-agent-log-rounds--air)
                       (substring text 0 first)
                       ;; Blank lines between its own too: its bar runs on.
                       (mapconcat #'romacs-agent-log-rounds--you-line (split-string (substring text first) "\n") "\n")
                       "\n")))
    (put-text-property 0 1 'romacs-agent-log-round t text)
    (concat text "\n")))

(defun romacs-agent-log-rounds--air ()
  "The blank line more a round opens after, unless the transcript is
empty: rounds read apart as the chat scrolls, with no rule drawn."
  (if (<= romacs-agent-log--end (1+ (point-min))) "" "\n"))

(defun romacs-agent-log-rounds--words (text width)
  "TEXT in WIDTH columns, cut at a word's end before an ellipsis, never
inside one (unless its first word is longer)."
  (if (<= (string-width text) width) text
    (let* ((ellipsis (truncate-string-ellipsis))
           (cut (truncate-string-to-width text (- width (string-width ellipsis))))
           ;; Cut inside a word: back to the end of the one before.
           (word (and (< (length cut) (length text)) (not (memq (aref text (length cut)) '(?\s ?\t)))
                      (string-match "[ \t]+[^ \t]*\\'" cut))))
      ;; Ends as a word does: no lone operator or separator before the
      ;; ellipsis (one a word ends with, as C++'s, stays).
      (concat (string-trim-right (if (and word (> word 0)) (substring cut 0 word) cut)
                                 "\\(?:[ \t]+[^[:alnum:] \t]+\\)*[ \t:,;·]*")
              ellipsis))))

(defun romacs-agent-log-rounds--head (incoming)
  "INCOMING's head: a mark, whom it is from, and its state."
  (let ((state (plist-get incoming :state)))
    (concat (propertize (concat (romacs-agent-glyph 'from) " ") 'face 'romacs-agent-log-other-mark)
            ;; Whom it is from, a session's title as long as a name.
            (propertize (romacs-agent-log-rounds--words (or (plist-get incoming :from) "elsewhere") 60)
                        'face 'romacs-agent-log-other-head)
            (if (and state (not (string-empty-p state)))
                (propertize (concat " · " state) 'face 'romacs-agent-log-other)
              ""))))

(defun romacs-agent-log-rounds--other-bar ()
  "The bar what came from elsewhere is quoted behind."
  (propertize (concat (romacs-agent-glyph 'other-bar) " ") 'face 'romacs-agent-log-other-mark 'romacs-agent-decor t))

(defun romacs-agent-log-rounds--quote (incoming width &optional depth)
  "INCOMING's text quoted behind its bar, its lines WIDTH wide: the first
that say something, as they read rendered, in their Markdown faces
dimmed over them (not the user's or the agent's own words); whatever it
leaves out, lines or the ends of lines, RET shows.  DEPTH is the
subagent nesting depth (default 0) recorded for live refreshes."
  (let* ((bar (romacs-agent-log-rounds--other-bar))
         (body (string-trim (or (plist-get incoming :text) "")))
         (has-links (and (or (string-search "[" body) (string-search "<" body))
                         (romacs-markdown-links-in-string body)))
         ;; Read as one document (a span or a fence across its lines),
         ;; rendering its first part while resolving definitions across all of BODY.
         (plain (if has-links
                    (romacs-markdown-plain-string-with-links body 4096)
                  (romacs-markdown-plain-string (substring body 0 (min (length body) 4096)))))
         (lines (split-string plain "\n" t "[ \t]*"))
         (shown (seq-take lines romacs-agent-log-rounds-other-lines))
         ;; How many lines it leaves out, when all of it was read.
         (more (and (<= (length body) 4096) (- (length lines) (length shown)))))
    (let ((rendered
           (concat (mapconcat (lambda (line)
                                (let ((line (truncate-string-to-width line width nil nil (truncate-string-ellipsis))))
                                  ;; Before its faces: the dim colour wins, they
                                  ;; keep their weight and slant.
                                  (add-face-text-property 0 (length line) 'romacs-agent-log-other nil line)
                                  (concat bar line)))
                              shown "\n")
                   (if (or (not more) (> more 0) (seq-some (lambda (line) (> (string-width line) width)) shown))
                       (concat "\n" bar
                               (propertize (concat (if (and more (> more 0)) (format "... %d more line%s · " more (if (= more 1) "" "s")) "... ")
                                                   (romacs-agent-log--key 'romacs-agent-log-open) " shows all")
                                           'face 'romacs-agent-log-note))
                     ""))))
      (if has-links
          (propertize rendered 'romacs-agent-log-rounds-quote
                      (list body width romacs-markdown-link-descriptive (or depth 0)))
        rendered))))

(defconst romacs-agent-log-rounds--quote-owned
  '(face invisible display fontified composition romacs-agent-decor
         romacs-agent-log-rounds-quote romacs-markdown-link-target
         romacs-agent-log-entry romacs-agent-log-round
         read-only front-sticky rear-nonsticky keymap)
  "Properties owned by a rendered incoming-message preview quote.")

(defun romacs-agent-log-rounds--replace-quote (beg end fresh)
  "Replace BEG..END with FRESH via diff so point and markers stay in place."
  (romacs-agent-log--writing
    (let ((inhibit-quit t))
      (replace-region-contents beg end fresh)
      (let ((at 0))
        (while (< at (length fresh))
          (let ((next (next-property-change at fresh (length fresh))))
            (set-text-properties (+ beg at) (+ beg next) (text-properties-at at fresh))
            (setq at next)))))))

(defun romacs-agent-log-rounds-refresh ()
  "Re-render incoming-message previews after link display changes."
  (when romacs-agent-log--end
    (save-restriction
      (widen)
      (let ((at (point-min)))
        (while (and (< at romacs-agent-log--end)
                    (setq at (text-property-not-all at romacs-agent-log--end 'romacs-agent-log-rounds-quote nil)))
          (let* ((end (next-single-property-change at 'romacs-agent-log-rounds-quote nil romacs-agent-log--end))
                 (info (get-text-property at 'romacs-agent-log-rounds-quote)))
            (if (eq (nth 2 info) romacs-markdown-link-descriptive)
                (setq at end)
              (let* ((sample (or (text-property-not-all at end 'romacs-agent-decor nil) at))
                     (outer (cl-loop for (k v) on (text-properties-at sample) by #'cddr
                                     unless (memq k romacs-agent-log-rounds--quote-owned)
                                     append (list k v)))
                     (dimmed (or (plist-get outer 'romacs-agent-log-dimmed)
                                 (get-text-property at 'romacs-agent-log-dimmed)))
                     (depth (or (nth 3 info) 0))
                     (fresh (romacs-agent-log-rounds--quote (list :text (nth 0 info)) (nth 1 info) depth)))
                (cl-remf outer 'romacs-agent-log-dimmed)
                (add-text-properties 0 (length fresh) outer fresh)
                (setq fresh (romacs-agent-log--indent fresh depth))
                (when dimmed
                  (add-face-text-property 0 (length fresh) 'romacs-agent-log-note nil fresh)
                  (put-text-property 0 (length fresh) 'romacs-agent-log-dimmed t fresh))
                (setq fresh (romacs-agent-log--sealed (romacs-agent-log--shared-faces fresh)))
                (romacs-agent-log-rounds--replace-quote at end fresh)
                (setq at (+ at (length fresh)))))))))))

(defun romacs-agent-log-rounds-incoming (event incoming)
  "Draw INCOMING, from EVENT, a message from elsewhere: a round of its own,
not the user's; its first lines dim, RET shows all.  Under a subagent's
call it is that call's, in its lines; else it opens a round, the one
before it ended, after the air every round begins with."
  (pcase-let* ((`(,parent . ,depth) (romacs-agent-log--where event))
               (bar (romacs-agent-log-rounds--other-bar))
               ;; One blank line before it: an arrival before ends in its own.
               (text (concat (if (and (not parent) (romacs-agent-log--blank-p)) "" "\n")
                             bar (romacs-agent-log-rounds--head incoming) "\n"
                             ;; A row's room less its bar and a subagent's indentation.
                             (romacs-agent-log-rounds--quote incoming (- romacs-agent-log-output-width (string-width bar) (romacs-agent-log--indent-width depth)) depth)
                             (if parent "\n" "\n\n"))))
    (unless parent
      (romacs-agent-log-rounds-end)
      (setq text (concat (romacs-agent-log-rounds--air) text)))
    (let ((text (propertize (romacs-agent-log--shared-faces text)
                            'romacs-agent-log-full (cons nil (or (plist-get incoming :full)
                                                                 (string-trim (or (plist-get incoming :text) "")))))))
      (unless parent (put-text-property 0 1 'romacs-agent-log-round t text))
      ;; A journaled input's turn: diff and rollback read it.
      (when-let* ((request (plist-get event :request)))
        (setq text (propertize text 'romacs-agent-log-turn request)))
      (romacs-agent-log--line event 'arrival text))))

(defun romacs-agent-log-rounds--start ()
  "Where the round now ending began: its top-level opener, else the start."
  (let ((at romacs-agent-log--end) (found nil))
    (while (and (not found) (setq at (previous-single-property-change at 'romacs-agent-log-round nil (point-min)))
                (> at (point-min)))
      (when (get-text-property at 'romacs-agent-log-round) (setq found at)))
    (or found (and (get-text-property (point-min) 'romacs-agent-log-round) (point-min)) (point-min))))

(defun romacs-agent-log-rounds--ends-turn-p (at)
  "Whether the entry at AT ends a turn's words: a turn rule, or an arrival
that opened a round (one under a subagent's call is that call's)."
  (pcase (get-text-property at 'romacs-agent-log-entry)
    ('turn t)
    ('arrival (and (get-text-property at 'romacs-agent-log-round) t))))

(defun romacs-agent-log-rounds--turn-start (round)
  "Where the turn that ROUND's start falls in began: after the last turn
rule or arrival before ROUND, else at the transcript's start.  A prompt
sent while a turn runs opens a round inside that turn: its words before
the prompt are the turn's too."
  (let ((at round) (found nil))
    (while (and (not found) (> at (point-min))
                (setq at (previous-single-property-change at 'romacs-agent-log-entry nil (point-min))))
      (when (romacs-agent-log-rounds--ends-turn-p at)
        (setq found (next-single-property-change at 'romacs-agent-log-entry nil romacs-agent-log--end))))
    (if found (min found round) (point-min))))

(defun romacs-agent-log-rounds--turns (start)
  "The text entries from START to the transcript's end, grouped by turn: a
list, oldest first, of each turn's entry starts.  A turn ends at its rule
\(the `turn' entry) or where something from elsewhere arrived (an
`arrival'): the agent's words after it answer that."
  (let ((turns nil) (texts nil) (at start))
    (while (setq at (text-property-not-all at romacs-agent-log--end 'romacs-agent-log-entry nil))
      (cond ((eq (get-text-property at 'romacs-agent-log-entry) 'text) (push at texts))
            ((romacs-agent-log-rounds--ends-turn-p at) (when texts (push (nreverse texts) turns)) (setq texts nil)))
      (setq at (1+ at)))
    (nreverse (if texts (cons (nreverse texts) turns) turns))))

(defun romacs-agent-log-rounds-end ()
  "The round ending: in each of its turns, from the start of the turn it
opened in, the agent's words before its last recede, so each answer
stands out.  Faces only: no text moves."
  (romacs-agent-log--writing
    (dolist (turn (romacs-agent-log-rounds--turns
                   (romacs-agent-log-rounds--turn-start (romacs-agent-log-rounds--start))))
      (dolist (start (butlast turn))
        ;; An entry is marked at its first character: it runs to the next's.
        ;; Receded once: a round ends at its turn's end and again as the
        ;; next opens.
        (unless (memq 'romacs-agent-log-other (ensure-list (get-text-property start 'face)))
          (add-face-text-property start (or (text-property-not-all (1+ start) romacs-agent-log--end 'romacs-agent-log-entry nil)
                                            romacs-agent-log--end)
                                  'romacs-agent-log-other))))))

(provide 'romacs-agent-log-rounds)
;;; romacs-agent-log-rounds.el ends here
