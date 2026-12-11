;;; romacs-search-set.el --- The matches of a search, as a value  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; A set holds the positions of a query's matches in one buffer's
;; accessible text: no strings, no markers, no overlays.  It is found a
;; slice at a time (`romacs-search-set-scan'), from an anchor to the end
;; and then from the start to the anchor, which is the order repeated
;; `isearch-repeat-forward' visits them in.
;;
;; A match's INDEX counts from the anchor: 0 is the first match at or
;; after it, -1 the last one before it.  What lies before the anchor is
;; indexed once all of it is found, since only then is its end known.
;;
;; A set may narrow another: its matches are the other's whose rows hold
;; every term of a string (`romacs-search-set-narrow').

;;; Code:

(require 'cl-lib)

(cl-defstruct (romacs-search-run (:copier nil))
  "Matches found in one direction of reading, in order of position.
CHUNKS holds vectors of `romacs-search-run--size' matches, each its start
and its end: growing copies no match."
  (chunks (make-vector 16 nil)) (count 0))

(defconst romacs-search-run--size 1024 "How many matches a chunk holds.")

(cl-defstruct (romacs-search-set (:copier nil))
  "The matches of QUERY in BUFFER, read from ANCHOR; see the Commentary."
  buffer query anchor begv zv tick
  (after (make-romacs-search-run)) (before (make-romacs-search-run))
  ;; Where reading goes on: (PHASE . POSITION), PHASE `after', `before' or nil once read.
  (cursor nil)
  ;; A narrowed set's parent, its terms, and how many of the parent's it has read.
  parent terms (read-after 0) (read-before 0))

(defun romacs-search-run--add (run start end)
  "Add the match from START to END to RUN."
  (let* ((n (romacs-search-run-count run))
         (chunk (/ n romacs-search-run--size)) (at (* 2 (% n romacs-search-run--size))))
    (when (= at 0)
      (when (= chunk (length (romacs-search-run-chunks run)))
        (setf (romacs-search-run-chunks run)
              (vconcat (romacs-search-run-chunks run) (make-vector chunk nil))))
      (aset (romacs-search-run-chunks run) chunk (make-vector (* 2 romacs-search-run--size) 0)))
    (let ((vector (aref (romacs-search-run-chunks run) chunk)))
      (aset vector at start)
      (aset vector (1+ at) end))
    (setf (romacs-search-run-count run) (1+ n))))

(defun romacs-search-run--start (run n)
  "Where RUN's match N starts."
  (aref (aref (romacs-search-run-chunks run) (/ n romacs-search-run--size))
        (* 2 (% n romacs-search-run--size))))

(defun romacs-search-run--end (run n)
  "Where RUN's match N ends."
  (aref (aref (romacs-search-run-chunks run) (/ n romacs-search-run--size))
        (1+ (* 2 (% n romacs-search-run--size)))))

(defun romacs-search-run--find (run start)
  "The place in RUN of the first match at or after START, its count if none."
  (let ((low 0) (high (romacs-search-run-count run)))
    (while (< low high)
      (let ((middle (/ (+ low high) 2)))
        (if (< (romacs-search-run--start run middle) start) (setq low (1+ middle)) (setq high middle))))
    low))

;;; Queries

(defun romacs-search-query (lax)
  "The query of the search Isearch is making, as a plist.
LAX says its words may be half typed, as `isearch--lax-regexp-function-p'
has it of the search that found the current match."
  (list :string isearch-string :function isearch-regexp-function :lax lax
        :regexp (cond ((functionp isearch-regexp-function)
                       (funcall isearch-regexp-function isearch-string lax))
                      (isearch-regexp-function (word-search-regexp isearch-string lax))
                      (isearch-regexp isearch-string)
                      (t (regexp-quote isearch-string)))
        :spaces (and (if isearch-regexp isearch-regexp-lax-whitespace isearch-lax-whitespace)
                     search-whitespace-regexp)
        :fold (and isearch-case-fold-search t)
        :invisible (if (eq isearch-invisible 'open) 'can-be-opened isearch-invisible)
        :predicate isearch-filter-predicate))

(defun romacs-search-query-function (query)
  "What `isearch-search-fun-function' returns to search for QUERY itself."
  (lambda (_string &optional bound noerror count)
    (let ((search-spaces-regexp (plist-get query :spaces)))
      (funcall (if isearch-forward #'re-search-forward #'re-search-backward)
               (plist-get query :regexp) bound noerror count))))

(defun romacs-search-set-make (query anchor)
  "The set of QUERY's matches in the current buffer, read from ANCHOR."
  (make-romacs-search-set :buffer (current-buffer) :query query :anchor anchor
                          :begv (point-min) :zv (point-max) :tick (buffer-chars-modified-tick)
                          :cursor (cons 'after anchor)))

(defun romacs-search-set-narrow (set terms)
  "The matches of SET whose lines hold TERMS, as `romacs-search-row-p' reads it."
  (make-romacs-search-set :buffer (romacs-search-set-buffer set) :query (romacs-search-set-query set)
                          :anchor (romacs-search-set-anchor set) :begv (romacs-search-set-begv set)
                          :zv (romacs-search-set-zv set) :tick (romacs-search-set-tick set)
                          :parent set :terms (split-string terms " +" t)))

(defun romacs-search-set-current-p (set)
  "Whether SET still holds for its buffer's text and restriction."
  (and (buffer-live-p (romacs-search-set-buffer set))
       (with-current-buffer (romacs-search-set-buffer set)
         (and (= (romacs-search-set-tick set) (buffer-chars-modified-tick))
              (= (romacs-search-set-begv set) (point-min))
              (= (romacs-search-set-zv set) (point-max))))))

;;; Reading

(defun romacs-search-set-done-p (set)
  "Whether every match of SET is found."
  (if-let* ((parent (romacs-search-set-parent set)))
      (and (romacs-search-set-done-p parent)
           (= (romacs-search-set-read-after set) (romacs-search-run-count (romacs-search-set-after parent)))
           (= (romacs-search-set-read-before set) (romacs-search-run-count (romacs-search-set-before parent))))
    (null (romacs-search-set-cursor set))))

;; A read is cut short by input or C-g anywhere in a long search, and goes
;; on from its cursor: a match and the cursor after it are one step.

(defconst romacs-search-set--batch 16
  "How many matches are read between looks at the clock and for input.")

(defun romacs-search-set--read (set)
  "Find SET's next few matches, in the current buffer, or end a phase."
  (let* ((query (romacs-search-set-query set))
         (regexp (plist-get query :regexp))
         (predicate (plist-get query :predicate))
         (search-invisible (plist-get query :invisible))
         (isearch-hidden nil)
         (phase (car (romacs-search-set-cursor set)))
         (after (eq phase 'after))
         (anchor (romacs-search-set-anchor set))
         (zv (romacs-search-set-zv set))
         (run (if after (romacs-search-set-after set) (romacs-search-set-before set)))
         (left romacs-search-set--batch)
         start end)
    (goto-char (cdr (romacs-search-set-cursor set)))
    (while (> left 0)
      (if (and (re-search-forward regexp nil t)
               (or after (< (match-beginning 0) anchor)))
          (let ((taken (progn (setq start (match-beginning 0) end (match-end 0))
                              (funcall predicate start end)))
                (inhibit-quit t))
            (when taken (romacs-search-run--add run start end))
            (setq left (1- left))
            (if (or (< start end) (< end zv))
                (progn (goto-char (if (< start end) end (1+ end)))
                       (setf (romacs-search-set-cursor set) (cons phase (point))))
              (setf (romacs-search-set-cursor set) (romacs-search-set--next-phase set phase))
              (setq left 0)))
        (setf (romacs-search-set-cursor set) (romacs-search-set--next-phase set phase))
        (setq left 0)))))

(defun romacs-search-set--next-phase (set phase)
  "The cursor SET reads on from once PHASE is over."
  (and (eq phase 'after) (> (romacs-search-set-anchor set) (romacs-search-set-begv set))
       (cons 'before (romacs-search-set-begv set))))

(defun romacs-search-row-p (terms position)
  "Whether POSITION's line holds each of TERMS, ignoring case where a
term has no capital; a term after ! must not be there."
  (save-excursion
    (goto-char position)
    (let ((end (pos-eol)) (start (pos-bol)) (search-spaces-regexp nil))
      (cl-every (lambda (term)
                  (let* ((absent (and (> (length term) 1) (eq (aref term 0) ?!)))
                         (text (if absent (substring term 1) term))
                         (case-fold-search (isearch-no-upper-case-p text nil)))
                    (goto-char start)
                    (xor absent (and (search-forward text end t) t))))
                terms))))

(defun romacs-search-set--filter (set)
  "Read the next few matches of SET's parent that are found."
  (let* ((parent (romacs-search-set-parent set))
         (after (< (romacs-search-set-read-after set)
                   (romacs-search-run-count (romacs-search-set-after parent))))
         (from (if after (romacs-search-set-after parent) (romacs-search-set-before parent)))
         (to (if after (romacs-search-set-after set) (romacs-search-set-before set)))
         (at (if after (romacs-search-set-read-after set) (romacs-search-set-read-before set)))
         (end (min (romacs-search-run-count from) (+ at romacs-search-set--batch))))
    (while (< at end)
      (let* ((start (romacs-search-run--start from at))
             (taken (romacs-search-row-p (romacs-search-set-terms set) start))
             (inhibit-quit t))
        (when taken (romacs-search-run--add to start (romacs-search-run--end from at)))
        (setq at (1+ at))
        (if after (setf (romacs-search-set-read-after set) at)
          (setf (romacs-search-set-read-before set) at))))))

(defun romacs-search-set--filter-p (set)
  "Whether SET's parent has found a match SET has not read."
  (let ((parent (romacs-search-set-parent set)))
    (or (< (romacs-search-set-read-after set) (romacs-search-run-count (romacs-search-set-after parent)))
        (< (romacs-search-set-read-before set) (romacs-search-run-count (romacs-search-set-before parent))))))

(defun romacs-search-set--root (set)
  "The set SET narrows, through any between them, or SET itself."
  (while (romacs-search-set-parent set) (setq set (romacs-search-set-parent set)))
  set)

(defun romacs-search-set-scan (set &optional seconds enough)
  "Find more of SET's matches for SECONDS, or all of them if nil.
Stop early once ENOUGH, called with no argument, says so, or, given
SECONDS, as soon as input waits.  Return whether all are found."
  (when (buffer-live-p (romacs-search-set-buffer set))
    (with-current-buffer (romacs-search-set-buffer set)
      (save-excursion
        (save-match-data
          (let* ((root (romacs-search-set--root set))
                 (case-fold-search (plist-get (romacs-search-set-query root) :fold))
                 (search-spaces-regexp (plist-get (romacs-search-set-query root) :spaces))
                 (until (and seconds (+ (float-time) seconds))))
            (cl-flet ((scan ()
                        (while (not (or (romacs-search-set-done-p set)
                                        (and enough (funcall enough))
                                        (and until (or (> (float-time) until) (input-pending-p)))))
                          (if (and (romacs-search-set-parent set) (romacs-search-set--filter-p set))
                              (romacs-search-set--filter set)
                            (romacs-search-set--read root)))))
              (if until (while-no-input (scan)) (scan))))))
      (romacs-search-set-done-p set))))

;;; What a set holds

(defun romacs-search-set-count (set)
  "How many of SET's matches are found."
  (+ (romacs-search-run-count (romacs-search-set-after set))
     (romacs-search-run-count (romacs-search-set-before set))))

(defun romacs-search-set-first (set)
  "The least index SET knows."
  (if (romacs-search-set-done-p set)
      (- (romacs-search-run-count (romacs-search-set-before set)))
    0))

(defun romacs-search-set-last (set)
  "The greatest index SET knows, less than `romacs-search-set-first' if none."
  (1- (romacs-search-run-count (romacs-search-set-after set))))

(defun romacs-search-set-ref (set index)
  "The match of SET at INDEX, as (START . END), or nil."
  (when (<= (romacs-search-set-first set) index (romacs-search-set-last set))
    (let* ((run (if (< index 0) (romacs-search-set-before set) (romacs-search-set-after set)))
           (at (if (< index 0) (+ (romacs-search-run-count run) index) index)))
      (cons (romacs-search-run--start run at) (romacs-search-run--end run at)))))

(defun romacs-search-set-index (set start)
  "The index of SET's match that starts at START, or nil."
  (let ((index (romacs-search-set-after-index set start)))
    (and index (eql start (car (romacs-search-set-ref set index))) index)))

(defun romacs-search-set-after-index (set start)
  "The index of SET's first match at or after START, or nil."
  (let ((index (if (>= start (romacs-search-set-anchor set))
                   (romacs-search-run--find (romacs-search-set-after set) start)
                 (and (romacs-search-set-done-p set)
                      (- (romacs-search-run--find (romacs-search-set-before set) start)
                         (romacs-search-run-count (romacs-search-set-before set)))))))
    (and index (<= index (romacs-search-set-last set)) index)))

(defun romacs-search-set-place (set index)
  "The number INDEX's match has among SET's, from 1, or nil until it is known."
  (and (romacs-search-set-done-p set)
       (+ index 1 (romacs-search-run-count (romacs-search-set-before set)))))

(provide 'romacs-search-set)
;;; romacs-search-set.el ends here
