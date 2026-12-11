;;; romacs-pane-header-test.el --- Pane headers: config and wiring -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

(require 'romacs-pane-header)

(defmacro romacs-pane-header-test--with-mode (&rest body)
  "Run BODY with `romacs-pane-header-mode' on, then turn it off."
  (declare (indent 0))
  `(unwind-protect (progn (romacs-pane-header-mode 1) ,@body)
     (romacs-pane-header-mode -1)))

(romacs-deftest romacs-pane-header-installs-over-gnu-and-restores-it ()
  (let ((gnu (default-value 'mode-line-format)))
    (romacs-should (eq gnu romacs-pane-header--gnu-mode-line))
    (romacs-pane-header-test--with-mode
      (romacs-should (eq (default-value 'mode-line-format) romacs-pane-header-mode-line-format)))
    (romacs-should (eq (default-value 'mode-line-format) gnu))))

(romacs-deftest romacs-pane-header-keeps-a-format-it-did-not-install ()
  (let ((gnu (default-value 'mode-line-format))
        (package (list "package" "%b")))
    (unwind-protect
        (romacs-pane-header-test--with-mode
          (setq-default mode-line-format package)
          (romacs-pane-header-mode -1)
          (romacs-should (eq (default-value 'mode-line-format) package))
          (romacs-pane-header-mode 1)
          (romacs-should (eq (default-value 'mode-line-format) package)))
      (setq-default mode-line-format gnu))))

(romacs-deftest romacs-pane-header-stays-under-classic-chrome ()
  (let ((gnu (default-value 'mode-line-format)))
    (unwind-protect
        (progn
          (romacs-pane-header-mode 1)
          (romacs-classic-chrome 1)
          (romacs-should romacs-pane-header-mode)
          (romacs-should (eq (default-value 'mode-line-format) romacs-pane-header-mode-line-format))
          (romacs-classic-chrome -1)
          (romacs-should (eq (default-value 'mode-line-format) romacs-pane-header-mode-line-format)))
      (romacs-classic-chrome -1)
      (romacs-pane-header-mode -1)
      (setq-default mode-line-format gnu))))

(romacs-deftest romacs-pane-header-leaves-a-buffers-own-format ()
  (with-temp-buffer
    (setq-local mode-line-format '("own"))
    (romacs-pane-header-test--with-mode
      (romacs-should (equal mode-line-format '("own"))))
    (romacs-should (equal mode-line-format '("own")))))

(romacs-deftest romacs-pane-header-counts-search-matches-when-isearch-publishes ()
  (romacs-pane-header-test--with-mode
    (with-temp-buffer
      (let ((isearch-mode t) (isearch-lazy-count-current nil) (isearch-lazy-count-total nil))
        (run-hooks 'lazy-count-update-hook)
        (romacs-should-not romacs-pane-header--seg-search)
        (setq isearch-lazy-count-current 0 isearch-lazy-count-total 0)
        (run-hooks 'lazy-count-update-hook)
        (romacs-should-not romacs-pane-header--seg-search)
        (setq isearch-lazy-count-current 3 isearch-lazy-count-total 12)
        (run-hooks 'lazy-count-update-hook)
        (romacs-should (string-suffix-p " 3/12" (substring-no-properties romacs-pane-header--seg-search))))
      (let ((isearch-mode nil))
        (run-hooks 'isearch-mode-end-hook)
        (romacs-should-not romacs-pane-header--seg-search)))))

(defvar romacs-pane-header-test--computed 0)
(defvar romacs-pane-header-test-hook nil)
(defvar romacs-pane-header-test-var "a")

(romacs-deftest romacs-pane-header-wires-function-on-hooks-and-vars ()
  (let ((saved romacs-pane-header-segments))
    (unwind-protect
        (romacs-pane-header-test--with-mode
          (with-temp-buffer
            (setq romacs-pane-header-test--computed 0 romacs-pane-header-test-var "a")
            (setopt romacs-pane-header-segments
                    (append saved `((probe :function ,(lambda ()
                                                        (setq romacs-pane-header-test--computed (1+ romacs-pane-header-test--computed))
                                                        (format "p:%s" romacs-pane-header-test-var))
                                           :on (romacs-pane-header-test-hook romacs-pane-header-test-var)))))
            (romacs-should (equal romacs-pane-header--seg-probe "p:a"))
            (let ((before romacs-pane-header-test--computed))
              (run-hooks 'romacs-pane-header-test-hook)
              (romacs-should (= romacs-pane-header-test--computed (1+ before))))
            (setq romacs-pane-header-test-var "b")
            (romacs-should (equal romacs-pane-header--seg-probe "p:b"))))
      (setopt romacs-pane-header-segments saved))))

(romacs-deftest romacs-pane-header-computes-global-function-segment-once ()
  (let ((saved romacs-pane-header-segments)
        (buffers (list (generate-new-buffer "a") (generate-new-buffer "b"))))
    (unwind-protect
        (romacs-pane-header-test--with-mode
          (setq romacs-pane-header-test--computed 0)
          (setopt romacs-pane-header-segments
                  (append saved `((gprobe :function ,(lambda ()
                                                       (setq romacs-pane-header-test--computed (1+ romacs-pane-header-test--computed))
                                                       "G")
                                          :local nil))))
          (romacs-should (= romacs-pane-header-test--computed 1))
          (romacs-should (equal romacs-pane-header--seg-gprobe "G")))
      (setopt romacs-pane-header-segments saved)
      (mapc #'kill-buffer buffers))))

(romacs-deftest romacs-icons-fall-back-without-their-font ()
  (let ((romacs-icons--font nil))
    (romacs-should (equal (romacs-icon 'modified) "●"))
    (romacs-should-not (romacs-icon 'lisp))
    (let ((romacs-icons-ascii t))
      (romacs-should (equal (romacs-icon 'modified) "*"))))
  (let ((romacs-icons--font t))
    (romacs-should (equal (romacs-icon 'modified) (string (romacs-icons-glyph "nf-md-content_save_edit"))))
    (romacs-should (equal (get-text-property 0 'face (romacs-icon 'error 'error)) '(error romacs-icon)))
    (with-temp-buffer
      (emacs-lisp-mode)
      (romacs-pane-header--refresh-mode-icon)
      (romacs-should (string-prefix-p (string (romacs-icons-glyph "nf-custom-emacs") ?\s) romacs-pane-header--mode-icon)))
    ;; A mode no icon names (fundamental, special) shows Romacs's R.
    (dolist (mode '(fundamental-mode special-mode))
      (with-temp-buffer
        (funcall mode)
        (romacs-pane-header--refresh-mode-icon)
        (romacs-should (string-prefix-p (string #xFE038 ?\s) romacs-pane-header--mode-icon))))))

(provide 'romacs-pane-header-test)
;;; romacs-pane-header-test.el ends here
