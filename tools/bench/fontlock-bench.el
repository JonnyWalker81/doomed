;;; fontlock-bench.el --- font-lock throughput in the Doom session, batch  -*- lexical-binding: t -*-

;; Loaded by tools/bench/fontlock.py as the harness's planted file, after
;; Doom and the user's config have started (tools/doom-batch/harness.el).
;; Opens FLB_FILE (rustic-mode, the user's hooks), turns Font Lock on the way
;; an interactive session has it (jit-lock), and times:
;;   ensure  font-lock-ensure over the whole buffer, from no fontification
;;   window  jit-lock-fontify-now over one 40-line window whose fontification
;;           was reset, syntax state kept (a page of scrolling after a
;;           `font-lock-flush')
;;   windowsp the same with the syntax state flushed from the window's start
;;           (a page never shown before: syntax-propertize runs there too)
;;   dd      delete one line inside a fontified window, then refontify the
;;           window (what redisplay does after `dd')
;; Writes TSV rows to FLB_OUT and the `face' runs to FLB_OUT.faces-*.

(defvar flb-reps (string-to-number (or (getenv "FLB_REPS") "5")))
(defvar flb-lines '(1000 10000 20000 30000 39000))
(defvar flb-height 40)

(defun flb--emit (&rest fields)
  (let ((coding-system-for-write 'utf-8-unix))
    (write-region (concat (mapconcat (lambda (f) (if (stringp f) f (format "%S" f))) fields "\t") "\n")
                  nil (getenv "FLB_OUT") 'append 'silent)))

(defvar flb--cpu-ms 0.0 "CPU milliseconds of the last `flb--ms'.")

(defmacro flb--ms (&rest body)
  "Wall milliseconds BODY took; its process CPU milliseconds go to `flb--cpu-ms'."
  `(let ((t0 (float-time)) (c0 (float-time (get-internal-run-time))))
     ,@body
     (setq flb--cpu-ms (* 1000.0 (- (float-time (get-internal-run-time)) c0)))
     (* 1000.0 (- (float-time) t0))))

(defun flb--line-pos (line)
  (save-excursion (goto-char (point-min)) (forward-line (1- line)) (point)))

(defun flb--dump-faces (file beg end)
  "Write the `face' runs between BEG and END to FILE, one per line."
  (let ((pos beg) (out nil))
    (while (< pos end)
      (let ((next (next-single-property-change pos 'face nil end))
            (face (get-text-property pos 'face)))
        (when face (push (format "%d %d %S\n" pos next face) out))
        (setq pos next)))
    (let ((coding-system-for-write 'utf-8-unix))
      (with-temp-file file (apply #'insert (nreverse out))))))

(defun flb--reset (beg end &optional keep-syntax)
  "Forget fontification between BEG and END, and the syntax state from BEG on
unless KEEP-SYNTAX."
  (with-silent-modifications
    (remove-list-of-text-properties beg end '(face fontified font-lock-multiline)))
  (unless keep-syntax (syntax-ppss-flush-cache beg)))

(defun flb--kind (fn)
  (let ((f (and (fboundp fn) (indirect-function fn))))
    (cond ((null f) "void")
          ((and (fboundp 'native-comp-function-p) (native-comp-function-p f)) "native")
          ((and (fboundp 'subr-native-elisp-p) (subr-native-elisp-p f)) "native")
          ((subrp f) "subr")
          ((byte-code-function-p f) "bytecode")
          ((and (fboundp 'interpreted-function-p) (interpreted-function-p f)) "interpreted")
          (t (format "%s" (type-of f))))))

(let* ((file (getenv "FLB_FILE"))
       (prefix (getenv "FLB_OUT"))
       buf open-ms)
  (setq open-ms (flb--ms (setq buf (find-file-noselect file))))
  (with-current-buffer buf
    ;; Batch refuses `font-lock-mode' (font-core.el: noninteractive); an
    ;; interactive session has it on, through jit-lock.
    (let ((noninteractive nil)) (font-lock-mode 1))
    (flb--emit "info" "editor" (if (featurep 'romacs) "neomacs" "gnu") emacs-version)
    (flb--emit "info" "mode" major-mode font-lock-mode (bound-and-true-p jit-lock-mode)
               font-lock-ensure-function (buffer-size) (count-lines (point-min) (point-max)))
    (flb--emit "info" "open-ms (find-file + user hook)" (format "%.1f" open-ms))
    (flb--emit "info" "kinds"
               (mapconcat (lambda (fn) (format "%s=%s" fn (flb--kind fn)))
                          '(jit-lock-fontify-now font-lock-fontify-keywords-region syntax-ppss
                            syntax-propertize rust-syntax-propertize rust-re-search-forward
                            rust-mode-syntactic-face-function re-search-forward)
                          " "))
    (flb--emit "info" "gc-cons-threshold" gc-cons-threshold)
    ;; FLB_PROFILE=ensure|window: profile that step once (bench-profile.el), write
    ;; FLB_OUT.profile, and stop.  Profiled runs are not timed runs.
    (let ((what (getenv "FLB_PROFILE")))
      ;; FLB_PROFILE=sample-ensure|sample-window: say "ready" and loop, for a native sampler.
      (when (equal what "sample-first")
        ;; The first ensure after the open, as rep 0 of (a) does it.
        (flb--emit "ready")
        (sleep-for 2)
        (flb--reset (point-min) (point-max))
        (font-lock-ensure)
        (flb--emit "done")
        (kill-emacs 0))
      (when (member what '("sample-ensure" "sample-window"))
        (font-lock-ensure)
        (flb--emit "ready")
        (let ((beg (flb--line-pos 20000)) (end (flb--line-pos 20040)) (t0 (float-time)))
          (while (< (- (float-time) t0) (string-to-number (or (getenv "FLB_SAMPLE_S") "20")))
            (if (equal what "sample-ensure")
                (progn (flb--reset (point-min) (point-max)) (font-lock-ensure))
              (flb--reset beg end t)
              (jit-lock-fontify-now beg end))))
        (flb--emit "done")
        (kill-emacs 0))
      (when (member what '("ensure" "window" "windowsp"))
        (load (expand-file-name "bench-profile.el" (file-name-directory load-file-name)) nil t)
        (font-lock-ensure)
        (let ((beg (flb--line-pos 20000)) (end (flb--line-pos 20040)))
          (when (equal what "ensure") (flb--reset (point-min) (point-max)))
          (bench-profile-start)
          (if (equal what "ensure")
              (font-lock-ensure)
            (dotimes (_ 20)
              (flb--reset beg end (equal what "window"))
              (jit-lock-fontify-now beg end)))
          (bench-profile-stop (concat prefix ".profile") 80))
        (flb--emit "done")
        (kill-emacs 0)))
    ;; (a) whole buffer
    (dotimes (rep flb-reps)
      (flb--reset (point-min) (point-max))
      (garbage-collect)
      (let ((gcs gcs-done))
        (flb--emit "ensure" rep (format "%.1f" (flb--ms (font-lock-ensure))) (- gcs-done gcs)
                   (format "%.1f" flb--cpu-ms))))
    (flb--dump-faces (concat prefix ".faces-ensure") (point-min) (point-max))
    ;; (b) one window at several positions.  windowsp goes bottom up so that
    ;; each flush leaves the syntax state above the next window intact, and
    ;; re-propertizes the buffer (untimed) between reps.
    (dolist (kind '("window" "windowsp"))
      (dotimes (rep flb-reps)
        (dolist (line (if (equal kind "window") flb-lines (reverse flb-lines)))
          (let ((beg (flb--line-pos line)) (end (flb--line-pos (+ line flb-height))))
            (flb--reset beg end (equal kind "window"))
            (garbage-collect)
            (flb--emit kind rep line (format "%.2f" (flb--ms (jit-lock-fontify-now beg end)))
                       (format "%.2f" flb--cpu-ms))))
        (syntax-propertize (point-max))))
    (dolist (line flb-lines)
      (flb--dump-faces (format "%s.faces-window-%d" prefix line)
                       (flb--line-pos line) (flb--line-pos (+ line flb-height))))
    ;; (c) dd in a fontified window
    (let* ((line 20020) (win 20000))
      (dotimes (rep flb-reps)
        (let* ((wbeg (flb--line-pos win)) (wend (flb--line-pos (+ win flb-height)))
               (lbeg (flb--line-pos line)) (lend (flb--line-pos (1+ line)))
               (text (buffer-substring lbeg lend)))
          (jit-lock-fontify-now wbeg wend)
          (garbage-collect)
          (let ((ms (flb--ms (delete-region lbeg lend)
                             (jit-lock-fontify-now wbeg (flb--line-pos (+ win flb-height))))))
            (flb--emit "dd" rep (format "%.2f" ms) (format "%.2f" flb--cpu-ms)))
          (when (= rep (1- flb-reps))
            (flb--dump-faces (concat prefix ".faces-dd") wbeg (flb--line-pos (+ win flb-height))))
          (save-excursion (goto-char lbeg) (insert text))
          (jit-lock-fontify-now wbeg (flb--line-pos (+ win flb-height))))))
    (set-buffer-modified-p nil)
    (flb--emit "done")))
