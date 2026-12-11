;;; romacs-menus-prefixes.el --- Curated menus for built-in prefixes  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Label and group commands on the existing prefix keymaps.  The mode
;; menu loads these annotations when a built-in prefix is first shown.

;;; Code:

(require 'keymap-popup)
(require 'tab-bar)
(require 'project)
(require 'vc-hooks)
(require 'window)
(require 'register)
(require 'hi-lock)
(require 'isearch)

(defvaralias 'romacs-menus-ctl-x-map 'ctl-x-map
  "Curated menu on the workspace prefix keymap.")
(keymap-popup-annotate ctl-x-map
  :description "Workspace"
  :group "Files"
  find-file "Find file"
  save-buffer "Save buffer"
  save-some-buffers "Save modified buffers"
  write-file "Save as"
  dired "Open directory"
  insert-file "Insert file"
  :group "Buffers"
  switch-to-buffer "Switch buffer"
  list-buffers "List buffers"
  kill-buffer "Kill buffer"
  previous-buffer "Previous buffer"
  next-buffer "Next buffer"
  read-only-mode "Toggle read only"
  :group "Windows"
  other-window "Switch window"
  delete-window "Close window"
  delete-other-windows "Only window"
  split-window-below "Split below"
  split-window-right "Split right"
  balance-windows "Balance windows"
  :row
  :group "Code & Frames"
  "p" ("Project" :keymap project-prefix-map)
  "v" ("VC" :keymap vc-prefix-map)
  "4" ("Other window" :keymap ctl-x-4-map)
  "5" ("Frames" :keymap ctl-x-5-map)
  :group "Layout & Scope"
  "W" ("Window layout" :keymap window-prefix-map)
  "t" ("Tabs" :keymap tab-prefix-map)
  "r" ("Registers" :keymap ctl-x-r-map)
  "n" ("Narrow" :keymap narrow-map)
  "x" ("Buffer" :keymap ctl-x-x-map)
  :group "Edit & Macros"
  undo "Undo edit"
  repeat "Repeat command"
  exchange-point-and-mark "Swap point and mark"
  kmacro-start-macro "Start macro"
  kmacro-end-macro "End macro"
  kmacro-end-and-call-macro "Run last macro")

(defvaralias 'romacs-menus-help-map 'help-map
  "Curated menu on the help prefix keymap.")
(keymap-popup-annotate help-map
  :description "Help"
  :group "Describe"
  describe-key "Describe key"
  describe-function "Describe function"
  describe-variable "Describe variable"
  describe-symbol "Describe symbol"
  describe-mode "Describe mode"
  describe-bindings "List bindings"
  :group "Docs & Info"
  info "Open Info"
  info-emacs-manual "Emacs manual"
  help-with-tutorial "Emacs tutorial"
  info-display-manual "Choose manual"
  Info-goto-emacs-command-node "Command in manual"
  Info-goto-emacs-key-command-node "Key in manual"
  :group "Search & Apropos"
  apropos-command "Search commands"
  apropos-user-option "Search options"
  apropos-documentation "Search documentation"
  where-is "Find command keys"
  info-lookup-symbol "Look up symbol"
  finder-by-keyword "Browse package topics"
  :group "View & Inspect"
  view-echo-area-messages "Recent messages"
  view-lossage "Recent input"
  view-emacs-news "Emacs news"
  describe-package "Inspect package"
  describe-input-method "Inspect input method"
  describe-coding-system "Inspect coding system")

(defvaralias 'romacs-menus-project-map 'project-prefix-map
  "Curated menu on the project prefix keymap.")
(keymap-popup-annotate project-prefix-map
  :description "Project"
  :group "Files & Find"
  project-find-file "Find file"
  project-find-dir "Find directory"
  project-dired "Open project directory"
  project-switch-project "Switch project"
  :group "Buffers & Shells"
  project-switch-to-buffer "Switch buffer"
  project-list-buffers "List buffers"
  project-kill-buffers "Kill project buffers"
  project-shell "Open project shell"
  project-eshell "Open project Eshell"
  :row
  :group "Search & Replace"
  project-find-regexp "Search project"
  project-or-external-find-regexp "Search external files"
  project-query-replace-regexp "Replace in project"
  :group "Run & VC"
  project-compile "Compile project"
  project-shell-command "Run shell command"
  project-async-shell-command "Run command asynchronously"
  project-vc-dir "Project VC status")

(defvaralias 'romacs-menus-vc-map 'vc-prefix-map
  "Curated menu on the version control prefix keymap.")
(keymap-popup-annotate vc-prefix-map
  :description "Version control"
  :group "Status & Diff"
  vc-status-or-dir "Show status"
  vc-diff "Show diff"
  vc-change-root-diff "Show repository diff"
  vc-review "Review changes"
  :group "History & Annotate"
  vc-log-graph-file "File history"
  vc-log-graph-repository "Repository history"
  vc-log-graph-search "Search history"
  vc-blame "Blame lines"
  vc-region-history-view "Selection history"
  :row
  :group "Commit & Sync"
  vc-next-action "Next VC action"
  vc-register "Register file"
  vc-update "Update checkout"
  vc-push "Push commits"
  vc-revert "Revert changes"
  :group "Branches & Tags"
  vc-create-branch "Create branch"
  vc-switch-branch "Switch branch"
  vc-merge "Merge branch"
  vc-create-tag "Create tag"
  vc-retrieve-tag "Retrieve tag")

(defvaralias 'romacs-menus-register-map 'ctl-x-r-map
  "Curated menu on the register prefix keymap.")
(keymap-popup-annotate ctl-x-r-map
  :description "Registers and bookmarks"
  :group "Registers"
  point-to-register "Store position"
  jump-to-register "Jump to register"
  copy-to-register "Store text"
  insert-register "Insert register"
  window-configuration-to-register "Store window layout"
  :group "Bookmarks"
  bookmark-set "Set bookmark"
  bookmark-jump "Jump to bookmark"
  bookmark-bmenu-list "List bookmarks"
  :row
  :group "Rectangles"
  kill-rectangle "Kill rectangle"
  yank-rectangle "Yank rectangle"
  open-rectangle "Open rectangle"
  clear-rectangle "Clear rectangle"
  string-rectangle "Replace rectangle text"
  copy-rectangle-to-register "Store rectangle"
  :group "Numbers"
  number-to-register "Store number"
  increment-register "Increment register"
  rectangle-number-lines "Number rectangle lines")

(defvaralias 'romacs-menus-window-map 'window-prefix-map
  "Curated menu on the window layout prefix keymap.")
(keymap-popup-annotate window-prefix-map
  :description "Window layout"
  :group "Layout & Switch"
  split-root-window-below "Split root below"
  split-root-window-right "Split root right"
  window-layout-transpose "Transpose layout"
  rotate-windows "Rotate windows"
  window-toggle-side-windows "Toggle side windows"
  quit-window "Quit window"
  :group "Resize & Balance"
  fit-window-to-buffer "Fit to buffer"
  :group "Dedicated & Tear-off"
  toggle-window-dedicated "Toggle dedication"
  tab-window-detach "Move to tab")

(defvaralias 'romacs-menus-tab-map 'tab-prefix-map
  "Curated menu on the tab prefix keymap.")
(keymap-popup-annotate tab-prefix-map
  :description "Tabs"
  :group "Switch & Open"
  tab-switch "Choose tab"
  tab-next "Next tab"
  tab-previous "Previous tab"
  tab-new "New tab"
  find-file-other-tab "Find file in tab"
  switch-to-buffer-other-tab "Open buffer in tab"
  :group "Manage"
  tab-close "Close tab"
  tab-close-other "Close other tabs"
  tab-undo "Reopen closed tab"
  tab-rename "Rename tab"
  tab-move "Move tab"
  tab-duplicate "Duplicate tab"
  :group "Detach & Groups"
  tab-detach "Move to frame"
  tab-group "Group tab")

(defvaralias 'romacs-menus-other-window-map 'ctl-x-4-map
  "Curated menu on the other-window prefix keymap.")
(keymap-popup-annotate ctl-x-4-map
  :description "Other window"
  :group "Files & Buffers"
  find-file-other-window "Find file"
  find-file-read-only-other-window "Find read only"
  switch-to-buffer-other-window "Switch buffer"
  display-buffer "Display buffer"
  dired-other-window "Open directory"
  kill-buffer-and-window "Kill buffer and window"
  :group "Navigate & Lookup"
  other-window-prefix "Next command elsewhere"
  same-window-prefix "Next command here"
  xref-find-definitions-other-window "Find definition"
  dired-jump-other-window "Jump to directory")

(defvaralias 'romacs-menus-frame-map 'ctl-x-5-map
  "Curated menu on the frame prefix keymap.")
(keymap-popup-annotate ctl-x-5-map
  :description "Frames"
  :group "Frames"
  make-frame-command "New frame"
  other-frame "Switch frame"
  delete-frame "Delete frame"
  delete-other-frames "Only frame"
  undelete-frame "Restore frame"
  clone-frame "Clone frame"
  :group "Files & Buffers"
  find-file-other-frame "Find file"
  find-file-read-only-other-frame "Find read only"
  switch-to-buffer-other-frame "Switch buffer"
  display-buffer-other-frame "Display buffer"
  dired-other-frame "Open directory"
  xref-find-definitions-other-frame "Find definition")

(defvaralias 'romacs-menus-narrow-map 'narrow-map
  "Curated menu on the narrowing prefix keymap.")
(keymap-popup-annotate narrow-map
  :description "Narrowing"
  :group "Narrow"
  narrow-to-region "Narrow to region"
  narrow-to-defun "Narrow to function"
  narrow-to-page "Narrow to page"
  :group "Widen"
  widen "Widen buffer")

(defvaralias 'romacs-menus-buffer-map 'ctl-x-x-map
  "Curated menu on the buffer action prefix keymap.")
(keymap-popup-annotate ctl-x-x-map
  :description "Buffer actions"
  :group "Buffer state"
  revert-buffer-quick "Revert buffer"
  toggle-truncate-lines "Toggle line truncation"
  font-lock-update "Refresh highlighting"
  insert-buffer "Insert buffer contents"
  :group "Rename & Clone"
  rename-buffer "Rename buffer"
  rename-uniquely "Choose unique name"
  clone-buffer "Clone buffer")

(defvaralias 'romacs-menus-search-map 'search-map
  "Curated menu on the search prefix keymap.")
(keymap-popup-annotate search-map
  :description "Search"
  :group "Search"
  isearch-forward-word "Search for word"
  isearch-forward-symbol "Search for symbol"
  isearch-forward-symbol-at-point "Search current symbol"
  :group "Highlight"
  highlight-regexp "Highlight regexp"
  highlight-phrase "Highlight phrase"
  highlight-lines-matching-regexp "Highlight matching lines"
  highlight-symbol-at-point "Highlight current symbol"
  unhighlight-regexp "Remove highlighting"
  :group "Occur & Isearch"
  occur "List matching lines"
  isearch-forward-thing-at-point "Search at point")

(defvaralias 'romacs-menus-goto-map 'goto-map
  "Curated menu on the navigation prefix keymap.")
(keymap-popup-annotate goto-map
  :description "Go to"
  :group "Navigate"
  goto-line "Go to line"
  goto-char "Go to character"
  move-to-column "Go to column"
  :group "Errors & Symbols"
  next-error "Next error"
  previous-error "Previous error"
  imenu "Jump to symbol")

(provide 'romacs-menus-prefixes)
;;; romacs-menus-prefixes.el ends here
