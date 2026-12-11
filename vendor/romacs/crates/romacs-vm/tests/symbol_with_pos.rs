use romacs_vm::Vm;
use std::path::PathBuf;
#[path = "support/source_only_bootstrap.rs"]
mod source_only_bootstrap;
use source_only_bootstrap::SourceOnlyEmacsLisp;

#[test]
fn predicate_rejects_every_bare_kind() {
    let mut vm = Vm::new();
    for form in [
        "(symbol-with-pos-p nil)", "(symbol-with-pos-p t)",
        "(symbol-with-pos-p 'ordinary)", "(symbol-with-pos-p :keyword)",
        "(symbol-with-pos-p (make-symbol \"fresh\"))",
        "(symbol-with-pos-p 42)", "(symbol-with-pos-p 1.5)",
        "(symbol-with-pos-p (car (read-from-string \"#x10000000000000000000000000000\")))",
        "(symbol-with-pos-p '(a . b))", "(symbol-with-pos-p [a 1])",
        "(symbol-with-pos-p \"text\")", "(symbol-with-pos-p (unibyte-string 255))",
        "(symbol-with-pos-p (make-hash-table))",
        "(symbol-with-pos-p (make-bool-vector 9 t))",
        "(symbol-with-pos-p (bool-vector nil t))",
        "(symbol-with-pos-p (standard-syntax-table))",
        "(symbol-with-pos-p (car (read-from-string \"#^^[1 0 nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil nil]\")))",
        "(symbol-with-pos-p (make-marker))", "(symbol-with-pos-p (current-buffer))",
        "(symbol-with-pos-p (selected-window))", "(symbol-with-pos-p (make-overlay 1 1))",
        "(symbol-with-pos-p (lambda (x) x))", "(symbol-with-pos-p #'car)",
        "(funcall #'symbol-with-pos-p 'ordinary)",
        "(let ((symbols-with-pos-enabled t)) (symbol-with-pos-p 'ordinary))",
    ] {
        let result = vm.eval_source(form).and_then(|v| v.display());
        assert_eq!(result, Ok("nil".into()), "predicate must reject a bare object: {form}");
    }
    assert_eq!(vm.eval_source("(list (fboundp 'symbol-with-pos-p) (functionp #'symbol-with-pos-p))").unwrap().display().unwrap(), "(t t)");
}

/// VALUE of SOURCE in VM, printed with `prin1`.
fn printed(vm: &mut Vm, source: &str) -> String {
    let form = format!("(prin1-to-string {source})");
    let text = vm.eval_source(&form).and_then(romacs_vm::Local::display).unwrap_or_else(|e| panic!("{source}: {e}"));
    serde_json::from_str::<String>(&text).unwrap()
}

/// Pinned GNU 32.0.50's answers (`$ROMACS_GNU_ORACLE --batch`), but for
/// the backquote, which Romacs's printer writes as a list.
#[test]
fn reader_positions_symbols_as_gnu_does() {
    let mut vm = Vm::new();
    let text = r#"(foo 'bar nil t #:baz [qux 1] #s(rec a) \"s\" ?a :kw ## \\,x `(a ,b))"#;
    assert_eq!(printed(&mut vm, &format!("(read-positioning-symbols \"{text}\")")),
        r#"(#<symbol foo at 1> '#<symbol bar at 6> nil #<symbol t at 14> #<symbol baz at 18> [#<symbol qux at 23> 1] #s(rec a) "s" 97 #<symbol :kw at 47> ## #<symbol \,x at 54> (\` (#<symbol a at 60> (\, #<symbol b at 63>))))"#);
    assert_eq!(printed(&mut vm, "(read-positioning-symbols \"  ééé\")"), "#<symbol ééé at 2>");
    assert_eq!(printed(&mut vm, "(read-positioning-symbols \"#_abc\")"), "#<symbol abc at 2>");
    assert_eq!(printed(&mut vm, "(read-positioning-symbols \"(a . b)\")"), "(#<symbol a at 1> . #<symbol b at 5>)");
    assert_eq!(printed(&mut vm, "(read-positioning-symbols \"#(\\\"x\\\" 0 1 (face bold))\")"), "#(\"x\" 0 1 (face bold))");
    assert_eq!(printed(&mut vm, "(read-positioning-symbols \"1.5\")"), "1.5");
    // A buffer counts from its point, a marker from its own start.
    let buffer = "(let ((b (get-buffer-create \"sympos\"))) (set-buffer b) (erase-buffer) (insert \"ééé (abc def)\") (goto-char 5) b)";
    assert_eq!(printed(&mut vm, &format!("(let ((b {buffer})) (list (read-positioning-symbols b) (point)))")),
        "((#<symbol abc at 6> #<symbol def at 10>) 14)");
    assert_eq!(printed(&mut vm, &format!("(let ((b {buffer})) (read-positioning-symbols (point-marker)))")),
        "(#<symbol abc at 1> #<symbol def at 5>)");
    // The plain reader positions nothing, whatever the flag.
    assert_eq!(printed(&mut vm, "(let ((symbols-with-pos-enabled t)) (read \"(a b)\"))"), "(a b)");
}

#[test]
fn accessors_constructor_and_printer() {
    let mut vm = Vm::new();
    vm.eval_source("(setq s1 (position-symbol 'a 5) s3 (position-symbol 'a 6))").unwrap();
    assert_eq!(printed(&mut vm, "(list (symbolp s1) (type-of s1) (cl-type-of s1) (bare-symbol-p s1) (symbol-with-pos-p s1) (symbol-with-pos-pos s1) (bare-symbol s1) (remove-pos-from-symbol s1) (remove-pos-from-symbol 3) (bare-symbol 'b))"),
        "(nil symbol-with-pos symbol-with-pos nil t 5 a a 3 b)");
    assert_eq!(printed(&mut vm, "(list s1 (format \"%s\" s1) (prin1-to-string s1 t) (let ((print-symbols-bare t)) (prin1-to-string s1)) (position-symbol s1 s3) (position-symbol 'a -1))"),
        r##"(#<symbol a at 5> "#<symbol a at 5>" "#<symbol a at 5>" "a" #<symbol a at 6> #<symbol a at -1>)"##);
    for (form, error) in [
        ("(bare-symbol 3)", "(wrong-type-argument (symbolp symbol-with-pos-p) 3)"),
        ("(symbol-with-pos-pos 'a)", "(wrong-type-argument symbol-with-pos-p a)"),
        ("(position-symbol 'a 'b)", "(wrong-type-argument fixnum-or-symbol-with-pos-p b)"),
        ("(position-symbol 3 1)", "(wrong-type-argument (symbolp symbol-with-pos-p) 3)"),
        ("(symbol-name s1)", "(wrong-type-argument symbolp #<symbol a at 5>)"),
    ] {
        assert_eq!(printed(&mut vm, &format!("(condition-case e {form} (error e))")), error, "{form}");
    }
}

#[test]
fn flag_off_keeps_a_positioned_symbol_an_object() {
    let mut vm = Vm::new();
    vm.eval_source("(setq s1 (position-symbol 'a 5) s2 (position-symbol 'a 5) s3 (position-symbol 'a 6))").unwrap();
    assert_eq!(printed(&mut vm, "(list (equal s1 s2) (equal s1 s3) (eq s1 s2) (= (sxhash-equal s1) (sxhash-equal s2)) (equal s1 'a) (eq s1 'a) (memq 'a (list s1)) (eval s1))"),
        "(t nil nil t nil nil nil #<symbol a at 5>)");
}

#[test]
fn flag_on_makes_it_its_symbol() {
    let mut vm = Vm::new();
    vm.eval_source("(progn (setq s1 (position-symbol 'a 5) s3 (position-symbol 'a 6)) (defvar sympos-var 42) (defun sympos-eq (x y) (eq x y)) (defun sympos-memq (x l) (memq x l)))").unwrap();
    let on = |form: &str| format!("(let ((symbols-with-pos-enabled t)) {form})");
    assert_eq!(printed(&mut vm, &on("(list (equal s1 s3) (eq s1 s3) (eq s1 'a) (eq 'a s1) (funcall #'eq s1 'a) (sympos-eq s1 'a) (equal s1 'a) (equal (list s1) '(a)) (eql s1 'a) (memql s1 '(a)))")),
        "(t t t t t t t t t (a))");
    assert_eq!(printed(&mut vm, &on("(list (memq 'a (list s1)) (memq s1 '(a)) (sympos-memq s1 '(b a)) (assq s1 '((a . 1))) (rassq s1 '((1 . a))) (delq s1 (list 'a 'b)) (plist-get '(a 1) s1) (plist-member '(a 1) s1) (plist-put (list 'a 1) s1 2))")),
        "((#<symbol a at 5>) (a) (a) (a . 1) (1 . a) (b) 1 (a 1) (a 2))");
    assert_eq!(printed(&mut vm, &on("(list (symbolp s1) (bare-symbol-p s1) (type-of s1) (cl-type-of s1) (symbol-name s1) (get s1 'x) (boundp (position-symbol 'sympos-var 1)) (fboundp (position-symbol 'car 0)) (symbol-function (position-symbol 'car 0)))")),
        "(t nil symbol symbol-with-pos \"a\" nil t t #<subr car>)");
    assert_eq!(printed(&mut vm, &on("(let ((h (make-hash-table :test 'eq))) (puthash 'a 1 h) (puthash s3 2 h) (list (gethash s1 h) (hash-table-count h)))")), "(2 1)");
    assert_eq!(printed(&mut vm, &on("(list (eval (position-symbol 'sympos-var 1)) (eval (list (position-symbol 'car 1) ''(1 2))) (eval (list 'quote s1)) (funcall (position-symbol 'car 1) '(1 2)) (apply (position-symbol '+ 1) '(1 2)))")),
        "(42 1 #<symbol a at 5> 1 3)");
    vm.eval_source("(fset 'sympos-mac (cons 'macro (lambda (x) (list 'list x x))))").unwrap();
    assert_eq!(printed(&mut vm, &on("(macroexpand (list (position-symbol 'sympos-mac 0) 1))")), "(list 1 1)");
    assert_eq!(printed(&mut vm, "(macroexpand (list (position-symbol 'sympos-mac 0) 1))"), "(#<symbol sympos-mac at 0> 1)");
}

/// Pinned GNU 32.0.50's answers for the functions that check a symbol.
#[test]
fn flag_on_symbol_checks_take_its_symbol() {
    let mut vm = Vm::new();
    vm.eval_source("(progn (defvar sympos-v 1) (defun sympos-f (x) x) (put 'sympos-s 'k 5))").unwrap();
    let on = |form: &str| format!("(let ((symbols-with-pos-enabled t)) {form})");
    assert_eq!(printed(&mut vm, &on("(list (keywordp (position-symbol :kw 1)) (= (sxhash-eq (position-symbol 'a 1)) (sxhash-eq 'a)) (= (sxhash-eql (position-symbol 'a 1)) (sxhash-eql 'a)) (intern-soft (position-symbol 'sympos-v 7)) (format \"%s\" (position-symbol 'a 7)) (default-value (position-symbol 'sympos-v 7)) (symbol-plist (position-symbol 'sympos-s 7)) (functionp (position-symbol 'sympos-f 7)))")),
        "(t t t #<symbol sympos-v at 7> \"a\" 1 (k 5) t)");
    assert_eq!(printed(&mut vm, &on("(let ((h (make-hash-table :test 'eq))) (puthash (position-symbol 'foo 7) 1 h) (list (gethash 'foo h) (gethash (position-symbol 'foo 7) h) (hash-table-count h)))")), "(1 1 1)");
    assert_eq!(printed(&mut vm, &on("(list (featurep (position-symbol 'sympos-feature 7)) (provide (position-symbol 'sympos-feature 7)) (featurep 'sympos-feature))")),
        "(nil #<symbol sympos-feature at 7> t)");
}

#[test]
fn positioned_symbols_survive_collection() {
    let mut vm = Vm::new();
    let root = vm.eval_source("(read-positioning-symbols \"(sympos-gc-a #:sympos-gc-fresh [sympos-gc-b])\")").unwrap().root();
    vm.declare_special_rooted("sympos-gc-root", &root).unwrap();
    let check = "(prin1-to-string sympos-gc-root)";
    let before = vm.eval_source(check).unwrap().display().unwrap();
    for _ in 0..2 {
        vm.eval_source("(dotimes (_ 20000) (make-symbol \"sympos-garbage\"))").ok();
        vm.collect_garbage();
    }
    assert_eq!(vm.eval_source(check).unwrap().display().unwrap(), before);
    assert_eq!(printed(&mut vm, "(let ((symbols-with-pos-enabled t)) (list (eq (car sympos-gc-root) 'sympos-gc-a) (symbol-name (nth 1 sympos-gc-root)) (eq (aref (nth 2 sympos-gc-root) 0) 'sympos-gc-b)))"),
        "(t \"sympos-gc-fresh\" t)");
}

/// A positioned symbol is plain heap data: a world image may hold one
/// (`world::safe`), as `byte-compile-file`'s state does mid-compile.
#[test]
fn a_world_image_may_hold_positioned_symbols() {
    let mut vm = Vm::new();
    vm.eval_source("(defvar sympos-image (read-positioning-symbols \"(sympos-image-a [sympos-image-b])\"))").unwrap();
    vm.world_normalize();
    assert_eq!(vm.world_quiescent().err(), None);
    assert_eq!(printed(&mut vm, "sympos-image"), "(#<symbol sympos-image-a at 1> [#<symbol sympos-image-b at 17>])");
}

#[test]
fn records_read_print_and_trace_bare_symbols_without_positioning() {
    let mut vm = Vm::new();
    let text = "#s(sympos-tag sympos-leaf (sympos-leaf) [sympos-leaf] #s(inner sympos-leaf))";
    let source = format!("(let ((symbols-with-pos-enabled t)) (car (read-from-string {text:?})))");
    let root = vm.eval_source(&source).unwrap().root();
    vm.declare_special_rooted("sympos-record-root", &root).unwrap();
    let check = "(let ((r sympos-record-root)) (and (recordp r) (not (symbol-with-pos-p r)) (eq (aref r 0) 'sympos-tag) (eq (aref r 1) 'sympos-leaf) (eq (car (aref r 2)) 'sympos-leaf) (eq (aref (aref r 3) 0) 'sympos-leaf) (eq (aref (aref r 4) 1) 'sympos-leaf) (bare-symbol-p (aref r 1)) (not (symbol-with-pos-p (aref r 1)))))";
    assert_eq!(vm.eval_source(check).unwrap().display().unwrap(), "t", "RECORD_BARE_SYMBOL_READER");
    let printed = vm.eval_source("(prin1-to-string sympos-record-root)").unwrap().display().unwrap();
    assert_eq!(serde_json::from_str::<String>(&printed).unwrap(), text, "RECORD_BARE_SYMBOL_PRINTER");
    let reread = vm.eval_source("(let ((symbols-with-pos-enabled t)) (car (read-from-string (prin1-to-string sympos-record-root))))").unwrap().root();
    vm.declare_special_rooted("sympos-record-root", &reread).unwrap();
    let collections = vm.heap_stats().collections;
    vm.collect_garbage();
    assert_eq!(vm.heap_stats().collections, collections + 1);
    assert_eq!(vm.eval_source(check).unwrap().display().unwrap(), "t", "RECORD_BARE_SYMBOL_ROUNDTRIP_GC");
}

#[test]
fn record_constructors_mutation_and_copy_preserve_uninterned_bare_symbols() {
    let mut vm = Vm::new();
    let root = vm.eval_source("(let* ((s (make-symbol \"sympos-fresh\")) (r (make-record 'tag 2 s)) (q (copy-sequence r))) (set s (list 7)) (put s 'payload (list 9)) (aset r 0 s) (record 'outer s r q))").unwrap().root();
    vm.declare_special_rooted("sympos-constructor-root", &root).unwrap();
    let check = "(let* ((outer sympos-constructor-root) (s (aref outer 1)) (r (aref outer 2)) (q (aref outer 3))) (and (bare-symbol-p s) (not (symbol-with-pos-p s)) (not (symbol-with-pos-p r)) (not (eq s (intern \"sympos-fresh\"))) (not (eq r q)) (eq (aref r 0) s) (eq (aref r 1) s) (eq (aref r 2) s) (eq (aref q 1) s) (eq (aref q 2) s) (equal (symbol-value s) '(7)) (equal (get s 'payload) '(9))))";
    assert_eq!(vm.eval_source(check).unwrap().display().unwrap(), "t", "RECORD_BARE_SYMBOL_CONSTRUCTORS");
    let collections = vm.heap_stats().collections;
    vm.collect_garbage();
    assert_eq!(vm.heap_stats().collections, collections + 1);
    assert_eq!(vm.eval_source(check).unwrap().display().unwrap(), "t", "RECORD_BARE_SYMBOL_CONSTRUCTOR_GC");
}

#[test]
fn positioned_symbol_chain_frontier() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let source_only = SourceOnlyEmacsLisp::new(&root);
    let mut vm = Vm::new();
    vm.record_load_steps(true);
    vm.install_lisp_prelude().unwrap();
    vm.set_load_path(&[root.join("lisp"), source_only.path().to_owned()]).unwrap();
    for file in ["debug-early.el", "byte-run.el", "backquote.el"] {
        vm.load_file(&root.join("lisp/emacs-lisp").join(file)).unwrap();
    }
    for file in ["subr.el", "keymap.el", "emacs-lisp/pcase.el", "emacs-lisp/gv.el", "emacs-lisp/inline.el"] {
        vm.load_file(&root.join("lisp").join(file)).unwrap();
    }
    let result = vm.load_file(&root.join("lisp/emacs-lisp/ert.el")).map(|_| ());
    assert!(result.is_err(), "frontier must be remeasured if ERT loads");
    let report = vm.load_report();
    let cl_macs: Vec<_> = report["steps"].as_array().unwrap().iter()
        .filter(|step| step["file"].as_str().unwrap().ends_with("/cl-macs.el"))
        .collect();
    assert_eq!(cl_macs.len(), 178, "cl-macs now completes after subrp");
    assert!(cl_macs.iter().all(|s| s["status"] == "ok"));
    for (name, completed, ordinal, head) in [
        ("cl-lib.el", 94, 95, "(define-minor-mode cl-old-struct-compat-mode"),
        ("ert.el", 0, 1, "(require 'cl-lib)"),
    ] {
        let steps: Vec<_> = report["steps"].as_array().unwrap().iter()
            .filter(|step| step["file"].as_str().unwrap().ends_with(&format!("/{name}")))
            .collect();
        assert_eq!(steps.len(), completed + 1, "attempted frontier for {name}");
        assert_eq!(steps.iter().filter(|step| step["status"] == "ok").count(), completed, "completed frontier for {name}");
        let failed = steps.iter().find(|step| step["status"] == "error").unwrap();
        assert_eq!(failed["ordinal"], ordinal, "frontier ordinal for {name}");
        assert!(failed["source"].as_str().unwrap().starts_with(head), "frontier form for {name}: {failed}");
        assert!(failed["error"].as_str().unwrap().ends_with("(void-function define-minor-mode)"), "exact next blocker for {name}: {failed}");
        println!("{name}: completed={completed}, attempted={}, form={ordinal} {head}, next=(void-function define-minor-mode)", steps.len());
    }
}

/// Each form's printed value as GNU 30 gives it.
#[test]
fn flag_aware_tables_eval_aliases_and_printing() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source("(defvar sympos-var 42)").unwrap();
    for (source, gnu) in [
        // An `equal' table keeps the key it was given, a weak one collectable.
        ("(let ((h (make-hash-table :test 'equal :weakness 'key)) keys)
            (let ((symbols-with-pos-enabled t)) (puthash (position-symbol (make-symbol \"w\") 3) 1 h))
            (maphash (lambda (k _) (push (symbol-with-pos-p k) keys)) h) keys)", "(t)"),
        ("(let ((symbols-with-pos-enabled t))
            (= (sxhash-equal (vector (vector (vector (position-symbol 'foo 1))))) (sxhash-equal [[[foo]]])))", "t"),
        // `eval' returns quoted and self-evaluating data itself.
        ("(let ((symbols-with-pos-enabled t)) (eval (list (position-symbol 'quote 1) (position-symbol 'foo 7))))", "#<symbol foo at 7>"),
        ("(let ((symbols-with-pos-enabled t)) (eval (list 'identity (vector (position-symbol 'foo 11)))))", "[#<symbol foo at 11>]"),
        ("(eval (list 'let '((symbols-with-pos-enabled t)) (position-symbol 'sympos-var 1)))", "42"),
        ("(progn (fset 'sympos-alias (position-symbol 'car 9))
            (let ((symbols-with-pos-enabled t))
              (list (functionp 'sympos-alias) (funcall 'sympos-alias '(1)) (apply 'sympos-alias '((2))))))", "(t 1 2)"),
        ("(let ((symbols-with-pos-enabled t))
            (list (symbol-name (position-symbol t 0)) (equal (position-symbol nil 1) nil) (equal (position-symbol t 1) t)))", "(\"t\" t t)"),
        ("(progn (set-buffer (get-buffer-create \"sympos\"))
            (set (make-local-variable 'symbols-with-pos-enabled) t)
            (prog1 (list (eq (position-symbol 'a 1) 'a) (symbolp (position-symbol 'a 1)))
              (set-buffer (get-buffer-create \"other\"))))", "(t t)"),
        ("(eq (position-symbol 'a 1) 'a)", "nil"),
        // A quote inside a backquote template keeps its commas.
        ("(let ((symbols-with-pos-enabled t)) (eval (read-positioning-symbols \"`',(+ 20 22)\")))", "'42"),
        ("(let ((symbols-with-pos-enabled t))
            (eval (list 'identity (vector (cons 1 (position-symbol 'tail 5))))))", "[(1 . #<symbol tail at 5>)]"),
        ("(progn (fset 'sympos-direct (position-symbol 'car 2))
            (let ((symbols-with-pos-enabled t)) (eval '(sympos-direct '(7)))))", "7"),
        ("(progn (defmacro sympos-macro (x) (list 'quote x)) (fset 'sympos-macro-alias (position-symbol 'sympos-macro 3))
            (let ((symbols-with-pos-enabled t)) (macroexpand '(sympos-macro-alias y))))", "'y"),
        // `readablep': an unreadable object, under `print-symbols-bare' too.
        ("(list (catch 'u (let ((print-unreadable-function (lambda (_o _e) (throw 'u nil))))
                             (prin1-to-string (position-symbol 'a 1))))
                (prin1-to-string (position-symbol 'a 1)))", "(nil \"#<symbol a at 1>\")"),
    ] {
        assert_eq!(printed(&mut vm, &format!("(car (list {source}))")).as_str(), gnu, "{source}");
    }
}
