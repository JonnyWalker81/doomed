;;; keys-dump.el --- every key binding of a Doom session, as text -*- lexical-binding: t; -*-

;; tools/tty-check/dev_check.py loads this in GNU Emacs and in neomacs and
;; compares the two files: the user's leader map, evil's state maps, and
;; what the keys reach in the shown buffer (the dashboard, a file).  A
;; command is its symbol; an anonymous function is `fn', since the two
;; editors print one differently.

(defun devcheck-keys--command (binding)
  (when (eq (car-safe binding) 'menu-item)
    (setq binding (nth 2 binding)))
  (cond ((null binding) nil)
        ((keymapp binding) binding)
        ((symbolp binding) binding)
        ((or (stringp binding) (vectorp binding)) 'kmacro)
        (t 'fn)))

(defun devcheck-keys--event-p (event)
  "Non-nil for a keyboard EVENT: no mouse, menu or window-decoration event."
  (not (or (consp event)
           (and (symbolp event)
                (string-match-p "mouse\\|menu-bar\\|tool-bar\\|tab-bar\\|tab-line\\|mode-line\\|header-line\\|wheel\\|touch\\|drag\\|pinch\\|vertical-line\\|-divider\\|fringe\\|margin\\|scroll-bar\\|switch-frame\\|focus\\|xterm-paste\\|bracketed-paste\\|sigusr\\|dbus\\|file-notify\\|select-window\\|make-frame\\|delete-frame\\|iconify\\|language-change\\|help-echo\\|drag-n-drop\\|text-conversion\\|preedit\\|ns-\\|mac-\\|remap\\|ignore"
                                (symbol-name event))))))

(defun devcheck-keys--walk (map prefix seen depth)
  "Record MAP's bindings under PREFIX into SEEN; the first binding of a key wins."
  (map-keymap
   (lambda (event binding)
     (when (devcheck-keys--event-p event)
       (let* ((keys (vconcat prefix (vector event)))
              (name (key-description keys))
              (command (devcheck-keys--command binding)))
         (cond ((null command))
               ((keymapp command)
                (when (< depth 4)
                  (devcheck-keys--walk command keys seen (1+ depth))))
               ((not (gethash name seen))
                (puthash name command seen))))))
   map))

(defun devcheck-keys--lines (label maps)
  (let ((seen (make-hash-table :test 'equal)) lines)
    (dolist (map maps)
      (when (keymapp map)
        (devcheck-keys--walk map [] seen 0)))
    (maphash (lambda (keys command) (push (format "%s\t%s\t%s" label keys command) lines)) seen)
    lines))

(defun devcheck-keys-dump (file label)
  "Append to FILE the bindings active in the current buffer, under LABEL,
and, once, the named maps."
  (let ((lines (devcheck-keys--lines (format "active@%s" label) (current-active-maps t))))
    (push (format "state@%s\t%s\t%s" label major-mode (bound-and-true-p evil-state)) lines)
    (unless (file-exists-p file)
      (dolist (name '(global-map doom-leader-map evil-normal-state-map evil-visual-state-map evil-insert-state-map
                      evil-motion-state-map evil-operator-state-map evil-window-map evil-ex-completion-map))
        (when (and (boundp name) (keymapp (symbol-value name)))
          (setq lines (nconc (devcheck-keys--lines name (list (symbol-value name))) lines)))))
    (let ((coding-system-for-write 'utf-8))
      (write-region (concat (mapconcat #'identity (sort lines #'string<) "\n") "\n") nil file t 'silent))
    (length lines)))
