//! treesit.c's primitives against pinned GNU on the same grammars: node
//! traversal and positions, query capture order, predicates and their
//! errors, load errors, printing, `equal' and hashing of nodes, edits,
//! narrowing, ranges, notifiers and searches. The cases run on the system
//! C grammar; given ROMACS_TREESIT_GRAMMARS, a private directory holding
//! copies of the json, python and rust grammars (never a user's
//! directory), the cases on those run too.
use romacs_vm::Vm;
#[path = "support/gnu_lisp.rs"]
mod gnu_lisp;
#[path = "support/own_test.rs"]
mod own_test;
use gnu_lisp::gnu_lisp;
#[path = "treesit/twin_ranges.rs"]
mod twin_ranges;

/// One expression per line, on the system C grammar both editors find by
/// GNU's default search (a bare library name), with `user-emacs-directory'
/// bound to a directory that does not exist.
const SYSTEM_CASES: &str = r###"
(with-temp-buffer (insert "int a[] = {1, 22, 333};\nstruct s { int x; };\nchar *p = \"é\";\n") (let* ((p (treesit-parser-create 'c)) (root (treesit-parser-root-node p)) (decl (treesit-node-child root 0)) (init (treesit-node-child-by-field-name (treesit-node-child-by-field-name decl "declarator") "value"))) (list (treesit-node-type root) (treesit-node-start decl) (treesit-node-end decl) (treesit-node-child-count root) (treesit-node-child-count init) (treesit-node-child-count init t) (treesit-node-type (treesit-node-child init -1)) (treesit-node-type (treesit-node-child init 1 t)) (treesit-node-string decl) (prin1-to-string (treesit-node-child init 0)) (prin1-to-string (treesit-node-child init 1 t)) (prin1-to-string p) (type-of p) (type-of root) (treesit-node-check root 'named) (treesit-node-check (treesit-node-child init 0) 'named) (treesit-node-check root 'has-error) (treesit-node-check root 'live) (condition-case e (treesit-node-check root 'has-changes) (error e)) (treesit-node-type (treesit-node-parent init)) (treesit-node-field-name-for-child decl 0) (treesit-node-field-name-for-child decl -2) (treesit-node-type (treesit-node-next-sibling decl t)) (treesit-node-type (treesit-node-prev-sibling (treesit-node-child init 1))) (treesit-node-type (treesit-node-first-child-for-pos init 13 t)) (treesit-node-type (treesit-node-descendant-for-range root 14 15 t)) (treesit-node-eq (treesit-node-child init 1) (treesit-node-child init 1)) (eq (treesit-node-child init 1) (treesit-node-child init 1)) (equal (treesit-node-child init 1) (treesit-node-child init 1)) (equal (treesit-node-child init 1) (treesit-node-child init 2)) (treesit-node-start (treesit-node-child (treesit-node-child root 2) -2)) (treesit-node-end root) (treesit-subtree-stat root))))
(with-temp-buffer (insert "int a[] = {1, 22, 333};") (let* ((p (treesit-parser-create 'c)) (root (treesit-parser-root-node p))) (list (treesit-query-capture root "(number_literal) @n") (treesit-query-capture root '((number_literal) @n) nil nil t) (treesit-query-capture root '((number_literal) @n) 15 17) (treesit-query-capture root '((initializer_list (number_literal) @a (number_literal) @b)) nil nil nil t) (treesit-query-capture root "((number_literal) @n (#match? \"[23]\" @n))" nil nil t) (treesit-query-capture root "((number_literal) @n (#match? @n \"^2\"))" nil nil t) (treesit-query-capture root "((number_literal) @n (#eq? @n \"333\"))" nil nil t) (treesit-query-capture root '(((number_literal) @n) (:equal "1" @n)) nil nil t) (treesit-query-capture 'c "(initializer_list) @a" nil nil t) (treesit-query-capture p "(initializer_list) @a" nil nil t) (treesit-query-capture root "(number_literal) @n" 1 1) (treesit-query-capture root "(number_literal) @n" 1 nil))))
(with-temp-buffer (insert "int a[] = {{1}, 2};") (let ((root (treesit-parser-root-node (treesit-parser-create 'c)))) (treesit-query-capture root "(initializer_list (_) @outer) @n (number_literal) @a" nil nil t)))
(with-temp-buffer (insert "int a[] = {1, 2};") (let ((root (treesit-parser-root-node (treesit-parser-create 'c)))) (list (condition-case e (treesit-query-capture root "((number_literal) @n (#foo? @n))") (error e)) (condition-case e (treesit-query-capture root "((number_literal) @n (#match? @n))") (error e)) (condition-case e (treesit-query-capture root "((number_literal) @n (#match? @n @n))") (error e)) (condition-case e (treesit-query-capture root "((number_literal) @n (#eq? @n))") (error e)) (condition-case e (treesit-query-capture root "((number_literal) @n (#pred? f))") (error e)) (condition-case e (treesit-query-capture root "((number_literal) @n (#eq? @m \"1\"))") (error e)) (condition-case e (treesit-query-capture root "((number_literal) @n (#match? \"\\\\(\" @n))") (error e)) (condition-case e (treesit-query-capture root "(number_literal @n") (error e)) (condition-case e (treesit-query-capture root "(bogus) @n") (error e)) (condition-case e (treesit-query-capture root '((bogus) @n)) (error e)) (condition-case e (treesit-query-capture root 1) (error e)) (condition-case e (treesit-query-capture 1 "(number_literal) @n") (error e)))))
(with-temp-buffer (insert "int a[] = {1, 22, 333};") (let ((root (treesit-parser-root-node (treesit-parser-create 'c)))) (defvar treesit-test-seen nil) (setq treesit-test-seen nil) (defalias 'treesit-test-long (lambda (n) (push (treesit-node-text n) treesit-test-seen) (> (length (treesit-node-text n)) 1))) (defalias 'treesit-test-odd (lambda (n) (= 1 (% (string-to-number (treesit-node-text n)) 2)))) (defalias 'treesit-test-both (lambda (a b) (push (list (treesit-node-text a) (treesit-node-text b)) treesit-test-seen) t)) (defalias 'treesit-test-error (lambda (_) (error "From pred"))) (list (treesit-query-capture root '((((number_literal) @n) (:pred treesit-test-long @n))) nil nil t) (treesit-query-capture root "((number_literal) @n (#pred? treesit-test-odd @n) (#match? \"3\" @n))" nil nil t) (treesit-query-capture root '(((initializer_list (number_literal) @a :anchor (number_literal) @b) (:pred treesit-test-both @a @b))) nil nil nil t) (reverse treesit-test-seen) (condition-case e (treesit-query-capture root '((((number_literal) @n) (:pred treesit-test-error @n)))) (error e)) (with-temp-buffer (treesit-query-capture root '((((number_literal) @n) (:pred treesit-test-odd @n))) nil nil t)) (treesit-query-capture root '(((number_literal) @n) (:pred treesit-test-odd @n))))))
(list (treesit-pattern-expand :anchor) (treesit-pattern-expand :?) (treesit-pattern-expand :equal) (treesit-pattern-expand :match?) (treesit-pattern-expand :pred) (treesit-pattern-expand '(identifier)) (treesit-pattern-expand [(a) (b)]) (treesit-pattern-expand "a\"b\\c\nd") (treesit-pattern-expand 'field:) (treesit-pattern-expand '@cap) (treesit-query-expand '((a) @x (:match "re" @x) [b c] _ (_))))
(let ((q (treesit-query-compile 'c "(number_literal) @n"))) (list (treesit-query-p q) (treesit-compiled-query-p q) (treesit-query-p "x") (treesit-query-p 1) (treesit-query-eagerly-compiled-p q) (treesit-query-language q) (treesit-query-source q) (prin1-to-string q) (type-of q) (treesit-query-eagerly-compiled-p (treesit-query-compile 'c q t)) (condition-case e (treesit-query-compile 'c "(bogus)" t) (error e)) (condition-case e (treesit-query-compile 'c 1) (error e)) (eq q (treesit-query-compile 'c q))))
(let ((a (treesit-query-compile 'c "(number_literal) @n" t)) (b (treesit-query-compile 'c "(number_literal) @n" t))) (list (eq a b) (equal a b) (treesit-query-eagerly-compiled-p b) (with-temp-buffer (insert "int a = 1;") (treesit-query-capture (treesit-parser-root-node (treesit-parser-create 'c)) b nil nil t)) (condition-case e (treesit-query-compile 'c '((bogus) @n) t) (error e)) (condition-case e (treesit-query-compile 'c '((bogus) @n) t) (error e)) (condition-case e (treesit-query-compile 'c "(bogus) @n" t) (error e))))
(list (let ((treesit-extra-load-path '("/nonexistent-romacs-extra"))) (list (treesit-language-available-p 'nosuchlang) (treesit-language-available-p 'nosuchlang t) (treesit-language-abi-version 'nosuchlang) (condition-case e (treesit-parser-create 'nosuchlang) (error (car e))))) (treesit-language-available-p 'c) (treesit-language-available-p 'c t) (treesit-language-abi-version 'c) (treesit-grammar-location 'c) (treesit-library-abi-version) (treesit-library-abi-version t) (condition-case e (treesit-language-available-p "c") (error e)))
(let ((treesit-load-name-override-list '((cx "libtree-sitter-c" "tree_sitter_nosym")))) (treesit-language-available-p 'cx t))
(with-temp-buffer (insert "int a = 1;") (let* ((p (treesit-parser-create 'c)) (n (treesit-node-child (treesit-node-child (treesit-parser-root-node p) 0) 1 t))) (goto-char (point-min)) (insert "  ") (list (treesit-node-start n) (treesit-node-check n 'outdated) (prin1-to-string n) (treesit-parser-changed-regions p) (treesit-node-check n 'outdated) (prin1-to-string n) (condition-case e (treesit-node-start n) (error (car e))) (treesit-node-start (treesit-node-child (treesit-node-child (treesit-parser-root-node p) 0) 1 t)) (progn (goto-char (point-max)) (insert " int b = 2;") (treesit-parser-changed-regions p)) (treesit-parser-changed-regions p) (progn (goto-char 3) (delete-char 3) (insert "long") (treesit-node-string (treesit-parser-root-node p))))))
(with-temp-buffer (insert "int a; int b;") (let ((p (treesit-parser-create 'c))) (narrow-to-region 8 14) (list (treesit-node-string (treesit-parser-root-node p)) (treesit-node-start (treesit-parser-root-node p)) (progn (widen) (treesit-node-string (treesit-parser-root-node p))))))
(with-temp-buffer (insert "int a; int bb; int ccc;") (let ((p (treesit-parser-create 'c))) (list (treesit-parser-set-included-ranges p '((8 . 15))) (treesit-parser-included-ranges p) (treesit-node-string (treesit-parser-root-node p)) (condition-case e (treesit-parser-set-included-ranges p '((5 . 3))) (error e)) (condition-case e (treesit-parser-set-included-ranges p '((1 . 3) (2 . 4))) (error e)) (condition-case e (treesit-parser-set-included-ranges p '((1 . "bad"))) (error e)) (condition-case e (treesit-parser-set-included-ranges p 'x) (error e)) (progn (narrow-to-region 10 20) (treesit-parser-included-ranges p)) (progn (widen) (treesit-parser-set-included-ranges p nil) (treesit-parser-included-ranges p)) (treesit-node-string (treesit-parser-root-node p)))))
(with-temp-buffer (insert "int a;") (let ((p (treesit-parser-create 'c)) (log nil)) (defalias 'treesit-test-notify (lambda (ranges parser) (push (list 'a ranges (eq parser p)) log))) (defalias 'treesit-test-notify-2 (lambda (ranges _) (push (list 'b ranges) log) (error "ignored"))) (treesit-parser-add-notifier p 'treesit-test-notify) (treesit-parser-add-notifier p 'treesit-test-notify-2) (treesit-parser-add-notifier p 'treesit-test-notify) (list (treesit-parser-notifiers p) (progn (treesit-parser-root-node p) (reverse log)) (progn (setq log nil) (goto-char (point-max)) (insert " int b;") (treesit-parser-root-node p) (treesit-parser-root-node p) (reverse log)) (progn (treesit-parser-remove-notifier p 'treesit-test-notify-2) (treesit-parser-notifiers p)) (condition-case e (treesit-parser-add-notifier p (lambda ())) (error (car e))))))
(with-temp-buffer (let* ((p (treesit-parser-create 'c)) (q (treesit-parser-create 'c)) (r (treesit-parser-create 'c nil t)) (s (treesit-parser-create 'c nil nil 'tag))) (list (eq p q) (eq p r) (length (treesit-parser-list)) (length (treesit-parser-list nil nil t)) (length (treesit-parser-list nil 'c 'tag)) (treesit-parser-tag s) (treesit-parser-language p) (eq (treesit-parser-buffer p) (current-buffer)) (treesit-parser-embed-level p) (treesit-parser-set-embed-level p 2) (treesit-parser-embed-level p) (condition-case e (treesit-parser-set-embed-level p -1) (error e)) (condition-case e (treesit-parser-create 'c nil nil t) (error e)) (treesit-parser-delete r) (condition-case e (treesit-parser-root-node r) (error (car e))) (length (treesit-parser-list nil nil t)) (treesit-parser-p p) (treesit-node-p p))))
(with-temp-buffer (insert "int f(int x) { return x + 1; }\nint g = 2;") (let* ((root (treesit-parser-root-node (treesit-parser-create 'c))) (first (treesit-search-subtree root "identifier"))) (list (treesit-node-text first) (treesit-node-text (treesit-search-subtree root "identifier" t)) (treesit-node-text (treesit-search-subtree root "identifier" nil nil 2)) (treesit-node-text (treesit-search-forward first "identifier")) (treesit-node-text (treesit-search-forward first (lambda (n) (equal (treesit-node-type n) "return_statement")))) (treesit-node-text (treesit-search-forward first "(" nil t)) (treesit-node-text (treesit-search-forward first "identifier" t)) (treesit-node-text (treesit-search-subtree root (lambda (n) (equal (treesit-node-text n) "1")))) (mapcar (lambda (n) (if (treesit-node-p n) (treesit-node-text n) n)) (flatten-tree (treesit-induce-sparse-tree root "identifier\\|declaration"))) (treesit-induce-sparse-tree root "number_literal" #'treesit-node-text) (treesit-induce-sparse-tree root "identifier" nil 3) (treesit-node-match-p first "identifier") (treesit-node-match-p first '(or "string" (not "number_literal"))) (treesit-node-match-p first (cons "identifier" (lambda (n) (equal (treesit-node-text n) "f")))) (treesit-node-match-p first 'named) (treesit-node-match-p first (list 'and 'named (rx "ident"))) (condition-case e (treesit-node-match-p first 'nothing) (error e)) (treesit-node-match-p first 'nothing t) (condition-case e (treesit-node-match-p first '(not)) (error e)) (condition-case e (treesit-search-subtree root 1) (error e)) (treesit-search-subtree root 'nothing) (let ((treesit-thing-settings '((c (num "number_literal") (both (or num "identifier")))))) (list (treesit-node-text (treesit-search-subtree root 'num)) (length (flatten-tree (treesit-induce-sparse-tree root 'both))))))))
(with-temp-buffer (insert "int a;") (let ((root (treesit-parser-root-node (treesit-parser-create 'c)))) (list (condition-case e (treesit-search-subtree root (lambda (_) (error "From search"))) (error e)))))
(let ((node (treesit-parse-string "int a;" 'c))) (list (treesit-node-string node) (treesit-parser-list (treesit-parser-buffer (treesit-node-parser node)))))
(with-temp-buffer (insert "int a;") (let ((p (treesit-parser-create 'c))) (treesit-parser-root-node p) (goto-char 1) (delete-char 1) (insert "i") (list (treesit-parser-changed-regions p) (treesit-parser-changed-regions p) (treesit-query-capture p "(identifier) @i" nil nil t))))
(with-temp-buffer (insert "int a;\nint b;\nint c;\n") (let* ((treesit-languages-require-line-column-tracking '(c)) (p (treesit-parser-create 'c))) (treesit-parser-root-node p) (subst-char-in-region 1 (point-max) ?\n ?\s) (goto-char (point-max)) (list (treesit--linecol-at (point-max)) (treesit--linecol-cache) (treesit-parser-tracking-line-column-p p) (treesit-node-string (treesit-parser-root-node p)) (progn (translate-region 1 4 (make-string 256 ?x)) (treesit--linecol-at (point-max))))))
(with-temp-buffer (insert "int a; int b;") (let* ((p (treesit-parser-create 'c)) (q (treesit-parser-create 'c nil nil 'twin)) (log nil) (rp (treesit-parser-root-node p))) (defalias 'treesit-test-notify (lambda (ranges parser) (push (list ranges (eq parser q)) log))) (treesit-parser-add-notifier q 'treesit-test-notify) (let ((rq (treesit-parser-root-node q))) (list (equal (treesit-node-string rp) (treesit-node-string rq)) (treesit-node-eq rp rq) (equal rp rq) (treesit-node-check rq 'live) (treesit-parser-changed-regions q) (reverse log) (progn (setq log nil) (goto-char 5) (insert "xx") (list (treesit-parser-changed-regions p) (treesit-parser-changed-regions q) (treesit-node-string (treesit-parser-root-node p)) (treesit-node-string (treesit-parser-root-node q)) (treesit-node-check rq 'outdated) (reverse log))) (progn (goto-char (point-max)) (insert " int c;") (treesit-parser-delete p) (treesit-node-string (treesit-parser-root-node q)))))))
(with-temp-buffer (insert "int a; int bb; int ccc;") (let ((p (treesit-parser-create 'c)) (q (treesit-parser-create 'c nil nil 'twin)) (r (treesit-parser-create 'c nil nil 'whole)) (s (treesit-parser-create 'c nil nil 'same))) (treesit-parser-set-included-ranges p '((8 . 15))) (treesit-parser-set-included-ranges s '((8 . 15))) (let ((rp (treesit-node-string (treesit-parser-root-node p)))) (treesit-parser-set-included-ranges r (list (cons (point-min) (point-max)))) (list rp (treesit-node-string (treesit-parser-root-node q)) (treesit-node-string (treesit-parser-root-node r)) (treesit-node-string (treesit-parser-root-node s)) (progn (goto-char 8) (insert "long ") (list (treesit-parser-included-ranges s) (treesit-node-string (treesit-parser-root-node s)) (treesit-parser-changed-regions r) (treesit-node-string (treesit-parser-root-node r))))))))
(with-temp-buffer (insert "int a; int b;") (let ((p (treesit-parser-create 'c)) (q (treesit-parser-create 'c nil nil 'narrowed)) (r (treesit-parser-create 'c nil nil 'stale))) (treesit-parser-root-node p) (list (save-restriction (narrow-to-region 8 14) (list (treesit-node-string (treesit-parser-root-node q)) (treesit-node-start (treesit-parser-root-node q)))) (progn (goto-char (point-max)) (insert " int c;") (treesit-node-string (treesit-parser-root-node r))) (treesit-node-string (treesit-parser-root-node p)) (treesit-node-string (treesit-parser-root-node q)))))
(with-temp-buffer (insert ";t f(i/1x)(") (let ((p (treesit-parser-create 'c)) (q (treesit-parser-create 'c nil nil 'twin))) (treesit-parser-root-node p) (goto-char 2) (insert "=") (list (treesit-node-string (treesit-parser-root-node p)) (treesit-node-string (treesit-parser-root-node q)))))
(with-temp-buffer (insert "int a; int b;") (let ((p (treesit-parser-create 'c)) (q (treesit-parser-create 'c nil nil 'twin))) (treesit-parser-root-node p) (let ((n (treesit-node-child (treesit-parser-root-node q) 0))) (goto-char 5) (insert "x") (treesit-parser-root-node p) (garbage-collect) (list (treesit-node-type n) (treesit-node-start n) (treesit-node-check n 'outdated) (treesit-node-type (treesit-node-child n 1 t)) (progn (treesit-parser-root-node q) (treesit-node-check n 'outdated))))))
(with-temp-buffer (insert "int a;\nint b;\n") (let* ((p (treesit-parser-create 'c)) (treesit-languages-require-line-column-tracking '(c)) (q (treesit-parser-create 'c nil nil 'tracking))) (treesit-parser-root-node p) (goto-char 1) (insert "\n") (treesit-parser-root-node p) (list (treesit-parser-tracking-line-column-p p) (treesit-parser-tracking-line-column-p q) (treesit-node-string (treesit-parser-root-node q)) (treesit-node-start (treesit-node-child (treesit-parser-root-node q) 1)))))
(with-temp-buffer (insert "int foo_bar;") (let ((root (treesit-parser-root-node (treesit-parser-create 'c)))) (list (treesit-query-capture root "((identifier) @i (#match? \"\\\\bbar\" @i))" nil nil t) (with-temp-buffer (set-syntax-table (make-syntax-table)) (modify-syntax-entry ?_ "w") (treesit-query-capture root "((identifier) @i (#match? \"\\\\bbar\" @i))" nil nil t)) (progn (set-syntax-table (make-syntax-table)) (modify-syntax-entry ?_ "w") (treesit-query-capture root "((identifier) @i (#match? \"\\\\bbar\" @i))" nil nil t)))))
(with-temp-buffer (insert "int foo_bar;") (let ((root (treesit-parser-root-node (treesit-parser-create 'c))) (q "((identifier) @i (#match? \"\\\\bbar\" @i))")) (put-text-property 8 9 'syntax-table '(2)) (list (treesit-query-capture root q nil nil t) (progn (setq-local parse-sexp-lookup-properties t) (treesit-query-capture root q nil nil t)) (let ((buffer (current-buffer))) (with-temp-buffer (treesit-query-capture root q nil nil t))) (with-temp-buffer (setq-local parse-sexp-lookup-properties nil) (treesit-query-capture root q nil nil t)))))
(with-temp-buffer (insert "/* α */\n// β\n/* γ */\nint x = 1; // δ\n") (let ((p (treesit-parser-create 'c))) (setq-local treesit-thing-settings '((c (comment "comment"))) comment-start "/* " comment-end " */" comment-start-line-regexp "//+\\s *") (treesit-parser-root-node p) (list (progn (goto-char (point-min)) (list (treesit-forward-comment 0) (point))) (progn (goto-char (point-min)) (list (treesit-forward-comment 1) (point))) (progn (goto-char (point-min)) (list (treesit-forward-comment 2) (point))) (progn (goto-char (point-min)) (list (treesit-forward-comment 10) (point))) (list (treesit-forward-comment -1) (point)) (list (treesit-forward-comment -10) (point)) (progn (goto-char 4) (list (treesit-forward-comment 1) (point) (treesit-forward-comment -1) (point))) (progn (goto-char (point-max)) (list (treesit-forward-comment 1) (point) (treesit-forward-comment -1) (point))) (save-restriction (narrow-to-region 9 (point-max)) (goto-char (point-min)) (list (treesit-forward-comment 10) (point) (treesit-forward-comment -10) (point))))))
(with-temp-buffer (insert "/* a */ /* b */\nint x;\n") (let ((p (treesit-parser-create 'c))) (setq-local treesit-thing-settings `((c (comment ,(lambda (n) (and (equal (treesit-node-type n) "comment") (not (string-match-p "b" (treesit-node-text n)))))))) comment-start "/* " comment-end " */") (treesit-parser-root-node p) (goto-char (point-min)) (list (treesit-forward-comment 10) (point) (treesit-forward-comment -10) (point) (treesit-node-type (treesit-thing-at 1 'comment)) (treesit-thing-at 1 'comment t) (treesit-node-type (treesit-thing-at 2 'comment t)) (treesit-thing-at 9 'comment) (treesit-node-type (treesit-node-at 8)) (treesit-node-type (treesit-node-at (point-max))))))
(with-temp-buffer (insert "/* a */ int x;") (let* ((p (treesit-parser-create 'c)) (root (treesit-parser-root-node p)) (c (treesit-node-child root 0))) (list (treesit-node-match-p c "comment") (treesit-node-match-p c "\\`comment\\'") (treesit-node-match-p c "^comment$") (treesit-node-match-p c "com") (treesit-node-match-p c "\\`com\\'") (treesit-node-match-p c "comment\\|identifier") (treesit-node-match-p c 'anonymous) (treesit-node-match-p c 'named) (let ((treesit-thing-settings '((c (comment "comment"))))) (list (treesit-node-match-p c 'comment) (treesit-node-match-p root 'comment))))))
(with-temp-buffer (insert "int a;") (let* ((root (treesit-parser-root-node (treesit-parser-create 'c))) (cyc (cons "x" nil))) (setcdr cyc cyc) (let ((or-pred (cons 'or cyc)) (and-pred (cons 'and cyc)) (al (list (cons 'python '((comment "comment")))))) (setcdr al al) (list (condition-case e (treesit-node-match-p root or-pred) (error (car e))) (condition-case e (treesit-node-match-p root and-pred) (error (car e))) (let ((treesit-thing-settings al)) (treesit-node-match-p root 'comment t))))))
(with-temp-buffer (insert "int a;\nint b;\n") (narrow-to-region 8 (point-max)) (let* ((p (treesit-parser-create 'c)) (root (treesit-parser-root-node p))) (widen) (list (treesit-node-descendant-for-range root 1 9) (treesit-node-type (treesit-node-first-child-for-pos root 1)))))
(with-temp-buffer (insert "// one\n// two\n") (let ((p (treesit-parser-create 'c))) (setq-local comment-start "/* " comment-end " */" comment-start-line-regexp nil) (setq-local treesit-thing-settings (list (list 'c (list 'comment (lambda (n) (when (equal (treesit-node-type n) "comment") (setq-local comment-start-line-regexp "//+") t)))))) (treesit-parser-root-node p) (goto-char (point-min)) (list (treesit-forward-comment 1) (point) (treesit-forward-comment 1) (point))))
(when (treesit-language-available-p 'lua) (with-temp-buffer (insert "if x then [[three]] end") (let ((p (treesit-parser-create 'lua))) (treesit-parser-root-node p) (list (treesit-node-type (treesit-node-at 10 p)) (treesit-thing-at 10 "function_call" nil p)))))
"###;

/// One expression per line, on the json, python and rust grammars of the
/// private directory ROMACS_TREESIT_GRAMMARS, when it is given.
const CASES: &str = r###"
(with-temp-buffer (insert "[1, {\"a\": true}, \"é\"]") (let* ((p (treesit-parser-create 'json)) (root (treesit-parser-root-node p)) (arr (treesit-node-child root 0))) (list (treesit-node-type root) (treesit-node-start arr) (treesit-node-end arr) (treesit-node-child-count arr) (treesit-node-child-count arr t) (treesit-node-type (treesit-node-child arr -1)) (treesit-node-type (treesit-node-child arr 1 t)) (treesit-node-string arr) (prin1-to-string (treesit-node-child arr 0)) (prin1-to-string (treesit-node-child arr 1 t)) (prin1-to-string p) (type-of p) (type-of root) (treesit-node-check root 'named) (treesit-node-check (treesit-node-child arr 0) 'named) (treesit-node-check root 'has-error) (treesit-node-check root 'live) (treesit-node-type (treesit-node-parent (treesit-node-child arr 1 t))) (treesit-node-field-name-for-child (treesit-node-child (treesit-node-child arr 1 t) 1 t) 0) (treesit-node-type (treesit-node-child-by-field-name (treesit-node-child (treesit-node-child arr 1 t) 1 t) "value")) (treesit-node-type (treesit-node-next-sibling (treesit-node-child arr 1 t) t)) (treesit-node-type (treesit-node-prev-sibling (treesit-node-child arr 1 t))) (treesit-node-type (treesit-node-first-child-for-pos arr 3 t)) (treesit-node-type (treesit-node-descendant-for-range root 5 8 t)) (treesit-node-eq (treesit-node-child arr 0) (treesit-node-child arr 0)) (eq (treesit-node-child arr 0) (treesit-node-child arr 0)) (equal (treesit-node-child arr 0) (treesit-node-child arr 0)) (treesit-node-start (treesit-node-child arr -1 t)) (treesit-subtree-stat root))))
(with-temp-buffer (insert "[1, 2, 3]") (let* ((p (treesit-parser-create 'json)) (root (treesit-parser-root-node p))) (list (treesit-query-capture root "(number) @n") (treesit-query-capture root '((number) @n) nil nil t) (treesit-query-capture root '((number) @n) 4 6) (treesit-query-capture root '((array (number) @a (number) @b)) nil nil nil t) (treesit-query-capture root "((number) @n (#match? \"[23]\" @n))" nil nil t) (treesit-query-capture root "((number) @n (#match? @n \"^2\"))" nil nil t) (treesit-query-capture root "((number) @n (#eq? @n \"3\"))" nil nil t) (treesit-query-capture root '(((number) @n) (:equal "1" @n)) nil nil t) (treesit-query-capture 'json "(array) @a" nil nil t) (treesit-query-capture p "(array) @a" nil nil t) (treesit-query-capture root "(number) @n" 1 1))))
(with-temp-buffer (insert "[[1], 2]") (let ((root (treesit-parser-root-node (treesit-parser-create 'json)))) (treesit-query-capture root "(array (_) @outer) @n (number) @a" nil nil t)))
(with-temp-buffer (insert "[1, 2]") (let ((root (treesit-parser-root-node (treesit-parser-create 'json)))) (list (condition-case e (treesit-query-capture root "((number) @n (#foo? @n))") (error e)) (condition-case e (treesit-query-capture root "((number) @n (#match? @n))") (error e)) (condition-case e (treesit-query-capture root "((number) @n (#match? @n @n))") (error e)) (condition-case e (treesit-query-capture root "((number) @n (#eq? @n))") (error e)) (condition-case e (treesit-query-capture root "((number) @n (#pred? f))") (error e)) (condition-case e (treesit-query-capture root "((number) @n (#eq? @m \"1\"))") (error e)) (condition-case e (treesit-query-capture root "(number @n") (error e)) (condition-case e (treesit-query-capture root "(bogus) @n") (error e)) (condition-case e (treesit-query-capture root '((bogus) @n)) (error e)) (condition-case e (treesit-query-capture root 1) (error e)) (condition-case e (treesit-query-capture 1 "(number) @n") (error e)))))
(with-temp-buffer (insert "[1, 22, 333]") (let ((root (treesit-parser-root-node (treesit-parser-create 'json))) (seen nil)) (list (treesit-query-capture root '(((number) @n) (:pred (lambda (n) (push (treesit-node-text n) seen) (> (length (treesit-node-text n)) 1)) @n)) nil nil t) (progn (defalias 'treesit-test-odd (lambda (n) (= 1 (% (string-to-number (treesit-node-text n)) 2)))) (treesit-query-capture root '(((number) @n) (:pred treesit-test-odd @n)) nil nil t)) seen)))
(list (treesit-pattern-expand :anchor) (treesit-pattern-expand :?) (treesit-pattern-expand :equal) (treesit-pattern-expand :match?) (treesit-pattern-expand :pred) (treesit-pattern-expand '(identifier)) (treesit-pattern-expand [(a) (b)]) (treesit-pattern-expand "a\"b\\c\nd") (treesit-pattern-expand 'field:) (treesit-pattern-expand '@cap) (treesit-query-expand '((a) @x (:match "re" @x) [b c] _ (_))))
(let ((q (treesit-query-compile 'json "(number) @n"))) (list (treesit-query-p q) (treesit-compiled-query-p q) (treesit-query-p "x") (treesit-query-p 1) (treesit-query-eagerly-compiled-p q) (treesit-query-language q) (treesit-query-source q) (prin1-to-string q) (type-of q) (treesit-query-eagerly-compiled-p (treesit-query-compile 'json q t)) (condition-case e (treesit-query-compile 'json "(bogus)" t) (error e)) (condition-case e (treesit-query-compile 'json 1) (error e)) (eq q (treesit-query-compile 'json q))))
(list (let ((user-emacs-directory "/nonexistent-romacs-ued/") (treesit-extra-load-path '("/nonexistent-romacs-extra"))) (list (treesit-language-available-p 'nosuchlang) (treesit-language-available-p 'nosuchlang t) (treesit-language-abi-version 'nosuchlang) (condition-case e (treesit-parser-create 'nosuchlang) (error (car e))))) (treesit-language-available-p 'json) (treesit-language-available-p 'json t) (treesit-language-abi-version 'json) (treesit-library-abi-version) (treesit-library-abi-version t) (condition-case e (treesit-language-available-p "json") (error e)))
(let ((treesit-load-name-override-list '((jsonx "libtree-sitter-json" "tree_sitter_nosym")))) (treesit-language-available-p 'jsonx t))
(with-temp-buffer (insert "[1, 2]") (let* ((p (treesit-parser-create 'json)) (root (treesit-parser-root-node p)) (n (treesit-node-child (treesit-node-child root 0) 1 t))) (goto-char (point-min)) (insert "  ") (list (treesit-node-start n) (treesit-node-check n 'outdated) (prin1-to-string n) (treesit-parser-changed-regions p) (treesit-node-check n 'outdated) (prin1-to-string n) (condition-case e (treesit-node-start n) (error (car e))) (treesit-node-start (treesit-node-child (treesit-node-child (treesit-parser-root-node p) 0) 1 t)) (progn (goto-char (point-max)) (insert " 3]") (treesit-parser-changed-regions p)) (treesit-parser-changed-regions p) (treesit-node-string (treesit-parser-root-node p)))))
(with-temp-buffer (insert "[1, 2] [3]") (let ((p (treesit-parser-create 'json))) (narrow-to-region 8 11) (list (treesit-node-string (treesit-parser-root-node p)) (treesit-node-start (treesit-parser-root-node p)) (progn (widen) (treesit-node-string (treesit-parser-root-node p))))))
(with-temp-buffer (insert "[1] [22] [333]") (let ((p (treesit-parser-create 'json))) (list (treesit-parser-set-included-ranges p '((5 . 9))) (treesit-parser-included-ranges p) (treesit-node-string (treesit-parser-root-node p)) (condition-case e (treesit-parser-set-included-ranges p '((5 . 3))) (error e)) (condition-case e (treesit-parser-set-included-ranges p '((1 . 3) (2 . 4))) (error e)) (progn (narrow-to-region 6 12) (treesit-parser-included-ranges p)) (progn (widen) (treesit-parser-set-included-ranges p nil) (treesit-parser-included-ranges p)) (treesit-node-string (treesit-parser-root-node p)))))
(with-temp-buffer (insert "[1]") (let ((p (treesit-parser-create 'json)) (log nil)) (defalias 'treesit-test-notify (lambda (ranges parser) (push (list 'a ranges (eq parser p)) log))) (defalias 'treesit-test-notify-2 (lambda (ranges _) (push (list 'b ranges) log) (error "ignored"))) (treesit-parser-add-notifier p 'treesit-test-notify) (treesit-parser-add-notifier p 'treesit-test-notify-2) (treesit-parser-add-notifier p 'treesit-test-notify) (list (treesit-parser-notifiers p) (progn (treesit-parser-root-node p) (reverse log)) (progn (setq log nil) (goto-char 2) (insert "2, ") (treesit-parser-root-node p) (treesit-parser-root-node p) (reverse log)) (progn (treesit-parser-remove-notifier p 'treesit-test-notify-2) (treesit-parser-notifiers p)) (condition-case e (treesit-parser-add-notifier p (lambda ())) (error (car e))))))
(with-temp-buffer (let* ((p (treesit-parser-create 'json)) (q (treesit-parser-create 'json)) (r (treesit-parser-create 'json nil t)) (s (treesit-parser-create 'json nil nil 'tag))) (list (eq p q) (eq p r) (length (treesit-parser-list)) (length (treesit-parser-list nil nil t)) (length (treesit-parser-list nil 'json 'tag)) (treesit-parser-tag s) (treesit-parser-language p) (eq (treesit-parser-buffer p) (current-buffer)) (treesit-parser-embed-level p) (treesit-parser-set-embed-level p 2) (treesit-parser-embed-level p) (condition-case e (treesit-parser-set-embed-level p -1) (error e)) (condition-case e (treesit-parser-create 'json nil nil t) (error e)) (treesit-parser-delete r) (condition-case e (treesit-parser-root-node r) (error (car e))) (length (treesit-parser-list nil nil t)) (treesit-parser-p p) (treesit-node-p p))))
(with-temp-buffer (insert "[1, [2, 3], {\"k\": 4}]") (let* ((root (treesit-parser-root-node (treesit-parser-create 'json))) (first (treesit-search-subtree root "number"))) (list (treesit-node-text first) (treesit-node-text (treesit-search-subtree root "number" t)) (treesit-node-text (treesit-search-subtree root "number" nil nil 1)) (treesit-node-text (treesit-search-forward first "number")) (treesit-node-text (treesit-search-forward first (lambda (n) (equal (treesit-node-type n) "pair")))) (treesit-node-text (treesit-search-forward first "," nil t)) (treesit-node-text (treesit-search-subtree root (lambda (n) (equal (treesit-node-text n) "3")))) (mapcar (lambda (n) (if (treesit-node-p n) (treesit-node-text n) n)) (flatten-tree (treesit-induce-sparse-tree root "number\\|array"))) (treesit-induce-sparse-tree root "number" #'treesit-node-text) (treesit-node-match-p first "number") (treesit-node-match-p first '(or "string" (not "array"))) (treesit-node-match-p first '("number" . (lambda (n) (equal (treesit-node-text n) "2")))) (treesit-node-match-p first 'named) (condition-case e (treesit-node-match-p first 'nothing) (error e)) (treesit-node-match-p first 'nothing t) (condition-case e (treesit-node-match-p first '(not)) (error e)) (condition-case e (treesit-search-subtree root 1) (error e)) (treesit-search-subtree root 'nothing))))
(with-temp-buffer (insert "def f(x):\n    return x\n") (let ((root (treesit-parser-root-node (treesit-parser-create 'python)))) (list (treesit-node-string root) (treesit-query-capture root '((function_definition name: (identifier) @name)) nil nil t))))
(with-temp-buffer (insert "fn main() { let x = \"λ\"; }") (let ((root (treesit-parser-root-node (treesit-parser-create 'rust)))) (list (mapcar (lambda (c) (list (car c) (treesit-node-start (cdr c)) (treesit-node-end (cdr c)))) (treesit-query-capture root '((string_literal) @s (identifier) @i))) (treesit-node-type (treesit-node-at 15)))))
(let ((node (treesit-parse-string "[true]" 'json))) (list (treesit-node-string node) (treesit-parser-list (treesit-parser-buffer (treesit-node-parser node)))))
"###;

/// Each of CASES evaluated by pinned GNU (a fresh process) and by VM,
/// after SETUP; the cases whose printed values differ.
fn differences(vm: &mut Vm, setup: &str, cases: &str) -> Vec<String> {
    let binary = std::env::var("ROMACS_GNU_ORACLE").expect("pinned GNU oracle");
    let mut failures = Vec::new();
    for expression in cases.lines().filter(|line| !line.is_empty()) {
        let source = format!("(progn {setup} (append (prin1-to-string (condition-case e {expression} (error (list 'signal e)))) nil))");
        let output = std::process::Command::new(&binary)
            .args(["-Q", "--batch", "--eval", "(require 'treesit)", "--eval", &format!("(prin1 {source})")])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let expected = String::from_utf8(output.stdout).unwrap();
        let actual = vm.eval_source(&source).and_then(|v| v.display());
        if actual.as_deref() != Ok(expected.as_str()) {
            let text = |codes: &str| codes.trim_matches(|c| c == '(' || c == ')').split_whitespace()
                .filter_map(|n| n.parse::<u32>().ok().and_then(char::from_u32)).collect::<String>();
            failures.push(format!("{expression}\n  GNU    {}\n  Romacs {:?}", text(&expected), actual.as_deref().map(text)));
        }
    }
    failures
}

/// Both editors' grammar search sees only the system directories.
const SYSTEM_SETUP: &str = "(setq user-emacs-directory \"/nonexistent-romacs-user-emacs-directory/\" treesit-extra-load-path nil)";

#[test]
fn treesit_matches_pinned_gnu() {
    let mut vm = gnu_lisp(&[]);
    vm.eval_source("(require 'treesit)").unwrap();
    let available = vm.eval_source(&format!("(progn {SYSTEM_SETUP} (treesit-language-available-p 'c))")).and_then(|v| v.display());
    assert_eq!(available.as_deref(), Ok("t"), "the system C grammar (libtree-sitter-c) GNU's default search finds");
    let mut failures = differences(&mut vm, SYSTEM_SETUP, SYSTEM_CASES);
    if let Ok(grammars) = std::env::var("ROMACS_TREESIT_GRAMMARS") {
        failures.extend(differences(&mut vm, &format!("(setq treesit-extra-load-path '({grammars:?}))"), CASES));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A node taken before an edit reads the tree as it was when it was made
/// until the parser reparses (VM2-TREESIT-GENERATION): its children and a
/// search from it see the old text's structure, the root asked for after the
/// edit sees the new, and the old node is outdated once that reparse ran.
#[test]
fn a_node_taken_before_an_edit_reads_its_tree_as_it_was() {
    let mut vm = gnu_lisp(&[]);
    vm.eval_source("(require 'treesit)").unwrap();
    let source = format!("(progn {SYSTEM_SETUP} \
        (with-temp-buffer (insert \"int a; int b;\") \
          (let* ((p (treesit-parser-create 'c)) (old (treesit-parser-root-node p))) \
            (goto-char 1) (insert \"int z; \") \
            (let ((before (list (treesit-node-child-count old) (treesit-node-end (treesit-node-child old 1)) \
                                (treesit-node-type (treesit-search-subtree old \"identifier\" t))))) \
              (list before (treesit-node-child-count (treesit-parser-root-node p)) \
                    (condition-case e (treesit-node-child-count old) (treesit-node-outdated (car e))))))))");
    let value = vm.eval_source(&source).and_then(|v| v.display());
    assert_eq!(value.as_deref(), Ok("((2 14 \"identifier\") 3 treesit-node-outdated)"));
}

/// An early parse gives the first parser of a buffer what a parse would,
/// through the buffer's changes since, unless it is narrowed or the parser
/// asks otherwise.
#[test]
fn an_early_parse_is_used_only_for_the_text_it_read() {
    let mut vm = gnu_lisp(&[]);
    vm.eval_source("(require 'treesit)").unwrap();
    let source = format!("(progn {SYSTEM_SETUP} \
        (let* ((text \"int a; int b;\") \
               (string (lambda () (treesit-node-string (treesit-parser-root-node (treesit-parser-create 'c))))) \
               (fresh (lambda (text) (with-temp-buffer (insert text) (funcall string))))) \
          (list (with-temp-buffer (insert text) (list (romacs--treesit-parse-early 'c) (romacs--treesit-parse-early 'c) (equal (funcall string) (funcall fresh text)))) \
                (with-temp-buffer (insert text) (romacs--treesit-parse-early 'c) (goto-char 1) (insert \"int z; \") (equal (funcall string) (funcall fresh (buffer-string)))) \
                (with-temp-buffer (insert text) (romacs--treesit-parse-early 'c) (subst-char-in-region 1 14 ?i ?=) (equal (funcall string) (funcall fresh (buffer-string)))) \
                (with-temp-buffer (insert text) (romacs--treesit-parse-early 'c) (narrow-to-region 8 14) (equal (funcall string) (funcall fresh \"int b;\"))) \
                (with-temp-buffer (insert text) (romacs--treesit-parse-early 'c) (romacs--treesit-parse-early nil) (equal (funcall string) (funcall fresh text))) \
                (with-temp-buffer (insert text) (funcall string) (romacs--treesit-parse-early 'c)) \
                (with-temp-buffer (insert text) (romacs--treesit-parse-early 'c) (let ((p (treesit-parser-create 'c))) (treesit-parser-set-included-ranges p '((1 . 7))) (equal (treesit-node-string (treesit-parser-root-node p)) (funcall fresh \"int a;\")))))))");
    let value = vm.eval_source(&source).and_then(|v| v.display());
    assert_eq!(value.as_deref(), Ok("((t nil t) t t t t nil t)"));
}

/// In a session that can be woken, a typed character's parse runs on a
/// thread: the frames meanwhile fontify nothing and wait for nothing, the
/// frame its landing wakes has the tree without the evaluator parsing, and
/// keys typed while it ran are caught up with the same way.
#[test]
fn a_small_edit_is_parsed_off_the_evaluator() {
    let mut vm = gnu_lisp(&[]);
    vm.set_gc_stress(0);
    vm.eval_source("(require 'treesit)").unwrap();
    let setup = format!("(progn {SYSTEM_SETUP} \
        (defvar romacs-treesit-show-before-parse 8) \
        (setq parsed 0 pre 0 fontified 0) \
        (defalias 'treesit-test-parsed (lambda (_ranges _parser) (setq parsed (1+ parsed)))) \
        (set-window-buffer nil (get-buffer-create \"ts\")) (set-buffer \"ts\") \
        (dotimes (i 400) (insert (format \"int f%d (int a) {{ return a + %d; }}\\n\" i i))) \
        (setq treesit-test-parser (treesit-parser-create 'c)) \
        (setq treesit-test-twin (treesit-parser-create 'c nil nil 'twin)) \
        (treesit-parser-add-notifier treesit-test-parser 'treesit-test-parsed) \
        (add-hook 'pre-redisplay-functions (lambda (_) (setq pre (1+ pre)) (treesit-parser-root-node treesit-test-parser) (treesit-parser-root-node treesit-test-twin))) \
        (setq fontification-functions (list (lambda (pos) (setq fontified (1+ fontified)) (put-text-property pos (point-max) 'fontified t)))))");
    vm.eval_source(&setup).unwrap();
    vm.set_background_wake(std::sync::Arc::new(|| {}));
    vm.frame_snapshot(800, 600).unwrap();
    let counts = |vm: &mut Vm| vm.eval_source("(list parsed pre (> fontified 0))").and_then(romacs_vm::Local::display).unwrap();
    assert_eq!(counts(&mut vm), "(1 1 t)");
    let landed = |vm: &mut Vm| {
        for _ in 0..20_000 {
            if vm.eval_source("(romacs--treesit-parsing-p)").unwrap().display().unwrap() == "nil" {
                // As the session's loop does when a parse wakes it.
                vm.land_treesit();
                return;
            }
            std::thread::sleep(std::time::Duration::from_micros(500));
        }
        panic!("the reparse never landed");
    };
    let frame = |vm: &mut Vm| {
        vm.defer_parse().unwrap();
        vm.frame_snapshot(800, 600).unwrap();
        vm.deferred_parse_done()
    };
    let before = romacs_vm::treesit_parses_on_this_thread();
    // One key: its frame and any frame before the landing run no hook and
    // fontify nothing; the frame after it has the new tree.
    vm.eval_source("(progn (setq fontified 0) (goto-char 9) (insert \"x\"))").unwrap();
    frame(&mut vm);
    assert_eq!(counts(&mut vm), "(1 1 nil)", "the key's frame waits for nothing");
    landed(&mut vm);
    while frame(&mut vm) {}
    assert_eq!(counts(&mut vm), "(2 2 t)", "the frame after the landing has the tree and the faces");
    // Keys typed while a parse runs: the tree that lands is behind the
    // text, and catches up on its thread.
    vm.eval_source("(progn (setq fontified 0) (insert \"y\"))").unwrap();
    frame(&mut vm);
    vm.eval_source("(insert \"z\")").unwrap();
    frame(&mut vm);
    for _ in 0..4 {
        landed(&mut vm);
        frame(&mut vm);
    }
    assert_eq!(vm.eval_source("(list parsed (> fontified 0))").and_then(romacs_vm::Local::display).unwrap(), "(3 t)",
        "one reparse for Lisp, however many the thread ran");
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), before, "the evaluator parsed nothing");
    // The trees are the ones a parse of the text gives.
    let same = vm.eval_source("(let ((fresh (treesit-parser-create 'c nil t))) \
        (list (equal (treesit-node-string (treesit-parser-root-node treesit-test-parser)) (treesit-node-string (treesit-parser-root-node fresh))) \
              (equal (treesit-node-string (treesit-parser-root-node treesit-test-twin)) (treesit-node-string (treesit-parser-root-node fresh))) \
              (buffer-substring 1 20)))").and_then(romacs_vm::Local::display).unwrap();
    assert_eq!(same, "(t t \"int f0 (xyzint a) {\")");
    // What asks for the tree while its parse runs waits for it, and gets it.
    vm.eval_source("(insert \"w\")").unwrap();
    frame(&mut vm);
    let asked = vm.eval_source("(list (treesit-node-text (treesit-node-at 9 treesit-test-parser)) \
        (equal (treesit-node-string (treesit-parser-root-node treesit-test-parser)) \
               (treesit-node-string (treesit-parser-root-node (treesit-parser-create 'c nil t)))))").and_then(romacs_vm::Local::display).unwrap();
    assert_eq!(asked, "(\"xyzwint\" t)");
}

/// A frame `defer_parse' starts shows a small edit without its parse, and
/// so without `pre-redisplay-functions' or fontification. A key that comes
/// before the next frame is shown so too, until the edits since the last
/// parse pass the limit; a frame with no edit since runs them. A larger
/// edit never waits.
#[test]
fn a_small_edit_shows_for_one_frame_before_its_parse() {
    let mut vm = gnu_lisp(&[]);
    // It counts hook calls, and a collection between frames tells every window.
    vm.set_gc_stress(0);
    vm.eval_source("(require 'treesit)").unwrap();
    let setup = format!("(progn {SYSTEM_SETUP} \
        (defvar romacs-treesit-show-before-parse 8) \
        (setq parsed 0 pre 0 fontified 0) \
        (defalias 'treesit-test-parsed (lambda (_ranges _parser) (setq parsed (1+ parsed)))) \
        (set-window-buffer nil (get-buffer-create \"ts\")) (set-buffer \"ts\") (insert \"int a;\\n\") \
        (setq treesit-test-parser (treesit-parser-create 'c)) \
        (treesit-parser-add-notifier treesit-test-parser 'treesit-test-parsed) \
        (add-hook 'pre-redisplay-functions (lambda (_) (setq pre (1+ pre)) (treesit-parser-root-node treesit-test-parser))) \
        (setq fontification-functions (list (lambda (pos) (setq fontified (1+ fontified)) (put-text-property pos (point-max) 'fontified t)))))");
    vm.eval_source(&setup).unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    let counts = |vm: &mut Vm| vm.eval_source("(list parsed pre (> fontified 0))").and_then(|v| v.display()).unwrap();
    assert_eq!(counts(&mut vm), "(1 1 t)");
    vm.eval_source("(progn (setq fontified 0) (goto-char (point-max)) (insert \"x\"))").unwrap();
    vm.defer_parse().unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    assert_eq!(counts(&mut vm), "(1 1 nil)", "a small edit's frame waits for nothing");
    assert!(vm.deferred_parse_done());
    vm.eval_source("(insert \"y\")").unwrap();
    vm.defer_parse().unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    assert_eq!(counts(&mut vm), "(1 1 nil)", "a key that came first waits too");
    assert!(vm.deferred_parse_done());
    vm.defer_parse().unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    assert_eq!(counts(&mut vm), "(2 2 t)", "a frame with no edit since parses");
    assert!(!vm.deferred_parse_done());
    // Keys that keep coming first wait until their edits pass the limit.
    vm.eval_source("(progn (setq fontified 0) (insert \"abcd\"))").unwrap();
    vm.defer_parse().unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    assert!(vm.deferred_parse_done());
    vm.eval_source("(insert \"efgh\")").unwrap();
    vm.defer_parse().unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    assert!(vm.deferred_parse_done(), "eight bytes since the parse: at the limit");
    vm.eval_source("(insert \"i\")").unwrap();
    vm.defer_parse().unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    assert_eq!(counts(&mut vm), "(3 3 t)", "past the limit the frame parses");
    assert!(!vm.deferred_parse_done());
    vm.eval_source("(progn (setq fontified 0) (insert (make-string 100 ?z)))").unwrap();
    vm.defer_parse().unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    assert_eq!(counts(&mut vm), "(4 4 t)", "a large edit waits for its parse");
    assert!(!vm.deferred_parse_done());
    // A parser nothing asks, as an embedded one out of view, holds no one up.
    vm.eval_source("(setq treesit-test-idle (treesit-parser-create 'c nil nil 'idle))").unwrap();
    for _ in 0..3 {
        vm.eval_source("(insert \"abcdef\")").unwrap();
        vm.defer_parse().unwrap();
        vm.frame_snapshot(800, 600).unwrap();
        assert!(vm.deferred_parse_done(), "an idle parser's backlog is not this edit");
        vm.defer_parse().unwrap();
        vm.frame_snapshot(800, 600).unwrap();
        assert!(!vm.deferred_parse_done());
    }
    // Nor does a parser a query ran, which leaves the shown one still to parse.
    vm.eval_source("(progn (insert \"x\") (treesit-parser-root-node treesit-test-idle))").unwrap();
    vm.defer_parse().unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    assert!(vm.deferred_parse_done(), "another parser's parse is not the frame's");
    vm.defer_parse().unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    assert!(!vm.deferred_parse_done());
    vm.eval_source("(treesit-parser-delete treesit-test-idle)").unwrap();
    // The frame after tells the hooks what changed since they last ran, which
    // the deferred frame has already recorded as shown: here a selection.
    vm.eval_source("(progn (setq treesit-test-seen nil) \
        (add-hook 'pre-redisplay-functions (lambda (w) (push (eq w (selected-window)) treesit-test-seen))) \
        (split-window))").unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    vm.eval_source("(progn (setq treesit-test-seen nil) (select-window (next-window)) (insert \"x\"))").unwrap();
    vm.defer_parse().unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    assert_eq!(vm.eval_source("treesit-test-seen").and_then(|v| v.display()).unwrap(), "nil", "no hook ran");
    assert!(vm.deferred_parse_done());
    vm.defer_parse().unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    assert!(!vm.deferred_parse_done());
    assert_eq!(vm.eval_source("(and (memq nil treesit-test-seen) (memq t treesit-test-seen) t)").and_then(|v| v.display()).unwrap(), "t",
        "the window selection left and the one it reached both ran");
    vm.eval_source("(progn (setq romacs-treesit-show-before-parse 0) (insert \"x\"))").unwrap();
    vm.defer_parse().unwrap();
    assert!(!vm.deferred_parse_done(), "zero shows nothing early");
}

/// An overwrite charges the frame's budget each changed character's old
/// and new width, not the span it covers: upcasing two letters 10 KB apart
/// is a small edit, three two-byte letters are not.
#[test]
fn casing_two_letters_far_apart_shows_before_its_parse() {
    let mut vm = gnu_lisp(&[]);
    vm.set_gc_stress(0);
    vm.eval_source("(require 'treesit)").unwrap();
    let setup = format!("(progn {SYSTEM_SETUP} \
        (defvar romacs-treesit-show-before-parse 8) \
        (setq parsed 0) \
        (defalias 'treesit-test-parsed (lambda (_ranges _parser) (setq parsed (1+ parsed)))) \
        (set-window-buffer nil (get-buffer-create \"ts\")) (set-buffer \"ts\") \
        (insert \"INT a;\\n\") (dotimes (_ 1000) (insert \"INT X0123;\\n\")) (insert \"INT b;\\n\") \
        (setq treesit-test-parser (treesit-parser-create 'c)) \
        (treesit-parser-add-notifier treesit-test-parser 'treesit-test-parsed) \
        (add-hook 'pre-redisplay-functions (lambda (_) (treesit-parser-root-node treesit-test-parser))) \
        (add-hook 'after-change-functions (lambda (beg end _) (put-text-property beg end 'fontified nil))) \
        (setq fontification-functions (list (lambda (pos) (put-text-property pos (point-max) 'fontified t)))))");
    vm.eval_source(&setup).unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    let parsed = |vm: &mut Vm| vm.eval_source("parsed").and_then(|v| v.display()).unwrap();
    let frame = |vm: &mut Vm| {
        vm.defer_parse().unwrap();
        vm.frame_snapshot(800, 600).unwrap();
        (vm.deferred_parse_done(), parsed(vm))
    };
    let start = parsed(&mut vm);
    let after = |n: i64| (start.parse::<i64>().unwrap() + n).to_string();
    vm.eval_source("(upcase-region 1 (point-max))").unwrap();
    assert_eq!(frame(&mut vm), (true, after(0)), "two changed letters wait for no parse");
    assert_eq!(frame(&mut vm), (false, after(1)), "the frame after parses");
    vm.eval_source("(downcase-region 1 (point-max))").unwrap();
    assert_eq!(frame(&mut vm), (false, after(2)), "every letter changed waits for its parse");
    vm.eval_source("(progn (upcase-region 1 (point-max)) (goto-char 1) (insert \"é;\\né;\\né;\\n\"))").unwrap();
    assert_eq!(frame(&mut vm), (false, after(3)));
    vm.eval_source("(upcase-region 1 (point-max))").unwrap();
    assert_eq!(frame(&mut vm), (false, after(4)), "three é, 2 + 2 bytes each, wait for their parse");
}

/// Rows of 25 pixels, cells of 10.
struct Cells;
impl romacs_vm::LayoutHost for Cells {
    fn measure(&mut self, input: &romacs_layout_input::MeasureInput, _: &dyn romacs_layout_input::Columns) -> Result<romacs_layout_input::Measured, String> {
        let chars = input.text.utf8.chars().count();
        let heights = vec![25; input.faces.len()];
        Ok(romacs_layout_input::Measured { glyphs: vec![(10, 25); chars], ascents: vec![20; chars], face_ascents: vec![20; heights.len()], face_heights: heights, fallback: vec![false; chars] })
    }
    fn lay_out(&mut self, frame: &romacs_layout_input::FrameSnapshot, _: &dyn romacs_layout_input::Columns) -> Result<Vec<romacs_vm::WindowEnd>, String> {
        let w = &frame.windows[0].snapshot;
        let len = w.text.utf8.len();
        Ok(vec![romacs_vm::WindowEnd { id: w.id, end: len, visible_end: len, body_height: w.height as f32, rows: vec![], origin_y: 0.0, point: None }])
    }
    fn query(&mut self, view: &dyn romacs_layout_input::TextView, ctx: &romacs_layout_input::WindowCtx<'_>, columns: &dyn romacs_layout_input::Columns, query: romacs_layout_input::Query) -> Result<romacs_layout_input::Reply, String> {
        romacs_layout::LayoutEngine::cells(25, 10).query(view, ctx, columns, query)
    }
}

/// While a visit's first parse runs on its thread (lisp/romacs-treesit.el),
/// a frame leaves the tree alone: `treesit--pre-redisplay' would wait for the
/// parse, and the window shows its text plain meanwhile. The first frame after
/// the parse lands runs it, and marks the whole text for its faces. The parse
/// in flight is the primitive's answer here, so no thread's timing decides it.
#[test]
fn a_frame_waits_for_no_first_parse() {
    let mut vm = gnu_lisp(&[]);
    vm.set_gc_stress(0);
    vm.eval_source("(progn (require 'treesit) (load \"romacs-treesit\" nil t))").unwrap();
    let setup = format!("(progn {SYSTEM_SETUP} \
        (setq parsed 0 treesit-test-parsing t) \
        (advice-add 'romacs--treesit-parsing-p :override (lambda () treesit-test-parsing)) \
        (set-window-buffer nil (get-buffer-create \"ts\")) (set-buffer \"ts\") (insert \"int a;\\n\") \
        (setq-local treesit-primary-parser (treesit-parser-create 'c)) \
        (defalias 'treesit-test-parsed (lambda (_ranges _parser) (setq parsed (1+ parsed)))) \
        (treesit-parser-add-notifier treesit-primary-parser 'treesit-test-parsed) \
        (add-hook 'pre-redisplay-functions #'treesit--pre-redisplay 0 t) \
        (setq fontification-functions nil))");
    vm.eval_source(&setup).unwrap();
    let state = |vm: &mut Vm| vm.eval_source("(list parsed (with-current-buffer \"ts\" (get-text-property 1 'fontified)))")
        .and_then(|v| v.display()).unwrap();
    vm.eval_source("(put-text-property 1 (point-max) 'fontified t)").unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    assert_eq!(state(&mut vm), "(0 t)", "no frame asks for the tree while the first parse runs");
    vm.eval_source("(setq treesit-test-parsing nil)").unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    assert_eq!(state(&mut vm), "(1 nil)", "the frame after it lands parses and marks the text for its faces");
}

/// Romacs's `treesit-font-lock-fontify-region` (`romacs-treesit-font-lock.el`),
/// one query for all of a language's settings, writes the faces and calls
/// the functions GNU's, read from treesit.el, does, in the same order: every
/// override, a function capture, a `#pred?` predicate, and nodes that reach
/// past the region on either side.
#[test]
fn fontify_applies_captures_as_gnus_loop() {
    let mut vm = gnu_lisp(&[]);
    vm.eval_source("(require 'treesit)").unwrap();
    let setup = format!("(progn {SYSTEM_SETUP} \
        (set-buffer (get-buffer-create \"fontify\")) \
        (insert \"int alpha = 1;\\nint beta = alpha + 22;\\nchar *gamma(int delta) {{ return 0; }}\\n\") \
        (setq-local treesit-primary-parser (treesit-parser-create 'c)) \
        (defalias 'tf-call (lambda (node override start end) (push (list 'call (treesit-node-type node) override start end) tf-order))) \
        (defalias 'tf-pred (lambda (node) (push (list 'pred (treesit-node-text node t)) tf-order) (not (equal (treesit-node-text node t) \"beta\")))) \
        (setq-local treesit-font-lock-settings \
          (treesit-font-lock-rules \
            :language 'c :feature 'a '((identifier) @font-lock-variable-name-face) \
            :language 'c :feature 'b :override t '((number_literal) @font-lock-constant-face) \
            :language 'c :feature 'c :override 'append '((primitive_type) @font-lock-type-face) \
            :language 'c :feature 'd :override 'prepend '((primitive_type) @bold) \
            :language 'c :feature 'e :override 'keep '((identifier) @italic) \
            :language 'c :feature 'f '((declaration declarator: (_) @tf-call)) \
            :language 'c :feature 'g '(((identifier) @font-lock-keyword-face (:pred tf-pred @font-lock-keyword-face))))) \
        (defalias 'tf-run (lambda () \
          (setq tf-order nil) \
          (with-silent-modifications (remove-text-properties (point-min) (point-max) '(face nil))) \
          (treesit-font-lock-fontify-region 5 40) \
          (list (format \"%S\" (buffer-string)) (reverse tf-order)))))");
    vm.eval_source(&setup).unwrap();
    let run = |vm: &mut Vm| vm.eval_source("(tf-run)").and_then(romacs_vm::Local::display).unwrap();
    let ours = run(&mut vm);
    assert_eq!(vm.eval_source("(and (string-match-p \"romacs-treesit-font-lock\" (symbol-file 'treesit-font-lock-fontify-region)) t)")
        .and_then(romacs_vm::Local::display).unwrap(), "t", "Romacs's definition ran first");
    vm.eval_source("(dolist (name '(treesit-font-lock-fontify-region treesit--font-lock-fontify-region-1)) \
        (let ((form (with-temp-buffer \
          (insert-file-contents (locate-library \"treesit.el\")) \
          (re-search-forward (concat \"^(defun \" (regexp-quote (symbol-name name)) \" \")) (goto-char (match-beginning 0)) \
          (read (current-buffer))))) \
          (defalias name (eval (cons 'lambda (cddr form)) t))))").unwrap();
    let gnus = run(&mut vm);
    assert_eq!(ours, gnus);
    assert!(ours.contains("(call \"init_declarator\" nil 5 40)") && ours.contains("(bold font-lock-type-face)"), "the run exercised what it names: {ours}");
}

#[test]
fn four_capture_names_reach_lisp_and_font_lock_in_query_order() {
    let mut vm = gnu_lisp(&[]);
    let source = r#"
      (progn
        (require 'treesit)
        (with-temp-buffer
          (insert "int n = 1;")
          (let* ((parser (treesit-parser-create 'c))
                 (raw "(number_literal) @a @b @c @d")
                 (eager (treesit-query-compile 'c raw t))
                 (lazy (treesit-query-compile 'c '((number_literal) @a @b @c @d)))
                 (names (lambda (query) (mapcar #'car (treesit-query-capture parser query)))))
            (defvar ts-four-capture-order nil)
            (dolist (name '(ts-capture-a ts-capture-b ts-capture-c ts-capture-d))
              (fset name `(lambda (&rest _) (push ',name ts-four-capture-order))))
            (setq-local treesit-primary-parser parser)
            (setq-local treesit-font-lock-settings
                        (treesit-font-lock-rules
                         :language 'c :feature 'query
                         '((number_literal) @ts-capture-a @ts-capture-b
                           @ts-capture-c @ts-capture-d)))
            (treesit-font-lock-fontify-region (point-min) (point-max))
            (list (funcall names raw) (funcall names eager) (funcall names lazy)
                  (reverse ts-four-capture-order)))))
    "#;
    let value = vm.eval_source(source).and_then(romacs_vm::Local::display);
    assert_eq!(
        value.as_deref(),
        Ok("((a b c d) (a b c d) (a b c d) (ts-capture-a ts-capture-b ts-capture-c ts-capture-d))")
    );
}

/// romacs-treesit-code.el: a code block takes its language's faces in front
/// of the faces it has, as a buffer of its own would give them, so an
/// unclosed brace in one block leaves the next alone; a block that grows
/// takes the faces of what it grew by; text in no buffer gets the same; a
/// language with no grammar or mode leaves the text alone.
#[test]
fn code_blocks_take_their_languages_faces() {
    let mut vm = gnu_lisp(&[]);
    vm.eval_source("(load \"romacs-treesit-code\" nil t)").unwrap();
    let setup = format!("(progn {SYSTEM_SETUP} \
        (set-buffer (get-buffer-create \"md\")) \
        (insert \"intro\\nint b = {{\\nint c;\\n\") \
        (put-text-property 1 (point-max) 'face 'shadow) \
        (setq md-b (cons 7 17) md-c (cons 17 23)) \
        (defalias 'md-faces (lambda (beg end) \
          (let (runs) (while (< beg end) (push (get-text-property beg 'face) runs) (setq beg (1+ beg))) (nreverse runs)))))");
    vm.eval_source(&setup).unwrap();
    let check = |vm: &mut Vm, form: &str| vm.eval_source(form).and_then(romacs_vm::Local::display).unwrap();
    assert_eq!(check(&mut vm, "(list (romacs-treesit-fontify-code 'c (car md-b) (cdr md-b)) \
        (romacs-treesit-fontify-code 'c (car md-c) (cdr md-c)) \
        (equal (md-faces (car md-c) (cdr md-c)) \
               (let ((alone (romacs-treesit-fontify-string 'c (propertize \"int c;\" 'face 'shadow)))) \
                 (with-temp-buffer (insert alone) (md-faces 1 (point-max))))) \
        (get-text-property (car md-c) 'face))"), "(nil nil t (font-lock-type-face shadow))");
    assert_eq!(check(&mut vm, "(progn (goto-char (cdr md-c)) (insert \"int d;\") \
        (put-text-property (cdr md-c) (point) 'face 'shadow) \
        (romacs-treesit-fontify-code 'c (car md-c) (point) (cdr md-c)) \
        (list (get-text-property (cdr md-c) 'face) (get-text-property (1- (cdr md-c)) 'face)))"),
        "((font-lock-type-face shadow) shadow)");
    assert_eq!(check(&mut vm, "(let ((before (buffer-string))) \
        (list (romacs-treesit-fontify-code 'no-such-language 1 6) (equal-including-properties before (buffer-string))))"), "(nil t)");
    // No user hook runs for the hidden buffer; its owner's mode change, or
    // killing the owner, kills it.
    assert_eq!(check(&mut vm, "(let ((runs 0)) \
        (add-hook 'change-major-mode-hook (lambda () (setq runs (1+ runs)))) \
        (add-hook 'after-change-major-mode-hook (lambda () (setq runs (1+ runs)))) \
        (with-current-buffer (get-buffer-create \"owner\") (insert \"int x;\") (setq runs 0) (romacs-treesit-fontify-code 'c 1 7) \
          (let ((hidden (cdr (assq 'c romacs-treesit--code-buffers))) (during runs)) \
            (fundamental-mode) \
            (list during (romacs-treesit-code-language-p 'c) (romacs-treesit-code-language-p 'no-such-language) \
                  (buffer-live-p hidden) \
                  (progn (romacs-treesit-fontify-code 'c 1 7) \
                         (let ((again (cdr (assq 'c romacs-treesit--code-buffers)))) (kill-buffer) (buffer-live-p again)))))))"),
        "(0 t nil nil nil)");
}

/// `redisplay' between a deferred frame and the next tells the hooks what
/// changed: the next frame does not tell them again.
#[test]
fn redisplay_after_a_deferred_frame_settles_the_hooks() {
    let mut vm = gnu_lisp(&[]);
    vm.eval_source("(require 'treesit)").unwrap();
    vm.set_layout_host(Some(Box::new(Cells)));
    let setup = format!("(progn {SYSTEM_SETUP} \
        (setq noninteractive nil seen nil) \
        (defvar romacs-treesit-show-before-parse 8) (setq romacs-treesit-show-before-parse 8) \
        (set-window-buffer nil (get-buffer-create \"ts\")) (set-buffer \"ts\") (insert \"int a;\\n\") \
        (treesit-parser-create 'c) \
        (setq fontification-functions (list (lambda (pos) (put-text-property pos (point-max) 'fontified t)))) \
        (with-current-buffer (get-buffer-create \"other\") (insert \"some text\")) \
        (set-window-buffer (split-window) \"other\") \
        (add-hook 'pre-redisplay-functions (lambda (w) (push (buffer-name (window-buffer w)) seen))))");
    vm.eval_source(&setup).unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    vm.eval_source("(progn (insert \"x\") (set-window-point (next-window) 3))").unwrap();
    vm.defer_parse().unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    assert!(vm.deferred_parse_done());
    vm.eval_source("(progn (setq seen nil) (redisplay))").unwrap();
    assert_eq!(vm.eval_source("(and (member \"other\" seen) t)").and_then(|v| v.display()).unwrap(), "t", "redisplay names the moved window");
    vm.eval_source("(setq seen nil)").unwrap();
    vm.defer_parse().unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    assert_eq!(vm.eval_source("(and (member \"other\" seen) t)").and_then(|v| v.display()).unwrap(), "nil", "and the next frame does not again");
}

/// VM2-TREESIT-HASH: `equal' nodes hash alike, so an `equal' table finds
/// them (GNU hashes the node object's address and misses).
#[test]
fn equal_nodes_hash_alike() {
    let mut vm = gnu_lisp(&[]);
    let source = format!("(progn {SYSTEM_SETUP} \
        (with-temp-buffer (insert \"int a;\") (let* ((root (treesit-parser-root-node (treesit-parser-create 'c))) \
          (a (treesit-node-child root 0)) (b (treesit-node-child root 0)) (table (make-hash-table :test 'equal))) \
          (puthash a 'found table) \
          (list (eq a b) (equal a b) (= (sxhash-equal a) (sxhash-equal b)) (gethash b table)))))");
    let value = vm.eval_source(&source).and_then(|v| v.display());
    assert_eq!(value.as_deref(), Ok("(nil t t found)"));
}

/// A predicate that edits the buffer and forces a reparse: GNU deletes the
/// tree its cursor walks (a use-after-free that can crash the pin), so
/// these are checked against treesit.c's code instead: `#pred?' signals
/// `(treesit-query-error FN)` (`treesit.c:3860`), a search predicate
/// `(treesit-buffer_changed FN)` (`treesit_pred_with_guard`).
#[test]
fn reparsing_predicates_signal_as_treesit_c() {
    let mut vm = gnu_lisp(&[]);
    let source = format!("(progn {SYSTEM_SETUP} \
        (defalias 'treesit-test-reparse (lambda (n) (insert \"x\") (treesit-parser-root-node (treesit-node-parser n)) t)) \
        (with-temp-buffer (insert \"int a[] = {{1, 2}};\") (let ((root (treesit-parser-root-node (treesit-parser-create 'c)))) \
          (list (condition-case e (treesit-query-capture root '((((number_literal) @n) (:pred treesit-test-reparse @n)))) (error e)) \
                (condition-case e (treesit-search-subtree (treesit-parser-root-node (car (treesit-parser-list))) 'treesit-test-reparse) (error e))))))");
    let value = vm.eval_source(&source).and_then(|v| v.display());
    assert_eq!(value.as_deref(), Ok("((treesit-query-error treesit-test-reparse) (treesit-buffer_changed treesit-test-reparse))"));
}

/// A window waiting for its buffer's first parse takes stopgap faces:
/// strings and comments as the syntax table finds them (a doc comment as
/// the mode's comment rule matches it), and the keyword tokens of the
/// mode's enabled font-lock rules, matched by case as whole tokens;
/// nothing structural, no rule of a feature that is off, and no
/// `syntax-propertize`, which may ask for the tree.
#[test]
fn a_window_waiting_for_its_first_parse_takes_lexical_faces() {
    let mut vm = gnu_lisp(&[]);
    vm.eval_source("(require 'treesit)").unwrap();
    let source = format!("(progn {SYSTEM_SETUP} (load \"romacs-treesit\") \
        (with-temp-buffer \
          (set-window-buffer nil (current-buffer)) \
          (let ((table (make-syntax-table))) \
            (modify-syntax-entry ?/ \". 124b\" table) (modify-syntax-entry ?* \". 23\" table) \
            (modify-syntax-entry ?\\n \"> b\" table) (set-syntax-table table)) \
          (setq-local treesit-font-lock-settings \
            (treesit-font-lock-rules \
              :language 'c :feature 'comment \
              '(((comment) @font-lock-doc-face (:match \"\\\\`/\\\\*\\\\*\" @font-lock-doc-face)) (comment) @font-lock-comment-face) \
              :language 'c :feature 'keyword '([\"return\" \"if\"] @font-lock-keyword-face) \
              :language 'c :feature 'operator '([\"+\"] @font-lock-operator-face) \
              :language 'c :feature 'delimiter '([\";\"] @font-lock-delimiter-face))) \
          (setf (nth 1 (nth 3 treesit-font-lock-settings)) nil) \
          (setq-local syntax-propertize-function (lambda (&rest _) (error \"stopgap propertized\"))) \
          (setq-local parse-sexp-lookup-properties t) (setq syntax-propertize--done 1) \
          (insert \"/** doc */ /* plain */ int f (int a) {{ if (a) return a + 1; Return xif; \\\"if x\\\"; }}\") \
          (romacs-treesit--stopgap (selected-window) (point-min) (point-max)) \
          (mapcar (lambda (word) (goto-char (point-min)) (let ((case-fold-search nil)) (search-forward word)) (get-text-property (1- (match-end 0)) 'face)) \
                  '(\"doc\" \"plain\" \"int\" \"if\" \"return\" \"+\" \";\" \"Return\" \"xif\" \"if x\"))))");
    let value = vm.eval_source(&source).and_then(romacs_vm::Local::display);
    assert_eq!(value.as_deref(), Ok("(font-lock-doc-face font-lock-comment-face nil font-lock-keyword-face font-lock-keyword-face font-lock-operator-face nil nil nil font-lock-string-face)"));
}

/// `romacs--treesit-subtree-exceeds' tells what `treesit-subtree-stat'
/// does against a depth and a width, for a wide tree, a deep one and a
/// small one, on each side of their numbers.
#[test]
fn subtree_exceeds_agrees_with_subtree_stat() {
    let mut vm = gnu_lisp(&[]);
    vm.eval_source("(require 'treesit)").unwrap();
    let source = format!("(progn {SYSTEM_SETUP} \
        (let (out) \
          (dolist (text (list (mapconcat (lambda (i) (format \"int a%d;\" i)) (number-sequence 1 50) \"\\n\") \
                              (concat \"int f(void) {{\" (make-string 30 ?{{) (make-string 30 ?}}) \"}}\") \
                              \"int a;\")) \
            (with-temp-buffer \
              (insert text) \
              (let* ((root (treesit-parser-root-node (treesit-parser-create 'c))) (stat (treesit-subtree-stat root))) \
                (dolist (d (list 0 (1- (car stat)) (car stat))) \
                  (dolist (w (list 0 (1- (cadr stat)) (cadr stat))) \
                    (unless (eq (romacs--treesit-subtree-exceeds root d w) (or (> (car stat) d) (> (cadr stat) w))) \
                      (push (list text d w stat) out))))))) \
          out))");
    let value = vm.eval_source(&source).and_then(romacs_vm::Local::display);
    assert_eq!(value.as_deref(), Ok("nil"));
}

/// A VM with a C buffer of LINES functions named NAME, shown in the selected
/// window when SHOWN, with a parser created by Lisp (as a mode's body does)
/// and no early parse, and a background wake so frames start threads.
fn first_parse_vm(name: &str, lines: usize, shown: bool) -> Vm {
    let mut vm = gnu_lisp(&[]);
    vm.set_gc_stress(0);
    vm.eval_source("(require 'treesit)").unwrap();
    let show = if shown { format!("(set-window-buffer nil (get-buffer \"{name}\"))") } else { String::new() };
    vm.eval_source(&format!("(progn {SYSTEM_SETUP} \
        (with-current-buffer (get-buffer-create \"{name}\") \
          (dotimes (i {lines}) (insert (format \"int f%d (int a) {{ return a + %d; }}\\n\" i i))) \
          (setq treesit-test-parser (treesit-parser-create 'c))) \
        {show})")).unwrap();
    vm.set_background_wake(std::sync::Arc::new(|| {}));
    vm
}

/// One frame as the session's loop builds it, the parse deferred.
fn deferred_frame(vm: &mut Vm) -> bool {
    vm.defer_parse().unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    vm.deferred_parse_done()
}

/// Wait for the current buffer's thread parse to land, then land it.
fn wait_landed(vm: &mut Vm, buffer: &str) {
    for _ in 0..40_000 {
        let parsing = vm.eval_source(&format!("(with-current-buffer \"{buffer}\" (romacs--treesit-parsing-p))")).unwrap().display().unwrap();
        if parsing == "nil" {
            vm.land_treesit();
            return;
        }
        std::thread::sleep(std::time::Duration::from_micros(500));
    }
    panic!("the first parse never landed");
}

/// Whether the parser's tree is the one a parse of the buffer's text gives,
/// parsed in a buffer of its own, where no tree of this one is shared.
fn tree_is_a_parse(vm: &mut Vm, buffer: &str) -> String {
    vm.eval_source(&format!("(with-current-buffer \"{buffer}\" \
        (equal (treesit-node-string (treesit-parser-root-node treesit-test-parser)) \
               (let ((text (buffer-string))) \
                 (with-temp-buffer (insert text) (treesit-node-string (treesit-parser-root-node (treesit-parser-create 'c)))))))"))
        .and_then(romacs_vm::Local::display).unwrap()
}

/// A shown buffer whose parser has no tree and whose visit started no early
/// parse (a buffer restored unseen, a mode Lisp set) takes its first parse
/// on a thread at the frame that shows it: the window waits in stopgap
/// faces, the evaluator parses nothing, and the tree that lands is a
/// parse's own.
#[test]
fn a_shown_buffer_without_a_tree_takes_its_first_parse_off_the_evaluator() {
    let mut vm = first_parse_vm("ts-first", 4000, true);
    let before = romacs_vm::treesit_parses_on_this_thread();
    deferred_frame(&mut vm);
    wait_landed(&mut vm, "ts-first");
    while deferred_frame(&mut vm) {}
    assert_eq!(tree_is_a_parse(&mut vm, "ts-first"), "t");
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), before + 1,
        "the evaluator parsed only the check's own buffer, not the first parse");
}

/// A parser made while its buffer was widened, then narrowed before the
/// buffer is shown (as warm-restart's wake leaves a restored buffer), parses
/// the accessible text on its thread: the tree that lands is the one the
/// query wants, and the evaluator parses nothing.
#[test]
fn a_first_parse_on_a_thread_reads_the_accessible_text() {
    let mut vm = first_parse_vm("ts-narrow", 4000, false);
    vm.eval_source("(with-current-buffer \"ts-narrow\" (goto-char (point-min)) (forward-line 100) \
        (narrow-to-region (point) (progn (forward-line 2000) (point))))").unwrap();
    vm.eval_source("(set-window-buffer nil (get-buffer \"ts-narrow\"))").unwrap();
    let before = romacs_vm::treesit_parses_on_this_thread();
    deferred_frame(&mut vm);
    wait_landed(&mut vm, "ts-narrow");
    while deferred_frame(&mut vm) {}
    assert_eq!(tree_is_a_parse(&mut vm, "ts-narrow"), "t");
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), before + 1,
        "the evaluator parsed only the check's own buffer, not the narrowed text again");
}

/// A first parse that finds every parse thread busy waits for one: the
/// window shows the text, Lisp sees a parse pending, and the frame after a
/// thread ends starts it on its thread. The evaluator never parses it.
#[test]
fn a_first_parse_waits_for_a_free_thread() {
    // The threads are the process's: hold them in a process of its own.
    const CHILD: &str = "ROMACS_TREESIT_SLOTS_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let own = own_test::name(module_path!(), "a_first_parse_waits_for_a_free_thread");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &own, "--nocapture", "--test-threads", "1"]).env(CHILD, "1").output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "child: {}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return;
    }
    let mut vm = first_parse_vm("ts-wait", 400, false);
    // Four early parses of large texts hold every thread.
    vm.eval_source("(let ((text (apply #'concat (make-list 64000 \"int g (int a) { return a - 1; }\\n\")))) \
        (dotimes (n 4) (with-current-buffer (get-buffer-create (format \"ts-hold-%d\" n)) (insert text))) \
        (dotimes (n 4) (with-current-buffer (format \"ts-hold-%d\" n) (romacs--treesit-parse-early 'c))))").unwrap();
    let held = vm.eval_source("(let ((n 0)) (dotimes (i 4) (with-current-buffer (format \"ts-hold-%d\" i) \
        (when (romacs--treesit-parsing-p) (setq n (1+ n))))) n)").unwrap().display().unwrap();
    assert_eq!(held, "4", "every parse thread is busy");
    vm.eval_source("(set-window-buffer nil (get-buffer \"ts-wait\"))").unwrap();
    let before = romacs_vm::treesit_parses_on_this_thread();
    deferred_frame(&mut vm);
    let waiting = vm.eval_source("(with-current-buffer \"ts-wait\" (romacs--treesit-parsing-p))").unwrap().display().unwrap();
    assert_eq!(waiting, "t", "the buffer waits for a thread");
    for _ in 0..40_000 {
        if vm.eval_source("(with-current-buffer \"ts-hold-3\" (romacs--treesit-parsing-p))").unwrap().display().unwrap() == "nil" { break; }
        std::thread::sleep(std::time::Duration::from_micros(500));
    }
    // A thread's end wakes the frame, which starts the waiting parse. The
    // landing is recorded just after the result is sent: wait for it.
    let mut woke = false;
    for _ in 0..40_000 {
        if vm.land_treesit() { woke = true; break; }
        std::thread::sleep(std::time::Duration::from_micros(500));
    }
    assert!(woke, "the ended threads wake the waiting window");
    deferred_frame(&mut vm);
    wait_landed(&mut vm, "ts-wait");
    while deferred_frame(&mut vm) {}
    assert_eq!(tree_is_a_parse(&mut vm, "ts-wait"), "t");
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), before + 1, "the evaluator parsed only the check's own buffer");
}

/// A buffer no frame shows is not parsed at all: frames of other buffers
/// start no parse of it, on any thread, and the frame that first shows it
/// starts exactly one, off the evaluator. The parses are counted in a
/// process of its own, as other tests parse alongside.
#[test]
fn a_buffer_no_frame_shows_is_never_parsed() {
    const CHILD: &str = "ROMACS_TREESIT_UNSHOWN_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let own = own_test::name(module_path!(), "a_buffer_no_frame_shows_is_never_parsed");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &own, "--nocapture", "--test-threads", "1"]).env(CHILD, "1").output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "child: {}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return;
    }
    let mut vm = first_parse_vm("ts-unseen", 400, false);
    let (before, evaluator) = (romacs_vm::treesit_parses_in_process(), romacs_vm::treesit_parses_on_this_thread());
    for _ in 0..5 {
        deferred_frame(&mut vm);
    }
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(romacs_vm::treesit_parses_in_process(), before, "frames of other buffers parsed the unseen one");
    vm.eval_source("(set-window-buffer nil (get-buffer \"ts-unseen\"))").unwrap();
    deferred_frame(&mut vm);
    wait_landed(&mut vm, "ts-unseen");
    while deferred_frame(&mut vm) {}
    assert_eq!(romacs_vm::treesit_parses_in_process(), before + 1, "showing it parsed it once");
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), evaluator, "and not on the evaluator");
}

/// Edits that keep the text's length, so the region a thread's tree covers
/// still matches: each turns a parameter into a pointer, a different tree.
const SAME_LENGTH_EDITS: &str = "(dolist (at (list (point-min) (/ (point-max) 2) (- (point-max) 40))) \
    (goto-char at) (forward-line 0) (search-forward \"(int \") (delete-char -1) (insert \"*\"))";

/// Edits that change the text's length at its start, middle and end.
const RESIZING_EDITS: &str = "(goto-char (point-min)) (insert \"struct s { int x; };\\n\") \
    (goto-char (/ (point-max) 2)) (forward-line 0) (delete-region (point) (progn (forward-line 3) (point))) \
    (insert \"static int g (void) { return 0; }\\n\") \
    (goto-char (point-max)) (insert \"int last (int b) { return b; }\\n\")";

/// A VM whose shown buffer NAME, of about xdisp.c's size, has its first
/// parse on a thread, then takes EDITS while that parse runs: edits the
/// thread's tree never saw.
fn edited_during_first_parse(name: &str, edits: &str) -> Vm {
    let mut vm = first_parse_vm(name, 32_000, true);
    deferred_frame(&mut vm);
    vm.eval_source(&format!("(with-current-buffer \"{name}\" \
        (unless (romacs--treesit-parsing-p) (error \"the first parse is not on its thread\")) \
        {edits} \
        (unless (romacs--treesit-parsing-p) (error \"the parse ended before the edits\")))")).unwrap();
    vm
}

/// The frames after EDITS made during NAME's first parse land a tree that
/// is the edited text's own, with no parse on the evaluator.
fn frames_land_the_edited_tree(name: &str, edits: &str) {
    let mut vm = edited_during_first_parse(name, edits);
    let before = romacs_vm::treesit_parses_on_this_thread();
    for _ in 0..8 {
        wait_landed(&mut vm, name);
        while deferred_frame(&mut vm) {}
        let parsing = vm.eval_source(&format!("(with-current-buffer \"{name}\" (romacs--treesit-parsing-p))"))
            .unwrap().display().unwrap();
        if parsing == "nil" { break; }
    }
    assert_eq!(tree_is_a_parse(&mut vm, name), "t", "the frames' tree is the edited text's");
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), before + 1,
        "the evaluator parsed only the check's own buffer");
}

/// Edits made while a first parse runs on its thread reach the tree the
/// frames then use: the landed tree, behind the text, takes the edits and
/// parses again on a thread from there.
#[test]
fn edits_during_a_first_parse_reach_the_tree_the_frames_land() {
    frames_land_the_edited_tree("ts-edit-frame", SAME_LENGTH_EDITS);
}

/// Edits that move the text's end during a first parse on its thread also
/// reach the tree the frames land.
#[test]
fn resizing_edits_during_a_first_parse_reach_the_tree_the_frames_land() {
    frames_land_the_edited_tree("ts-edit-resize", RESIZING_EDITS);
}

/// Edits made while a first parse runs on its thread reach the tree a query
/// then asks for: the query waits for the thread and parses the edits from
/// the tree it gives.
#[test]
fn edits_during_a_first_parse_reach_the_tree_a_query_gets() {
    let mut vm = edited_during_first_parse("ts-edit-query", SAME_LENGTH_EDITS);
    assert_eq!(tree_is_a_parse(&mut vm, "ts-edit-query"), "t", "the query's tree is the edited text's");
}

/// A visit's early parse feeds every parser of the text: the parser that
/// takes its tree first has it, and its twin, asked after a frame, copies
/// it. No frame starts a second first parse for the twin. The parses are
/// counted in a process of its own.
#[test]
fn a_twin_of_the_early_parses_parser_copies_its_tree() {
    const CHILD: &str = "ROMACS_TREESIT_EARLY_TWIN_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let own = own_test::name(module_path!(), "a_twin_of_the_early_parses_parser_copies_its_tree");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &own, "--nocapture", "--test-threads", "1"]).env(CHILD, "1").output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "child: {}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return;
    }
    let mut vm = gnu_lisp(&[]);
    vm.set_gc_stress(0);
    vm.eval_source("(require 'treesit)").unwrap();
    let before = romacs_vm::treesit_parses_in_process();
    vm.eval_source(&format!("(progn {SYSTEM_SETUP} \
        (with-current-buffer (get-buffer-create \"ts-early-twin\") \
          (dotimes (i 4000) (insert (format \"int f%d (int a) {{ return a + %d; }}\\n\" i i))) \
          (romacs--treesit-parse-early 'c) \
          (setq treesit-test-parser (treesit-parser-create 'c) treesit-test-twin (treesit-parser-create 'c nil t 'twin))) \
        (set-window-buffer nil (get-buffer \"ts-early-twin\")))")).unwrap();
    vm.set_background_wake(std::sync::Arc::new(|| {}));
    deferred_frame(&mut vm);
    vm.eval_source("(with-current-buffer \"ts-early-twin\" (treesit-parser-root-node treesit-test-parser))").unwrap();
    while deferred_frame(&mut vm) {}
    deferred_frame(&mut vm);
    vm.eval_source("(with-current-buffer \"ts-early-twin\" (treesit-parser-root-node treesit-test-twin))").unwrap();
    while deferred_frame(&mut vm) {}
    assert_eq!(romacs_vm::treesit_parses_in_process(), before + 1, "the early parse was the text's only parse");
    assert_eq!(tree_is_a_parse(&mut vm, "ts-early-twin"), "t");
}

/// A text whose only tree is an included-range parser's still gives a
/// whole-text parser its first parse on a thread: that tree is no twin it
/// could copy. The evaluator parses nothing for it.
#[test]
fn a_tree_of_part_of_the_text_leaves_a_whole_parsers_first_parse_on_a_thread() {
    let mut vm = first_parse_vm("ts-part", 4000, false);
    vm.eval_source("(with-current-buffer \"ts-part\" \
        (let ((part (treesit-parser-create 'c nil t 'part))) \
          (treesit-parser-set-included-ranges part '((1 . 200))) \
          (treesit-parser-root-node part)) \
        (setq treesit-test-parser (treesit-parser-create 'c nil t 'whole)))").unwrap();
    // The parser first_parse_vm made sees the whole text too: drop it.
    vm.eval_source("(with-current-buffer \"ts-part\" (dolist (p (treesit-parser-list nil nil t)) \
        (unless (memq (treesit-parser-tag p) '(part whole)) (treesit-parser-delete p))))").unwrap();
    vm.eval_source("(set-window-buffer nil (get-buffer \"ts-part\"))").unwrap();
    let before = romacs_vm::treesit_parses_on_this_thread();
    deferred_frame(&mut vm);
    wait_landed(&mut vm, "ts-part");
    while deferred_frame(&mut vm) {}
    assert_eq!(tree_is_a_parse(&mut vm, "ts-part"), "t");
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), before + 1,
        "the evaluator parsed only the check's own buffer, not the whole parser's first parse");
}

/// A visited text's early parse feeds the whole-text parser, and an
/// included-range parser beside it, shown, parses its part on a thread:
/// one whole-text parse in all, the early one, and none on the evaluator.
/// The parses are counted in a process of its own.
#[test]
fn a_fresh_visit_with_a_part_parser_parses_the_whole_text_once() {
    const CHILD: &str = "ROMACS_TREESIT_FRESH_PART_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let own = own_test::name(module_path!(), "a_fresh_visit_with_a_part_parser_parses_the_whole_text_once");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &own, "--nocapture", "--test-threads", "1"]).env(CHILD, "1").output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "child: {}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return;
    }
    let mut vm = gnu_lisp(&[]);
    vm.set_gc_stress(0);
    vm.eval_source("(require 'treesit)").unwrap();
    let (before, evaluator) = (romacs_vm::treesit_parses_in_process(), romacs_vm::treesit_parses_on_this_thread());
    vm.eval_source(&format!("(progn {SYSTEM_SETUP} \
        (with-current-buffer (get-buffer-create \"ts-fresh-part\") \
          (dotimes (i 4000) (insert (format \"int f%d (int a) {{ return a + %d; }}\\n\" i i))) \
          (romacs--treesit-parse-early 'c) \
          (setq treesit-test-parser (treesit-parser-create 'c)) \
          (setq treesit-test-part (treesit-parser-create 'c nil t 'part)) \
          (treesit-parser-set-included-ranges treesit-test-part '((1 . 200)))) \
        (set-window-buffer nil (get-buffer \"ts-fresh-part\")))")).unwrap();
    vm.set_background_wake(std::sync::Arc::new(|| {}));
    deferred_frame(&mut vm);
    vm.eval_source("(with-current-buffer \"ts-fresh-part\" (treesit-parser-root-node treesit-test-parser))").unwrap();
    while deferred_frame(&mut vm) {}
    deferred_frame(&mut vm);
    wait_landed(&mut vm, "ts-fresh-part");
    while deferred_frame(&mut vm) {}
    vm.eval_source("(with-current-buffer \"ts-fresh-part\" (treesit-parser-root-node treesit-test-part))").unwrap();
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), evaluator, "the evaluator parsed nothing");
    assert_eq!(romacs_vm::treesit_parses_in_process(), before + 2, "the early parse of the whole text, and the part's");
    assert_eq!(tree_is_a_parse(&mut vm, "ts-fresh-part"), "t");
}

/// A VM showing buffer NAME of LINES functions whose visit's early parse fed
/// `treesit-test-parser', its twin `treesit-test-twin' never asked.
fn fresh_twins_vm(name: &str, lines: usize) -> Vm {
    let mut vm = gnu_lisp(&[]);
    vm.set_gc_stress(0);
    vm.eval_source("(require 'treesit)").unwrap();
    vm.eval_source(&format!("(progn {SYSTEM_SETUP} \
        (with-current-buffer (get-buffer-create \"{name}\") \
          (dotimes (i {lines}) (insert (format \"int f%d (int a) {{ return a + %d; }}\\n\" i i))) \
          (romacs--treesit-parse-early 'c) \
          (setq treesit-test-parser (treesit-parser-create 'c) treesit-test-twin (treesit-parser-create 'c nil t 'twin))) \
        (set-window-buffer nil (get-buffer \"{name}\")))")).unwrap();
    vm.set_background_wake(std::sync::Arc::new(|| {}));
    deferred_frame(&mut vm);
    vm.eval_source(&format!("(with-current-buffer \"{name}\" (treesit-parser-root-node treesit-test-parser))")).unwrap();
    while deferred_frame(&mut vm) {}
    vm
}

/// An edit after a fresh visit reparses the parser that was asked, and
/// starts no first parse for its twin nothing has asked, though the asked
/// parser's tree is behind the text until then: that twin parses when
/// asked, as before. The parses are counted in a process of its own.
#[test]
fn a_small_edit_starts_no_first_parse_for_a_twin_never_asked() {
    const CHILD: &str = "ROMACS_TREESIT_EDIT_TWIN_CHILD";
    const NAME: &str = "a_small_edit_starts_no_first_parse_for_a_twin_never_asked";
    if std::env::var_os(CHILD).is_none() {
        let own = own_test::name(module_path!(), NAME);
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &own, "--nocapture", "--test-threads", "1"]).env(CHILD, "1").output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "child: {}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return;
    }
    let before = romacs_vm::treesit_parses_in_process();
    let mut vm = fresh_twins_vm("ts-edit-twin", 4000);
    assert_eq!(romacs_vm::treesit_parses_in_process(), before + 1, "the early parse fed the asked parser");
    // A small edit: its frame starts the reparse on a thread (`start').
    vm.eval_source("(progn (defvar romacs-treesit-show-before-parse 8) (setq romacs-treesit-show-before-parse 8) \
        (with-current-buffer \"ts-edit-twin\" (goto-char 9) (insert \"x\")))").unwrap();
    let small = vm.eval_source("(with-current-buffer \"ts-edit-twin\" (romacs--treesit-parsing-p))").unwrap().display().unwrap();
    assert_eq!(small, "nil", "the edit starts no parse before its frame");
    assert_eq!(romacs_vm::treesit_parses_in_process(), before + 1);
    let evaluator = romacs_vm::treesit_parses_on_this_thread();
    deferred_frame(&mut vm);
    let started = vm.eval_source("(with-current-buffer \"ts-edit-twin\" (romacs--treesit-parsing-p))").unwrap().display().unwrap();
    // A quick reparse may finish before Lisp asks whether it is pending.
    assert!(started == "t" || romacs_vm::treesit_parses_in_process() == before + 2,
            "the edit's frame started its reparse on a thread");
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), evaluator, "the evaluator did not parse");
    for _ in 0..3 {
        deferred_frame(&mut vm);
        wait_landed(&mut vm, "ts-edit-twin");
    }
    vm.eval_source("(with-current-buffer \"ts-edit-twin\" (treesit-parser-root-node treesit-test-parser))").unwrap();
    assert_eq!(romacs_vm::treesit_parses_in_process(), before + 2, "the early parse, and the asked parser's reparse alone");
    let compared = romacs_vm::treesit_comparisons_on_this_thread();
    vm.eval_source("(with-current-buffer \"ts-edit-twin\" (treesit-parser-root-node treesit-test-twin))").unwrap();
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), evaluator + 1, "FIRST cannot take the incremental twin");
    assert_eq!(romacs_vm::treesit_comparisons_on_this_thread(), compared, "FIRST has no old tree");
}

#[test]
fn twins_take_one_background_reparse_and_each_notify() {
    const CHILD: &str = "ROMACS_TREESIT_REPARSE_TWINS_CHILD";
    const NAME: &str = "twins_take_one_background_reparse_and_each_notify";
    if std::env::var_os(CHILD).is_none() {
        let own = own_test::name(module_path!(), NAME);
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &own, "--nocapture", "--test-threads", "1"]).env(CHILD, "1").output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "child: {}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return;
    }
    let mut vm = fresh_twins_vm("ts-reparse-twins", 4000);
    vm.eval_source("(with-current-buffer \"ts-reparse-twins\" \
        (treesit-parser-root-node treesit-test-twin) \
        (setq treesit-test-notifications nil romacs-treesit-show-before-parse 8) \
        (defalias 'treesit-test-notify (lambda (ranges parser) \
          (push (cons (treesit-parser-tag parser) ranges) treesit-test-notifications))) \
        (treesit-parser-add-notifier treesit-test-parser 'treesit-test-notify) \
        (treesit-parser-add-notifier treesit-test-twin 'treesit-test-notify))").unwrap();
    let before = romacs_vm::treesit_parses_in_process();
    let evaluator = romacs_vm::treesit_parses_on_this_thread();
    let compared = romacs_vm::treesit_comparisons_on_this_thread;
    let comparisons = compared();
    vm.eval_source("(with-current-buffer \"ts-reparse-twins\" (goto-char (point-min)) (insert \"static \"))").unwrap();
    deferred_frame(&mut vm);
    wait_landed(&mut vm, "ts-reparse-twins");
    let notified = vm.eval_source("(with-current-buffer \"ts-reparse-twins\" \
        (let ((first (treesit-parser-root-node treesit-test-parser)) \
              (second (treesit-parser-root-node treesit-test-twin))) \
          (and (equal (treesit-node-string first) (treesit-node-string second)) \
               (reverse treesit-test-notifications))))").unwrap().display().unwrap();
    assert_eq!(notified, "((nil (1 . 8)) (twin (1 . 8)))");
    assert_eq!(romacs_vm::treesit_parses_in_process(), before + 1, "both trees came from one native parse");
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), evaluator);
    assert_eq!(compared(), comparisons, "both notifiers take the worker comparison");
    deferred_frame(&mut vm);

    let before = romacs_vm::treesit_parses_in_process();
    vm.eval_source("(with-current-buffer \"ts-reparse-twins\" \
        (setq romacs-treesit-show-before-parse 32) (goto-char (point-min)) (delete-char 7))").unwrap();
    deferred_frame(&mut vm);
    // No frame restarted the now-behind worker before Lisp asked both parsers.
    let caught_up = vm.eval_source("(with-current-buffer \"ts-reparse-twins\" \
        (goto-char (point-min)) (insert \"extern \") \
        (let ((first (treesit-parser-root-node treesit-test-parser)) \
              (second (treesit-parser-root-node treesit-test-twin))) \
          (and (equal (treesit-node-string first) (treesit-node-string second)) \
               (string-prefix-p \"extern \" (treesit-node-text first)))))").unwrap().display().unwrap();
    assert_eq!(caught_up, "t");
    assert_eq!(romacs_vm::treesit_parses_in_process(), before + 2, "one worker and one catch-up parse");
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), evaluator + 1);
    assert_eq!(compared() - comparisons, 1, "the behind receipt needs a new comparison");
    twin_ranges::check_restarted_background_twins(&mut vm);
    check_background_twin_notifier_histories(&mut vm);
}

/// Twins ride one parse on a thread, and each holds its own copy of the
/// result: the parser that started the parse, leaving it (new ranges) and
/// then deleted before its twin asks, leaves the twin its tree. The
/// evaluator parses nothing for it.
#[test]
fn a_twin_keeps_the_shared_parse_its_starter_left() {
    const CHILD: &str = "ROMACS_TREESIT_TWIN_LEFT_CHILD";
    const NAME: &str = "a_twin_keeps_the_shared_parse_its_starter_left";
    if std::env::var_os(CHILD).is_none() {
        let own = own_test::name(module_path!(), NAME);
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &own, "--nocapture", "--test-threads", "1"]).env(CHILD, "1").output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "child: {}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return;
    }
    let mut vm = fresh_twins_vm("ts-twin-left", 4000);
    vm.eval_source("(with-current-buffer \"ts-twin-left\" \
        (treesit-parser-root-node treesit-test-twin) (setq romacs-treesit-show-before-parse 8))").unwrap();
    let before = romacs_vm::treesit_parses_in_process();
    let evaluator = romacs_vm::treesit_parses_on_this_thread();
    vm.eval_source("(with-current-buffer \"ts-twin-left\" (goto-char (point-min)) (insert \"static \"))").unwrap();
    deferred_frame(&mut vm);
    // The registry visits the newest parser first: the twin started the
    // parse, and the parser rode it.
    vm.eval_source("(with-current-buffer \"ts-twin-left\" \
        (treesit-parser-set-included-ranges treesit-test-twin '((1 . 2))) (treesit-parser-delete treesit-test-twin))").unwrap();
    wait_landed(&mut vm, "ts-twin-left");
    let rider = vm.eval_source("(with-current-buffer \"ts-twin-left\" \
        (string-prefix-p \"static int f0\" (treesit-node-text (treesit-parser-root-node treesit-test-parser))))")
        .unwrap().display().unwrap();
    assert_eq!(rider, "t");
    assert_eq!(romacs_vm::treesit_parses_in_process(), before + 1, "the rider's tree is the shared parse");
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), evaluator, "the evaluator parsed nothing");
}

fn check_background_twin_notifier_histories(vm: &mut Vm) {
    vm.eval_source("(with-current-buffer \"ts-reparse-twins\" \
        (setq romacs-treesit-show-before-parse 128) \
        (goto-char (point-min)) \
        (setq treesit-test-cut (line-end-position)) \
        (treesit-parser-set-included-ranges treesit-test-parser (list (cons (point) treesit-test-cut))) \
        (treesit-parser-root-node treesit-test-parser) \
        (treesit-parser-set-included-ranges treesit-test-parser nil) \
        (setq treesit-test-notifications nil))").unwrap();
    let before = romacs_vm::treesit_parses_in_process();
    let evaluator = romacs_vm::treesit_parses_on_this_thread();
    let comparisons = romacs_vm::treesit_comparisons_on_this_thread();
    vm.eval_source("(with-current-buffer \"ts-reparse-twins\" (insert \"/*x*/\"))").unwrap();
    deferred_frame(vm);
    let notified = vm.eval_source("(with-current-buffer \"ts-reparse-twins\" \
        (treesit-parser-root-node treesit-test-twin) \
        (treesit-parser-root-node treesit-test-parser) \
        (let ((part (cdr (assq nil treesit-test-notifications))) \
              (whole (cdr (assq 'twin treesit-test-notifications)))) \
          (list (length treesit-test-notifications) \
                (> (cdar (last part)) treesit-test-cut) whole)))").unwrap().display().unwrap();
    assert_eq!(notified, "(2 t ((1 . 6)))");
    assert_eq!(romacs_vm::treesit_parses_in_process(), before + 1, "both parsers now see the whole text");
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), evaluator, "the worker reparsed");
    assert_eq!(romacs_vm::treesit_comparisons_on_this_thread() - comparisons, 1,
               "only the parser with a different old tree compares on the evaluator");

    let parses = romacs_vm::treesit_parses_in_process();
    vm.eval_source("(with-current-buffer \"ts-reparse-twins\" (insert \"/*y*/\"))").unwrap();
    deferred_frame(vm);
    wait_landed(vm, "ts-reparse-twins");
    assert_eq!(romacs_vm::treesit_parses_in_process() - parses, 1, "a worker result is ready before kill");
    let comparisons = romacs_vm::treesit_comparisons_on_this_thread();
    let result = vm.eval_source("(progn (kill-buffer \"ts-reparse-twins\") \
        (condition-case e (treesit-node-string (treesit-parser-root-node treesit-test-twin)) (error (car e))))")
        .unwrap().display().unwrap();
    assert_eq!(result, "treesit-node-buffer-killed");
    assert_eq!(romacs_vm::treesit_comparisons_on_this_thread() - comparisons, 1,
               "a killed buffer compares against its own parse, discarding the worker receipt");
}

/// A twin asked after its buffer was narrowed is judged against the region
/// its query parses: the twin's whole-text tree is no copy for it, so the
/// frame gives it a first parse on a thread, and the evaluator parses
/// nothing for it.
#[test]
fn a_twin_narrowed_after_it_was_made_takes_its_first_parse_on_a_thread() {
    let mut vm = fresh_twins_vm("ts-narrow-twin", 4000);
    vm.eval_source("(with-current-buffer \"ts-narrow-twin\" (goto-char (point-min)) (forward-line 100) \
        (narrow-to-region (point) (progn (forward-line 2000) (point))))").unwrap();
    let before = romacs_vm::treesit_parses_on_this_thread();
    deferred_frame(&mut vm);
    wait_landed(&mut vm, "ts-narrow-twin");
    while deferred_frame(&mut vm) {}
    vm.eval_source("(with-current-buffer \"ts-narrow-twin\" (treesit-parser-root-node treesit-test-twin))").unwrap();
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), before, "the twin's first parse was on a thread");
}

/// A parser of an indirect buffer shares its base's text, but a frame that
/// shows the base starts no first parse for it: it parses when its own
/// buffer is shown and asks, on the evaluator, as a buffer with an indirect
/// relative takes no first parse on a thread (romacs#392). The parses are
/// counted in a process of its own.
#[test]
fn a_frame_of_the_base_buffer_starts_no_first_parse_for_an_indirect_one() {
    const CHILD: &str = "ROMACS_TREESIT_INDIRECT_CHILD";
    const NAME: &str = "a_frame_of_the_base_buffer_starts_no_first_parse_for_an_indirect_one";
    if std::env::var_os(CHILD).is_none() {
        let own = own_test::name(module_path!(), NAME);
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &own, "--nocapture", "--test-threads", "1"]).env(CHILD, "1").output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "child: {}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return;
    }
    let mut vm = first_parse_vm("ts-base", 4000, true);
    deferred_frame(&mut vm);
    wait_landed(&mut vm, "ts-base");
    while deferred_frame(&mut vm) {}
    vm.eval_source("(with-current-buffer (make-indirect-buffer \"ts-base\" \"ts-indirect\") \
        (setq treesit-test-parser (treesit-parser-create 'c)))").unwrap();
    let (before, evaluator) = (romacs_vm::treesit_parses_in_process(), romacs_vm::treesit_parses_on_this_thread());
    for _ in 0..5 {
        deferred_frame(&mut vm);
    }
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(romacs_vm::treesit_parses_in_process(), before, "frames of the base parsed the indirect buffer's parser");
    vm.eval_source("(set-window-buffer nil (get-buffer \"ts-indirect\"))").unwrap();
    deferred_frame(&mut vm);
    wait_landed(&mut vm, "ts-indirect");
    while deferred_frame(&mut vm) {}
    vm.eval_source("(with-current-buffer \"ts-indirect\" (treesit-parser-root-node treesit-test-parser))").unwrap();
    assert_eq!(romacs_vm::treesit_parses_in_process(), before + 1, "showing it parsed it once");
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), evaluator + 1, "on the evaluator, its text being shared");
}

/// A twin waiting for a free thread stops waiting once the parser that got
/// one has its tree: the twin copies it when asked, so the text is no
/// longer parsing though every thread is still busy.
#[test]
fn a_twin_waiting_for_a_thread_stops_when_it_can_copy() {
    const CHILD: &str = "ROMACS_TREESIT_TWIN_WAIT_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let own = own_test::name(module_path!(), "a_twin_waiting_for_a_thread_stops_when_it_can_copy");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &own, "--nocapture", "--test-threads", "1"]).env(CHILD, "1").output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "child: {}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return;
    }
    let mut vm = first_parse_vm("ts-twin-wait", 400, false);
    vm.eval_source("(with-current-buffer \"ts-twin-wait\" (setq treesit-test-twin (treesit-parser-create 'c nil t 'twin)))").unwrap();
    // Three early parses of large texts hold three of the four threads.
    vm.eval_source("(let ((text (apply #'concat (make-list 64000 \"int g (int a) { return a - 1; }\\n\")))) \
        (dotimes (n 3) (with-current-buffer (get-buffer-create (format \"ts-hold-%d\" n)) (insert text))) \
        (dotimes (n 3) (with-current-buffer (format \"ts-hold-%d\" n) (romacs--treesit-parse-early 'c))))").unwrap();
    let holding = "(let ((n 0)) (dotimes (i 3) (with-current-buffer (format \"ts-hold-%d\" i) \
        (when (romacs--treesit-parsing-p) (setq n (1+ n))))) n)";
    assert_eq!(vm.eval_source(holding).unwrap().display().unwrap(), "3", "three threads are busy");
    vm.eval_source("(set-window-buffer nil (get-buffer \"ts-twin-wait\"))").unwrap();
    deferred_frame(&mut vm);
    // The parser made last comes first in the text's list and took the last
    // thread; ask it, which waits for its tree.
    vm.eval_source("(with-current-buffer \"ts-twin-wait\" (treesit-parser-root-node treesit-test-twin))").unwrap();
    deferred_frame(&mut vm);
    assert_eq!(vm.eval_source(holding).unwrap().display().unwrap(), "3", "the threads are still busy");
    let parsing = vm.eval_source("(with-current-buffer \"ts-twin-wait\" (romacs--treesit-parsing-p))").unwrap().display().unwrap();
    assert_eq!(parsing, "nil", "the twin waits for no thread once it can copy");
    let before = romacs_vm::treesit_parses_on_this_thread();
    vm.eval_source("(with-current-buffer \"ts-twin-wait\" (treesit-parser-root-node treesit-test-parser))").unwrap();
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), before, "the waiting parser copied its twin's tree");
}

/// Lisp that asks for a tree while its first parse runs on a thread waits
/// for it, and a C-g ends the wait as it ends any wait: the query quits,
/// the parse runs on, and the next query gets its tree.
#[test]
fn a_query_waiting_on_a_thread_parse_quits_on_c_g() {
    // About xdisp.c's size: 1.3 MB of C.
    let mut vm = first_parse_vm("ts-quit", 32_000, true);
    vm.leave_busy();
    vm.defer_parse().unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    vm.enter_busy();
    let parsing = vm.eval_source("(with-current-buffer \"ts-quit\" (romacs--treesit-parsing-p))").unwrap().display().unwrap();
    assert_eq!(parsing, "t", "the first parse is on its thread");
    let signal = vm.quit_signal();
    let presser = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(20));
        signal.interrupt()
    });
    let asked = vm.eval_source("(with-current-buffer \"ts-quit\" \
        (condition-case nil (progn (treesit-parser-root-node treesit-test-parser) 'answered) (quit 'quit)))")
        .and_then(romacs_vm::Local::display).unwrap();
    assert!(presser.join().unwrap(), "the press was taken");
    assert_eq!(asked, "quit");
    wait_landed(&mut vm, "ts-quit");
    let before = romacs_vm::treesit_parses_on_this_thread();
    vm.eval_source("(treesit-parser-root-node treesit-test-parser)").unwrap();
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), before, "the next query reused the worker's tree");
    assert_eq!(tree_is_a_parse(&mut vm, "ts-quit"), "t", "the parse ran on, and the next query has the tree");
}

/// A first parse that lands after its buffer was killed is dropped: the
/// parser's query answers as for any parser of a killed buffer, which parses
/// on the evaluator what the dead buffer leaves. Every node of either then
/// signals `treesit-node-buffer-killed', so the parse count is what tells a
/// dropped tree from an installed one. The threads are a process of its own:
/// the thread's parse has run, off the evaluator, and has its result before
/// the kill.
#[test]
fn a_first_parse_of_a_killed_buffer_is_dropped() {
    const CHILD: &str = "ROMACS_TREESIT_KILLED_CHILD";
    const NAME: &str = "a_first_parse_of_a_killed_buffer_is_dropped";
    if std::env::var_os(CHILD).is_none() {
        let own = own_test::name(module_path!(), NAME);
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &own, "--nocapture", "--test-threads", "1"]).env(CHILD, "1").output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "child: {}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return;
    }
    let mut vm = first_parse_vm("ts-killed", 4000, true);
    let parsing = |vm: &mut Vm| vm.eval_source("(with-current-buffer \"ts-killed\" (romacs--treesit-parsing-p))").unwrap().display().unwrap();
    let (process, evaluator) = (romacs_vm::treesit_parses_in_process(), romacs_vm::treesit_parses_on_this_thread());
    deferred_frame(&mut vm);
    for _ in 0..40_000 {
        if parsing(&mut vm) == "nil" { break; }
        std::thread::sleep(std::time::Duration::from_micros(500));
    }
    assert_eq!(parsing(&mut vm), "nil", "the thread has its result");
    assert_eq!(romacs_vm::treesit_parses_in_process(), process + 1, "a thread parsed the text");
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), evaluator, "and not the evaluator");
    let answer = "(condition-case e (treesit-node-string (treesit-parser-root-node treesit-test-parser)) (error (list 'error (car e))))";
    vm.eval_source("(kill-buffer \"ts-killed\")").unwrap();
    let before = romacs_vm::treesit_parses_on_this_thread();
    let killed = vm.eval_source(answer).unwrap().display().unwrap();
    let killed_parses = romacs_vm::treesit_parses_on_this_thread() - before;
    vm.eval_source("(with-current-buffer (get-buffer-create \"ts-control\") (insert \"int f (int a) { return a; }\\n\") \
        (setq treesit-test-parser (treesit-parser-create 'c))) (kill-buffer \"ts-control\")").unwrap();
    let before = romacs_vm::treesit_parses_on_this_thread();
    let control = vm.eval_source(answer).unwrap().display().unwrap();
    let control_parses = romacs_vm::treesit_parses_on_this_thread() - before;
    assert_eq!(control, "(error treesit-node-buffer-killed)", "a killed buffer's node signals");
    assert_eq!(control_parses, 1, "a killed buffer's query parses once on the evaluator");
    assert_eq!(killed, control, "a killed buffer's parser answers as any killed buffer's does");
    assert_eq!(killed_parses, control_parses, "its query parses as any killed buffer's does: the thread's tree was dropped");
}

/// A killed indirect buffer's parser takes nothing of its live base's early
/// parse: its query parses as any killed buffer's does, and the base's own
/// parser still has that early tree. The threads are a process of its own,
/// so the early parse starts.
#[test]
fn a_killed_indirect_buffer_takes_nothing_of_its_bases_early_parse() {
    const CHILD: &str = "ROMACS_TREESIT_KILLED_INDIRECT_EARLY_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let own = own_test::name(module_path!(), "a_killed_indirect_buffer_takes_nothing_of_its_bases_early_parse");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &own, "--nocapture", "--test-threads", "1"]).env(CHILD, "1").output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "child: {}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return;
    }
    let mut vm = gnu_lisp(&[]);
    vm.set_gc_stress(0);
    vm.eval_source("(require 'treesit)").unwrap();
    vm.eval_source(&format!("(progn {SYSTEM_SETUP} \
        (with-current-buffer (get-buffer-create \"ts-s29\") \
          (dotimes (i 4000) (insert (format \"int f%d (int a) {{ return a + %d; }}\\n\" i i))) \
          (unless (romacs--treesit-parse-early 'c) (error \"the early parse did not start\"))) \
        (with-current-buffer (make-indirect-buffer \"ts-s29\" \"ts-s29-ind\") \
          (setq treesit-test-indirect (treesit-parser-create 'c))) \
        (kill-buffer \"ts-s29-ind\"))")).unwrap();
    let before = romacs_vm::treesit_parses_on_this_thread();
    vm.eval_source("(condition-case nil (treesit-parser-root-node treesit-test-indirect) (error nil))").unwrap();
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), before + 1, "the killed indirect parser parsed as a killed buffer's does");
    let before = romacs_vm::treesit_parses_on_this_thread();
    vm.eval_source("(with-current-buffer \"ts-s29\" (treesit-parser-root-node (treesit-parser-create 'c)))").unwrap();
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), before, "the base's parser took its early tree");
}

/// A killed indirect buffer's parser waits for no thread: its query parses
/// as any killed buffer's does, even once its base buffer is unibyte.
#[test]
fn a_killed_indirect_parser_waits_for_nothing_of_a_unibyte_base() {
    let mut vm = gnu_lisp(&[]);
    vm.set_gc_stress(0);
    vm.eval_source("(require 'treesit)").unwrap();
    vm.eval_source(&format!("(progn {SYSTEM_SETUP} \
        (with-current-buffer (get-buffer-create \"ts-s29u\") \
          (dotimes (i 4000) (insert (format \"int f%d (int a) {{ return a + %d; }}\\n\" i i))) \
          (romacs--treesit-parse-early 'c)) \
        (with-current-buffer (make-indirect-buffer \"ts-s29u\" \"ts-s29u-ind\") \
          (setq treesit-test-indirect (treesit-parser-create 'c))) \
        (kill-buffer \"ts-s29u-ind\") \
        (with-current-buffer \"ts-s29u\" (set-buffer-multibyte nil)))")).unwrap();
    let before = romacs_vm::treesit_parses_on_this_thread();
    let answer = vm.eval_source("(condition-case e (progn (treesit-parser-root-node treesit-test-indirect) 'answered) (error (car e)))")
        .unwrap().display().unwrap();
    assert_eq!(answer, "answered", "the query answered");
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), before + 1, "it parsed once on the evaluator, as a killed buffer's does");
}

/// A base buffer and its indirect buffer NAME-ind over LINES functions, the
/// indirect buffer with a C parser; the base fontified by a plain fontifier
/// that counts its runs and puts `bold' on what it fontifies, the indirect
/// buffer by one that asks its parser for the tree. With HOLD, four early
/// parses of large texts hold every thread.
fn relatives_vm(name: &str, lines: usize, hold: bool) -> Vm {
    let mut vm = gnu_lisp(&[]);
    vm.set_gc_stress(0);
    vm.eval_source("(require 'treesit)").unwrap();
    vm.eval_source(&format!("(progn {SYSTEM_SETUP} \
        (with-current-buffer (get-buffer-create \"{name}\") \
          (dotimes (i {lines}) (insert (format \"int f%d (int a) {{ return a + %d; }}\\n\" i i))) \
          (setq-local ts-fontified 0) \
          (setq-local fontification-functions (list (lambda (pos) (setq ts-fontified (1+ ts-fontified)) \
            (let ((end (min (point-max) (+ pos 2000)))) \
              (put-text-property pos end 'face 'bold) (put-text-property pos end 'fontified t)))))) \
        (with-current-buffer (make-indirect-buffer \"{name}\" \"{name}-ind\") \
          (setq treesit-test-parser (treesit-parser-create 'c)) \
          (setq-local fontification-functions (list (lambda (pos) (treesit-parser-root-node treesit-test-parser) \
            (let ((end (min (point-max) (+ pos 2000)))) \
              (put-text-property pos end 'face 'italic) (put-text-property pos end 'fontified t)))))))")).unwrap();
    vm.set_background_wake(std::sync::Arc::new(|| {}));
    if hold {
        vm.eval_source("(let ((text (apply #'concat (make-list 64000 \"int g (int a) { return a - 1; }\\n\")))) \
            (dotimes (n 4) (with-current-buffer (get-buffer-create (format \"ts-hold-%d\" n)) (insert text))) \
            (dotimes (n 4) (with-current-buffer (format \"ts-hold-%d\" n) (romacs--treesit-parse-early 'c))))").unwrap();
    }
    vm
}

/// The face at the start of BUFFER, and whether it reads as parsing.
fn face_and_parsing(vm: &mut Vm, buffer: &str) -> String {
    vm.eval_source(&format!("(with-current-buffer \"{buffer}\" (list (get-text-property (point-min) 'face) (romacs--treesit-parsing-p)))"))
        .unwrap().display().unwrap()
}

/// With every thread busy, a shown indirect buffer takes no first parse on a
/// thread and waits for none: its fontifier's query parses it, its window
/// takes its faces, and its base, shown after, fontifies with its own (S25,
/// the waiting case).
#[test]
fn a_shown_indirect_buffer_parses_when_asked_and_leaves_its_base_alone() {
    const CHILD: &str = "ROMACS_TREESIT_A_SHOWN_INDIRECT_BUFFER_PARSES_WHEN_ASKE";
    const NAME: &str = "a_shown_indirect_buffer_parses_when_asked_and_leaves_its_base_alone";
    if std::env::var_os(CHILD).is_none() {
        let own = own_test::name(module_path!(), NAME);
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &own, "--nocapture", "--test-threads", "1"]).env(CHILD, "1").output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "child: {}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return;
    }
    let mut vm = relatives_vm("ts-rel-wait", 400, true);
    vm.eval_source("(set-window-buffer nil (get-buffer \"ts-rel-wait-ind\"))").unwrap();
    deferred_frame(&mut vm);
    assert_eq!(face_and_parsing(&mut vm, "ts-rel-wait-ind"), "(italic nil)", "the indirect window took its faces");
    vm.eval_source("(progn (with-current-buffer \"ts-rel-wait\" (put-text-property (point-min) (point-max) 'fontified nil)) \
        (set-window-buffer nil (get-buffer \"ts-rel-wait\")))").unwrap();
    deferred_frame(&mut vm);
    assert_eq!(face_and_parsing(&mut vm, "ts-rel-wait"), "(bold nil)", "the base took its own faces");
    assert_eq!(tree_is_a_parse(&mut vm, "ts-rel-wait-ind"), "t");
}

/// A buffer whose first parse is on its thread when an indirect buffer of it
/// is cloned (`clone-indirect-buffer') stops deferring: its next frame runs its hooks and fontifies, its
/// query taking the thread's tree, so nothing parses on the evaluator (S25,
/// the running case).
#[test]
fn a_first_parse_running_when_its_buffer_gains_a_relative_defers_nothing() {
    const CHILD: &str = "ROMACS_TREESIT_A_FIRST_PARSE_RUNNING_WHEN_ITS_BUFFER_GA";
    const NAME: &str = "a_first_parse_running_when_its_buffer_gains_a_relative_defers_nothing";
    if std::env::var_os(CHILD).is_none() {
        let own = own_test::name(module_path!(), NAME);
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &own, "--nocapture", "--test-threads", "1"]).env(CHILD, "1").output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "child: {}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return;
    }
    let mut vm = first_parse_vm("ts-rel-run", 64000, true);
    vm.eval_source("(with-current-buffer \"ts-rel-run\" (setq-local ts-fontified 0) \
        (setq-local fontification-functions (list (lambda (pos) (setq ts-fontified (1+ ts-fontified)) \
          (treesit-parser-root-node treesit-test-parser) (put-text-property pos (min (point-max) (+ pos 2000)) 'fontified t)))))").unwrap();
    deferred_frame(&mut vm);
    let started = vm.eval_source("(with-current-buffer \"ts-rel-run\" (romacs--treesit-parsing-p))").unwrap().display().unwrap();
    assert_eq!(started, "t", "the first parse runs on its thread");
    vm.eval_source("(progn (with-current-buffer \"ts-rel-run\" (clone-indirect-buffer \"ts-rel-run-ind\" nil)) (setq ts-hooked 0) \
        (add-hook 'pre-redisplay-functions (lambda (_) (setq ts-hooked (1+ ts-hooked)))))").unwrap();
    vm.eval_source("(with-current-buffer \"ts-rel-run\" (put-text-property (point-min) (point-max) 'fontified nil))").unwrap();
    let before = romacs_vm::treesit_parses_on_this_thread();
    deferred_frame(&mut vm);
    let got = vm.eval_source("(list (with-current-buffer \"ts-rel-run\" (> ts-fontified 0)) (> ts-hooked 0) \
        (with-current-buffer \"ts-rel-run\" (romacs--treesit-parsing-p)))").unwrap().display().unwrap();
    assert_eq!(got, "(t t nil)", "the frame fontified, ran its hooks, and nothing reads as parsing");
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), before, "the query took the thread's tree");
    assert_eq!(tree_is_a_parse(&mut vm, "ts-rel-run"), "t");
}

/// With every thread busy, a `pre-redisplay-functions' hook that turns the
/// window from the base to its indirect buffer in the same frame leaves no
/// stopgap: the indirect window takes its faces in that frame, with or
/// without a tree of the text (S33, and S36 with the base's tree).
#[test]
fn an_indirect_buffer_a_hook_shows_takes_its_faces_in_that_frame() {
    const CHILD: &str = "ROMACS_TREESIT_AN_INDIRECT_BUFFER_A_HOOK_SHOWS_TAKES_IT";
    const NAME: &str = "an_indirect_buffer_a_hook_shows_takes_its_faces_in_that_frame";
    if std::env::var_os(CHILD).is_none() {
        let own = own_test::name(module_path!(), NAME);
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &own, "--nocapture", "--test-threads", "1"]).env(CHILD, "1").output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "child: {}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return;
    }
    for treed in [false, true] {
        let name = if treed { "ts-rel-hook-treed" } else { "ts-rel-hook" };
        let mut vm = relatives_vm(name, 400, true);
        if treed {
            vm.eval_source(&format!("(with-current-buffer \"{name}\" (treesit-parser-root-node (treesit-parser-create 'c)))")).unwrap();
        }
        vm.eval_source(&format!("(progn (set-window-buffer nil (get-buffer \"{name}\")) \
            (with-current-buffer \"{name}\" (put-text-property (point-min) (point-max) 'fontified nil)) \
            (setq ts-turned 0) \
            (add-hook 'pre-redisplay-functions (lambda (_) (when (= ts-turned 0) (setq ts-turned 1) \
              (set-window-buffer nil (get-buffer \"{name}-ind\"))))))")).unwrap();
        deferred_frame(&mut vm);
        assert_eq!(vm.eval_source("ts-turned").unwrap().display().unwrap(), "1", "the hook turned the window");
        assert_eq!(face_and_parsing(&mut vm, &format!("{name}-ind")), "(italic nil)", "the indirect window took its faces ({name})");
    }
}

/// With every thread busy, a base laid out beside its indirect buffer keeps
/// the faces its fontifier gave the shared text: the indirect pane takes no
/// stopgap over them, and once that pane is gone the base still shows them,
/// nothing reading as parsing (S37).
#[test]
fn a_base_beside_its_indirect_keeps_its_faces_once_the_indirect_pane_goes() {
    const CHILD: &str = "ROMACS_TREESIT_A_BASE_BESIDE_ITS_INDIRECT_KEEPS_ITS_FAC";
    const NAME: &str = "a_base_beside_its_indirect_keeps_its_faces_once_the_indirect_pane_goes";
    if std::env::var_os(CHILD).is_none() {
        let own = own_test::name(module_path!(), NAME);
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &own, "--nocapture", "--test-threads", "1"]).env(CHILD, "1").output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "child: {}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return;
    }
    let mut vm = relatives_vm("ts-rel-split", 400, true);
    vm.eval_source("(progn (delete-other-windows) (set-window-buffer nil (get-buffer \"ts-rel-split\")) \
        (set-window-buffer (split-window-right) (get-buffer \"ts-rel-split-ind\")))").unwrap();
    deferred_frame(&mut vm);
    vm.eval_source("(delete-other-windows (get-buffer-window \"ts-rel-split\"))").unwrap();
    deferred_frame(&mut vm);
    let face = vm.eval_source("(with-current-buffer \"ts-rel-split\" (list (memq (get-text-property (point-min) 'face) '(bold italic)) (get-text-property (point-min) 'fontified)))")
        .unwrap().display().unwrap();
    assert!(face.starts_with("((") && face.ends_with(" t)"), "the shared text keeps a fontifier's face and is fontified: {face}");
    assert_eq!(vm.eval_source("(with-current-buffer \"ts-rel-split\" (romacs--treesit-parsing-p))").unwrap().display().unwrap(), "nil");
}

#[test]
fn a_visit_starts_no_early_parse_for_shared_text() {
    const CHILD: &str = "ROMACS_TREESIT_EARLY_SHARED_CHILD";
    const NAME: &str = "a_visit_starts_no_early_parse_for_shared_text";
    if std::env::var_os(CHILD).is_none() {
        let own = own_test::name(module_path!(), NAME);
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &own, "--nocapture", "--test-threads", "1"]).env(CHILD, "1").output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "child: {}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return;
    }
    let mut vm = gnu_lisp(&[]);
    vm.eval_source("(require 'treesit)").unwrap();
    vm.set_background_wake(std::sync::Arc::new(|| {}));
    let started = vm.eval_source(&format!("(progn {SYSTEM_SETUP}
        (with-current-buffer (get-buffer-create \"ts-early-shared\")
          (insert \"int x;\")
          (make-indirect-buffer (current-buffer) \"ts-early-shared-ind\")
          (let ((shared (romacs--treesit-parse-early 'c)))
            (romacs--treesit-parse-early nil)
            (kill-buffer \"ts-early-shared-ind\")
            (list shared (romacs--treesit-parse-early 'c)))))"))
        .unwrap().display().unwrap();
    assert_eq!(started, "(nil t)", "only the unshared buffer starts an early parse");
}

#[test]
fn a_small_edit_does_not_defer_the_first_parse_of_shared_text() {
    let mut vm = relatives_vm("ts-rel-edit", 40, false);
    vm.eval_source("(progn
        (setq romacs-treesit-show-before-parse 8)
        (with-current-buffer \"ts-rel-edit-ind\"
          (goto-char (point-max))
          (insert \" \"))
        (set-window-buffer nil (get-buffer \"ts-rel-edit-ind\")))").unwrap();
    assert!(!deferred_frame(&mut vm), "a first parse of shared text leaves no deferred frame");
    assert_eq!(face_and_parsing(&mut vm, "ts-rel-edit-ind"), "(italic nil)");
}

/// A window kept for a reparse no thread takes is owed the next frame at
/// once, but not while another buffer's parse runs on a thread: that
/// frame is deferred too, and the landing wakes the one that parses, so
/// the loop does not rebuild deferred frames until it lands.
#[test]
fn a_window_waiting_on_a_running_parse_owes_no_frame_at_once() {
    let mut vm = gnu_lisp(&[]);
    vm.set_gc_stress(0);
    vm.eval_source("(progn (require 'treesit) (load \"romacs-treesit\" nil t))").unwrap();
    let setup = format!("(progn {SYSTEM_SETUP} \
        (with-current-buffer (get-buffer-create \"big\") \
          (dotimes (i 60000) (insert (format \"int f%d (int a) {{ return a + %d; }}\\n\" i i)))) \
        (with-current-buffer (get-buffer-create \"lc\") (insert \"int a;\\n\") \
          (let ((treesit-languages-require-line-column-tracking '(c))) (setq treesit-test-lc (treesit-parser-create 'c))) \
          (treesit-parser-root-node treesit-test-lc) \
          (setq-local fontification-functions (list (lambda (pos) (put-text-property pos (point-max) 'fontified t))))) \
        (set-window-buffer nil (get-buffer \"lc\")) (set-window-buffer (split-window) (get-buffer \"big\")))");
    vm.eval_source(&setup).unwrap();
    vm.set_background_wake(std::sync::Arc::new(|| {}));
    vm.frame_snapshot(800, 600).unwrap();
    let parsing = |vm: &mut Vm| vm.eval_source("(with-current-buffer \"big\" (romacs--treesit-parsing-p))").unwrap().display().unwrap();
    // The big buffer's first parse goes to a thread; the small edit's
    // reparse, which tracks lines and columns, goes to none.
    vm.eval_source("(progn (with-current-buffer \"big\" (treesit-parser-create 'c)) \
        (with-current-buffer \"lc\" (goto-char (point-max)) (insert \"x\")))").unwrap();
    let kept = deferred_frame(&mut vm);
    let owed = deferred_frame(&mut vm);
    let running = parsing(&mut vm);
    assert!(kept, "the small edit's frame is kept");
    assert_eq!(running, "t", "the big buffer's parse still runs");
    assert!(!owed, "the frame after it, deferred by the running parse, owes none at once");
    wait_landed(&mut vm, "big");
    while deferred_frame(&mut vm) {}
    vm.eval_source("(with-current-buffer \"lc\" (insert \"y\"))").unwrap();
    assert!(deferred_frame(&mut vm), "with no parse running, the kept frame owes the next at once");
    assert!(!deferred_frame(&mut vm), "which parses");
}

/// A visited text shown while its early parse runs fontifies its first
/// screen from a parse of the rows it shows (a view tree, the evaluator's
/// one parse), not stopgap faces: the window's fontifier sees a tree that
/// ends short of the text. Once the whole tree lands, the text the view
/// fontified is fontified again from it, and the parser's tree is the whole
/// parse's.
#[test]
fn a_first_screen_fontifies_from_a_parse_of_its_rows() {
    let mut vm = gnu_lisp(&[]);
    vm.set_gc_stress(0);
    vm.eval_source("(require 'treesit)").unwrap();
    vm.eval_source(&format!("(progn {SYSTEM_SETUP} \
        (with-current-buffer (get-buffer-create \"ts-view\") \
          (dotimes (i 40000) (insert (format \"int f%d (int a) {{ return a + %d; }}\\n\" i i))) \
          (goto-char (point-min)) \
          (romacs--treesit-parse-early 'c) \
          (setq treesit-test-parser (treesit-parser-create 'c)) \
          (setq-local ts-root-ends nil) \
          (setq-local fontification-functions (list (lambda (pos) \
            (push (treesit-node-end (treesit-parser-root-node treesit-test-parser)) ts-root-ends) \
            (put-text-property pos (min (point-max) (+ pos 2000)) 'fontified t))))) \
        (set-window-buffer nil (get-buffer \"ts-view\")))")).unwrap();
    vm.set_background_wake(std::sync::Arc::new(|| {}));
    let before = romacs_vm::treesit_parses_on_this_thread();
    deferred_frame(&mut vm);
    let first = vm.eval_source("(with-current-buffer \"ts-view\" \
        (list (romacs--treesit-parsing-p) (and ts-root-ends (< (apply #'max ts-root-ends) (point-max))) \
              (and (get-text-property 1 'fontified) t)))").unwrap().display().unwrap();
    assert_eq!(first, "(t t t)", "the first frame fontified from a view tree while the whole parse ran");
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), before + 1, "the view was the evaluator's one parse");
    vm.eval_source("(with-current-buffer \"ts-view\" (setq ts-root-ends nil))").unwrap();
    wait_landed(&mut vm, "ts-view");
    while deferred_frame(&mut vm) {}
    deferred_frame(&mut vm);
    let landed = vm.eval_source("(with-current-buffer \"ts-view\" \
        (list (and ts-root-ends (= (apply #'min ts-root-ends) (point-max))) (and (get-text-property 1 'fontified) t)))")
        .unwrap().display().unwrap();
    assert_eq!(landed, "(t t)", "the landing fontified the first screen again from the whole tree");
    assert_eq!(romacs_vm::treesit_parses_on_this_thread(), before + 1, "the whole tree was the early parse's");
    assert_eq!(tree_is_a_parse(&mut vm, "ts-view"), "t");
}

/// A first screen inside a comment longer than its view parses a view wide
/// enough to close it: the window's fontifier sees the comment, not the
/// error an unterminated comment leaves.
#[test]
fn a_first_screen_inside_a_long_comment_sees_the_comment() {
    assert_eq!(first_screen_node_at_line("", 5), "(t \"comment\")");
}

/// xdisp.c's top: a short comment, then one that runs past the view.
#[test]
fn a_first_screen_over_a_comment_past_its_view_sees_the_comment() {
    assert_eq!(first_screen_node_at_line("/* Short. */\\n\\n", 10), "(t \"comment\")");
}

/// Whether a buffer's first parse is running when its first screen is
/// fontified, and the node type at line LINE then: PREFIX, a 2000-line
/// comment, and 40,000 functions, shown from the top.
fn first_screen_node_at_line(prefix: &str, line: usize) -> String {
    let mut vm = gnu_lisp(&[]);
    vm.set_gc_stress(0);
    vm.eval_source("(require 'treesit)").unwrap();
    vm.eval_source(&format!("(progn {SYSTEM_SETUP} \
        (with-current-buffer (get-buffer-create \"ts-view-comment\") \
          (insert \"{prefix}/* A long comment.\\n\") \
          (dotimes (i 2000) (insert (format \" * line %d of it\\n\" i))) \
          (insert \" */\\n\") \
          (dotimes (i 40000) (insert (format \"int f%d (int a) {{ return a + %d; }}\\n\" i i))) \
          (goto-char (point-min)) \
          (romacs--treesit-parse-early 'c) \
          (setq treesit-test-parser (treesit-parser-create 'c)) \
          (setq-local ts-first-type nil) \
          (setq-local fontification-functions (list (lambda (pos) \
            (unless ts-first-type \
              (setq ts-first-type (treesit-node-type (treesit-node-at \
                (save-excursion (goto-char (point-min)) (forward-line {line}) (+ 3 (point))) treesit-test-parser)))) \
            (put-text-property pos (min (point-max) (+ pos 2000)) 'fontified t))))) \
        (set-window-buffer nil (get-buffer \"ts-view-comment\")))")).unwrap();
    vm.set_background_wake(std::sync::Arc::new(|| {}));
    deferred_frame(&mut vm);
    let first = vm.eval_source("(with-current-buffer \"ts-view-comment\" (list (romacs--treesit-parsing-p) ts-first-type))")
        .unwrap().display().unwrap();
    wait_landed(&mut vm, "ts-view-comment");
    while deferred_frame(&mut vm) {}
    first
}
