;;; regex-micro.el --- the Doom typing hot spots, alone, on the 3 MB corpus  -*- lexical-binding: t -*-

;; emacs --batch -l tools/bench/regex-micro.el FILE
;; neomacs --batch -l tools/bench/regex-micro.el FILE
;; Prints milliseconds per call (median of 5) for the searches smartparens'
;; Rust filter and yasnippet-capf run on each typed character, with point
;; on line 20000, and the result so both editors are seen to do the same work.

(require 'thingatpt)

(defun regex-micro--time (n fn)
  (let (times result)
    (dotimes (_ 5)
      (let ((t0 (float-time)))
        (dotimes (_ n) (setq result (funcall fn)))
        (push (/ (* 1000 (- (float-time) t0)) n) times)))
    (cons (nth 2 (sort times #'<)) result)))

(let ((file (car (last command-line-args-left))))
  (setq command-line-args-left nil)
  (with-temp-buffer
    (insert-file-contents file)
    (modify-syntax-entry ?_ "_")
    (goto-char (point-min))
    (forward-line 19999)
    (forward-char 4)
    (dolist (case `(("looking-back ->, no limit" 3 ,(lambda () (looking-back "->" nil)))
                    ("looking-back space-<, no limit" 3 ,(lambda () (looking-back (rx (or (seq space "<") (seq space ">"))) nil)))
                    ("looking-back ->, limit bol" 200 ,(lambda () (looking-back "->" (line-beginning-position))))
                    ("re-search-backward x\\= , no limit" 3 ,(lambda () (save-excursion (re-search-backward "QQQ\\=" nil t))))
                    ("re-search-forward word, 1 call from bol" 2000 ,(lambda () (save-excursion (beginning-of-line) (re-search-forward "\\(?:\\sw\\|\\s_\\)+" nil t))))
                    ("thing-at-point-looking-at word, no distance" 1 ,(lambda () (thing-at-point-looking-at "\\(?:\\sw\\|\\s_\\)+")))
                    ("thing-at-point-looking-at word, distance 100" 200 ,(lambda () (thing-at-point-looking-at "\\(?:\\sw\\|\\s_\\)+" 100)))))
      (let ((r (regex-micro--time (nth 1 case) (nth 2 case))))
        (princ (format "%-45s %10.3f ms  -> %S\n" (car case) (car r) (cdr r)))))))
