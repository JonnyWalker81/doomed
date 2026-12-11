;;; romacs-mail-find.el --- Finding mail: the query reader and hit lines -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:
;; What every mail view uses to find mail (doc/mail-protocol.org):
;;
;; - `romacs-mail-find-read-query' reads a query, completing its last
;;   term: `from:'/`to:' over the people of the index by name or address
;;   (the daemon's `addresses', fetched as one types), `tag:', `folder:',
;;   `date:' presets, and the prefixes themselves.  The daemon matched the
;;   people already, so the table filters its own candidates and a style
;;   of its own shows them as they are (`romacs-mail-find--style').  An
;;   ON-CHANGE function hears the query once typing rests: a search shown
;;   as it is typed.
;; - `romacs-mail-find-hit-text' draws a hit line (`hits', `filter') with
;;   its words in `romacs-mail-match'.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-mail)

(declare-function romacs-complete-refresh "romacs-complete" (minibuffer))
(declare-function romacs-mail-known-tags "romacs-mail-commands" ())
(defvar romacs-mail--folders)
(defvar romacs-complete-preselect)
(defvar romacs-complete-position)
(defvar romacs-complete-count-format)
(defvar romacs-mail-query-history)

(defconst romacs-mail-find-live-delay 0.12
  "Idle seconds after a key before the query typed so far is acted on.")

(defconst romacs-mail-find--keywords
  '("from:" "to:" "tag:" "subject:" "date:" "folder:" "thread:" "id:")
  "Query prefixes offered for a term being typed.")

(defconst romacs-mail-find--dates
  '("today" "yesterday" "7d.." "30d.." "1y.." "2y..1y")
  "`date:' values offered.")

;;; Daemon capabilities

(defun romacs-mail-find-capable-p (method)
  "Non-nil when the connected daemon serves request METHOD."
  (let* ((conn romacs-mail--conn)
         (hello (and conn (romacs-mail--conn-hello conn)))
         (caps (and (hash-table-p hello) (gethash "capabilities" hello))))
    (and (vectorp caps) (seq-contains-p caps method #'equal))))

;;; Terms (pure)

(defun romacs-mail-find--field-start (string)
  "Index in STRING where its last term starts: after the last blank
outside double quotes."
  (let ((start 0) (quoted nil))
    (dotimes (i (length string))
      (pcase (aref string i)
        (?\" (setq quoted (not quoted)))
        ((or ?\s ?\t) (unless quoted (setq start (1+ i))))))
    start))

(defun romacs-mail-find--field-end (string suffix)
  "Index in SUFFIX, the text after STRING, where STRING's last term ends:
at the first blank outside double quotes."
  (let ((quoted (cl-oddp (cl-count ?\" string :start (romacs-mail-find--field-start string))))
        (end nil))
    (dotimes (i (length suffix))
      (unless end
        (pcase (aref suffix i)
          (?\" (setq quoted (not quoted)))
          ((or ?\s ?\t) (unless quoted (setq end i))))))
    (or end (length suffix))))

(defun romacs-mail-find--matching (text candidates)
  "CANDIDATES holding TEXT anywhere, case folded, in their order."
  (let ((case-fold-search t) (re (regexp-quote text)))
    (seq-filter (lambda (c) (string-match-p re c)) candidates)))

(defun romacs-mail-find--candidates (field people)
  "Completions of query term FIELD, PEOPLE the daemon's for its text.
A `from:'/`to:' term completes to an address of PEOPLE (hash tables
with \"name\" and \"address\"); `tag:', `folder:' and `date:' to their
values; anything else to the prefixes it is part of."
  (cond
   ((string-match "\\`\\(-?\\(?:from\\|to\\):\\)" field)
    (let ((key (match-string 1 field)))
      (mapcar (lambda (p) (concat key (gethash "address" p))) people)))
   ((string-match "\\`\\(-?\\(?:tag\\|is\\):\\)\\(.*\\)" field)
    (let ((key (match-string 1 field)))
      (mapcar (lambda (tag) (concat key tag))
              (romacs-mail-find--matching (match-string 2 field) (romacs-mail-known-tags)))))
   ((string-match "\\`\\(-?folder:\\)\\(.*\\)" field)
    (let ((key (match-string 1 field)))
      (mapcar (lambda (f) (concat key (if (string-match-p "[[:space:]\"]" f) (format "%S" f) f)))
              (romacs-mail-find--matching (match-string 2 field) romacs-mail--folders))))
   ((string-match "\\`\\(-?date:\\)\\(.*\\)" field)
    (let ((key (match-string 1 field)))
      (mapcar (lambda (d) (concat key d))
              (seq-filter (lambda (d) (string-prefix-p (match-string 2 field) d)) romacs-mail-find--dates))))
   ((string-match-p ":" field) nil)
   (t (seq-filter (lambda (k) (and (not (equal k field)) (string-prefix-p field k)))
                  romacs-mail-find--keywords))))

(defun romacs-mail-find--people-text (field)
  "The text a `from:'/`to:' FIELD asks people for, or nil."
  (and (string-match "\\`-?\\(?:from\\|to\\):\\(.+\\)" field)
       (match-string 1 field)))

;;; People, fetched as they are typed

(defvar-local romacs-mail-find--people nil
  "In a query minibuffer: hash table from typed text to the people found
for it, or `wait' while asked.")

(defun romacs-mail-find--people (text minibuffer)
  "The people for TEXT, as hash tables, or nil until the daemon answers;
then MINIBUFFER's completions are shown again."
  (let* ((table (with-current-buffer minibuffer
                  (or romacs-mail-find--people
                      (setq romacs-mail-find--people (make-hash-table :test #'equal)))))
         (found (gethash text table)))
    (cond
     ((eq found 'wait) nil)
     (found (append found nil))
     ((not (romacs-mail-find-capable-p "addresses")) nil)
     (t
      (puthash text 'wait table)
      (romacs-mail-request
       "addresses" (romacs-agent-rpc-object "text" text "limit" 30)
       (lambda (result err)
         (puthash text (or (and (not err) (hash-table-p result) (gethash "addresses" result)) []) table)
         (when (and (fboundp 'romacs-complete-refresh) (buffer-live-p minibuffer))
           (romacs-complete-refresh minibuffer))))
      nil))))

;;; The completion table

(defun romacs-mail-find--match-face ()
  "The face completion marks typed text in: mail's one match face."
  'romacs-mail-match)

(defun romacs-mail-find--mark (text typed)
  "TEXT with each place TYPED is in it, case folded, in the completion
match face."
  (let ((text (copy-sequence text)) (case-fold-search t) (start 0))
    (unless (string-empty-p typed)
      (while (string-match (regexp-quote typed) text start)
        (add-face-text-property (match-beginning 0) (match-end 0) (romacs-mail-find--match-face) nil text)
        (setq start (match-end 0))))
    text))

(defun romacs-mail-find--people-rows (cands names typed)
  "CANDS as (CANDIDATE PREFIX SUFFIX) rows: a person's name first, in the
text's face, padded so their addresses line up, then the candidate
dimmed; TYPED marked in both.  NAMES maps a candidate to its name."
  (let ((width (apply #'max 0 (mapcar (lambda (c) (string-width (gethash c names ""))) cands))))
    (mapcar (lambda (cand)
              (let ((name (gethash cand names "")))
                (if (= width 0)
                    (list cand "" "")
                  (list (romacs-mail-find--mark (propertize cand 'face 'completions-annotations) typed)
                        (concat (romacs-mail-find--mark name typed)
                                (make-string (+ 2 (- width (string-width name))) ?\s))
                        ""))))
            cands)))

(defun romacs-mail-find--table ()
  "A completion table over the last term of a query, in the minibuffer
that asks it."
  (let ((names (make-hash-table :test #'equal)) (typed ""))
    (lambda (string pred action)
      (let* ((minibuffer (current-buffer))
             (start (romacs-mail-find--field-start string))
             (field (substring string start)))
        (pcase action
          ('metadata
           `(metadata (category . romacs-mail-query)
                      (display-sort-function . identity)
                      (affixation-function . ,(lambda (cands) (romacs-mail-find--people-rows cands names typed)))))
          (`(boundaries . ,suffix)
           `(boundaries ,start . ,(romacs-mail-find--field-end string suffix)))
          (_
           (let* ((text (romacs-mail-find--people-text field))
                  (people (and text (romacs-mail-find--people text minibuffer)))
                  (all (romacs-mail-find--candidates field people)))
             (setq typed (or text ""))
             (dolist (p people)
               (puthash (concat (substring field 0 (1+ (string-search ":" field))) (gethash "address" p))
                        (gethash "name" p) names))
             (pcase action
               ('nil (if (member field all) t field))
               ('t (if pred (seq-filter pred all) all))
               ('lambda (and (member field all) t))))))))))

;; The table matched its candidates itself (the daemon, people by name):
;; this style shows them unfiltered, wherever the user's styles would
;; not find "Stefan" in "from:monnier@...".
(defun romacs-mail-find--style-try (string _table _pred point)
  "Leave STRING as typed, point at POINT."
  (cons string point))

(defun romacs-mail-find--style-all (string table pred point)
  "Every completion TABLE gives for STRING's last term before POINT."
  (let* ((before (substring string 0 point))
         (bounds (completion-boundaries before table pred ""))
         (all (all-completions before table pred)))
    (when all (nconc all (car bounds)))))

(add-to-list 'completion-styles-alist
             '(romacs-mail-find--style romacs-mail-find--style-try romacs-mail-find--style-all
                                       "Mail query terms as their table found them."))
(add-to-list 'completion-category-defaults '(romacs-mail-query (styles romacs-mail-find--style)))

(defun romacs-mail-find-read-query (prompt &optional initial on-change allow-empty)
  "Read a mail query with PROMPT, completing its last term; INITIAL is its
start.  ON-CHANGE, when given, is called with the query typed so far
each time typing rests (`romacs-mail-find-live-delay'), including empty
input when ALLOW-EMPTY is non-nil.  RET takes the query as typed; a
completion is taken with the completion UI's insert."
  (let ((sent (if initial (string-trim initial) (and allow-empty ""))))
    (minibuffer-with-setup-hook
        (lambda ()
          (setq-local romacs-complete-preselect 'prompt)
          (romacs-mail-find-status "")
          (when on-change
            ;; As icomplete does: wait out the delay after each command,
            ;; given up at the next key, so no timer is involved.
            (add-hook 'post-command-hook
                      (lambda ()
                        (let ((query (string-trim (minibuffer-contents-no-properties))))
                          (unless (or (and (not allow-empty) (string-empty-p query))
                                      (equal query sent))
                            (when (sit-for romacs-mail-find-live-delay)
                              (setq sent query)
                              (funcall on-change query)))))
                      90 t)))
      (romacs-mail-find-over-window
       (lambda () (string-trim (completing-read prompt (romacs-mail-find--table)
                                                nil nil initial 'romacs-mail-query-history)))))))

(defun romacs-mail-find-over-window (read)
  "Call READ, a minibuffer read, with its prompt over the header line of
the window it filters, none of its rows covered, and no candidate count:
`romacs-mail-find-status' tells what the typed text finds."
  (let ((romacs-complete-position 'window)
        (romacs-complete-count-format nil))
    (funcall read)))

;;; What the text typed finds

(defvar-local romacs-mail-find--status nil
  "In a mail reader's minibuffer: the overlay telling what its text finds.")

(defun romacs-mail-find-status (text &optional minibuffer)
  "Show TEXT before MINIBUFFER's prompt (the current buffer's by default):
what the query typed so far finds, as `romacs-mail-find-count' says it,
or \"...\" while that is asked."
  (let ((minibuffer (or minibuffer (current-buffer))))
    (when (buffer-live-p minibuffer)
      (with-current-buffer minibuffer
        (unless (overlayp romacs-mail-find--status)
          (setq romacs-mail-find--status (make-overlay (point-min) (point-min)))
          (overlay-put romacs-mail-find--status 'priority 10))
        (overlay-put romacs-mail-find--status 'before-string
                     (if (string-empty-p text) ""
                       (concat (propertize text 'face 'romacs-mail-count) "  ")))))))

(defun romacs-mail-find-count (n one many)
  "N things, ONE or MANY of them: \"1 thread\", \"12 threads\"."
  (format "%d %s" n (if (= n 1) one many)))

(defun romacs-mail-find-combine-query (base filter)
  "Combine BASE query and optional FILTER into the effective mail query."
  (let ((base (string-trim (or base "*")))
        (filter (and filter (string-trim filter))))
    (cond
     ((or (null filter) (string-empty-p filter)) (if (string-empty-p base) "*" base))
     ((or (string-empty-p base) (equal base "*")) filter)
     (t (format "(%s) and (%s)" base filter)))))

(defun romacs-mail-find-escape-header (text)
  "Escape literal `%' in header-line TEXT so `format-mode-line' keeps it literal."
  (replace-regexp-in-string "%" "%%" text t t))

(defun romacs-mail-find-filter-badge (filter &optional max-w face)
  "Format active FILTER for a mail header line, cut to MAX-W columns in FACE."
  (if (and (stringp filter) (not (string-empty-p filter)))
      (let ((text (if max-w (romacs-mail-truncate-width filter (max 1 max-w)) filter)))
        (concat "  " (propertize "/" 'face 'romacs-mail-selected-mark) " "
                (propertize text 'face (or face 'romacs-mail-header-subject))))
    ""))

(defun romacs-mail-find-compact-filter (filter budget &optional face)
  "Format FILTER as a `/FILTER' badge fitting within BUDGET columns in FACE."
  (cond ((>= budget 5) (romacs-mail-find-filter-badge filter (- budget 4) face))
        ((>= budget 3)
         (concat " " (propertize "/" 'face 'romacs-mail-selected-mark)
                 (propertize (romacs-mail-truncate-width filter (- budget 2))
                             'face (or face 'romacs-mail-header-subject))))
        (t "")))

(defun romacs-mail-find--only-badge (only budget &optional compact)
  "Format author-only filter ONLY within BUDGET columns, COMPACT when tight."
  (cond ((and (not compact) (>= budget 8))
         (concat "  " (propertize (concat "only " (romacs-mail-truncate-width only (- budget 7)))
                                  'face 'romacs-mail-header-subject)))
        ((>= budget 3)
         (concat " " (propertize (concat "@" (romacs-mail-truncate-width only (- budget 2)))
                                 'face 'romacs-mail-header-subject)))
        (t "")))

(defun romacs-mail-find-search-lead (icon base filter badge-face p-str b-str avail)
  "Build search header-line lead (ICON, BASE, FILTER, P-STR, B-STR) in AVAIL."
  (let* ((icon-str (if (or (string-empty-p icon) (and filter (< avail 9))) " " (concat " " icon " ")))
         (lead-avail (max 0 (- avail (string-width icon-str))))
         (min-badge (if filter (min lead-avail 8) 0))
         (suffix (cond ((<= (+ (string-width p-str) (string-width b-str)) (- lead-avail min-badge))
                        (concat p-str b-str))
                       ((<= (string-width p-str) (- lead-avail min-badge)) p-str)
                       (t "")))
         (rem (max 0 (- lead-avail (string-width suffix))))
         (base-room (if filter (max 0 (min (/ rem 2) (- rem min-badge))) rem))
         (base-fit (if (> base-room 0) (romacs-mail-truncate-width base base-room) ""))
         (badge (if filter (romacs-mail-find-compact-filter filter (- rem (string-width base-fit)) badge-face) "")))
    (concat icon-str (propertize base-fit 'face 'romacs-mail-header-subject) badge suffix)))

(defun romacs-mail-find-min-badge-width (filter only query avail)
  "Minimum columns to reserve for active FILTER, ONLY, or QUERY within AVAIL."
  (min avail (cond ((and filter only) 15) (only 10) ((or filter query) 8) (t 0))))

(defun romacs-mail-find-header-badges (filter only query matches budget)
  "Format tree filter badges for FILTER, ONLY, QUERY and MATCHES within BUDGET."
  (let* ((budget (max 0 (or budget 48)))
         (add-count (lambda (text)
                      (if matches
                          (let ((cnt (propertize (concat " " (romacs-mail-find-count matches "match" "matches"))
                                                 'face 'romacs-mail-count)))
                            (if (<= (+ (string-width text) (string-width cnt)) budget)
                                (concat text cnt)
                              text))
                        text))))
    (cond
     ((and filter only)
      (let* ((compact (< budget 13))
             (f-str (if compact (romacs-mail-find-compact-filter filter (min 4 (/ budget 2)))
                      (romacs-mail-find-filter-badge filter (max 1 (/ (- budget 11) 2)))))
             (o-str (romacs-mail-find--only-badge only (- budget (string-width f-str)) compact)))
        (funcall add-count (concat f-str o-str))))
     (filter (funcall add-count (romacs-mail-find-compact-filter filter budget)))
     (only (romacs-mail-find--only-badge only budget))
     (query
      (let* ((lead (concat "  " (romacs-mail-icon 'search 'romacs-mail-header-subject) " "))
             (q-room (min 30 (- budget (string-width lead))))
             (marked (and matches
                          (propertize (format " · %d marked" matches) 'face 'romacs-mail-count))))
        (if (>= q-room 1)
            (let ((base (concat lead (propertize (romacs-mail-truncate-width query q-room)
                                                 'face 'romacs-mail-header-subject))))
              (if (and marked (<= (+ (string-width base) (string-width marked)) budget))
                  (concat base marked)
                base))
          "")))
     (t ""))))

(defun romacs-mail-find-truncate-px (text max-px)
  "Truncate TEXT so its pixel width does not exceed MAX-PX, using `…'."
  (if (<= (string-pixel-width text) max-px)
      text
    (let* ((target (max 0 (- max-px (string-pixel-width "…"))))
           (lo 0) (hi (length text)))
      (while (< lo hi)
        (let ((mid (/ (+ lo hi 1) 2)))
          (if (<= (string-pixel-width (substring text 0 mid)) target)
              (setq lo mid)
            (setq hi (1- mid)))))
      (concat (substring text 0 lo) "…"))))

(defun romacs-mail-find-sender-name (from)
  "The name of FROM (`Name <address>'), else its address."
  (if (string-match "\\`\\s-*\"?\\([^\"<]*?\\)\"?\\s-*<\\([^>]*\\)>" from)
      (let ((name (match-string 1 from)))
        (if (string-empty-p name) (match-string 2 from) name))
    (string-trim from)))

(defun romacs-mail-find-first-name (authors)
  "The first word of the first of AUTHORS (as the daemon joins them)."
  (or (car (split-string (car (split-string authors "," t)) "[ \t]" t)) ""))

;;; Hit lines

(defun romacs-mail-find-hit-text (hit face)
  "HIT's snippet in FACE, its spans in `romacs-mail-match'; nil without one.
HIT is a hash table with \"snippet\" and \"spans\" (character offsets)."
  (when-let* ((snippet (and (hash-table-p hit) (gethash "snippet" hit))))
    (let ((text (propertize snippet 'face face)))
      (seq-doseq (span (or (gethash "spans" hit) []))
        (let ((start (aref span 0)) (end (aref span 1)))
          (when (<= 0 start end (length text))
            (add-face-text-property start end 'romacs-mail-match nil text))))
      text)))

;;; Excerpts and the selected row

(defun romacs-mail-find--first-match (text)
  "Index in TEXT of its first character in `romacs-mail-match', or 0."
  (let ((pos 0) (n (length text)))
    (while (and (< pos n) (not (memq 'romacs-mail-match (ensure-list (get-text-property pos 'face text)))))
      (setq pos (next-single-property-change pos 'face text n)))
    (if (< pos n) pos 0)))

(defun romacs-mail-find-excerpt (text width)
  "TEXT in WIDTH columns, around its first word in `romacs-mail-match':
keeps the start when the match fits within WIDTH, else cuts a third of
the way before it with `…' where cut, its faces kept."
  (if (<= (string-width text) width)
      text
    (let* ((first (romacs-mail-find--first-match text))
           (match-end (next-single-property-change first 'face text (length text)))
           (at (string-width (substring text 0 first)))
           (end-col (string-width (substring text 0 match-end)))
           (start (if (<= end-col (max 1 (- width 2)))
                      0
                    (max 0 (min (- (string-width text) (1- width)) (- at (/ width 3))))))
           (face (get-text-property 0 'face text)))
      (if (= start 0)
          (truncate-string-to-width text width nil nil (propertize "…" 'face face))
        (concat (propertize "…" 'face face)
                (truncate-string-to-width text (+ start (1- width)) start nil (propertize "…" 'face face)))))))

(defvar-local romacs-mail-find--marks nil "(LINE . GLYPH) overlays marking the row at point.")

(defvar-local romacs-mail-find--lifted nil
  "Overlays keeping the selected row's matches above its band.")

(defun romacs-mail-find-mark-row (&rest _)
  "Mark the row at point of a mail list: a stronger line and the
`selected' glyph in its gutter, dimmer while the focus is in another
window, its matches kept filled above it.  The one current-row mark of
the search list and the tree: they turn `hl-line-mode' off."
  (let ((bol (pos-bol)))
    (if (not (get-text-property bol 'romacs-list-id))
        (when romacs-mail-find--marks
          (delete-overlay (car romacs-mail-find--marks))
          (delete-overlay (cdr romacs-mail-find--marks)))
      (unless romacs-mail-find--marks
        (setq romacs-mail-find--marks (cons (make-overlay 1 1) (make-overlay 1 1)))
        (overlay-put (car romacs-mail-find--marks) 'priority -40))
      ;; A read typed for this list (a live search, a filter) moves its row.
      (let ((focused (or (eq (window-buffer (selected-window)) (current-buffer))
                         (and (minibufferp (window-buffer (selected-window)))
                              (eq (window-buffer (minibuffer-selected-window)) (current-buffer))))))
        (move-overlay (car romacs-mail-find--marks) bol (min (point-max) (1+ (pos-eol))))
        (overlay-put (car romacs-mail-find--marks) 'face
                     (if focused 'romacs-mail-selected 'romacs-mail-selected-away))
        (setq romacs-mail-find--lifted (romacs-mail-find-lift-matches bol (pos-eol) romacs-mail-find--lifted))
        (move-overlay (cdr romacs-mail-find--marks) bol (min (pos-eol) (1+ bol)))
        (overlay-put (cdr romacs-mail-find--marks) 'display
                     (romacs-mail-glyph 'selected (if focused 'romacs-mail-selected-mark 'romacs-mail-context)))))))

(defun romacs-mail-find-lift-matches (start end old)
  "Delete OLD overlays; return new ones over the text from START to END in
`romacs-mail-match', above a selected row's band, which would hide their
fill."
  (mapc #'delete-overlay old)
  (let ((pos start) (lifted nil))
    (while (< pos end)
      (let ((next (next-single-property-change pos 'face nil end)))
        (when (memq 'romacs-mail-match (ensure-list (get-text-property pos 'face)))
          (let ((ov (make-overlay pos next)))
            (overlay-put ov 'face 'romacs-mail-match)
            (overlay-put ov 'priority 10)
            (push ov lifted)))
        (setq pos next)))
    lifted))

(provide 'romacs-mail-find)
;;; romacs-mail-find.el ends here
