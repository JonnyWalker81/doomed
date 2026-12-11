;;; lean-toolchain.el --- Where a Lean project is, and the toolchain it pins  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; A Lean project's root, and the toolchain that serves it: elan's, as
;; elan resolves the project's pin (asked without the network, so nothing
;; is downloaded behind a person's or an agent's back), else Lake on
;; `exec-path'.  `lean-mode' starts its server from it, and an agent
;; session started in a Lean project gets Lean's own MCP server from it
;; (`lean-agent-session-extras').

;;; Code:

(require 'seq)

(defconst lean-project-markers '("lakefile.toml" "lakefile.lean" "lean-toolchain")
  "Files whose directory is a Lean project's root.")

(defun lean-project-root (file)
  "The root of the Lean project FILE, a file or directory, is in, an
absolute directory name, or nil.  A dependency's file under
ROOT/.lake/packages/ is ROOT's, whose server builds it; any other is the
nearest directory up holding one of `lean-project-markers'."
  (let ((file (expand-file-name file)))
    (if (string-match "/\\.lake/packages/" file)
        (substring file 0 (1+ (match-beginning 0)))
      (when-let* ((dir (locate-dominating-file
                        file (lambda (dir)
                               (seq-some (lambda (name) (file-exists-p (expand-file-name name dir)))
                                         lean-project-markers)))))
        (file-name-as-directory (expand-file-name dir))))))

(defun lean-lake-project-p (root)
  "Whether ROOT holds a Lake configuration, so `lake serve' serves it."
  (or (file-exists-p (expand-file-name "lakefile.toml" root))
      (file-exists-p (expand-file-name "lakefile.lean" root))))

(defun lean-toolchain--elan ()
  "elan's executable: on `exec-path', else where elan installs itself."
  (or (executable-find "elan")
      (let ((file (expand-file-name "bin/elan" (or (getenv "ELAN_HOME") "~/.elan"))))
        (and (file-executable-p file) file))))

(defun lean-toolchain--elan-state (elan dir)
  "ELAN's state as seen from DIR, a local directory (`elan dump-state'),
parsed, or nil when it gives none.  It is asked without the network:
nothing is installed."
  (let ((default-directory (file-name-as-directory dir)))
    (with-temp-buffer
      (when (eq 0 (call-process elan nil '(t nil) nil "dump-state" "--no-net"))
        (goto-char (point-min))
        (ignore-errors (json-parse-buffer :object-type 'alist :null-object nil :false-object nil))))))

(defun lean-toolchain--from-state (state)
  "The toolchain elan's STATE resolves: (:status ready :name NAME :bin DIR)
when it is installed, DIR its programs' directory, else (:status missing
:name NAME), NAME nil when elan resolves none."
  (let-alist (alist-get 'toolchains state)
    (let* ((name (or (alist-get 'Ok .resolved_active.live) .resolved_active.cached))
           (installed (and name (seq-find (lambda (toolchain) (equal (alist-get 'resolved_name toolchain) name))
                                          .installed))))
      (if installed
          (list :status 'ready :name name :bin (expand-file-name "bin" (alist-get 'path installed)))
        (list :status 'missing :name name)))))

(defun lean-toolchain (dir)
  "The Lean toolchain serving DIR, a local directory, as a plist.
:status is `ready' when one can serve: :bin its programs' directory, nil
for those on `exec-path' when there is no elan, and :name the toolchain
elan resolved.  It is `missing' when elan resolves the :name of one not
installed, `unresolved' when elan cannot say, and `none' when neither
elan nor Lake is found.  With elan, no program on `exec-path' is used:
those are its proxies, which download a toolchain they lack."
  (let ((elan (lean-toolchain--elan)))
    (if (not elan)
        (list :status (if (executable-find "lake") 'ready 'none))
      (if-let* ((state (lean-toolchain--elan-state elan dir)))
          (lean-toolchain--from-state state)
        (list :status 'unresolved)))))

(defun lean-toolchain-program (toolchain name)
  "The program NAME of TOOLCHAIN (`lean-toolchain') when it is ready and
has one, else nil."
  (when (eq (plist-get toolchain :status) 'ready)
    (if-let* ((bin (plist-get toolchain :bin)))
        (let ((file (expand-file-name name bin)))
          (and (file-executable-p file) file))
      (executable-find name))))

(defun lean-toolchain-problem (toolchain)
  "What a person is told when TOOLCHAIN (`lean-toolchain') cannot serve
Lean, or nil when it can."
  (let ((name (plist-get toolchain :name)))
    (pcase (plist-get toolchain :status)
      ('none "Lean: no toolchain found.  Install elan (https://github.com/leanprover/elan), then visit the file again")
      ('missing
       (if name
           (format "Lean: this project pins %s, which is not installed.  Run `elan toolchain install %s', then visit the file again"
                   name name)
         "Lean: elan selects no toolchain here.  Run `elan default stable', then visit the file again"))
      ('unresolved "Lean: elan cannot say which toolchain serves this project (`elan dump-state --no-net' failed).  Check its lean-toolchain file, or run `elan self update'"))))

;;; Agents

(defun lean-agent--note (root toolchain beam)
  "What an agent in the Lean project at ROOT is told: how to use BEAM,
TOOLCHAIN's Lean MCP server, or, with no BEAM, why there is none and what
to use instead."
  (let ((name (plist-get toolchain :name)))
    (pcase (plist-get toolchain :status)
      ((guard beam) (format "%s is a Lean project.  Lean's own MCP server is attached as `lean-beam': pass it {\"workspace\":{\"root\":%S}}.  lean_todo lists the file's sorries with their goals, lean_run_at tries a tactic without saving, and lean_sync checks the saved file."
                            root root))
      ('none (format "%s is a Lean project, but no Lean toolchain is installed: install elan (https://github.com/leanprover/elan) for `lake' and `lean'."
                     root))
      ('missing (if name
                    (format "%s is a Lean project pinned to %s, which is not installed: `elan toolchain install %s' installs it; once it is, check proofs with `lake build'."
                            root name name)
                  (format "%s is a Lean project, but elan selects no toolchain for it: `elan default stable' installs one; once it is, check proofs with `lake build'."
                          root)))
      ('unresolved (format "%s is a Lean project, but elan cannot say which toolchain serves it: check its lean-toolchain file."
                           root))
      (_ (format "%s is a Lean project pinned to %s, whose toolchain has no Lean MCP server (lean-beam-mcp): check proofs with `lake build' and `lake env lean FILE'."
                 root (or name "the Lean on PATH"))))))

;;;###autoload
(defun lean-agent-session-extras (dir)
  "What an agent session started in DIR gets when DIR is in a Lean
project, for `romacs-agent-directory-functions': Lean's own MCP server,
the lean-beam-mcp of the toolchain the project pins, and a note on its
use; or, when that toolchain has none, a note saying why and what to use
instead."
  (when-let* ((root (and (file-directory-p dir) (lean-project-root dir))))
    (let* ((toolchain (lean-toolchain root))
           (beam (lean-toolchain-program toolchain "lean-beam-mcp"))
           (note (lean-agent--note (directory-file-name root) toolchain beam)))
      (if beam
          (list :mcp-servers (list (list "lean-beam" :command beam)) :note note)
        (list :note note)))))

;;;###autoload (add-hook 'romacs-agent-directory-functions #'lean-agent-session-extras)

(provide 'lean-toolchain)
;;; lean-toolchain.el ends here
