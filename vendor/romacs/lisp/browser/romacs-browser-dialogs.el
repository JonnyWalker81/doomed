;;; romacs-browser-dialogs.el --- A page's questions, asked in the minibuffer  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; What a web page asks the user, answered in Emacs: a script's `alert'
;; (a message), `confirm' and leave-page questions (`y-or-n-p'), `prompt'
;; (`read-string'), a file chooser (`read-file-name',
;; `read-directory-name'), a permission (allow once or for the session,
;; deny once or for the session) and HTTP credentials (`read-string' and
;; `read-passwd').  Where a download goes is romacs-browser-downloads.el's.
;;
;; Questions arrive as `prompt' events between commands.  They queue and
;; are asked one at a time from a timer, never inside the event dispatch
;; nor while another is being asked (events dispatched during its
;; minibuffer only queue), and each gets exactly one answer: a quit or an
;; error refuses it.  A
;; question its page no longer waits on leaves the queue.  A session with
;; no user (`noninteractive') refuses what needs one.

;;; Code:

(require 'seq)
(require 'subr-x)
(require 'romacs-browser)
(require 'romacs-browser-downloads)

(defface romacs-browser-dialogs-site
  '((t :inherit font-lock-constant-face))
  "Face of the site named at the start of a page's question."
  :group 'romacs-browser)

(defvar romacs-browser-dialogs-ask-function #'romacs-browser-dialogs-ask
  "Function that asks the user a page's question.
Called with (PAGE PLIST), PLIST a `prompt' event's; returns (OK . VALUES)
as `romacs-browser-answer' takes them.")

(defvar romacs-browser-permissions nil
  "Permission answers kept for this session.
An alist of ((ORIGIN . PERMISSION) . ANSWER), ANSWER `allow' or `deny',
as the permission questions' session choices leave them.")

(defvar romacs-browser-dialogs--queue nil
  "The questions waiting to be asked, oldest first: each (PAGE . PLIST).")

(defvar romacs-browser-dialogs--timer nil
  "The timer that asks the next queued question, while one is set.")

(defvar romacs-browser-dialogs--asking nil
  "Non-nil while a question is being asked and answered.")

(defvar romacs-browser-dialogs-claim-functions nil
  "Functions called with (PAGE PLIST) for PAGE's question PLIST, a
`prompt' event's, before it is asked: the first that returns non-nil
has answered it (`romacs-browser-answer'), and the user is not asked.")

;;;###autoload
(defun romacs-browser-dialogs-handle (page plist)
  "Queue PAGE's question PLIST, a `prompt' event's, to be asked soon,
unless one of `romacs-browser-dialogs-claim-functions' answered it."
  (unless (run-hook-with-args-until-success 'romacs-browser-dialogs-claim-functions page plist)
    (setq romacs-browser-dialogs--queue (append romacs-browser-dialogs--queue (list (cons page plist))))
    (romacs-browser-dialogs--schedule)))

;;;###autoload
(defun romacs-browser-dialogs-forget (_page plist)
  "Drop the queued question whose id is PLIST's :prompt: its page no longer
waits on it."
  (let ((prompt (plist-get plist :prompt)))
    (setq romacs-browser-dialogs--queue
          (seq-remove (lambda (item) (eql (plist-get (cdr item) :prompt) prompt))
                      romacs-browser-dialogs--queue))))

(defun romacs-browser-dialogs--schedule ()
  "Set the timer that asks the next queued question, unless one is set,
one is being asked, or the queue is empty."
  (when (and romacs-browser-dialogs--queue
             (not romacs-browser-dialogs--timer)
             (not romacs-browser-dialogs--asking))
    (setq romacs-browser-dialogs--timer (run-at-time 0 nil #'romacs-browser-dialogs--next))))

(defun romacs-browser-dialogs--next ()
  "Ask the oldest queued question and answer it, unless one is being
asked; then schedule the next."
  (setq romacs-browser-dialogs--timer nil)
  (unless romacs-browser-dialogs--asking
    (when-let* ((item (pop romacs-browser-dialogs--queue)))
      (setq romacs-browser-dialogs--asking t)
      (unwind-protect (romacs-browser-dialogs--settle (car item) (cdr item))
        (setq romacs-browser-dialogs--asking nil)
        (romacs-browser-dialogs--schedule)))))

(defun romacs-browser-dialogs--settle (page plist)
  "Answer PAGE's question PLIST once: as the user says, or refused when
they quit, the asking fails, or there is no user.  An answer its page no
longer waits for is dropped."
  (let ((answer (condition-case nil
                    (if noninteractive
                        (romacs-browser-dialogs--unattended plist)
                      (funcall romacs-browser-dialogs-ask-function page plist))
                  ((quit error) (list nil)))))
    (condition-case nil
        (romacs-browser-answer (plist-get plist :prompt) (car answer) (cdr answer))
      (error
       (when (eq (plist-get plist :type) 'download)
         (romacs-browser-downloads-release (plist-get plist :download) (cadr answer)))))))

(defun romacs-browser-dialogs--unattended (plist)
  "The answer to question PLIST with no user to ask: an alert is seen, a
download goes where `romacs-browser-downloads-destination' says unless
the user should choose, and the rest is refused."
  (pcase (plist-get plist :type)
    ('alert (list t))
    ('download (if romacs-browser-download-prompt
                   (list nil)
                 (list t (romacs-browser-downloads-destination plist))))
    (_ (list nil))))

(defun romacs-browser-dialogs-ask (_page plist)
  "Ask the user a page's question PLIST, a `prompt' event's, by its :type.
Returns (OK . VALUES) as `romacs-browser-answer' takes them."
  (pcase (plist-get plist :type)
    ((or 'alert 'confirm 'prompt) (romacs-browser-dialogs--script plist))
    ('before-unload (list (y-or-n-p (if (plist-get plist :reload) "Reload this page? " "Leave this page? "))))
    ('file (romacs-browser-dialogs--file plist))
    ('permission (romacs-browser-dialogs--permission plist))
    ('auth (romacs-browser-dialogs--auth plist))
    ('download (list t (romacs-browser-downloads-destination plist)))
    (_ (list nil))))

(defun romacs-browser-dialogs--site (url)
  "The site of URL as a question names it, in its face: its host, else URL."
  (let ((host (and (string-match "\\`[a-z][-+.a-z0-9]*://\\([^/:?#]+\\)" url) (match-string 1 url))))
    (propertize (or host (if (string-prefix-p "file:" url) "file" url)) 'face 'romacs-browser-dialogs-site)))

(defun romacs-browser-dialogs--script (plist)
  "Ask the script's question PLIST, an alert, a confirm or a prompt."
  (let ((text (format "%s says: %s" (romacs-browser-dialogs--site (or (plist-get plist :origin) ""))
                      (plist-get plist :message))))
    (pcase (plist-get plist :type)
      ('alert (message "%s" text) (list t))
      ('confirm (list (y-or-n-p (concat text " "))))
      (_ (list t (read-string (concat text " ") (plist-get plist :default)))))))

(defun romacs-browser-dialogs--file-prompt (plist)
  "The minibuffer prompt for the file chooser PLIST: its title, else what
it picks, and the page's filters."
  (let ((title (plist-get plist :title))
        (accept (plist-get plist :accept)))
    (format "%s%s: "
            (if (string-empty-p (or title ""))
                (pcase (plist-get plist :mode)
                  ('folder "Directory") ('save "Save as") ('open-multiple "Files") (_ "File"))
              title)
            (if accept (format " (%s)" (string-join accept ", ")) ""))))

(defun romacs-browser-dialogs--file (plist)
  "Ask for the files the chooser PLIST wants, by its :mode."
  (let* ((prompt (romacs-browser-dialogs--file-prompt plist))
         (default (plist-get plist :default))
         (dir (and default (not (string-empty-p default)) (file-name-directory (expand-file-name default))))
         (paths (delq nil (pcase (plist-get plist :mode)
                            ('folder (list (read-directory-name prompt dir nil t)))
                            ('save (list (romacs-browser-dialogs--save-name prompt dir default)))
                            ('open-multiple (romacs-browser-dialogs--read-files prompt dir))
                            (_ (list (read-file-name prompt dir nil t)))))))
    (cons (and paths t) (mapcar #'expand-file-name paths))))

(defun romacs-browser-dialogs--save-name (prompt dir default)
  "Read the name to save as with PROMPT in DIR, offering DEFAULT's name;
an existing file is replaced only if the user says so, else nil."
  (let ((file (expand-file-name (read-file-name prompt dir nil nil (and default (file-name-nondirectory default))))))
    (and (or (not (file-exists-p file)) (y-or-n-p (format "%s exists; replace it? " file)))
         file)))

(defun romacs-browser-dialogs--read-files (prompt dir)
  "Read existing files with PROMPT from DIR, one at a time, until an empty
answer or a directory: their names, in order."
  (let ((files nil) (done nil))
    (while (not done)
      (let ((file (read-file-name (format "%s[%d chosen, %s to finish] " prompt (length files)
                                                  (substitute-command-keys "\\<minibuffer-local-map>\\[exit-minibuffer]")) dir "" t)))
        (if (or (string-empty-p file) (file-directory-p file))
            (setq done t)
          (push file files)
          (setq dir (file-name-directory (expand-file-name file))))))
    (nreverse files)))

(defun romacs-browser-dialogs--kept (origin permissions)
  "What this session keeps for ORIGIN's PERMISSIONS: `deny' when any is
kept denied, `allow' when all are kept allowed, else nil."
  (let ((kept (mapcar (lambda (permission) (alist-get (cons origin permission) romacs-browser-permissions nil nil #'equal))
                      permissions)))
    (cond ((memq 'deny kept) 'deny)
          ((and kept (seq-every-p (lambda (answer) (eq answer 'allow)) kept)) 'allow))))

(defun romacs-browser-dialogs--keep (origin permissions answer)
  "Keep ANSWER, `allow' or `deny', for ORIGIN's PERMISSIONS this session."
  (dolist (permission permissions)
    (setf (alist-get (cons origin permission) romacs-browser-permissions nil nil #'equal) answer)))

(defun romacs-browser-dialogs--permission (plist)
  "Answer the permission question PLIST: as this session keeps it, else as
the user chooses, keeping a session choice."
  (let* ((origin (plist-get plist :origin))
         (permissions (plist-get plist :permissions))
         (kept (romacs-browser-dialogs--kept origin permissions)))
    (if kept
        (list (eq kept 'allow))
      (let ((choice (car (read-multiple-choice
                          (format "%s asks for %s" (romacs-browser-dialogs--site origin) (string-join permissions ", "))
                          '((?y "allow once") (?a "allow this session") (?n "deny") (?d "deny this session"))))))
        (pcase choice
          (?a (romacs-browser-dialogs--keep origin permissions 'allow))
          (?d (romacs-browser-dialogs--keep origin permissions 'deny)))
        (list (and (memq choice '(?y ?a)) t))))))

(defun romacs-browser-dialogs--auth (plist)
  "Ask for the user and password the credentials question PLIST wants."
  (let* ((realm (plist-get plist :realm))
         (where (format "%s%s:%s" (if (plist-get plist :proxy) "proxy " "")
                        (propertize (plist-get plist :host) 'face 'romacs-browser-dialogs-site)
                        (plist-get plist :port)))
         (user (read-string (format "User for %s%s: " where (if (string-empty-p realm) "" (format " (%s)" realm))))))
    (list t user (read-passwd (format "Password for %s at %s: " user where)))))

;;;###autoload
(defun romacs-browser-forget-permissions ()
  "Forget the permission answers this session keeps."
  (interactive)
  (setq romacs-browser-permissions nil)
  (message "Browser permissions forgotten"))

(provide 'romacs-browser-dialogs)
;;; romacs-browser-dialogs.el ends here
