//! Compiled queries, shared: one compilation per grammar and query text
//! for the VM, where a major mode compiles the same queries for every
//! buffer it sets up (c-ts-mode's font-lock settings probe each optional
//! keyword with `treesit-query-valid-p`). A failure is kept as well, so a
//! probe that fails fails once.
//!
//! Lisp sees nothing of it: each `treesit-query-compile` still makes a
//! query object of its own, with its own source, which holds the shared
//! `Compiled`, and a failure's signal is made anew from the caller's
//! source. The key is the query text, predicates and all,
//! so two sources that expand alike share. The memo is the VM's
//! (`Vm::treesit_queries`), as the compiled queries are its alone: a
//! worker VM compiles its own. A query keeps its text (`Compiled::text`),
//! so `romacs--treesit-query-combine` joins its parts' texts without
//! expanding them again, and its joined text is found here in turn. A
//! joined text is made from its compiled parts, not compiled again
//! (`Compiled::join`): to compile it repeats the parse and analysis of
//! every part.
//!
//! What a query's analysis reads of the grammar alone (`GrammarGraphs`)
//! is kept here too, scanned once per grammar at the first query that
//! needs it: a scan walks every parse state of the grammar, and each query
//! takes from it the graphs of its own symbols.
use super::{Compiled, native};
use std::collections::HashMap;
use std::sync::Arc;

/// What compiling gives: the shared query, or the compiler's error offset
/// and GNU's description of its type.
pub(crate) type Outcome = Result<Arc<Compiled>, (u32, &'static str)>;

/// A loaded grammar, as the memo tells them apart: its `TSLanguage`'s
/// address, which no other grammar can take for the session since no
/// grammar library is closed, and the ABI it was built for. A library
/// loaded again from another file is another mapping, and so another
/// address: its queries are its own.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Grammar {
    address: usize,
    abi: u32,
}

impl Grammar {
    fn of(language: &native::Language) -> Self {
        Self { address: language.address(), abi: language.abi_version() }
    }
}

/// The most outcomes kept; past it, the least recently used goes. A mode
/// compiles a few dozen; queries made afresh by a program are what the
/// bound is for.
const CAPACITY: usize = 512;

struct Entry {
    outcome: Outcome,
    /// The memo's clock at the entry's last use.
    used: u64,
}

/// `Send`, as a `Vm` moving to another thread needs its query memo to be.
const _: fn() = || { fn send<T: Send>() {} send::<Memo>(); };

/// The VM's compiled queries by grammar and text.
#[derive(Default)]
pub(crate) struct Memo {
    entries: HashMap<Grammar, HashMap<Box<[u8]>, Entry>>,
    /// The tables each grammar's queries share, kept for the session as
    /// the grammar is: the outcomes' bound does not reach them.
    graphs: HashMap<Grammar, native::GrammarGraphs>,
    len: usize,
    clock: u64,
    /// The texts `joined` made from their parts, and how many parts each
    /// had, which the check compares with a compile of their text.
    #[cfg(feature = "test-hooks")]
    joins: HashMap<(Grammar, Box<[u8]>), usize>,
}

impl Memo {
    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0 && self.graphs.is_empty()
    }
    /// SOURCE compiled for LANGUAGE, once per grammar and text.
    pub(crate) fn compiled(&mut self, language: &native::Language, source: &[u8]) -> Outcome {
        let grammar = Grammar::of(language);
        if let Some(outcome) = self.lookup(grammar, source) {
            return outcome;
        }
        self.compile_fresh(language, grammar, source)
    }
    /// TEXT compiled for LANGUAGE, as `compiled` gives it, where TEXT is
    /// PARTS's texts in order, each followed by a newline: made from PARTS
    /// when each was compiled for LANGUAGE (`Compiled::join`).
    pub(crate) fn joined(&mut self, language: &native::Language, parts: &[Arc<Compiled>], text: &[u8]) -> Outcome {
        let grammar = Grammar::of(language);
        if let Some(outcome) = self.lookup(grammar, text) {
            return outcome;
        }
        if parts.iter().any(|part| part.grammar != grammar) {
            return self.compile_fresh(language, grammar, text);
        }
        let outcome = Ok(Arc::new(Compiled::join(grammar, parts, text)));
        self.insert(grammar, text, outcome.clone());
        #[cfg(feature = "test-hooks")]
        self.joins.insert((grammar, text.into()), parts.len());
        outcome
    }
    /// SOURCE compiled for LANGUAGE, GRAMMAR, and kept.
    fn compile_fresh(&mut self, language: &native::Language, grammar: Grammar, source: &[u8]) -> Outcome {
        let graphs = self.graphs.entry(grammar).or_default();
        let outcome = native::Query::new_sharing(language, source, graphs)
            .map(|query| Arc::new(Compiled::new(grammar, query, source)));
        self.insert(grammar, source, outcome.clone());
        outcome
    }
    fn lookup(&mut self, grammar: Grammar, source: &[u8]) -> Option<Outcome> {
        self.clock += 1;
        let entry = self.entries.get_mut(&grammar)?.get_mut(source)?;
        entry.used = self.clock;
        Some(entry.outcome.clone())
    }
    fn insert(&mut self, grammar: Grammar, source: &[u8], outcome: Outcome) {
        if self.len >= CAPACITY {
            self.evict();
        }
        self.clock += 1;
        let entry = Entry { outcome, used: self.clock };
        if self.entries.entry(grammar).or_default().insert(source.into(), entry).is_none() {
            self.len += 1;
        }
    }
    /// Drop the least recently used outcome.
    fn evict(&mut self) {
        let oldest = self.entries.iter()
            .flat_map(|(&grammar, sources)| sources.iter().map(move |(source, e)| (e.used, grammar, source)))
            .min_by_key(|&(used, ..)| used)
            .map(|(_, grammar, source)| (grammar, source.clone()));
        let Some((grammar, source)) = oldest else { return };
        let sources = self.entries.get_mut(&grammar).expect("the oldest entry's grammar");
        sources.remove(&source);
        if sources.is_empty() {
            self.entries.remove(&grammar);
        }
        self.len -= 1;
    }
}

/// What `Vm::treesit_shared_graphs_check` finds for one bundled grammar.
#[cfg(feature = "test-hooks")]
#[derive(Debug)]
pub struct SharedGraphsCheck {
    /// The grammar's name.
    pub grammar: &'static str,
    /// The texts the memo holds for it, each compiled with and without its
    /// shared tables.
    pub queries: Vec<String>,
    /// Those whose program or error differs without them.
    pub differing: Vec<String>,
    /// The texts among them the memo made from their compiled parts, each
    /// with how many parts it had.
    pub joined: Vec<(String, usize)>,
    /// Those of `joined` that differ from a compile of their text.
    pub joined_differing: Vec<String>,
    /// The shared tables' size in bytes (`GrammarGraphs::bytes`).
    pub table_bytes: usize,
}

#[cfg(feature = "test-hooks")]
impl Memo {
    /// Each bundled grammar's check; the memo's other grammars go unchecked.
    fn check_shared(&mut self) -> Vec<SharedGraphsCheck> {
        let mut checks = Vec::new();
        for bundled in super::bundled_grammars() {
            let language = native::Language::from_function(bundled.language);
            let grammar = Grammar::of(&language);
            // A text joined from parts compiled before the last check has
            // no tables here yet: the check scans them.
            let (Some(sources), graphs) = (self.entries.get(&grammar), self.graphs.entry(grammar).or_default()) else {
                continue;
            };
            let text = |source: &[u8]| String::from_utf8_lossy(source).into_owned();
            let differing = sources.keys().map(Box::as_ref)
                .filter(|source| !native::Query::sharing_agrees(&language, source, graphs))
                .map(text)
                .collect();
            let joined: Vec<_> = sources.iter()
                .filter_map(|(source, entry)| Some((source, entry, *self.joins.get(&(grammar, source.clone()))?)))
                .collect();
            let joined_differing = joined.iter()
                .filter(|(source, entry, _)| {
                    let compiled = native::Query::new_sharing(&language, source, graphs).map(|query| Compiled::new(grammar, query, source));
                    entry.outcome.as_deref().ok() != compiled.as_ref().ok()
                })
                .map(|(source, ..)| text(source))
                .collect();
            checks.push(SharedGraphsCheck {
                grammar: bundled.name,
                queries: sources.keys().map(Box::as_ref).map(text).collect(),
                differing,
                joined: joined.iter().map(|&(source, _, parts)| (text(source), parts)).collect(),
                joined_differing,
                table_bytes: graphs.bytes(),
            });
        }
        checks
    }
}

#[cfg(feature = "test-hooks")]
impl crate::Vm {
    /// Compile each query the memo holds again, with and without its
    /// grammar's shared tables, and compare; then empty the memo, so the
    /// next check sees only what is compiled after this one. With each
    /// grammar's report, whether the memo had reached its bound, when a
    /// query compiled since the last check may have gone unchecked.
    pub fn treesit_shared_graphs_check(&mut self) -> (Vec<SharedGraphsCheck>, bool) {
        let full = self.treesit_queries.len >= CAPACITY;
        let checks = self.treesit_queries.check_shared();
        self.treesit_queries = Memo::default();
        (checks, full)
    }
}

#[cfg(test)]
mod tests {
    use super::{CAPACITY, Compiled, Grammar, Memo, native};
    use std::sync::Arc;

    /// The C grammar as the loader finds it (`tests/treesit.rs` needs it
    /// too): GNU's names for a bare `libtree-sitter-c`, searched as dlopen
    /// searches (LD_LIBRARY_PATH, the loader's cache, its default
    /// directories); with COPY, a copy of the file it found, loaded from
    /// there.
    fn c_grammar(copy: Option<&std::path::Path>) -> native::Language {
        let found = |library| native::language_symbol(library, b"tree_sitter_c").expect("tree_sitter_c");
        let mut errors = Vec::new();
        let (library, _) = native::open_first(&[b"libtree-sitter-c".to_vec()], &[b".so".to_vec()], &mut errors)
            .unwrap_or_else(|| panic!("the C grammar, as the loader finds it: {errors:?}"));
        let (language, file) = found(library);
        eprintln!("the C grammar: {file:?}");
        let Some(to) = copy else { return language };
        let file = file.expect("the loader names the C grammar's file");
        std::fs::copy(&file, to).unwrap_or_else(|e| panic!("a copy of {file}: {e}"));
        let library = native::open_library(to.as_os_str().as_encoded_bytes()).expect("the copy opens");
        found(library).0
    }

    #[test]
    fn one_grammar_shares_and_a_second_load_does_not() {
        let dir = std::env::temp_dir().join(format!("query-memo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = c_grammar(None);
        let again = c_grammar(None);
        let other = c_grammar(Some(&dir.join("libtree-sitter-c-copy.so")));
        assert_eq!(Grammar::of(&first), Grammar::of(&again), "one library opened twice is one grammar");
        assert_ne!(Grammar::of(&first), Grammar::of(&other), "a copy under another path is loaded apart");
        let text = b"(number_literal) @n";
        let mut memo = Memo::default();
        let (a, b, c) = (memo.compiled(&first, text).unwrap(), memo.compiled(&again, text).unwrap(), memo.compiled(&other, text).unwrap());
        assert!(Arc::ptr_eq(&a, &b), "one grammar and text compile once");
        assert!(!Arc::ptr_eq(&a, &c), "another load's queries are its own");
        assert_eq!(c.query.pattern_count(), 1);
        // A failure is kept, and given again as it was.
        assert_eq!(memo.compiled(&first, b"(bogus) @n").err(), Some((1, "Node type error at")));
        assert_eq!(memo.compiled(&first, b"(bogus) @n").err(), Some((1, "Node type error at")));
        assert_eq!(memo.len, 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_text_is_joined_from_parts_of_its_own_grammar_and_kept() {
        let dir = std::env::temp_dir().join(format!("query-memo-join-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (first, other) = (c_grammar(None), c_grammar(Some(&dir.join("libtree-sitter-c-copy.so"))));
        let texts: [&[u8]; 2] = [b"(number_literal) @n", b"(string_literal) @s (#match? @s \"x\")"];
        let text = b"(number_literal) @n\n(string_literal) @s (#match? @s \"x\")\n";
        let compiled = Compiled::new(Grammar::of(&first), native::Query::new(&first, text).unwrap(), text);
        let mut memo = Memo::default();
        let parts = texts.map(|part| memo.compiled(&first, part).unwrap());
        let joined = memo.joined(&first, &parts, text).unwrap();
        assert!(memo.joins.contains_key(&(Grammar::of(&first), text[..].into())), "made from its parts");
        assert!(*joined == compiled, "as its text compiles");
        assert!(Arc::ptr_eq(&joined, &memo.compiled(&first, text).unwrap()), "kept under its text");
        let mut memo = Memo::default();
        let parts = [memo.compiled(&other, texts[0]).unwrap(), memo.compiled(&first, texts[1]).unwrap()];
        let joined = memo.joined(&first, &parts, text).unwrap();
        assert!(memo.joins.is_empty(), "a part of another grammar is not joined");
        assert!(*joined == compiled, "its text is compiled instead");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_memo_keeps_its_bound_dropping_the_least_recently_used() {
        let grammar = Grammar { address: 1, abi: 15 };
        let mut memo = Memo::default();
        for i in 0..CAPACITY {
            memo.insert(grammar, format!("q{i}").as_bytes(), Err((0, "x")));
        }
        assert!(memo.lookup(grammar, b"q0").is_some());
        memo.insert(grammar, b"new", Err((0, "x")));
        assert_eq!(memo.len, CAPACITY);
        assert!(memo.lookup(grammar, b"q0").is_some(), "a recent use stays");
        assert!(memo.lookup(grammar, b"q1").is_none(), "the least recently used goes");
        assert!(memo.lookup(grammar, b"new").is_some());
    }
}
