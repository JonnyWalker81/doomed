;;; romacs-agent-composer.el --- Floating glass composer for agent chats -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Agent-chat floating glass composer built on `romacs-input' (`romacs-input-session').
;; The chat buffer stays a pure read-only transcript until the user types,
;; yanks, recalls history, edits a queued message, or opens the composer.
;;
;; All child-frame placement, glass surface/contrast faces, word-wrapped
;; sizing, placeholder overlay, collapsed 1-line pill, focus return, and
;; window-tracking lifecycle live in `romacs-input'.  This file owns only
;; agent-domain policy: slash-command recognition/FX pills, permission-mode
;; badges and rims, attachment tray height, and composer commands.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-input)
(require 'romacs-icons)
(require 'romacs-agent-glyphs)
(require 'romacs-agent-log-attach)

(defvar romacs-agent-log--floating)
(defvar romacs-agent-log--session)
(defvar romacs-agent-log--sending)
(defvar romacs-agent-log--end)
(defvar romacs-agent-log--input)
(defvar romacs-agent-log--composer)
(defvar romacs-attach-items)
(declare-function romacs-attach-tray-string "romacs-attach" ())
(declare-function romacs-agent-id "romacs-agent-core" (session))
(declare-function romacs-agent-state "romacs-agent-core" (session))
(declare-function romacs-agent-harness "romacs-agent-core" (session))
(declare-function romacs-agent-options "romacs-agent-core" (session))
(declare-function romacs-agent-context-used "romacs-agent-core" (session))
(declare-function romacs-agent-context-window "romacs-agent-core" (session))
(declare-function romacs-agent-compacting "romacs-agent-core" (session))
(declare-function romacs-agent-mode-kind-of "romacs-agent-drivers" (harness mode &optional plan))
(declare-function romacs-agent--background-waiting-p "romacs-agent-drivers" (session))
(declare-function romacs-agent-log--running-p "romacs-agent-log-draft" (&optional session))
(declare-function romacs-agent-log--submit "romacs-agent-log-draft" (kind))
(declare-function romacs-agent-log--separator "romacs-agent-log-render" (&optional force))
(declare-function romacs-agent-log-interrupt "romacs-agent-log" ())
(declare-function romacs-agent-log-interrupt-and-send "romacs-agent-log" ())
(declare-function romacs-agent-log-history-previous "romacs-agent-log-draft" ())
(declare-function romacs-agent-log-history-next "romacs-agent-log-draft" ())
(declare-function romacs-agent-log--draft-emptied "romacs-agent-log-draft" (beg end length))
(declare-function romacs-agent-log--composer-plain "romacs-agent-log-draft" (beg end length))
(declare-function romacs-agent-chat-attach "romacs-agent-menu" (&optional files))
(declare-function romacs-agent-menu-map-popup "romacs-agent-menu" ())
(declare-function romacs-agent-chat-switch "romacs-agent-menu" (provider model effort))
(declare-function romacs-agent-ui-chip-of "romacs-agent-ui" (chat))

(defcustom romacs-agent-composer-floating t
  "Whether agent chats use a floating glass composer on graphic displays.
When non-nil, the chat buffer stays a pure read-only transcript and typing
opens a floating glass child frame anchored at the chat window's bottom."
  :type 'boolean
  :group 'romacs-agent)

(defcustom romacs-agent-composer-min-lines 1
  "Fewest text lines the floating composer shows."
  :type 'natnum
  :group 'romacs-agent)

(defcustom romacs-agent-composer-max-lines 10
  "Most text lines the floating composer grows to before scrolling."
  :type 'natnum
  :group 'romacs-agent)

;;; Faces

(defface romacs-agent-composer-glass '((t :inherit romacs-input-surface))
  "Elevated glass surface of the floating agent composer."
  :group 'romacs-agent)

(defface romacs-agent-composer-header '((t :inherit romacs-input-header))
  "Header strip inside the floating agent composer."
  :group 'romacs-agent)

(defface romacs-agent-composer-hint '((t :inherit romacs-input-hint))
  "Key hints in the floating composer's header and draft pill."
  :group 'romacs-agent)

(defface romacs-agent-composer-draft-pill '((t :inherit romacs-input-pill))
  "Saved-draft indicator in the floating pill when the composer is hidden."
  :group 'romacs-agent)

(defface romacs-agent-composer-mark '((t :inherit (romacs-pane-header-mark bold)))
  "Romacs R mark in the floating composer header."
  :group 'romacs-agent)

(defface romacs-agent-composer-pill-mark '((t :inherit (romacs-pane-header-mark bold)))
  "Romacs R mark in the floating action/draft pill."
  :group 'romacs-agent)

(defface romacs-agent-composer-slash-compact '((t :inherit (romacs-agent-mode-plan bold)))
  "Highlight face for the /compact slash command."
  :group 'romacs-agent)

(defface romacs-agent-composer-slash-clear '((t :inherit (romacs-working-waiting bold)))
  "Highlight face for the /clear slash command."
  :group 'romacs-agent)

(defface romacs-agent-composer-mode-plan '((t :inherit romacs-input-badge))
  "Contrast-floored non-error accent face for `plan' mode in the composer."
  :group 'romacs-agent)

;;; Slash command UI registry

(defvar romacs-agent-composer-slash-commands nil
  "UI metadata for slash commands recognized by the floating composer.
Alist of NAME (string without leading `/') to a plist:
  :verb            action word shown in the RET key hint
  :summary         short description shown in the composer header
  :face            face for the /NAME token and header badge
  :rim             face for the floating card rim and outer glow
  :queueable       non-nil when the C-c C-q queue hint applies
  :status          label while the command runs in-flight
  :deferred-status label when queued to run after the current turn
  :done            label on completion settle
  :fail            label on failure settle")

(defun romacs-agent-composer-define-slash (name &rest spec)
  "Register UI recognition SPEC for slash command /NAME."
  (setf (alist-get name romacs-agent-composer-slash-commands nil nil #'equal) spec))

(romacs-agent-composer-define-slash
 "compact"
 :verb "compact"
 :summary "compress context"
 :face 'romacs-agent-composer-slash-compact
 :rim 'romacs-agent-mode-plan
 :queueable t
 :status "compacting context"
 :done "context compacted"
 :fail "compaction failed")

(romacs-agent-composer-define-slash
 "clear"
 :verb "clear"
 :summary "new conversation"
 :face 'romacs-agent-composer-slash-clear
 :rim 'romacs-working-waiting
 :queueable nil
 :status "clearing conversation"
 :deferred-status "clears after this turn"
 :done "fresh conversation"
 :fail "clear failed")

(defun romacs-agent-composer-slash-spec (name)
  "UI plist registered for slash command NAME, or nil."
  (and (stringp name)
       (alist-get name romacs-agent-composer-slash-commands nil nil #'equal)))

(defun romacs-agent-composer-slash-match (text-or-buffer)
  "Match a registered slash command at the start of TEXT-OR-BUFFER.
Returns (NAME BEG END . SPEC) where BEG..END bounds the `/NAME' token
\(buffer positions for a buffer, 0-based indices for a string), or nil."
  (cond
   ((bufferp text-or-buffer)
    (when (buffer-live-p text-or-buffer)
      (with-current-buffer text-or-buffer
        (save-excursion
          (save-restriction
            (widen)
            (goto-char (point-min))
            (skip-chars-forward " \t\n\r")
            (when (eq (char-after) ?/)
              (let ((beg (point)))
                (forward-char 1)
                (let ((name-beg (point)))
                  (skip-chars-forward "[:alnum:]-")
                  (let ((end (point)))
                    (when (and (> end name-beg)
                               (or (eobp) (memq (char-after) '(?\s ?\t ?\n ?\r))))
                      (let* ((name (buffer-substring-no-properties name-beg end))
                             (spec (romacs-agent-composer-slash-spec name)))
                        (when spec (cons name (cons beg (cons end spec)))))))))))))))
   ((stringp text-or-buffer)
    (when (string-match "\\`[ \t\n\r]*\\(/\\([[:alnum:]-]+\\)\\)\\(?:[ \t\n\r]\\|\\'\\)" text-or-buffer)
      (let* ((name (match-string 2 text-or-buffer))
             (spec (romacs-agent-composer-slash-spec name)))
        (when spec
          (cons name (cons (match-beginning 1) (cons (match-end 1) spec)))))))))

;;; Pure formatting and domain helpers

(defun romacs-agent-composer--mode-kind (session)
  "Non-default permission-mode symbol for SESSION, or nil."
  (when-let* ((session)
              (mode (plist-get (romacs-agent-options session) :mode))
              (kind (romacs-agent-mode-kind-of (romacs-agent-harness session) mode))
              ((not (eq kind 'ask))))
    kind))

(defun romacs-agent-composer--mode-face (kind)
  "Face for non-default permission-mode KIND."
  (pcase kind
    ('bypass 'romacs-agent-mode-bypass)
    ('auto 'romacs-agent-mode-auto)
    ('edits 'romacs-agent-mode-edits)
    ('plan 'romacs-agent-composer-mode-plan)
    (_ 'romacs-agent-mode-unknown)))

(defun romacs-agent-composer--mode-badge (session)
  "Short permission-mode pill for SESSION when non-default, or nil."
  (when-let* ((kind (romacs-agent-composer--mode-kind session)))
    (propertize (symbol-name kind) 'face (romacs-agent-composer--mode-face kind))))

(defun romacs-agent-composer--slash-badge (slash)
  "Formatted header badge for matched SLASH command, or nil."
  (when slash
    (let* ((name (car slash))
           (spec (cdddr slash))
           (face (or (plist-get spec :face) 'romacs-input-header))
           (summary (plist-get spec :summary)))
      (concat (propertize (concat "/" name) 'face face)
              (when summary
                (propertize (concat " · " summary) 'face 'romacs-agent-composer-hint))))))

(defun romacs-agent-composer--rim-face (session _running editing &optional slash)
  "Glass rim & glow face reflecting SESSION, EDITING, and SLASH.
Normal and `plan' chats share the theme's focus accent (`romacs-layer-glow')
so the card and its collapsed pill keep one consistent rim color."
  (cond (editing 'romacs-agent-glyph-mutate)
        ((and slash (plist-get (cdddr slash) :rim)))
        ((when-let* ((kind (romacs-agent-composer--mode-kind session))
                     ((not (eq kind 'plan))))
           (romacs-agent-composer--mode-face kind)))
        (t 'romacs-layer-glow)))

(defun romacs-agent-composer--fx-status-text (fx)
  "Short in-flight status phrase for slash FX plist, or nil."
  (when (and fx (eq (plist-get fx :phase) 'active))
    (when-let* ((spec (romacs-agent-composer-slash-spec (plist-get fx :name))))
      (concat (or (and (plist-get fx :deferred) (plist-get spec :deferred-status))
                  (plist-get spec :status))
              "..."))))

(defun romacs-agent-composer--status-label (running editing sending &optional fx)
  "Left-hand status label for RUNNING, EDITING, SENDING, FX, or nil when idle."
  (cond (sending
         (propertize (concat (romacs-agent-glyph 'watching) " sending...")
                     'face 'romacs-agent-composer-hint))
        (editing
         (propertize (concat (romacs-agent-glyph 'queue-held) " editing queued")
                     'face 'romacs-agent-glyph-mutate))
        ((when-let* ((fx-text (romacs-agent-composer--fx-status-text fx))
                     (spec (romacs-agent-composer-slash-spec (plist-get fx :name))))
           (propertize fx-text 'face (or (plist-get spec :face) 'romacs-agent-composer-hint))))
        (running
         (propertize (concat (romacs-agent-glyph 'steer) " steer")
                     'face 'romacs-agent-glyph-agent))))

(defun romacs-agent-composer--hints (width editing &optional slash)
  "Key hint string fitting WIDTH columns for the composer header."
  (let* ((spec (and (not editing) slash (cdddr slash)))
         (verb (or (plist-get spec :verb) "send"))
         (queueable (if spec (plist-get spec :queueable) t))
         (short `((romacs-agent-composer-send . ,verb) (romacs-agent-composer-dismiss . "hide")))
         (full (cond
                (editing '((romacs-agent-composer-send . "save") (newline . "line")
                           (romacs-agent-composer-dismiss . "hide")))
                (queueable `((romacs-agent-composer-send . ,verb) (romacs-agent-composer-queue . "queue")
                             (romacs-agent-composer-dismiss . "hide")))
                (t short)))
         (text (romacs-input-format-hints full nil "  ")))
    (if (<= (string-width text) width)
        text
      (let ((compact (romacs-input-format-hints short nil "  ")))
        (if (<= (string-width compact) width) compact "")))))

(defun romacs-agent-composer--mark (face)
  "The Romacs R mark in FACE."
  (propertize (or (romacs-icon 'romacs) (romacs-agent-glyph 'romacs)) 'face face))

(defun romacs-agent-composer--chip (chip)
  "CHIP as the composer draws it: its leading glyph quiet in `shadow'."
  (let ((end (string-search " " chip)))
    (if (or (null end) (get-text-property 0 'face chip)) chip
      (let ((chip (copy-sequence chip)))
        (put-text-property 0 end 'face 'shadow chip)
        chip))))

(defun romacs-agent-composer--header (session width running editing sending &optional slash fx chip)
  "Build the 1-line Romacs HUD header for SESSION at WIDTH columns: the
mark, CHIP (what the chat runs on, `romacs-agent-ui-chip-of'), its state,
and the keys that fit."
  (let* ((mark (romacs-agent-composer--mark 'romacs-agent-composer-mark))
         (mark (if chip (concat mark "  " (romacs-agent-composer--chip chip)) mark))
         (slash-badge (and (not editing) (romacs-agent-composer--slash-badge slash)))
         (badge (romacs-agent-composer--mode-badge session))
         (status (unless slash-badge
                   (romacs-agent-composer--status-label running editing sending fx)))
         (meta (string-join (delq nil (list slash-badge status badge))
                            (propertize " · " 'face 'romacs-agent-composer-hint)))
         (left (if (string-empty-p meta) mark (concat mark "  " meta)))
         (room (max 0 (- width (string-width left) 5)))
         (right (romacs-agent-composer--hints room editing slash)))
    (romacs-input-format-header left right width)))

(defun romacs-agent-composer--attach-lines (buffer columns)
  "Visual text rows occupied by BUFFER's attachment chip tray at COLUMNS.
Thumbnail chips use a 2-em + 2px-margin image (~2.2 text rows per wrapped
row); non-image file chips occupy 1 text row per wrapped line."
  (if (not (buffer-live-p buffer))
      0
    (with-current-buffer buffer
      (let ((items (and (boundp 'romacs-attach-items) romacs-attach-items)))
        (if (not items)
            0
          (let* ((has-thumb (cl-some (lambda (it) (plist-get it :pixels)) items))
                 (tray (and (fboundp 'romacs-attach-tray-string) (romacs-attach-tray-string)))
                 (text (if (and (stringp tray) (string-suffix-p "\n" tray))
                           (substring tray 0 -1)
                         (or tray "")))
                 (thumb-extra (* 4 (cl-count-if (lambda (it) (plist-get it :pixels)) items)))
                 (cols (max 1 columns))
                 (w (+ (string-width text) thumb-extra))
                 (rows (max 1 (ceiling (max 1 (1+ w)) (float cols)))))
            (if has-thumb (1+ (* rows 2)) rows)))))))

(defun romacs-agent-composer--draft-pill (text-or-count &optional slash)
  "Return the saved-draft pill text for TEXT-OR-COUNT and optional SLASH."
  (let ((count (if (integerp text-or-count)
                   text-or-count
                 (length (string-trim (or text-or-count ""))))))
    (when (> count 0)
      (let* ((spec (and slash (cdddr slash)))
             (lead (if slash
                       (propertize (concat "/" (car slash))
                                   'face (or (plist-get spec :face) 'romacs-agent-composer-draft-pill))
                     (propertize (format "draft (%d chars)" count)
                                 'face 'romacs-agent-composer-draft-pill))))
        (concat " " (romacs-agent-composer--mark 'romacs-agent-composer-pill-mark) " " lead
                (romacs-input-format-hint
                 " · type or \\<romacs-agent-log-transcript-map>\\[romacs-agent-log-composer] to resume "))))))

(defun romacs-agent-composer--context-pct (session)
  "Integer context usage percentage for SESSION, or nil when unknown."
  (when-let* ((session)
              (used (romacs-agent-context-used session))
              (window (romacs-agent-context-window session))
              ((and (numberp used) (numberp window) (> window 0))))
    (min 100 (max 0 (round (* 100.0 (/ (float used) window)))))))

(defun romacs-agent-composer--fx-rim (fx)
  "Glass rim & glow face for slash action FX plist."
  (pcase (plist-get fx :phase)
    ('done 'romacs-agent-glyph-ok)
    ('failed 'romacs-agent-glyph-fail)
    (_ (or (plist-get (romacs-agent-composer-slash-spec (plist-get fx :name)) :rim)
           'romacs-layer-glow))))

(defun romacs-agent-composer--fx-pill (fx)
  "Format the 1-line floating glass action pill for slash FX."
  (when-let* ((fx)
              (spec (romacs-agent-composer-slash-spec (plist-get fx :name))))
    (let ((mark (romacs-agent-composer--mark 'romacs-agent-composer-pill-mark))
          (phase (plist-get fx :phase))
          (face (or (plist-get spec :face) 'romacs-agent-composer-draft-pill))
          (before (plist-get fx :before-pct))
          (after (plist-get fx :after-pct)))
      (pcase phase
        ('done
         (let ((delta (cond
                       ((and (integerp before) (integerp after) (< after before))
                        (propertize (format " · %d%% → %d%%" before after) 'face 'romacs-agent-glyph-ok))
                       ((integerp after)
                        (propertize (format " · %d%%" after) 'face 'romacs-agent-composer-hint))
                       (t ""))))
           (concat " " mark "  "
                   (propertize (romacs-agent-glyph 'ok) 'face 'romacs-agent-glyph-ok)
                   " "
                   (propertize (or (plist-get spec :done) "done") 'face 'romacs-agent-composer-draft-pill)
                   delta " ")))
        ('failed
         (concat " " mark "  "
                 (propertize (romacs-agent-glyph 'failed) 'face 'romacs-agent-glyph-fail)
                 " "
                 (propertize (or (plist-get spec :fail) "failed") 'face 'romacs-agent-composer-draft-pill)
                 " "))
        (_
         (let* ((status (romacs-agent-composer--fx-status-text fx))
                (pct (if (integerp before)
                         (propertize (format "  %d%%" before) 'face 'romacs-agent-composer-hint)
                       "")))
           (concat " " mark "  "
                   (propertize (romacs-agent-glyph 'working) 'face face)
                   "  "
                   (propertize (or status "") 'face 'romacs-agent-composer-draft-pill)
                   pct " ")))))))

;;; State and lifecycle (backed by `romacs-input-session')

(defvar-local romacs-agent-log-queue--editing nil
  "The queued message the composer holds to edit, or nil
\(romacs-agent-log-queue.el).")

(defvar-local romacs-agent-composer--chat nil
  "The agent chat buffer that owns this companion composer buffer.")

(defvar-local romacs-agent-composer--session nil
  "The `romacs-input-session' owned by this agent chat buffer.")
(put 'romacs-agent-composer--session 'permanent-local t)

(defvar-local romacs-agent-composer--slash-overlay nil
  "Overlay highlighting a recognized leading `/command' token in the composer.")

(defvar-local romacs-agent-composer--last-slash nil
  "Last matched slash command name in this composer buffer.")

(defvar-local romacs-agent-composer--fx nil
  "Active or settling slash-command state plist owned by a chat buffer.")
(put 'romacs-agent-composer--fx 'permanent-local t)

(defvar-local romacs-agent-composer--fx-settle-timer nil
  "One-shot timer clearing a settled slash-command pill for this chat.")
(put 'romacs-agent-composer--fx-settle-timer 'permanent-local t)

(defun romacs-agent-composer--session-of (chat)
  "Return CHAT's live `romacs-input-session', clearing stale entries."
  (when (buffer-live-p chat)
    (let ((s (buffer-local-value 'romacs-agent-composer--session chat)))
      (cond
       ((and (romacs-input-session-p s)
             (not (romacs-input-session-destroyed-p s))
             (buffer-live-p (romacs-input-session-buffer s)))
        s)
       (s
        (when (romacs-input-session-p s) (romacs-input-destroy s))
        (with-current-buffer chat (setq romacs-agent-composer--session nil))
        nil)))))

(defun romacs-agent-composer--open-p (buffer)
  "Non-nil when companion composer BUFFER's floating session is currently open."
  (when-let* ((s (romacs-input-buffer-session buffer)))
    (romacs-input-session-open-p s)))

(defun romacs-agent-composer--anchor-window ()
  "Anchor window for the current composer buffer when live, or nil."
  (when-let* ((s (romacs-input-buffer-session))
              (win (romacs-input-session-window s))
              ((window-live-p win)))
    win))

(defun romacs-agent-composer--window-for (chat &optional window)
  "The window showing CHAT that anchors its floater, or nil if none shows it."
  (if-let* ((s (romacs-agent-composer--session-of chat)))
      (romacs-input-window-for s window)
    (when (buffer-live-p chat)
      (let ((shows (lambda (w) (and (window-live-p w) (eq (window-buffer w) chat) w))))
        (or (funcall shows window)
            (funcall shows (selected-window))
            (get-buffer-window chat t))))))

(defun romacs-agent-composer-active-p ()
  "Whether floating glass composers are active in this display."
  (and romacs-agent-composer-floating (romacs-input-active-p)))

(defun romacs-agent-composer-visible-p (chat)
  "Whether CHAT's floating composer is currently visible."
  (when-let* ((s (romacs-agent-composer--session-of chat)))
    (romacs-input-visible-p s)))

(defun romacs-agent-composer--fx-cancel-settle (chat)
  "Cancel CHAT's pending slash-fx settle timer if any."
  (when (buffer-live-p chat)
    (with-current-buffer chat
      (when (timerp romacs-agent-composer--fx-settle-timer)
        (cancel-timer romacs-agent-composer--fx-settle-timer)
        (setq romacs-agent-composer--fx-settle-timer nil)))))

(defun romacs-agent-composer--chat-killed ()
  "Kill this chat's companion composer, input session, and slash-fx state."
  (romacs-agent-composer--fx-cancel-settle (current-buffer))
  (setq romacs-agent-composer--fx nil)
  (when-let* ((s (romacs-agent-composer--session-of (current-buffer))))
    (romacs-input-destroy s)
    (setq romacs-agent-composer--session nil))
  (when (buffer-live-p romacs-agent-log--composer)
    (kill-buffer romacs-agent-log--composer)))
(put 'romacs-agent-composer--chat-killed 'permanent-local-hook t)

(defun romacs-agent-composer--sync-slash-overlay (slash)
  "Highlight the recognized leading `/command' SLASH in the current composer."
  (if slash
      (let ((beg (nth 1 slash))
            (end (nth 2 slash))
            (face (or (plist-get (cdddr slash) :face) 'romacs-input-header)))
        (if (overlayp romacs-agent-composer--slash-overlay)
            (move-overlay romacs-agent-composer--slash-overlay beg end)
          (setq romacs-agent-composer--slash-overlay (make-overlay beg end nil t nil)))
        (overlay-put romacs-agent-composer--slash-overlay 'face face))
    (when (overlayp romacs-agent-composer--slash-overlay)
      (delete-overlay romacs-agent-composer--slash-overlay)
      (setq romacs-agent-composer--slash-overlay nil))))

(defun romacs-agent-composer--on-change (beg end length)
  "Keep composer draft plain, track slash recognition, and refresh header."
  (when (buffer-live-p romacs-agent-composer--chat)
    (let* ((comp (current-buffer))
           (chat romacs-agent-composer--chat)
           (slash (romacs-agent-composer-slash-match comp))
           (slash-name (car slash))
           (slash-changed (not (equal slash-name romacs-agent-composer--last-slash))))
      (setq romacs-agent-composer--last-slash slash-name)
      (romacs-agent-composer--sync-slash-overlay slash)
      (romacs-agent-log--composer-plain beg end length)
      (with-current-buffer chat
        (romacs-agent-log--draft-emptied beg end length))
      (when (and slash-changed (romacs-agent-composer--open-p comp))
        (romacs-agent-composer-refresh-header chat)))))

;;; Composer commands

(defun romacs-agent-composer--with-chat (fn &rest args)
  "Run FN with ARGS in the owning chat buffer."
  (let ((chat romacs-agent-composer--chat))
    (unless (buffer-live-p chat)
      (user-error "The chat buffer is gone"))
    (with-current-buffer chat (apply fn args))))

(defun romacs-agent-composer-send ()
  "Send or steer the composer's text in its owning chat."
  (interactive nil romacs-agent-composer-mode)
  (romacs-agent-composer--with-chat #'romacs-agent-log--submit 'send))

(defun romacs-agent-composer-queue ()
  "Queue the composer's text for after the current turn."
  (interactive nil romacs-agent-composer-mode)
  (romacs-agent-composer--with-chat #'romacs-agent-log--submit 'queue))

(defun romacs-agent-composer-interrupt ()
  "Interrupt the turn under way in the owning chat."
  (interactive nil romacs-agent-composer-mode)
  (romacs-agent-composer--with-chat #'romacs-agent-log-interrupt))

(defun romacs-agent-composer-interrupt-and-send ()
  "Interrupt the turn under way and send the composer's text."
  (interactive nil romacs-agent-composer-mode)
  (romacs-agent-composer--with-chat #'romacs-agent-log-interrupt-and-send))

(defun romacs-agent-composer-history-previous ()
  "Recall the previous prompt into the composer."
  (interactive nil romacs-agent-composer-mode)
  (romacs-agent-composer--with-chat #'romacs-agent-log-history-previous))

(defun romacs-agent-composer-history-next ()
  "Recall the next prompt into the composer."
  (interactive nil romacs-agent-composer-mode)
  (romacs-agent-composer--with-chat #'romacs-agent-log-history-next))

(defun romacs-agent-composer-attach (&optional ask)
  "Attach a file or image into the composer, forwarding prefix ASK."
  (interactive "P" romacs-agent-composer-mode)
  (romacs-agent-composer--with-chat #'romacs-agent-chat-attach ask))

(defun romacs-agent-composer-menu ()
  "Hide the composer (keeping its draft) and open the owning chat's menu."
  (interactive nil romacs-agent-composer-mode)
  (let ((chat romacs-agent-composer--chat))
    (unless (buffer-live-p chat)
      (user-error "The chat buffer is gone"))
    (romacs-agent-composer-hide chat t)
    (with-current-buffer chat (romacs-agent-menu-map-popup))))

(defun romacs-agent-composer-switch ()
  "Switch the chat's model or harness (`romacs-agent-chat-switch')."
  (interactive nil romacs-agent-composer-mode)
  (romacs-agent-composer--with-chat #'call-interactively #'romacs-agent-chat-switch))

(defun romacs-agent-composer-dismiss ()
  "Hide the floating composer, preserving its draft, and return to the chat."
  (interactive nil romacs-agent-composer-mode)
  (when (buffer-live-p romacs-agent-composer--chat)
    (romacs-agent-composer-hide romacs-agent-composer--chat t)))

(defun romacs-agent-composer-quit ()
  "Dismiss the floating composer via `C-g'.
Separate command from `romacs-agent-composer-dismiss' so key hints show
`ESC hide' instead of preferring the shorter `C-g'."
  (interactive nil romacs-agent-composer-mode)
  (romacs-agent-composer-dismiss))

(defun romacs-agent-composer-other-window (count)
  "Cycle windows on the root frame from inside the floating composer."
  (interactive "p" romacs-agent-composer-mode)
  (if-let* ((s (romacs-input-buffer-session)))
      (romacs-input-other-window s count)
    (other-window count)))

(autoload 'romacs-mode-menu "romacs-mode-menu" nil t)
(declare-function romacs-mode-menu-register "romacs-mode-menu" (mode target))
(with-eval-after-load 'romacs-mode-menu
  (romacs-mode-menu-register 'romacs-agent-composer-mode 'romacs-agent-composer-menu))

(defvar-keymap romacs-agent-composer-mode-map
  :doc "Keys of the floating agent composer."
  "RET" #'romacs-agent-composer-send
  "S-<return>" #'newline
  "C-j" #'newline "<escape>" #'romacs-agent-composer-dismiss
  "C-g" #'romacs-agent-composer-quit
  "DEL" #'romacs-agent-log-attach-delete-backward
  "<remap> <yank>" #'romacs-agent-log-attach-yank
  "<remap> <other-window>" #'romacs-agent-composer-other-window
  "C-c C-c" #'romacs-agent-composer-interrupt "C-c C-i" #'romacs-agent-composer-interrupt
  "C-c C-k" #'romacs-agent-composer-interrupt-and-send
  "C-c C-q" #'romacs-agent-composer-queue "C-c C-s" #'romacs-agent-composer-send
  "C-c C-a" #'romacs-agent-composer-attach "C-c ?" #'romacs-mode-menu
  "C-c C-m" #'romacs-agent-composer-switch
  "<remap> <romacs-agent-chat-switch>" #'romacs-agent-composer-switch
  "M-p" #'romacs-agent-composer-history-previous
  "M-n" #'romacs-agent-composer-history-next)

(define-derived-mode romacs-agent-composer-mode fundamental-mode "Compose"
  "Major mode for a chat's floating glass composer."
  (buffer-enable-undo)
  (setq-local mode-line-format nil
              truncate-lines nil
              word-wrap t
              cursor-type '(bar . 2)
              left-margin-width 1
              right-margin-width 1
              romacs-agent-log--input (point-min-marker))
  (face-remap-add-relative 'default 'romacs-agent-composer-glass)
  (face-remap-add-relative 'header-line 'romacs-agent-composer-header)
  (romacs-layer-wrap-words (current-buffer))
  (display-line-numbers-mode -1)
  (romacs-agent-log-attach-setup)
  (add-hook 'after-change-functions #'romacs-agent-composer--on-change nil t))

(defun romacs-agent-composer--title ()
  "Keep the OS window title on the owning chat buffer while composing."
  (let ((fmt (default-value 'frame-title-format)))
    (if (buffer-live-p romacs-agent-composer--chat)
        (format-mode-line fmt nil (get-buffer-window romacs-agent-composer--chat t)
                          romacs-agent-composer--chat)
      (format-mode-line fmt))))

(defun romacs-agent-composer--trimmed-length (buffer)
  "Trimmed character count of BUFFER without copying its contents."
  (if (not (buffer-live-p buffer))
      0
    (with-current-buffer buffer
      (save-excursion
        (save-restriction
          (widen)
          (goto-char (point-min))
          (skip-chars-forward " \t\n\r")
          (let ((start (point)))
            (goto-char (point-max))
            (skip-chars-backward " \t\n\r")
            (max 0 (- (point) start))))))))

(defun romacs-agent-composer--busy-p (chat)
  "Whether CHAT's session is actively running a foreground turn."
  (with-current-buffer chat
    (and (romacs-agent-log--running-p)
         (not (and romacs-agent-log--session
                   (romacs-agent--background-waiting-p romacs-agent-log--session))))))

(defun romacs-agent-composer--session-rim (chat)
  "Rim face callback for CHAT's `romacs-input-session'."
  (if (not (buffer-live-p chat))
      'romacs-layer-glow
    (let ((comp (buffer-local-value 'romacs-agent-log--composer chat)))
      (romacs-agent-composer--rim-face
       (buffer-local-value 'romacs-agent-log--session chat)
       (romacs-agent-composer--busy-p chat)
       (buffer-local-value 'romacs-agent-log-queue--editing chat)
       (and (buffer-live-p comp) (romacs-agent-composer-slash-match comp))))))

(defun romacs-agent-composer--session-pill (chat)
  "Pill callback returning (LABEL . RIM) for CHAT when collapsed, or nil."
  (when (and (buffer-live-p chat)
             (buffer-local-value 'romacs-agent-log--floating chat))
    (let* ((comp (buffer-local-value 'romacs-agent-log--composer chat))
           (fx (buffer-local-value 'romacs-agent-composer--fx chat))
           (count (romacs-agent-composer--trimmed-length comp))
           (slash (and (> count 0) (romacs-agent-composer-slash-match comp)))
           (fx-label (and fx (romacs-agent-composer--fx-pill fx)))
           (draft-label (and (not fx-label) (> count 0)
                             (romacs-agent-composer--draft-pill count slash))))
      (cond (fx-label (cons fx-label (romacs-agent-composer--fx-rim fx)))
            (draft-label (cons draft-label (and slash (plist-get (cdddr slash) :rim))))))))

(defun romacs-agent-composer--create-session (chat comp)
  "Create and store CHAT's single `romacs-input-session' for COMP."
  (let ((session (romacs-input-create
                  :owner chat
                  :buffer comp
                  :min-lines romacs-agent-composer-min-lines
                  :max-lines romacs-agent-composer-max-lines
                  :align 'left
                  :side-inset 16 :bottom-inset 22 :top-inset 12
                  :placeholder "Ask anything…"
                  :header-fn (lambda (w) (romacs-agent-composer-refresh-header chat w))
                  :rim-fn (lambda () (romacs-agent-composer--session-rim chat))
                  :pill-fn (lambda () (romacs-agent-composer--session-pill chat))
                  :extra-lines-fn #'romacs-agent-composer--attach-lines
                  :on-pill-click (lambda (_s win) (romacs-agent-composer-open chat win)))))
    (with-current-buffer chat
      (setq romacs-agent-composer--session session))
    session))

(defun romacs-agent-composer--ensure-session (chat)
  "Return CHAT's `romacs-input-session', creating buffer and session once."
  (or (romacs-agent-composer--session-of chat)
      (let ((comp (romacs-agent-composer-buffer chat)))
        (or (romacs-agent-composer--session-of chat)
            (romacs-agent-composer--create-session chat comp)))))

(defun romacs-agent-composer-buffer (chat)
  "Return CHAT's companion composer buffer, creating it once."
  (with-current-buffer chat
    (if (buffer-live-p romacs-agent-log--composer)
        romacs-agent-log--composer
      (let* ((id (and romacs-agent-log--session (romacs-agent-id romacs-agent-log--session)))
             (buf (generate-new-buffer (format " *agent-composer:%s*" (or id (buffer-name chat))))))
        (with-current-buffer buf
          (romacs-agent-composer-mode)
          (setq-local romacs-agent-composer--chat chat
                      frame-title-format '(:eval (romacs-agent-composer--title))))
        (setq romacs-agent-log--composer buf)
        (add-hook 'kill-buffer-hook #'romacs-agent-composer--chat-killed nil t)
        (romacs-agent-composer--create-session chat buf)
        buf))))

;;; Slash command actions

(defun romacs-agent-composer--refresh-separator ()
  "Refresh the current chat buffer's separator when initialized."
  (when (and (fboundp 'romacs-agent-log--separator) romacs-agent-log--end)
    (romacs-agent-log--separator)))

(defun romacs-agent-composer-slash-clear (chat)
  "Remove any active or settling slash command state on CHAT."
  (when (buffer-live-p chat)
    (romacs-agent-composer--fx-cancel-settle chat)
    (with-current-buffer chat
      (setq romacs-agent-composer--fx nil)
      (romacs-agent-composer-sync-pill chat)
      (romacs-agent-composer-refresh-header chat)
      (romacs-agent-composer--refresh-separator))))

(cl-defun romacs-agent-composer-slash-start (chat name &key deferred before-pct)
  "Show the in-flight state of slash command NAME on CHAT."
  (when (and (buffer-live-p chat) (romacs-agent-composer-slash-spec name))
    (romacs-agent-composer--fx-cancel-settle chat)
    (with-current-buffer chat
      (let ((pct (or before-pct
                     (and (equal name "compact")
                          (romacs-agent-composer--context-pct romacs-agent-log--session)))))
        (setq romacs-agent-composer--fx
              (list :name name :phase 'active :start (float-time)
                    :deferred (and deferred t) :before-pct pct)))
      (add-hook 'kill-buffer-hook #'romacs-agent-composer--chat-killed nil t)
      (romacs-agent-composer-sync-pill chat)
      (romacs-agent-composer-refresh-header chat)
      (romacs-agent-composer--refresh-separator))))

(defun romacs-agent-composer-slash-finish (chat phase &optional after-pct)
  "Settle CHAT's active slash command to PHASE (`done' or `failed')."
  (when (buffer-live-p chat)
    (with-current-buffer chat
      (when-let* ((fx romacs-agent-composer--fx)
                  ((eq (plist-get fx :phase) 'active)))
        (romacs-agent-composer--fx-cancel-settle chat)
        (setq romacs-agent-composer--fx
              (plist-put (plist-put (copy-sequence fx) :phase phase) :after-pct after-pct))
        (romacs-agent-composer-sync-pill chat)
        (romacs-agent-composer-refresh-header chat)
        (romacs-agent-composer--refresh-separator)
        (let ((delay (if (eq phase 'failed) 2.5 2.2)))
          (setq romacs-agent-composer--fx-settle-timer
                (run-at-time delay nil #'romacs-agent-composer-slash-clear chat)))))))

(defun romacs-agent-composer-slash-doing (chat)
  "Return divider (STATE . WORDS) for CHAT's active slash effect, or nil."
  (when (buffer-live-p chat)
    (when-let* ((fx (buffer-local-value 'romacs-agent-composer--fx chat))
                ((eq (plist-get fx :phase) 'active))
                ((not (plist-get fx :deferred)))
                (text (romacs-agent-composer--fx-status-text fx)))
      (cons 'working text))))

(defun romacs-agent-composer-observe-event (chat session event)
  "Drive CHAT's slash-command state from SESSION's live EVENT."
  (when (buffer-live-p chat)
    (let* ((type (plist-get event :type))
           (fx (buffer-local-value 'romacs-agent-composer--fx chat))
           (active (and fx (eq (plist-get fx :phase) 'active)))
           (name (and active (plist-get fx :name))))
      ;; Auto-detect compaction started by the harness or a queued /compact.
      (when (and (not active)
                 (or (and (eq type 'record-state) (romacs-agent-compacting session))
                     (and (eq type 'input)
                          (equal (car (romacs-agent-composer-slash-match (plist-get event :text))) "compact"))))
        (romacs-agent-composer-slash-start
         chat "compact" :before-pct (romacs-agent-composer--context-pct session))
        (setq fx (buffer-local-value 'romacs-agent-composer--fx chat)
              active t name "compact"))
      (when active
        (cond
         ((equal name "compact")
          (pcase type
            ('error (romacs-agent-composer-slash-finish chat 'failed))
            ('done (romacs-agent-composer-slash-finish
                    chat 'done (romacs-agent-composer--context-pct session)))
            ('compacted
             (when (eq (romacs-agent-state session) 'idle)
               (romacs-agent-composer-slash-finish
                chat 'done (romacs-agent-composer--context-pct session))))
            ('exit (romacs-agent-composer-slash-finish
                    chat (if (eql (plist-get event :status) 0) 'done 'failed)
                    (romacs-agent-composer--context-pct session)))))
         ((equal name "clear")
          (pcase type
            ('renewed (romacs-agent-composer-slash-finish chat 'done))
            ('done
             (when (plist-get fx :deferred)
               (with-current-buffer chat
                 (setq romacs-agent-composer--fx (plist-put (copy-sequence fx) :deferred nil))
                 (romacs-agent-composer-sync-pill chat))))
            ('error
             (unless (plist-get fx :deferred)
               (romacs-agent-composer-slash-finish chat 'failed))))))))))

;;; Public floating composer operations (thin wrappers over `romacs-input')

(defun romacs-agent-composer-sync-pill (chat &optional window)
  "Show CHAT's bottom action or draft pill when composer is hidden, else hide it."
  (when (buffer-live-p chat)
    (cond
     ((not (buffer-local-value 'romacs-agent-log--floating chat))
      (when-let* ((s (romacs-agent-composer--session-of chat)))
        (romacs-input-sync-pill s window)))
     ((or (romacs-agent-composer--session-of chat)
          (buffer-local-value 'romacs-agent-composer--fx chat))
      (romacs-input-sync-pill (romacs-agent-composer--ensure-session chat) window)))))

(defun romacs-agent-composer-refresh-header (chat &optional width)
  "Update CHAT's floating composer header strip and rim face.
When WIDTH is non-nil, return the formatted header string for WIDTH columns."
  (if width
      (when (buffer-live-p chat)
        (let* ((comp (buffer-local-value 'romacs-agent-log--composer chat))
               (session (buffer-local-value 'romacs-agent-log--session chat))
               (running (romacs-agent-composer--busy-p chat))
               (editing (buffer-local-value 'romacs-agent-log-queue--editing chat))
               (sending (buffer-local-value 'romacs-agent-log--sending chat))
               (fx (buffer-local-value 'romacs-agent-composer--fx chat))
               (slash (and (buffer-live-p comp) (romacs-agent-composer-slash-match comp))))
          (with-current-buffer (if (buffer-live-p comp) comp chat)
            (romacs-agent-composer--header session width running editing sending slash fx
                                           (romacs-agent-ui-chip-of chat)))))
    (when-let* ((s (romacs-agent-composer--session-of chat)))
      (romacs-input-refresh-header s))))

(defun romacs-agent-composer-fit (comp &optional window force)
  "Position and size COMP's glass layer at the bottom of WINDOW."
  (when-let* (((buffer-live-p comp))
              (chat (buffer-local-value 'romacs-agent-composer--chat comp))
              (s (romacs-agent-composer--session-of chat)))
    (setf (romacs-input-session-min-lines s) romacs-agent-composer-min-lines
          (romacs-input-session-max-lines s) romacs-agent-composer-max-lines)
    (romacs-input-fit s window force)))

(defun romacs-agent-composer-open (chat &optional window initial-char)
  "Open and focus CHAT's floating glass composer over WINDOW.
When INITIAL-CHAR is non-nil (a character or string), insert it at point."
  (let ((s (romacs-agent-composer--ensure-session chat)))
    (setf (romacs-input-session-min-lines s) romacs-agent-composer-min-lines
          (romacs-input-session-max-lines s) romacs-agent-composer-max-lines)
    (romacs-input-open s window initial-char)))

(defun romacs-agent-composer-hide (chat &optional return-focus)
  "Hide CHAT's floating composer, optionally returning focus to its chat window.
When a non-empty draft remains and CHAT is visible, collapses into a
1-line floating glass draft pill in the same spot."
  (when-let* ((s (romacs-agent-composer--session-of chat)))
    (romacs-input-hide s return-focus)))

(provide 'romacs-agent-composer)
;;; romacs-agent-composer.el ends here
