;;; romacs-agent-cost.el --- What an editor's start spends on the agents  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; One record of a start in the usage log (romacs-usage-log.el), kind
;; `agent-start': the instructions the evaluator had run as the sessions
;; were chosen, as they were all known, and ten seconds after; and
;; for each part of the work between, how often it ran and what it cost.
;; It names parts and counts, nothing a session holds.
;;
;;   {"kind":"agent-start","ms":MS,"before":N,"restored":N,"end":N,
;;    "parts":[{"part":P,"n":N,"own":N,"all":N}...]}
;;
;; OWN leaves out the parts run inside, so the parts' OWNs add up; ALL has
;; them.  The parts' functions are advised while a start is measured, and
;; no longer: a session at work runs none of this.

;;; Code:

(require 'cl-lib)

(declare-function romacs-instructions "profiler.rs" ())
(declare-function romacs-usage-log-note "romacs-usage-log" (kind &rest plist))

(defconst romacs-agent-cost--parts
  '((choose . romacs-agent--to-load)
    (load . romacs-agent--load)
    (file . romacs-agent--read-json)
    (listens . romacs-agent--supervisor-listens-p)
    (woken . romacs-agent-tools--woken)
    (hand-on . romacs-agent-tools--hand-on)
    (records . romacs-agent--drain)
    (refresh . romacs-agent-service--refresh)
    (fill . romacs-agent-log--replay))
  "The parts of a start's work, each with its function.")

(defvar romacs-agent-cost--counter #'romacs-instructions "What reads the instructions run so far.")

(defvar romacs-agent-cost--spent nil
  "While a start is measured, each part's (PART N OWN ALL).")

(defvar romacs-agent-cost--inner 0 "The instructions of the parts run inside the one running.")

(defvar romacs-agent-cost--begun nil "When and at what instruction the start's measure began: (TIME . N).")

(defvar romacs-agent-cost--restored nil "The instructions run as every session was known.")

(defvar romacs-agent-cost--noted nil "Non-nil once the start's line is noted.")

(defconst romacs-agent-cost--longest 180
  "The seconds a start is measured at most: one whose restore ends early, or
waits on a store not read, is measured no longer than this.")

(defconst romacs-agent-cost--settle 10
  "The seconds a start is measured once every session is known: what their
supervisors send as they are attached comes then.")

(defvar romacs-usage-log-file)

(defun romacs-agent-cost--count (part inner all)
  "Count one run of PART that took ALL instructions, INNER in parts inside."
  (let ((spent (or (assq part romacs-agent-cost--spent)
                   (car (push (list part 0 0 0) romacs-agent-cost--spent)))))
    (cl-incf (nth 1 spent))
    (cl-incf (nth 2 spent) (- all inner))
    (cl-incf (nth 3 spent) all)))

(defun romacs-agent-cost--around (part)
  "Advice that counts the runs of PART's function."
  (lambda (function &rest args)
    (let ((from (funcall romacs-agent-cost--counter)) (outer romacs-agent-cost--inner))
      (setq romacs-agent-cost--inner 0)
      (unwind-protect (apply function args)
        (let ((all (- (or (funcall romacs-agent-cost--counter) 0) (or from 0))))
          (romacs-agent-cost--count part romacs-agent-cost--inner all)
          (setq romacs-agent-cost--inner (+ outer all)))))))

(defun romacs-agent-cost--advise (on)
  "Count the parts' runs when ON, else no longer."
  (pcase-dolist (`(,part . ,function) romacs-agent-cost--parts)
    (if on
        (advice-add function :around (romacs-agent-cost--around part) '((name . romacs-agent-cost)))
      (advice-remove function 'romacs-agent-cost))))

(defun romacs-agent-cost-start ()
  "Measure this start's work on the agents, once, where there is a log to
note it in and a counter to read."
  (when (and (not romacs-agent-cost--begun) (not noninteractive)
             (fboundp 'romacs-usage-log-note) (bound-and-true-p romacs-usage-log-file)
             (funcall romacs-agent-cost--counter))
    (setq romacs-agent-cost--begun (cons (float-time) (funcall romacs-agent-cost--counter))
          romacs-agent-cost--spent nil romacs-agent-cost--inner 0)
    (romacs-agent-cost--advise t)
    (run-with-timer romacs-agent-cost--longest nil #'romacs-agent-cost--note)
    (add-hook 'romacs-agent-restored-hook #'romacs-agent-cost--known)))

(defun romacs-agent-cost--known ()
  "Every session is known: what the start cost is noted soon."
  (remove-hook 'romacs-agent-restored-hook #'romacs-agent-cost--known)
  (setq romacs-agent-cost--restored (funcall romacs-agent-cost--counter))
  (run-with-timer romacs-agent-cost--settle nil #'romacs-agent-cost--note))

(defun romacs-agent-cost--note ()
  "Note what the start cost, once, and measure no more."
  (unless romacs-agent-cost--noted
    (setq romacs-agent-cost--noted t)
    (romacs-agent-cost--advise nil)
    (remove-hook 'romacs-agent-restored-hook #'romacs-agent-cost--known)
    (romacs-usage-log-note
     "agent-start"
     :ms (round (* 1000 (- (float-time) (car romacs-agent-cost--begun))))
     :before (cdr romacs-agent-cost--begun) :restored (or romacs-agent-cost--restored :null)
     :end (funcall romacs-agent-cost--counter)
     :parts (vconcat (mapcar (pcase-lambda (`(,part ,n ,own ,all))
                               (list :part (symbol-name part) :n n :own own :all all))
                             (reverse romacs-agent-cost--spent))))))

(provide 'romacs-agent-cost)
;;; romacs-agent-cost.el ends here
