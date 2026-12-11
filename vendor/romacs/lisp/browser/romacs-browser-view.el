;;; romacs-browser-view.el --- A page shown in its buffer  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; A browser buffer's text is one `(surface :id S :width W :height H)'
;; display object, which the renderer fills with the page's paints.  The
;; page follows the windows that show the buffer, from the window hooks
;; alone (nothing runs per frame):
;;
;; - its size is the body of the window showing it, in device pixels at
;;   the frame's scale: the window the user works in when it shows the
;;   buffer (the one a prompt was entered from while the minibuffer is
;;   selected), else the window whose size it took last while that still
;;   shows it, so a prompt or a move to another window resizes nothing;
;; - it is hidden (and paints nothing) while no window shows it;
;; - it has the keyboard focus while the selected window shows it, so
;;   not while a prompt reads in the minibuffer.
;;
;; A page that dies (its renderer crashed, or the helper ended) frees its
;; surface, and its buffer shows one line saying so.
;;
;; A window's helper that runs headless paints nothing the window shows:
;; its buffers show the reason, `romacs-browser-status''s :headless, in
;; place of the object, and the page still takes the window's size.
;;
;; A session with no display (`--batch') binds no surface: the object's
;; id is 0, which draws nothing.  Its frames' unit is a character cell,
;; which a headless page takes as `romacs-browser-text-cell' pixels.

;;; Code:

(require 'romacs-browser)

(declare-function romacs-browser--bind-surface "prims/browser.rs" (id))
(declare-function romacs-browser--unbind-surface "prims/browser.rs" (id surface))
(declare-function romacs-browser--resize "prims/browser.rs" (id width height scale))
(declare-function romacs-browser--hidden "prims/browser.rs" (id flag))
(declare-function romacs-browser--focus "prims/browser.rs" (id flag))
(declare-function romacs-device-scale "prims/graphics.rs" (&optional frame))

(defvar-local romacs-browser--surface nil
  "The surface this buffer's page draws as, or nil.")

(defvar-local romacs-browser--view nil
  "What this buffer's page was last told: (SIZE PIXELS SCALE HIDDEN
FOCUSED), SIZE (WIDTH . HEIGHT) in the frame's units, PIXELS the device
pixels in one (X . Y), SCALE the page's device pixels per CSS pixel.")

(defvar-local romacs-browser--owner nil
  "The window whose size this buffer's page took last, or nil.")

(defvar-local romacs-browser--headless nil
  "Why this buffer's page paints nothing its window shows, the line the
buffer shows in its place; nil when it paints.")

(defface romacs-browser-gone
  '((t :inherit shadow))
  "Face of the line a browser buffer shows once its page is gone."
  :group 'romacs-browser)

(defface romacs-browser-headless
  '((t :inherit shadow))
  "Face of the line a browser buffer shows while its page runs headless."
  :group 'romacs-browser)

(defconst romacs-browser-text-cell '(8 . 16)
  "Device pixels of a character cell, (WIDTH . HEIGHT), for a page shown
on a frame with no display (`--batch'), whose unit is the cell.")

(defun romacs-browser--scale (window)
  "Device pixels per frame pixel on WINDOW's frame: 1 without a display."
  (if (display-graphic-p (window-frame window)) (romacs-device-scale (window-frame window)) 1.0))

(defun romacs-browser--pixels (window)
  "Device pixels in one unit of WINDOW's frame, (X . Y): its scale on a
graphic frame, `romacs-browser-text-cell' on one with no display."
  (if (display-graphic-p (window-frame window))
      (let ((scale (romacs-browser--scale window))) (cons scale scale))
    romacs-browser-text-cell))

(defun romacs-browser--active-window ()
  "The window the user works in: while the minibuffer is selected and
active, the window its prompt was entered from, else the selected one."
  (let ((selected (selected-window)))
    (or (and (minibuffer-window-active-p selected) (minibuffer-selected-window)) selected)))

(defun romacs-browser--view-window (buffer)
  "The window whose size BUFFER's page takes: the window the user works in
\(`romacs-browser--active-window') when it shows BUFFER, else the window
whose size the page took last while it still shows BUFFER, else the
first window on any frame that does, else nil."
  (let ((active (romacs-browser--active-window))
        (owner (buffer-local-value 'romacs-browser--owner buffer)))
    (cond ((and (window-live-p active) (eq (window-buffer active) buffer)) active)
          ((and (window-live-p owner) (eq (window-buffer owner) buffer)) owner)
          (t (get-buffer-window buffer t)))))

(defun romacs-browser--window-size (window)
  "WINDOW's body, (WIDTH . HEIGHT) in its frame's pixels, at least 32 each."
  (cons (max 32 (window-body-width window t)) (max 32 (window-body-height window t))))

(defun romacs-browser--want-view (window)
  "What this buffer's page should be told now it takes WINDOW's size, as
`romacs-browser--view' says it: WINDOW's size and scale (the last ones
when WINDOW is nil, no window showing the buffer), whether it is hidden,
and whether it has the focus: only while WINDOW is the selected one."
  (let ((last romacs-browser--view))
    (list (if window (romacs-browser--window-size window) (nth 0 last))
          (if window (romacs-browser--pixels window) (nth 1 last))
          (if window (romacs-browser--scale window) (nth 2 last))
          (null window)
          (and window (eq window (selected-window)) t))))

(defun romacs-browser--device-size (size pixels)
  "SIZE, (WIDTH . HEIGHT) in frame units, in device pixels at PIXELS,
the device pixels in one unit (X . Y)."
  (cons (max 1 (round (* (car size) (car pixels)))) (max 1 (round (* (cdr size) (cdr pixels))))))

(defun romacs-browser--draw ()
  "Make this buffer's text the page's display object, at its view's size,
or while the page runs headless the line saying why."
  (let ((size (car romacs-browser--view)) (inhibit-read-only t))
    (with-silent-modifications
      (erase-buffer)
      (insert (if romacs-browser--headless
                  (propertize romacs-browser--headless 'face 'romacs-browser-headless)
                (propertize " " 'display `(surface :id ,(or romacs-browser--surface 0)
                                                   :width ,(car size) :height ,(cdr size)))))
      (goto-char (point-min)))))

(defun romacs-browser-view-headless (reason)
  "Show REASON, why this buffer's page runs headless, in place of the
page, or the page again when REASON is nil; nothing when that is what
the buffer shows already, or once the page is gone."
  (unless (or (equal reason romacs-browser--headless) (null romacs-browser--view))
    (setq romacs-browser--headless reason)
    (romacs-browser--draw)))

(defun romacs-browser--tell-view (page want)
  "Tell PAGE what of WANT (as `romacs-browser--view' says it) differs from
what it was last told, then record WANT, redrawing the buffer when its
size changed.  A call that fails records nothing, so the next try tells
it all again."
  (pcase-let* ((`(,size ,pixels ,scale ,hidden ,focused) want)
               (`(,old-size ,old-pixels ,old-scale ,old-hidden ,old-focused) romacs-browser--view)
               (resized (not (and (equal size old-size) (equal pixels old-pixels) (equal scale old-scale)))))
    (when resized
      (let ((device (romacs-browser--device-size size pixels)))
        (romacs-browser--resize page (car device) (cdr device) scale)))
    (unless (eq hidden old-hidden) (romacs-browser--hidden page hidden))
    (unless (eq focused old-focused) (romacs-browser--focus page focused))
    (setq romacs-browser--view want)
    (when resized (romacs-browser--draw))))

(defun romacs-browser--sync-views (&rest _)
  "Fit each browser buffer's live page to the windows showing it: its
size, whether it is hidden, and whether it has the focus.  The window
hooks call it; it tells a page only what changed, skips a dead one whose
death Lisp has not handled yet, and reports a failed call as a message,
going on with the other pages."
  (maphash (lambda (page buffer)
             (when (buffer-live-p buffer)
               (with-current-buffer buffer
                 (when (and romacs-browser--view (eq page romacs-browser-page))
                   (with-demoted-errors "Browser view: %S"
                     (unless (plist-get (romacs-browser-page-state page) :dead)
                       (let ((window (romacs-browser--view-window buffer)))
                         (romacs-browser--tell-view page (romacs-browser--want-view window))
                         (setq romacs-browser--owner window))))))))
           romacs-browser--buffers))

(defun romacs-browser--free-surface ()
  "Unbind and free the surface of this buffer's page, if it has one."
  (when (and romacs-browser-page romacs-browser--surface)
    (ignore-errors (romacs-browser--unbind-surface romacs-browser-page romacs-browser--surface)))
  (setq romacs-browser--surface nil))

(defun romacs-browser-view-open (url)
  "Open URL as this buffer's page, sized to the window that will show it
\(the one the user works in), bind its surface and draw it, after freeing the
surface of the page it showed (a dead one whose death has not been
handled yet).  Returns the page."
  (romacs-browser--free-surface)
  (let* ((window (romacs-browser--active-window))
         (size (romacs-browser--window-size window))
         (pixels (romacs-browser--pixels window))
         (scale (romacs-browser--scale window))
         (device (romacs-browser--device-size size pixels))
         (page (romacs-browser-open-page url (current-buffer) (car device) (cdr device) scale)))
    (setq romacs-browser--surface (romacs-browser--bind-surface page)
          romacs-browser--view (list size pixels scale nil nil))
    (romacs-browser--draw)
    (romacs-browser--tell-view page (list size pixels scale nil (eq window (selected-window))))
    (setq romacs-browser--owner window)
    page))

(defun romacs-browser-view-attach (page)
  "Make PAGE, which the browser opened (a page a page opened, hidden
until shown), this buffer's page and bind its surface, after freeing
the surface of the page it showed.  It takes a window's size, and is
drawn, once a window shows the buffer (`romacs-browser--sync-views').
Returns PAGE."
  (romacs-browser--free-surface)
  (romacs-browser-own-page page (current-buffer))
  (setq romacs-browser--surface (romacs-browser--bind-surface page)
        romacs-browser--view (list nil nil nil t nil)
        romacs-browser--owner nil)
  page)

(defun romacs-browser-view-gone (line)
  "This buffer's page is gone: free its surface, stop following the
windows, and make LINE, in `romacs-browser-gone' under its own faces,
the buffer's text."
  (romacs-browser--free-surface)
  (setq romacs-browser--view nil romacs-browser--owner nil)
  (let ((line (copy-sequence line)) (inhibit-read-only t))
    (add-face-text-property 0 (length line) 'romacs-browser-gone t line)
    (with-silent-modifications
      (erase-buffer)
      (insert line)
      (goto-char (point-min)))))

(defun romacs-browser-view-close ()
  "Free this buffer's surface, forget its window and close its page."
  (romacs-browser--free-surface)
  (setq romacs-browser--owner nil)
  (when romacs-browser-page (romacs-browser-close-page romacs-browser-page)))

(provide 'romacs-browser-view)
;;; romacs-browser-view.el ends here
