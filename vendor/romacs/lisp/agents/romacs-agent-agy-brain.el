;;; romacs-agent-agy-brain.el --- Antigravity on-disk brain and log readers -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Read-only, symlink-safe filesystem and SQLite helpers for Antigravity
;; conversation state under `~/.gemini/{antigravity-cli,antigravity-acp}/':
;; subagent descriptors, inbox messages (including runtime `system' idle
;; notices), and trailing `ERROR_MESSAGE' steps in `conversations/<sid>.db'.
;; Kept separate from `romacs-agent-agy.el' so pure ACP wire decoding and
;; disk inspection stay cleanly decoupled.

;;; Code:

(require 'cl-lib)
(require 'iso8601)
(require 'json)
(require 'seq)
(require 'subr-x)

(declare-function romacs-agent--value "romacs-agent-record" (value))
(declare-function romacs-agent--uuid-p "romacs-agent-core" (id))
(declare-function romacs-agent--home "romacs-agent-drivers" (harness config-dir))
(declare-function romacs-agent-harness-session "romacs-agent-core" (session))
(declare-function romacs-agent-config-dir "romacs-agent-core" (session))
(declare-function sqlite-open "crates/romacs-vm/src/prims/sqlite.rs" (&optional file readonly disable-uri))
(declare-function sqlite-close "crates/romacs-vm/src/prims/sqlite.rs" (db))
(declare-function sqlite-pragma "crates/romacs-vm/src/prims/sqlite.rs" (db pragma))
(declare-function sqlite-select "crates/romacs-vm/src/prims/sqlite.rs" (db query &optional values return-type))

(defconst romacs-agent--agy-brain-variants '("antigravity-cli" "antigravity-acp")
  "Profile subdirectories where Antigravity writes conversation brain state.")

(defconst romacs-agent--agy-error-step-type 17
  "CORTEX_STEP_TYPE_ERROR_MESSAGE in Antigravity's native trajectory SQLite log.")

(defconst romacs-agent--agy-max-error-payload-bytes 16384
  "Maximum prefix bytes read from an Antigravity `ERROR_MESSAGE' step payload.")

(defconst romacs-agent--agy-bg-tool-names '("run_command" "schedule" "run_workflow")
  "Antigravity tool names that may continue running in the background.")

;;; Pure helpers

(defun romacs-agent--agy-non-blank (value)
  "Trimmed VALUE when it is a non-blank string, else nil."
  (when (stringp value)
    (let ((trimmed (string-trim value)))
      (unless (string-empty-p trimmed) trimmed))))

(defun romacs-agent--agy-keep-seen (seen ids)
  "Return SEEN with non-nil string IDS added and deduped."
  (let ((next seen))
    (dolist (id ids next)
      (when (and (stringp id) (not (member id next)))
        (push id next)))))

(defun romacs-agent--agy-promote-bg-tools (state)
  "Promote `:bg-candidates' in STATE out of `:open-tools' into `:bg-tools'.
Return a handshake state patch plist when any candidate moved, or nil."
  (when-let* ((cands (plist-get state :bg-candidates)))
    (let ((open (cl-remove-if (lambda (id) (member id cands)) (plist-get state :open-tools)))
          (bg (romacs-agent--agy-keep-seen (plist-get state :bg-tools) cands)))
      (list :open-tools open :bg-candidates nil :bg-tools bg))))

(defun romacs-agent--agy-tool-bg-patch (state id raw-name ended)
  "Build `:open-tools', `:bg-candidates', and `:bg-tools' patch for tool ID.
RAW-NAME is the normalized tool name; ENDED is non-nil when the call ended."
  (let* ((open (plist-get state :open-tools))
         (cands (plist-get state :bg-candidates))
         (bg (plist-get state :bg-tools))
         (in-bg (member id bg))
         (next-open (cond (ended (remove id open))
                          ((or in-bg (member id open)) open)
                          (t (cons id open))))
         (next-cands (cond (ended (remove id cands))
                           ((and (not in-bg)
                                 (member raw-name romacs-agent--agy-bg-tool-names)
                                 (not (member id cands)))
                            (cons id cands))
                           (t cands)))
         (next-bg (if ended (remove id bg) bg)))
    (append (unless (equal next-open open) (list :open-tools next-open))
            (unless (equal next-cands cands) (list :bg-candidates next-cands))
            (unless (equal next-bg bg) (list :bg-tools next-bg)))))

(defun romacs-agent--agy-subagent-entry (subagents id)
  "Find SUBAGENTS entry (TOOL-ID CONV-ID TITLE PROMPT-ID) matching ID."
  (when (stringp id)
    (cl-find-if (lambda (entry) (or (equal (car entry) id) (equal (nth 1 entry) id)))
                subagents)))

(defun romacs-agent--agy-keep-retired (retired entries)
  "Return RETIRED with completed ENTRIES added and deduped by id."
  (let ((next retired))
    (dolist (entry entries next)
      (let ((tid (car entry)) (cid (nth 1 entry)) (title (nth 2 entry)))
        (setq next (cl-remove-if (lambda (r) (or (equal (car r) tid) (and cid (equal (nth 1 r) cid)))) next))
        (push (list tid cid title) next)))))

(defun romacs-agent--agy-merge-retired (retired active entries)
  "Add disk ENTRIES to RETIRED unless already tracked in ACTIVE or RETIRED."
  (let ((missing (cl-remove-if (lambda (e)
                                 (or (romacs-agent--agy-subagent-entry active (nth 1 e))
                                     (romacs-agent--agy-subagent-entry retired (nth 1 e))))
                               entries)))
    (if missing (romacs-agent--agy-keep-retired retired missing) retired)))

(defun romacs-agent--agy-native-id-p (id)
  "Whether ID is a safe Antigravity conversation identifier."
  (or (romacs-agent--uuid-p id)
      (and (stringp id) (<= 1 (length id) 128)
           (string-match-p "\\`[A-Za-z0-9-]+\\'" id))))

(defun romacs-agent--agy-timestamp (text)
  "Parse ISO-8601 timestamp TEXT to a sub-second time value, or nil."
  (when (and (stringp text) (not (string-empty-p text)))
    (or (ignore-errors (encode-time (iso8601-parse text t)))
        (ignore-errors (date-to-time text)))))

(defun romacs-agent--agy-time-max (a b)
  "Return the later of Lisp time values A and B."
  (cond ((null a) b)
        ((null b) a)
        ((time-less-p a b) b)
        (t a)))

(defun romacs-agent--agy-reply-sender (obj)
  "Return the reporting child conversation id from inbox JSON OBJ, or nil.
When a child goes idle without calling `send_message', Antigravity writes a
`system' notice naming the child in `sourceMetadata.conversationId'."
  (let ((sender (romacs-agent--agy-non-blank (romacs-agent--value (gethash "sender" obj)))))
    (if (equal sender "system")
        (let ((meta (romacs-agent--value (gethash "sourceMetadata" obj))))
          (and (hash-table-p meta)
               (romacs-agent--agy-non-blank (romacs-agent--value (gethash "conversationId" meta)))))
      sender)))

(defun romacs-agent--agy-match-subagents (subagents records &optional seen)
  "Match active SUBAGENTS entries to disk RECORDS as ((TOOL-ID . RECORD) ...).
SEEN lists retired conversation ids excluded from role-only fallback matching."
  (let ((claimed (make-hash-table :test #'equal))
        (matched nil)
        (unmatched nil))
    (dolist (entry subagents)
      (if-let* ((conv-id (nth 1 entry))
                (rec (cl-find conv-id records :key (lambda (r) (plist-get r :id)) :test #'equal)))
          (progn (puthash conv-id t claimed)
                 (push (cons (car entry) rec) matched))
        (unless (nth 1 entry) (push entry unmatched))))
    (let ((pool (cl-remove-if (lambda (r)
                                (let ((cid (plist-get r :id)))
                                  (or (gethash cid claimed) (member cid seen))))
                              records)))
      (dolist (entry unmatched)
        (let ((title (nth 2 entry)))
          (when (and (stringp title) (not (string-empty-p title))
                     (= 1 (cl-count title unmatched :key #'caddr :test #'equal)))
            (let ((hits (cl-remove-if-not (lambda (r) (equal (plist-get r :role) title)) pool)))
              (when (= (length hits) 1)
                (push (cons (car entry) (car hits)) matched)))))))
    (nreverse matched)))

;;; Symlink-safe filesystem readers

(defun romacs-agent--agy-walk-path (root segments kind)
  "Walk SEGMENTS under ROOT with no symlinks matching KIND.
KIND is `file' (bounded regular JSON file), `db' (regular SQLite file), or
`directory'.  Returns the resolved path string, `absent' if missing, or nil
if unsafe."
  (let ((cur root)
        (tail segments)
        (status (if (and (stringp root) (consp segments)) 'ok 'invalid)))
    (while (and (eq status 'ok) tail)
      (setq cur (expand-file-name (car tail) cur)
            tail (cdr tail))
      (cond
       ((file-symlink-p cur) (setq status 'invalid))
       ((not (file-exists-p cur)) (setq status 'absent))
       ((and (null tail) (eq kind 'file))
        (unless (file-regular-p cur) (setq status 'invalid)))
       ((and (null tail) (eq kind 'db))
        (unless (file-regular-p cur) (setq status 'invalid)))
       ((not (file-directory-p cur)) (setq status 'invalid))))
    (pcase status ('ok cur) ('absent 'absent))))

(defun romacs-agent--agy-safe-path (root segments kind)
  "Return verified path for SEGMENTS under ROOT matching KIND, or nil."
  (let ((res (romacs-agent--agy-walk-path root segments kind)))
    (and (stringp res) res)))

(defun romacs-agent--agy-read-json (file)
  "Parse JSON object from regular FILE, or nil on error."
  (ignore-errors
    (with-temp-buffer
      (let ((coding-system-for-read 'utf-8))
        (insert-file-contents file))
      (let ((obj (json-parse-buffer :object-type 'hash-table :null-object nil :false-object nil)))
        (and (hash-table-p obj) obj)))))

(defun romacs-agent--agy-session-root (session &optional sid)
  "Return `(ROOT . SID)' for SESSION's live profile root, or nil."
  (when-let* ((sid (or sid (romacs-agent-harness-session session)))
              ((romacs-agent--agy-native-id-p sid))
              (home (romacs-agent--home 'agy (romacs-agent-config-dir session)))
              ((stringp home))
              ((file-directory-p home))
              (root (directory-file-name (file-truename home))))
    (cons root sid)))

(defun romacs-agent--agy-brain-dir (root sid)
  "Return (VARIANT . SYS-DIR) for SID under profile ROOT, or nil."
  (cl-loop for variant in romacs-agent--agy-brain-variants
           for sys = (romacs-agent--agy-safe-path
                      root (list variant "brain" sid ".system_generated") 'directory)
           when (and sys (romacs-agent--agy-safe-path sys '("subagents") 'directory))
           return (cons variant sys)))

(defun romacs-agent--agy-session-brain (session &optional sid)
  "Return `(ROOT VARIANT . SYS-DIR)' for SESSION's live brain dir, or nil."
  (when-let* ((info (romacs-agent--agy-session-root session sid))
              (brain (romacs-agent--agy-brain-dir (car info) (cdr info))))
    (cons (car info) brain)))

;;; Subagent and inbox readers

(defun romacs-agent--agy-read-subagents (sys-dir)
  "Read subagent descriptor records under SYS-DIR, or nil."
  (when-let* ((sub-dir (romacs-agent--agy-safe-path sys-dir '("subagents") 'directory))
              (files (let ((case-fold-search nil))
                       (ignore-errors (directory-files sub-dir nil "\\.json\\'" t)))))
    (cl-loop for name in files
             for stem = (file-name-sans-extension name)
             for path = (and (romacs-agent--agy-native-id-p stem)
                             (romacs-agent--agy-safe-path sub-dir (list name) 'file))
             for obj = (and path (romacs-agent--agy-read-json path))
             for conv = (and obj (romacs-agent--agy-non-blank (romacs-agent--value (gethash "conversationId" obj))))
             for desc = (and obj (romacs-agent--value (gethash "subagentDescriptor" obj)))
             for role = (and (hash-table-p desc) (romacs-agent--agy-non-blank (romacs-agent--value (gethash "role" desc))))
             for state = (and obj (romacs-agent--agy-non-blank (romacs-agent--value (gethash "state" obj))))
             when (and obj (or (null conv) (equal conv stem)))
             collect (list :id stem :role role :state state))))

(defun romacs-agent--agy-inbox-files (msg-dir)
  "List JSON message filenames in MSG-DIR, or `error'."
  (condition-case nil
      (let ((case-fold-search nil))
        (cl-remove "read.json" (directory-files msg-dir nil "\\.json\\'" t) :test #'equal))
    (error 'error)))

(defun romacs-agent--agy-parent-replies (sys-dir)
  "Hash table of child id to latest reply timestamp in SYS-DIR/messages, or nil."
  (let ((msg-dir (romacs-agent--agy-walk-path sys-dir '("messages") 'directory)))
    (cond
     ((eq msg-dir 'absent) (make-hash-table :test #'equal))
     ((stringp msg-dir)
      (let ((files (romacs-agent--agy-inbox-files msg-dir)))
        (unless (memq files '(error too-many))
          (let ((table (make-hash-table :test #'equal)))
            (dolist (name files table)
              (when-let* ((path (romacs-agent--agy-safe-path msg-dir (list name) 'file))
                          (obj (romacs-agent--agy-read-json path))
                          (sender (romacs-agent--agy-reply-sender obj))
                          (ts (romacs-agent--agy-timestamp (romacs-agent--value (gethash "timestamp" obj)))))
                (puthash sender (romacs-agent--agy-time-max (gethash sender table) ts) table))))))))))

(defun romacs-agent--agy-child-root-time (root variant child-id root-sid)
  "Latest ROOT-SID message time in CHILD-ID's inbox under ROOT/VARIANT.
Returns `(ok . TIME)', `none' if absent or without root messages, or
`unreadable' on bounds, symlink, or parse failure."
  (let ((msg-dir (romacs-agent--agy-walk-path
                  root (list variant "brain" child-id ".system_generated" "messages") 'directory)))
    (cond
     ((eq msg-dir 'absent) 'none)
     ((not (stringp msg-dir)) 'unreadable)
     (t (let ((files (romacs-agent--agy-inbox-files msg-dir))
              (latest nil)
              (bad nil))
          (if (memq files '(error too-many))
              'unreadable
            (while (and (not bad) files)
              (let* ((path (romacs-agent--agy-safe-path msg-dir (list (pop files)) 'file))
                     (obj (and path (romacs-agent--agy-read-json path))))
                (if (not obj)
                    (setq bad t)
                  (when (equal (romacs-agent--agy-non-blank (romacs-agent--value (gethash "sender" obj)))
                               root-sid)
                    (let ((ts (romacs-agent--agy-timestamp (romacs-agent--value (gethash "timestamp" obj)))))
                      (if ts (setq latest (romacs-agent--agy-time-max latest ts))
                        (setq bad t)))))))
            (cond (bad 'unreadable)
                  (latest (cons 'ok latest))
                  (t 'none))))))))

(defun romacs-agent--agy-child-end-state (root variant root-sid replies rec)
  "Derive end state (`stopped', `completed', or nil) for subagent REC."
  (let ((child-id (plist-get rec :id)))
    (cond
     ((equal (plist-get rec :state) "SUBAGENT_STATE_KILLED") 'stopped)
     ((when-let* ((reply-time (and replies (gethash child-id replies))))
        (pcase (romacs-agent--agy-child-root-time root variant child-id root-sid)
          ('none 'completed)
          (`(ok . ,root-time) (when (time-less-p root-time reply-time) 'completed))))))))

(defun romacs-agent--agy-existing-subagent-ids (session &optional sid)
  "List existing safe `.json' stems in SESSION's `subagents/' directory."
  (when-let* ((info (romacs-agent--agy-session-brain session sid))
              (sub-dir (romacs-agent--agy-safe-path (cddr info) '("subagents") 'directory))
              (files (let ((case-fold-search nil))
                       (ignore-errors (directory-files sub-dir nil "\\.json\\'" t)))))
    (cl-loop for name in files
             for stem = (file-name-sans-extension name)
             when (romacs-agent--agy-native-id-p stem) collect stem)))

(defun romacs-agent--agy-resumable-subagents (session &optional sid)
  "Return `(CID CID ROLE)' entries for non-killed subagents of SESSION on disk."
  (when-let* ((info (romacs-agent--agy-session-brain session sid))
              (records (romacs-agent--agy-read-subagents (cddr info))))
    (cl-loop for rec in records
             for cid = (plist-get rec :id)
             unless (equal (plist-get rec :state) "SUBAGENT_STATE_KILLED")
             collect (list cid cid (or (plist-get rec :role) "subagent")))))

(defun romacs-agent--agy-conversation-files (home session)
  "The files under HOME, relative to it, holding SESSION's Antigravity state.
Includes symlink-free SQLite logs (and WAL/SHM sidecars) and brain
directories across CLI and ACP profile variants."
  (when-let* ((sid (romacs-agent-harness-session session))
              ((romacs-agent--agy-native-id-p sid))
              ((stringp home))
              ((file-directory-p home))
              (root (directory-file-name (file-truename home))))
    (cl-loop for variant in romacs-agent--agy-brain-variants
             append (cl-loop for (segs . kind) in
                             (list (cons (list variant "conversations" (concat sid ".db")) 'db)
                                   (cons (list variant "conversations" (concat sid ".db-wal")) 'db)
                                   (cons (list variant "conversations" (concat sid ".db-shm")) 'db)
                                   (cons (list variant "brain" sid) 'directory))
                             when (romacs-agent--agy-safe-path root segs kind)
                             collect (string-join segs "/")))))

(defun romacs-agent--agy-mtime (path)
  "Modification time of PATH, or nil if absent."
  (when-let* ((attrs (and (stringp path) (file-attributes path))))
    (file-attribute-modification-time attrs)))

(defun romacs-agent--agy-brain-stamp (root variant sys-dir subagents)
  "Modification-time snapshot of SYS-DIR and known active child paths."
  (list (romacs-agent--agy-mtime (romacs-agent--agy-safe-path sys-dir '("subagents") 'directory))
        (romacs-agent--agy-mtime (romacs-agent--agy-safe-path sys-dir '("messages") 'directory))
        (cl-loop for entry in subagents
                 for cid = (nth 1 entry)
                 when (romacs-agent--agy-native-id-p cid)
                 collect (list cid
                               (romacs-agent--agy-mtime
                                (romacs-agent--agy-safe-path sys-dir (list "subagents" (concat cid ".json")) 'file))
                               (romacs-agent--agy-mtime
                                (romacs-agent--agy-safe-path
                                 root (list variant "brain" cid ".system_generated" "messages") 'directory))))))

(defun romacs-agent--agy-settled-subagents (session state)
  "Inspect AGY brain records for active subagents in SESSION under STATE.
Returns nil when directory and known-child mtimes match `:brain-stamp', or
a plist `(:settled ALIST :matched-ids ALIST :brain-stamp STAMP)'."
  (when-let* ((info (romacs-agent--agy-session-brain session))
              (root (car info))
              (variant (cadr info))
              (sys-dir (cddr info))
              (subagents (plist-get state :subagents))
              (stamp (romacs-agent--agy-brain-stamp root variant sys-dir subagents))
              ((not (equal stamp (plist-get state :brain-stamp)))))
    (let* ((records (romacs-agent--agy-read-subagents sys-dir))
           (matched (and records (romacs-agent--agy-match-subagents
                                  subagents records (plist-get state :seen-subagents))))
           (matched-ids (mapcar (lambda (p) (cons (car p) (plist-get (cdr p) :id))) matched))
           (need-replies (cl-some (lambda (pair)
                                    (not (equal (plist-get (cdr pair) :state) "SUBAGENT_STATE_KILLED")))
                                  matched))
           (replies (and matched need-replies (romacs-agent--agy-parent-replies sys-dir)))
           (settled (and matched
                         (delq nil (mapcar (lambda (pair)
                                             (when-let* ((end (romacs-agent--agy-child-end-state
                                                               root variant (romacs-agent-harness-session session)
                                                               replies (cdr pair))))
                                               (cons (car pair) end)))
                                           matched))))
           (remaining (cl-loop for entry in subagents
                               unless (assoc (car entry) settled)
                               collect (let ((cid (or (nth 1 entry) (cdr (assoc (car entry) matched-ids)))))
                                         (list (car entry) cid (nth 2 entry) (nth 3 entry)))))
           (next-stamp (and remaining (equal remaining subagents) stamp)))
      (list :settled settled :matched-ids matched-ids :brain-stamp next-stamp))))

;;; Native conversation SQLite turn-outcome reader

(defun romacs-agent--agy-conversation-db (session &optional sid)
  "Return verified path to SESSION's native SQLite log for SID, or nil."
  (when-let* ((info (romacs-agent--agy-session-root session sid))
              (root (car info))
              (name (concat (cdr info) ".db")))
    (cl-loop for variant in romacs-agent--agy-brain-variants
             for path = (romacs-agent--agy-safe-path root (list variant "conversations" name) 'db)
             when path return path)))

(defun romacs-agent--agy-sqlite-query (file query &optional values)
  "Run read-only SQLite QUERY with VALUES against FILE, or nil on any error."
  (when (and (stringp file) (fboundp 'sqlite-open))
    (condition-case nil
        (let ((db (sqlite-open file t)))
          (unwind-protect
              (progn
                (sqlite-pragma db "busy_timeout = 100")
                (when (sqlite-select db "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'steps'")
                  (sqlite-select db query values)))
            (sqlite-close db)))
      (error nil))))

(defun romacs-agent--agy-last-step-index (session &optional sid)
  "Return the latest `steps.idx' in SESSION's SQLite log for SID, or -1."
  (let* ((file (romacs-agent--agy-conversation-db session sid))
         (row (and file (car (romacs-agent--agy-sqlite-query file "SELECT max(idx) FROM steps")))))
    (if (integerp (car row)) (car row) -1)))

(defun romacs-agent--agy-error-step-after (session after-idx &optional sid)
  "Return decoded text of a trailing `ERROR_MESSAGE' step after AFTER-IDX, or nil."
  (when (integerp after-idx)
    (when-let* ((file (romacs-agent--agy-conversation-db session sid))
                (row (car (romacs-agent--agy-sqlite-query
                           file
                           "SELECT step_type, substr(step_payload, 1, ?) FROM steps WHERE idx > ? ORDER BY idx DESC LIMIT 1"
                           (list romacs-agent--agy-max-error-payload-bytes after-idx))))
                ((eql (car row) romacs-agent--agy-error-step-type))
                (payload (cadr row))
                ((stringp payload)))
      (decode-coding-string payload 'utf-8-unix))))

(provide 'romacs-agent-agy-brain)
;;; romacs-agent-agy-brain.el ends here
