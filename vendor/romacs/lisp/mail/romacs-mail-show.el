;;; romacs-mail-show.el --- Mail thread viewer -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:
;; Thread view for `romacs-mail': messages oldest first, collapsed except
;; unread ones and the last, full-width theme-derived header strips, sender
;; initial chips, tag chips, clickable attachments via `part', cached GNU
;; mm-decode/EPG decryption/verification, and live `changed' refreshes.
;; Long quotes fold to one line.  The same mode shows one message opened
;; from a thread tree (romacs-mail-tree.el); `romacs-mail-show' opens
;; a thread the way `romacs-mail-thread-view' says.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'keymap-popup)
(require 'romacs-key-hint)
(require 'romacs-mail)
(require 'romacs-mail-commands)

(declare-function mm-dissect-buffer "mm-decode" (&optional no-strict-mime loose-mime from))
(declare-function mm-destroy-parts "mm-decode" (handles))
(declare-function mm-get-part "mm-decode" (handle &optional no-cache))
(declare-function shr-render-region "shr" (begin end &optional buffer))
(declare-function romacs-mail-compose "romacs-mail-send" (&optional to subject other-headers continue switch-function yank-action send-actions return-action))
(declare-function romacs-mail-reply "romacs-mail-send" (message &optional all))
(declare-function romacs-mail-forward "romacs-mail-send" (message))
(declare-function romacs-mail-search "romacs-mail-search" (query))
(declare-function romacs-mail-find-mark-row "romacs-mail-find" (&rest _))
(declare-function romacs-mail-tree "romacs-mail-tree" (thread-id &optional query))

(defvar mm-verify-option)
(defvar mm-decrypt-option)
(defvar shr-width)
(defvar shr-max-width)
(defvar shr-use-fonts)

(defvar-local romacs-mail-show--thread-id nil
  "Integer thread id displayed in this buffer.")
(defvar-local romacs-mail-show--messages nil
  "List of message hash tables currently displayed, oldest first.")
(defvar-local romacs-mail-show--message-id nil
  "Database id of the one message this buffer shows, or nil for a whole thread.")
(defvar-local romacs-mail-show--tree nil
  "The tree buffer this message buffer was opened from, or nil.")
(defvar-local romacs-mail-show--tree-ops nil
  "Plist of callbacks from `romacs-mail-show--tree': :step :last-p :target :read.")
(defvar-local romacs-mail-show--open-folds nil
  "Hash table of (MESSAGE-ID . QUOTE-INDEX) keys for quotes shown unfolded.")
(defcustom romacs-mail-show-fold-depth 3
  "Minimum quote nesting depth that auto-folds when long.
Contiguous runs at this depth or deeper longer than
`romacs-mail-show-fold-lines' fold; shallower quotes stay inline for
reply context.  Nil disables automatic quote folding."
  :type '(choice (const :tag "Never auto-fold" nil) natnum)
  :group 'romacs-mail)

(defcustom romacs-mail-show-fold-lines 4
  "Contiguous deep quoted blocks longer than this many lines fold to one line."
  :type 'natnum
  :group 'romacs-mail)
(defvar-local romacs-mail-show--expanded nil
  "Hash table mapping message id to non-nil when expanded.")
(defvar-local romacs-mail-show--body-cache nil
  "Hash table caching decoded body plists (:text :sig-status :sig-info) by msg id.")
(defvar-local romacs-mail-show--generation 0
  "Monotonic generation guarding async `show' replies for this buffer.")
(defvar-local romacs-mail-show--rendered nil
  "Ids of the messages last rendered, to keep the view when they render again.")
(defvar-local romacs-mail-show--rendering nil
  "Non-nil while `romacs-mail-show--render' is in progress.")
(defvar-local romacs-mail-show--pending-refresh nil
  "Non-nil when a refresh arrived while rendering and must run once it ends.")
(defvar-local romacs-mail-show--last-width nil
  "Window body width in columns used for the last header render.")

(defun romacs-mail-show--tree-op (key)
  "Return tree callback KEY when `romacs-mail-show--tree' is live."
  (and (buffer-live-p romacs-mail-show--tree) (plist-get romacs-mail-show--tree-ops key)))

;;; Pure helpers and crypto decoding

(defun romacs-mail-show--msg-tags (msg)
  "Return the list of tag strings on message hash table MSG."
  (let ((tags (gethash "tags" msg)))
    (and (vectorp tags) (append tags nil))))

(defun romacs-mail-show--initial-expanded (messages)
  "Return a hash table of initially expanded message ids for MESSAGES.
Unread messages and the last message start expanded; others start collapsed."
  (let ((table (make-hash-table :test #'eql))
        (last-idx (1- (length messages)))
        (idx 0))
    (dolist (msg messages table)
      (let ((id (gethash "id" msg))
            (unread-p (member "unread" (romacs-mail-show--msg-tags msg))))
        (when (or unread-p (= idx last-idx))
          (puthash id t table)))
      (setq idx (1+ idx)))))

(defun romacs-mail-show--any-unread-p (messages)
  "Return non-nil when any message in MESSAGES carries the `unread' tag."
  (cl-some (lambda (msg) (member "unread" (romacs-mail-show--msg-tags msg)))
           messages))

(defun romacs-mail-show--html-to-text (html)
  "Render HTML string to plain text using `shr', falling back to tag stripping."
  (with-temp-buffer
    (insert html)
    (if (and (fboundp 'libxml-parse-html-region) (require 'shr nil t))
        (let ((shr-width 78)
              (shr-max-width 78)
              (shr-use-fonts nil))
          (shr-render-region (point-min) (point-max)))
      (goto-char (point-min))
      (while (re-search-forward "<[^>]+>" nil t)
        (replace-match "" t t)))
    (string-trim (buffer-string))))

(defun romacs-mail-show--find-part-by-prefix (handle prefix)
  "Find the first MIME leaf handle in HANDLE whose media type starts with PREFIX."
  (cond
   ((null handle) nil)
   ((stringp (car handle))
    (cl-some (lambda (sub) (romacs-mail-show--find-part-by-prefix sub prefix))
             (cdr handle)))
   ((bufferp (car handle))
    (let ((type (car-safe (nth 1 handle))))
      (and (stringp type) (string-prefix-p prefix type t) handle)))
   ((listp handle)
    (cl-some (lambda (sub) (romacs-mail-show--find-part-by-prefix sub prefix))
             handle))))

(defun romacs-mail-show--extract-part-text (handles)
  "Extract display text from MIME HANDLES, preferring text/plain over text/html."
  (let* ((plain (romacs-mail-show--find-part-by-prefix handles "text/plain"))
         (html (and (not plain) (romacs-mail-show--find-part-by-prefix handles "text/html")))
         (part (or plain html))
         (raw (and part (mm-get-part part)))
         (text (and (stringp raw)
                    (if (multibyte-string-p raw) raw (decode-coding-string raw 'utf-8)))))
    (cond ((not (stringp text)) nil)
          (html (romacs-mail-show--html-to-text text))
          (t text))))

(defun romacs-mail-show--classify-sig (sec-error info)
  "Classify EPG verification SEC-ERROR and INFO as `good', `bad' or `unknown'."
  (cond
   (sec-error 'bad)
   ((not (stringp info)) 'unknown)
   ((string-match-p "\\b\\(Bad\\|Failed\\|Corrupted\\|Expired\\|Revoked\\)\\b" info) 'bad)
   ((string-match-p "\\b\\(Good\\|OK\\)\\b" info) 'good)
   (t 'unknown)))

(defun romacs-mail-show--verify-status (handles)
  "Inspect MIME HANDLES for EPG verification status: (STATUS . INFO)."
  (cond
   ((null handles) (cons 'unknown nil))
   ((stringp (car handles))
    (let* ((ctl (car handles))
           (sec-err (get-text-property 0 'sec-error ctl))
           (info (get-text-property 0 'gnus-info ctl))
           (own (romacs-mail-show--classify-sig sec-err info)))
      (if (not (eq own 'unknown))
          (cons own info)
        (or (cl-some (lambda (sub)
                       (let ((res (romacs-mail-show--verify-status sub)))
                         (and (not (eq (car res) 'unknown)) res)))
                     (cdr handles))
            (cons 'unknown info)))))
   ((listp handles)
    (or (cl-some (lambda (sub)
                   (let ((res (romacs-mail-show--verify-status sub)))
                     (and (not (eq (car res) 'unknown)) res)))
                 handles)
        (cons 'unknown nil)))
   (t (cons 'unknown nil))))

(defun romacs-mail-show--decode-crypto (path)
  "Decode an encrypted or signed RFC 5322 message at PATH via mm-decode/EPG.
Normalizes CRLF to LF and returns (:text :sig-status :sig-info)."
  (when (and (stringp path) (not (string-empty-p path)) (file-regular-p path) (file-readable-p path))
    (require 'mm-decode)
    (condition-case nil
        (with-temp-buffer
          (let ((coding-system-for-read 'no-conversion)
                (mm-verify-option 'always)
                (mm-decrypt-option 'always)
                (handles nil))
            (insert-file-contents path)
            (goto-char (point-min))
            (while (search-forward "\r\n" nil t)
              (replace-match "\n" t t))
            (unwind-protect
                (progn
                  (setq handles (mm-dissect-buffer t))
                  (pcase-let ((`(,status . ,info) (romacs-mail-show--verify-status handles)))
                    (list :text (romacs-mail-show--extract-part-text handles)
                          :sig-status status
                          :sig-info info)))
              (when handles (mm-destroy-parts handles)))))
      (error nil))))

(defun romacs-mail-show--compute-body-data (msg)
  "Compute (:text :sig-status :sig-info) for message hash table MSG."
  (let* ((body (gethash "body" msg))
         (body-file (gethash "body_file" msg))
         (path (gethash "path" msg))
         (crypto-p (or (eq (gethash "encrypted" msg) t)
                       (eq (gethash "signed" msg) t)))
         (crypto (and crypto-p (romacs-mail-show--decode-crypto path)))
         (text (or (plist-get crypto :text)
                   (and (stringp body) body)
                   (and (stringp body-file) (file-readable-p body-file)
                        (with-temp-buffer
                          (insert-file-contents body-file)
                          (buffer-string)))
                   "")))
    (list :text text
          :sig-status (or (plist-get crypto :sig-status) 'unknown)
          :sig-info (plist-get crypto :sig-info))))

(defun romacs-mail-show--message-data (msg &optional decode-if-needed)
  "Return cached body plist for MSG, decoding once when DECODE-IF-NEEDED."
  (let ((id (gethash "id" msg)))
    (or (and romacs-mail-show--body-cache (gethash id romacs-mail-show--body-cache))
        (when decode-if-needed
          (let ((data (romacs-mail-show--compute-body-data msg)))
            (when romacs-mail-show--body-cache
              (puthash id data romacs-mail-show--body-cache))
            data)))))

(defun romacs-mail-show-resolve-body (msg)
  "Return decoded plain-text body for message hash table MSG, using cache if live."
  (plist-get (or (romacs-mail-show--message-data msg t)
                 (romacs-mail-show--compute-body-data msg))
             :text))

;;; Rendering

(defun romacs-mail-show--sig-face (sig-status)
  "Return the semantic face for EPG verification SIG-STATUS."
  (pcase sig-status
    ('good 'success)
    ('bad 'error)
    (_ 'romacs-mail-muted)))

(defun romacs-mail-show--sig-badge (msg sig-status sig-info)
  "Return a compact inline signature badge for MSG with full text in `help-echo'."
  (if (not (eq (gethash "signed" msg) t))
      ""
    (let* ((face (romacs-mail-show--sig-face sig-status))
           (icon (romacs-mail-icon (if (eq sig-status 'bad) 'error 'mail-signed) face))
           (label (pcase sig-status
                    ('good "signed")
                    ('bad "bad sig")
                    (_ "signed")))
           (tip (or (and (stringp sig-info) (not (string-empty-p sig-info)) sig-info)
                    (format "PGP signature: %s" (or sig-status 'unknown)))))
      (propertize (concat "  " (if (string-empty-p icon) "" (concat icon " "))
                          (propertize label 'face face))
                  'help-echo tip))))

(defun romacs-mail-show--fit-meta (msg sig-status sig-info date att-count budget)
  "Fit date, encryption, signature, and attachment badges into BUDGET cols;
a bad-signature warning gets priority."
  (let* ((parts `((date . ,(concat "  " (propertize date 'face 'romacs-mail-date)))
                  (enc . ,(if (eq (gethash "encrypted" msg) t)
                              (concat " " (romacs-mail-icon 'mail-encrypted 'romacs-working-waiting)) ""))
                  (sig . ,(romacs-mail-show--sig-badge msg sig-status sig-info))
                  (att . ,(romacs-mail-show--attach-badge att-count))))
         (used 0) (kept nil))
    (dolist (k (if (eq sig-status 'bad) '(sig enc date att) '(date enc sig att)))
      (let ((w (string-width (alist-get k parts))))
        (when (and (> w 0) (<= (+ used w) budget)) (setq used (+ used w)) (push k kept))))
    (mapconcat (lambda (k) (if (memq k kept) (alist-get k parts) "")) '(date enc sig att) "")))

(defun romacs-mail-show--attach-badge (att-count)
  "Return compact attachment badge for ATT-COUNT (omitting count when 1)."
  (cond
   ((<= att-count 0) "")
   ((= att-count 1)
    (concat "  " (romacs-mail-icon 'mail-attach 'romacs-mail-attach-mark)))
   (t
    (concat "  "
            (romacs-mail-icon 'mail-attach 'romacs-mail-attach-mark)
            (propertize (format " %d" att-count) 'face 'romacs-mail-count)))))

(defun romacs-mail-show--window-width ()
  "Return target column width for fitting message header strips."
  (let ((win (get-buffer-window (current-buffer))))
    (max 20 (- (if win (window-body-width win) (frame-width)) 4))))

(defun romacs-mail-show--split-from (from)
  "Split FROM into (NAME . ADDR); either may be nil."
  (let ((from (string-trim (or from ""))))
    (if (string-match "\\`\"?\\([^\"<]*?\\)\"?[ \t]*<\\([^>]+\\)>" from)
        (let ((name (string-trim (match-string 1 from)))
              (addr (string-trim (match-string 2 from))))
          (cons (unless (string-empty-p name) name) addr))
      (cons from nil))))

(defun romacs-mail-show--build-header-line (msg expanded sig-status sig-info max-w)
  "Build a single-line header strip for MSG fitting inside MAX-W columns.
Shows bold sender name with muted address, date, crypto/attachment badges,
and tag chips when collapsed."
  (pcase-let* ((one romacs-mail-show--message-id)
               (from (or (gethash "from" msg) ""))
               (`(,name . ,addr) (romacs-mail-show--split-from from))
               (date (cond ((and (or one expanded) (>= max-w 44))
                            (romacs-mail-full-date (gethash "date" msg)))
                           ((< max-w 44) (romacs-mail-compact-date (gethash "date" msg)))
                           (t (romacs-mail-relative-date (gethash "date" msg)))))
               (tags (romacs-mail-show--msg-tags msg))
               (atts (gethash "attachments" msg))
               (att-count (if (vectorp atts) (length atts) 0))
               (prefix (concat " " (romacs-mail-glyph (if expanded 'open 'closed) 'romacs-mail-count) " "))
               (meta (romacs-mail-show--fit-meta msg sig-status sig-info date att-count (max 0 (- max-w (string-width prefix) 4))))
               (room (max 4 (- max-w (string-width prefix) (string-width meta))))
               (primary (or name addr from))
               (chips-budget (- room (string-width primary) 2))
               (chips (if (and (not expanded) tags (>= chips-budget 4))
                          (romacs-mail-format-tags-bounded tags nil chips-budget)
                        ""))
               (chips-tail (if (string-empty-p chips) "" (concat "  " chips)))
               (sender-room (max 4 (- room (string-width chips-tail))))
               (addr-str (if (and name addr (<= (+ (string-width name) 2 (string-width addr)) sender-room))
                             (concat "  " (propertize addr 'face 'romacs-mail-muted))
                           ""))
               (name-fit (romacs-mail-truncate-width primary (max 4 (- sender-room (string-width addr-str)))))
               (name-face (if (or expanded (member "unread" tags))
                              (list 'bold (romacs-mail-author-face from))
                            (romacs-mail-author-face from))))
    (concat prefix (propertize name-fit 'face name-face) addr-str meta chips-tail "\n")))

(defun romacs-mail-show--insert-header (msg expanded sig-status sig-info max-w)
  "Insert the single-line summary header strip for MSG sized to MAX-W columns."
  (let ((id (gethash "id" msg))
        (strip-face (if expanded 'romacs-mail-header-strip-open 'romacs-mail-header-strip))
        (start (point)))
    (insert (romacs-mail-show--build-header-line msg expanded sig-status sig-info max-w))
    (add-face-text-property start (point) strip-face t)
    (add-text-properties start (point)
                         (list 'romacs-mail-header t
                               'romacs-mail-message msg
                               'romacs-mail-message-id id
                               'mouse-face 'highlight))))

(defun romacs-mail-show--insert-field (label value)
  "Insert a message detail header line for LABEL and VALUE when non-empty."
  (when (and (stringp value) (not (string-empty-p value)))
    (insert "  "
            (propertize (concat label ": ") 'face 'romacs-mail-header-label)
            (propertize value 'face 'romacs-mail-header-value)
            "\n")))

(defun romacs-mail-show--insert-tags (msg)
  "Insert a line of MSG's tags as chips, when it has any."
  (when-let* ((tags (romacs-mail-show--msg-tags msg)))
    (insert "  " (propertize "Tags: " 'face 'romacs-mail-header-label)
            (romacs-mail-format-tags tags) "\n")))

(defun romacs-mail-show--insert-attachments (msg)
  "Insert interactive attachment rows for MSG."
  (let ((atts (gethash "attachments" msg))
        (msg-id (gethash "id" msg)))
    (when (and (vectorp atts) (> (length atts) 0))
      (seq-doseq (att atts)
        (let* ((part (gethash "part" att))
               (name (or (gethash "name" att) (format "part-%s" part)))
               (ctype (or (gethash "type" att) "application/octet-stream"))
               (size (gethash "size" att))
               (size-str (if (integerp size) (file-size-human-readable size) ""))
               (icon (romacs-mail-icon 'mail-attach 'romacs-mail-attachment))
               (start (point)))
          (insert "  "
                  (if (string-empty-p icon) "" (concat icon " "))
                  (propertize name 'face 'romacs-mail-attachment)
                  "  "
                  (propertize (format "%s (%s)" ctype size-str) 'face 'romacs-mail-muted)
                  "\n")
          (add-text-properties start (point)
                               (list 'romacs-mail-attachment
                                     (list :message msg-id :part part :name name)
                                     'mouse-face 'highlight)))))))

(defun romacs-mail-show--body-blocks (text)
  "Split TEXT into text, shallow quote, and foldable deep-quote blocks."
  (romacs-mail-body-blocks text romacs-mail-show-fold-depth))

(defun romacs-mail-show--fold-line (key count open)
  "Return the line leading a fold KEY of COUNT deep quoted lines, OPEN or not."
  (propertize (concat (romacs-mail-glyph (if open 'open 'closed) 'romacs-mail-quote-rail-3)
                      (propertize (format " %d quoted lines" count) 'face 'romacs-mail-quoted-3)
                      "\n")
              'romacs-mail-fold key
              'romacs-mail-fold-line t
              'mouse-face 'highlight
              'help-echo (romacs-key-hint
                          (if open "\\[romacs-mail-show-open-or-toggle]: fold the quote"
                            "\\[romacs-mail-show-open-or-toggle]: show the quote"))))

(defun romacs-mail-show--insert-body (text &optional msg-id)
  "Insert message body TEXT of MSG-ID with depth-coded quotes and muted signature."
  (let ((index 0) (in-sig nil))
    (dolist (block (romacs-mail-show--body-blocks text))
      (pcase block
        (`(text . ,line)
         (when (member line '("-- " "--")) (setq in-sig t))
         (insert (cond (in-sig (propertize line 'face 'romacs-mail-context))
                       ((romacs-mail-attribution-p line) (propertize line 'face 'romacs-mail-muted))
                       (t line))
                 "\n"))
        (`(quote . ,lines)
         (dolist (line lines) (insert (romacs-mail-propertize-quote line))))
        (`(deep-quote . ,lines)
         (let ((key (cons msg-id index)))
           (setq index (1+ index))
           (if (<= (length lines) romacs-mail-show-fold-lines)
               (dolist (line lines) (insert (romacs-mail-propertize-quote line)))
             (let ((open (and romacs-mail-show--open-folds (gethash key romacs-mail-show--open-folds))))
               (insert (romacs-mail-show--fold-line key (length lines) open))
               (when open
                 (dolist (line lines) (insert (romacs-mail-propertize-quote line key))))))))))))

(defun romacs-mail-show--insert-message (msg max-w)
  "Insert MSG into the thread buffer according to its expanded state."
  (let* ((id (gethash "id" msg))
         (expanded (gethash id romacs-mail-show--expanded))
         (data (romacs-mail-show--message-data msg nil))
         (sig-status (plist-get data :sig-status))
         (sig-info (plist-get data :sig-info))
         (start (point)))
    (romacs-mail-show--insert-header msg expanded sig-status sig-info max-w)
    (when expanded
      (romacs-mail-show--insert-field "To" (gethash "to" msg))
      (romacs-mail-show--insert-field "Cc" (gethash "cc" msg))
      (romacs-mail-show--insert-tags msg)
      (romacs-mail-show--insert-attachments msg)
      (insert (romacs-ui-rule) "\n")
      (romacs-mail-show--insert-body (or (plist-get data :text) "") id)
      (insert "\n"))
    (put-text-property start (point) 'romacs-mail-message msg)
    (put-text-property start (point) 'romacs-mail-message-id id)))

(defun romacs-mail-show--warm-cache (messages)
  "Pre-decode all expanded messages in MESSAGES before mutating the buffer."
  (dolist (msg messages)
    (when (and romacs-mail-show--expanded
               (gethash (gethash "id" msg) romacs-mail-show--expanded))
      (romacs-mail-show--message-data msg t))))

(defun romacs-mail-show--flush-pending (buf)
  "Schedule a deferred refresh for BUF when one arrived during rendering."
  (when (and (buffer-live-p buf)
             (with-current-buffer buf romacs-mail-show--pending-refresh))
    (with-current-buffer buf (setq romacs-mail-show--pending-refresh nil))
    (run-at-time 0 nil
                 (lambda ()
                   (when (buffer-live-p buf)
                     (with-current-buffer buf
                       (when romacs-mail-show--thread-id
                         (romacs-mail-show--fetch romacs-mail-show--thread-id nil))))))))

(defconst romacs-mail-show--header-hints
  '(romacs-mail-show-open-or-toggle romacs-mail-show-help romacs-mail-show-reply
    romacs-mail-show-reply-all romacs-mail-show-archive-then-next romacs-mail-show-forward)
  "Commands the thread header line names as space permits, in order.")

(defun romacs-mail-show--header-line (subject max-w &optional _from)
  "Build thread header line for SUBJECT with whole key hints fitting MAX-W."
  (let* ((icon (romacs-mail-icon 'mail 'romacs-mail-section))
         (prefix (if (string-empty-p icon) " " (concat " " icon " ")))
         (avail (- max-w (string-width prefix)))
         (whole (ceiling (* 1.1 (string-width subject))))
         (subject (if (<= (+ whole 3 24) avail)
                      subject
                    (romacs-mail-truncate-width subject (max 8 (floor (* 0.6 avail) 1.1)))))
         (subj-str (concat prefix (romacs-mail-show--subject-heading subject)))
         (room (- avail (ceiling (* 1.1 (string-width subject))) 3))
         (hints (if (> room 6)
                    (romacs-key-hints romacs-mail-show--header-hints 'romacs-mail-muted room)
                  "")))
    (if (string-empty-p hints) subj-str (concat subj-str "   " hints))))

(defun romacs-mail-show--subject-heading (subject)
  "SUBJECT for a header line: its text plain, a `Re:' or `Fwd:' before it muted."
  (let ((case-fold-search t))
    (if (string-match "\\`\\(?:\\(?:re\\|fwd?\\|aw\\)\\(?:\\[[0-9]+\\]\\)?:\\s-*\\)+" subject)
        (concat (propertize (substring subject 0 (match-end 0)) 'face 'romacs-mail-muted)
                (propertize (substring subject (match-end 0)) 'face 'romacs-mail-header-subject))
      (propertize subject 'face 'romacs-mail-header-subject))))

(defvar-local romacs-mail-show-terms nil
  "Words this buffer's messages were found by (a search's, a filter's),
marked where they show; a trailing `*' marks a prefix.")

(defconst romacs-mail-show--most-marks 500
  "Most places one word is marked: a one-letter filter is not worth more.")

(defun romacs-mail-show-mark-terms (terms)
  "Mark TERMS, words, where this buffer shows them, as `romacs-mail-show-terms'."
  (setq romacs-mail-show-terms terms)
  (remove-overlays (point-min) (point-max) 'romacs-mail-term t)
  (let ((case-fold-search t))
    (dolist (term terms)
      (let ((word (string-trim-right term "\\*"))
            (left romacs-mail-show--most-marks))
        (unless (string-empty-p word)
          (save-excursion
            (goto-char (point-min))
            (while (and (> left 0) (search-forward word nil t))
              (setq left (1- left))
              (let ((ov (make-overlay (match-beginning 0) (match-end 0))))
                (overlay-put ov 'romacs-mail-term t)
                (overlay-put ov 'evaporate t)
                (overlay-put ov 'face 'romacs-mail-match)))))))))

(defun romacs-mail-show--render (&optional keep-id)
  "Render all messages in `romacs-mail-show--messages', keeping point on KEEP-ID.
Non-reentrant: a refresh arriving while EPG decodes is deferred until
render ends."
  (if romacs-mail-show--rendering
      (setq romacs-mail-show--pending-refresh t)
    (let* ((buf (current-buffer))
           (target-id (or keep-id (get-text-property (point) 'romacs-mail-message-id)))
           (ids (mapcar (lambda (m) (gethash "id" m)) romacs-mail-show--messages))
           ;; The same messages again (a tag changed): keep point and each window's start.
           (same (and (null keep-id) ids (equal ids romacs-mail-show--rendered)))
           (old-point (point))
           (starts (and same (mapcar (lambda (w) (cons w (window-start w)))
                                     (get-buffer-window-list buf nil t))))
           (romacs-mail-show--rendering t))
      (unwind-protect
          (progn
            (romacs-mail-show--warm-cache romacs-mail-show--messages)
            (let* ((inhibit-read-only t)
                   (max-w (romacs-mail-show--window-width))
                   (subject (or (and romacs-mail-show--messages
                                     (gethash "subject" (car romacs-mail-show--messages)))
                                "(no subject)")))
              (setq romacs-mail-show--last-width max-w
                    header-line-format (romacs-mail-show--header-line
                                        subject max-w
                                        (and romacs-mail-show--message-id romacs-mail-show--messages
                                             (gethash "from" (car romacs-mail-show--messages)))))
              (with-silent-modifications
                (erase-buffer)
                (if (null romacs-mail-show--messages)
                    (insert (propertize (if romacs-mail-show--message-id "Loading message...\n" "Loading thread...\n") 'face 'romacs-mail-muted))
                  (dolist (msg romacs-mail-show--messages)
                    (romacs-mail-show--insert-message msg max-w))))
              (setq romacs-mail-show--rendered ids)
              (goto-char (point-min))
              (cond
               (same
                (goto-char (min old-point (point-max)))
                (pcase-dolist (`(,w . ,start) starts)
                  (set-window-start w (min start (point-max)) t)
                  (set-window-point w (point))))
               (target-id
                (when-let* ((pos (text-property-any (point-min) (point-max)
                                                    'romacs-mail-message-id target-id)))
                  (goto-char pos))))
              (when romacs-mail-show-terms
                (romacs-mail-show-mark-terms romacs-mail-show-terms))))
        (romacs-mail-show--flush-pending buf)))))

;;; Loading and live refresh

(defun romacs-mail-show--fetch (thread-id &optional mark-read)
  "Fetch THREAD-ID asynchronously and render it in the current buffer.
In a buffer showing one message, fetch only `romacs-mail-show--message-id'.
When MARK-READ is non-nil, remove `unread' if any message shown is unread."
  (if romacs-mail-show--rendering
      (setq romacs-mail-show--pending-refresh t)
    (let ((buf (current-buffer))
          (gen (cl-incf romacs-mail-show--generation))
          (one romacs-mail-show--message-id))
      (setq romacs-mail-show--thread-id thread-id)
      (romacs-mail-request
       "show" (if one
                  (romacs-agent-rpc-object "message" one)
                (romacs-agent-rpc-object "thread" thread-id))
       (lambda (result err)
         (when (buffer-live-p buf)
           (with-current-buffer buf
             (when (= romacs-mail-show--generation gen)
               (if err
                   (romacs-mail--notify
                    (format "Show failed: %s" (or (gethash "message" err) "error"))
                    'error)
                 (let* ((vec (and (hash-table-p result) (gethash "messages" result)))
                        (msgs (and (vectorp vec) (append vec nil))))
                   ;; A message opened from a tree draws its authors as the tree does.
                   (setq-local romacs-mail-author-palette
                               (if (buffer-live-p romacs-mail-show--tree)
                                   (buffer-local-value 'romacs-mail-author-palette romacs-mail-show--tree)
                                 (romacs-mail-author-palette msgs)))
                   (setq romacs-mail-show--messages msgs
                         romacs-mail-show--expanded
                         (or romacs-mail-show--expanded
                             (romacs-mail-show--initial-expanded msgs)))
                   (when msgs (romacs-mail-rename-for-subject "*romacs-mail-message:" "Message" (gethash "subject" (car msgs))))
                   (romacs-mail-show--render)
                   (when (and mark-read (romacs-mail-show--any-unread-p msgs))
                     (if one
                         (progn
                           (romacs-mail-tag-message (gethash "message_id" (car msgs)) nil '("unread"))
                           (when-let* ((on-read (romacs-mail-show--tree-op :read)))
                             (funcall on-read one)))
                       (romacs-mail-tag-thread thread-id nil '("unread"))))))))))))))

(defun romacs-mail-show--on-changed (params)
  "Refresh open thread buffers whose thread id appears in `changed' PARAMS."
  (let* ((vec (and (hash-table-p params) (gethash "threads" params)))
         (ids (and (vectorp vec) (append vec nil))))
    (dolist (buf (buffer-list))
      (when (buffer-live-p buf)
        (with-current-buffer buf
          (when (and (derived-mode-p 'romacs-mail-show-mode)
                     romacs-mail-show--thread-id
                     (or (null ids) (member romacs-mail-show--thread-id ids)))
            (if romacs-mail-show--rendering
                (setq romacs-mail-show--pending-refresh t)
              (romacs-mail-show--fetch romacs-mail-show--thread-id nil))))))))

(defun romacs-mail-show--on-reconnect ()
  "Refresh all open thread buffers after daemon reconnect."
  (dolist (buf (buffer-list))
    (when (buffer-live-p buf)
      (with-current-buffer buf
        (when (and (derived-mode-p 'romacs-mail-show-mode)
                   romacs-mail-show--thread-id)
          (if romacs-mail-show--rendering
              (setq romacs-mail-show--pending-refresh t)
            (romacs-mail-show--fetch romacs-mail-show--thread-id nil)))))))

(defun romacs-mail-show--on-resize (_frame)
  "Refit thread header strips when a thread buffer's window width changes."
  (dolist (buf (buffer-list))
    (when (buffer-live-p buf)
      (with-current-buffer buf
        (when (and (derived-mode-p 'romacs-mail-show-mode)
                   romacs-mail-show--messages
                   (not romacs-mail-show--rendering)
                   (get-buffer-window buf))
          (let ((w (romacs-mail-show--window-width)))
            (when (and romacs-mail-show--last-width (/= w romacs-mail-show--last-width))
              (romacs-mail-show--render))))))))

(add-hook 'romacs-mail-changed-functions #'romacs-mail-show--on-changed)
(add-hook 'romacs-mail-reconnect-functions #'romacs-mail-show--on-reconnect)
(add-hook 'window-size-change-functions #'romacs-mail-show--on-resize)

;;; Commands

(defun romacs-mail-show--current-message ()
  "Return the message hash table at point, or signal `user-error'."
  (or (get-text-property (point) 'romacs-mail-message)
      (car (last romacs-mail-show--messages))
      (user-error "No message at point")))

(defun romacs-mail-show-next ()
  "Move point to the next message header in the thread.
In a message opened from a tree, show the tree's next matching message."
  (interactive nil romacs-mail-show-mode)
  (if-let* ((step (romacs-mail-show--tree-op :step)))
      (funcall step 1 romacs-mail-show--message-id (current-buffer))
    (romacs-mail-show--next)))

(defun romacs-mail-show-previous ()
  "Move point to the previous message header in the thread.
In a message opened from a tree, show the tree's previous matching message."
  (interactive nil romacs-mail-show-mode)
  (if-let* ((step (romacs-mail-show--tree-op :step)))
      (funcall step -1 romacs-mail-show--message-id (current-buffer))
    (romacs-mail-show--previous)))

(defun romacs-mail-show--next ()
  "Move point to the next message header in the thread."
  (let ((cur (get-text-property (point) 'romacs-mail-message-id))
        (pos (point)))
    (while (and (< pos (point-max))
                (let ((at-id (get-text-property pos 'romacs-mail-message-id)))
                  (or (null at-id) (eql at-id cur)
                      (not (get-text-property pos 'romacs-mail-header)))))
      (setq pos (or (next-single-property-change pos 'romacs-mail-header) (point-max))))
    (when (< pos (point-max))
      (goto-char pos))))

(defun romacs-mail-show--previous ()
  "Move point to the previous message header in the thread."
  (let ((cur (get-text-property (point) 'romacs-mail-message-id))
        (pos (point)))
    (while (and (> pos (point-min))
                (let ((prev (or (previous-single-property-change pos 'romacs-mail-header)
                                (point-min))))
                  (setq pos prev)
                  (let ((at-id (get-text-property pos 'romacs-mail-message-id)))
                    (or (null at-id) (eql at-id cur)
                        (not (get-text-property pos 'romacs-mail-header)))))))
    (when (get-text-property pos 'romacs-mail-header)
      (goto-char pos))))

(defun romacs-mail-show-toggle ()
  "Fold or unfold the quote at point, or collapse or expand the message."
  (interactive nil romacs-mail-show-mode)
  (if-let* ((fold (get-text-property (point) 'romacs-mail-fold)))
      (romacs-mail-show--toggle-fold fold)
    (let* ((msg (romacs-mail-show--current-message))
           (id (gethash "id" msg)))
      (unless romacs-mail-show--expanded
        (setq romacs-mail-show--expanded (make-hash-table :test #'eql)))
      (puthash id (not (gethash id romacs-mail-show--expanded)) romacs-mail-show--expanded)
      (romacs-mail-show--render id))))

(defun romacs-mail-show--toggle-fold (key)
  "Show the quote folded under KEY, or fold it, the window staying put.
Point goes to the fold's first line."
  (unless romacs-mail-show--open-folds
    (setq romacs-mail-show--open-folds (make-hash-table :test #'equal)))
  (puthash key (not (gethash key romacs-mail-show--open-folds)) romacs-mail-show--open-folds)
  (let ((pos (or (text-property-any (point-min) (point-max) 'romacs-mail-fold key) (point)))
        (win (get-buffer-window (current-buffer)))
        (start nil))
    (when win (setq start (window-start win)))
    (romacs-mail-show--render)
    (goto-char (min pos (point-max)))
    (when win
      (set-window-start win (min start (point-max)) t)
      (set-window-point win (point)))))

(defun romacs-mail-show-next-button ()
  "Move to the next fold or attachment line."
  (interactive nil romacs-mail-show-mode)
  (let ((pos (pos-eol)) (found nil))
    (while (and (not found) (< pos (point-max)))
      (setq pos (min (point-max) (1+ pos)))
      (when (or (get-text-property pos 'romacs-mail-attachment)
                (get-text-property pos 'romacs-mail-fold-line))
        (setq found pos))
      (setq pos (save-excursion (goto-char pos) (pos-eol))))
    (if found (goto-char found) (message "No more buttons"))))

(defun romacs-mail-show-open-or-toggle ()
  "Open the attachment at point via daemon `part', or fold or toggle.
Folds or unfolds the quote at point, else toggles the message at point."
  (interactive nil romacs-mail-show-mode)
  (if-let* ((att (get-text-property (point) 'romacs-mail-attachment)))
      (romacs-mail-request
       "part" (romacs-agent-rpc-object
               "message" (plist-get att :message)
               "part" (plist-get att :part))
       (lambda (result err)
         (if err
             (romacs-mail--notify
              (format "Attachment failed: %s" (or (gethash "message" err) "error"))
              'error)
           (when-let* ((path (and (hash-table-p result) (gethash "path" result))))
             (find-file path)))))
    (romacs-mail-show-toggle)))

(defun romacs-mail-show--target ()
  "What the shared mail commands act on: the message at point, or in a
message opened from a tree, that message from the tree before its body comes."
  (if-let* ((target (romacs-mail-show--tree-op :target)))
      (funcall target romacs-mail-show--message-id)
    (romacs-mail-show--own-target)))

(defun romacs-mail-show--own-target ()
  "What the shared mail commands act on in a thread: the message at point."
  (let* ((msg (romacs-mail-show--current-message))
         (thread (format "thread:%d" (or romacs-mail-show--thread-id (user-error "No thread loaded")))))
    (list :query (format "id:%S" (gethash "message_id" msg))
          :tags (romacs-mail-show--msg-tags msg)
          :all thread
          :with-message (lambda (fn) (funcall fn msg))
          :stash (list :id (gethash "message_id" msg) :from (gethash "from" msg)
                       :to (gethash "to" msg) :subject (gethash "subject" msg)
                       :path (gethash "path" msg) :tags (romacs-mail-show--msg-tags msg)
                       :query thread))))

(defun romacs-mail-show--last-message-p ()
  "Return non-nil when the message at point is the last one shown."
  (eq (romacs-mail-show--current-message) (car (last romacs-mail-show--messages))))

(defun romacs-mail-show-archive-then-next ()
  "Archive the message at point, then move to the next one."
  (interactive nil romacs-mail-show-mode)
  (romacs-mail-archive)
  (romacs-mail-show-next))

(defun romacs-mail-show-archive-then-next-or-exit ()
  "Archive the message at point, then move to the next one, or quit after the last."
  (interactive nil romacs-mail-show-mode)
  (let ((last (if-let* ((last-p (romacs-mail-show--tree-op :last-p)))
                  (funcall last-p romacs-mail-show--message-id)
                (romacs-mail-show--last-message-p))))
    (romacs-mail-archive)
    (if last (romacs-mail-show-quit) (romacs-mail-show-next))))

(defun romacs-mail-show-archive-thread ()
  "Archive every message of the thread."
  (interactive nil romacs-mail-show-mode)
  (romacs-mail-tag-thread (or romacs-mail-show--thread-id (user-error "No thread loaded"))
                          '("archived") '("inbox" "unread")))

(defun romacs-mail-show-archive-thread-then-exit ()
  "Archive every message of the thread, then quit."
  (interactive nil romacs-mail-show-mode)
  (romacs-mail-show-archive-thread)
  (romacs-mail-show-quit))

(defun romacs-mail-show-reply ()
  "Reply to the message at point."
  (interactive nil romacs-mail-show-mode)
  (require 'romacs-mail-send)
  (romacs-mail-reply (romacs-mail-show--current-message) nil))

(defun romacs-mail-show-reply-all ()
  "Reply to all recipients of the message at point."
  (interactive nil romacs-mail-show-mode)
  (require 'romacs-mail-send)
  (romacs-mail-reply (romacs-mail-show--current-message) t))

(defun romacs-mail-show-forward ()
  "Forward the message at point."
  (interactive nil romacs-mail-show-mode)
  (require 'romacs-mail-send)
  (romacs-mail-forward (romacs-mail-show--current-message)))

(defun romacs-mail-show-signature ()
  "Show full PGP signature verification details for the message at point."
  (interactive nil romacs-mail-show-mode)
  (let* ((msg (romacs-mail-show--current-message))
         (data (romacs-mail-show--message-data msg t))
         (status (plist-get data :sig-status))
         (info (plist-get data :sig-info)))
    (cond
     ((not (eq (gethash "signed" msg) t))
      (message "Message is not signed"))
     ((and (stringp info) (not (string-empty-p info)))
      (romacs-mail--notify info (if (eq status 'bad) 'error nil)
                           'mail-signed (romacs-mail-show--sig-face status)))
     (t (message "PGP signature status: %s" (or status 'unknown))))))

(defun romacs-mail-show-toggle-view ()
  "Show this thread the other way: as a tree, or flat."
  (interactive nil romacs-mail-show-mode)
  (let ((thread romacs-mail-show--thread-id)
        (tree romacs-mail-show--tree))
    (unless thread (user-error "No thread loaded"))
    (if (buffer-live-p tree)
        (progn
          (romacs-mail-show-quit)
          (romacs-mail-show-flat thread t))
      (require 'romacs-mail-tree)
      (romacs-mail-tree thread))))

(defun romacs-mail-show-quit ()
  "Quit this window; return to the thread tree with its current row."
  (interactive nil romacs-mail-show-mode)
  (let* ((tree romacs-mail-show--tree)
         (live (buffer-live-p tree))
         (tree-win (and live (get-buffer-window tree)))
         (tree-point (and live (with-current-buffer tree (point)))))
    (quit-window)
    (cond ((and tree-win (window-live-p tree-win)) (select-window tree-win))
          ((and live (eq (current-buffer) tree)) (goto-char tree-point) (romacs-mail-find-mark-row)))))

(defun romacs-mail-show-refresh ()
  "Reload the current thread from the daemon, clearing the decode cache."
  (interactive nil romacs-mail-show-mode)
  (when romacs-mail-show--thread-id
    (when romacs-mail-show--body-cache (clrhash romacs-mail-show--body-cache))
    (romacs-mail-show--fetch romacs-mail-show--thread-id nil)))

(keymap-popup-define romacs-mail-show-mode-map
  "Mail Thread"
  :parent special-mode-map
  :group "Read"
  "n" ("Next message" romacs-mail-show-next)
  "p" ("Previous message" romacs-mail-show-previous)
  "RET" ("Open or fold" romacs-mail-show-open-or-toggle)
  "TAB" ("Next button" romacs-mail-show-next-button)
  :group "View"
  "T" ("Tree / flat view" romacs-mail-show-toggle-view)
  "$" ("Signature details" romacs-mail-show-signature)
  :group "Tag"
  "a" ("Archive & next" romacs-mail-show-archive-then-next)
  "x" ("Archive, next or quit" romacs-mail-show-archive-then-next-or-exit)
  "A" ("Archive thread" romacs-mail-show-archive-thread)
  "X" ("Archive thread, quit" romacs-mail-show-archive-thread-then-exit)
  "+" ("Add tags" romacs-mail-add-tag)
  "-" ("Remove tags" romacs-mail-remove-tag)
  "*" ("Tag thread" romacs-mail-tag-all)
  "k" ("Tag menu" romacs-mail-tag-jump)
  :group "Message"
  "d" ("Delete" romacs-mail-delete)
  "c" ("Copy" :keymap romacs-mail-stash-map)
  "V" ("Raw message" romacs-mail-view-raw)
  "w" ("Save attachment" romacs-mail-save-attachment)
  "|" ("Pipe message" romacs-mail-pipe-message)
  :group "Compose"
  "r" ("Reply" romacs-mail-show-reply)
  "R" ("Reply all" romacs-mail-show-reply-all)
  "f" ("Forward" romacs-mail-show-forward)
  "m" ("New message" romacs-mail-compose)
  :group "Mail"
  "s" ("Search" romacs-mail-search)
  "t" ("Search by tag" romacs-mail-search-by-tag)
  "j" ("Saved search" romacs-mail-jump)
  "G" ("Sync" romacs-mail-sync)
  "=" ("Refresh" romacs-mail-show-refresh)
  "?" ("Help" romacs-mail-show-help)
  "q" ("Quit" romacs-mail-show-quit))
;; Keys that repeat another's command: bound, not listed in the menu.
(keymap-set romacs-mail-show-mode-map "N" #'romacs-mail-show-next)
(keymap-set romacs-mail-show-mode-map "P" #'romacs-mail-show-previous)
(keymap-set romacs-mail-show-mode-map "g" #'romacs-mail-show-refresh)

(defun romacs-mail-show-help ()
  "Open the floating glass command menu for `romacs-mail-show-mode'."
  (interactive nil romacs-mail-show-mode)
  (keymap-popup romacs-mail-show-mode-map))

(define-derived-mode romacs-mail-show-mode special-mode "Mail-Show"
  "Major mode for viewing a mail thread.
\\{romacs-mail-show-mode-map}"
  :interactive nil
  (setq-local word-wrap t
              truncate-lines nil
              romacs-mail-target-function #'romacs-mail-show--target
              romacs-mail-show--body-cache (make-hash-table :test #'eql)
              revert-buffer-function (lambda (&rest _) (romacs-mail-show-refresh))))

;;;###autoload
(defun romacs-mail-show (thread-id &optional query)
  "Display mail thread THREAD-ID as `romacs-mail-thread-view' says.
QUERY, the search it was found by, marks the messages it matches in a tree."
  (interactive "nThread ID: ")
  (if (eq romacs-mail-thread-view 'flat)
      (romacs-mail-show-flat thread-id)
    (require 'romacs-mail-tree)
    (romacs-mail-tree thread-id query)))

(defun romacs-mail-show-flat (thread-id &optional keep-unread)
  "Display every message of thread THREAD-ID in `romacs-mail-show-mode'.
With KEEP-UNREAD, as when switching views, leave unread messages unread."
  (interactive "nThread ID: ")
  (let ((buf (get-buffer-create (format "*romacs-mail-thread: %s*" thread-id))))
    (with-current-buffer buf
      (unless (derived-mode-p 'romacs-mail-show-mode)
        (romacs-mail-show-mode))
      (setq romacs-mail-show--expanded nil
            romacs-mail-show--messages nil
            romacs-mail-show--body-cache (make-hash-table :test #'eql))
      (romacs-mail-show--render)
      (romacs-mail-show--fetch thread-id (not keep-unread)))
    (pop-to-buffer-same-window buf)))

(defun romacs-mail-show-message-in (buffer thread-id message-id tree &optional terms ops)
  "Show message MESSAGE-ID of THREAD-ID alone in BUFFER, opened from TREE,
TERMS marked (`romacs-mail-show-terms').  OPS is the plist of tree callbacks
(:step :last-p :target :read).  Marks the message read once it shows."
  (with-current-buffer buffer
    (unless (derived-mode-p 'romacs-mail-show-mode)
      (romacs-mail-show-mode))
    (setq romacs-mail-show--tree tree
          romacs-mail-show-terms terms)
    (when ops (setq romacs-mail-show--tree-ops ops))
    (unless (eql romacs-mail-show--message-id message-id)
      (setq romacs-mail-show--message-id message-id
            romacs-mail-show--messages nil
            romacs-mail-show--expanded nil)
      (romacs-mail-show--render))
    (romacs-mail-show--fetch thread-id t)))

(provide 'romacs-mail-show)
;;; romacs-mail-show.el ends here
