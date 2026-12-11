;;; romacs-mail-commands.el --- Mail commands every mail view shares -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:
;; The commands notmuch binds in all its views, written once: tag changes
;; (`+', `-', `*', the `k' menu), copying (`c'), searching with completion
;; of each term (`s', `t', `j'; romacs-mail-find.el), sync and compose.
;; Each view says what is at point through `romacs-mail-target-function';
;; the views' keymaps bind these commands as notmuch does (lisp/mail/AGENTS.md).

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'crm)
(require 'keymap-popup)
(require 'romacs-mail)
(require 'romacs-mail-find)

(declare-function romacs-mail-search "romacs-mail-search" (query))

(defvar-local romacs-mail-target-function nil
  "Function of no argument returning what mail commands act on at point.
A plist:
:query         the messages a tag change applies to (a row's thread, a message)
:tags          their tags now
:all           the messages `*' tags: every one the view shows, as a
               query the default exclusions (spam, deleted, muted)
               apply to, or a function calling its argument with that
               query, or with nil when the view shows none
:with-message  a function calling its argument with the message, as `show'
               gives it (now, or once the daemon sent it)
:stash         a plist of what `c' copies: :id :from :to :subject :path
               :tags :query.")

(defun romacs-mail--target ()
  "Return what the mail commands act on at point, or signal `user-error'."
  (or (and romacs-mail-target-function (funcall romacs-mail-target-function))
      (user-error "No message or thread here")))

;;; Tags and folders the index has

(defvar romacs-mail--tag-counts nil
  "Alist of (TAG . THREADS) for every tag, as the daemon's `tags' last said.")

(defvar romacs-mail--folders nil
  "Every folder `folder:' takes, as the daemon's `tags' last said.")

(defvar romacs-mail--tags-stale t
  "Non-nil when mail changed since the tags were last read.")

(defvar romacs-mail-tags-functions nil
  "Functions called with no argument once the tags were read anew.")

(defun romacs-mail-tags-refresh ()
  "Read every tag and folder from the daemon.
Then run `romacs-mail-tags-functions'."
  (setq romacs-mail--tags-stale nil)
  (romacs-mail-request
   "tags" (romacs-agent-rpc-object "utc_offset" (or (car (current-time-zone)) 0))
   (lambda (result err)
     (if (or err (not (hash-table-p result)))
         (setq romacs-mail--tags-stale t)
       (setq romacs-mail--tag-counts
             (mapcar (lambda (h) (cons (gethash "tag" h) (gethash "threads" h)))
                     (gethash "tags" result))
             romacs-mail--folders (append (gethash "folders" result) nil))
       (run-hooks 'romacs-mail-tags-functions)))))

(defun romacs-mail-known-tags ()
  "Every tag of the index as last read, reading them anew when mail changed."
  (when romacs-mail--tags-stale (romacs-mail-tags-refresh))
  (mapcar #'car romacs-mail--tag-counts))

(defun romacs-mail--tags-changed (_params)
  "Mark the tag list stale: mail changed."
  (setq romacs-mail--tags-stale t))

(add-hook 'romacs-mail-changed-functions #'romacs-mail--tags-changed)

;;; Reading queries and tags

(defvar romacs-mail-query-history nil "Mail queries read.")
(defvar romacs-mail-tag-history nil "Mail tags read.")

(defun romacs-mail-read-query (prompt &optional initial on-change allow-empty)
  "Read a mail query with PROMPT, completing each term; INITIAL is its start.
ON-CHANGE hears the query as it is typed (`romacs-mail-find-read-query'),
including empty input when ALLOW-EMPTY is non-nil."
  (romacs-mail-find-read-query prompt initial on-change allow-empty))

(defun romacs-mail-read-tags (prompt candidates)
  "Read tags with PROMPT, completing over CANDIDATES; a leading +/- is dropped."
  (let ((crm-separator "[ \t]+"))
    (delete "" (mapcar (lambda (tag) (string-trim tag "[+-]+" ""))
                       (completing-read-multiple prompt candidates nil nil nil 'romacs-mail-tag-history)))))

(defun romacs-mail-read-tag-changes (prompt)
  "Read tag changes with PROMPT: `+tag' adds, `-tag' removes, a bare tag adds.
Return (ADD . REMOVE)."
  (let* ((crm-separator "[ \t]+")
         (tags (romacs-mail-known-tags))
         (add nil) (remove nil))
    (dolist (token (completing-read-multiple
                    prompt (append (mapcar (lambda (tag) (concat "+" tag)) tags)
                                   (mapcar (lambda (tag) (concat "-" tag)) tags))
                    nil nil nil 'romacs-mail-tag-history))
      (cond ((string-prefix-p "-" token) (push (substring token 1) remove))
            ((string-prefix-p "+" token) (push (substring token 1) add))
            ((not (string-empty-p token)) (push token add))))
    (cons (delete "" (nreverse add)) (delete "" (nreverse remove)))))

;;; Tagging

(defun romacs-mail--tag-target (add remove)
  "Apply ADD and REMOVE to what is at point."
  (romacs-mail-tag-query (plist-get (romacs-mail--target) :query) add remove))

(defun romacs-mail--toggle-tag (tag)
  "Add TAG to what is at point, or remove it when there."
  (if (member tag (plist-get (romacs-mail--target) :tags))
      (romacs-mail--tag-target nil (list tag))
    (romacs-mail--tag-target (list tag) nil)))

(defun romacs-mail-add-tag (tags)
  "Add TAGS, read with completion over every tag, to what is at point."
  (interactive (list (romacs-mail-read-tags "Add tags: " (romacs-mail-known-tags))))
  (unless tags (user-error "No tag given"))
  (romacs-mail--tag-target tags nil))

(defun romacs-mail-remove-tag (tags)
  "Remove TAGS, read with completion over its own, from what is at point."
  (interactive (list (romacs-mail-read-tags "Remove tags: " (plist-get (romacs-mail--target) :tags))))
  (unless tags (user-error "No tag given"))
  (romacs-mail--tag-target nil tags))

(defun romacs-mail-tag-all (changes)
  "Apply CHANGES, (ADD . REMOVE), to every message the view shows."
  (interactive (list (romacs-mail-read-tag-changes "Tag all shown (+add -remove): ")))
  (unless (or (car changes) (cdr changes)) (user-error "No tag change given"))
  (let ((all (plist-get (romacs-mail--target) :all))
        (apply (lambda (query)
                 (if query
                     (romacs-mail-tag-query query (car changes) (cdr changes) t)
                   (message "Nothing shown to tag")))))
    (if (functionp all) (funcall all apply) (funcall apply all))))

(defun romacs-mail-query-within (query terms)
  "QUERY narrowed to the messages any of TERMS (query strings) matches,
or nil when TERMS is empty."
  (and terms (format "(%s) and (%s)" query (string-join terms " or "))))

(defun romacs-mail-archive ()
  "Archive what is at point (`-inbox -unread +archived')."
  (interactive)
  (romacs-mail--tag-target '("archived") '("inbox" "unread")))

(defun romacs-mail-toggle-unread ()
  "Toggle `unread' on what is at point."
  (interactive)
  (romacs-mail--toggle-tag "unread"))

(defun romacs-mail-toggle-flag ()
  "Toggle `flagged' on what is at point."
  (interactive)
  (romacs-mail--toggle-tag "flagged"))

(defun romacs-mail-spam ()
  "Mark what is at point spam (`+spam -inbox')."
  (interactive)
  (romacs-mail--tag-target '("spam") '("inbox")))

(defun romacs-mail-not-spam ()
  "Take `spam' off what is at point."
  (interactive)
  (romacs-mail--tag-target nil '("spam")))

(defun romacs-mail-delete ()
  "Mark what is at point deleted (`+deleted -inbox')."
  (interactive)
  (romacs-mail--tag-target '("deleted") '("inbox")))

(keymap-popup-define romacs-mail-tag-jump-map
  "Tag"
  :group "Tag what is at point"
  "a" ("Archive" romacs-mail-archive)
  "u" ("Toggle unread" romacs-mail-toggle-unread)
  "f" ("Toggle flag" romacs-mail-toggle-flag)
  "s" ("Spam" romacs-mail-spam)
  "S" ("Not spam" romacs-mail-not-spam)
  "d" ("Delete" romacs-mail-delete))

(defun romacs-mail-tag-jump ()
  "Pick a tag change for what is at point from a menu (notmuch's `k')."
  (interactive)
  (keymap-popup romacs-mail-tag-jump-map))

;;; Copying (stash)

(defun romacs-mail--stash (key)
  "Copy the target's stash KEY to the kill ring."
  (let* ((value (plist-get (plist-get (romacs-mail--target) :stash) key))
         (text (if (listp value) (string-join value " ") (and value (format "%s" value)))))
    (when (or (null text) (string-empty-p text)) (user-error "Nothing of that kind here"))
    (kill-new text)
    (message "Copied %s" text)))

(defun romacs-mail-stash-id ()
  "Copy the Message-ID (a thread's `thread:' term in a list)."
  (interactive)
  (romacs-mail--stash :id))

(defun romacs-mail-stash-from ()
  "Copy the sender."
  (interactive)
  (romacs-mail--stash :from))

(defun romacs-mail-stash-to ()
  "Copy the recipients."
  (interactive)
  (romacs-mail--stash :to))

(defun romacs-mail-stash-subject ()
  "Copy the subject."
  (interactive)
  (romacs-mail--stash :subject))

(defun romacs-mail-stash-path ()
  "Copy the message's file name."
  (interactive)
  (romacs-mail--stash :path))

(defun romacs-mail-stash-tags ()
  "Copy the tags."
  (interactive)
  (romacs-mail--stash :tags))

(defun romacs-mail-stash-query ()
  "Copy the view's query."
  (interactive)
  (romacs-mail--stash :query))

(keymap-popup-define romacs-mail-stash-map
  "Copy"
  :group "Copy to the kill ring"
  "i" ("Message-ID" romacs-mail-stash-id)
  "f" ("From" romacs-mail-stash-from)
  "t" ("To" romacs-mail-stash-to)
  "s" ("Subject" romacs-mail-stash-subject)
  "F" ("File name" romacs-mail-stash-path)
  "T" ("Tags" romacs-mail-stash-tags)
  "q" ("Query" romacs-mail-stash-query))

;;; The message itself

(defun romacs-mail--with-message (fn)
  "Call FN with the message at point, as `show' gives it."
  (funcall (or (plist-get (romacs-mail--target) :with-message)
               (user-error "No message here"))
           fn))

(defun romacs-mail-view-raw ()
  "Show the message's file as it is, read-only."
  (interactive)
  (romacs-mail--with-message
   (lambda (msg)
     (let ((buf (find-file-noselect (gethash "path" msg) nil t)))
       (with-current-buffer buf (view-mode 1))
       (pop-to-buffer buf)))))

(defun romacs-mail-pipe-message (command)
  "Pipe the message's file to shell COMMAND."
  (interactive (list (read-shell-command "Pipe message to: ")))
  (romacs-mail--with-message
   (lambda (msg)
     (with-temp-buffer
       (insert-file-contents-literally (gethash "path" msg))
       (shell-command-on-region (point-min) (point-max) command "*romacs-mail-pipe*")))))

(defun romacs-mail-save-attachment ()
  "Save one of the message's attachments, chosen by name, to a file."
  (interactive)
  (romacs-mail--with-message
   (lambda (msg)
     (let* ((atts (append (gethash "attachments" msg) nil))
            (names (mapcar (lambda (att) (gethash "name" att)) atts))
            (name (cond ((null atts) (user-error "No attachment"))
                        ((null (cdr atts)) (car names))
                        (t (completing-read "Save attachment: " names nil t))))
            (att (nth (cl-position name names :test #'equal) atts))
            (dest (read-file-name "Save to: " nil nil nil name)))
       (romacs-mail-request
        "part" (romacs-agent-rpc-object "message" (gethash "id" msg) "part" (gethash "part" att))
        (lambda (result err)
          (if-let* ((path (and (not err) (hash-table-p result) (gethash "path" result))))
              (progn (copy-file path (if (file-directory-p dest) (expand-file-name name dest) dest) 1)
                     (message "Saved %s" name))
            (romacs-mail--notify "Could not save the attachment" 'error))))))))

;;; Searching, syncing

(defun romacs-mail-search-by-tag (tag)
  "Search the threads tagged TAG, read with completion."
  (interactive (list (completing-read "Search tag: " (romacs-mail-known-tags) nil nil nil
                                      'romacs-mail-tag-history)))
  (romacs-mail-search (concat "tag:" tag)))

(defun romacs-mail-saved-search-key (entry)
  "Saved search ENTRY's jump key, when it is one a keyboard can type, else nil."
  (let ((key (plist-get entry :key)))
    (and (stringp key) (key-valid-p key) key)))

(defun romacs-mail--saved-search-menu (open)
  "A popup keymap of the saved searches: each one's `:key' calls OPEN on its query."
  (let ((map (make-sparse-keymap))
        (bindings (list :group "Saved searches")))
    (dolist (entry romacs-mail-saved-searches)
      (when-let* ((key (romacs-mail-saved-search-key entry))
                  (query (plist-get entry :query))
                  (command (lambda () (interactive) (funcall open query)))
                  (icon (romacs-mail-icon (or (plist-get entry :icon) 'mail)
                                          (or (plist-get entry :face) 'romacs-icons-blue)))
                  ((ignore-errors (keymap-set map key command) t)))
        (setq bindings (append bindings
                               (list key (list (concat (if (string-empty-p icon) "" (concat icon " "))
                                                       (plist-get entry :name))
                                               command))))))
    (keymap-popup-attach map bindings)))

(defun romacs-mail-jump-with (open)
  "Pick a saved search by its key from a menu and call OPEN on its query.
\\[keyboard-quit] leaves everything as it was."
  (keymap-popup (romacs-mail--saved-search-menu open)))

(defun romacs-mail-jump ()
  "Open a saved search, picked by its key from a menu."
  (interactive)
  (romacs-mail-jump-with #'romacs-mail-search))

(defun romacs-mail-sync ()
  "Ask the daemon to sync every account in the background."
  (interactive)
  (romacs-mail--notify "Syncing mail..." nil 'mail-inbox 'romacs-working-running)
  (romacs-mail-request
   "sync" (romacs-agent-rpc-object)
   (lambda (_res err)
     (when err
       (romacs-mail--notify
        (format "Sync failed: %s" (or (gethash "message" err) "error")) 'error)))))

(provide 'romacs-mail-commands)
;;; romacs-mail-commands.el ends here
