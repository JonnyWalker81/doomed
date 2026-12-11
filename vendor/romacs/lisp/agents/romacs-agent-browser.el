;;; romacs-agent-browser.el --- The web browser for agents  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; MCP tools over the browser (lisp/browser), on the user's own profile,
;; logged in as the user is: no profile of the agents' own, no sandbox.
;; An agent opens pages, reads one (romacs-browser-read.el) as little as
;; it needs: an outline, its text, its interactive elements, each a
;; line with a ref, or where some words are; acts on elements by ref,
;; several fields at once; and gets the page once what the act did is
;; in.  A page is any the session's browser buffers show, the user's
;; tabs included, or one an agent opened.  An agent's page has a hidden
;; buffer of its own, as has a page it opens (a popup, a new tab), until
;; it is shown, which makes it one of the user's browser buffers; a
;; hidden one left unused for `romacs-agent-browser-idle-close' seconds
;; closes.  A hidden page's questions (an alert, a confirm) never reach
;; the user: the act answers them as it says, and its answer tells them;
;; its downloads are saved where the user's go, unasked, and told too.
;;
;; When an answer comes, and what it says: romacs-agent-browser-wait.el.

;;; Code:

(require 'cl-lib)
(require 'romacs-mcp)
(require 'romacs-agent-browser-keys)
(require 'romacs-agent-browser-wait)

(declare-function romacs-browser-open-page "romacs-browser" (url &optional buffer width height scale))
(declare-function romacs-browser-own-page "romacs-browser" (page buffer))
(declare-function romacs-browser-close-page "romacs-browser" (page))
(declare-function romacs-browser-navigate "romacs-browser" (page url))
(declare-function romacs-browser-call "romacs-browser" (page method &optional params timeout))
(declare-function romacs-browser-json "romacs-browser" (value))
(declare-function romacs-browser-asking-error-p "romacs-browser" (err))
(declare-function romacs-browser-answer "romacs-browser" (prompt ok &optional values))
(declare-function romacs-browser-page-buffer "romacs-browser" (page))
(declare-function romacs-browser-pages "romacs-browser" ())
(declare-function romacs-browser-page-state "prims/browser.rs" (id))
(declare-function romacs-browser--go "prims/browser.rs" (id how))
(declare-function romacs-browser--call "prims/browser.rs" (id method params &optional timeout))
(declare-function romacs-browser--hidden "prims/browser.rs" (id flag))
(declare-function romacs-browser-read "romacs-browser-read" (page options))
(declare-function romacs-browser-read-act "romacs-browser-read" (page ref action &optional value))
(declare-function romacs-browser-read-state "romacs-browser-read" (page ref))
(declare-function romacs-browser-url-from-input "romacs-browser-url" (input))
(declare-function romacs-browser-show-page-in-buffer "romacs-browser-show" (buffer))
(declare-function romacs-browser-downloads-destination "romacs-browser-downloads" (plist))
(declare-function romacs-browser-downloads-quietly "romacs-browser-downloads" (id))
(declare-function romacs-browser-downloads-release "romacs-browser-downloads" (id &optional path))
(defvar romacs-browser-page)
(defvar romacs-browser-download-prompt)

(defcustom romacs-agent-browser-idle-close 1800
  "Seconds a page an agent opened, and never showed, may go unused before
it closes."
  :type 'natnum :group 'romacs-browser)

(defconst romacs-agent-browser--includes
  '(("both" 3500 . 3000) ("outline" 0 . 0) ("elements" 7000 . 0) ("text" 0 . 7000))
  "What browser_snapshot gives, the first the default: each with the bytes
of elements and characters of text one call gives at most.")
(defconst romacs-agent-browser--find-budget 3500 "Bytes of matching elements one find gives at most.")
(defconst romacs-agent-browser--match-limit 20 "Text matches one find gives at most.")
(defconst romacs-agent-browser--href-limit 10 "Elements whose link alone has the words one find gives at most.")
(defconst romacs-agent-browser--text-limit 30000 "Characters of text one call gives at most, whatever its limit.")
(defconst romacs-agent-browser--actions '("click" "type" "press" "select") "What browser_act does.")
(defconst romacs-agent-browser--moves '("back" "forward" "reload") "Where browser_navigate goes but a URL.")
(defconst romacs-agent-browser--hidden-questions '(alert confirm prompt before-unload file permission auth download)
  "The questions a hidden agent page answers itself.")

(defvar romacs-agent-browser--opened (make-hash-table)
  "The pages agents opened and have not shown: page id to (BUFFER . LAST-USED).")

(defvar romacs-agent-browser--owners (make-hash-table)
  "The pages agents opened, shown or not, and the pages those opened:
page id to the agent that opened it (`romacs-agent-browser--caller').")

(defvar romacs-agent-browser--downloads (make-hash-table)
  "The running downloads agents' answers told: download id to t.")

(defvar romacs-agent-browser--timer nil
  "The timer that closes agents' unused pages, while there are any.")

;;;; Checking (pure)

(defun romacs-agent-browser--arg (arguments name)
  "ARGUMENTS' NAME, JSON null as nil."
  (let ((value (gethash name arguments)))
    (unless (eq value :null) value)))

(defun romacs-agent-browser--check-act (action ref text fill question)
  "Refuse an act ACTION on the element REF with TEXT, after FILL, a vector
of [REF VALUE] pairs or nil, answering a question as QUESTION says, that
cannot be done; FILL's values and the keys to press are checked by
`romacs-agent-browser--fill-steps' and `romacs-agent-browser--presses'."
  (when (and fill (not (vectorp fill)))
    (user-error "fill is an array of [ref, value] pairs"))
  (unless (or action (and fill (> (length fill) 0)))
    (user-error "Give an action, or fields to fill"))
  (when (and action (not (member action romacs-agent-browser--actions)))
    (user-error "action is one of %s" (string-join romacs-agent-browser--actions ", ")))
  (when (and action (not ref) (not (equal action "press"))) (user-error "%s needs the ref of an element" action))
  (when (and (member action '("type" "press" "select")) (not text))
    (user-error "%s needs text: %s" action
                (pcase action ("type" "what to type") ("press" "the keys, as Emacs writes them (RET, TAB, <down>)")
                       (_ "the option's value or text"))))
  (when (and question (not (member question '("accept" "dismiss"))))
    (user-error "dialog is accept or dismiss")))

(defun romacs-agent-browser--fill-steps (fill)
  "FILL, a vector of [REF VALUE] pairs or nil, as a list of (REF . VALUE)
in its order, each VALUE as the page takes it."
  (cl-loop for pair across (or fill [])
           unless (and (vectorp pair) (= (length pair) 2) (natnump (aref pair 0)))
           do (user-error "fill's pairs are [ref, value]: %S" pair)
           collect (cons (aref pair 0) (romacs-agent-browser--fill-value (aref pair 1)))))

(defun romacs-agent-browser--presses (text)
  "The key presses TEXT, keys as Emacs writes them, makes."
  (mapcar #'romacs-agent-browser-key-press (romacs-agent-browser-keys text)))

(defun romacs-agent-browser--stopped-note (left action acted)
  "What a note says of an act a dialog stopped, with the fill steps LEFT,
and ACTION, not ACTED, still to do; nil when it stopped nothing."
  (let ((steps (append (mapcar (lambda (step) (format "fill %d" (car step))) left)
                       (and action (not acted) (list action)))))
    (and steps (format "A dialog interrupted %s%s" (car steps)
                       (if (cdr steps) (format "; not done: %s" (string-join (cdr steps) ", ")) "")))))

(defun romacs-agent-browser--read-options (arguments default)
  "The `romacs-browser-read' options ARGUMENTS ask for with include, find,
word, section, limit, offset and from; DEFAULT the include when they
name none (a section's is text), nil for no read then; `none' when
include is \"none\"."
  (let* ((arg (lambda (name) (romacs-agent-browser--arg arguments name)))
         (find (let ((find (string-trim (or (funcall arg "find") "")))) (and (not (string-empty-p find)) find)))
         (section (funcall arg "section"))
         (limit (funcall arg "limit"))
         (include (or (funcall arg "include") (and section "text") (and find "both") default)))
    (cond ((equal include "none") 'none)
          ((null include) nil)
          (t (let ((budgets (or (cdr (assoc include romacs-agent-browser--includes))
                                (user-error "include is one of %s, none"
                                            (string-join (mapcar #'car romacs-agent-browser--includes) ", ")))))
               (list :include include :find find :word (eq (funcall arg "word") t) :section section
                     :from (max 0 (or (funcall arg "from") 0)) :offset (max 0 (or (funcall arg "offset") 0))
                     :budget (if find romacs-agent-browser--find-budget (car budgets))
                     :textLimit (if limit (min (max 1 limit) romacs-agent-browser--text-limit) (cdr budgets))
                     :matchLimit romacs-agent-browser--match-limit :hrefLimit romacs-agent-browser--href-limit))))))

(defun romacs-agent-browser--check-move (url go state)
  "Refuse a move to URL, or GO in history, which a page's STATE cannot make."
  (cond ((and url go) (user-error "Give url or go, not both"))
        ((and (not url) (not (member go romacs-agent-browser--moves)))
         (user-error "Give url, or go: %s" (string-join romacs-agent-browser--moves ", ")))
        ((and (equal go "back") (not (plist-get state :can-go-back))) (user-error "There is no page to go back to"))
        ((and (equal go "forward") (not (plist-get state :can-go-forward))) (user-error "There is no page to go forward to"))))

(defun romacs-agent-browser--fill-value (value)
  "VALUE, a fill's JSON value, as the page takes it: a string, or a boolean."
  (cond ((stringp value) value)
        ((numberp value) (number-to-string value))
        ((memq value '(t :false)) value)
        (t (user-error "A field's value is a string, a number or a boolean: %S" value))))

;;;; Shaping (pure)

(defun romacs-agent-browser--read-object (page state read)
  "PAGE's READ (`romacs-browser-read''s) as an object, whether it loads
as its STATE says; JSON null for what READ has as nil."
  (romacs-agent-browser--with-read
   (romacs-mcp--object "page" page "url" (romacs-agent-browser--clip-url (plist-get read :url))
                       "title" (romacs-agent-browser--title (plist-get read :title) state)
                       "loading" (if (plist-get state :loading) t :false))
   read))

(defun romacs-agent-browser--question-line (plist ok &optional text)
  "The line that tells a page's question PLIST, answered OK or not, a
prompt accepted with TEXT."
  (format "%s: %s (%s)" (plist-get plist :type)
          (or (plist-get plist :message) (plist-get plist :url) (plist-get plist :origin) "")
          (cond ((not ok) "dismissed")
                ((eq (plist-get plist :type) 'prompt) (format "accepted: %S" (or text "")))
                (t "accepted"))))

(defun romacs-agent-browser--question-answer (plist policy)
  "Whether a hidden page answers its question PLIST yes, by POLICY, an
act's dialog argument or nil: an alert and leaving a page yes, a confirm
and a prompt as POLICY says, no by default, the rest no (a download is
not asked)."
  (pcase (plist-get plist :type)
    ('alert t)
    ('before-unload (not (equal policy "dismiss")))
    ((or 'confirm 'prompt) (equal policy "accept"))))

(defun romacs-agent-browser--idle (opened now limit)
  "The pages of OPENED, an alist (PAGE . LAST-USED), unused for LIMIT
seconds at NOW."
  (cl-loop for (page . used) in opened when (>= (- now used) limit) collect page))

;;;; Pages and buffers

(defun romacs-agent-browser--buffer (page)
  "The live buffer that owns PAGE, or nil."
  (romacs-browser-page-buffer page))

(defun romacs-agent-browser--caller ()
  "Who calls the current tool: its agent session's id, else its
connection, else nil."
  (let ((peer (plist-get romacs-mcp--active :peer)))
    (or (and (processp peer) (process-get peer 'romacs-agent-session)) peer)))

(defun romacs-agent-browser--seen ()
  "The pages the windows show, the one the user works in first."
  (let ((selected (if (minibuffer-window-active-p (selected-window)) (minibuffer-selected-window) (selected-window))))
    (delete-dups
     (cl-loop for window in (cons selected (cl-mapcan (lambda (frame) (window-list frame 'no-minibuffer))
                                                      (cons (selected-frame) (visible-frame-list))))
              for page = (and (window-live-p window) (buffer-local-value 'romacs-browser-page (window-buffer window)))
              when (and page (romacs-agent-browser--buffer page)) collect page))))

(defun romacs-agent-browser--page (arguments &optional dead)
  "The page ARGUMENTS name, or the one the user looks at; a dead one
only when DEAD."
  (require 'romacs-browser-read)
  (let* ((named (romacs-agent-browser--arg arguments "page"))
         (page (or named (car (romacs-agent-browser--seen))
                   (user-error "The user is looking at no web page; give a page (browser_pages lists them)")))
         (state (and (romacs-agent-browser--buffer page) (romacs-agent-browser--state page))))
    (cond ((null state) (user-error "No page %s; browser_pages lists them" page))
          ((and (plist-get state :dead) (not dead))
           (user-error "Page %s is dead: its browser ended or it crashed; close it, or open it again" page)))
    (when-let* ((kept (gethash page romacs-agent-browser--opened))) (setcdr kept (float-time)))
    page))

(defun romacs-agent-browser--keep (page buffer owner)
  "Keep PAGE, owned by the hidden BUFFER, as OWNER's agent page: its
buffer's end closes it, and it closes once unused for a while."
  (with-current-buffer buffer
    (add-hook 'kill-buffer-hook (lambda () (ignore-errors (romacs-browser-close-page page))) nil t))
  (puthash page (cons buffer (float-time)) romacs-agent-browser--opened)
  (puthash page owner romacs-agent-browser--owners)
  (unless (timerp romacs-agent-browser--timer)
    (setq romacs-agent-browser--timer (run-with-timer 60 60 #'romacs-agent-browser--reap))))

(defun romacs-agent-browser--forget (page)
  "Forget the agent's page PAGE, and kill its hidden buffer."
  (remhash page romacs-agent-browser--owners)
  (remhash page romacs-agent-browser--late)
  (remhash page romacs-agent-browser--last)
  (when-let* ((kept (gethash page romacs-agent-browser--opened)))
    (remhash page romacs-agent-browser--opened)
    (when (buffer-live-p (car kept)) (kill-buffer (car kept)))))

(defun romacs-agent-browser--reap ()
  "Close the agents' pages unused for `romacs-agent-browser-idle-close'
seconds, and forget those whose buffer is gone."
  (let ((opened nil))
    (maphash (lambda (page kept) (push (cons page (if (buffer-live-p (car kept)) (cdr kept) 0)) opened))
             romacs-agent-browser--opened)
    (mapc #'romacs-agent-browser--forget
          (romacs-agent-browser--idle opened (float-time) romacs-agent-browser-idle-close)))
  (when (zerop (hash-table-count romacs-agent-browser--opened))
    (cancel-timer romacs-agent-browser--timer)
    (setq romacs-agent-browser--timer nil)))

(defun romacs-agent-browser--claim (opener plist)
  "Keep the page OPENER opened, PLIST's :popup-page, hidden as OPENER is
when OPENER is an agent's hidden page: its buffer, else nil.  A dead
one is an agent's too, for browser_pages to say so."
  (let* ((page (plist-get plist :popup-page))
         (state (romacs-agent-browser--state page)))
    (when (and state (gethash opener romacs-agent-browser--opened))
      (let ((buffer (generate-new-buffer " *agent web*")))
        (romacs-browser-own-page page buffer)
        (romacs-agent-browser--keep page buffer (gethash opener romacs-agent-browser--owners))
        (unless (plist-get state :dead) (romacs-browser--hidden page nil))
        buffer))))

(defun romacs-agent-browser--answers-p (page plist)
  "Whether PAGE answers its question PLIST itself: an agent's hidden
page does, a download's where it goes too."
  (and (gethash page romacs-agent-browser--opened)
       (memq (plist-get plist :type) romacs-agent-browser--hidden-questions)
       t))

(defun romacs-agent-browser--save (plist)
  "Save the download a page's question PLIST asks about where the user's
downloads go, without asking or telling the user: its start tells it
\(`romacs-agent-browser--hear')."
  (require 'romacs-browser-downloads)
  (let* ((id (plist-get plist :download))
         (file (let ((romacs-browser-download-prompt nil)) (romacs-browser-downloads-destination plist))))
    (romacs-browser-downloads-quietly id)
    (unless (ignore-errors (romacs-browser-answer (plist-get plist :prompt) t (list file)) t)
      (romacs-browser-downloads-release id file))))

(defun romacs-agent-browser--claim-question (page plist)
  "Answer PAGE's question PLIST when PAGE answers it itself, as the act
waiting on PAGE says, and tell it in PAGE's next answer; else nil.  An
act waiting on PAGE then waits a moment for a load to start, not more."
  (when (romacs-agent-browser--answers-p page plist)
    (let ((watch (cl-find page romacs-agent-browser--watches :key #'car)))
      (if (eq (plist-get plist :type) 'download)
          (romacs-agent-browser--save plist)
        (let ((ok (romacs-agent-browser--question-answer plist (plist-get (cdr watch) :question)))
              (text (or (plist-get (cdr watch) :answer-text) (plist-get plist :default) "")))
          (ignore-errors
            (romacs-browser-answer (plist-get plist :prompt) ok
                                   (and ok (eq (plist-get plist :type) 'prompt) (list text))))
          (romacs-agent-browser--tell page :questions (romacs-agent-browser--question-line plist ok text))))
      (when watch
        (when (eq (plist-get (cdr watch) :kind) 'act)
          (setcdr watch (plist-put (cdr watch) :until-start
                                   (min (plist-get (cdr watch) :until-start)
                                        (+ (float-time) romacs-agent-browser--answered-start)))))
        (romacs-mcp-deferred-wake))
      t)))

(defun romacs-agent-browser--hear (page type plist)
  "Tell the waits on PAGE its event TYPE with PLIST; forget it once closed.
A page an agent opened, or one a tool waits on, tells the pages it opens
and the downloads it starts; a download's later changes tell nothing,
and its id is forgotten once it ends, or once a page dies, as a new
browser counts ids from 1 again."
  (when (eq type 'closed) (romacs-agent-browser--forget page))
  (when (eq type 'dead) (clrhash romacs-agent-browser--downloads))
  (let* ((told (or (gethash page romacs-agent-browser--owners) (cl-find page romacs-agent-browser--watches :key #'car)))
         (id (plist-get plist :download))
         (started (and (eq type 'download) (not (member (plist-get plist :path) '(nil "")))
                       (not (gethash id romacs-agent-browser--downloads)))))
    (when told
      (pcase type
        ('popup (let ((opened (cons (plist-get plist :popup-page) (plist-get plist :url))))
                  (romacs-agent-browser--tell page :opened opened (format "opened page %s %s" (car opened)
                                                                          (romacs-agent-browser--clip-url (cdr opened))))))
        ('download (when started
                     (puthash id t romacs-agent-browser--downloads)
                     (let ((file (plist-get plist :path)))
                       (romacs-agent-browser--tell page :downloads file (format "download: %s" file)))))))
    (when (and (eq type 'download) (memq (plist-get plist :status) '(complete canceled interrupted)))
      (remhash id romacs-agent-browser--downloads))
    (unless (or (and (eq type 'prompt) (romacs-agent-browser--answers-p page plist))
                (and (eq type 'download) (not started)))
      (let ((woken nil))
        (dolist (watch romacs-agent-browser--watches)
          (when (eql (car watch) page)
            (setcdr watch (romacs-agent-browser--heard (cdr watch) type plist))
            (setq woken t)))
        (when woken (romacs-mcp-deferred-wake))))))

(defun romacs-agent-browser--listen ()
  "Hear the pages' events, keep what agents' hidden pages open hidden,
and answer their questions."
  (add-hook 'romacs-browser-page-functions #'romacs-agent-browser--hear)
  (add-hook 'romacs-browser-popup-claim-functions #'romacs-agent-browser--claim)
  (add-hook 'romacs-browser-dialogs-claim-functions #'romacs-agent-browser--claim-question))

(defun romacs-agent-browser--show (page)
  "Make PAGE's buffer a browser buffer and show it beside what the user
is in; the refs it gave stay."
  (require 'romacs-browser-show)
  (remhash page romacs-agent-browser--opened)
  (romacs-browser-show-page-in-buffer (romacs-agent-browser--buffer page)))

;;;; The tools' work

(defun romacs-agent-browser--open (arguments)
  "Open the page ARGUMENTS name, in a hidden buffer unless shown."
  (require 'romacs-browser-read)
  (require 'romacs-browser-url)
  (let* ((url (romacs-browser-url-from-input (romacs-agent-browser--arg arguments "url")))
         (read (romacs-agent-browser--read-options arguments nil))
         (buffer (generate-new-buffer " *agent web*"))
         (page (condition-case err (romacs-browser-open-page url buffer)
                 (error (kill-buffer buffer) (signal (car err) (cdr err))))))
    (if (eq (romacs-agent-browser--arg arguments "show") t)
        (progn (puthash page (romacs-agent-browser--caller) romacs-agent-browser--owners)
               (romacs-agent-browser--show page))
      (romacs-agent-browser--keep page buffer (romacs-agent-browser--caller)))
    (romacs-agent-browser--listen)
    (romacs-agent-browser--wait (romacs-agent-browser--watch page 'session nil :read read
                                                             :new-document (romacs-agent-browser--new-document-p url nil)
                                                             :label "browser_open"))))

(defun romacs-agent-browser--pages (_arguments)
  "The pages there are: the user's browser buffers' and agents'."
  (require 'romacs-browser)
  (let ((seen (romacs-agent-browser--seen))
        (caller (romacs-agent-browser--caller)))
    (romacs-mcp--object
     "pages" (vconcat (cl-loop for page in (romacs-browser-pages)
                               for state = (romacs-agent-browser--state page)
                               when state collect
                               (romacs-mcp--object
                                "page" page "url" (romacs-agent-browser--clip-url (plist-get state :url))
                                "title" (plist-get state :title)
                                "shown" (if (memq page seen) t :false)
                                "hidden" (if (gethash page romacs-agent-browser--opened) t :false)
                                "mine" (if (equal (gethash page romacs-agent-browser--owners 'nobody) caller) t :false)
                                "dead" (if (plist-get state :dead) t :false)))))))

(defun romacs-agent-browser--snapshot (arguments)
  "The page ARGUMENTS name, read as they ask, and what it did after the
last answer on it, as `earlier'."
  (let ((page (romacs-agent-browser--page arguments))
        (read (romacs-agent-browser--read-options arguments (caar romacs-agent-browser--includes))))
    (when (eq read 'none) (user-error "include is what to read: none reads nothing"))
    (let ((answer (romacs-agent-browser--read-object page (romacs-browser-page-state page) (romacs-browser-read page read)))
          (earlier (romacs-agent-browser--take-late page)))
      (when earlier (puthash "earlier" (string-join earlier "\n") answer))
      answer)))

(defun romacs-agent-browser--fill-one (page ref value)
  "Set PAGE's field REF to VALUE as typing or choosing would, and return
its elements line after, or `REF (gone)' when it went meanwhile."
  (let ((did (romacs-browser-read-act page ref 'fill value)))
    (pcase (plist-get did :error)
      ((guard (plist-get did :gone)) (user-error "Element %s is gone: take a new browser_snapshot" ref))
      ("no-option" (user-error "Element %s has no option %s: %s" ref value (string-join (plist-get did :options) ", ")))
      ("not-a-checkbox" (user-error "Element %s takes text, not true or false" ref))
      ('nil)
      (_ (user-error "Element %s is no field to fill" ref)))
    (or (if (plist-get did :type)
            (progn (romacs-browser-call page "Input.insertText" (list :text value) 5)
                   (plist-get (romacs-browser-read-state page ref) :line))
          (plist-get did :line))
        (format "%d (gone)" ref))))

(defun romacs-agent-browser--press (page press)
  "Press PRESS, as `romacs-agent-browser-key-press' gives it, on PAGE.
Through DevTools, as the browser's own keys are not: a page the session
hides holds those until it is shown."
  (pcase-let ((`(,key ,code ,text ,modifiers) press))
    (romacs-browser-call page "Input.dispatchKeyEvent"
                         (append (list :type (if text "keyDown" "rawKeyDown") :key key
                                       :windowsVirtualKeyCode code :modifiers modifiers)
                                 (and text (list :text text :unmodifiedText text)))
                         5)
    (romacs-browser-call page "Input.dispatchKeyEvent"
                         (list :type "keyUp" :key key :windowsVirtualKeyCode code :modifiers modifiers) 5)))

(defun romacs-agent-browser--perform (page action ref text presses)
  "Do ACTION to PAGE's element REF, with TEXT, or PRESSES for a press: a
plist of what it did, `romacs-browser-read-act''s, with :fields, the
lines of the fields it set, and :note."
  (pcase action
    ("click" (let ((did (romacs-browser-read-act page ref 'click)))
               (when (plist-get did :gone) (user-error "Element %s is gone: take a new browser_snapshot" ref))
               did))
    ((or "type" "select") (list :fields (list (romacs-agent-browser--fill-one page ref text))))
    ("press" (let ((gone (and ref (plist-get (romacs-browser-read-act page ref 'focus) :gone))))
               (dolist (press presses) (romacs-agent-browser--press page press))
               (and gone (list :note (format "Element %s is gone: pressed on the element that has the focus" ref)))))))

(defun romacs-agent-browser--act (arguments)
  "Fill the fields and do the act ARGUMENTS name, and answer once what it
did is in."
  (let* ((page (romacs-agent-browser--page arguments))
         (action (romacs-agent-browser--arg arguments "action"))
         (ref (romacs-agent-browser--arg arguments "ref"))
         (text (romacs-agent-browser--arg arguments "text"))
         (fill (romacs-agent-browser--arg arguments "fill"))
         (question (romacs-agent-browser--arg arguments "dialog")))
    (romacs-agent-browser--check-act action ref text fill question)
    (let ((left (romacs-agent-browser--fill-steps fill))
          (presses (and (equal action "press") (romacs-agent-browser--presses text)))
          (read (romacs-agent-browser--read-options arguments nil)))
      (romacs-agent-browser--listen)
      (let ((before (romacs-agent-browser--head page 1))
            (since (float-time))
            (fields nil) (did nil) (acted nil) (asked nil))
        (condition-case err
            (progn
              (while left
                (push (romacs-agent-browser--fill-one page (caar left) (cdar left)) fields)
                (pop left))
              (setq since (float-time))
              (when action
                (setq acted t did (romacs-agent-browser--perform page action ref text presses))))
          (error (unless (romacs-browser-asking-error-p err) (signal (car err) (cdr err)))
                 (setq asked t)))
        (romacs-agent-browser--wait
         (romacs-agent-browser--watch page 'act (romacs-agent-browser--act-start action did asked)
                                      :before before :since since :question question
                                      :answer-text (and (member action '(nil "click")) text)
                                      :routes (plist-get did :routes) :new-document (plist-get did :loads)
                                      :press (equal action "press") :read read
                                      :label (if action (format "browser_act %s%s" action (if ref (format " %s" ref) ""))
                                               "browser_act fill")
                                      :fields (append (nreverse fields) (plist-get did :fields))
                                      :note (let ((notes (delq nil (list (plist-get did :note)
                                                                         (and asked (romacs-agent-browser--stopped-note
                                                                                     left action acted))))))
                                              (and notes (string-join notes ". ")))))))))

(defun romacs-agent-browser--navigate (arguments)
  "Load the URL ARGUMENTS name, or go back, forward or reload."
  (require 'romacs-browser-url)
  (let* ((page (romacs-agent-browser--page arguments))
         (url (romacs-agent-browser--arg arguments "url"))
         (go (romacs-agent-browser--arg arguments "go"))
         (read (romacs-agent-browser--read-options arguments nil))
         (state (romacs-browser-page-state page))
         (target (progn (romacs-agent-browser--check-move url go state)
                        (and url (romacs-browser-url-from-input url))))
         (watch (progn (romacs-agent-browser--listen)
                       (romacs-agent-browser--watch page 'session nil
                                                    :before (romacs-agent-browser--head page) :read read
                                                    :new-document (or (equal go "reload")
                                                                      (romacs-agent-browser--new-document-p
                                                                       target (plist-get state :url)))
                                                    :label (format "browser_navigate %s"
                                                                   (or (romacs-agent-browser--clip-url url) go))))))
    (condition-case err
        (if url
            (romacs-browser-navigate page target)
          (romacs-browser--go page (intern go)))
      ((error quit) (romacs-agent-browser--unwatch watch) (signal (car err) (cdr err))))
    (romacs-agent-browser--wait watch)))

(defun romacs-agent-browser--show-tool (arguments)
  "Show the page ARGUMENTS name to the user."
  (let ((page (romacs-agent-browser--page arguments)))
    (romacs-agent-browser--show page)
    (romacs-agent-browser--answer-object page (romacs-agent-browser--state page) (romacs-agent-browser--head page)
                                         nil nil nil nil)))

(defun romacs-agent-browser--screenshot (arguments)
  "A PNG of what the page ARGUMENTS name shows: its file."
  (let* ((page (romacs-agent-browser--page arguments))
         (data (or (plist-get (romacs-browser-call page "Page.captureScreenshot" '(:format "png") 10) :data)
                   (error "The page gave no picture")))
         (file (make-temp-file "romacs-web-" nil ".png")))
    (condition-case err
        (let ((coding-system-for-write 'binary))
          (write-region (base64-decode-string data) nil file nil 'silent))
      (error (delete-file file) (signal (car err) (cdr err))))
    (romacs-mcp--object "page" page "path" file)))

(defun romacs-agent-browser--call (page method params timeout)
  "Call the DevTools METHOD on PAGE with PARAMS, an object, and return its
result as one, waiting TIMEOUT seconds at most."
  (json-parse-string (romacs-browser--call page method (romacs-browser-json params) timeout)
                     :object-type 'hash-table :null-object :null :false-object :false))

(defun romacs-agent-browser--eval (arguments)
  "The value of the page's script ARGUMENTS give."
  (let* ((page (romacs-agent-browser--page arguments))
         (reply (romacs-agent-browser--call
                 page "Runtime.evaluate"
                 (romacs-mcp--object "expression" (romacs-agent-browser--arg arguments "expression")
                                     "returnByValue" t "awaitPromise" t "userGesture" t)
                 10))
         (thrown (gethash "exceptionDetails" reply))
         (result (gethash "result" reply)))
    (when thrown
      (user-error "The script threw: %s" (let ((exception (gethash "exception" thrown)))
                                           (or (and (hash-table-p exception) (gethash "description" exception))
                                               (gethash "text" thrown)))))
    (romacs-mcp--object "value" (or (gethash "unserializableValue" result) (gethash "value" result :null)))))

(defun romacs-agent-browser--cdp (arguments)
  "The result of the DevTools call ARGUMENTS give."
  (let ((page (romacs-agent-browser--page arguments)))
    (romacs-agent-browser--call page (romacs-agent-browser--arg arguments "method")
                                (or (romacs-agent-browser--arg arguments "params") (romacs-mcp--object))
                                10)))

(defun romacs-agent-browser--close-pages (arguments)
  "The pages ARGUMENTS name to close, page or pages, each once and there."
  (let ((one (romacs-agent-browser--arg arguments "page"))
        (many (romacs-agent-browser--arg arguments "pages")))
    (cond ((and one many) (user-error "Give page or pages, not both"))
          (one (list (romacs-agent-browser--page arguments t)))
          ((not (and (vectorp many) (> (length many) 0) (seq-every-p #'natnump many)))
           (user-error "Give page, or pages: a list of page numbers"))
          (t (mapcar (lambda (page) (romacs-agent-browser--page (romacs-mcp--object "page" page) t))
                     (delete-dups (append many nil)))))))

(defun romacs-agent-browser--close (arguments)
  "Close the page ARGUMENTS name, or the pages, and their buffers: none
unless all are there."
  (let ((many (romacs-agent-browser--arg arguments "pages"))
        (pages (romacs-agent-browser--close-pages arguments)))
    (dolist (page pages)
      (when-let* ((buffer (romacs-agent-browser--buffer page))) (kill-buffer buffer))
      (romacs-agent-browser--forget page))
    (if many
        (romacs-mcp--object "pages" (vconcat pages) "closed" t)
      (romacs-mcp--object "page" (car pages) "closed" t))))

;;;; The tools

(defun romacs-agent-browser--schema (properties required)
  "A closed object schema of PROPERTIES, each (NAME . TYPE), TYPE a JSON
type's name or a schema, and REQUIRED, their names."
  (romacs-mcp--object
   "type" "object"
   "properties" (apply #'romacs-mcp--object
                       (cl-loop for (name . type) in properties
                                append (list name (if (hash-table-p type) type (romacs-mcp--object "type" type)))))
   "required" (vconcat required) "additionalProperties" :false))

(defconst romacs-agent-browser--fill-schema
  (romacs-mcp--object
   "type" "array"
   "items" (romacs-mcp--object
            "type" "array" "minItems" 2 "maxItems" 2
            "items" (romacs-mcp--object "anyOf" (vector (romacs-mcp--object "type" "number")
                                                        (romacs-mcp--object "type" "string")
                                                        (romacs-mcp--object "type" "boolean")))))
  "The schema of an act's fill: [ref, value] pairs.")

(defmacro romacs-agent-browser--tool (name description properties required function &rest annotations)
  "Register browser tool NAME, which FUNCTION answers."
  (declare (indent 1))
  `(romacs-mcp-register-tool
    ,name ,description
    (romacs-agent-browser--schema (append '(("instance" . "string")) ,properties) ,required)
    (lambda (arguments) (romacs-mcp--instance arguments) (,function arguments))
    ,@annotations))

(defconst romacs-agent-browser--which
  "page: its id (browser_pages); none: the page the user looks at."
  "How a tool's description says which page it acts on.")

(defconst romacs-agent-browser--reading
  '(("include" . "string") ("find" . "string") ("word" . "boolean") ("section" . "string") ("limit" . "integer")
    ("offset" . "integer") ("from" . "integer"))
  "The arguments that say how to read a page
\(`romacs-agent-browser--read-options').")

(defconst romacs-agent-browser--inline
  "The answer reads the page too when include, find or section is given, as browser_snapshot does (include none reads nothing); else an answer about a new document has its outline, and one about a dialog it opened the elements, the dialog's \
first; dialog names the dialog open. Anything a page did after an earlier answer comes as earlier: what it did, after which answer. "
  "How a tool's description says its answer reads the page.")

(romacs-agent-browser--tool "browser_open"
  (concat "Open a web page in the user's browser, logged in as the user is, and answer its page id, url and title once \
it loaded and settled. url: a URL (data: and about: too), a host, or words to search. Hidden unless show is true, \
which shows it beside what the user does without taking their focus, for them to watch or take over (a captcha, a \
login). Pages it opens stay hidden too; a hidden page's dialogs never reach the user (browser_act answers them), \
and its downloads are saved in the user's download directory. " romacs-agent-browser--inline)
  (append '(("url" . "string") ("show" . "boolean")) romacs-agent-browser--reading) '("url") romacs-agent-browser--open)

(romacs-agent-browser--tool "browser_pages"
  "The web pages there are: the user's browser buffers and agents' pages, each with its id (a page another page \
opened has a large one), url, title, whether a window shows it, whether it is an agent's hidden page, and whether \
you opened it (mine)."
  nil nil romacs-agent-browser--pages (romacs-mcp--object "readOnlyHint" t))

(romacs-agent-browser--tool "browser_snapshot"
  (concat "Read a page, as little as you need. include: both (default: a first page of elements and of text), \
outline (its headings, each `INDEX @OFFSET # HEADING', and how many elements), elements, or text. section: a \
heading's index or name, for its section's text alone (no heading of that name: the stretch where its words occur \
most, with a note). limit: characters of text (default 7000). find: words, all of them (whole words when word is \
true), which gives instead where the text has them near each other (@offset [section index and heading] and the \
text around; from offset on, next where the rest start, of matchCount; where no place has them all, the places \
with the most of them, with a note of how many) and the elements whose name has them, else \
whose name and link; include elements or text gives only those. find with include elements is the cheapest way to \
a link or a field. Elements are lines `REF ROLE NAME', with ` (CONTEXT)' (when others share its role and name: \
its card's heading, row text, link or text, which find searches too when the name has one of the words), ` -> HREF', \
` [x]'/` [ ]' (checked), ` = VALUE' (a password's never), ` {OPTIONS}' and ` [focused]' as they have them; ROLE is \
link, button, select, or an input's type (text, checkbox, radio, email, date...). An open dialog's elements come \
first. A ref names one element for the life of the page: one from before a new document is gone; a link, or a \
button in a dialog or with a context, the page drew again is found again when it is the only one alike. Paging: \
from (next_from: a position in the list, not a ref, where the rest start, of elementCount) and offset (next: where the rest of the text starts, of textLength); null at the end. Headings in the text are marked # as in Markdown. "
          romacs-agent-browser--which)
  (cons '("page" . "integer") romacs-agent-browser--reading)
  nil romacs-agent-browser--snapshot (romacs-mcp--object "readOnlyHint" t))

(romacs-agent-browser--tool "browser_act"
  (concat "Act on a page's elements by their snapshot refs, as the user would, and answer once what the act loads \
is in and the page settled: its url and title, changed (url, content, fields or nothing), the fields' lines after \
(fields), pages it opened (opened), the dialogs it answered (dialogs), the files it downloaded (downloads), and after \
a press the element that has the focus (focus). fill, set first: [ref, value] pairs, in their order: text for a text \
field (replaces its text), a date, time, number or \
color; an option's value or text for a select; true or false for a checkbox or radio. action, after: click; type \
(replaces the field's text with text); press (text is keys as Emacs writes them, RET, TAB, <down>, C-a, sent to \
the element ref focuses, else to the one that has the focus); select (the option whose value or text is text). \
dialog: accept or dismiss a confirm or prompt the act brings up on a hidden page (default: alerts accepted, the \
rest dismissed); a click's text is what an accepted prompt answers. " romacs-agent-browser--inline
          romacs-agent-browser--which)
  (append `(("page" . "integer") ("ref" . "integer") ("action" . "string") ("text" . "string")
            ("fill" . ,romacs-agent-browser--fill-schema) ("dialog" . "string"))
          romacs-agent-browser--reading)
  nil romacs-agent-browser--act)

(romacs-agent-browser--tool "browser_navigate"
  (concat "Load url in a page, or go back, forward or reload, and answer its url and title once loaded and settled. "
          romacs-agent-browser--inline romacs-agent-browser--which)
  (append '(("page" . "integer") ("url" . "string") ("go" . "string")) romacs-agent-browser--reading)
  nil romacs-agent-browser--navigate)

(romacs-agent-browser--tool "browser_show"
  (concat "Show a page to the user beside what they do, without taking their focus: for them to watch, or to \
take over (a captcha, a login). Once shown it is theirs, as any browser buffer. " romacs-agent-browser--which)
  '(("page" . "integer")) nil romacs-agent-browser--show-tool)

(romacs-agent-browser--tool "browser_screenshot"
  (concat "Make a PNG of what a page shows and answer its path, for you to look at. " romacs-agent-browser--which)
  '(("page" . "integer")) nil romacs-agent-browser--screenshot (romacs-mcp--object "readOnlyHint" t))

(romacs-agent-browser--tool "browser_eval"
  (concat "The JSON value of a JavaScript expression in a page, a promise's once it settles; NaN, Infinity, -0 \
and big integers as their text. " romacs-agent-browser--which)
  '(("page" . "integer") ("expression" . "string")) '("expression") romacs-agent-browser--eval)

(romacs-agent-browser--tool "browser_cdp"
  (concat "Call a Chrome DevTools Protocol method on a page with params, and answer its result. "
          romacs-agent-browser--which)
  '(("page" . "integer") ("method" . "string") ("params" . "object")) '("method") romacs-agent-browser--cdp)

(romacs-agent-browser--tool "browser_close"
  "Close a page, dead or alive, and its buffer; pages: several at once, none unless all are there."
  `(("page" . "integer") ("pages" . ,(romacs-mcp--object "type" "array" "items" (romacs-mcp--object "type" "integer"))))
  nil romacs-agent-browser--close)

(provide 'romacs-agent-browser)
;;; romacs-agent-browser.el ends here
