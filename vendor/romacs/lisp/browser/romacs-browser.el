;;; romacs-browser.el --- Web pages through the browser helper  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; The session's web pages, the low level: open a page, read its state,
;; wait for its load, call the browser's DevTools protocol on it, and hear
;; its events.  One helper process (`romacs-browser', which loads the CEF
;; the system provides) hosts every page; it starts at the first page and
;; runs headless until pages are shown.
;;
;; A call to a page waits for its answer with nothing else running, and
;; C-g quits it.  A page's events reach Lisp between commands: the idle
;; round calls `romacs--browser-dispatch' only when events are pending,
;; which updates the state of the buffer that owns the page and runs
;; `romacs-browser-page-functions'.
;;
;; What a page asks the user (a script's dialog, files, a permission,
;; HTTP credentials, where a download goes) is a `prompt' event, which
;; the handler in `romacs-browser-event-handlers' answers with
;; `romacs-browser-answer' (romacs-browser-dialogs.el); a download's
;; progress is a `download' event (romacs-browser-downloads.el).  A page
;; a page opens (a popup, a link to a new tab) is its opener's `popup'
;; event, its id past the session's own (romacs-browser-popup.el).

;;; Code:

(declare-function romacs-browser--open "prims/browser.rs" (url width height scale hidden plist))
(declare-function romacs-browser--navigate "prims/browser.rs" (id url))
(declare-function romacs-browser--close "prims/browser.rs" (id))
(declare-function romacs-browser--call "prims/browser.rs" (id method params &optional timeout))
(declare-function romacs-browser--wait "prims/browser.rs" (id &optional timeout))
(declare-function romacs-browser--take-events "prims/browser.rs" ())
(declare-function romacs-browser--shutdown "prims/browser.rs" ())
(declare-function romacs-browser--cef-runtime "prims/browser.rs" (dirs))
(declare-function romacs-browser--answer "prims/browser.rs" (prompt ok values))
(declare-function romacs-browser--download "prims/browser.rs" (id action))

(defgroup romacs-browser nil
  "Web pages in Romacs, through the CEF the system provides."
  :group 'applications
  :prefix "romacs-browser-")

(defcustom romacs-browser-cef-path
  (list "/usr/lib/cef"
        "/usr/lib64/cef"
        "/usr/local/lib/cef"
        (expand-file-name "romacs/cef"
                          (let ((data (getenv "XDG_DATA_HOME")))
                            ;; XDG: a relative value is invalid and ignored.
                            (if (and data (string-prefix-p "/" data))
                                data
                              "~/.local/share"))))
  "Directories to look for a CEF runtime in, in order.
Each holds `libcef.so' beside `icudtl.dat', or CEF's own `Release/' and
`Resources/' directories.  Includes `$XDG_DATA_HOME/romacs/cef' (falling
back to `~/.local/share/romacs/cef' when unset or relative) for
user-local installs.  The first
whose helper starts is used."
  :type '(repeat directory))

(defcustom romacs-browser-profile-directory (locate-user-emacs-file "browser/")
  "Directory of the browser's persistent profile: cookies, storage, cache.
A session that finds it in use by another uses a temporary profile, as
`--batch' sessions always do."
  :type 'directory)

(defcustom romacs-browser-helper-program nil
  "The browser helper program, or nil for `romacs-browser' beside Romacs."
  :type '(choice (const :tag "Beside Romacs" nil) file))

(defvar romacs-browser-page-functions nil
  "Functions called with (PAGE TYPE PLIST) for each page event.
TYPE is `state' (PLIST is the page's state, as `romacs-browser-page-state'
gives it), `load-finished', `load-failed', `crashed', `dead' or `closed'
\(PLIST is (:status N)), or `start-failed' (PLIST is (:status 0 :message
TEXT), TEXT saying why no browser could start and what to do), or one of
`romacs-browser-event-handlers' types.  They run between commands, with
the buffer that owns PAGE current when it has one.")

;; A session that opened pages with no browser buffer has not loaded these.
(autoload 'romacs-browser-dialogs-handle "romacs-browser-dialogs")
(autoload 'romacs-browser-dialogs-forget "romacs-browser-dialogs")
(autoload 'romacs-browser-downloads-update "romacs-browser-downloads")
(autoload 'romacs-browser-popup-open "romacs-browser-popup")

(defvar romacs-browser-event-handlers
  '((prompt . romacs-browser-dialogs-handle)
    (prompt-gone . romacs-browser-dialogs-forget)
    (download . romacs-browser-downloads-update)
    (popup . romacs-browser-popup-open))
  "The function that handles each page event type that needs an answer
or a record, called with (PAGE PLIST) before
`romacs-browser-page-functions' run.  A `prompt' (PLIST (:prompt N :type
TYPE ...)) waits for `romacs-browser-answer'; a `prompt-gone' (PLIST
(:prompt N)) no longer does; a `download' (PLIST (:download N :status
STATUS ...)) is a download's latest change; a `popup' (PLIST (:popup-page
N :url URL :disposition WHERE)) is a page PAGE opened, its id N, which
wants to be shown as WHERE says (romacs-browser-popup.el).")

(defvar romacs-browser--buffers (make-hash-table)
  "The buffer that owns each page, by page id.")

(defvar-local romacs-browser-page nil
  "The page this buffer shows, or nil.")

(defvar-local romacs-browser-state nil
  "This buffer's page's state as its last event gave it.")

(defun romacs-browser-cef-runtime ()
  "The directory of the CEF runtime a start would try first: the first of
`romacs-browser-cef-path' that holds one, or nil.  Starts no helper."
  (romacs-browser--cef-runtime (mapcar #'expand-file-name romacs-browser-cef-path)))

(defun romacs-browser--open-plist ()
  "The options `romacs-browser--open' starts the helper with.
A `--batch' session uses a temporary profile."
  (list :cef-path (mapcar #'expand-file-name romacs-browser-cef-path)
        :profile (unless noninteractive (expand-file-name romacs-browser-profile-directory))
        :helper (and romacs-browser-helper-program (expand-file-name romacs-browser-helper-program))))

;;;###autoload
(defun romacs-browser-open-page (url &optional buffer width height scale)
  "Open URL in a new page owned by BUFFER, and return the page's id.
The page is WIDTH x HEIGHT device pixels (1280 x 800 by default) at
SCALE device pixels per CSS pixel (1 by default).  BUFFER, when non-nil,
gets the page's state as it changes.  Returns at once: the first page
starts the browser in the background.  When no browser can start, the
page is dead and its `start-failed' event says what to do."
  (let ((page (romacs-browser--open url (or width 1280) (or height 800) (or scale 1.0) nil
                                    (romacs-browser--open-plist))))
    (when buffer (romacs-browser-own-page page buffer))
    page))

(defun romacs-browser-own-page (page buffer)
  "Make BUFFER the owner of PAGE: it gets the page's state as it changes."
  (puthash page buffer romacs-browser--buffers)
  (with-current-buffer buffer (setq romacs-browser-page page)))

(defun romacs-browser-page-buffer (page)
  "The live buffer that owns PAGE, or nil."
  (let ((buffer (gethash page romacs-browser--buffers)))
    (and (buffer-live-p buffer) buffer)))

(defun romacs-browser-pages ()
  "The pages live buffers own, by id."
  (let ((pages nil))
    (maphash (lambda (page buffer) (when (buffer-live-p buffer) (push page pages))) romacs-browser--buffers)
    (sort pages #'<)))

(defun romacs-browser-navigate (page url)
  "Load URL in PAGE."
  (romacs-browser--navigate page url))

(defun romacs-browser-close-page (page)
  "Close PAGE; its `closed' event follows, and the page is forgotten.
A dead page keeps its last state until it is closed."
  (romacs-browser--close page))

(defun romacs-browser-wait-load (page &optional timeout)
  "Wait until PAGE's current load ends, and return its state.
The current load is the last the session asked for (an open, a
navigation, a move in history); a load the page starts itself, as a
click on a link does, is not awaited: its events say when it starts
and ends.  Waits at most TIMEOUT seconds when non-nil; C-g quits the
wait."
  (romacs-browser--wait page timeout))

(defun romacs-browser-load-ended (page)
  "PAGE's state when its current load (as `romacs-browser-wait-load'
says it) has ended, else nil, at once."
  (condition-case nil (romacs-browser--wait page 0) (error nil)))

(defun romacs-browser-asking-error-p (err)
  "Whether ERR, a call's error, says its page waits for the answer to a
question it asks the user (a `prompt' event's)."
  (string-match-p "waiting for an answer to its question" (error-message-string err)))

(defun romacs-browser-answer (prompt ok &optional values)
  "Answer PROMPT, a `prompt' event's :prompt: when OK, with VALUES, a list
of strings (a script prompt's text, the files chosen, a user and a
password, a download's path); else cancel or deny it.  Signals an error
when the page no longer waits on it."
  (romacs-browser--answer prompt ok values))

(defun romacs-browser-download-action (id action)
  "Do ACTION, one of `cancel', `pause' or `resume', to download ID."
  (romacs-browser--download id action))

(defun romacs-browser-json (value)
  "VALUE as JSON text, a multibyte string as the helper and pages take it."
  (decode-coding-string (json-serialize value) 'utf-8))

(defun romacs-browser-call (page method &optional params timeout)
  "Call the DevTools METHOD on PAGE with PARAMS and return its result.
PARAMS is a plist with keyword keys, or nil; the result is one too.
Waits at most TIMEOUT seconds when non-nil; C-g quits the wait.  Signals
an error with the browser's message when the call fails."
  (let ((json (romacs-browser--call page method
                                    (if params (romacs-browser-json params) "{}")
                                    timeout)))
    (json-parse-string json :object-type 'plist :null-object nil :false-object nil)))

;;;; Isolated worlds

(defvar romacs-browser--worlds (make-hash-table :test #'equal)
  "Pages' isolated worlds: (PAGE . NAME) to (CONTEXT . TOKEN), the
world's execution context id and the token its functions answer to.")

(defun romacs-browser--world-eval (page context expression gesture deadline)
  "Evaluate EXPRESSION in PAGE's CONTEXT by DEADLINE, a `float-time', and
return its value, as the user's own act when GESTURE.  Signals an error
with the page's message when it throws."
  (let* ((reply (romacs-browser-call page "Runtime.evaluate"
                                     (append (list :expression expression :contextId context :returnByValue t)
                                             (and gesture '(:userGesture t)))
                                     (max 0.01 (- deadline (float-time)))))
         (thrown (plist-get reply :exceptionDetails)))
    (when thrown
      (error "Page script failed: %s"
             (or (plist-get (plist-get thrown :exception) :description) (plist-get thrown :text))))
    (plist-get (plist-get reply :result) :value)))

(defun romacs-browser--world-make (page world deadline)
  "Make WORLD in PAGE's main frame by DEADLINE, and return its (CONTEXT . TOKEN)."
  (pcase-let* ((`(,name ,_global ,script) world)
               (tree (romacs-browser-call page "Page.getFrameTree" nil (max 0.01 (- deadline (float-time)))))
               (frame (plist-get (plist-get (plist-get tree :frameTree) :frame) :id))
               (context (plist-get (romacs-browser-call page "Page.createIsolatedWorld"
                                                        (list :frameId frame :worldName name)
                                                        (max 0.01 (- deadline (float-time))))
                                   :executionContextId)))
    (puthash (cons page name) (cons context (romacs-browser--world-eval page context script nil deadline))
             romacs-browser--worlds)))

(defun romacs-browser--world-expression (global token function args)
  "The expression that calls GLOBAL's FUNCTION with ARGS, JSON values, in
the world whose token is TOKEN, and fails in any other."
  (format "(window.%s && %s.token === %s) ? %s.%s(%s) : (() => { throw new Error('No world'); })()"
          global global (romacs-browser-json token) global function (mapconcat #'romacs-browser-json args ",")))

(defun romacs-browser--world-gone-p (err)
  "Whether ERR, a world call's error, says the world is not the page's."
  (string-match-p "No world\\|Cannot find context\\|context was destroyed" (error-message-string err)))

(defun romacs-browser-world-call (page world function args &optional timeout gesture keep)
  "Call FUNCTION with ARGS, JSON values, in PAGE's isolated WORLD, and
return its value, in TIMEOUT seconds in all (10 when nil), as the user's
own act when GESTURE.  WORLD is (NAME GLOBAL SCRIPT): SCRIPT installs
`window.GLOBAL', an object with FUNCTION and a `token', once, and
returns the token.  The page's scripts and CSP cannot see or stop it.
A world gone with its document, or in a context that is no longer it
(an id a new process reused), or not made yet, is made first, unless
KEEP: then the call fails.  Any other failure is the call's error."
  (let* ((deadline (+ (float-time) (or timeout 10)))
         (key (cons page (car world)))
         (call (lambda (made)
                 (romacs-browser--world-eval page (car made)
                                             (romacs-browser--world-expression (nth 1 world) (cdr made) function args)
                                             gesture deadline))))
    (condition-case err
        (funcall call (or (gethash key romacs-browser--worlds) (error "No world")))
      (error (when (or keep (not (romacs-browser--world-gone-p err))) (signal (car err) (cdr err)))
             (remhash key romacs-browser--worlds)
             (funcall call (romacs-browser--world-make page world deadline))))))

(defun romacs-browser-world-forget (page)
  "Forget PAGE's isolated worlds."
  (let ((keys nil))
    (maphash (lambda (key _) (when (eql (car key) page) (push key keys))) romacs-browser--worlds)
    (dolist (key keys) (remhash key romacs-browser--worlds))))

;;;###autoload
(defun romacs-browser-shutdown ()
  "End the browser helper and every page it hosts.
Each page gets a `dead' event; the next page opened starts a new helper."
  (interactive)
  (romacs-browser--shutdown))

(defun romacs-browser--deliver (page type plist)
  "Record PAGE's event TYPE with PLIST in its buffer and run the hook.
TYPE's handler in `romacs-browser-event-handlers' runs first.  A page
with no live buffer only runs `romacs-browser-page-functions'."
  (let ((buffer (gethash page romacs-browser--buffers))
        (handler (alist-get type romacs-browser-event-handlers)))
    (when (eq type 'closed) (remhash page romacs-browser--buffers))
    (when (memq type '(closed dead crashed)) (romacs-browser-world-forget page))
    (when handler (funcall handler page plist))
    (if (buffer-live-p buffer)
        (with-current-buffer buffer
          (when (eq type 'state) (setq romacs-browser-state plist))
          (run-hook-with-args 'romacs-browser-page-functions page type plist))
      (run-hook-with-args 'romacs-browser-page-functions page type plist))))

(defun romacs--browser-dispatch ()
  "Deliver the page events queued since the last call.
The idle round calls it only when events are pending.  Returns non-nil
when it delivered any."
  (let ((events (romacs-browser--take-events)))
    (dolist (event events)
      ;; One event's failure (a page closed meanwhile) is said, and the
      ;; rest are still delivered.
      (condition-case err
          (romacs-browser--deliver (car event) (cadr event) (cddr event))
        (error (message "Browser event %s of page %s: %s"
                        (cadr event) (car event) (error-message-string err)))))
    (and events t)))

(provide 'romacs-browser)
;;; romacs-browser.el ends here
