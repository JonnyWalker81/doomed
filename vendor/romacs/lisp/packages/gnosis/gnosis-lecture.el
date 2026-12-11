;;; gnosis-lecture.el --- Lecture illustrations in explanations -*- lexical-binding: t; -*-

;; Copyright (C) 2026 Free Software Foundation, Inc.
;; Author: Thanos Apollo <public@thanosapollo.org>
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Attach a local raster or natively rendered physical document page to a
;; native draft's Parathema.  Only the extracted raster is managed; citations
;; retain the external original, which is never bundled or fetched.

;;; Code:

(require 'cl-lib)
(require 'documents)
(require 'gnosis-image)
(require 'ol)
(require 'org-element)
(require 'url-util)

(declare-function gnosis--draft-check-owner "gnosis" ())
(declare-function gnosis-export-parse-themata "gnosis-export-import" (&optional separator))
(declare-function pdf-view-goto-page "ext:pdf-view" (page &optional window))
(declare-function romacs-document-query "prims/document.rs" (path password query))

(define-error 'gnosis-lecture-error "Lecture media unavailable" 'user-error)

(defconst gnosis-lecture--max-edge 1800
  "Maximum pixel length of the longest edge of a rendered document page.")

(defconst gnosis-lecture--probe-width 64
  "Pixel width used to probe a document page's aspect ratio before rendering.")

(defvar-local gnosis-lecture--job nil
  "Current lecture attachment job, or nil.")

(defun gnosis-lecture--file (file)
  "Return readable local regular FILE, refusing remote sources."
  (when (file-remote-p file) (user-error "Lecture media must be local"))
  (let ((file (expand-file-name file)))
    (unless (and (file-regular-p file) (file-readable-p file))
      (user-error "Lecture source unavailable: %s" file))
    file))

(defun gnosis-lecture--digest (file &optional document)
  "Return the identity of local FILE: a DOCUMENT's or an image's.
A document's is `documents-store-identity', a digest of its size and its
first and last 64 KiB, so an atlas of hundreds of MiB is never read
whole; an image's the SHA256 of all its bytes, refused unread past
`gnosis-image-max-bytes'."
  (let ((file (gnosis-lecture--file file)))
    (if document
        (documents-store-identity file)
      (when (> (file-attribute-size (file-attributes (file-truename file))) gnosis-image-max-bytes)
        (user-error "Lecture image exceeds %d MiB" (/ gnosis-image-max-bytes 1048576)))
      (with-temp-buffer
        (set-buffer-multibyte nil)
        (insert-file-contents-literally file)
        (secure-hash 'sha256 (current-buffer))))))

(defun gnosis-lecture--path (file &optional page)
  "Return canonical lecture link path for local FILE and optional PAGE."
  (format "%d:%s" (or page 0) (url-hexify-string file)))

(defun gnosis-lecture--citation (file page)
  "Return an actionable local FILE citation, optionally to physical PAGE."
  (org-link-make-string
   (concat "gnosis-lecture:" (gnosis-lecture--path file page))
   (format "%s%s" (file-name-nondirectory file)
           (if page (format ", physical page %d" page) ""))))

(defun gnosis-lecture--docview-target (path)
  "Decode a docview or pdfview link PATH as (FILE PAGE)."
  (unless (string-match "\\`\\(.+?\\)\\(?:::\\([0-9]+\\)\\(?:\\+\\+.*\\)?\\)?\\'" path)
    (user-error "Malformed document source link"))
  (let ((raw (match-string 1 path))
        (page-str (match-string 2 path)))
    (unless (and (file-name-absolute-p raw) (not (file-remote-p raw)))
      (user-error "Lecture source must be an absolute local file"))
    (let ((page (and page-str (string-to-number page-str))))
      (when (and page (<= page 0))
        (user-error "Physical page must be a positive integer"))
      (list (expand-file-name raw) page))))

(defun gnosis-lecture--target (path)
  "Decode lecture or docview link PATH as (FILE PAGE), nil for raster pages."
  (cond
   ((string-match "\\`\\(?:docview\\|pdfview\\):\\(.+\\)\\'" path)
    (gnosis-lecture--docview-target (match-string 1 path)))
   ((string-match "\\`\\([0-9]+\\):\\(.+\\)\\'" path)
    (let ((page (string-to-number (match-string 1 path)))
          (file (decode-coding-string (url-unhex-string (match-string 2 path)) 'utf-8)))
      (unless (and (file-name-absolute-p file) (not (file-remote-p file)))
        (user-error "Lecture source must be an absolute local file"))
      (list file (and (> page 0) page))))
   (t (user-error "Malformed lecture source link"))))

(defun gnosis-lecture--check-page (file page)
  "Require physical PAGE to exist in local document FILE."
  (unless (fboundp 'romacs-document-query)
    (user-error "Native document engine is unavailable"))
  (unless (and (integerp page) (> page 0))
    (user-error "Physical page must be a positive integer"))
  (let ((pages (condition-case nil
                   (plist-get (documents-query-file file '(info)) :pages)
                 (document-error nil))))
    (unless (and (integerp pages) (<= page pages))
      (user-error "Original document page unavailable; verify the physical page and source"))))

(defun gnosis-lecture--render-width (width height max-edge &optional pad)
  "Return pixel width to fit WIDTH x HEIGHT within MAX-EDGE.
When PAD is non-nil, add half a pixel to HEIGHT for probe rounding."
  (let ((effective-height (+ (float height) (if pad 0.5 0.0))))
    (if (and (> width 0) (> effective-height width))
        (max 16 (min max-edge (floor (* (float max-edge) width) effective-height)))
      max-edge)))

(defun gnosis-lecture--picture (file page width output)
  "Render PAGE of FILE at pixel WIDTH into PNG OUTPUT."
  (condition-case err
      (documents-query-file file (list 'picture page width output))
    (document-error
     (user-error "Document page unavailable: %s" (error-message-string err)))))

(defun gnosis-lecture--render-page (file page directory)
  "Render physical PAGE of local document FILE into DIRECTORY as PNG.
Return the PNG path, fitting its longest edge within
`gnosis-lecture--max-edge'."
  (gnosis-lecture--check-page file page)
  (let* ((probe (expand-file-name "probe.png" directory))
         (output (expand-file-name "page.png" directory))
         (sample (gnosis-lecture--picture file page gnosis-lecture--probe-width probe))
         (width (gnosis-lecture--render-width (or (plist-get sample :width) 0)
                                              (or (plist-get sample :height) 0)
                                              gnosis-lecture--max-edge t))
         (size (gnosis-lecture--picture file page width output)))
    (when (file-exists-p probe) (delete-file probe))
    (let ((rw (or (plist-get size :width) 0))
          (rh (or (plist-get size :height) 0)))
      (when (> rh gnosis-lecture--max-edge)
        (let ((narrow (gnosis-lecture--render-width rw rh gnosis-lecture--max-edge)))
          (when (< narrow rw)
            (gnosis-lecture--picture file page narrow output)))))
    output))

(defun gnosis-lecture-open (path &optional _argument validate)
  "Open original lecture or document link PATH at its physical page.
Missing external originals are media errors; managed illustrations remain
usable.  Native `documents-mode' or an already configured pdf-tools handles
documents.  Call optional VALIDATE through navigation before changing the page."
  (pcase-let ((`(,file ,page) (gnosis-lecture--target path)))
    (condition-case err
        (progn
          (gnosis-lecture--file file)
          (when page (gnosis-lecture--check-page file page)))
      (error (signal 'gnosis-lecture-error (list (error-message-string err)))))
    (when validate (funcall validate))
    (let ((enable-local-variables nil) (enable-local-eval nil))
      (find-file file))
    (when validate (funcall validate))
    (unless (and buffer-file-name (file-equal-p file buffer-file-name))
      (signal 'gnosis-lecture-error '("Source buffer changed during navigation")))
    (when page
      (cond ((derived-mode-p 'pdf-view-mode) (pdf-view-goto-page page))
            ((derived-mode-p 'documents-mode) (documents-goto-page page))
            (t (signal 'gnosis-lecture-error
                       '("Document source requires the document viewer or pdf-tools")))))
    (when validate (funcall validate))))

(org-link-set-parameters "gnosis-lecture" :follow #'gnosis-lecture-open)

(defun gnosis-lecture--source-candidate (type path)
  "Return a source completion candidate for Org link TYPE and PATH, or nil."
  (let ((target (pcase type
                  ("gnosis-lecture" (gnosis-lecture--target path))
                  ((or "docview" "pdfview")
                   (condition-case nil (gnosis-lecture--docview-target path)
                     (user-error nil)))
                  ("fuzzy"
                   (when (string-match "\\`\\(?:docview\\|pdfview\\):\\(.+\\)\\'" path)
                     (condition-case nil (gnosis-lecture--docview-target (match-string 1 path))
                       (user-error nil)))))))
    (when target
      (pcase-let ((`(,file ,page) target))
        (cons (format "Lecture: %s%s" file
                      (if page (format " (page %d)" page) ""))
              (cons 'lecture (gnosis-lecture--path file page)))))))

(defun gnosis-lecture-sources (text)
  "Return source completion candidates from authored TEXT.
Recognize `gnosis-lecture:', `docview:', and `pdfview:' Org links."
  (with-temp-buffer
    (insert (or text ""))
    (org-mode)
    (org-element-map (org-element-parse-buffer) 'link
      (lambda (link)
        (gnosis-lecture--source-candidate (org-element-property :type link)
                                          (org-element-property :path link))))))

(defun gnosis-lecture--document-buffer-p (buffer)
  "Return non-nil when BUFFER is a live `documents-mode' buffer on a local file."
  (and (buffer-live-p buffer)
       (with-current-buffer buffer
         (and (derived-mode-p 'documents-mode)
              buffer-file-name
              (not (file-remote-p buffer-file-name))))))

(defun gnosis-lecture--visible-document-buffers ()
  "Return live local `documents-mode' buffers shown in windows, deduplicated."
  (delete-dups
   (cl-loop for window in (window-list nil 'no-minibuffer)
            for buffer = (window-buffer window)
            when (gnosis-lecture--document-buffer-p buffer)
            collect buffer)))

(defun gnosis-lecture--document-buffers ()
  "Return live local `documents-mode' buffers, visible windows first."
  (let* ((visible (gnosis-lecture--visible-document-buffers))
         (others (cl-loop for buffer in (buffer-list)
                          when (and (gnosis-lecture--document-buffer-p buffer)
                                    (not (memq buffer visible)))
                          collect buffer)))
    (append visible others)))

(defun gnosis-lecture--document-place (buffer)
  "Return (FILE . PAGE) for `documents-mode' BUFFER."
  (with-current-buffer buffer
    (cons (expand-file-name buffer-file-name) (documents-current-page))))

(defun gnosis-lecture--visible-document ()
  "Return (FILE . PAGE) for the first visible `documents-mode' buffer, or nil."
  (when-let* ((buffer (car (gnosis-lecture--visible-document-buffers))))
    (gnosis-lecture--document-place buffer)))

(defun gnosis-lecture--draft-position ()
  "Return insertion point at the end of this single draft's Parathema section."
  (save-restriction
    (widen)
    (let* ((document (org-element-parse-buffer))
           (sections (org-element-map document 'headline
                       (lambda (h)
                         (when (and (= (org-element-property :level h) 2)
                                    (equal (org-element-property :raw-value h) "Parathema"))
                           h)))))
      (unless (and (= (length (gnosis-export-parse-themata)) 1)
                   (= (length sections) 1))
        (user-error "Attach in a single thema draft with a Parathema section"))
      (org-element-property :end (car sections)))))

(defun gnosis-lecture--check (job)
  "Require JOB to retain its original draft and database."
  (let ((buffer (plist-get job :buffer)))
    (unless (and (buffer-live-p buffer)
                 (with-current-buffer buffer
                   (and (eq gnosis-lecture--job job)
                        (derived-mode-p 'gnosis-edit-mode)
                        (not buffer-file-name)
                        (= (buffer-chars-modified-tick) (plist-get job :tick)))))
      (user-error "Lecture draft changed; attach again"))
    (gnosis-assets-root (plist-get job :database))
    (with-current-buffer buffer (gnosis--draft-check-owner))))

(defun gnosis-lecture--cleanup (job)
  "Retire JOB and delete its private staging directory."
  (let ((buffer (plist-get job :buffer)))
    (when (buffer-live-p buffer)
      (with-current-buffer buffer
        (when (eq gnosis-lecture--job job)
          (setq gnosis-lecture--job nil)
          (remove-hook 'kill-buffer-hook #'gnosis-lecture-cancel t)
          (remove-hook 'change-major-mode-hook #'gnosis-lecture-cancel t)
          (remove-hook 'after-set-visited-file-name-hook #'gnosis-lecture-cancel t)))))
  (when-let* ((directory (plist-get job :directory)))
    (when (file-directory-p directory) (delete-directory directory t))))

;;;###autoload
(defun gnosis-lecture-cancel ()
  "Cancel this draft's pending lecture attachment without changing its text."
  (interactive nil gnosis-edit-mode)
  (when gnosis-lecture--job
    (gnosis-lecture--cleanup gnosis-lecture--job)
    (message "Lecture attachment cancelled")))

(defun gnosis-lecture--publish (job image)
  "Publish IMAGE and append it to JOB's original Parathema."
  (gnosis-lecture--check job)
  (unless (equal (plist-get job :digest)
                 (gnosis-lecture--digest (plist-get job :file) (plist-get job :document)))
    (user-error "Lecture source changed; attach again"))
  (let* ((citation (gnosis-lecture--citation (plist-get job :file) (plist-get job :page)))
         (reference (gnosis-image-import image nil citation)))
    (gnosis-lecture--check job)
    (with-current-buffer (plist-get job :buffer)
      (save-excursion
        (save-restriction
          (widen)
          (goto-char (plist-get job :position))
          (atomic-change-group
            (insert (format "\n[[gnosis-image:%s]]\n%s\n" reference citation))))))
    reference))

(defun gnosis-lecture--read-source (file page)
  "Resolve local FILE and optional physical PAGE, prompting when nil.
Return (FILE PAGE DOCUMENT-P)."
  (let* ((visible (gnosis-lecture--visible-document))
         (chosen (or file
                     (if visible
                         (read-file-name
                          (format "Lecture image or document (default %s): "
                                  (file-name-nondirectory (car visible)))
                          (file-name-directory (car visible))
                          (car visible) t)
                       (read-file-name "Lecture image or document: " nil nil t))))
         (resolved (gnosis-lecture--file chosen))
         (document (documents-viewable-p resolved))
         (default-page (if (and visible (file-exists-p (car visible))
                                (file-equal-p resolved (car visible)))
                           (cdr visible)
                         1))
         (resolved-page (and document
                             (or page (read-number "Physical page (1-based): " default-page)))))
    (list resolved resolved-page document)))

(defun gnosis-lecture--stage-image (job)
  "Copy raster FILE of JOB into its staging directory and verify its digest."
  (let ((image (expand-file-name "image" (plist-get job :directory))))
    (copy-file (plist-get job :file) image)
    (unless (equal (plist-get job :digest) (gnosis-lecture--digest image))
      (user-error "Lecture image changed while copying; attach again"))
    image))

(defun gnosis-lecture--begin-job ()
  "Initialize and register a lecture attachment job for the current draft."
  (unless (derived-mode-p 'gnosis-edit-mode) (user-error "Open a Gnosis draft first"))
  (gnosis--draft-check-owner)
  (when gnosis-lecture--job (user-error "Lecture attachment pending; cancel it first"))
  (let ((job (list :buffer (current-buffer)
                   :database (gnosis--ensure-db)
                   :tick (buffer-chars-modified-tick)
                   :position (gnosis-lecture--draft-position)
                   :directory nil :file nil :page nil :document nil :digest nil)))
    (setq gnosis-lecture--job job)
    (add-hook 'kill-buffer-hook #'gnosis-lecture-cancel nil t)
    (add-hook 'change-major-mode-hook #'gnosis-lecture-cancel nil t)
    (add-hook 'after-set-visited-file-name-hook #'gnosis-lecture-cancel nil t)
    job))

;;;###autoload
(defun gnosis-lecture-attach (&optional file page)
  "Attach local image FILE or physical document PAGE to this draft's Parathema.
Prompt for FILE and a 1-based physical PAGE when interactive, defaulting to a
visible `documents-mode' buffer when one is shown.  PNG and JPEG are copied to
managed storage.  Supported documents (PDF, EPUB, XPS, CBZ, etc.) are rendered
natively through `romacs-document-query'.  Only the illustration is bundled by
content export, never the original document."
  (interactive nil gnosis-edit-mode)
  (let ((job (gnosis-lecture--begin-job)))
    (unwind-protect
        (pcase-let ((`(,resolved ,resolved-page ,document)
                     (gnosis-lecture--read-source file page)))
          (gnosis-lecture--check job)
          (when (and document (not (and (integerp resolved-page) (> resolved-page 0))))
            (user-error "Physical page must be a positive integer"))
          (setf (plist-get job :file) resolved
                (plist-get job :page) resolved-page
                (plist-get job :document) document
                (plist-get job :digest) (gnosis-lecture--digest resolved document)
                (plist-get job :directory) (make-temp-file "gnosis-lecture-" t))
          (let ((image (if document
                           (gnosis-lecture--render-page resolved resolved-page
                                                        (plist-get job :directory))
                         (gnosis-lecture--stage-image job))))
            (gnosis-lecture--publish job image)
            (message (if document "Lecture page attached to Parathema"
                       "Lecture image attached to Parathema")))
          job)
      (gnosis-lecture--cleanup job))))

(defun gnosis-lecture--pick-document ()
  "Return (FILE . PAGE) for a visible or open `documents-mode' buffer."
  (let ((pool (or (gnosis-lecture--visible-document-buffers)
                  (gnosis-lecture--document-buffers))))
    (unless pool (user-error "No open document buffer"))
    (if (null (cdr pool))
        (gnosis-lecture--document-place (car pool))
      (let* ((choices (cl-loop for buf in pool for index from 1
                               for place = (gnosis-lecture--document-place buf)
                               collect (cons (format "[%d] %s (page %d)"
                                                     index (buffer-name buf) (cdr place))
                                             place)))
             (picked (completing-read "Attach page from document: " choices nil t)))
        (or (cdr (assoc picked choices)) (user-error "No document selected"))))))

;;;###autoload
(defun gnosis-lecture-attach-from-document ()
  "Attach the current page of a visible or open `documents-mode' buffer.
When a single document buffer is visible, attach its current page without
prompting; otherwise choose among open document buffers."
  (interactive nil gnosis-edit-mode)
  (unless (derived-mode-p 'gnosis-edit-mode) (user-error "Open a Gnosis draft first"))
  (gnosis--draft-check-owner)
  (when gnosis-lecture--job (user-error "Lecture attachment pending; cancel it first"))
  (let* ((buffer (current-buffer))
         (tick (buffer-chars-modified-tick))
         (place (gnosis-lecture--pick-document)))
    (unless (and (eq buffer (current-buffer))
                 (derived-mode-p 'gnosis-edit-mode)
                 (= (buffer-chars-modified-tick) tick))
      (user-error "Lecture draft changed; attach again"))
    (gnosis-lecture-attach (car place) (cdr place))))

(provide 'gnosis-lecture)
;;; gnosis-lecture.el ends here
