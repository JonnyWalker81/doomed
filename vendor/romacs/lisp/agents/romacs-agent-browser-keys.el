;;; romacs-agent-browser-keys.el --- Emacs keys as a page's key presses  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; The keys an agent presses on a web page (browser_act's press), written
;; as Emacs writes them, as the key presses DevTools sends a page: the
;; tables of crates/romacs-vm/src/browser_keys.rs, for the US layout.
;; Pure: no page is touched here.

;;; Code:

(require 'cl-lib)

(defconst romacs-agent-browser-keys--named
  '((return "Enter" 13 "\r") (tab "Tab" 9 "\t") (backtab "Tab" 9 "\t") (escape "Escape" 27)
    (backspace "Backspace" 8) (delete "Delete" 46) (deletechar "Delete" 46) (insert "Insert" 45)
    (prior "PageUp" 33) (next "PageDown" 34) (end "End" 35) (home "Home" 36)
    (left "ArrowLeft" 37) (up "ArrowUp" 38) (right "ArrowRight" 39) (down "ArrowDown" 40))
  "The keys a press names, by Emacs's name: the page's name of each, its
Windows key code and the text it types, as browser_keys.rs has them.")

(defconst romacs-agent-browser-keys--characters '((9 . tab) (13 . return) (27 . escape) (127 . backspace))
  "The characters Emacs reads for named keys: TAB, RET, ESC, DEL.")

(defconst romacs-agent-browser-keys--punctuation
  '((?\; ?: #xBA) (?= ?+ #xBB) (?, ?< #xBC) (?- ?_ #xBD) (?. ?> #xBE) (?/ ?? #xBF) (?` ?~ #xC0)
    (?\[ ?{ #xDB) (?\\ ?| #xDC) (?\] ?} #xDD) (?' ?\" #xDE))
  "The US layout's punctuation keys: the plain character, the shifted
one, the key code.")

(defun romacs-agent-browser-keys (text)
  "The events of TEXT, keys as Emacs writes them, or a `user-error'."
  (let ((keys (condition-case nil (key-parse text) (error nil))))
    (if (and keys (> (length keys) 0)) (append keys nil) (user-error "Not keys as Emacs writes them: %s" text))))

(defun romacs-agent-browser-keys--character-code (char)
  "The Windows key code of the US-layout key that types CHAR, and whether
it takes Shift: (CODE . SHIFTED); 0 for a character no key types."
  (let ((punctuation (cl-find-if (lambda (entry) (memq char (take 2 entry))) romacs-agent-browser-keys--punctuation))
        (digit (cl-position char ")!@#$%^&*(")))
    (cond ((<= ?a char ?z) (cons (- char 32) nil))
          ((or (<= ?A char ?Z) (<= ?0 char ?9) (= char ?\s)) (cons char (<= ?A char ?Z)))
          (digit (cons (+ ?0 digit) t))
          (punctuation (cons (nth 2 punctuation) (eq char (nth 1 punctuation))))
          (t (cons 0 nil)))))

(defun romacs-agent-browser-keys--event-parts (event)
  "EVENT as (BASE . MODIFIERS): BASE a character or a key's name, a
control character its letter with `control'."
  (if (integerp event)
      (let ((char (logand event #x3fffff))
            (modifiers (cl-loop for (bit . modifier) in '((#x8000000 . meta) (#x4000000 . control) (#x2000000 . shift)
                                                         (#x1000000 . hyper) (#x800000 . super) (#x400000 . alt))
                                when (/= 0 (logand event bit)) collect modifier)))
        (cond ((alist-get char romacs-agent-browser-keys--characters)
               (cons (alist-get char romacs-agent-browser-keys--characters) modifiers))
              ((= char 0) (cons ?\s (cons 'control modifiers)))
              ((<= 1 char 26) (cons (+ char 96) (cons 'control modifiers)))
              ((<= 28 char 31) (cons (+ char 64) (cons 'control modifiers)))
              (t (cons char modifiers))))
    (cons (or (event-basic-type event)
              (intern (replace-regexp-in-string "\\`\\(?:[ACHMSs]-\\)+" "" (symbol-name event))))
          (event-modifiers event))))

(defun romacs-agent-browser-key-press (event)
  "EVENT, a key, as a page's key press, as browser_keys.rs presses it:
\(KEY CODE TEXT MODIFIERS), KEY the page's name of it, CODE its Windows
key code, TEXT what it types or nil, MODIFIERS DevTools' bits (1 Alt for
Meta, 2 Control, 8 Shift); or a `user-error' for a key pages lack."
  (pcase-let* ((`(,base . ,modifiers) (romacs-agent-browser-keys--event-parts event))
               (function-key (and (symbolp base) (string-match "\\`f\\([0-9]+\\)\\'" (symbol-name base))
                                  (string-to-number (match-string 1 (symbol-name base)))))
               (named (and (symbolp base) (assq base romacs-agent-browser-keys--named)))
               (types (not (or (memq 'control modifiers) (memq 'meta modifiers)))))
    (when (cl-intersection modifiers '(super hyper alt))
      (user-error "Pages have no key %s: it stays Romacs's" (single-key-description event)))
    (let ((shift (or (memq 'shift modifiers) (eq base 'backtab))))
      (cl-flet ((bits (shifted) (logior (if (memq 'meta modifiers) 1 0) (if (memq 'control modifiers) 2 0)
                                        (if (or shift shifted) 8 0))))
        (cond (named (list (nth 1 named) (nth 2 named) (and types (nth 3 named)) (bits nil)))
              ((and function-key (<= 1 function-key 24))
               (list (format "F%d" function-key) (+ #x6F function-key) nil (bits nil)))
              ((characterp base)
               (let* ((char (if (and shift (<= ?a base ?z)) (upcase base) base))
                      (code (romacs-agent-browser-keys--character-code char)))
                 (list (string char) (car code) (and types (string char)) (bits (cdr code)))))
              (t (user-error "Pages have no key %s" (single-key-description event))))))))

(provide 'romacs-agent-browser-keys)
;;; romacs-agent-browser-keys.el ends here
