;;; romacs-browser-downloads.el --- The browser's downloads  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; Where a page's download goes, and what became of it.  A download is
;; saved under a fresh name in `romacs-browser-download-directory', or
;; where the user says when `romacs-browser-download-prompt' is set; a
;; name given to a download stays taken until it ends, so two at once
;; never share a file.  `romacs-browser-downloads' holds the session's
;; downloads, newest first; the echo area says when one starts and ends,
;; and a browser buffer's mode line shows the active ones' progress, its
;; text kept as downloads change, so a long history costs it nothing.
;; Commands cancel one, visit a finished one, or show one in Dired.

;;; Code:

(require 'cl-lib)
(require 'seq)
(require 'romacs-browser)

(defcustom romacs-browser-download-directory "~/Downloads/"
  "Directory the browser saves downloads in, made when missing."
  :type 'directory
  :group 'romacs-browser)

(defcustom romacs-browser-download-prompt nil
  "Non-nil means ask where to save each download.
Nil saves it in `romacs-browser-download-directory' under the name the
site suggests, made unique."
  :type 'boolean
  :group 'romacs-browser)

(defface romacs-browser-downloads-progress
  '((t :inherit shadow))
  "Face of a download's progress in the mode line and the echo area."
  :group 'romacs-browser)

(defface romacs-browser-downloads-done
  '((t :inherit success))
  "Face of a download that completed."
  :group 'romacs-browser)

(defface romacs-browser-downloads-failed
  '((t :inherit error))
  "Face of a download that was canceled or interrupted."
  :group 'romacs-browser)

(defvar romacs-browser-downloads nil
  "The session's downloads, newest first.
Each is a `download' event's plist with :page added: (:download ID
:status STATUS :url URL :path PATH :received N :total N :speed N :page
PAGE), STATUS one of `progress', `paused', `complete', `canceled' or
`interrupted', :total -1 when unknown.  A download's later changes
update its plist in place.")

(defvar romacs-browser-downloads--by-id (make-hash-table)
  "The plists of `romacs-browser-downloads' by their :download.")

(defvar romacs-browser-downloads--active (make-hash-table)
  "The downloads that have not ended, by their :download.")

(defvar romacs-browser-downloads--badge ""
  "The mode line's word of the active downloads, as they last changed.")

(defvar romacs-browser-downloads--taken (make-hash-table :test #'equal)
  "The files given to downloads that have not ended, as keys.")

(defvar romacs-browser-downloads--taken-by-id (make-hash-table)
  "Each running download's reserved file path, keyed by its :download id.")

(defvar romacs-browser-downloads--quiet (make-hash-table)
  "The running downloads the echo area does not tell, by their :download.")

(defun romacs-browser-downloads--fresh-name (dir name)
  "A file named NAME in DIR that neither exists nor is given to a download
yet: NAME, else NAME with \" (N)\" before its extension, N counting
from 1."
  (let* ((name (if (string-empty-p (or name "")) "download" (file-name-nondirectory name)))
         (base (file-name-sans-extension name))
         (ext (file-name-extension name t))
         (file (expand-file-name name dir))
         (n 0))
    (while (or (file-exists-p file) (gethash file romacs-browser-downloads--taken))
      (setq n (1+ n)
            file (expand-file-name (format "%s (%d)%s" base n ext) dir)))
    file))

(defun romacs-browser-downloads--read-file (plist dir default)
  "Read the file to save the download PLIST asks about, from DIR offering
DEFAULT; an existing or already-reserved file only if the user says to
replace it."
  (let ((file nil))
    (while (not file)
      (let ((chosen (expand-file-name (read-file-name (format "Save %s as: " (plist-get plist :name)) dir nil nil default))))
        (when (or (not (or (file-exists-p chosen) (gethash chosen romacs-browser-downloads--taken)))
                  (y-or-n-p (format "%s exists; replace it? " (abbreviate-file-name chosen))))
          (setq file chosen))))
    file))

(defun romacs-browser-downloads-quietly (id)
  "Have download ID's start and end not said in the echo area: one a
program asked for, which tells it itself."
  (when id (puthash id t romacs-browser-downloads--quiet)))

(defun romacs-browser-downloads-release (id &optional path)
  "Release any file reservation held for download ID and PATH, and forget
that it is quiet."
  (when id (remhash id romacs-browser-downloads--quiet))
  (when-let* ((reserved (and id (gethash id romacs-browser-downloads--taken-by-id))))
    (remhash reserved romacs-browser-downloads--taken)
    (remhash id romacs-browser-downloads--taken-by-id))
  (when (and path (not (string-empty-p path)))
    (remhash path romacs-browser-downloads--taken)))

;;;###autoload
(defun romacs-browser-downloads-destination (plist)
  "The file to save the download PLIST asks about (a `download' prompt's):
a fresh file for its :name in `romacs-browser-download-directory', made
when missing, or the file the user names when
`romacs-browser-download-prompt' is set."
  (let* ((dir (file-name-as-directory (expand-file-name romacs-browser-download-directory)))
         (fresh (romacs-browser-downloads--fresh-name dir (plist-get plist :name)))
         (id (plist-get plist :download))
         (file (if romacs-browser-download-prompt
                   (romacs-browser-downloads--read-file plist dir (file-name-nondirectory fresh))
                 (make-directory dir t)
                 fresh)))
    (puthash file (or id t) romacs-browser-downloads--taken)
    (when id (puthash id file romacs-browser-downloads--taken-by-id))
    file))

(defun romacs-browser-downloads--ended-p (download)
  "Whether DOWNLOAD has ended: completed, canceled or interrupted."
  (memq (plist-get download :status) '(complete canceled interrupted)))

(defun romacs-browser-downloads--percent (download)
  "DOWNLOAD's progress in percent, or nil when its size is unknown."
  (let ((total (plist-get download :total)))
    (and (natnump total) (> total 0) (/ (* 100 (plist-get download :received)) total))))

(defun romacs-browser-downloads--describe (download)
  "One line saying what DOWNLOAD is and where it stands, in its status's face."
  (let ((name (file-name-nondirectory (or (plist-get download :path) "")))
        (status (plist-get download :status))
        (percent (romacs-browser-downloads--percent download)))
    (concat (if (string-empty-p name) (plist-get download :url) name) " "
            (pcase status
              ('complete (propertize "done" 'face 'romacs-browser-downloads-done))
              ((or 'canceled 'interrupted) (propertize (symbol-name status) 'face 'romacs-browser-downloads-failed))
              (_ (propertize (if percent (format "%d%%" percent) (file-size-human-readable (plist-get download :received)))
                             'face 'romacs-browser-downloads-progress))))))

;;;###autoload
(defun romacs-browser-downloads-update (page plist)
  "Record PAGE's download change PLIST, a `download' event's, in
`romacs-browser-downloads', and say when a download starts or ends."
  (let* ((id (plist-get plist :download))
         (known (gethash id romacs-browser-downloads--by-id))
         (was-ended (and known (romacs-browser-downloads--ended-p known)))
         (quiet (gethash id romacs-browser-downloads--quiet))
         (download (romacs-browser-downloads--record id known (append plist (list :page page)))))
    (if (romacs-browser-downloads--ended-p download)
        (progn (remhash id romacs-browser-downloads--active)
               (romacs-browser-downloads-release id (plist-get download :path)))
      (puthash id download romacs-browser-downloads--active))
    (setq romacs-browser-downloads--badge (romacs-browser-downloads--count))
    (when (and (or (not known) (and (romacs-browser-downloads--ended-p download) (not was-ended)))
               (not quiet))
      (message "Download: %s" (romacs-browser-downloads--describe download)))
    (force-mode-line-update t)))

(defun romacs-browser-downloads--record (id known plist)
  "Download ID's record, KNOWN's plist updated in place to PLIST, else
PLIST made a new one, newest."
  (if (null known)
      (progn (push plist romacs-browser-downloads)
             (puthash id plist romacs-browser-downloads--by-id))
    (cl-loop for (key value) on plist by #'cddr do (plist-put known key value))
    known))

(defun romacs-browser-downloads--count ()
  "The word of the active downloads: their count and the newest one's
progress, or the empty string when none runs."
  (let ((newest nil) (count 0))
    (maphash (lambda (id download)
               (setq count (1+ count))
               (when (or (null newest) (> id (plist-get newest :download))) (setq newest download)))
             romacs-browser-downloads--active)
    (if (null newest)
        ""
      (let ((percent (romacs-browser-downloads--percent newest)))
        (propertize (format " ↓%d%s" count (if percent (format " %d%%" percent) ""))
                    'face 'romacs-browser-downloads-progress)))))

(defun romacs-browser-downloads-badge ()
  "The mode line's word of the active downloads: their count and the
newest one's progress, or the empty string when none runs."
  romacs-browser-downloads--badge)

(defun romacs-browser-downloads--read (prompt keep)
  "Read with PROMPT one of the downloads KEEP accepts, by its description;
its plist.  Signals a user error when there is none."
  (let* ((choices (mapcar (lambda (download)
                            (cons (format "%d %s" (plist-get download :download)
                                          (substring-no-properties (romacs-browser-downloads--describe download)))
                                  download))
                          (seq-filter keep romacs-browser-downloads))))
    (unless choices (user-error "No such download"))
    (cdr (assoc (completing-read prompt choices nil t nil nil (caar choices)) choices))))

;;;###autoload
(defun romacs-browser-download-cancel (download)
  "Cancel DOWNLOAD, read among the active ones."
  (interactive (list (romacs-browser-downloads--read "Cancel download: " (lambda (d) (not (romacs-browser-downloads--ended-p d))))))
  (romacs-browser-download-action (plist-get download :download) 'cancel))

;;;###autoload
(defun romacs-browser-download-open (download)
  "Visit DOWNLOAD's file, read among the completed downloads."
  (interactive (list (romacs-browser-downloads--read "Open download: " (lambda (d) (eq (plist-get d :status) 'complete)))))
  (find-file (plist-get download :path)))

;;;###autoload
(defun romacs-browser-download-dired (download)
  "Show DOWNLOAD's file in Dired, read among the downloads with a file."
  (interactive (list (romacs-browser-downloads--read "Show download: " (lambda (d) (not (string-empty-p (plist-get d :path)))))))
  (dired-jump nil (plist-get download :path)))

;;;###autoload
(defun romacs-browser-downloads-status ()
  "Say in the echo area how each of the session's downloads stands."
  (interactive)
  (message "%s" (if romacs-browser-downloads
                    (mapconcat #'romacs-browser-downloads--describe romacs-browser-downloads "\n")
                  "No downloads")))

(provide 'romacs-browser-downloads)
;;; romacs-browser-downloads.el ends here
