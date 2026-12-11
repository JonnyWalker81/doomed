;;; romacs-agent-index.el --- Disk-backed session summary rows -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Single-source disk session index backed by `crates/romacs-agent-log/src/rows.rs'.
;; Every host (Claude, Codex, agy) writes `status.json' + `host.json' with a
;; matching `hostRun' and `harness'; pre-ring or stale directories derive their
;; row from `manifest.json', markers, and `journal.jsonl'.  Zero SQLite reads.

;;; Code:

(require 'cl-lib)
(require 'romacs-agent)
(require 'romacs-agent-store)

(declare-function romacs--agent-rows-candidates "crates/romacs-vm/src/prims/agent_log.rs"
                  (root exclude offset limit include-children include-settled))
(declare-function romacs--agent-rows-all "crates/romacs-vm/src/prims/agent_log.rs"
                  (root parent exclude))
(declare-function romacs--agent-rows-one "crates/romacs-vm/src/prims/agent_log.rs"
                  (root id))
(declare-function romacs--agent-rows-ids "crates/romacs-vm/src/prims/agent_log.rs"
                  (root prefix))
(declare-function romacs--agent-rows-since "crates/romacs-vm/src/prims/agent_log.rs"
                  (root place))
(declare-function romacs--agent-rows-requested "crates/romacs-vm/src/prims/agent_log.rs"
                  (root parent request exclude))

(defun romacs-agent-index--loaded-ids ()
  "The list of session ids currently loaded in this process."
  (hash-table-keys romacs-agent--sessions))

(defun romacs-agent-index--sort-desc (rows)
  "Return ROWS sorted newest first by `last_time' (column 9), breaking ties by id."
  (sort (copy-sequence rows)
        (lambda (a b)
          (let ((ta (or (nth 9 a) 0)) (tb (or (nth 9 b) 0)))
            (if (= ta tb) (string> (car a) (car b)) (> ta tb))))))

(defun romacs-agent-index--row-attention-p (row)
  "Whether resolved ROW needs user/board attention."
  (and (not (eql (nth 14 row) romacs-agent--inactive-settlement))
       (or (member (nth 8 row) '("starting" "running" "waiting-approval"))
           (eql (nth 21 row) 1)
           (nth 22 row))))

(defun romacs-agent-index--row-visible-p (row include-children include-settled)
  "Whether resolved ROW counts toward the visible recent window."
  (and (or include-children (null (romacs-agent-store-row-parent row)))
       (or include-settled (not (romacs-agent-store--row-settled-p row)))))

(defun romacs-agent-index-one (id)
  "Session ID's 23-element row from disk, or nil."
  (romacs--agent-rows-one (romacs-agent--state-root) id))

(defun romacs-agent-index-session (id)
  "The `romacs-agent' record for unloaded session ID, or nil."
  (when-let* ((row (romacs-agent-index-one id)))
    (romacs-agent-store--row-of row)))

(defun romacs-agent-index--add-ancestors (ids seen rows)
  "Walk ancestor chains starting at parent IDS via `romacs-agent-index-one'."
  (dolist (start ids)
    (let ((pid start))
      (while (and pid (not (gethash pid romacs-agent--sessions)) (not (gethash pid seen)))
        (if-let* ((row (romacs-agent-index-one pid)))
            (progn (puthash pid t seen)
                   (push row rows)
                   (setq pid (romacs-agent-store-row-parent row)))
          (setq pid nil)))))
  rows)

(defun romacs-agent-index--window-attention (ids seen)
  "Resolve attention candidate IDS via `romacs-agent-index-one' plus ancestors."
  (let ((rows nil) (parents nil) (checked (make-hash-table :test #'equal)))
    (dolist (id ids)
      (unless (or (gethash id romacs-agent--sessions) (gethash id checked))
        (puthash id t checked)
        (when-let* ((row (romacs-agent-index-one id))
                    ((romacs-agent-index--row-attention-p row)))
          (puthash id t seen)
          (push row rows)
          (when-let* ((pid (romacs-agent-store-row-parent row)))
            (push pid parents)))))
    (romacs-agent-index--add-ancestors parents seen rows)))

(defun romacs-agent-index--window-fill (root loaded limit first include-children include-settled seen rows)
  "Resolve filtered disk recent IDs until LIMIT visible rows or exhaustion."
  (let* ((buf (plist-get first :recent))
         (off (length buf))
         (more (or (plist-get first :more) 0))
         (visible 0))
    (while (< visible limit)
      (when (and (null buf) (> more 0))
        (let ((next (romacs--agent-rows-candidates root loaded off (max (- limit visible) 16)
                                                   include-children include-settled)))
          (setq buf (plist-get next :recent)
                off (+ off (length buf))
                more (or (plist-get next :more) 0))))
      (if (null buf)
          (setq visible limit)
        (let ((id (car (pop buf))))
          (unless (or (gethash id romacs-agent--sessions) (gethash id seen))
            (puthash id t seen)
            (when-let* ((row (romacs-agent-index-one id))
                        ((romacs-agent-index--row-visible-p row include-children include-settled)))
              (push row rows)
              (cl-incf visible))))))
    (cons rows (if (or buf (> more 0)) 1 0))))

(defun romacs-agent-index-window (limit &optional include-children include-settled)
  "Read attention rows (plus ancestors) and LIMIT visible newest roots via
`romacs-agent-index-one'.  Return (:rows :more :total)."
  (let* ((root (romacs-agent--state-root))
         (loaded (romacs-agent-index--loaded-ids))
         (first (romacs--agent-rows-candidates root loaded 0 limit include-children include-settled))
         (seen (make-hash-table :test #'equal :size (max limit 32)))
         (attn-rows (romacs-agent-index--window-attention (plist-get first :attention) seen)))
    (pcase-let ((`(,rows . ,more)
                 (romacs-agent-index--window-fill
                  root loaded limit first include-children include-settled seen attn-rows)))
      (list :rows (romacs-agent-index--sort-desc rows)
            :more more
            :total (or (plist-get first :total) 0)))))

(defun romacs-agent-index-unloaded (&optional parent)
  "All unloaded session rows newest first; with PARENT, only its children."
  (romacs--agent-rows-all (romacs-agent--state-root) parent
                          (romacs-agent-index--loaded-ids)))

(defun romacs-agent-index-unloaded-sessions (&optional parent)
  "All unloaded `romacs-agent' records newest first; with PARENT, its children."
  (mapcar #'romacs-agent-store--row-of (romacs-agent-index-unloaded parent)))

(defun romacs-agent-index-ids ()
  "Hash table of all recorded session ids on disk, using `statx' only."
  (let* ((ids (romacs--agent-rows-ids (romacs-agent--state-root) nil))
         (table (make-hash-table :test #'equal :size (length ids))))
    (dolist (id ids) (puthash id t table))
    table))

(defun romacs-agent-index-listed-p (dir)
  "Whether session directory DIR has a readable `manifest.json'."
  (file-readable-p (expand-file-name "manifest.json" dir)))

(defun romacs-agent-index-prefixed-ids (short)
  "Recorded session ids on disk beginning with SHORT, using `statx' only."
  (romacs--agent-rows-ids (romacs-agent--state-root) short))

(defun romacs-agent-index-now ()
  "Wall-clock (SEC . NSEC) stamp one second before now for startup watermarks."
  (let ((ns (car (time-convert nil 1000000000))))
    (cons (1- (/ ns 1000000000)) (% ns 1000000000))))

(defun romacs-agent-index-since (place)
  "(IDS . NEXT-PLACE): ids whose disk files advanced past PLACE."
  (romacs--agent-rows-since (romacs-agent--state-root) place))

(defun romacs-agent-index-requested (parent request)
  "Id of the newest unloaded session matching PARENT and REQUEST, or nil."
  (romacs--agent-rows-requested (romacs-agent--state-root) parent request
                                (romacs-agent-index--loaded-ids)))

(defun romacs-agent-index-quiet-p (dir)
  "Whether DIR's session wants nothing now from `status.json' and `manifest.json'."
  (let ((status (romacs-agent--dir-status dir))
        (manifest (romacs-agent--read-json (expand-file-name "manifest.json" dir))))
    (cond
     ((and status (or (romacs-agent--status-active-p status)
                      (romacs-agent--value (gethash "failed" status))))
      nil)
     ((and status (equal (gethash "state" status) "idle"))
      (if (eql (and manifest (gethash "settledSeq" manifest)) romacs-agent--inactive-settlement)
          'settled
        (or (gethash "seq" status) 0)))
     (status nil)
     ((eql (and manifest (gethash "settledSeq" manifest)) romacs-agent--inactive-settlement)
      'settled))))

(setq romacs-agent-listed-p #'romacs-agent-index-listed-p
      romacs-agent-prefixed-ids #'romacs-agent-index-prefixed-ids
      romacs-agent-rows-place #'romacs-agent-index-now
      romacs-agent-rows-since #'romacs-agent-index-since
      romacs-agent-listed-ids #'romacs-agent-index-ids
      romacs-agent-quiet-p #'romacs-agent-index-quiet-p)
(add-hook 'romacs-agent-requested-functions #'romacs-agent-index-requested)

(provide 'romacs-agent-index)
;;; romacs-agent-index.el ends here
