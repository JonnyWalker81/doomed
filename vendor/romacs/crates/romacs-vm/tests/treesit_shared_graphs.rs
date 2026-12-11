//! A query compiles to the same program with its grammar's shared tables
//! as with a scan of the grammar for that query alone
//! (`crates/romacs-vm/src/treesit/query_memo.rs`). The queries are those
//! the tree-sitter modes compile with the bundled grammars: each mode the
//! autoloads name is set up in a buffer of sample text, at the default
//! font-lock level and at the highest, then fontified, indented and
//! indexed, and every query the VM's memo then holds is compiled again
//! both ways. Each text font-lock joined from its settings' queries
//! (`romacs--treesit-query-combine`), which the memo made from the
//! compiled parts, is the same `Compiled` as its text compiled. A target
//! of its own (`tests/all/standalone.txt`): it registers the bundled
//! grammars for its process.
use romacs_vm::{SharedGraphsCheck, Vm};
use std::collections::{BTreeMap, BTreeSet};
#[path = "support/gnu_lisp.rs"]
mod gnu_lisp;

const SAMPLE: &str = "/** @param {number} x the count */\nint f(int x) {\n  if (x) { return g(x, \"s\", 1.5); }\n}\n";

/// Grammar search sees only the bundled grammars and the system's, and
/// never offers to install one.
const SETUP: &str = "(progn (require 'treesit) (require 'imenu) \
    (setq user-emacs-directory \"/nonexistent-romacs-user-emacs-directory/\" \
          treesit-extra-load-path nil treesit-auto-install-grammar 'never))";

/// Every tree-sitter major mode the loaded autoloads name.
const MODES: &str = "(let (modes) \
    (mapatoms (lambda (symbol) \
      (when (and (string-suffix-p \"-ts-mode\" (symbol-name symbol)) (commandp symbol)) \
        (push (symbol-name symbol) modes)))) \
    (mapconcat #'identity (sort modes #'string<) \" \"))";

fn on_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new().stack_size(64 << 20).spawn(f).unwrap().join().unwrap()
}

/// MODE set up in a buffer of SAMPLE at font-lock LEVEL, as a visit would,
/// and its queries run: the languages of its parsers, or the error it
/// signalled.
fn set_up(vm: &mut Vm, mode: &str, level: &str) -> String {
    let form = format!("(let ((treesit-font-lock-level {level}) (buffer (generate-new-buffer \"ts-sample\"))) \
        (unwind-protect \
          (with-current-buffer buffer \
            (insert {SAMPLE:?}) \
            (condition-case error \
                (progn ({mode}) \
                  (when (treesit-parser-list) \
                    (font-lock-ensure) \
                    (indent-region (point-min) (point-max)) \
                    (imenu--make-index-alist t)) \
                  (mapcar #'treesit-parser-language (treesit-parser-list))) \
              (error (list 'error error)))) \
          (kill-buffer buffer)))");
    vm.eval_source(&form).and_then(|v| v.display()).unwrap_or_else(|e| format!("VM-ERROR {e}"))
}

#[derive(Default)]
struct Grammar {
    queries: BTreeSet<String>,
    table_bytes: usize,
    differing: Vec<String>,
    /// The joined texts, each with its count of parts.
    joined: BTreeMap<String, usize>,
    joined_differing: Vec<String>,
}

#[test]
fn every_bundled_modes_queries_compile_alike_with_the_shared_tables() {
    let (grammars, modes, full) = on_big_stack(|| {
        romacs_vm::register_bundled_grammars(romacs_grammars::BUNDLED.iter().map(|g| romacs_vm::BundledGrammar {
            name: g.name, language: g.language, url: g.url, commit: g.commit,
        }).collect());
        let mut vm = gnu_lisp::gnu_lisp(&[]);
        vm.set_gc_stress(0);
        vm.eval_source(SETUP).unwrap();
        let names = vm.eval_source(MODES).and_then(|v| v.bytes().map(<[u8]>::to_vec)).unwrap();
        let mut grammars: BTreeMap<&'static str, Grammar> = BTreeMap::new();
        let mut modes = Vec::new();
        let mut full = Vec::new();
        for mode in String::from_utf8(names).unwrap().split(' ') {
            for level in ["3", "4"] {
                let outcome = set_up(&mut vm, mode, level);
                let (checks, was_full): (Vec<SharedGraphsCheck>, bool) = vm.treesit_shared_graphs_check();
                let joined: usize = checks.iter().map(|check| check.joined.len()).sum();
                if was_full {
                    full.push(format!("{mode} at level {level}"));
                }
                for check in checks {
                    let grammar = grammars.entry(check.grammar).or_default();
                    grammar.queries.extend(check.queries);
                    grammar.table_bytes = grammar.table_bytes.max(check.table_bytes);
                    grammar.differing.extend(check.differing.into_iter().map(|text| format!("{mode}: {text}")));
                    grammar.joined.extend(check.joined);
                    grammar.joined_differing.extend(check.joined_differing.into_iter().map(|text| format!("{mode} {level}: {text}")));
                }
                modes.push(format!("{mode} {level}: {outcome}, {joined} joined"));
            }
        }
        (grammars, modes, full)
    });
    let report = grammars.iter()
        .map(|(name, g)| format!("{name}: {} queries, {} joined of {} parts in all, tables {} bytes",
            g.queries.len(), g.joined.len(), g.joined.values().sum::<usize>(), g.table_bytes))
        .collect::<Vec<_>>().join("\n");
    eprintln!("{report}\n{}", modes.join("\n"));
    let differing: Vec<_> = grammars.values().flat_map(|g| &g.differing).collect();
    assert!(differing.is_empty(), "compiled otherwise without the shared tables:\n{differing:#?}");
    let joined_differing: Vec<_> = grammars.values().flat_map(|g| &g.joined_differing).collect();
    assert!(joined_differing.is_empty(), "joined otherwise than their text compiles:\n{joined_differing:#?}");
    assert!(full.is_empty(), "the memo reached its bound, so some queries went unchecked: {full:?}");
    let unchecked: Vec<_> = romacs_grammars::BUNDLED.iter().map(|g| g.name)
        .filter(|name| grammars.get(name).is_none_or(|g| g.queries.is_empty()))
        .collect();
    assert!(unchecked.is_empty(), "no mode compiled a query for {unchecked:?}:\n{}", modes.join("\n"));
    let unjoined: Vec<_> = grammars.iter().filter(|(_, g)| g.joined.is_empty()).map(|(name, _)| name).collect();
    assert!(unjoined.is_empty(), "no mode joined the settings' queries of {unjoined:?}:\n{report}");
}
