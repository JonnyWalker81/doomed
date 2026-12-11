;;; romacs-remote-ui.el --- Remote host dashboard, discovery, and commands -*- lexical-binding: t -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Interactive dashboard (`M-x romacs-remote') showing live multiplexed
;; connections, Tailscale peers, and `~/.ssh/config' hosts, plus fast
;; remote find-file, grep, ping, deploy, and disconnect commands.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-key-hint)
(require 'romacs-remote)

(declare-function romacs--remote-connections "remote.rs" ())
(declare-function romacs--remote-disconnect "remote.rs" (key))
(declare-function romacs--remote-disconnect-all "remote.rs" ())
(declare-function romacs--remote-ping "remote.rs" (filename))
(declare-function romacs--remote-tailscale-peers "remote.rs" ())
(declare-function romacs--remote-ssh-hosts "remote.rs" ())
(declare-function romacs--remote-deploy "remote.rs" (filename &optional local-bin))
(declare-function romacs--remote-grep "remote.rs" (dir pattern &optional case-insensitive max-matches))
(declare-function romacs-remote-open-term "romacs-remote-term" (&optional shell directory arg))

(defface romacs-remote-heading '((t :inherit font-lock-keyword-face :weight bold))
  "Section headings in the `romacs-remote' dashboard.")

(defface romacs-remote-host '((t :inherit font-lock-function-name-face :weight bold))
  "Host names in the `romacs-remote' dashboard.")

(defface romacs-remote-online '((t :inherit success))
  "Online or active connection indicator.")

(defface romacs-remote-offline '((t :inherit shadow))
  "Offline peer indicator.")

(defface romacs-remote-dim '((t :inherit shadow))
  "Secondary metadata and hints in the `romacs-remote' dashboard.")

(defvar romacs-remote-mode-map
  (let ((map (make-sparse-keymap)))
    (define-key map (kbd "RET") #'romacs-remote-ui-open)
    (define-key map (kbd "d") #'romacs-remote-ui-open)
    (define-key map (kbd "t") #'romacs-remote-ui-term)
    (define-key map (kbd "p") #'romacs-remote-ui-ping)
    (define-key map (kbd "D") #'romacs-remote-ui-deploy)
    (define-key map (kbd "x") #'romacs-remote-ui-disconnect)
    (define-key map (kbd "X") #'romacs-remote-disconnect-all)
    (define-key map (kbd "g") #'romacs-remote-refresh)
    (define-key map (kbd "n") #'next-line)
    (define-key map (kbd "p") #'previous-line)
    (define-key map (kbd "P") #'romacs-remote-ui-ping)
    map)
  "Keymap for `romacs-remote-mode'.")

(define-derived-mode romacs-remote-mode special-mode "Romacs-Remote"
  "Major mode for inspecting and launching `romacs-remote' sessions."
  (setq truncate-lines t))

(defun romacs-remote--ui-row-target ()
  "Return the remote path plist on the current dashboard line, or signal."
  (or (get-text-property (line-beginning-position) 'romacs-remote-target)
      (user-error "No remote host on this line")))

(defun romacs-remote--format-rtt (rtt-us)
  "Format microsecond RTT-US as a readable millisecond string."
  (cond ((<= rtt-us 0) "-")
        ((< rtt-us 1000) (format "%.2f ms" (/ (float rtt-us) 1000.0)))
        (t (format "%.1f ms" (/ (float rtt-us) 1000.0)))))

(defun romacs-remote--format-cache (hits misses)
  "Format cache HITS and MISSES as a hit-rate percentage."
  (let ((total (+ hits misses)))
    (if (zerop total) "-" (format "%d%% (%d/%d)" (/ (* 100 hits) total) hits total))))

(defun romacs-remote--insert-row (text target)
  "Insert dashboard line TEXT tagged with TARGET plist."
  (let ((beg (point)))
    (insert text "\n")
    (put-text-property beg (point) 'romacs-remote-target target)))

(defun romacs-remote--render-connections ()
  "Insert the active connections section into the current buffer."
  (insert (propertize "Active Connections\n" 'face 'romacs-remote-heading))
  (let ((conns (romacs--remote-connections)))
    (if (null conns)
        (insert (propertize "  (none)\n" 'face 'romacs-remote-dim))
      (dolist (c conns)
        (let* ((key (plist-get c :key))
               (path (format "/%s:%s" key (plist-get c :home)))
               (alive (plist-get c :alive))
               (badge (propertize (if alive "●" "○") 'face (if alive 'romacs-remote-online 'romacs-remote-offline)))
               (line (format "  %s %-26s %-16s %-16s rtt %-9s rpcs %-5d cache %s"
                             badge
                             (propertize key 'face 'romacs-remote-host)
                             (plist-get c :transport)
                             (plist-get c :backend)
                             (romacs-remote--format-rtt (plist-get c :rtt-us))
                             (plist-get c :rpcs)
                             (romacs-remote--format-cache (plist-get c :cache-hits) (plist-get c :cache-misses)))))
          (romacs-remote--insert-row line (list :path path :key key)))))))

(defun romacs-remote--render-tailscale ()
  "Insert discovered Tailscale peers into the current buffer."
  (insert "\n" (propertize "Tailscale Peers\n" 'face 'romacs-remote-heading))
  (let ((peers (romacs--remote-tailscale-peers)))
    (if (null peers)
        (insert (propertize "  (tailscale unavailable or no peers)\n" 'face 'romacs-remote-dim))
      (dolist (p peers)
        (let* ((name (plist-get p :name))
               (online (plist-get p :online))
               (badge (propertize (if online "●" "○") 'face (if online 'romacs-remote-online 'romacs-remote-offline)))
               (path (format "/tailscale:%s:~/" name))
               (line (format "  %s %-22s %-16s %-8s %s"
                             badge
                             (propertize name 'face 'romacs-remote-host)
                             (plist-get p :ip)
                             (plist-get p :os)
                             (propertize (if (string-empty-p (plist-get p :relay)) "direct"
                                           (format "relay:%s" (plist-get p :relay)))
                                         'face 'romacs-remote-dim))))
          (romacs-remote--insert-row line (list :path path :key (format "tailscale:%s" name))))))))

(defun romacs-remote--render-ssh-hosts ()
  "Insert discovered `~/.ssh/config' host aliases into the current buffer."
  (insert "\n" (propertize "SSH Config Hosts\n" 'face 'romacs-remote-heading))
  (let ((hosts (romacs--remote-ssh-hosts)))
    (if (null hosts)
        (insert (propertize "  (none)\n" 'face 'romacs-remote-dim))
      (dolist (h hosts)
        (let ((path (format "/ssh:%s:~/" h)))
          (romacs-remote--insert-row
           (format "  · %s" (propertize h 'face 'romacs-remote-host))
           (list :path path :key (format "ssh:%s" h))))))))

(defun romacs-remote-refresh ()
  "Refresh the `*romacs-remote*' dashboard buffer."
  (interactive nil romacs-remote-mode)
  (let ((inhibit-read-only t)
        (line (line-number-at-pos)))
    (erase-buffer)
    (insert (romacs-key-hints
             '((romacs-remote-ui-open . "open")
               (romacs-remote-ui-term . "term")
               (romacs-remote-ui-ping . "ping")
               (romacs-remote-ui-deploy . "deploy")
               (romacs-remote-ui-disconnect . "disconnect")
               (romacs-remote-refresh . "refresh"))
             'romacs-remote-dim nil "  ")
            "\n\n")
    (romacs-remote--render-connections)
    (romacs-remote--render-tailscale)
    (romacs-remote--render-ssh-hosts)
    (goto-char (point-min))
    (forward-line (max 0 (1- line)))))

(defun romacs-remote-ui-open ()
  "Open the remote directory on the current dashboard line."
  (interactive nil romacs-remote-mode)
  (find-file (plist-get (romacs-remote--ui-row-target) :path)))

(defun romacs-remote-ui-term ()
  "Open a native GPU `romacs-term' on the remote host on the current line."
  (interactive nil romacs-remote-mode)
  (romacs-remote-open-term nil (plist-get (romacs-remote--ui-row-target) :path)))

(defun romacs-remote-ui-ping ()
  "Measure live RPC round-trip latency to the host on the current line."
  (interactive nil romacs-remote-mode)
  (let* ((path (plist-get (romacs-remote--ui-row-target) :path))
         (us (romacs--remote-ping path)))
    (romacs-remote-refresh)
    (message "Ping %s: %s" path (romacs-remote--format-rtt us))))

(defun romacs-remote-ui-deploy ()
  "Deploy the native `romacs-remote' binary to the host on the current line."
  (interactive nil romacs-remote-mode)
  (let* ((path (plist-get (romacs-remote--ui-row-target) :path))
         (res (romacs--remote-deploy path)))
    (romacs-remote-refresh)
    (message "Deployed native agent: %s" res)))

(defun romacs-remote-ui-disconnect ()
  "Disconnect the remote connection on the current dashboard line."
  (interactive nil romacs-remote-mode)
  (let ((key (plist-get (romacs-remote--ui-row-target) :key)))
    (romacs--remote-disconnect key)
    (romacs-remote-refresh)
    (message "Disconnected %s" key)))

;;;###autoload
(defun romacs-remote ()
  "Open the `*romacs-remote*' session dashboard."
  (interactive)
  (let ((buf (get-buffer-create "*romacs-remote*")))
    (with-current-buffer buf
      (romacs-remote-mode)
      (romacs-remote-refresh))
    (pop-to-buffer buf)))

;;;###autoload
(defun romacs-remote-find-file ()
  "Pick a Tailscale peer or SSH host and open `find-file' there."
  (interactive)
  (let* ((ts (mapcar (lambda (p) (format "/tailscale:%s:~/" (plist-get p :name)))
                     (romacs--remote-tailscale-peers)))
         (ssh (mapcar (lambda (h) (format "/ssh:%s:~/" h)) (romacs--remote-ssh-hosts)))
         (cands (delete-dups (append ts ssh)))
         (choice (completing-read "Remote host: " cands nil nil)))
    (let ((default-directory choice))
      (call-interactively #'find-file))))

;;;###autoload
(defun romacs-remote-grep (pattern &optional directory)
  "Search for PATTERN inside remote DIRECTORY on the remote host."
  (interactive (list (read-string "Remote grep: ") default-directory))
  (let* ((dir (expand-file-name (or directory default-directory)))
         (matches (romacs--remote-grep dir pattern t 2000))
         (buf (get-buffer-create "*romacs-remote-grep*")))
    (with-current-buffer buf
      (let ((inhibit-read-only t))
        (erase-buffer)
        (setq default-directory (file-name-as-directory dir))
        (insert (format "-*- mode: grep; default-directory: %S -*-\n\n" default-directory))
        (dolist (m matches)
          (insert (format "%s:%d:%d:%s\n" (nth 0 m) (nth 1 m) (nth 2 m) (nth 3 m))))
        (grep-mode)))
    (pop-to-buffer buf)))

;;;###autoload
(defun romacs-remote-disconnect-all ()
  "Close all active `romacs-remote' connections."
  (interactive)
  (let ((n (romacs--remote-disconnect-all)))
    (when (derived-mode-p 'romacs-remote-mode) (romacs-remote-refresh))
    (message "Closed %d remote connection%s" n (if (= n 1) "" "s"))))

;;;###autoload
(defun romacs-remote-deploy (&optional directory)
  "Deploy the native `romacs-remote' binary to the remote host of DIRECTORY."
  (interactive)
  (let ((res (romacs--remote-deploy (expand-file-name (or directory default-directory)))))
    (message "Deployed native agent: %s" res)))

(provide 'romacs-remote-ui)
;;; romacs-remote-ui.el ends here
