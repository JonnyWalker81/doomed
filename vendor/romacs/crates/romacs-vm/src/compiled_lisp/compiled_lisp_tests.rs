//! A unit's encoding round trip: each form compiled, encoded, decoded
//! into the same VM and run gives what the form gives.
use super::*;

/// FORM's value through a unit, displayed.
fn through_unit(vm: &mut Vm, form: &str) -> String {
    let datum = vm.eval_source_raw(form).unwrap();
    let form = vm.expansion_form(datum, 0).unwrap();
    let mut names = unit::Names::default();
    let bytes = vm.compile_unit(&form, NameSet::default(), &mut names).unwrap();
    let slots = Arc::new(names.names.iter().map(|n| vm.slot(n)).collect::<Vec<usize>>());
    let bytes = Arc::new(bytes);
    let mut reader = codec::Reader::new(&bytes);
    let entry = unit::Install { bytes: &bytes, slots: &slots, specials: &Default::default() }.unit(vm, &mut reader).unwrap();
    assert!(reader.done());
    let value = vm.execute_raw(entry).unwrap();
    vm.release_request_entry(entry);
    vm.display(value).unwrap()
}

/// The bytes FORM's unit charges as it installs (materializes its
/// constants), its reading and compiling excluded.
fn install_charge(vm: &mut Vm, form: &str) -> u64 {
    let datum = vm.eval_source_raw(form).unwrap();
    let form = vm.expansion_form(datum, 0).unwrap();
    let mut names = unit::Names::default();
    let bytes = vm.compile_unit(&form, NameSet::default(), &mut names).unwrap();
    let slots = Arc::new(names.names.iter().map(|n| vm.slot(n)).collect::<Vec<usize>>());
    let bytes = Arc::new(bytes);
    let mut reader = codec::Reader::new(&bytes);
    let before = vm.allocation.allocated;
    let entry = unit::Install { bytes: &bytes, slots: &slots, specials: &Default::default() }.unit(vm, &mut reader).unwrap();
    let charged = vm.allocation.allocated - before;
    vm.release_request_entry(entry);
    charged
}

#[test]
fn units_round_trip() {
    let mut vm = Vm::new();
    vm.eval_source("(setq unit-test-fn (let ((k 1)) (lambda (x) (+ x k))))").unwrap();
    for (form, expected) in [
        // A closure over a mutable variable: a captured cell.
        ("'(let ((c (let ((n 0)) (lambda () (setq n (1+ n)))))) (funcall c) (funcall c))", "2"),
        // Equal constants of one function are coalesced, as bytecomp does.
        ("'(let ((a '(x)) (b '(x))) (eq a b))", "t"),
        // Shared and circular structure survives.
        ("'(let ((l '#1=(a . #1#))) (eq l (cdr l)))", "t"),
        ("'(let ((l '(#1=#:g #1#))) (and (eq (car l) (car (cdr l))) (not (eq (car l) (intern \"g\")))))", "t"),
        ("'(get-text-property 1 'face #(\"abc\" 0 3 (face bold)))", "bold"),
        ("'(let ((v [1 2.5 \"s\"])) (and (= (aref v 1) 2.5) (equal (aref v 2) \"s\")))", "t"),
        // A function constant, as an inlined defsubst's frozen copy is.
        ("(list 'funcall (list 'quote unit-test-fn) 41)", "42"),
    ] {
        assert_eq!(through_unit(&mut vm, form), expected, "{form}");
    }
}

#[test]
fn capture_names_survive_a_unit_and_pending_decode() {
    let mut vm = Vm::new();
    let form = "'(let ((f (let ((body-var 4) (spec-var 5) (unused 6))
                       (lambda () (interactive (list spec-var)) body-var))))
                   (list (aref f 2) (funcall f) (aref f 2)))";
    assert_eq!(through_unit(&mut vm, form),
               "(((body-var . 4) (spec-var . 5)) 4 ((body-var . 4) (spec-var . 5)))");
    let special = "'(let ((value 40))
        (defvar unit-local-special)
        (let ((f (lambda () (let ((unit-local-special value))
                              (symbol-value 'unit-local-special)))))
          (list (aref f 2) (funcall f) (aref f 2))))";
    assert_eq!(through_unit(&mut vm, special),
               "(((value . 40) unit-local-special) 40 ((value . 40) unit-local-special))");
}

/// A closure constant a unit could not rebuild whole is refused, so its
/// file loads as source: a command, whose spec lives in the VM's table,
/// and a capture whose lexical pair Lisp holds from slot 2.
#[test]
fn closure_constants_with_outside_relations_are_refused() {
    let mut vm = Vm::new();
    vm.eval_source("(setq unit-command (let ((k 1)) (lambda () (interactive) k))
                          unit-counter (let ((n 0)) (lambda () (setq n (1+ n))))
                          unit-plain (let ((m 0)) (lambda () (setq m (1+ m))))
                          unit-pair (assq 'n (aref unit-counter 2)))").unwrap();
    for (constant, why) in [("unit-command", "interactive closure"), ("unit-counter", "lexical pair")] {
        let datum = vm.eval_source_raw(&format!("(list 'funcall (list 'quote {constant}))")).unwrap();
        let form = vm.expansion_form(datum, 0).unwrap();
        let mut names = unit::Names::default();
        let refused = vm.compile_unit(&form, NameSet::default(), &mut names).expect_err(why);
        // A refusal by design: the walk keeps the file as source, not as an error.
        assert!(refused.starts_with(unit::UNSERIALISABLE) && refused.contains(why), "{refused}");
    }
    assert_eq!(through_unit(&mut vm, "(list 'funcall (list 'quote unit-plain))"), "1");
}

/// A string with a text property keyed by an uninterned symbol, as an
/// `eval-when-compile' may return one, is refused by design: the walk keeps
/// its file as source, not as an error.
#[test]
fn a_string_keyed_by_an_uninterned_property_is_refused_by_design() {
    let mut vm = Vm::new();
    vm.eval_source("(setq unit-keyed (propertize \"a\" (make-symbol \"key\") 1))").unwrap();
    let datum = vm.eval_source_raw("(list 'length (list 'quote unit-keyed))").unwrap();
    let form = vm.expansion_form(datum, 0).unwrap();
    let mut names = unit::Names::default();
    let refused = vm.compile_unit(&form, NameSet::default(), &mut names).expect_err("an uninterned key");
    assert!(refused.starts_with(unit::UNSERIALISABLE) && refused.contains("not interned"), "{refused}");
}

/// A char-table constant round-trips: its subtype, default, parent, extra
/// slots and own values, the default not baked into them, so
/// `map-char-table' sees what the original holds.
#[test]
fn char_tables_round_trip() {
    let mut vm = Vm::new();
    vm.eval_source("(put 'unit-test-ct 'char-table-extra-slots 2)").unwrap();
    vm.eval_source("(setq unit-test-parent (make-char-table 'unit-test-ct 'from-parent))").unwrap();
    vm.eval_source("(setq unit-test-table (let ((c (make-char-table 'unit-test-ct)))
      (set-char-table-range c '(?a . ?z) 'low) (aset c ?é \"e\") (aset c #x1F600 '(face . 1))
      (set-char-table-range c nil 'dflt) (set-char-table-extra-slot c 1 'extra)
      (set-char-table-parent c unit-test-parent) c))").unwrap();
    let probe = "(list (aref c ?b) (aref c ?é) (aref c #x1F600) (aref c ?A) (char-table-subtype c)
                       (char-table-extra-slot c 0) (char-table-extra-slot c 1) (char-table-range c nil)
                       (aref (char-table-parent c) ?A)
                       (let ((n 0)) (map-char-table (lambda (_k _v) (setq n (1+ n))) c) n))";
    let expected = vm.eval_source_raw(&format!("(let ((c unit-test-table)) {probe})")).unwrap();
    let expected = vm.display(expected).unwrap();
    assert_eq!(through_unit(&mut vm, &format!("`(let ((c ',unit-test-table)) {probe})")), expected);
    assert!(expected.starts_with("(low \"e\" (face . 1) dflt unit-test-ct nil extra dflt from-parent "), "{expected}");
}

/// Char-tables are mutable: two equal ones stay two through a unit, one
/// stays one. A table runs cannot keep is not stored: a literal whose
/// ASCII slot is not its root's, and one whose parent is no char-table.
#[test]
fn char_tables_keep_identity_and_refuse_what_runs_cannot_keep() {
    let mut vm = Vm::new();
    vm.eval_source("(setq unit-test-a (make-char-table 'unit-test-ct) unit-test-b (make-char-table 'unit-test-ct))").unwrap();
    assert_eq!(through_unit(&mut vm, "`(let ((x ',unit-test-a) (y ',unit-test-b) (z ',unit-test-a)) (list (equal x y) (eq x y) (eq x z)))"),
               "(t nil t)");
    let slots = " nil".repeat(64);
    for (literal, why) in [(format!("#^[nil nil test 7{slots}]"), "ASCII slot"), (format!("#^[nil 5 test nil{slots}]"), "parent")] {
        let datum = vm.eval_source_raw(&format!("(list 'quote (car (read-from-string {:?})))", literal)).unwrap();
        let form = vm.expansion_form(datum, 0).unwrap();
        let mut names = unit::Names::default();
        let refused = vm.compile_unit(&form, NameSet::default(), &mut names).expect_err(why);
        assert!(refused.to_string().contains("cannot be serialised") && refused.to_string().contains(why), "{refused}");
    }
}

/// A closure constant materialized from a unit is charged its captures,
/// which are filled in after the funnel made it empty: a constant closing
/// over nine variables costs eight Values more than one closing over one.
#[test]
fn materialized_closures_charge_their_captures() {
    let mut vm = Vm::new();
    vm.eval_source("(setq unit-one (let ((a 1)) (lambda () a)) unit-nine (let ((a 1) (b 2) (c 3) (d 4) (e 5) (f 6) (g 7) (h 8) (i 9)) (lambda () (list a b c d e f g h i))))").unwrap();
    let one = install_charge(&mut vm, "(list 'functionp (list 'quote unit-one))");
    let nine = install_charge(&mut vm, "(list 'functionp (list 'quote unit-nine))");
    assert_eq!(nine, one + 8 * 8, "nine captures charged {nine}, one {one}");
}

/// A propertized string constant materialized from a unit is charged its
/// property runs, which are put after the funnel made it plain.
#[test]
fn materialized_strings_charge_their_properties() {
    let mut vm = Vm::new();
    let plain = install_charge(&mut vm, "'(length \"abcdef\")");
    let runs = install_charge(&mut vm, "'(length #(\"abcdef\" 0 2 (face bold) 2 4 (face italic) 4 6 (face bold)))");
    assert!(runs > plain + 3 * 8, "runs charged {runs}, plain {plain}");
}

/// A body left pending at install keeps its constants through a
/// collection that moves them, and decodes against the moved ones.
#[test]
fn pending_bodies_survive_a_moving_collection() {
    let mut vm = Vm::new();
    vm.set_gc_moving(true);
    let datum = vm.eval_source_raw("'(lambda () (list '(q \"r\") [x 2.5] (make-symbol \"g\")))").unwrap();
    let form = vm.expansion_form(datum, 0).unwrap();
    let mut names = unit::Names::default();
    let bytes = Arc::new(vm.compile_unit(&form, NameSet::default(), &mut names).unwrap());
    let slots = Arc::new(names.names.iter().map(|n| vm.slot(n)).collect::<Vec<usize>>());
    // Garbage below what the unit allocates, so the collection moves it.
    vm.eval_source("(dotimes (i 2000) (list i (vector i)))").unwrap();
    let entry = unit::Install { bytes: &bytes, slots: &slots, specials: &Default::default() }.unit(&mut vm, &mut codec::Reader::new(&bytes)).unwrap();
    let closure = vm.execute_raw(entry).unwrap();
    let child = vm.closures[closure.index(4).unwrap()].function;
    assert!(vm.functions[child].pending.is_some(), "the closure's body is still pending");
    let slot = vm.slot("t-pending-closure");
    vm.set_var(slot, closure);
    let held = |vm: &Vm| vm.functions[child].pending.as_ref().unwrap().values.clone();
    let before = held(&vm);
    vm.collect(&mut []);
    assert!(vm.functions[child].pending.is_some(), "a collection does not decode it");
    assert_ne!(held(&vm), before, "the collection moved the body's constants");
    assert_eq!(vm.eval_source("(funcall t-pending-closure)").unwrap().display().unwrap(), "((q \"r\") [x 2.5] g)");
    assert!(vm.functions[child].pending.is_none(), "the first call decoded it");
}

/// FORM installed as a unit in VM, its entry not yet run.
fn installed(vm: &mut Vm, form: &str) -> usize {
    let datum = vm.eval_source_raw(form).unwrap();
    let form = vm.expansion_form(datum, 0).unwrap();
    let mut names = unit::Names::default();
    let bytes = Arc::new(vm.compile_unit(&form, NameSet::default(), &mut names).unwrap());
    let slots = Arc::new(names.names.iter().map(|n| vm.slot(n)).collect::<Vec<usize>>());
    unit::Install { bytes: &bytes, slots: &slots, specials: &Default::default() }.unit(vm, &mut codec::Reader::new(&bytes)).unwrap()
}

/// An entry released before its first call (its run failed first) drops
/// its pending body: a moving collection then has nothing stale to rewrite.
#[test]
fn an_entry_released_before_its_first_call_drops_its_body() {
    let mut vm = Vm::new();
    vm.eval_source("(dotimes (i 2000) (list i (vector i)))").unwrap();
    let entry = installed(&mut vm, "'(list '(q \"r\") [x 2.5] (car '(1)))");
    assert!(vm.functions[entry].pending.is_some());
    vm.release_request_entry(entry);
    assert!(vm.functions[entry].pending.is_none());
    vm.eval_source("(dotimes (i 2000) (list i (vector i)))").unwrap();
    vm.collect(&mut []);
}

#[test]
fn damaged_artifacts_are_deleted_on_lookup() {
    let base = std::env::var_os("CARGO_TARGET_DIR").map_or_else(
        || std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"), std::path::PathBuf::from);
    let store = base.join(format!("compiled-lisp-unit-{}", std::process::id()));
    std::fs::create_dir_all(&store).unwrap();
    let key = [7; 32];
    let (bytes, inputs) = store::encode(&store::Status::Compiled, "/x.el", &[], &[], &[]);
    let path = store::publish(&store, &key, &inputs, &bytes).unwrap();
    assert!(store::lookup(&store, &key, |_| true).is_some_and(|(found, _)| found == path));
    let mut damaged = bytes.clone();
    *damaged.last_mut().unwrap() ^= 1;
    std::fs::write(&path, damaged).unwrap();
    assert!(store::lookup(&store, &key, |_| true).is_none());
    assert!(!path.exists());
    std::fs::remove_dir_all(&store).unwrap();
}

/// A file of the installation's tree is named relative to it, in a key and
/// in an artifact's observed inputs, and only a whole component of the
/// tree's path counts: so a copy of the tree elsewhere names it alike, and
/// a check puts the tree it runs in back.
#[test]
fn files_of_the_tree_are_named_relative_to_it() {
    let root = Path::new("/opt/romacs");
    assert_eq!(store::rooted_path(Some(root), Path::new("/opt/romacs/lisp/subr.el")), "\0/lisp/subr.el");
    assert_eq!(store::rooted_path(Some(root), Path::new("/opt/romacs-2/lisp/subr.el")), "/opt/romacs-2/lisp/subr.el");
    assert_eq!(store::rooted_path(None, Path::new("/opt/romacs/lisp/subr.el")), "/opt/romacs/lisp/subr.el");
    let record = serde_json::json!({"kind": "probe", "path": "/opt/romacs/etc/charsets", "probe": "access 4",
                                    "result": ["/opt/romacs", "/opt/romacsy/x", 3]});
    let kept = store::rooted(&record, Some(root));
    assert_eq!(kept["path"], "\0/etc/charsets");
    assert_eq!(kept["result"][0], "\0");
    assert_eq!(kept["result"][1], "/opt/romacsy/x");
    assert_eq!(store::unrooted(&kept, Some(Path::new("/srv/tree")))["path"], "/srv/tree/etc/charsets");
    assert_eq!(store::unrooted(&kept, Some(root)), record);
    assert_eq!(store::rooted(&record, None), record);
}

/// A unit that captured a path of the tree binds its artifact to that tree,
/// so a copy elsewhere compiles its own; one that captured none serves any.
#[test]
fn a_unit_holding_the_trees_path_binds_its_artifact_to_the_tree() {
    let root = Path::new("/opt/romacs");
    assert!(store::root_record(Some(root), [b"(defconst x 1)".as_slice()].into_iter()).is_none());
    let bound = store::root_record(Some(root), [b"..".as_slice(), b"\x05/opt/romacs/lisp/erc/erc.el".as_slice()].into_iter()).unwrap();
    assert_eq!((bound["kind"].as_str(), bound["path"].as_str()), (Some("root"), Some("/opt/romacs")));
    assert!(store::root_record(None, [b"/opt/romacs".as_slice()].into_iter()).is_none());
    // A symbol interned from the path is in the name table, which is scanned as the units are.
    let names = ["car".to_owned(), "/opt/romacs/lisp/x.el".to_owned()];
    assert!(store::root_record(Some(root), names.iter().map(String::as_bytes)).is_some());
}

/// A copy of the tree keys its files alike; a file outside it keys by its
/// path, a user's package as any.
#[test]
fn a_copy_of_the_tree_keys_alike() {
    let digest = [3; 32];
    let a = store::key("env", Some(Path::new("/a/tree")), Path::new("/a/tree/lisp/x.el"), &digest);
    let b = store::key("env", Some(Path::new("/b/c/tree")), Path::new("/b/c/tree/lisp/x.el"), &digest);
    assert_eq!(a, b);
    let outside = store::key("env", Some(Path::new("/a/tree")), Path::new("/home/u/pkg/x.el"), &digest);
    assert_ne!(a, outside);
    assert_ne!(a, store::key("other env", Some(Path::new("/a/tree")), Path::new("/a/tree/lisp/x.el"), &digest));
}

/// A private store directory for one test, named NAME.
fn test_store(name: &str) -> PathBuf {
    let base = std::env::var_os("CARGO_TARGET_DIR").map_or_else(
        || std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"), std::path::PathBuf::from);
    let store = base.join(format!("compiled-lisp-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&store);
    std::fs::create_dir_all(&store).unwrap();
    store
}

/// Publish an artifact for key N of about SIZE bytes.
fn publish_sized(store: &Path, n: u32, size: usize) -> PathBuf {
    let mut key = [0; 32];
    key[..4].copy_from_slice(&n.to_le_bytes());
    let units = [(0, 0, 0, 1, vec![n as u8; size])];
    let (bytes, inputs) = store::encode(&store::Status::Compiled, &format!("/f{n}.el"), &[], &[], &units);
    store::publish(store, &key, &inputs, &bytes).unwrap()
}

#[test]
fn a_failed_compile_is_told_from_a_refused_one() {
    let store = test_store("status");
    for status in [store::Status::Source("no-byte-compile".into()), store::Status::Error("line 3: void".into())] {
        let (bytes, inputs) = store::encode(&status, "/x.el", &[], &[], &[]);
        let path = store::publish(&store, &[1; 32], &inputs, &bytes).unwrap();
        let read = store::open(&path).unwrap().status;
        assert!(match (&status, &read) {
            (store::Status::Source(a), store::Status::Source(b)) | (store::Status::Error(a), store::Status::Error(b)) => a == b,
            _ => false,
        });
    }
    std::fs::remove_dir_all(&store).unwrap();
}

/// A tree's maintenance keeps every artifact the tree stands for, even
/// over the budget, and evicts only the others, least recently used first.
#[test]
fn pruning_never_evicts_what_it_is_told_to_keep() {
    let store = test_store("keep");
    let paths: Vec<PathBuf> = (0..6).map(|n| publish_sized(&store, n, 4096)).collect();
    for (n, path) in paths.iter().enumerate() {
        store::note_use(&store, path, Path::new(&format!("/f{n}.el")));
    }
    let keep: std::collections::HashSet<PathBuf> = paths[..3].iter().cloned().collect();
    // A budget the kept three alone exceed.
    let removed = store::prune(&store, 4096, &keep).unwrap();
    assert!(paths[..3].iter().all(|p| p.exists()), "a kept artifact was evicted");
    assert!(paths[3..].iter().all(|p| !p.exists()), "an artifact over the budget survived");
    assert_eq!(removed.len(), 3);
    std::fs::remove_dir_all(&store).unwrap();
}

/// Use-log lines from concurrent writers all land (one append each), and
/// none is written while maintenance holds the store.
#[test]
fn use_log_appends_and_yields_to_maintenance() {
    let store = test_store("uselog");
    let path = publish_sized(&store, 1, 16);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| for _ in 0..200 { store::note_use(&store, &path, Path::new("/f1.el")); });
        }
    });
    let log = store::generation(&store).join("use.log");
    assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 1600);
    let maintenance = store::lock(&store, crate::host::Flock::Exclusive).unwrap();
    store::note_use(&store, &path, Path::new("/f1.el"));
    drop(maintenance);
    assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 1600);
    std::fs::remove_dir_all(&store).unwrap();
}

/// Scaling probe: publishing one artifact costs the same into a store of
/// 100 artifacts as into one of 1000 (a tree's compiles publish without
/// pruning; its maintenance runs once). Measured in this thread's
/// instructions; a machine without the counter fails, never passes
/// unmeasured.
#[test]
fn publication_into_a_growing_store_is_constant() {
    let store = test_store("scaling");
    let cost = |from: u32| {
        let before = host::thread_instructions().expect("an instruction counter");
        for n in from..from + 50 {
            publish_sized(&store, n, 64);
        }
        host::thread_instructions().unwrap() - before
    };
    for n in 0..100 { publish_sized(&store, 1_000_000 + n, 64); }
    let small = cost(0);
    for n in 100..1000 { publish_sized(&store, 1_000_000 + n, 64); }
    let large = cost(10_000);
    assert!((large as f64) < 1.5 * small as f64, "publication cost grew with the store: {small} -> {large}");
    std::fs::remove_dir_all(&store).unwrap();
}

/// A tree's JOBS compile at once: four items, four workers, each holding
/// its item until all four are in hand.
#[test]
fn tree_workers_overlap() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (active, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let done = tree::pool((0..4).collect(), 4, |_| {
        let now = active.fetch_add(1, Ordering::SeqCst) + 1;
        most.fetch_max(now, Ordering::SeqCst);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while most.load(Ordering::SeqCst) < 4 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        active.fetch_sub(1, Ordering::SeqCst);
    });
    assert_eq!(done.len(), 4);
    assert_eq!(most.load(Ordering::SeqCst), 4, "the workers ran one at a time");
}

/// A tree's compile decides a file whose artifact holds without a compile
/// process, on the `load-path' a compile process searches, and leaves to a
/// process what does not hold or what it cannot tell.
#[test]
fn a_tree_decides_held_artifacts_itself() {
    let store = test_store("held");
    let lib = store.join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    let source = lib.join("a.el");
    std::fs::write(&source, "(require 'b)\n").unwrap();
    std::fs::write(lib.join("b.el"), "(provide 'b)\n").unwrap();
    let configured = Configured {
        config: Config { compiler: vec![], environment: vec![], inherited: &[], defer_misses: false, store: store.clone(),
                         identity: Box::new(|| Some("env".into())), runtime: vec![], root: None },
        chain: String::new(), trace: false, no_prune: false, record: None, nested: false, scratch: store.join("tmp"),
        identity: std::sync::OnceLock::new(),
    };
    // A's artifact, published as its compile would, having resolved NAME.
    let publish = |name: &str| {
        let digest = store::source_digest(&store, &source).unwrap();
        let key = store::key("env", None, &source, &digest);
        let record = json!({"kind": "resolved", "name": name, "nosuffix": false, "path": lib.join("b.el").to_string_lossy()});
        let (bytes, inputs) = store::encode(&store::Status::Compiled, &source.to_string_lossy(), &[record], &[], &[]);
        store::publish(&store, &key, &inputs, &bytes).unwrap()
    };
    let load_path = [lib.to_string_lossy().into_owned()];
    let held = |load_path: &[String]| match tree::held(&configured, &source, load_path) {
        Some(tree::Outcome::Published { artifact, held: true, status: store::Status::Compiled }) => Some(artifact),
        _ => None,
    };
    let published = publish("b");
    assert_eq!(held(&load_path), Some(published.clone()), "held on the load-path it was compiled on");
    assert_eq!(held(&[store.join("elsewhere").to_string_lossy().into_owned()]), None, "B resolves nowhere");
    // A second b.el in a directory searched first shadows the one A was
    // compiled against: the tree's process leaves A to a compile process.
    let first = store.join("first");
    std::fs::create_dir_all(&first).unwrap();
    std::fs::write(first.join("b.el"), "(provide 'b)\n").unwrap();
    assert_eq!(held(&[first.to_string_lossy().into_owned(), load_path[0].clone()]), None, "B is shadowed");
    assert_eq!(held(&load_path), Some(published.clone()), "and holds again where it was resolved");
    std::fs::remove_file(&published).unwrap();
    publish("~/b");
    assert_eq!(held(&load_path), None, "a name under ~ is the compile process's to resolve");
    publish("b");
    std::fs::write(&source, "(require 'b) ; changed\n").unwrap();
    assert_eq!(held(&load_path), None, "a changed source compiles again");
    std::fs::remove_dir_all(&store).unwrap();
}

/// A compile process's record names its artifact in the store both
/// processes share, says whether it held already, and keeps the
/// `load-path' searched; a file outside the store has none.
#[test]
fn a_compile_record_round_trips_through_its_text() {
    use std::os::unix::ffi::OsStrExt;
    let store = Path::new(std::ffi::OsStr::from_bytes(b"/home/u\xff/store"));
    let record = Record { artifact: store.join("0123456789abcdef/ab12/cd34.rlc"), held: true,
                          load_path: vec!["/a/lisp".into(), "/b/site-lisp".into()] };
    let text = record.text(store).unwrap();
    assert_eq!(Record::read(text.as_bytes(), store), Some(record));
    let outside = Record { artifact: PathBuf::from("/elsewhere/a.rlc"), held: false, load_path: vec![] };
    assert_eq!(outside.text(store), None);
    assert_eq!(Record::read(b"romacs-compiled: /s/a.rlc", store), None);
}

/// A compile process that cannot start leaves no record file behind.
#[test]
fn a_compile_that_does_not_start_leaves_no_record() {
    let store = test_store("no-start");
    let scratch = store.join("scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let configured = Configured {
        config: Config { compiler: vec![], environment: vec![], inherited: &[], defer_misses: false, store: store.clone(),
                         identity: Box::new(|| None), runtime: vec![], root: None },
        chain: String::new(), trace: false, no_prune: false, record: None, nested: false, scratch: scratch.clone(),
        identity: std::sync::OnceLock::new(),
    };
    assert_eq!(run_compile(&configured, store.join("no-such-program").into(), vec![], vec![]), None);
    assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0, "a record file was left in {}", scratch.display());
}

/// A compile process whose file failed to compile exits with
/// `COMPILE_FAILED_EXIT`, its record written: the process that started it
/// takes that record as a published artifact's (the file loads as source),
/// and any other failing exit as no record (romacs#406).
#[test]
fn a_compile_that_failed_still_gives_its_record() {
    let store = test_store("failed-exit");
    let scratch = store.join("scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let configured = Configured {
        config: Config { compiler: vec![], environment: vec![], inherited: &[], defer_misses: false, store: store.clone(),
                         identity: Box::new(|| None), runtime: vec![], root: None },
        chain: String::new(), trace: false, no_prune: false, record: None, nested: false, scratch,
        identity: std::sync::OnceLock::new(),
    };
    let exits = |code: i32| {
        let script = format!("printf '{{\"artifact\":\"a.rlc\",\"held\":false,\"load_path\":[]}}' > \"$ROMACS_COMPILE_RECORD\"; exit {code}");
        run_compile(&configured, "/bin/sh".into(), vec!["-c".into(), script.into()], vec![])
    };
    let failed = exits(COMPILE_FAILED_EXIT).expect("a failed compile's record");
    assert_eq!((failed.artifact, failed.held), (store.join("a.rlc"), false));
    assert!(exits(0).is_some());
    assert_eq!(exits(1), None);
}

/// The temporary directory a compile's record is made in is absolute, as
/// the compile process works in another directory; /tmp without one.
#[test]
fn the_scratch_directory_is_absolute() {
    let relative = scratch_dir(Some("tmp".into()));
    assert!(relative.is_absolute() && relative.ends_with("tmp"), "{}", relative.display());
    assert_eq!(scratch_dir(None), Path::new("/tmp"));
    assert_eq!(scratch_dir(Some("".into())), Path::new("/tmp"));
}
