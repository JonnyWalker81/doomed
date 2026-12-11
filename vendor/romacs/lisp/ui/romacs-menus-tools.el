;;; romacs-menus-tools.el --- Curated menus for built-in tools  -*- lexical-binding: t -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Menus loaded on demand by `romacs-mode-menu' for built-in tools.

;;; Code:

(require 'keymap-popup)
(require 'dired)
(require 'ibuffer)
(require 'ibuf-ext)
(require 'diff-mode)
(require 'compile)
(require 'grep)
(require 'replace)
(require 'help-mode)
(require 'info)
(require 'esh-mode)
(require 'comint)
(require 'log-edit)
(require 'vc-dir)

(declare-function eshell-previous-input "em-hist" (arg))
(declare-function eshell-next-input "em-hist" (arg))
(declare-function eshell-isearch-backward-regexp "em-hist" (&optional invert))
(declare-function eshell-list-history "em-hist" ())
(declare-function eshell-next-prompt "em-prompt" (&optional n))
(declare-function eshell-previous-prompt "em-prompt" (&optional n))
(declare-function eshell-interrupt-process "esh-proc" ())
(declare-function eshell-kill-process "esh-proc" ())

;; Popup annotations resolve keys, so expose Dired's read-only remap here.
(defvar-keymap romacs-menus-dired-map
  :doc "Curated Dired menu with an explicit binding for the WDired action."
  :parent dired-mode-map
  "C-x C-q" #'dired-toggle-read-only)

(keymap-popup-annotate romacs-menus-dired-map
  :description "Dired"
  :exit-key "C-g"
  :group "Navigate & Open"
  dired-find-file "Open file"
  dired-find-file-other-window "Open other window"
  dired-up-directory "Open parent directory"
  dired-goto-file "Jump to file"
  :group "Mark & Flag"
  dired-mark "Mark file"
  dired-unmark "Unmark file"
  dired-mark-files-regexp "Mark matching files"
  dired-flag-file-deletion "Flag for deletion"
  :group "File Operations"
  dired-do-copy "Copy marked files"
  dired-do-rename "Rename marked files"
  dired-do-flagged-delete "Delete flagged files"
  dired-create-directory "Create directory"
  :row
  :group "View & Sort"
  dired-hide-details-mode "Toggle file details"
  dired-sort-toggle-or-edit "Change sort order"
  revert-buffer "Refresh listing"
  :group "Subdirs & WDired"
  dired-maybe-insert-subdir "Insert subdirectory"
  dired-hide-subdir "Toggle subdirectory"
  dired-toggle-read-only "Edit file names"
  :group "Shell & Diff"
  dired-do-shell-command "Run shell command"
  dired-do-async-shell-command "Run async command"
  dired-diff "Diff file")

(keymap-popup-annotate ibuffer-mode-map
  :description "Ibuffer"
  :exit-key "C-g"
  :group "Mark & Filter"
  ibuffer-mark-forward "Mark buffer"
  ibuffer-unmark-forward "Unmark buffer"
  ibuffer-filter-by-mode "Filter by mode"
  ibuffer-pop-filter "Remove last filter"
  :group "Buffer Actions"
  ibuffer-do-save "Save marked buffers"
  ibuffer-do-delete "Kill marked buffers"
  ibuffer-do-revert "Revert marked buffers"
  :group "Sort & Group"
  ibuffer-do-sort-by-alphabetic "Sort by name"
  ibuffer-do-sort-by-recency "Sort by recency"
  ibuffer-jump-to-filter-group "Jump to group"
  :group "Navigate"
  ibuffer-visit-buffer "Visit buffer"
  ibuffer-visit-buffer-other-window "Visit other window"
  ibuffer-jump-to-buffer "Jump to buffer"
  ibuffer-update "Refresh buffer list")
(defvaralias 'romacs-menus-ibuffer-map 'ibuffer-mode-map
  "Curated menu on the Ibuffer keymap.")

(keymap-popup-annotate diff-mode-map
  :description "Diff"
  :exit-key "C-g"
  :group "Hunks & Files"
  diff-hunk-next "Next hunk"
  diff-hunk-prev "Previous hunk"
  diff-file-next "Next file"
  diff-file-prev "Previous file"
  :group "Apply & Revert"
  diff-test-hunk "Test hunk"
  diff-apply-hunk "Apply hunk"
  diff-revert-and-kill-hunk "Revert and remove hunk"
  diff-apply-buffer "Apply all hunks"
  :group "Edit & Refine"
  diff-split-hunk "Split hunk"
  diff-refine-hunk "Highlight finer changes"
  diff-ignore-whitespace-hunk "Ignore whitespace changes"
  :group "View"
  diff-goto-source "Jump to source"
  diff-restrict-view "Narrow to hunk"
  diff-ediff-patch "Open in Ediff")
(defvaralias 'romacs-menus-diff-map 'diff-mode-map
  "Curated menu on the Diff keymap.")

(keymap-popup-annotate compilation-mode-map
  :description "Compilation"
  :exit-key "C-g"
  :group "Errors & Jump"
  compilation-next-error "Next diagnostic"
  compilation-previous-error "Previous diagnostic"
  compile-goto-error "Jump to source"
  compilation-display-error "Preview source"
  :group "Recompile & Stop"
  recompile ("Run compilation again" :c-u "Edit compile command")
  kill-compilation "Stop compilation"
  :group "Filter & View"
  next-error-follow-minor-mode "Toggle source following"
  compilation-next-file "Next diagnostic file"
  compilation-previous-file "Previous diagnostic file"
  scroll-up-command "Scroll output forward")
(defvaralias 'romacs-menus-compilation-map 'compilation-mode-map
  "Curated menu on the Compilation keymap.")

(keymap-popup-annotate grep-mode-map
  :description "Grep"
  :exit-key "C-g"
  :group "Matches & Jump"
  compilation-next-error "Next match"
  compilation-previous-error "Previous match"
  compile-goto-error "Jump to match"
  compilation-display-error "Preview match"
  :group "Search & Rerun"
  recompile ("Run search again" :c-u "Edit search command")
  kill-compilation "Stop search"
  :group "View"
  compilation-next-file "Next matching file"
  compilation-previous-file "Previous matching file"
  next-error-follow-minor-mode "Toggle source following"
  grep-change-to-grep-edit-mode "Edit matching lines")
(defvaralias 'romacs-menus-grep-map 'grep-mode-map
  "Curated menu on the Grep keymap.")

(keymap-popup-annotate occur-mode-map
  :description "Occur"
  :exit-key "C-g"
  :group "Matches & Jump"
  occur-next "Next match"
  occur-prev "Previous match"
  occur-mode-goto-occurrence "Jump to match"
  occur-mode-goto-occurrence-other-window "Jump in other window"
  :group "Edit & Rerun"
  occur-edit-mode "Edit matching lines"
  revert-buffer "Refresh matches")
(defvaralias 'romacs-menus-occur-map 'occur-mode-map
  "Curated menu on the Occur keymap.")

(keymap-popup-annotate help-mode-map
  :description "Help"
  :exit-key "C-g"
  :group "Navigate & History"
  help-goto-next-page "Next help page"
  help-goto-previous-page "Previous help page"
  help-go-back "Go back"
  help-go-forward "Go forward"
  :group "Source & Links"
  help-view-source "View source"
  help-follow-symbol "Describe symbol"
  help-goto-info "Open Info manual"
  forward-button "Next link"
  :group "View"
  scroll-up-command "Scroll help forward"
  scroll-down-command "Scroll help backward"
  help-customize "Customize this option")
(defvaralias 'romacs-menus-help-mode-map 'help-mode-map
  "Curated menu on the Help keymap.")

(keymap-popup-annotate Info-mode-map
  :description "Info"
  :exit-key "C-g"
  :group "Navigate & Nodes"
  Info-next "Next node"
  Info-prev "Previous node"
  Info-up "Parent node"
  Info-goto-node "Find node"
  :group "History & TOC"
  Info-history-back "Go back"
  Info-history-forward "Go forward"
  Info-history "Show node history"
  Info-toc "Show table of contents"
  :group "Search & Index"
  Info-search "Search manual"
  Info-index "Search index"
  Info-index-next "Next index match")
(defvaralias 'romacs-menus-info-map 'Info-mode-map
  "Curated menu on the Info keymap.")

(keymap-popup-define romacs-menus-eshell-map
  "Popup for commands from Eshell and its history, prompt, and process maps."
  :description "Eshell"
  :exit-key "C-g"
  :popup-key "?"
  :group "History"
  "C-<up>" ("Previous input" eshell-previous-input)
  "C-<down>" ("Next input" eshell-next-input)
  "M-r" ("Search input history" eshell-isearch-backward-regexp)
  "C-c C-l" ("List input history" eshell-list-history)
  :group "Prompts & Process"
  "C-c C-n" ("Next prompt" eshell-next-prompt)
  "C-c C-p" ("Previous prompt" eshell-previous-prompt)
  "C-c C-c" ("Interrupt process" eshell-interrupt-process)
  "C-c C-k" ("Kill process" eshell-kill-process)
  :group "Output & Clear"
  "C-c C-r" ("Show last output" eshell-show-output)
  "C-c C-o" ("Delete last output" eshell-delete-output)
  "C-c C-t" ("Truncate buffer" eshell-truncate-buffer))

(keymap-popup-annotate comint-mode-map
  :description "Shell Interaction"
  :exit-key "C-g"
  :group "History"
  comint-previous-input "Previous input"
  comint-next-input "Next input"
  comint-history-isearch-backward-regexp "Search input history"
  comint-dynamic-list-input-ring "List input history"
  :group "Process Signals"
  comint-interrupt-subjob "Interrupt process"
  comint-stop-subjob "Suspend process"
  comint-quit-subjob "Send quit signal"
  comint-send-eof "Send end of file"
  :group "Output & Prompts"
  comint-show-output "Show last output"
  comint-clear-buffer "Clear buffer"
  comint-next-prompt "Next prompt"
  comint-previous-prompt "Previous prompt")
(defvaralias 'romacs-menus-comint-map 'comint-mode-map
  "Curated menu on the Comint keymap.")

(keymap-popup-annotate log-edit-mode-map
  :description "Commit Message"
  :exit-key "C-g"
  :group "Commit & Abort"
  log-edit-done "Finish commit"
  log-edit-kill-buffer "Abort commit"
  :group "Files & Diff"
  log-edit-show-files "Show changed files"
  log-edit-show-diff "Show pending diff"
  :group "History & Help"
  log-edit-previous-comment "Previous commit message"
  log-edit-next-comment "Next commit message"
  log-edit-comment-search-backward "Search commit messages"
  log-edit-mode-help "Show editing help")
(defvaralias 'romacs-menus-log-edit-map 'log-edit-mode-map
  "Curated menu on the Log Edit keymap.")

(keymap-popup-annotate vc-dir-mode-map
  :description "Version Control"
  :exit-key "C-g"
  :group "Mark & State"
  vc-dir-mark "Mark file"
  vc-dir-unmark "Unmark file"
  vc-register "Register file"
  vc-revert "Revert file changes"
  :group "Diff & Log"
  vc-diff "Show file diff"
  vc-root-diff "Show repository diff"
  vc-print-log "Show file history"
  vc-print-root-log "Show repository history"
  :group "Commit & Sync"
  vc-next-action "Commit or register"
  vc-pull "Pull from remote"
  vc-push "Push to remote"
  :group "View"
  vc-dir-find-file "Open file"
  vc-dir-next-directory "Next directory"
  vc-dir-hide-up-to-date "Hide unchanged files"
  revert-buffer "Refresh file status")
(defvaralias 'romacs-menus-vc-dir-map 'vc-dir-mode-map
  "Curated menu on the VC Dir keymap.")

(provide 'romacs-menus-tools)
;;; romacs-menus-tools.el ends here
