;;; romacs-agent-gnosis-rows.el --- Chat rows of the Gnosis MCP tools -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Text-only chat row renderers for the five `gnosis_*' MCP tools that
;; romacs-agent-gnosis.el registers: a one-line head per call, and a
;; plain-text body from its JSON result.  They are defined once
;; `romacs-agent-rows' loads, and never load Gnosis.

;;; Code:
(require 'cl-lib)

(declare-function romacs-agent-rows-define "romacs-agent-rows" (name &rest renderer))
(declare-function romacs-agent-rows--json "romacs-agent-rows" (output))
(declare-function romacs-agent-rows--dim "romacs-agent-rows" (text))
(declare-function romacs-agent-rows--field "romacs-agent-rows" (table key))

(defun romacs-agent-gnosis--row-head (domain input &optional detail)
  "Format one-line text-only row for Gnosis DOMAIN, INPUT, and optional DETAIL."
  (let ((act (or (romacs-agent-rows--field input "action") "")))
    (concat "gnosis " domain
            (unless (string-empty-p act) (romacs-agent-rows--dim (concat " · " act)))
            (if (and detail (not (string-empty-p detail))) (romacs-agent-rows--dim (concat " · " detail)) ""))))

(defun romacs-agent-gnosis--row-tally (items key)
  "Summarize counts of KEY string values across JSON vector ITEMS."
  (let (counts)
    (when (vectorp items)
      (cl-loop for it across items for v = (romacs-agent-rows--field it key)
               when v do (cl-incf (alist-get v counts 0 nil #'equal))))
    (mapconcat (pcase-lambda (`(,k . ,n)) (format "%d %s" n k)) (nreverse counts) ", ")))

(defun romacs-agent-gnosis--row-cards (input &optional output)
  "Render `gnosis_cards' row for INPUT and optional OUTPUT."
  (let* ((act (romacs-agent-rows--field input "action"))
         (rec (and output (romacs-agent-rows--json output)))
         (vec (or (and (hash-table-p input) (or (gethash "drafts" input) (gethash "cards" input))) []))
         (detail (cond
                  ((and rec (member act '("propose" "check"))) (romacs-agent-gnosis--row-tally (gethash "results" rec) "status"))
                  ((and rec (equal act "create")) (romacs-agent-gnosis--row-tally (gethash "cards" rec) "status"))
                  ((and rec (equal act "inbox"))
                   (when-let* ((c (gethash "counts" rec)) ((hash-table-p c))) (format "%d pending" (or (gethash "pending" c) 0))))
                  ((> (length vec) 0) (format "%d %s" (length vec) (if (equal act "create") "cards" "drafts"))))))
    (romacs-agent-gnosis--row-head "cards" input detail)))

(defun romacs-agent-gnosis--row-cards-body (input output)
  "Render plain-text `:body' for `gnosis_cards' INPUT and OUTPUT."
  (let* ((rec (romacs-agent-rows--json output))
         (in (or (and (hash-table-p input) (or (gethash "drafts" input) (gethash "cards" input))) []))
         (out (and rec (or (gethash "results" rec) (gethash "cards" rec) (gethash "items" rec)))))
    (when (vectorp out)
      (mapconcat
       #'identity
       (cl-loop for i from 0 below (length out) for res = (aref out i)
                for src = (and (< i (length in)) (aref in i))
                for st = (or (romacs-agent-rows--field res "status") (romacs-agent-rows--field res "state") "")
                for q = (or (and src (or (romacs-agent-rows--field src "question") (romacs-agent-rows--field src "keimenon")))
                            (romacs-agent-rows--field res "question") (romacs-agent-rows--field res "key") "")
                collect (format "[%s] %s" st (truncate-string-to-width q 80 nil nil "…")))
       "\n"))))

(defun romacs-agent-gnosis--row-study-body (_input output)
  "Render plain-text `:body' for `gnosis_study' OUTPUT."
  (when-let* ((rec (romacs-agent-rows--json output)))
    (cond
     ((vectorp (gethash "nodes" rec))
      (mapconcat (lambda (n) (format "%.2f  %s (%d weak)" (or (gethash "score" n) 0.0)
                                     (or (romacs-agent-rows--field n "title") (romacs-agent-rows--field n "node") "?")
                                     (or (gethash "weak" n) 0)))
                 (gethash "nodes" rec) "\n"))
     ((vectorp (gethash "items" rec))
      (mapconcat (lambda (it)
                   (if (gethash "lapses" it)
                       (format "#%s  %d lapses  %s" (gethash "id" it) (gethash "lapses" it)
                               (truncate-string-to-width (or (romacs-agent-rows--field it "keimenon") "") 72 nil nil "…"))
                     (format "%s  %s" (or (romacs-agent-rows--field it "session-id") (romacs-agent-rows--field it "id") "")
                             (or (romacs-agent-rows--field it "status") ""))))
                 (gethash "items" rec) "\n")))))

(defun romacs-agent-gnosis--row-list-body (output keys)
  "Render plain-text lines from OUTPUT JSON array under the first key in KEYS."
  (when-let* ((rec (romacs-agent-rows--json output))
              (vec (cl-some (lambda (k) (let ((v (gethash k rec))) (and (vectorp v) v))) keys)))
    (mapconcat (lambda (it)
                 (if (hash-table-p it)
                     (truncate-string-to-width
                      (or (cl-some (lambda (k) (romacs-agent-rows--field it k))
                                   '("question" "label" "title" "resource" "id")) "")
                      80 nil nil "…")
                   (format "%s" it)))
               vec "\n")))

(defun romacs-agent-gnosis--row-ended (domain input output)
  "Render ended row for Gnosis DOMAIN with INPUT and OUTPUT."
  (let* ((rec (romacs-agent-rows--json output))
         (detail (and rec (or (cl-some (lambda (k) (let ((v (gethash k rec))) (and (vectorp v) (format "%d %s" (length v) k))))
                                       '("nodes" "items" "scenes" "targets"))
                              (romacs-agent-rows--field rec "status")
                              (and (eq (gethash "busy" rec) t) "busy")
                              (and (eq (gethash "available" rec) t) "available")))))
    (romacs-agent-gnosis--row-head domain input detail)))

(defun romacs-agent-gnosis--register-rows ()
  "Register text-only chat row renderers for all five `gnosis_*' MCP tools."
  (romacs-agent-rows-define "gnosis_cards" :row #'romacs-agent-gnosis--row-cards
                            :ended #'romacs-agent-gnosis--row-cards :body #'romacs-agent-gnosis--row-cards-body)
  (dolist (spec `(("gnosis_study" "study" nil ,#'romacs-agent-gnosis--row-study-body)
                  ("gnosis_tutor" "tutor" "goal"
                   ,(lambda (in out)
                      (or (romacs-agent-gnosis--row-list-body out '("items" "questions"))
                          (when-let* ((qs (and (hash-table-p in) (gethash "questions" in))) ((vectorp qs)))
                            (mapconcat (lambda (q) (or (romacs-agent-rows--field q "question") "")) qs "\n")))))
                  ("gnosis_content" "content" "text" ,(lambda (_ out) (romacs-agent-gnosis--row-list-body out '("items"))))
                  ("gnosis_model" "model" "target" ,(lambda (_ out) (romacs-agent-gnosis--row-list-body out '("scenes" "targets" "viewers"))))))
    (pcase-let ((`(,tool ,dom ,fld ,body) spec))
      (romacs-agent-rows-define tool
                                :row (lambda (in) (romacs-agent-gnosis--row-head dom in (and fld (romacs-agent-rows--field in fld))))
                                :ended (lambda (in out) (romacs-agent-gnosis--row-ended dom in out))
                                :body body))))

(with-eval-after-load 'romacs-agent-rows (romacs-agent-gnosis--register-rows))

(provide 'romacs-agent-gnosis-rows)
;;; romacs-agent-gnosis-rows.el ends here
