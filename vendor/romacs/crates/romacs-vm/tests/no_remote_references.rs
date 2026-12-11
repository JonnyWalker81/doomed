//! Every place a Value can live outside the four heap tables, named. A later
//! collector relies on the rule that a trace of a table entry reads only that
//! entry's own storage, and that a Value anywhere else is a root or shades at
//! its store (design note gc-smooth.md 4.15). Nothing else enumerates these:
//! a field in no root list is invisible to the collector and to `gc_check`.
//!
//! Each `Vm` field and each `Object` variant declares its GC class at its
//! declaration. Table entry types are derived from the VM's tables and the
//! variants of their payload enums. A public entry field requires a reason.
#[path = "support/rust_tokens.rs"]
mod rust_tokens;
use rust_tokens::{Token, tokens, tokens_at};
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Clone, Copy, Debug)]
enum Class {
    /// The collector reads it as a root at every mark.
    Root,
    /// Holds Values a later collector learns of at their stores: the hook runs.
    Barrier,
    /// Holds Values that shade at their stores once C1 adds the shade. Until
    /// then a store here runs nothing: not `Barrier`.
    Owed,
    /// Read for what a mark reached (an own-obarray symbol, a marked region).
    /// An incremental mark will have to read it again at its finish; until C
    /// does, nothing reads it twice.
    Rescanned,
    /// Holds no heap Value.
    Free,
    /// Keeps nothing alive: the collector clears or checks what it holds, or a
    /// stale one is inert by use.
    Cache,
    /// Holds Values only between two points where no collection runs.
    Transient,
}
use Class::{Barrier, Cache, Free, Owed, Rescanned, Root, Transient};

fn source(name: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(name)).unwrap()
}

/// The body's tokens and their lines, including the opening brace.
fn body_of(text: &str, keyword: &str, name: &str) -> (Vec<String>, Vec<usize>) {
    let (toks, lines): (Vec<_>, Vec<_>) = tokens_at(text).into_iter().unzip();
    let start = toks
        .windows(2)
        .position(|w| w[0] == Token::Ident(keyword.into()) && w[1] == Token::Ident(name.into()))
        .unwrap_or_else(|| panic!("no {keyword} {name}"));
    let open = (start..toks.len()).find(|&i| toks[i] == Token::Punct('{')).unwrap();
    let mut depth = 0;
    let mut out = vec![];
    for t in &toks[open..] {
        match t {
            Token::Punct('{') => depth += 1,
            Token::Punct('}') if depth == 1 => {
                let end = open + out.len();
                return (out, lines[open..end].to_vec());
            }
            Token::Punct('}') => depth -= 1,
            _ => {}
        }
        out.push(match t {
            Token::Ident(name) => name.clone(),
            Token::Punct(c) => c.to_string(),
        });
    }
    panic!("{keyword} {name} never closes");
}

/// Each member a body declares, in order and as often as declared, with
/// where its name stands in BODY.
fn member_declarations(body: &[String]) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    let (mut depth, mut start, mut i) = (0i32, true, 1);
    while i < body.len() {
        let t = body[i].as_str();
        if start && t == "#" {
            let mut d = 0;
            i += 1;
            loop {
                match body[i].as_str() {
                    "[" => d += 1,
                    "]" => d -= 1,
                    _ => {}
                }
                i += 1;
                if d == 0 { break; }
            }
            continue;
        }
        if start && t == "pub" {
            i += 1;
            if body[i] == "(" {
                while body[i] != ")" { i += 1; }
                i += 1;
            }
            continue;
        }
        if start {
            out.push((t.to_owned(), i));
            start = false;
        }
        match t {
            "(" | "[" | "{" | "<" => depth += 1,
            // A `->` or a `>` of `=>` closes nothing; neither appears in these bodies.
            ")" | "]" | "}" | ">" => depth -= 1,
            "," if depth == 0 => start = true,
            _ => {}
        }
        i += 1;
    }
    out
}

fn marks<'a>(text: &'a str, prefix: &str) -> Vec<(usize, usize, &'a str)> {
    let lines: Vec<_> = text.lines().collect();
    lines.iter().enumerate().filter_map(|(i, line)| {
        let value = line.trim_start().strip_prefix(prefix)?;
        Some((i + 1, covered(&lines, i + 1) + 1, value.trim()))
    }).collect()
}

fn classes(file: &str, text: &str, declarations: &[(String, usize)]) -> Vec<String> {
    let mut out = Vec::new();
    let mut unmarked: std::collections::BTreeMap<_, _> = declarations.iter()
        .map(|(name, line)| (*line, name)).collect();
    assert_eq!(unmarked.len(), declarations.len(), "{file}: put each GC declaration on its own line");
    for (line, target, tag) in marks(text, "// GC_CLASS(") {
        if unmarked.remove(&target).is_none() {
            out.push(format!("{file}:{line}: GC_CLASS marks no unclassified declaration"));
        }
        if ![Barrier, Cache, Free, Owed, Rescanned, Root, Transient].iter()
            .any(|class| tag == format!("{class:?})"))
        {
            out.push(format!("{file}:{line}: unknown GC_CLASS({tag}"));
        }
    }
    out.extend(unmarked.into_iter().map(|(line, name)| format!("{file}:{line}: {name} has no GC_CLASS")));
    out
}

#[test]
fn every_vm_field_and_object_variant_has_a_class() {
    let lib = source("lib.rs");
    let mutator = source("mutator.rs");
    let data = source("data.rs");
    let (vm_body, vm_lines) = body_of(&lib, "struct", "Vm");
    let mut vm = member_declarations(&vm_body);
    let mut problems = Vec::new();
    // Each flattened only while Vm declares it once, as the struct alone.
    for (field, ty) in [("mutator", "Mutator"), ("mutator_rest", "MutatorRest")] {
        let at = vm.iter().position(|(name, _)| name == field).expect("Vm holds both mutator parts");
        let (_, index) = vm.remove(at);
        assert!(vm_body.get(index + 1..index + 7).is_some_and(|t| t == [":", "mutator", ":", ":", ty, ","]),
                "Vm declares `{field}: mutator::{ty}`");
    }
    let positions = |words: &[String], lines: &[usize]| {
        member_declarations(words).into_iter().map(|(name, at)| (name, lines[at])).collect::<Vec<_>>()
    };
    let vm: Vec<_> = vm.into_iter().map(|(name, index)| (name, vm_lines[index])).collect();
    let (body, lines) = body_of(&mutator, "struct", "Mutator");
    let mut fields = positions(&body, &lines);
    let (body, lines) = body_of(&mutator, "struct", "MutatorRest");
    fields.extend(positions(&body, &lines));
    let (body, lines) = body_of(&data, "enum", "Object");
    let variants = positions(&body, &lines);
    let field_names: BTreeSet<_> = vm.iter().chain(&fields).map(|(name, _)| name).collect();
    assert_eq!(field_names.len(), vm.len() + fields.len(), "a field name occurs in more than one VM part");
    assert!(vm.len() + fields.len() > 100 && variants.len() > 20, "the class scan found too little");
    problems.extend(classes("lib.rs", &lib, &vm));
    problems.extend(classes("mutator.rs", &mutator, &fields));
    problems.extend(classes("data.rs", &data, &variants));
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The check can fire, both ways.
#[test]
fn a_new_name_and_a_stale_name_are_both_refused() {
    let text = "struct X {\n// GC_CLASS(Root)\nkept: Value,\nadded: Value,\n// GC_CLASS(Free)\n}";
    let (body, lines) = body_of(text, "struct", "X");
    let found: Vec<_> = member_declarations(&body).into_iter().map(|(name, at)| (name, lines[at])).collect();
    let problems = classes("x.rs", text, &found);
    assert_eq!(problems, [
        "x.rs:5: GC_CLASS marks no unclassified declaration",
        "x.rs:4: added has no GC_CLASS",
    ]);
    let (words, _) = body_of(
        "struct Vm { #[cfg(test)] a: Vec<(u8, u8)>, pub(crate) b: [u8; 2], /// c\n c: std::collections::HashMap<u8, u8>, }",
        "struct",
        "Vm",
    );
    let names = |body: &[String]| member_declarations(body).into_iter().map(|(name, _)| name).collect::<Vec<_>>();
    assert_eq!(names(&words), ["a", "b", "c"]);
    let (words, _) = body_of("enum Object { A(Box<u8>), B, /// c\n C(Vec<u8>, u8), }", "enum", "Object");
    assert_eq!(names(&words), ["A", "B", "C"]);
}

/// The `Table` methods that write past the barrier, and who may name them:
/// the collector's own rewrites, and the hash table's setters, whose `Stores`
/// handle tells each store but whose `&mut HashTable` would let a caller write
/// around it. Each name is the method's alone, so any use of it counts. The
/// rule covers names only: a wrapper in an allowed file that hands a method out
/// is that file's to answer for.
const PAST_THE_BARRIER: &[(&str, MayCall)] = &[
    ("collector_entries_mut", collector), ("collector_compact", collector), ("collector_prepend", collector),
    ("hash_mut", |file| ["table.rs", "table_tests.rs", "hash.rs"].contains(&file)),
    ("collector_visit_node", char_table_collector), ("collector_visit_values", char_table_collector),
    // The collector's writes, each from where it is made.
    ("collector_entry_mut", |file| collector(file) || ["forwarded.rs", "undo.rs"].contains(&file)),
    ("collector_set_cdr", |file| collector(file) || file == "undo.rs"),
    ("collector_set_undo_list_of", |file| ["forwarded.rs", "undo.rs"].contains(&file)),
    ("collector_slot_mut", |file| collector(file) || file == "slots.rs"),
    // A built-in condition's startup state, which no Lisp writes.
    ("startup_slot_mut", |file| ["slots.rs", "conditions.rs"].contains(&file)),
    ("collector_change", |file| ["functions.rs", "request_code.rs"].contains(&file)),
    // A secret's wipe (`clear-string`).
    ("unlogged_entry_mut", |file| ["table.rs", "prim.rs"].contains(&file)),
    // Past the value-cell funnel (`slots.rs`: `Vm::var`, `Vm::set_var`): the
    // collector's reads and rewrites.
    ("raw_value", |file| collector(file) || file == "slots.rs"),
    ("raw_value_mut", |file| collector(file) || file == "slots.rs"),
];

/// Whether a file under `src` may call a method.
type MayCall = fn(&str) -> bool;

fn collector(file: &str) -> bool {
    ["table.rs", "table_tests.rs", "table_image_tests.rs", "stamps_tests.rs", "gc.rs", "gc_mark.rs", "gc_check.rs"].contains(&file)
}

/// The collector, and the char table and keymap cursor files that give it
/// their visits: those write node contents past char_table.rs's funnel.
fn char_table_collector(file: &str) -> bool {
    collector(file) || file == "char_table.rs" || file == "map_keymap.rs"
}

/// Each file under `src` that names a method of PAST_THE_BARRIER it may not,
/// as `FILE: METHOD`: a call, a path to it, a reference to it or a macro's
/// argument, any use of the identifier. A comment or a string never counts.
fn names_past_the_barrier(sources: &[(String, String)]) -> Vec<String> {
    let mut problems = vec![];
    for (file, text) in sources {
        let toks = tokens(text);
        for (method, allowed) in PAST_THE_BARRIER {
            if !allowed(file) && toks.contains(&Token::Ident((*method).into())) {
                problems.push(format!("{file}: {method}"));
            }
        }
    }
    problems
}

#[test]
fn only_the_collector_and_the_hash_setters_write_past_the_barrier() {
    let problems = names_past_the_barrier(&sources());
    assert!(problems.is_empty(), "past the barrier: {}", problems.join(", "));
}

/// The check can fire: each method, named from a file that may not, by a
/// call, a path, a reference and a macro's argument.
#[test]
fn a_name_past_the_barrier_is_refused() {
    let file = |name: &str, text: &str| (name.to_owned(), text.to_owned());
    let sources = [
        file("window.rs", "fn f(vm: &mut Vm) { vm.objects.hash_mut(1); vm.conses.collector_compact(|_| {}); }"),
        file("prim/gc_leaf.rs", "fn f(vm: &mut Vm) { vm.cells.collector_entries_mut(); Table::collector_prepend(&mut vm.cells, 1, || NIL); }"),
        file("gc.rs", "fn f(vm: &mut Vm) { vm.cells.collector_entries_mut(); let g = Table::hash_mut; g(&mut vm.objects, 2); }"),
        file("frame.rs", "fn f(vm: &mut Vm) { through!(vm.objects, hash_mut, 3); }"),
        file("hash.rs", "fn f(vm: &mut Vm) { vm.objects.hash_mut(1); } // collector_compact in a comment"),
        file("handle.rs", "fn f(vm: &mut Vm) { let collector_compact_count = 0; vm.hash_mut_ish(); let s = \"collector_prepend\"; }"),
        file("gcov.rs", "fn f(vm: &mut Vm) { vm.cells.collector_entries_mut(); }"),
        file("prim/leaf/casetab.rs", "fn f(t: &mut CharTable) { t.collector_visit_values(&mut seen, &mut |v| *v = NIL); char_table::collector_visit_node(t.root(), &mut seen, &mut |_| {}); }"),
        file("map_keymap.rs", "fn f(n: &CharTableNodeHandle) { collector_visit_node(n, &mut seen, &mut |_| {}); }"),
        file("display.rs", "fn f(slot: &Slot) { slot.raw_value(); let rewrite = Slot::raw_value_mut; }"),
    ];
    assert_eq!(names_past_the_barrier(&sources), [
        "window.rs: collector_compact", "window.rs: hash_mut",
        "prim/gc_leaf.rs: collector_entries_mut", "prim/gc_leaf.rs: collector_prepend",
        "gc.rs: hash_mut",
        "frame.rs: hash_mut",
        "gcov.rs: collector_entries_mut",
        "prim/leaf/casetab.rs: collector_visit_node", "prim/leaf/casetab.rs: collector_visit_values",
        "display.rs: raw_value", "display.rs: raw_value_mut",
    ]);
}

// What a store could write past the barrier, in two lists.
//
// 1. An inventory of the declarations behind a cell or lock: a field, an
//    enum's body or an alias, anywhere under `src`. A shared borrow writes
//    through a cell, so one holding a Value is a store the barrier never sees;
//    those are `Held`, and their number only falls. A declaration says its
//    class where it is declared, in a `// CELL(Class)` comment above it, and
//    its class is the reason. An alias or a generic type that holds a cell
//    counts as one wherever it is named.
// 2. The table entry types, enforced: each VM table names its entry type, each
//    entry enum's variants name their payload types, and an entry type with a
//    field that isn't private is listed until its fields are all private. A
//    `&mut` to an entry comes only from `entry_mut`, which runs the barrier.
//
// Both read declarations by their spelling, so neither proves the barrier sees
// every store. They don't see:
// - a cell type from another crate that `CELL_TYPES` doesn't name, or a cell of
//   the crate's imported under another name (`use crate::indirect::Shared as
//   Hidden`);
// - a cell inside another crate's type, or behind `dyn` or `impl`: the mark's
//   graves ride in a rayon job;
// - a type a macro declares, or a cell held in a local or a closure's capture;
// - statics. The global-state rule in `rooting_brand_rules.rs` sees one whose
//   type spells `Value`, and in a converted module's production code a
//   `static mut`, a `thread_local!`, or a `Cell`, `RefCell`, `Mutex` or
//   `OnceLock`. A static holding a crate type that holds Values, as
//   `gc_mark.rs`'s `GRAVES` does, is seen by neither;
// - a public field of a type an entry holds or derefs to: `AnnotatedBuffer`
//   derefs to `Text`, whose syntax and category tables are `pub(crate)`;
// - which type a name means, beyond this: a name two crate types share must
//   be spelled in its own file or after its own module (`frame::Frame`, or
//   `crate::` for `lib.rs`), only the path's last word compared with the
//   file's name, which can repeat across directories. A name only one crate
//   type has is taken to mean it, even spelled through a re-export or from
//   another crate. An alias is expanded one level, by the first alias of its
//   name in path order, an impl's associated type (`type Target`) among them.
// Atomics are not cells here: a root handle keeps Value bits in one, and the
// root lists cover it. Raw-pointer writes are the unsafe census's. What these
// source checks miss is the collector verifier's to catch (`ROMACS_GC_VERIFY`).

#[derive(Clone, Copy, PartialEq, Debug)]
enum Behind {
    /// Holds no Value.
    Plain,
    /// Holds a Value a shared borrow can write: the barrier never sees it.
    Held,
    /// The collector's roots, read at every mark.
    Rooted,
    /// Holds a Value only while no collection can run.
    Passing,
    /// The collector's own, during a mark.
    Collector,
    /// What dead objects owned, kept only to be dropped.
    Dead,
    /// A cell around a type parameter: each use of it is a row of its own.
    Generic,
}
use Behind::{Collector, Dead, Generic, Held, Passing, Plain, Rooted};

/// Cells and locks, from the standard library and the crates the VM uses,
/// counted only when followed by `<`.
const CELL_TYPES: &[&str] = &["Cell", "RefCell", "Mutex", "RwLock", "UnsafeCell", "OnceCell", "OnceLock", "LazyCell", "LazyLock", "Injector"];

/// What a declaration behind a cell carries in the comment lines directly
/// above it (its attributes may come between): `// CELL(Class)`, or
/// `// CELL(Class): why`, with one of `Behind`'s names. A row of the census is
/// such a declaration, keyed `FILE:TYPE.FIELD`, or `FILE:NAME` for an enum's
/// body or an alias; no list of them is kept here.
const CELL_MARK: &str = "// CELL(";

fn behind(name: &str) -> Option<Behind> {
    [Plain, Held, Rooted, Passing, Collector, Dead, Generic].into_iter().find(|class| format!("{class:?}") == name)
}

/// The index of the first of LINES at or after FROM that is neither a comment
/// nor part of an attribute, which may run over several lines.
fn covered(lines: &[&str], from: usize) -> usize {
    let mut k = from;
    while k < lines.len() {
        let line = lines[k].trim_start();
        if line.starts_with("#[") {
            // To the line that closes the attribute's brackets.
            let mut depth = 0i32;
            while k < lines.len() {
                depth += lines[k].chars().map(|c| match c { '[' => 1, ']' => -1, _ => 0 }).sum::<i32>();
                k += 1;
                if depth <= 0 { break; }
            }
        } else if line.starts_with("//") {
            k += 1;
        } else {
            break;
        }
    }
    k
}

/// The CELL marks of a file's TEXT: the line each is on, the line it covers
/// (the first below it that is neither a comment nor an attribute), and the
/// class it names, as written.
fn cell_marks(text: &str) -> Vec<(usize, usize, String)> {
    let lines: Vec<&str> = text.lines().collect();
    lines.iter().enumerate().filter_map(|(i, line)| {
        let rest = line.trim_start().strip_prefix(CELL_MARK)?;
        Some((i + 1, covered(&lines, i + 1) + 1, rest.split(')').next().unwrap_or(rest).to_owned()))
    }).collect()
}

/// The census's cell rows, read where SOURCES declare them, and what is wrong
/// with the marks: a declaration behind a cell with none, a mark that names no
/// class, a mark above nothing that is behind a cell. A declaration without a
/// class is given `Plain` here, so that it is reported once.
fn marked_cells(sources: &[(String, String)]) -> (Vec<(String, Behind)>, Vec<String>) {
    let shapes = shapes(sources);
    let cells = cell_declarations(&shapes);
    let (mut rows, mut out) = (std::collections::BTreeMap::new(), vec![]);
    for (file, text) in sources {
        let marks = cell_marks(text);
        let mut used = BTreeSet::new();
        for s in shapes.iter().filter(|s| &s.file == file) {
            for ((field, _, _), line) in s.fields.iter().zip(&s.lines) {
                let key = key(s, field);
                if !cells.contains(&key) { continue; }
                let class = if let Some((at, _, name)) = marks.iter().find(|(_, covered, _)| covered == line) {
                    used.insert(*at);
                    behind(name).or_else(|| { out.push(format!("{file}:{at}: CELL({name}) names no class of `Behind`")); None })
                } else {
                    out.push(format!("{file}:{line}: {key} is behind a cell: say what it holds in a `// CELL(Class)` comment directly above it"));
                    None
                };
                rows.insert(key, class.unwrap_or(Plain));
            }
        }
        out.extend(marks.iter().filter(|(at, _, _)| !used.contains(at))
            .map(|(at, _, _)| format!("{file}:{at}: a CELL mark above nothing that is behind a cell; delete it")));
    }
    (rows.into_iter().collect(), out)
}

#[derive(Clone, Copy, PartialEq)]
enum Kind { Struct, Enum, Alias }

/// A declaration: a struct's fields, an enum's body as one field, or an
/// alias's right side as one field.
struct Shape {
    file: String,
    name: String,
    kind: Kind,
    generic: bool,
    line: usize,
    fields: Vec<(String, bool, Vec<String>)>,
    /// The line each of `fields` is declared on, from 1.
    lines: Vec<usize>,
}

fn is_type_name(word: &str) -> bool {
    word.starts_with(|c: char| c.is_ascii_uppercase()) && word.chars().all(|c| c.is_alphanumeric() || c == '_')
}

fn words(text: &str) -> Vec<String> {
    tokens(text).into_iter().map(|t| match t { Token::Ident(name) => name, Token::Punct(c) => c.to_string() }).collect()
}

/// The line each of `words(text)` starts on.
fn word_lines(text: &str) -> Vec<usize> {
    tokens_at(text).into_iter().map(|(_, line)| line).collect()
}

/// The index of the bracket closing the one at I; a `->` closes nothing.
fn close(t: &[String], i: usize) -> usize {
    let mut depth = 0;
    let mut k = i;
    while k < t.len() {
        if t[k] == "-" && t.get(k + 1).is_some_and(|w| w == ">") {
            k += 2;
            continue;
        }
        match t[k].as_str() {
            "(" | "[" | "{" | "<" => depth += 1,
            ")" | "]" | "}" | ">" => depth -= 1,
            _ => {}
        }
        if depth == 0 { return k; }
        k += 1;
    }
    t.len() - 1
}

/// T split at its top-level commas.
fn split_top(t: &[String]) -> Vec<Vec<String>> {
    let mut parts = vec![];
    let mut part = vec![];
    let mut depth = 0;
    let mut k = 0;
    while k < t.len() {
        if t[k] == "-" && t.get(k + 1).is_some_and(|w| w == ">") {
            part.extend_from_slice(&t[k..k + 2]);
            k += 2;
            continue;
        }
        match t[k].as_str() {
            "(" | "[" | "{" | "<" => depth += 1,
            ")" | "]" | "}" | ">" => depth -= 1,
            _ => {}
        }
        if t[k] == "," && depth == 0 { parts.push(std::mem::take(&mut part)); } else { part.push(t[k].clone()); }
        k += 1;
    }
    if !part.is_empty() { parts.push(part); }
    parts
}

/// A member past its attributes, and whether it is public.
fn member(mut p: &[String]) -> (bool, &[String]) {
    while p.first().is_some_and(|w| w == "#") {
        let open = if p.get(1).is_some_and(|w| w == "!") { 2 } else { 1 };
        p = &p[close(p, open) + 1..];
    }
    if p.first().is_some_and(|w| w == "pub") {
        p = &p[1..];
        if p.first().is_some_and(|w| w == "(") { p = &p[close(p, 0) + 1..]; }
        return (true, p);
    }
    (false, p)
}

/// The declarations in a file's words T, each word on the line AT gives it:
/// structs, unions, enums and aliases.
fn declarations(file: &str, t: &[String], at: &[usize]) -> Vec<Shape> {
    let mut out = vec![];
    let mut i = 0;
    while i + 2 < t.len() {
        let kind = match t[i].as_str() {
            "struct" | "union" => Some(Kind::Struct),
            "enum" => Some(Kind::Enum),
            "type" => Some(Kind::Alias),
            _ => None,
        };
        let Some(kind) = kind.filter(|_| is_type_name(&t[i + 1])) else { i += 1; continue };
        let mut shape = Shape { file: file.to_owned(), name: t[i + 1].clone(), kind, generic: false, line: at[i], fields: vec![], lines: vec![] };
        let mut j = i + 2;
        if t[j] == "<" {
            let end = close(t, j);
            // A lifetime reads as a lower-case word, a type parameter or bound does not.
            shape.generic = t[j + 1..end].iter().any(|w| is_type_name(w));
            j = end + 1;
        }
        if kind == Kind::Alias {
            if t.get(j).is_some_and(|w| w == "=") {
                let end = (j..t.len()).find(|&k| t[k] == ";").unwrap_or(t.len());
                shape.fields.push((String::new(), false, t[j + 1..end].to_vec()));
                shape.lines.push(at[i + 1]);
                out.push(shape);
                i = end;
            } else {
                i += 1;
            }
            continue;
        }
        while j < t.len() && !["{", "(", ";"].contains(&t[j].as_str()) { j += 1; }
        if j < t.len() && t[j] != ";" {
            let end = close(t, j);
            let body = &t[j + 1..end];
            // A part is its words and then a comma: START is where it begins in T,
            // and a member begins where its attributes and visibility end.
            let mut start = j + 1;
            if kind == Kind::Enum {
                shape.fields.push((String::new(), false, body.to_vec()));
                shape.lines.push(at[i + 1]);
            } else if t[j] == "{" {
                for part in split_top(body) {
                    let (public, p) = member(&part);
                    if p.len() >= 2 && p[1] == ":" {
                        shape.fields.push((p[0].clone(), public, p[2..].to_vec()));
                        shape.lines.push(at[start + part.len() - p.len()]);
                    }
                    start += part.len() + 1;
                }
            } else {
                for (n, part) in split_top(body).iter().enumerate() {
                    let (public, p) = member(part);
                    shape.fields.push((n.to_string(), public, p.to_vec()));
                    shape.lines.push(at[(start + part.len() - p.len()).min(end)]);
                    start += part.len() + 1;
                }
            }
            j = end;
        }
        out.push(shape);
        i = j + 1;
    }
    out
}

fn sources() -> Vec<(String, String)> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut stack = vec![src.clone()];
    let mut out = vec![];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push((path.strip_prefix(&src).unwrap().to_string_lossy().into_owned(), std::fs::read_to_string(&path).unwrap()));
            }
        }
    }
    out.sort();
    out
}

fn key(s: &Shape, field: &str) -> String {
    if s.kind == Kind::Struct { format!("{}:{}.{field}", s.file, s.name) } else { format!("{}:{}", s.file, s.name) }
}

/// Every declaration in SHAPES behind a cell, keyed as a census row is. A
/// declaration found that is an alias or generic makes its own name a cell,
/// until nothing more is found.
fn cell_declarations(shapes: &[Shape]) -> BTreeSet<String> {
    let mut named: BTreeSet<&str> = BTreeSet::new();
    loop {
        let has_cell = |ty: &[String]| ty.iter().enumerate().any(|(k, w)| {
            (CELL_TYPES.contains(&w.as_str()) && ty.get(k + 1).is_some_and(|n| n == "<")) || named.contains(w.as_str())
        });
        let mut found = BTreeSet::new();
        let mut naming = named.clone();
        for s in shapes {
            for (field, _, ty) in &s.fields {
                if has_cell(ty) {
                    found.insert(key(s, field));
                    if s.kind == Kind::Alias || s.generic { naming.insert(s.name.as_str()); }
                }
            }
        }
        if naming == named { return found; }
        named = naming;
    }
}

/// A crate type a type names: its name, the module word spelled before it
/// (`frame` in `frame::Frame`), and the file it is spelled in.
struct Named { name: String, path: Option<String>, file: String }

/// The module a file is: `crate` for `lib.rs`.
fn module(file: &str) -> &str {
    if file == "lib.rs" { return "crate"; }
    let file = file.strip_suffix("/mod.rs").unwrap_or(file);
    let stem = file.rsplit('/').next().unwrap_or(file);
    stem.strip_suffix(".rs").unwrap_or(stem)
}

/// The crate types other than `Value` that TY, spelled in FILE, names, an
/// alias standing for what it names.
fn named_types(ty: &[String], file: &str, shapes: &[Shape], crate_types: &BTreeSet<&str>) -> Vec<Named> {
    let direct = |ty: &[String], file: &str| -> Vec<Named> {
        ty.iter().enumerate().filter(|(_, w)| crate_types.contains(w.as_str()) && *w != "Value").map(|(k, w)| {
            let path = (k >= 3 && ty[k - 1] == ":" && ty[k - 2] == ":").then(|| ty[k - 3].clone());
            Named { name: w.clone(), path, file: file.to_owned() }
        }).collect()
    };
    let mut out = direct(ty, file);
    for alias in ty.iter().filter_map(|w| shapes.iter().find(|s| s.kind == Kind::Alias && &s.name == w)) {
        out.extend(direct(&alias.fields[0].2, &alias.file));
    }
    out
}

/// The declaration meant by a crate type in a table or enum payload.
fn resolve<'a>(name: &Named, shapes: &'a [Shape]) -> Option<&'a Shape> {
    let candidates: Vec<_> = shapes.iter().filter(|s| s.kind != Kind::Alias && s.name == name.name).collect();
    if let [only] = candidates.as_slice() {
        return Some(only);
    }
    let mut matching = candidates.into_iter().filter(|s| {
        name.path.as_deref().map_or(s.file == name.file, |path| path == module(&s.file))
    });
    let matched = matching.next()?;
    matching.next().is_none().then_some(matched)
}

fn entry_structs(shapes: &[Shape]) -> (Vec<&Shape>, Vec<String>) {
    let crate_types = shapes.iter().filter(|s| s.kind != Kind::Alias).map(|s| s.name.as_str()).collect();
    let mut pending = Vec::new();
    for (_, _, ty) in shapes.iter().filter(|s| s.file == "lib.rs" && s.name == "Vm").flat_map(|s| &s.fields) {
        if let Some(at) = ty.windows(2).position(|pair| pair == ["Table", "<"]) {
            pending.extend(named_types(&ty[at + 2..], "lib.rs", shapes, &crate_types));
        }
    }
    let mut problems = Vec::new();
    let mut seen = BTreeSet::new();
    let mut structs = Vec::new();
    while let Some(named) = pending.pop() {
        let Some(shape) = resolve(&named, shapes) else {
            problems.push(format!("{}: ambiguous table entry type {}", named.file, named.name));
            continue;
        };
        if !seen.insert((&shape.file, &shape.name)) {
            continue;
        }
        if shape.kind == Kind::Struct {
            structs.push(shape);
        } else {
            for part in split_top(&shape.fields[0].2) {
                let (_, variant) = member(&part);
                if let Some((_, payload)) = variant.split_first() {
                    pending.extend(named_types(payload, &shape.file, shapes, &crate_types));
                }
            }
        }
    }
    (structs, problems)
}

fn public_entry_fields(sources: &[(String, String)], entries: &[&Shape]) -> Vec<String> {
    let mut public: std::collections::BTreeMap<_, _> = entries.iter()
        .filter(|s| s.fields.iter().any(|(_, public, _)| *public))
        .map(|s| ((s.file.as_str(), s.line), s.name.as_str()))
        .collect();
    let mut problems = Vec::new();
    for (file, text) in sources {
        for (line, target, reason) in marks(text, "// GC_PUBLIC:") {
            if public.remove(&(file.as_str(), target)).is_none() {
                problems.push(format!("{file}:{line}: GC_PUBLIC marks no exposed table entry"));
            }
            if reason.is_empty() {
                problems.push(format!("{file}:{line}: GC_PUBLIC needs a reason"));
            }
        }
    }
    problems.extend(public.into_iter().map(|((file, line), name)| {
        format!("{file}:{line}: {name} has a public table entry field without a GC_PUBLIC reason")
    }));
    problems
}

fn shapes(sources: &[(String, String)]) -> Vec<Shape> {
    sources.iter().flat_map(|(file, text)| declarations(file, &words(text), &word_lines(text))).collect()
}

/// Count Held declarations from the merge-base, where the same CELL marks
/// name them. The lane owes no update when a Held declaration goes away.
fn held_at_merge_base() -> usize {
    let git_root = std::env::var_os("ROMACS_VACUITY_GIT_ROOT");
    let directory = git_root.as_deref().map_or(Path::new(env!("CARGO_MANIFEST_DIR")), Path::new);
    let trunk = std::env::var("ROMACS_BASE").unwrap_or_else(|_| "beta".into());
    let git = || {
        let mut command = std::process::Command::new("git");
        command.current_dir(directory);
        for key in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
            command.env_remove(key);
        }
        command
    };
    // A staged tree has no parents. The checkout's HEAD supplies its ancestry.
    let base = git().args(["merge-base", "HEAD", &trunk]).output().unwrap();
    assert!(base.status.success(), "cannot find the GC census base: {}", String::from_utf8_lossy(&base.stderr));
    let version = String::from_utf8(base.stdout).unwrap();
    let mut grep = git();
    grep.args(["grep", "-h", "-E", r"^[[:space:]]*// CELL\(Held\)"]);
    if git_root.is_some() {
        // Name the subtree as an object so a wrong path fails even with no matches.
        grep.arg(format!("{}:crates/romacs-vm/src", version.trim()));
    } else {
        grep.args([version.trim(), "--", "src"]);
    }
    let found = grep.output().unwrap();
    assert!(matches!(found.status.code(), Some(0 | 1)), "cannot read the GC census base: {}", String::from_utf8_lossy(&found.stderr));
    String::from_utf8_lossy(&found.stdout).lines().count()
}

#[test]
fn cells_and_public_entry_fields_only_shrink() {
    let sources = sources();
    let shapes = shapes(&sources);
    let (cells, mut problems) = marked_cells(&sources);
    let held = cells.iter().filter(|(_, class)| *class == Held).count();
    let baseline = held_at_merge_base();
    if held > baseline {
        problems.push(format!("{held} Held declarations, up from {baseline} at the merge-base"));
    }
    let (entries, entry_problems) = entry_structs(&shapes);
    assert!(!entries.is_empty(), "the table scan found no entry structs");
    problems.extend(entry_problems);
    problems.extend(public_entry_fields(&sources, &entries));
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// A class is read from the comment above a declaration, past its attributes
/// (one of them over several lines), and each fault of a mark is said where
/// it is.
#[test]
fn each_rule_of_the_marks_fires() {
    let text = "\
struct A {
    // CELL(Held): shared with the views.
    // More of why.
    #[cfg(
        test
    )]
    #[doc(hidden)]
    pub(crate) held: RefCell<Value>,
    bare: Cell<usize>,
    // CELL(Sometimes)
    odd: Mutex<u8>,
    // CELL(Plain)
    plain: usize,
}
// CELL(Generic)
struct Shared<T>(Rc<UnsafeCell<T>>);
";
    let (cells, found) = marked_cells(&[("a.rs".to_owned(), text.to_owned())]);
    assert_eq!(cells, [("a.rs:A.bare".to_owned(), Plain), ("a.rs:A.held".to_owned(), Held), ("a.rs:A.odd".to_owned(), Plain),
                       ("a.rs:Shared.0".to_owned(), Generic)]);
    assert_eq!(found, [
        "a.rs:9: a.rs:A.bare is behind a cell: say what it holds in a `// CELL(Class)` comment directly above it",
        "a.rs:10: CELL(Sometimes) names no class of `Behind`",
        "a.rs:12: a CELL mark above nothing that is behind a cell; delete it",
    ]);
}

/// Table entry privacy follows aliases and nested enums, and a shared type
/// name needs an unambiguous spelling.
#[test]
fn entry_fields_are_derived_and_exposure_needs_a_reason() {
    let file = |name: &str, text: &str| (name.to_owned(), text.to_owned());
    let sources = [
        file("lib.rs", "struct Vm { first: Table<data::Object>, second: Table<Slot>, ambiguous: Table<Object> }
                        type Slot = Box<entry::Exposed>;"),
        file("data.rs", "enum Object { Item(Box<Nested>) } enum Nested { Leaf(Box<entry::Open>) }"),
        file("other.rs", "struct Object { private: Value }"),
        file("entry.rs", "// GC_PUBLIC: accessors are pending
                          struct Exposed { pub value: Value }
                          struct Open { pub value: Value }
                          // GC_PUBLIC: stale
                          struct Gone { private: Value }"),
    ];
    let shapes = shapes(&sources);
    let (entries, problems) = entry_structs(&shapes);
    assert_eq!(problems, ["lib.rs: ambiguous table entry type Object"]);
    assert_eq!(public_entry_fields(&sources, &entries), [
        "entry.rs:4: GC_PUBLIC marks no exposed table entry",
        "entry.rs:3: Open has a public table entry field without a GC_PUBLIC reason",
    ]);
}
