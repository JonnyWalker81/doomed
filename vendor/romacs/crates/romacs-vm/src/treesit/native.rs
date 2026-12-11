//! The tree-sitter runtime behind GNU treesit.c's primitives, through the
//! tree-sitter crate's safe API. Grammars are dlopened as GNU does
//! (`dynlib.c`). A Lisp node stores the runtime's `TSNode` beside the
//! owner of its generation, so a method can borrow the node for a call.
//! Type names are read raw because the binding panics on a missing name.
//! The Rust query engine borrows this module's trees for structural search.
use std::ffi::{CStr, CString};
use std::sync::Arc;
use tree_sitter::ffi;

#[cfg(test)]
#[path = "query_oracle_tests.rs"]
mod query_oracle;

pub(crate) use ffi::{TSInputEdit, TSPoint};
use ffi::TSNode;
pub(crate) use super::query::{GrammarGraphs, Match, PredicateStep, Query};

pub(crate) const ABI_VERSION: u32 = tree_sitter::LANGUAGE_VERSION as u32;
pub(crate) const MIN_ABI_VERSION: u32 = tree_sitter::MIN_COMPATIBLE_LANGUAGE_VERSION as u32;
pub(crate) const POINT_1_0: TSPoint = TSPoint { row: 1, column: 0 };

/// A grammar: the `TSLanguage` of a library that is never closed (GNU
/// keeps every grammar for the session), or one linked in.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Language(tree_sitter::Language);

/// A grammar library, open for the rest of the session: GNU never closes
/// one, even when its symbol is missing.
#[derive(Clone, Copy)]
pub(crate) struct Library(&'static libloading::os::unix::Library);

/// dynlib_open (`RTLD_LAZY | RTLD_GLOBAL`): the library, or dlerror's message.
pub(crate) fn open_library(path: &[u8]) -> Result<Library, String> {
    use libloading::os::unix::{Library as Dl, RTLD_GLOBAL, RTLD_LAZY};
    use std::os::unix::ffi::OsStrExt;
    let path = CString::new(path).map_err(|_| "invalid file name".to_string())?;
    // SAFETY: loading a grammar runs its initializers, as GNU's dlopen of it
    // does; a tree-sitter grammar library has none that need more than the
    // C runtime this process already has.
    match unsafe { Dl::open(Some(std::ffi::OsStr::from_bytes(path.as_bytes())), RTLD_LAZY | RTLD_GLOBAL) } {
        Ok(library) => Ok(Library(Box::leak(Box::new(library)))),
        Err(libloading::Error::DlOpenUnknown) => Err("dlopen failed".into()),
        Err(error) => Err(error.to_string()),
    }
}

/// dynlib_open of each name GNU tries for STEMS, in its order: the
/// first library that opens and its file name, else None with every
/// attempt's message in ERRORS.
pub(crate) fn open_first(stems: &[Vec<u8>], suffixes: &[Vec<u8>], errors: &mut Vec<String>) -> Option<(Library, Vec<u8>)> {
    for stem in stems {
        // GNU conses each suffix's names before the last's.
        for suffix in suffixes.iter().rev() {
            let mut plain = stem.clone();
            plain.extend_from_slice(suffix);
            let mut candidates = vec![plain.clone()];
            for version in (MIN_ABI_VERSION..=ABI_VERSION).rev() {
                candidates.push([&plain[..], format!(".{version}.0").as_bytes()].concat());
            }
            candidates.push([&plain[..], b".0"].concat());
            candidates.push([&plain[..], b".0.0"].concat());
            for candidate in candidates {
                match open_library(&candidate) {
                    Ok(handle) => return Some((handle, candidate)),
                    Err(message) => errors.push(message),
                }
            }
        }
    }
    None
}

/// dynlib_sym of the grammar function NAME in LIBRARY, called: its language
/// and the library's file name (dynlib_addr), or dlerror's message.
pub(crate) fn language_symbol(library: Library, name: &[u8]) -> Result<(Language, Option<String>), String> {
    let name = CString::new(name).map_err(|_| "invalid symbol name".to_string())?;
    // SAFETY: the symbol is read as an address only, never called through
    // this type.
    let symbol: *mut std::ffi::c_void = match unsafe { library.0.get::<*mut std::ffi::c_void>(name.as_bytes_with_nul()) } {
        Ok(symbol) => *symbol,
        Err(libloading::Error::DlSymUnknown) => std::ptr::null_mut(),
        Err(error) => return Err(error.to_string()),
    };
    if symbol.is_null() {
        return Err(format!("undefined symbol: {}", name.to_string_lossy()));
    }
    let filename = library_file(symbol);
    // SAFETY: a grammar library's `tree_sitter_LANG' takes nothing and
    // returns its static TSLanguage, and the library is never closed.
    let function = unsafe { tree_sitter_language::LanguageFn::from_raw(std::mem::transmute::<*mut std::ffi::c_void, unsafe extern "C" fn() -> *const ()>(symbol)) };
    Ok((Language::from_function(function), filename))
}

/// The file of the loaded library holding ADDRESS (dladdr, which
/// libloading lacks).
fn library_file(address: *const std::ffi::c_void) -> Option<String> {
    let mut info = std::mem::MaybeUninit::<libc::Dl_info>::zeroed();
    // SAFETY: dladdr fills INFO when it returns nonzero; its file name is
    // the loader's string for a library that is never closed.
    unsafe {
        if libc::dladdr(address, info.as_mut_ptr()) == 0 { return None; }
        let name = info.assume_init().dli_fname;
        (!name.is_null()).then(|| CStr::from_ptr(name).to_string_lossy().into_owned())
    }
}

impl Language {
    pub(super) fn binding(&self) -> &tree_sitter::Language {
        &self.0
    }
    /// The language a grammar's `tree_sitter_LANG` returns.
    pub(crate) fn from_function(function: tree_sitter_language::LanguageFn) -> Self {
        Language(tree_sitter::Language::new(function))
    }
    pub(crate) fn abi_version(&self) -> u32 {
        self.0.abi_version() as u32
    }
    /// The loaded grammar's `TSLanguage` address: its identity for the
    /// session, since no grammar library is ever closed (`Library`), so no
    /// other grammar can come to occupy it.
    pub(crate) fn address(&self) -> usize {
        // A static grammar's copy is itself: no count is kept for it.
        self.0.clone().into_raw() as usize
    }
    /// Whether this runtime can parse with it (GNU's throwaway parser check).
    pub(crate) fn compatible(&self) -> bool {
        Parser::new().set_language(self)
    }
}

/// A parser's parse tree, the one text edits change: owned by its core,
/// never shared. What nodes read is a [`Generation`] of it, frozen at the
/// first node asked of a publication (`generation`) and kept by every node,
/// walk and query cursor of that publication; an edit after it changes this
/// tree only, copying the subtrees the generation shares, so a node sees its
/// generation as it was made (as GNU's nodes keep their offsets).
pub(crate) struct Tree {
    tree: tree_sitter::Tree,
    revision: Revision,
    comparison: Option<Arc<Comparison>>,
    parsed_from_scratch: bool,
    /// The progress checks of the reparse that made it, one each hundred
    /// parser operations; zero for a first parse (`Vm::treesit_parse_now`).
    reparse_checks: u32,
    generation: Option<Arc<Generation>>,
}

/// A tree generation nodes read: a copy of a parser's tree taken once per
/// publication, which nothing edits. One `Generation` is one `TSTree`, so
/// `ts_node_eq`, which compares the tree pointer, is stable for its nodes
/// (§2.1), and each publication's nodes are a tree of their own.
pub(crate) struct Generation {
    tree: tree_sitter::Tree,
}

/// Copies of a parse share an origin when the parsers belong to the same
/// text's registry, which applies each edit to the whole group. A copy
/// across registries or a parser's private view edit starts a new origin.
#[derive(Clone)]
pub(crate) struct Revision {
    origin: std::sync::Arc<()>,
    edits: u64,
}

struct Comparison {
    old: Revision,
    included: Vec<(u32, u32)>,
    changed: Vec<(u32, u32)>,
}

/// `Send`, as a `Vm` moving to another thread needs its trees' revisions to be.
const _: fn() = || { fn send<T: Send>() {} send::<Revision>(); send::<Comparison>(); };

impl Revision {
    fn new() -> Self {
        Self { origin: std::sync::Arc::new(()), edits: 0 }
    }
}

/// A tree no thread holds yet, on its way to or from the one that parses.
pub(crate) struct Loose {
    tree: tree_sitter::Tree,
    parsed_from_scratch: bool,
}

impl Loose {
    pub(crate) fn tree(self) -> Tree {
        Tree::new(self.tree, self.parsed_from_scratch, 0)
    }
}

fn point(p: TSPoint) -> tree_sitter::Point {
    tree_sitter::Point { row: p.row as usize, column: p.column as usize }
}

impl Tree {
    fn new(tree: tree_sitter::Tree, parsed_from_scratch: bool, reparse_checks: u32) -> Self {
        Self { tree, revision: Revision::new(), comparison: None, parsed_from_scratch, reparse_checks, generation: None }
    }

    pub(crate) fn parsed_from_scratch(&self) -> bool {
        self.parsed_from_scratch
    }

    /// The progress checks the reparse that made this tree took.
    pub(crate) fn reparse_checks(&self) -> u32 {
        self.reparse_checks
    }

    /// Forget what the reparse that made this tree took: it was a large
    /// edit's, no measure of a small one's.
    pub(crate) fn forget_reparse_checks(&mut self) {
        self.reparse_checks = 0;
    }

    pub(crate) fn revision(&self) -> Revision {
        self.revision.clone()
    }

    pub(crate) fn forget_revision(&mut self) {
        self.revision = Revision::new();
        self.comparison = None;
    }

    /// ts_tree_edit of this tree, as GNU edits its tree; the generation its
    /// nodes read stays as it was.
    pub(crate) fn edit(&mut self, edit: &TSInputEdit) {
        self.comparison = None;
        if let Some(edits) = self.revision.edits.checked_add(1) {
            self.revision.edits = edits;
        } else {
            self.revision = Revision::new();
        }
        self.tree.edit(&tree_sitter::InputEdit {
            start_byte: edit.start_byte as usize,
            old_end_byte: edit.old_end_byte as usize,
            new_end_byte: edit.new_end_byte as usize,
            start_position: point(edit.start_point),
            old_end_position: point(edit.old_end_point),
            new_end_position: point(edit.new_end_point),
        });
    }
    /// The generation this publication's nodes read, frozen at the first ask.
    pub(crate) fn generation(&mut self) -> Arc<Generation> {
        Arc::clone(self.generation.get_or_insert_with(|| Arc::new(Generation { tree: self.tree.clone() })))
    }
    /// This tree, new from a parse, to send to another thread.
    pub(crate) fn loose(self) -> Loose {
        Loose { tree: self.tree, parsed_from_scratch: self.parsed_from_scratch }
    }
    /// `ts_tree_copy` for another thread to parse from: a tree of its own,
    /// sharing this one's subtrees. No node is made of it here.
    pub(crate) fn share(&self) -> Loose {
        Loose { tree: self.tree.clone(), parsed_from_scratch: self.parsed_from_scratch }
    }
    /// ts_tree_copy: a tree of its own to edit, sharing this one's subtrees
    /// until the edits part them, so O(1) in the tree's size, with this
    /// tree's revision and comparison. Its nodes are a generation of its own.
    pub(crate) fn duplicate(&self) -> Tree {
        Tree { tree: self.tree.clone(), revision: self.revision.clone(), comparison: self.comparison.clone(),
               parsed_from_scratch: self.parsed_from_scratch, reparse_checks: self.reparse_checks, generation: None }
    }
    /// ts_tree_get_changed_ranges from OLD to this tree, as byte ranges.
    pub(crate) fn changed_since(&self, old: &Tree) -> Vec<(u32, u32)> {
        COMPARISONS.with(|n| n.set(n.get() + 1));
        old.tree.changed_ranges(&self.tree)
            .map(|r| (r.start_byte as u32, r.end_byte as u32)).collect()
    }

    pub(crate) fn publish_comparison(&mut self, old: Revision, included: Vec<(u32, u32)>, changed: Vec<(u32, u32)>) {
        self.comparison = Some(Arc::new(Comparison { old, included, changed }));
    }

    /// The published comparison belongs to this new tree. A handle with
    /// different input still needs its own ranges for its notifiers.
    pub(crate) fn compare(&mut self, old: &Tree, included: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
        let revision = old.revision();
        if let Some(published) = self.comparison.as_deref()
            && Arc::ptr_eq(&published.old.origin, &revision.origin)
            && published.old.edits == revision.edits && published.included == included
        {
            return published.changed.clone();
        }
        let changed = self.changed_since(old);
        if self.comparison.is_none() && self.included_ranges() == included {
            self.publish_comparison(revision, included, changed.clone());
        }
        changed
    }

    pub(crate) fn included_ranges(&self) -> Vec<(u32, u32)> {
        byte_ranges(&self.tree.included_ranges())
    }
}

impl Generation {
    pub(crate) fn root(&self) -> Node {
        self.tree.root_node().into()
    }
    pub(super) fn binding(&self) -> &tree_sitter::Tree {
        &self.tree
    }
}

fn byte_ranges(ranges: &[tree_sitter::Range]) -> Vec<(u32, u32)> {
    let byte = |offset: usize| u32::try_from(offset).unwrap_or(u32::MAX);
    ranges.iter().map(|range| (byte(range.start_byte), byte(range.end_byte))).collect()
}

/// One read of a parse: a run of the text, or a raw byte's two internal
/// bytes (`mod.rs` `Reader`).
pub(crate) enum Chunk<'a> {
    Text(&'a [u8]),
    /// A placeholder's character in GNU's internal form: its LEN bytes.
    Raw { bytes: [u8; 4], len: usize },
}
impl AsRef<[u8]> for Chunk<'_> {
    fn as_ref(&self) -> &[u8] {
        match self { Chunk::Text(bytes) => bytes, Chunk::Raw { bytes, len } => &bytes[..*len] }
    }
}

/// The reader of one parse: the bytes after a tree offset, or empty at the
/// end (GNU `treesit_read_buffer`).
pub(crate) trait Source {
    fn read(&self, offset: usize) -> Chunk<'_>;
}

thread_local! {
    /// The parses this thread ran (`parses_on_this_thread`).
    static PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The changed-range comparisons this thread ran.
    static COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
/// How many changed-range comparisons the calling thread has run.
#[must_use]
pub fn comparisons_on_this_thread() -> usize {
    COMPARISONS.with(std::cell::Cell::get)
}
/// The parses every thread of the process has run.
static PARSES_IN_PROCESS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// How many parses the calling thread has run: what tells a parse the
/// evaluator paid for from one a parse thread ran for it.
pub fn parses_on_this_thread() -> usize {
    PARSES.with(std::cell::Cell::get)
}
/// How many parses the process has run on any thread: what tells that a
/// buffer was not parsed at all.
pub fn parses_in_process() -> usize {
    PARSES_IN_PROCESS.load(std::sync::atomic::Ordering::Relaxed)
}

/// A runtime parser, or none in a dead one: a copy's (`Object::disarmed`),
/// whose runtime parser stays in its source's process. A dead parser has no
/// language, includes nothing and parses nothing.
pub(crate) struct Parser(Option<tree_sitter::Parser>);
impl Parser {
    pub(crate) fn new() -> Self {
        Self(Some(tree_sitter::Parser::new()))
    }
    /// A parser with no runtime parser, which parses nothing.
    pub(crate) fn dead() -> Self {
        Self(None)
    }
    /// Its language, None before one is set.
    pub(crate) fn language(&self) -> Option<Language> {
        self.0.as_ref()?.language().map(|language| Language((*language).clone()))
    }
    pub(crate) fn set_language(&mut self, language: &Language) -> bool {
        self.0.as_mut().is_some_and(|parser| parser.set_language(&language.0).is_ok())
    }
    /// ts_parser_set_included_ranges; an empty list means the whole text.
    pub(crate) fn set_included_ranges(&mut self, ranges: &[(u32, u32)]) -> bool {
        let zero = tree_sitter::Point { row: 0, column: 0 };
        let ranges: Vec<tree_sitter::Range> = ranges.iter().map(|&(start, end)| tree_sitter::Range {
            start_byte: start as usize, end_byte: end as usize, start_point: zero, end_point: zero,
        }).collect();
        self.0.as_mut().is_some_and(|parser| parser.set_included_ranges(&ranges).is_ok())
    }
    /// `ts_parser_included_ranges`, as `set_included_ranges` takes them.
    pub(crate) fn included_ranges(&self) -> Vec<(u32, u32)> {
        self.0.as_ref().map_or_else(Vec::new, |parser| byte_ranges(&parser.included_ranges()))
    }
    /// Whether its included ranges show all of a text of LENGTH bytes: the
    /// runtime's default, or one range that covers it.
    pub(crate) fn sees_all(&self, length: u32) -> bool {
        self.0.as_ref().is_some_and(|parser| {
            matches!(parser.included_ranges()[..], [range] if range.start_byte == 0 && range.end_byte >= length as usize)
        })
    }
    /// ts_parser_parse of SOURCE, reusing OLD's unchanged subtrees.
    pub(crate) fn parse(&mut self, old: Option<&Tree>, source: &dyn Source) -> Option<Tree> {
        self.parse_until(old, source, &crate::quit::NativeStop::never()).expect("never stopped")
    }
    /// `parse`, asking STOP as it goes (the runtime's progress callback):
    /// Err once STOP stopped it, the parser reset so that the next parse
    /// starts afresh rather than resuming this one.
    pub(crate) fn parse_until(&mut self, old: Option<&Tree>, source: &dyn Source, stop: &crate::quit::NativeStop)
                              -> Result<Option<Tree>, crate::quit::Stopped> {
        let mut calls = 0u32;
        self.parse_checked(old, source, stop.armed(), || {
            calls = calls.wrapping_add(1);
            calls.is_multiple_of(64) && stop.due()
        })
    }
    /// `parse`, given up past BUDGET of the parser's progress checks, one
    /// each hundred parser operations, which it spends: Err then, the
    /// parser reset.
    pub(crate) fn parse_within(&mut self, old: Option<&Tree>, source: &dyn Source, budget: &mut u32)
                               -> Result<Option<Tree>, crate::quit::Stopped> {
        self.parse_checked(old, source, true, || match budget.checked_sub(1) {
            Some(left) => { *budget = left; false }
            None => true,
        })
    }
    /// The parse, counting its progress checks and asking STOP at each
    /// when ARMED.
    fn parse_checked(&mut self, old: Option<&Tree>, source: &dyn Source, armed: bool, mut stop: impl FnMut() -> bool)
                     -> Result<Option<Tree>, crate::quit::Stopped> {
        PARSES.with(|n| n.set(n.get() + 1));
        PARSES_IN_PROCESS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (mut stopped, mut checks) = (false, 0u32);
        let mut progress = |_: &tree_sitter::ParseState| {
            checks = checks.saturating_add(1);
            stopped = armed && stop();
            if stopped { std::ops::ControlFlow::Break(()) } else { std::ops::ControlFlow::Continue(()) }
        };
        let options = tree_sitter::ParseOptions::new().progress_callback(&mut progress);
        let Some(parser) = &mut self.0 else { return Ok(None) };
        let tree = parser.parse_with_options(&mut |offset, _| source.read(offset), old.map(|old| &old.tree), Some(options));
        if stopped {
            parser.reset();
            return Err(crate::quit::Stopped);
        }
        Ok(tree.map(|tree| Tree::new(tree, old.is_none(), if old.is_some() { checks } else { 0 })))
    }
}

/// A node of a live tree generation. Copy, as the runtime's TSNode is; the
/// caller keeps its generation alive (`treesit::Node::tree`). `Send`, as the
/// crate's node is: a generation is a frozen tree.
#[derive(Clone, Copy)]
pub(crate) struct Node(tree_sitter::Node<'static>);

/// `Send`, as a `Vm` moving to another thread needs its Lisp nodes to be.
const _: fn() = || { fn send<T: Send>() {} send::<Node>(); };

macro_rules! node_flag {
    ($($name:ident),* $(,)?) => {$(
        pub(crate) fn $name(self) -> bool { self.ts().$name() }
    )*};
}
macro_rules! node_step {
    ($($name:ident),* $(,)?) => {$(
        pub(crate) fn $name(self) -> Option<Node> { self.0.$name().map(Node) }
    )*};
}

impl From<tree_sitter::Node<'_>> for Node {
    /// NODE, kept past its borrow of the tree: its lifetime is the owner's,
    /// which the type cannot name.
    fn from(node: tree_sitter::Node<'_>) -> Self {
        // SAFETY: a node of a tree its owner keeps alive (see the type),
        // read only while the caller holds the node.
        Node(unsafe { tree_sitter::Node::from_raw(node.into_raw()) })
    }
}

impl Node {
    pub(super) fn raw(self) -> TSNode {
        self.0.into_raw()
    }
    /// The crate's view of this node; nodes it reaches share its lifetime.
    pub(super) fn ts(self) -> tree_sitter::Node<'static> {
        self.0
    }
    node_flag! { is_named, is_missing, is_extra, has_error }
    node_step! { next_sibling, prev_sibling, next_named_sibling, prev_named_sibling }
    /// ts_node_type, None when the runtime has no name for the symbol.
    pub(crate) fn kind(self) -> Option<&'static [u8]> {
        // SAFETY: the node's tree is live (see the type); a non-null name is
        // the grammar's static NUL-terminated string.
        unsafe {
            let name = ffi::ts_node_type(self.raw());
            (!name.is_null()).then(|| CStr::from_ptr(name).to_bytes())
        }
    }
    pub(crate) fn start(self) -> u32 {
        self.ts().start_byte() as u32
    }
    pub(crate) fn end(self) -> u32 {
        self.ts().end_byte() as u32
    }
    pub(crate) fn child_count(self, named: bool) -> u32 {
        if named { self.ts().named_child_count() as u32 } else { self.ts().child_count() as u32 }
    }
    pub(crate) fn child(self, index: u32, named: bool) -> Option<Node> {
        if named { self.0.named_child(index) } else { self.0.child(index) }.map(Node)
    }
    pub(crate) fn field_name_for_child(self, index: u32) -> Option<&'static [u8]> {
        self.ts().field_name_for_child(index).map(str::as_bytes)
    }
    pub(crate) fn child_by_field_name(self, name: &[u8]) -> Option<Node> {
        self.0.child_by_field_name(name).map(Node)
    }
    pub(crate) fn descendant_for_range(self, start: u32, end: u32, named: bool) -> Option<Node> {
        let (start, end) = (start as usize, end as usize);
        if named { self.0.named_descendant_for_byte_range(start, end) } else { self.0.descendant_for_byte_range(start, end) }.map(Node)
    }
    /// ts_node_string: the S-expression of the subtree.
    pub(crate) fn sexp(self) -> Vec<u8> {
        self.ts().to_sexp().into_bytes()
    }
    /// ts_node_eq: the same tree pointer and node id.
    pub(crate) fn same(self, other: Node) -> bool {
        self.identity() == other.identity()
    }
    /// The identity `ts_node_eq` compares, for `sxhash-equal`.
    pub(crate) fn identity(self) -> (usize, usize) {
        let raw = self.raw();
        (raw.tree as usize, raw.id as usize)
    }
}

/// A tree cursor, deleted when dropped. Like a node, it reads a tree its
/// owner keeps alive.
#[derive(Clone)]
pub(crate) struct Cursor(tree_sitter::TreeCursor<'static>);

thread_local! {
    static SCRATCH_CURSOR: std::cell::RefCell<Option<Cursor>> = const { std::cell::RefCell::new(None) };
}

impl Cursor {
    pub(crate) fn new(node: Node) -> Self {
        Self(node.ts().walk())
    }
    pub(crate) fn node(&self) -> Node {
        Node(self.0.node())
    }
    pub(crate) fn parent(&mut self) -> bool {
        self.0.goto_parent()
    }
    pub(crate) fn first_child(&mut self) -> bool {
        self.0.goto_first_child()
    }
    pub(crate) fn next_sibling(&mut self) -> bool {
        self.0.goto_next_sibling()
    }
    pub(crate) fn previous_sibling(&mut self) -> bool {
        self.0.goto_previous_sibling()
    }
    /// ts_tree_cursor_goto_first_child_for_byte: the child's index or -1.
    pub(crate) fn first_child_for_byte(&mut self, byte: u32) -> i64 {
        self.0.goto_first_child_for_byte(byte as usize).map_or(-1, |index| index as i64)
    }
}

/// Run F on a thread-local scratch cursor reset to NODE, avoiding
/// per-call `ts_tree_cursor_new` / `ts_tree_cursor_delete` allocations.
pub(crate) fn with_scratch_cursor<R>(node: Node, f: impl FnOnce(&mut Cursor) -> R) -> R {
    SCRATCH_CURSOR.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            let cursor = match guard.as_mut() {
                Some(cursor) => {
                    cursor.0.reset(node.ts());
                    cursor
                }
                None => guard.insert(Cursor::new(node)),
            };
            f(cursor)
        } else {
            let mut cursor = Cursor::new(node);
            f(&mut cursor)
        }
    })
}

/// treesit_cursor_helper_1: move CURSOR down to TARGET within LIMIT levels.
pub(crate) fn goto_node(cursor: &mut Cursor, target: Node, start: u32, end: u32, limit: i64) -> bool {
    if limit <= 0 { return false; }
    let mut node = cursor.node();
    if node.same(target) { return true; }
    if !((start != end && cursor.first_child_for_byte(start) != -1) || cursor.first_child()) {
        return false;
    }
    node = cursor.node();
    while node.start() <= end {
        if node.end() >= end && goto_node(cursor, target, start, end, limit - 1) {
            return true;
        }
        if !cursor.next_sibling() { break; }
        node = cursor.node();
    }
    cursor.parent();
    false
}

/// treesit_cursor_helper: a cursor on NODE made from TREE's root.
pub(crate) fn cursor_on(tree: &Generation, node: Node, limit: i64) -> Option<Cursor> {
    let mut cursor = Cursor::new(tree.root());
    goto_node(&mut cursor, node, node.start(), node.end(), limit).then_some(cursor)
}

/// treesit_traverse_sibling_helper.
pub(crate) fn step_sibling(cursor: &mut Cursor, forward: bool, named: bool) -> bool {
    loop {
        let moved = if forward { cursor.next_sibling() } else { cursor.previous_sibling() };
        if !moved { return false; }
        if !named || cursor.node().is_named() { return true; }
    }
}

/// treesit_traverse_child_helper.
pub(crate) fn step_child(cursor: &mut Cursor, forward: bool, named: bool) -> bool {
    if !cursor.first_child() { return false; }
    if !forward { while cursor.next_sibling() {} }
    if !named || cursor.node().is_named() || step_sibling(cursor, forward, true) { return true; }
    cursor.parent();
    false
}

/// What `treesit-subtree-stat` tells of a subtree.
pub(crate) struct Stat { pub depth: i64, pub width: i64, pub count: i64 }

/// NODE's subtree's greatest depth and width and its node count, stopping
/// early once LIMIT `(depth, width)` is exceeded.
pub(crate) fn subtree_stat(node: Node, limit: Option<(i64, i64)>) -> Stat {
    with_scratch_cursor(node, |cursor| {
        let mut stat = Stat { depth: 1, width: 0, count: 0 };
        let mut depth = 0i64;
        let over = |stat: &Stat| limit.is_some_and(|(d, w)| stat.depth > d || stat.width > w);
        loop {
            stat.count += 1;
            while cursor.first_child() {
                depth += 1;
                stat.count += 1;
                let mut width = 1;
                while cursor.next_sibling() { width += 1; }
                stat.width = stat.width.max(width);
                stat.depth = stat.depth.max(depth);
                if over(&stat) { return stat; }
                cursor.parent();
                cursor.first_child();
            }
            stat.depth = stat.depth.max(depth);
            while !cursor.next_sibling() {
                if cursor.parent() { depth -= 1; } else { return stat; }
            }
        }
    })
}

/// Fast case-sensitive match for plain or whole-string-anchored ASCII Emacs
/// regexps against a tree-sitter node type name; None falls back to regex.
pub(crate) fn literal_type_match(pat: &[u8], kind: &[u8]) -> Option<bool> {
    let is_plain = |bytes: &[u8]| {
        bytes.iter().all(|&b| b.is_ascii() && !matches!(b, b'.' | b'*' | b'+' | b'?' | b'[' | b'^' | b'$' | b'\\'))
    };
    if pat.is_empty() {
        return Some(true);
    }
    if is_plain(pat) {
        return Some(kind.len() >= pat.len() && (kind == pat || kind.windows(pat.len()).any(|w| w == pat)));
    }
    if let Some(inner) = pat.strip_prefix(b"\\`").and_then(|s| s.strip_suffix(b"\\'"))
        && is_plain(inner)
    {
        return Some(kind == inner);
    }
    if let Some(inner) = pat.strip_prefix(b"^").and_then(|s| s.strip_suffix(b"$"))
        && is_plain(inner)
        && !kind.contains(&b'\n')
    {
        return Some(kind == inner);
    }
    None
}

#[cfg(test)]
mod literal_match_tests {
    use super::literal_type_match;

    #[test]
    fn literal_and_anchored_node_types() {
        assert_eq!(literal_type_match(b"", b"comment"), Some(true));
        assert_eq!(literal_type_match(b"comment", b"comment"), Some(true));
        assert_eq!(literal_type_match(b"comment", b"line_comment"), Some(true));
        assert_eq!(literal_type_match(b"comment", b"preproc_include"), Some(false));
        assert_eq!(literal_type_match(b"\\`comment\\'", b"comment"), Some(true));
        assert_eq!(literal_type_match(b"\\`comment\\'", b"line_comment"), Some(false));
        assert_eq!(literal_type_match(b"^comment$", b"comment"), Some(true));
        assert_eq!(literal_type_match(b"^comment$", b"line_comment"), Some(false));
        assert_eq!(literal_type_match(b"\\`comment\\|string\\'", b"comment"), None);
        assert_eq!(literal_type_match(b"comment.*", b"comment"), None);
    }
}
