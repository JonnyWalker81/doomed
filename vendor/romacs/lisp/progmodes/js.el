;;; js.el --- Major mode for editing JavaScript  -*- lexical-binding: t -*-

;; Copyright (C) 2008-2026 Free Software Foundation, Inc.

;; Author: Karl Landstrom <karl.landstrom@brgeight.se>
;;         Daniel Colascione <dancol@dancol.org>
;; Maintainer: Daniel Colascione <dancol@dancol.org>
;; Version: 9
;; Date: 2009-07-25
;; Keywords: languages, javascript

;; This file is part of Romacs.

;; Romacs is free software: you can redistribute it and/or modify
;; it under the terms of the GNU General Public License as published by
;; the Free Software Foundation, either version 3 of the License, or
;; (at your option) any later version.

;; Romacs is distributed in the hope that it will be useful,
;; but WITHOUT ANY WARRANTY; without even the implied warranty of
;; MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
;; GNU General Public License for more details.

;; You should have received a copy of the GNU General Public License
;; along with Romacs.  If not, see <https://www.gnu.org/licenses/>.

;;; Tree-sitter language versions
;;
;; js-ts-mode has been tested with the following grammars and version:
;; - tree-sitter-jsdoc: v0.23.2
;; - tree-sitter-javascript: v0.23.1-2-g108b2d4
;;
;; We try our best to make builtin modes work with latest grammar
;; versions, so a more recent grammar has a good chance to work too.
;; Send us a bug report if it doesn't.

;;; Commentary:

;; JavaScript editing on tree-sitter: `js-ts-mode'.  Romacs deleted the
;; regex `js-mode' and `js-jsx-mode'; their names are aliases of
;; `js-ts-mode'.
;;
;; Exported names start with "js-"; private names start with
;; "js--".

;;; Code:

(require 'newcomment)
(require 'imenu)
(require 'json)
(require 'prog-mode)
(require 'treesit)
(require 'c-ts-common) ; For comment indent and filling.
(treesit-declare-unavailable-functions)

(eval-when-compile
  (require 'cl-lib)
  (require 'rx))

;;; Constants

(defun js--regexp-opt-symbol (list)
  "Like `regexp-opt', but surround the result with `\\\\_<' and `\\\\_>'."
  (concat "\\_<" (regexp-opt list t) "\\_>"))

;;; User Customization

(defgroup js nil
  "Customization variables for JavaScript mode."
  :tag "JavaScript"
  :group 'languages)

(defcustom js-indent-level 4
  "Number of spaces for each indentation step in `js-mode'."
  :type 'integer
  :safe 'integerp)

(defcustom js-switch-indent-offset 0
  "Number of additional spaces for indenting the contents of a switch block.
The value must not be negative."
  :type 'integer
  :safe 'integerp
  :version "24.4")

(defcustom js-chain-indent nil
  "Use \"chained\" indentation.
Chained indentation applies when the current line starts with \".\".
If the previous expression also contains a \".\" at the same level,
then the \".\"s will be lined up:

  let x = svg.mumble()
             .chained;"
  :version "26.1"
  :type 'boolean
  :safe 'booleanp)

;;; Syntax table

(defvar js-mode-syntax-table
  (let ((table (make-syntax-table)))
    ;; CC Mode's `c-populate-syntax-table', which alone needed all of
    ;; cc-mode loaded for a js-ts-mode buffer.
    (modify-syntax-entry ?_  "_"      table)
    (modify-syntax-entry ?\\ "\\"     table)
    (dolist (c '(?+ ?- ?= ?% ?< ?> ?& ?|))
      (modify-syntax-entry c "." table))
    (modify-syntax-entry ?\' "\""     table)
    (modify-syntax-entry ?\240 " "    table)
    (modify-syntax-entry ?/  ". 124b" table)
    (modify-syntax-entry ?*  ". 23"   table)
    (modify-syntax-entry ?\n "> b"    table)
    (modify-syntax-entry ?\^m "> b"   table)
    (modify-syntax-entry ?$ "_" table)
    (modify-syntax-entry ?` "\"" table)
    table)
  "Syntax table for `js-mode' and `js-ts-mode'.")

;;; Font Lock

(defconst js--prettify-symbols-alist
  '(("=>" . ?⇒)
    (">=" . ?≥)
    ("<=" . ?≤))
  "Alist of symbol prettifications for JavaScript.")

;; Silence the compiler.
(defvar which-func-imenu-joiner-function)

(defun js--which-func-joiner (parts)
  (mapconcat #'identity parts "."))

;;; Tree sitter integration

(add-to-list
 'treesit-language-source-alist
 '(javascript "https://github.com/tree-sitter/tree-sitter-javascript"
              :commit "108b2d4d17a04356a340aea809e4dd5b801eb40d")
 t)
(add-to-list
 'treesit-language-source-alist
 '(jsdoc "https://github.com/tree-sitter/tree-sitter-jsdoc"
         :commit "b253abf68a73217b7a52c0ec254f4b6a7bb86665")
 t)

(defun js--treesit-font-lock-compatibility-definition-feature ()
  "Font lock helper, to handle different releases of tree-sitter-javascript.
Check if a node type is available, then return the right font lock rules
for \"definition\" feature."
  (if (treesit-query-valid-p 'javascript '((function_expression) @cap))
      ;; Starting from version 0.20.2 of the grammar.
      '((function_expression
         name: (identifier) @font-lock-function-name-face)
        (variable_declarator
         name: (identifier) @font-lock-function-name-face
         value: [(function_expression) (arrow_function)]))
    ;; An older version of the grammar.
    '((function
       name: (identifier) @font-lock-function-name-face)
      (variable_declarator
       name: (identifier) @font-lock-function-name-face
       value: [(function) (arrow_function)]))))

(defun js-jsx--treesit-indent-compatibility-bb1f97b ()
  "Indent rules helper, to handle different releases of tree-sitter-javascript.
Check if a node type is available, then return the right indent rules."
  ;; handle commit bb1f97b
  (if (treesit-query-valid-p 'javascript '((jsx_fragment) @capture))
      `(((match "<" "jsx_fragment") parent 0)
        ((parent-is "jsx_fragment") parent js-indent-level))
    `(((match "<" "jsx_text") parent 0)
      ((parent-is "jsx_text") parent-bol js-indent-level))))

(defun js--treesit-switch-body-helper (_node parent _bol &rest _args)
  "Anchor helper for the switch body..
If \"{\" is on a newline return the PARENT bol plus an offset,
otherwise return the usual `parent-bol' value.  If `js-switch-indent-offset' > 0
this is the offset, otherwise is `js-indent-level'."
  (save-excursion
    (goto-char (treesit-node-start parent))
    (back-to-indentation)
    (if (not (eq ?{ (char-after)))
        (+ (point) js-switch-indent-offset)
      (let ((offset ; offset relative to "{"
             (if (= js-switch-indent-offset 0)
                 js-indent-level
               js-switch-indent-offset))
            (pos ; position relative to the "statement_block"
             (treesit-node-start
              (treesit-node-parent
               parent))))
        (+ pos offset)))))

(defun js--treesit-member-chained-expression-helper (_node parent _bol &rest _args)
  "Anchor helper for member chained expressions.
Returns a position relative to PARENT context and the value of
`js-chain-indent'.
See `js-chain-indent' and `js--chained-expression-p'."
  (let ((parent-start (treesit-node-start parent)))
    (if (not js-chain-indent)
	(if-let* ((ancestor-node
		   (treesit-parent-until
		    parent
		    "variable_declarator")))
	    (treesit-node-start ancestor-node)
	  (save-excursion
	    (goto-char parent-start)
	    (back-to-indentation)
	    (if (eq parent-start (point))
		(+ parent-start js-indent-level)
	      parent-start)))
      (save-excursion
        (goto-char parent-start)
        (let ((pos (search-forward "." (pos-eol) t 1)))
          (if (and pos (> pos 0))
              (- pos 1)
            parent-start))))))

(defun js--treesit-arrow-function-helper (node parent bol &rest args)
  "Anchor helper for arrow_function, return a position based on context.
If and arrow function has a variable_declarator ancestor, returns the
same value of `grand-parent' otherwise return `parent-bol' plus
`js-indent-level'.
PARENT is NODE's parent, BOL is the beginning of non-whitespace
characters of the current line."
  (if-let* ((ancestor-node
	     (treesit-parent-until
	      parent
	      "variable_declarator")))
      (apply (alist-get 'grand-parent treesit-simple-indent-presets)
             node parent bol args)
    (+ (apply (alist-get 'parent-bol treesit-simple-indent-presets)
              node parent bol args)
       js-indent-level)))

(defun js--treesit-indent-rules ()
  "Return tree-sitter indent rules for `js-ts-mode'."
  `((javascript
     ((parent-is "program") parent-bol 0)
     ((node-is "}") standalone-parent 0)
     ((node-is ")") parent-bol 0)
     ((node-is "]") parent-bol 0)
     ((node-is ">") parent-bol 0)
     ((and (parent-is "comment") c-ts-common-looking-at-star)
      c-ts-common-comment-start-after-first-star -1)
     ((parent-is "comment") prev-adaptive-prefix 0)
     ((n-p-gp "identifier" "ternary_expression" "parenthesized_expression")
      parent 0)
     ((parent-is "ternary_expression") parent-bol js-indent-level)
     ((parent-is "sequence_expression") parent 0)
     ((parent-is "member_expression") js--treesit-member-chained-expression-helper 0)
     ((parent-is "named_imports") parent-bol js-indent-level)
     ((parent-is "statement_block") standalone-parent js-indent-level)
     ((parent-is "variable_declarator") parent 0)
     ((parent-is "arguments") parent-bol js-indent-level)
     ((parent-is "array") parent-bol js-indent-level)
     ((parent-is "formal_parameters") parent-bol js-indent-level)
     ((parent-is "template_string") no-indent) ; Don't indent the string contents.
     ((parent-is "template_substitution") parent-bol js-indent-level)
     ((parent-is "object_pattern") parent-bol js-indent-level)
     ((parent-is "object") parent-bol js-indent-level)
     ((parent-is "pair") parent-bol js-indent-level)
     ((parent-is "arrow_function") js--treesit-arrow-function-helper 0)
     ((parent-is "parenthesized_expression") parent-bol js-indent-level)
     ((parent-is "binary_expression") parent-bol js-indent-level)
     ((parent-is "assignment_expression") parent-bol js-indent-level)
     ((parent-is "class_body") parent-bol js-indent-level)
     ;; "{" on the newline, should stay here.
     ((node-is "statement_block") parent-bol 0)
     ((parent-is "switch_statement") parent-bol 0)
     ((parent-is "switch_body") js--treesit-switch-body-helper 0)
     ((parent-is ,(rx "switch_" (or "case" "default"))) parent-bol js-indent-level)
     ((match "while" "do_statement") parent-bol 0)
     ((match "else" "if_statement") parent-bol 0)
     ((parent-is ,(rx (or (seq (or "if" "for" "for_in" "while" "do") "_statement")
                          "else_clause")))
      parent-bol js-indent-level)

     ;; JSX
     ,@(js-jsx--treesit-indent-compatibility-bb1f97b)
     ((node-is "jsx_closing_element") parent 0)
     ((match "jsx_element" "statement") parent js-indent-level)
     ((parent-is "jsx_element") parent js-indent-level)
     ((parent-is "jsx_text") parent-bol js-indent-level)
     ((parent-is "jsx_opening_element") parent js-indent-level)
     ((parent-is "jsx_expression") parent-bol js-indent-level)
     ((match "/" "jsx_self_closing_element") parent 0)
     ((parent-is "jsx_self_closing_element") parent js-indent-level)
     ;; FIXME(Theo): This no-node catch-all should be removed.  When is it needed?
     (no-node parent-bol 0))
    (jsdoc
     ((and (parent-is "document") c-ts-common-looking-at-star)
      c-ts-common-comment-start-after-first-star -1))))

(defvar js--treesit-keywords
  '("as" "async" "await" "break" "case" "catch" "class" "const" "continue"
    "debugger" "default" "delete" "do" "else" "export" "extends" "finally"
    "for" "from" "function" "get" "if" "import" "in" "instanceof" "let" "new"
    "of" "return" "set" "static" "switch" "switch" "target" "throw" "try"
    "typeof" "var" "void" "while" "with" "yield")
  "JavaScript keywords for tree-sitter font-locking.")


;; "using" support was only added in tree-sitter-javascript 0.25.0, in
;; https://github.com/tree-sitter/tree-sitter-javascript/commit/ebdb4f17a4da79a70344a41ae76bb95b2415a653
;; So make it optional
(defvar js--treesit-optional-keywords
  '("using")
  "JavaScript optional keywords for tree-sitter font-locking.")

(defvar js--treesit-operators
  '("=" "+=" "-=" "*=" "/=" "%=" "**=" "<<=" ">>=" ">>>=" "&=" "^="
    "|=" "&&=" "||=" "??=" "==" "!=" "===" "!==" ">" ">=" "<" "<=" "+"
    "-" "*" "/" "%" "++" "--" "**" "&" "|" "^" "~" "<<" ">>" ">>>"
    "&&" "||" "!")
  "JavaScript operators for tree-sitter font-locking.")

(defun js--treesit-font-lock-settings ()
  "Return tree-sitter font-lock settings for `js-ts-mode'."
  (treesit-font-lock-rules

   :language 'javascript
   :feature 'comment
   '([(comment) (hash_bang_line)] @font-lock-comment-face)

   :language 'javascript
   :feature 'constant
   '(((identifier) @font-lock-constant-face
      (:match "\\`[A-Z_][0-9A-Z_]*\\'" @font-lock-constant-face))

     [(true) (false) (null)] @font-lock-constant-face)

   :language 'javascript
   :feature 'keyword
   (treesit-query-with-optional 'javascript
     `([,@js--treesit-keywords] @font-lock-keyword-face
       [(this) (super)] @font-lock-keyword-face)
     `([,@js--treesit-optional-keywords] @font-lock-keyword-face))

   :language 'javascript
   :feature 'string
   '((regex pattern: (regex_pattern)) @font-lock-regexp-face
     (string) @font-lock-string-face)

   :language 'javascript
   :feature 'string-interpolation
   :override t
   '((template_string) @js--fontify-template-string
     (template_substitution ["${" "}"] @font-lock-misc-punctuation-face))

   :language 'javascript
   :feature 'definition
   `(,@(js--treesit-font-lock-compatibility-definition-feature)

     (class
      name: (identifier) @font-lock-type-face)

     (class_declaration
      name: (identifier) @font-lock-type-face)

     (function_declaration
      name: (identifier) @font-lock-function-name-face)

     (method_definition
      name: (property_identifier) @font-lock-function-name-face)

     (formal_parameters
      [(identifier) @font-lock-variable-name-face
       (array_pattern (identifier) @font-lock-variable-name-face)
       (object_pattern (shorthand_property_identifier_pattern) @font-lock-variable-name-face)])

     (variable_declarator
      name: (identifier) @font-lock-variable-name-face)

     (variable_declarator
      name: [(array_pattern (identifier) @font-lock-variable-name-face)
             (object_pattern
              (shorthand_property_identifier_pattern) @font-lock-variable-name-face)])

     ;; full module imports
     (import_clause (identifier) @font-lock-variable-name-face)
     ;; named imports with aliasing
     (import_clause (named_imports (import_specifier
                                    alias: (identifier) @font-lock-variable-name-face)))
     ;; named imports without aliasing
     (import_clause (named_imports (import_specifier
                                    !alias
                                    name: (identifier) @font-lock-variable-name-face)))

     ;; full namespace import (* as alias)
     (import_clause (namespace_import (identifier) @font-lock-variable-name-face)))

   :language 'javascript
   :feature 'assignment
   '((assignment_expression
      left: (_) @js--treesit-fontify-assignment-lhs))

   :language 'javascript
   :feature 'function
   '((call_expression
      function: [(identifier) @font-lock-function-call-face
                 (member_expression
                  property:
                  (property_identifier) @font-lock-function-call-face)]))

   :language 'javascript
   :feature 'jsx
   '((jsx_opening_element name: (_) @font-lock-function-call-face)
     (jsx_closing_element name: (_) @font-lock-function-call-face)
     (jsx_self_closing_element name: (_) @font-lock-function-call-face)
     (jsx_attribute (property_identifier) @font-lock-constant-face))

   :language 'javascript
   :feature 'property
   '(((property_identifier) @font-lock-property-use-face)
     (pair value: (identifier) @font-lock-variable-use-face)
     ((shorthand_property_identifier) @font-lock-property-use-face))

   :language 'javascript
   :feature 'number
   '((number) @font-lock-number-face
     ((identifier) @font-lock-number-face
      (:match "\\`\\(?:NaN\\|Infinity\\)\\'" @font-lock-number-face)))

   :language 'javascript
   :feature 'operator
   `([,@js--treesit-operators] @font-lock-operator-face
     (ternary_expression ["?" ":"] @font-lock-operator-face))

   :language 'javascript
   :feature 'bracket
   '((["(" ")" "[" "]" "{" "}"]) @font-lock-bracket-face)

   :language 'javascript
   :feature 'delimiter
   '((["," "." ";" ":"]) @font-lock-delimiter-face)

   :language 'javascript
   :feature 'escape-sequence
   :override t
   '((escape_sequence) @font-lock-escape-face)

   ;; "document" should be first, to avoid overlap.
   :language 'jsdoc
   :override t
   :feature 'document
   '((document) @font-lock-doc-face)

   :language 'jsdoc
   :override t
   :feature 'keyword
   '((tag_name) @font-lock-doc-markup-face)

   :language 'jsdoc
   :override t
   :feature 'bracket
   '((["{" "}"]) @font-lock-bracket-face)

   :language 'jsdoc
   :override t
   :feature 'property
   '((type) @font-lock-type-face)

   :language 'jsdoc
   :override t
   :feature 'definition
   '((identifier) @font-lock-variable-name-face)))

(defun js--fontify-template-string (node override start end &rest _)
  "Fontify template string but not substitution inside it.
NODE is the template_string node.  START and END mark the region
to be fontified.

OVERRIDE is the override flag described in
`treesit-font-lock-rules'."
  ;; You would have thought that the children of the string node spans
  ;; the whole string.  No, the children of the template_string only
  ;; includes the starting "`", any template_substitution, and the
  ;; closing "`".  That's why we have to track BEG instead of just
  ;; fontifying each child.
  (let ((child (treesit-node-child node 0))
        (font-beg (treesit-node-start node)))
    (while child
      (let ((font-end (if (equal (treesit-node-type child)
                                 "template_substitution")
                          (treesit-node-start child)
                        (treesit-node-end child))))
        (setq font-beg (max start font-beg))
        (when (< font-beg end)
          (treesit-fontify-with-override
           font-beg font-end 'font-lock-string-face override start end)))
      (setq font-beg (treesit-node-end child)
            child (treesit-node-next-sibling child)))))

(defvar js--treesit-lhs-identifier-query
  (when (treesit-available-p)
    (treesit-query-compile 'javascript '((identifier) @id
                                         (property_identifier) @id
                                         (shorthand_property_identifier_pattern) @id)))
  "Query that captures identifier and query_identifier.")

(defun js--treesit-fontify-assignment-lhs (node override start end &rest _)
  "Fontify the lhs NODE of an assignment_expression.
For OVERRIDE, START, END, see `treesit-font-lock-rules'."
  (dolist (node (treesit-query-capture
                 node js--treesit-lhs-identifier-query nil nil t))
    (treesit-fontify-with-override
     (treesit-node-start node) (treesit-node-end node)
     (pcase (treesit-node-type node)
       ("identifier" 'font-lock-variable-use-face)
       ("property_identifier" 'font-lock-property-use-face)
       ("shorthand_property_identifier_pattern" 'font-lock-variable-use-face))
     override start end)))

(defun js--treesit-defun-name (node)
  "Return the defun name of NODE.
Return nil if there is no name or if NODE is not a defun node."
  (treesit-node-text
   (treesit-node-child-by-field-name
    (pcase (treesit-node-type node)
      ((or "lexical_declaration" "variable_declaration" "using_declaration")
       (treesit-search-subtree node "variable_declarator" nil nil 1))
      ((or "function_declaration" "method_definition" "class_declaration")
       node))
    "name")
   t))

(defun js--treesit-valid-imenu-entry (node)
  "Return nil if NODE is a non-top-level lexical/variable declaration."
  (pcase (treesit-node-type node)
    ((or "lexical_declaration" "variable_declaration" "using_declaration")
     (not (treesit-node-top-level
           node (rx bos (or "class_declaration"
                            "method_definition"
                            "function_declaration"
                            "function_expression")
                    eos))))
    (_ t)))

;;; Main Function

;;;###autoload
(define-derived-mode js-base-mode prog-mode "JavaScript"
  "Generic major mode for editing JavaScript.

This mode is intended to be inherited by concrete major modes.
Currently there are `js-mode' and `js-ts-mode'."
  :group 'js
  (setq-local hs-block-start-regexp "\\s(\\|{\\|\"")
  (setq-local hs-block-end-regexp "\\s)\\|}\\|\"")
  (setq-local hs-c-start-regexp "/[*/]"))

(defvar js--treesit-sentence-nodes
  '("import_statement"
    "debugger_statement"
    "expression_statement"
    "if_statement"
    "switch_statement"
    "for_statement"
    "for_in_statement"
    "while_statement"
    "do_statement"
    "try_statement"
    "with_statement"
    "break_statement"
    "continue_statement"
    "return_statement"
    "throw_statement"
    "empty_statement"
    "labeled_statement"
    "variable_declaration"
    "lexical_declaration"
    "using_declaration"
    "jsx_opening_element"
    "jsx_attribute"
    "jsx_closing_element")
  "Nodes that designate sentences in JavaScript.
See `treesit-thing-settings' for more information.")

(defvar js--treesit-sexp-nodes nil
  "Nodes that designate sexps in JavaScript.
See `treesit-thing-settings' for more information.")
(make-obsolete 'js--treesit-sexp-nodes
               "`js--treesit-sexp-nodes' will be removed soon, use `js--treesit-thing-settings' instead." "31.1")

(defvar js--treesit-list-nodes
  '("export_clause"
    "named_imports"
    "statement_block"
    "_for_header"
    "switch_body"
    "parenthesized_expression"
    "object"
    "object_pattern"
    "array"
    "array_pattern"
    "jsx_element"
    "jsx_expression"
    "jsx_self_closing_element"
    "template_string"
    "template_substitution"
    "regex"
    "arguments"
    "class_body"
    "formal_parameters"
    "computed_property_name")
  "Nodes that designate lists in JavaScript.
See `treesit-thing-settings' for more information.")

(defvar js--treesit-jsdoc-beginning-regexp (rx bos "/**")
  "Regular expression matching the beginning of a jsdoc block comment.")

(defvar js--treesit-thing-settings
  `((javascript
     (sexp ,(if js--treesit-sexp-nodes
                (js--regexp-opt-symbol js--treesit-sexp-nodes)
              `(not (or (and named
                             ,(rx bos (or "program" "comment") eos))
                        (and anonymous
                             ,(rx (or "{" "}" "[" "]"
                                      "(" ")" ",")))))))
     (list ,(js--regexp-opt-symbol js--treesit-list-nodes))
     (sentence ,(js--regexp-opt-symbol js--treesit-sentence-nodes))
     (text ,(js--regexp-opt-symbol '("comment"
                                     "string_fragment")))))
  "Settings for `treesit-thing-settings'.")

(defvar js--treesit-font-lock-feature-list
  '(( comment document definition)
    ( keyword string)
    ( assignment constant escape-sequence jsx number
      pattern string-interpolation)
    ( bracket delimiter function operator property))
  "Settings for `treesit-font-lock-feature-list'.")

(defvar js--treesit-simple-imenu-settings
  `(("Class" "\\`class_declaration\\'" nil nil)
    ("Method" "\\`method_definition\\'" nil nil)
    ("Function" "\\`function_declaration\\'" nil nil)
    ("Variable" ,(rx bos (or "lexical_declaration"
                             "variable_declaration"
                             "using_declaration")
                     eos)
     ,#'js--treesit-valid-imenu-entry nil))
  "Settings for `treesit-simple-imenu'.")

(defvar js-ts-mode--outline-predicate
  `(or (and "\\`class\\'" named)
       ,(rx bos (or "class_declaration"
                    "method_definition"
                    "function_declaration"
                    "function_expression")
            eos)))

(defvar js--treesit-defun-type-regexp
  (rx bos (or "class_declaration"
              "method_definition"
              "function_declaration"
              "lexical_declaration"
              "variable_declaration"
              "using_declaration")
      eos)
  "Settings for `treesit-defun-type-regexp'.")

(defvar js--treesit-jsdoc-comment-regexp
  (rx bos (or "comment" "line_comment" "block_comment" "description") eos)
  "Regexp for `c-ts-common--comment-regexp'.")

(defvar-local js--treesit-comment-jsx 'undefined)

(defun js--treesit-comment-setup ()
  (let ((jsx (not (null (treesit-parent-until
                         (treesit-node-at (point)) "jsx")))))
    (unless (eq js--treesit-comment-jsx jsx)
      (setq js--treesit-comment-jsx jsx)
      (cond (jsx (setq-local comment-start "{/* ")
                 (setq-local comment-end " */}"))
            (t (c-ts-common-comment-setup))))))

;;;###autoload
(define-derived-mode js-ts-mode js-base-mode "JavaScript"
  "Major mode for editing JavaScript.

\\<js-ts-mode-map>"
  :group 'js
  :syntax-table js-mode-syntax-table
  ;; `treesit-ready-p' also checks for buffer size.
  (when (and (treesit-ensure-installed 'javascript)
             (treesit-ready-p 'javascript))
    ;; Borrowed from `js-mode'.
    (setq-local prettify-symbols-alist js--prettify-symbols-alist)
    (setq-local parse-sexp-ignore-comments t)
    ;; Which-func.
    (setq-local which-func-imenu-joiner-function #'js--which-func-joiner)
    ;; Comment.
    (c-ts-common-comment-setup)
    (setq-local comment-setup-function #'js--treesit-comment-setup)
    (setq-local comment-multi-line t)

    ;; Electric-indent.
    (setq-local electric-indent-chars
                (append "{}():;,<>/" electric-indent-chars)) ;FIXME: js2-mode adds "[]*".
    (setq-local electric-layout-rules
	        '((?\; . after) (?\{ . after) (?\} . before)))
    (setq-local syntax-propertize-function #'js-ts--syntax-propertize)

    ;; Tree-sitter setup.
    (setq-local treesit-primary-parser (treesit-parser-create 'javascript))

    ;; Indent.
    (setq-local treesit-simple-indent-rules (js--treesit-indent-rules))
    ;; Navigation.
    (setq-local treesit-defun-type-regexp js--treesit-defun-type-regexp)
    (setq-local treesit-defun-name-function #'js--treesit-defun-name)
    (setq-local treesit-thing-settings js--treesit-thing-settings)

    ;; Fontification.
    (setq-local treesit-font-lock-settings (js--treesit-font-lock-settings))
    (setq-local treesit-font-lock-feature-list js--treesit-font-lock-feature-list)

    ;; `treesit-ready-p' also checks for buffer size.
    (when (and (treesit-ensure-installed 'jsdoc)
               (treesit-ready-p 'jsdoc))
      (setq-local treesit-range-settings
                  (treesit-range-rules
                   :embed 'jsdoc
                   :host 'javascript
                   :local t
                   `(((comment) @capture (:match ,js--treesit-jsdoc-beginning-regexp @capture)))))

      (setq c-ts-common--comment-regexp js--treesit-jsdoc-comment-regexp))

    ;; Imenu
    (setq-local treesit-simple-imenu-settings js--treesit-simple-imenu-settings)
    ;; Outline minor mode
    (setq-local treesit-outline-predicate js-ts-mode--outline-predicate)

    (treesit-major-mode-setup)))

(derived-mode-add-parents 'js-ts-mode '(js-mode js-jsx-mode))

;; Romacs deleted the regex JavaScript modes: their names are this mode's,
;; which parses JSX too.
;;;###autoload
(defalias 'js-mode #'js-ts-mode)
;;;###autoload
(defalias 'js-jsx-mode #'js-ts-mode)
(defvaralias 'js-mode-map 'js-ts-mode-map)

;;;###autoload
(when (boundp 'treesit-major-mode-remap-alist)
  (add-to-list 'treesit-major-mode-remap-alist
               '(javascript-mode . js-ts-mode)))

(defvar js-ts--s-p-query
  (when (treesit-available-p)
    (treesit-query-compile 'javascript
                           '(((regex pattern: (regex_pattern) @regexp))
                             ((variable_declarator value: (jsx_element) @jsx))
                             ((assignment_expression right: (jsx_element) @jsx))
                             ((arguments (jsx_element) @jsx))
                             ((parenthesized_expression (jsx_element) @jsx))
                             ((return_statement (jsx_element) @jsx))))))

(defun js-ts--syntax-propertize (beg end)
  (let ((captures (treesit-query-capture 'javascript js-ts--s-p-query beg end)))
    (pcase-dolist (`(,name . ,node) captures)
      (let* ((ns (treesit-node-start node))
             (ne (treesit-node-end node))
             (syntax (pcase-exhaustive name
                       ('regexp
                        (decf ns)
                        (incf ne)
                        (string-to-syntax "\"/"))
                       ('jsx
                        (string-to-syntax "|")))))
        (put-text-property ns (1+ ns) 'syntax-table syntax)
        (put-text-property (1- ne) ne 'syntax-table syntax)))))

;;;###autoload (defalias 'javascript-mode 'js-mode)

(eval-after-load 'folding
  '(when (fboundp 'folding-add-to-marks-list)
     (folding-add-to-marks-list 'js-mode "// {{{" "// }}}" )))

;;;###autoload
(dolist (name (list "node" "nodejs" "gjs" "rhino"))
  (add-to-list 'interpreter-mode-alist (cons name 'js-mode)))

(provide 'js)

;;; js.el ends here
