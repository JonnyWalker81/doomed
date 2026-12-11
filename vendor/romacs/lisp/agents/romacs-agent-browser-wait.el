;;; romacs-agent-browser-wait.el --- Agents' browser answers, once in  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; When the agents' browser tools (romacs-agent-browser.el) answer, and
;; what with.  Waits are deferred answers, woken by the page's events
;; (`romacs-browser-page-functions'): the editor runs meanwhile.  A load
;; the session asked for (open, navigate, back) ends once the page loaded
;; after it started, or the browser counts that load ended
;; (`romacs-browser-load-ended').  A load an act starts is the page's own:
;; a click says whether it started one or opens a page, and its answer
;; waits for that; a key press cannot say, so its answer waits
;; `romacs-agent-browser--press-start' seconds for a load to start.
;; Then an answer waits until the document had no change for
;; `romacs-agent-browser--quiet' milliseconds, for the title and content
;; its scripts put in, at most `romacs-agent-browser--settle-seconds'; a
;; page a click routed, until its title changes, or the document stayed
;; quiet `romacs-agent-browser--title-wait' more, else its answer says the
;; title may be the one before; a load that left the document as it was,
;; until a download starts.  Nothing waits on the network: a page's
;; long-lived requests (mail, chat, streams) would hold every answer.
;;
;; What a page does while a tool waits on it (a dialog it answered, a
;; download, a page it opened) is that tool's answer's; what it does
;; after, the next answer tells apart, as `earlier' (what came after
;; which answer).  An answer reads the page too when its tool asks
;; (`romacs-browser-read'), and its outline when it is of a new document.

;;; Code:

(require 'cl-lib)
(require 'romacs-mcp)

(declare-function romacs-browser-load-ended "romacs-browser" (page))
(declare-function romacs-browser-page-state "prims/browser.rs" (id))
(declare-function romacs-browser-read-head "romacs-browser-read" (page &optional timeout focus))
(declare-function romacs-browser-read "romacs-browser-read" (page options &optional timeout))

(defconst romacs-agent-browser--load-seconds 30 "Seconds a tool waits for a load before it answers anyway.")

(defconst romacs-agent-browser--click-start 2
  "Seconds a click's load, or the page it opens, has to start once the
click said it would.")

(defconst romacs-agent-browser--press-start 0.2 "Seconds a key press's answer waits for a load to start.")

(defconst romacs-agent-browser--question-start 1
  "Seconds an act a question stopped waits for it, and for a load to
start once it is answered.")

(defconst romacs-agent-browser--answered-start 0.3 "Seconds a load has to start once a hidden page's question is answered.")

(defconst romacs-agent-browser--quiet 150 "Milliseconds a document goes unchanged before an answer counts it settled.")

(defconst romacs-agent-browser--settle-seconds 1.5
  "Seconds an answer waits at most for its page to settle, but one a
click routed (`romacs-agent-browser--route-seconds').")

(defconst romacs-agent-browser--route-seconds 2.5
  "Seconds an answer waits at most for a page a click routed to settle,
and take its new title.")

(defconst romacs-agent-browser--title-wait 1500
  "Milliseconds after its document went quiet an answer waits at most for
the new title of a page a click routed to another URL: a router may
fetch the page that long before it renders it.")

(defconst romacs-agent-browser--head-seconds 0.5
  "Seconds a wait gives its page to say its head: the editor waits
meanwhile.")

(defconst romacs-agent-browser--look-again 0.1
  "Seconds between two looks at a page that settles.")

(defconst romacs-agent-browser--read-seconds 1
  "Seconds an answer gives its page to be read: the editor waits meanwhile.")

(defconst romacs-agent-browser--outline-budget 1500
  "Bytes of outline an answer about a new document gives at most.")

(defconst romacs-agent-browser--dialog-budget 2000
  "Bytes of elements an answer about a dialog it opened gives at most.")

(defconst romacs-agent-browser--url-limit 200 "Characters of a URL an answer gives at most.")

(defconst romacs-agent-browser--late-limit 20 "Lines of what came late one page keeps at most.")

(defvar romacs-agent-browser--late (make-hash-table)
  "What pages did while no tool waited on them, for their next answer:
page id to its lines, oldest first.")

(defvar romacs-agent-browser--last (make-hash-table)
  "The last answer each page gave: page id to what it answered.")

(defvar romacs-agent-browser--watches nil
  "The waits on pages' events: each (PAGE . WATCH), WATCH a plist the
events update (`romacs-agent-browser--heard').")

;;;; Deciding (pure)

(defun romacs-agent-browser--clip-url (url)
  "URL, cut to `romacs-agent-browser--url-limit' characters; a long data:
URL as its media type and size."
  (cond ((not (stringp url)) url)
        ((and (string-prefix-p "data:" url t) (> (length url) 60))
         (let ((bytes (string-bytes url)))
           (format "%s\u2026(%s)" (substring url 0 (min 40 (1+ (or (string-search "," url) 39))))
                   (if (< bytes 1000) (format "%d B" bytes) (format "%.1f kB" (/ bytes 1000.0))))))
        ((> (length url) romacs-agent-browser--url-limit)
         (concat (substring url 0 (1- romacs-agent-browser--url-limit)) "\u2026"))
        (t url)))

(defun romacs-agent-browser--title (title state)
  "A page's TITLE as its document says it, else as its STATE does, as
the browser lists it."
  (if (string-empty-p (or title "")) (plist-get state :title) title))

(defun romacs-agent-browser--mark-focus (fields focus)
  "FIELDS, lines, with the one of the element FOCUS, a line, marked
focused."
  (let ((ref (and focus (car (split-string focus " ")))))
    (mapcar (lambda (line) (if (and ref (string-prefix-p (concat ref " ") line)) (concat line " [focused]") line))
            fields)))

(defun romacs-agent-browser--answer-object (page state head note told before fields)
  "PAGE's answer: its URL and title as its document's HEAD (as
`romacs-browser-read-head' gives it) says them, else as its STATE does,
whether it loads, and NOTE; what it TOLD, a plist: the :questions it
answered, the pages it :opened (objects), its :downloads, and the
element that has the :focus, lines; what changed since
the head BEFORE an act (a new document with the same URL is new
content, and a fill alone changes fields), and the act's FIELDS, lines."
  (let ((answer (romacs-mcp--object "page" page
                                    "url" (romacs-agent-browser--clip-url (or (plist-get head :url) (plist-get state :url)))
                                    "title" (romacs-agent-browser--title (plist-get head :title) state)
                                    "loading" (if (plist-get state :loading) t :false)))
        (note (if (plist-get state :dead)
                  "The page is dead: its browser could not start, or it crashed (open it again)"
                note)))
    (when before
      (puthash "changed" (cond ((null head) "unknown")
                               ((not (equal (plist-get head :url) (plist-get before :url))) "url")
                               ((not (equal (plist-get head :token) (plist-get before :token))) "content")
                               ((/= (plist-get head :mutations) (plist-get before :mutations)) "content")
                               ((not (equal (plist-get head :dialogId) (plist-get before :dialogId))) "content")
                               (fields "fields")
                               (t "nothing"))
               answer))
    (when (plist-get head :dialog) (puthash "dialog" (plist-get head :dialog) answer))
    (when fields (puthash "fields" (string-join fields "\n") answer))
    (when (plist-get told :questions) (puthash "dialogs" (string-join (plist-get told :questions) "\n") answer))
    (when (plist-get told :opened) (puthash "opened" (vconcat (plist-get told :opened)) answer))
    (when (plist-get told :downloads) (puthash "downloads" (string-join (plist-get told :downloads) "\n") answer))
    (when (plist-get told :focus) (puthash "focus" (plist-get told :focus) answer))
    (when note (puthash "note" note answer))
    answer))

(defun romacs-agent-browser--inline (watch changed dialog)
  "What the answer to WATCH reads of its page, `romacs-browser-read'
options, or nil: what its tool asked for (WATCH's :read), else, when it
is about a new document (a load the session asked for that did not
become a download, or an act whose answer says CHANGED \"url\"), its
outline, and when it opened a DIALOG, the elements, the dialog's first."
  (let ((read (plist-get watch :read)))
    (cond ((eq read 'none) nil)
          (read read)
          ((plist-get watch :downloaded) nil)
          ((or (eq (plist-get watch :kind) 'session) (equal changed "url"))
           (list :include "outline" :budget romacs-agent-browser--outline-budget))
          (dialog (list :include "elements" :from 0 :budget romacs-agent-browser--dialog-budget)))))

(defun romacs-agent-browser--with-read (answer read)
  "ANSWER, an object, with what READ (`romacs-browser-read''s) has but
the head, and notes of READ's error (no section, or no read), of a
section it took by its words and of matches with only some of them."
  (cl-loop for (key value) on read by #'cddr
           unless (memq key '(:url :title :mutations :quiet :token :focus :dialogId :error :sectionBy :matchBy))
           do (puthash (substring (symbol-name key) 1) (if (null value) :null value) answer))
  (let* ((error (plist-get read :error))
         (most (plist-get read :matchBy))
         (notes (delq nil (list (gethash "note" answer)
                                (if (equal error "no-section")
                                    "No such section, nor one with its words: the outline lists them"
                                  error)
                                (and (plist-get read :sectionBy)
                                     "No heading has that name: this is the stretch where its words occur most")
                                (and most (format "No place has all %d words near each other: these have %d of them"
                                                  (elt most 1) (elt most 0)))))))
    (when notes (puthash "note" (string-join notes ". ") answer)))
  answer)

(defun romacs-agent-browser--late-line (label line)
  "LINE, of what a page did, as what came after the answer LABEL."
  (if label (format "after %s: %s" label line) line))

(defun romacs-agent-browser--heard (watch type plist)
  "WATCH after its page's event TYPE with PLIST: :started once it loads
\(:seen-loading when a state said so, which drops a :loaded heard
before), :loaded once a load ended, :moved once its URL is no longer
the one before the act (WATCH's :before), :gone the event that ended
the page, :asked what it asks the user (not where a download goes),
:popped once it opened a page, :downloaded once a download started."
  (pcase type
    ('state (let* ((before (plist-get (plist-get watch :before) :url))
                   (url (plist-get plist :url))
                   (watch (if (and before url (not (equal url before))) (plist-put watch :moved t) watch)))
              (if (plist-get plist :loading)
                  (plist-put (plist-put (plist-put watch :started t) :seen-loading t) :loaded nil)
                (if (plist-get watch :started) (plist-put watch :loaded t) watch))))
    ((or 'load-finished 'load-failed) (plist-put (plist-put watch :started t) :loaded t))
    ((or 'crashed 'dead 'closed 'start-failed) (plist-put watch :gone type))
    ('prompt (if (eq (plist-get plist :type) 'download) watch
               (plist-put watch :asked (let ((message (plist-get plist :message)))
                                         (if (and message (not (string-empty-p message))) message
                                           (format "%s" (plist-get plist :type)))))))
    ('popup (plist-put watch :popped t))
    ('download (plist-put (plist-put watch :downloaded t) :look-at nil))
    (_ watch)))

(defun romacs-agent-browser--verdict (watch now ended)
  "What a wait does with WATCH at NOW: `done', `late' (answer though it
loads), `extend' (wait for the load that started) or `wait'.  ENDED says
the browser counts the session's load ended (a `session' wait's)."
  (cond ((or (plist-get watch :gone) (plist-get watch :asked) (plist-get watch :downloaded)) 'done)
        ((eq (plist-get watch :kind) 'session)
         (cond ((and (plist-get watch :loaded) (or ended (plist-get watch :seen-loading))) 'done)
               ((>= now (plist-get watch :until)) 'late)
               (t 'wait)))
        ((plist-get watch :loaded) 'done)
        ((not (plist-get watch :started))
         (if (or (plist-get watch :popped) (plist-get watch :moved) (>= now (plist-get watch :until-start))) 'done 'wait))
        ((>= now (plist-get watch :until)) 'late)
        (t 'extend)))

(defun romacs-agent-browser--wake-at (watch verdict now)
  "When a wait whose WATCH is VERDICT (`wait' or `extend') at NOW looks
again, a `float-time' past NOW: once an act's load had time to start,
else once a load had time to end."
  (max (+ now 0.01)
       (if (and (eq verdict 'wait) (eq (plist-get watch :kind) 'act))
           (plist-get watch :until-start)
         (plist-get watch :until))))

(defun romacs-agent-browser--note (watch verdict)
  "What the answer to WATCH, ending as VERDICT, says besides the page."
  (cond ((plist-get watch :asked)
         (format "The page asks the user, who answers in Romacs: %s" (plist-get watch :asked)))
        ((eq (plist-get watch :gone) 'closed) "The page closed")
        ((plist-get watch :gone) "The page crashed, or its browser ended: open it again")
        ((eq verdict 'late) (format "Still loading after %d s" romacs-agent-browser--load-seconds))))

(defun romacs-agent-browser--act-start (action did asked)
  "How long the answer to ACTION, which DID (`romacs-browser-read-act''s
plist), waits for a load to start; ASKED when a question stopped it."
  (cond (asked romacs-agent-browser--question-start)
        ((and (equal action "click")
              (or (plist-get did :loads) (plist-get did :opens) (plist-get did :routes) (plist-get did :downloads)))
         romacs-agent-browser--click-start)
        ((equal action "press") romacs-agent-browser--press-start)
        (t 0)))

(defun romacs-agent-browser--routed-p (watch head)
  "Whether a click WATCH waits for routed its page to another URL, its
document's HEAD's, without a load: another page, not another fragment."
  (let ((before (plist-get (plist-get watch :before) :url)))
    (and (plist-get watch :routes) (not (plist-get watch :started)) before
         (not (equal (car (split-string (plist-get head :url) "#")) (car (split-string before "#")))))))

(defun romacs-agent-browser--new-document-p (url before)
  "Whether loading URL leaves a page at URL BEFORE (nil for a new page)
for a new document, unless it becomes a download: neither about:blank
nor another fragment of BEFORE's."
  (and url (not (equal url "about:blank"))
       (not (and before (string-search "#" url)
                 (equal (car (split-string url "#")) (car (split-string before "#")))))))

(defun romacs-agent-browser--same-document-p (watch head)
  "Whether a load WATCH waits for left its page's document, HEAD's, as it
was: a navigation that became a download, or none."
  (let ((before (plist-get watch :before)))
    (and (plist-get watch :new-document)
         (if before
             (equal (plist-get head :token) (plist-get before :token))
           (member (plist-get head :url) '("" "about:blank"))))))

(defun romacs-agent-browser--settle (watch head now)
  "Whether WATCH's page, whose document's HEAD is as it is at NOW, has
settled: t, else when to look again, a `float-time', or `capped' at
WATCH's :settle-by.  It has once its document had no change for
`romacs-agent-browser--quiet' milliseconds; a load that left the
document as it was, once a download started; a page a click routed
\(`romacs-agent-browser--routed-p'), once its title is no longer the one
before, else once the document was quiet
`romacs-agent-browser--title-wait' milliseconds more.  Quiet counts from
WATCH's :since at the earliest: a document quiet before the act or load,
as a router's is, has not settled after it."
  (let ((quiet (let ((since (plist-get watch :since)))
                 (if since (min (plist-get head :quiet) (max 0 (round (* 1000 (- now since)))))
                   (plist-get head :quiet))))
        (by (plist-get watch :settle-by)))
    (cond ((>= now by) 'capped)
          ((< quiet romacs-agent-browser--quiet) (min by (+ now (/ (- romacs-agent-browser--quiet quiet) 1000.0))))
          ((or (and (romacs-agent-browser--same-document-p watch head) (not (plist-get watch :downloaded)))
               (and (romacs-agent-browser--routed-p watch head)
                    (equal (plist-get head :title) (plist-get (plist-get watch :before) :title))
                    (< quiet (+ romacs-agent-browser--quiet romacs-agent-browser--title-wait))))
           (min by (+ now romacs-agent-browser--look-again)))
          (t t))))

(defun romacs-agent-browser--settle-note (watch head)
  "What the answer to WATCH says of its page, HEAD's, once it settled:
nil, but for a page a click routed that kept its title, which may be
the one before."
  (and (romacs-agent-browser--routed-p watch head)
       (equal (plist-get head :title) (plist-get (plist-get watch :before) :title))
       "The page's title may be the one before: it did not change"))

;;;; Waiting

(defun romacs-agent-browser--state (page)
  "PAGE's state, or nil once the browser forgot it."
  (ignore-errors (romacs-browser-page-state page)))

(defun romacs-agent-browser--tell (page key value &optional line)
  "Have the answer a tool waits on PAGE for tell VALUE among its KEY
\(:questions, :opened, :downloads); when none waits, the page's next
answer tells LINE (VALUE when nil) as what came after its last."
  (let ((watch (cl-find page romacs-agent-browser--watches :key #'car)))
    (if watch
        (setcdr watch (plist-put (cdr watch) key (append (plist-get (cdr watch) key) (list value))))
      (let ((late (append (gethash page romacs-agent-browser--late)
                          (list (romacs-agent-browser--late-line (gethash page romacs-agent-browser--last)
                                                                 (or line value))))))
        (puthash page (last late romacs-agent-browser--late-limit) romacs-agent-browser--late)))))

(defun romacs-agent-browser--take-late (page)
  "The lines PAGE's next answer tells as `earlier', now told."
  (prog1 (gethash page romacs-agent-browser--late) (remhash page romacs-agent-browser--late)))

(defun romacs-agent-browser--opened-object (opened)
  "The page OPENED, (PAGE . URL), as an answer tells it: its id, and its
URL and title as its state says them, else the URL it opened at."
  (let ((state (romacs-agent-browser--state (car opened))))
    (romacs-mcp--object "page" (car opened)
                        "url" (romacs-agent-browser--clip-url
                               (if (member (plist-get state :url) '(nil "" "about:blank")) (cdr opened) (plist-get state :url)))
                        "title" (or (plist-get state :title) ""))))

(defun romacs-agent-browser--head (page &optional timeout focus)
  "PAGE's document head (`romacs-browser-read-head'), with the line of
the element that has the focus when FOCUS, in TIMEOUT seconds at most
\(`romacs-agent-browser--head-seconds' when nil), or nil when PAGE is
gone, dead, held by a question it asks the user, or slow."
  (let ((state (romacs-agent-browser--state page)))
    (and state (not (plist-get state :dead))
         (ignore-errors (romacs-browser-read-head page (or timeout romacs-agent-browser--head-seconds) focus)))))

(defun romacs-agent-browser--reply (watch head note)
  "The answer to WATCH: its page with HEAD, NOTE and the act's own note,
what the page did meanwhile and before, and, when it has HEAD and is
neither gone nor asking the user, the page read as WATCH says
\(`romacs-agent-browser--inline').  What came before is told once the
read is in: a quit meanwhile leaves it for the next answer."
  (let* ((page (car watch))
         (w (cdr watch))
         (notes (delq nil (list note (plist-get w :note))))
         (answer (romacs-agent-browser--answer-object
                  page (romacs-agent-browser--state page) head (and notes (string-join notes ". "))
                  (list :questions (plist-get w :questions) :downloads (plist-get w :downloads)
                        :opened (mapcar #'romacs-agent-browser--opened-object (plist-get w :opened))
                        :focus (and (plist-get w :press) (plist-get head :focus)))
                  (plist-get w :before) (romacs-agent-browser--mark-focus (plist-get w :fields) (plist-get head :focus))))
         (read (and head (not (plist-get w :gone)) (not (plist-get w :asked))
                    (romacs-agent-browser--inline
                     w (gethash "changed" answer)
                     (and (plist-get head :dialogId)
                          (not (equal (plist-get head :dialogId) (plist-get (plist-get w :before) :dialogId)))))))
         (answer (if (not read)
                     answer
                   (romacs-agent-browser--with-read
                    answer (condition-case err (romacs-browser-read page read romacs-agent-browser--read-seconds)
                             (error (list :error (format "The page could not be read: %s"
                                                         (error-message-string err))))))))
         (earlier (romacs-agent-browser--take-late page)))
    (when earlier (puthash "earlier" (string-join earlier "\n") answer))
    (unless (plist-get w :gone) (puthash page (plist-get w :label) romacs-agent-browser--last))
    answer))

(defun romacs-agent-browser--next-check (watch at)
  "Have WATCH's wait look again at AT, a `float-time'; nil."
  (setcdr watch (plist-put (cdr watch) :deadline at))
  (romacs-mcp-deferred-retime at)
  nil)

(defun romacs-agent-browser--settled (watch verdict now)
  "The answer to WATCH, whose load wait ended as VERDICT at NOW (taken
again once the page said its head), once its page settled
\(`romacs-agent-browser--settle'), in `romacs-agent-browser--settle-seconds'
at most; else nil.  An answer
with a note (the page closed, asks the user, still loads) does not ask
the page."
  (let ((note (romacs-agent-browser--note (cdr watch) verdict)))
    (unless (plist-get (cdr watch) :settle-by)
      (setcdr watch (plist-put (cdr watch) :settle-by
                               (+ now (if (plist-get (cdr watch) :routes) romacs-agent-browser--route-seconds
                                        romacs-agent-browser--settle-seconds)))))
    (let* ((head (and (not note) (romacs-agent-browser--head (car watch) nil (or (plist-get (cdr watch) :press)
                                                                                   (plist-get (cdr watch) :fields)))))
           (now (float-time))
           (settled (or (null head) (romacs-agent-browser--settle (cdr watch) head now))))
      (if (memq settled '(t capped))
          (list (romacs-agent-browser--reply
                 watch head (or note (and head (romacs-agent-browser--settle-note (cdr watch) head)))))
        (let ((at (max settled (+ now 0.01))))
          (setcdr watch (plist-put (cdr watch) :look-at at))
          (romacs-agent-browser--next-check watch at))))))

(defun romacs-agent-browser--early-p (watch now)
  "Whether a settling WATCH is woken at NOW before the time it set to
look at its page again (:look-at), and nothing ended or stopped the
page: an event, as every page's wakes every wait, which a settling wait
does not need."
  (and (plist-get watch :look-at) (not (plist-get watch :gone)) (not (plist-get watch :asked))
       (< now (- (plist-get watch :look-at) 0.005))))

(defun romacs-agent-browser--answer (watch)
  "The answer to WATCH, as a list, once its wait is over, else nil."
  (let* ((page (car watch))
         (now (float-time))
         (verdict (romacs-agent-browser--verdict
                   (cdr watch) now
                   (and (eq (plist-get (cdr watch) :kind) 'session) (plist-get (cdr watch) :loaded)
                        (romacs-browser-load-ended page) t))))
    (pcase verdict
      ((or 'wait 'extend)
       (setcdr watch (plist-put (plist-put (cdr watch) :look-at nil) :settle-by nil))
       (romacs-agent-browser--next-check watch (romacs-agent-browser--wake-at (cdr watch) verdict now)))
      ((guard (romacs-agent-browser--early-p (cdr watch) now)) nil)
      (_ (romacs-agent-browser--settled watch verdict now)))))

(defun romacs-agent-browser--watch (page kind start &rest more)
  "Wait on PAGE's events, with MORE, a plist, in the watch: for a load,
KIND `session' (one the session asked for) or `act' (one an act starts,
which has START seconds to), then for the page to settle.  Its :since,
when MORE has none, is now."
  (let* ((now (float-time))
         (watch (cons page (append (list :kind kind :until (+ now romacs-agent-browser--load-seconds)
                                         :until-start (+ now (or start romacs-agent-browser--load-seconds)))
                                   more (list :since now)))))
    (push watch romacs-agent-browser--watches)
    watch))

(defun romacs-agent-browser--unwatch (watch)
  "Stop WATCH's wait."
  (setq romacs-agent-browser--watches (delq watch romacs-agent-browser--watches)))

(defun romacs-agent-browser--wait (watch)
  "WATCH's answer: at once when it is in, else a deferred one.  C-g
while the editor waits on the page ends the wait: a deferred one
answers what it has."
  (let ((now (condition-case err (romacs-agent-browser--answer watch)
               ((error quit) (romacs-agent-browser--unwatch watch) (signal (car err) (cdr err))))))
    (if now
        (progn (romacs-agent-browser--unwatch watch) (car now))
      (romacs-mcp-defer (lambda ()
                          (condition-case nil (romacs-agent-browser--answer watch)
                            (quit (list (romacs-agent-browser--reply watch nil "The user quit the wait (C-g)")))))
                        (plist-get (cdr watch) :deadline)
                        (lambda () (romacs-agent-browser--unwatch watch))))))

(provide 'romacs-agent-browser-wait)
;;; romacs-agent-browser-wait.el ends here
