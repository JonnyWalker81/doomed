//! The GC roots rule over native reentry (design note A10): no heap Value
//! stays in a Rust local across a call that can run Lisp or collect. Every
//! production call site of such a call says how its frame keeps that rule in
//! a `// REENTRY(callee, class): reason` comment above the call's line.
//! The scanner matches each annotation to one call. A function that takes the permission (`brand::Gc`)
//! is the compiler's and is not an entry; every call of an entry that does not take
//! it is a site, in a converted module too, whose suspended bodies can collect.
#[path = "support/rust_tokens.rs"]
#[expect(dead_code, reason = "this scan needs token positions, so it uses tokens_at")]
mod rust_tokens;
use rust_tokens::{tokens_at, Token};
use std::collections::BTreeMap;
use std::path::Path;

/// Calls that can run Lisp (and so collect) or collect directly.
const ENTRIES: &[&str] = &[
    "execute_raw", "execute_rooted", "execute_args", "execute_args_once", "execute", "reader_call", "eval_form_raw",
    "eval_source_raw", "load_file_raw", "autoload_do_load", "invoke_prepared_raw",
    "call_macro_expander", "expand_macro", "call_macro", "run_expander", "expand_rooted", "notify_watchers", "notify_watchers_at",
    "call_lisp_at_write", "safe_call", "set_variable_value", "bind_variable", "unbind_one",
    "unwind", "unbind", "unbind_forwarded", "checked_unbind", "loader_primitive",
    "eval_primitive", "macroexpand_primitive", "macroexpand_value", "force_lazy",
    "lambda_list_closure", "reentrant_load", "reentrant_step", 
    "compile", "compile_node", "compile_request", "compile_lazy_request",
    "cached_source_form", "finish_request", "collect_garbage", "collect_garbage_until_key",
    "collect_compacting", "collect_until_key", "write_from_native",
    "perform_write", "perform_rooted", "perform_deferred", "prepared_function", "prepare_source",
    "call_prepared_source_raw", "eval_datum_raw", "cached_datum", "compile_guarded",
    "compile_walk", "compile_unit", "run_aftermath",
    "call_prepared_source", "call_prepared_source_propagating", "invoke_prepared_with",
    "frame_snapshot", "freeze_host_frame", "resize_root_window", "read_source_raw",
    "catching", "run_command_step", "idle_round", "resume_parked", "leaf_lisp", "eval_prepare",
];

const CLASSES: &[&str] = &["suspended", "rooted", "clean", "held", "boundary", "collector"];

fn punct(toks: &[Token], i: usize, c: char) -> bool {
    toks.get(i) == Some(&Token::Punct(c))
}

fn ident(toks: &[Token], i: usize) -> Option<&str> {
    if let Some(Token::Ident(name)) = toks.get(i) { Some(name) } else { None }
}

/// Whether `#[cfg(test)]` starts at I.
fn cfg_test(toks: &[Token], i: usize) -> bool {
    punct(toks, i, '#') && punct(toks, i + 1, '[') && ident(toks, i + 2) == Some("cfg") && punct(toks, i + 3, '(')
        && ident(toks, i + 4) == Some("test") && punct(toks, i + 5, ')') && punct(toks, i + 6, ']')
}

/// Past the `#[..]` attributes from I, brackets balanced.
fn past_attributes(toks: &[Token], mut i: usize) -> usize {
    while punct(toks, i, '#') && punct(toks, i + 1, '[') {
        let mut brackets = 0usize;
        while i < toks.len() {
            if punct(toks, i, '[') { brackets += 1; }
            if punct(toks, i, ']') { brackets -= 1; if brackets == 0 { break; } }
            i += 1;
        }
        i += 1;
    }
    i
}

/// Strict keywords that start a declaration: an item, or a `let` statement.
const DECLARES: &[&str] = &["fn", "struct", "enum", "trait", "impl", "type", "mod", "use", "static", "const",
                            "extern", "unsafe", "async", "let"];

/// Whether a declaration starts at I, past its visibility: only its `;` or
/// body ends one, while a `,` also ends a field, arm or expression.
/// `union` and `macro_rules` are contextual keywords, and declare only as
/// `union NAME {`, `<` or `where`, and `macro_rules!`.
fn declaration(toks: &[Token], mut i: usize) -> bool {
    if ident(toks, i) == Some("pub") {
        i += 1;
        if punct(toks, i, '(') { while i < toks.len() && !punct(toks, i, ')') { i += 1; } i += 1; }
    }
    match ident(toks, i) {
        Some("macro_rules") => punct(toks, i + 1, '!'),
        Some("union") => union_declares(toks, i),
        word => word.is_some_and(|word| DECLARES.contains(&word)),
    }
}

/// Rust's strict and reserved keywords, which no plain identifier spells.
const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false", "fn",
    "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self", "Self",
    "static", "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while", "abstract", "become",
    "box", "do", "final", "gen", "macro", "override", "priv", "try", "typeof", "unsized", "virtual", "yield",
];

/// Whether the `union` at I declares one: its name, an identifier that is
/// no keyword or a raw `r#NAME`, then `{`, `<` or `where`.
fn union_declares(toks: &[Token], i: usize) -> bool {
    let raw = ident(toks, i + 1) == Some("r") && punct(toks, i + 2, '#');
    let name = if raw { i + 3 } else { i + 1 };
    ident(toks, name).is_some_and(|word| raw || !KEYWORDS.contains(&word))
        && (punct(toks, name + 1, '{') || punct(toks, name + 1, '<') || ident(toks, name + 1) == Some("where"))
}

/// Past the declaration, field, arm or expression from I: through its first
/// body, or past the `;`, or for all but a declaration the `,`, that ends
/// it, with `()`, `[]` and `{}` balanced. An enclosing closer ends it before
/// itself.
fn past_item(toks: &[Token], mut i: usize) -> usize {
    let commas_end = !declaration(toks, i);
    let mut nested = 0usize;
    while i < toks.len() {
        let opens = punct(toks, i, '(') || punct(toks, i, '[') || punct(toks, i, '{');
        let closes = punct(toks, i, ')') || punct(toks, i, ']') || punct(toks, i, '}');
        if closes && nested == 0 { return i; }
        if opens { nested += 1; }
        if closes {
            nested -= 1;
            if nested == 0 && punct(toks, i, '}') { return i + 1; }
        }
        if nested == 0 && (punct(toks, i, ';') || (commas_end && punct(toks, i, ','))) { return i + 1; }
        i += 1;
    }
    i
}

/// Past `::<..>` explicit generic arguments at I, balanced; `->` inside
/// them does not close one.
fn past_turbofish(toks: &[Token], i: usize) -> usize {
    if !(punct(toks, i, ':') && punct(toks, i + 1, ':') && punct(toks, i + 2, '<')) { return i; }
    let mut angles = 0usize;
    for j in i + 2..toks.len() {
        if punct(toks, j, '<') { angles += 1; }
        if punct(toks, j, '>') && !punct(toks, j - 1, '-') {
            angles -= 1;
            if angles == 0 { return j + 1; }
        }
    }
    toks.len()
}

/// Past the parameter list of the `fn` at I, whose `;` (`defsubr!` syntax)
/// does not end a body-less declaration.
fn past_signature(toks: &[Token], i: usize) -> usize {
    let mut j = i + 2;
    while j < toks.len() && !punct(toks, j, '(') && !punct(toks, j, '{') && !punct(toks, j, ';') { j += 1; }
    let mut parens = 0usize;
    while j < toks.len() && (punct(toks, j, '(') || parens > 0) {
        if punct(toks, j, '(') { parens += 1; }
        if punct(toks, j, ')') { parens -= 1; }
        j += 1;
    }
    j
}

/// Calls of ENTRIES in SOURCE as (enclosing function, callee, line): a name
/// followed by `(` that is not being declared, and `.collect(&`, a
/// collection rather than an iterator's. Items under `#[cfg(test)]` are
/// skipped; a nested function's calls are its own.
fn calls(source: &str) -> Vec<(String, String, usize)> {
    use Token::{Ident, Punct};
    let (toks, lines): (Vec<_>, Vec<_>) = tokens_at(source).into_iter().unzip();
    let mut found = vec![];
    let mut functions: Vec<(String, usize)> = vec![];
    let mut pending: Option<String> = None;
    let mut depth = 0usize;
    let mut i = 0;
    while i < toks.len() {
        if cfg_test(&toks, i) {
            i = past_item(&toks, past_attributes(&toks, i));
            continue;
        }
        match &toks[i] {
            Ident(word) if word == "fn" => {
                pending = ident(&toks, i + 1).map(str::to_owned);
                i = past_signature(&toks, i);
                continue;
            }
            Punct('{') => {
                depth += 1;
                if let Some(name) = pending.take() { functions.push((name, depth)); }
            }
            Punct('}') => {
                if functions.last().is_some_and(|&(_, d)| d == depth) { functions.pop(); }
                depth = depth.saturating_sub(1);
            }
            Punct(';') => { pending = None; }
            Ident(name) if punct(&toks, past_turbofish(&toks, i + 1), '(') => {
                let callee = if name == "collect" && punct(&toks, i.wrapping_sub(1), '.') && punct(&toks, i + 2, '&') { Some("collect") }
                    else { ENTRIES.iter().copied().find(|entry| entry == name) };
                if let Some(callee) = callee {
                    let function = functions.last().map_or("<top>", |(name, _)| name.as_str());
                    found.push((function.to_owned(), callee.to_owned(), lines[i]));
                }
            }
            _ => {}
        }
        i += 1;
    }
    found
}

fn production(file: &str) -> bool {
    !file.starts_with("bin/") && !file.ends_with("_tests.rs") && file != "main.rs"
}

fn annotations(source: &str, calls: &[(String, String, usize)]) -> Vec<String> {
    let lines: Vec<_> = source.lines().map(str::trim_start).collect();
    let mut remaining = BTreeMap::new();
    for (function, callee, line) in calls {
        remaining.entry((*line, callee.as_str())).or_insert_with(Vec::new).push(function);
    }
    let mut problems = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let Some(mark) = line.strip_prefix("// REENTRY(") else { continue };
        let fields = mark.split_once("):").and_then(|(tag, reason)| {
            let (callee, class) = tag.split_once(',')?;
            Some((callee.trim(), class.trim(), reason.trim()))
        });
        let Some((callee, class, note)) = fields else {
            problems.push(format!("{}: malformed REENTRY annotation", i + 1));
            continue;
        };
        if !CLASSES.contains(&class) || note.is_empty() {
            problems.push(format!("{}: REENTRY needs a known class and a reason", i + 1));
        }
        let target = i + 2 + lines[i + 1..].iter().take_while(|line| line.starts_with("//")).count();
        if remaining.get_mut(&(target, callee)).and_then(Vec::pop).is_none() {
            problems.push(format!("{}: no unaudited call of {callee} below REENTRY annotation", i + 1));
        }
    }
    for ((line, callee), functions) in remaining {
        for function in functions {
            problems.push(format!("{line}: unclassified {function} → {callee}"));
        }
    }
    problems
}

/// The scanner sees what a line matcher missed, and nothing in comments,
/// strings or test items.
#[test]
fn the_scanner_finds_calls_a_line_matcher_missed() {
    let found = calls(r##"
        fn helper(vm: &mut Vm) { vm.reader_call(f, &[]) }
        fn spaced(vm: &mut Vm) { vm.reader_call (f, &[]); vm.execute_raw
            (id); }
        fn outer(vm: &mut Vm) {
            fn inner(vm: &mut Vm) { vm.eval_form_raw(&form); }
            vm.load_file_raw(path);
        }
        fn quiet(vm: &mut Vm) -> &'static str {
            // vm.reader_call(f, &[])
            /* vm.reader_call(f, /* nested */ &[]) */
            let _c = '{';
            let _s = "vm.reader_call(f) }";
            let _r = r#"vm.execute_raw(id) {"#;
            "done"
        }
        fn generic(e: &mut Engine) { reader_call::<()>(e, r, |_vm| ()); vm.execute_args::<Vec<(u8, fn() -> u8)>>(x); }
        fn reader_call(&mut self) {}
        defsubr! { name = "x", fn subr(cx, a: Value; optional b: Value) { cx.safe_call(a, b)?; } }
        fn collects(vm: &mut Vm) { let _: Vec<_> = it.collect(); vm.collect(&mut []); }
        #[cfg(test)]
        mod tests { fn t(vm: &mut Vm) { vm.reader_call(f, &[]); } }
        #[cfg(test)]
        #[expect(lint, reason = "a comma")]
        mod more { fn t(vm: &mut Vm) { vm.reader_call(f, &[]); } }
        #[cfg(test)]
        fn with_params(vm: &mut Vm, f: u8) -> Result<u8, String> { vm.reader_call(f, &[]) }
        #[cfg(test)]
        #[doc = stringify!(cr#" " [ " "#, c"[", br"[", b"[", r"[")]
        fn doc_strings(vm: &mut Vm) { vm.reader_call(f, &[]); }
        fn production_after(vm: &mut Vm) { vm.reader_call(f, &[]); }
        fn arms(vm: &mut Vm, n: u8) -> u8 {
            match n {
                #[cfg(test)]
                n if n < 4 => 0,
                #[cfg(test)]
                union if union == 4 => 0,
                #[cfg(test)]
                macro_rules => 1,
                #[cfg(test)]
                union if <u8>::MAX == union => 0,
                _ => vm.reader_call(f, &[]),
            }
        }
        fn after(vm: &mut Vm) { vm.finish_request(o); }
        fn in_a_leaf(m: &mut Mx) { m.leaf((), |vm, ()| vm.eval_form_raw(&form)); }
        fn in_a_lend(e: &mut Engine) { e.code_suspended(|vm| vm.reader_call(f, &[])); }
    "##);
    let expect = [("helper", "reader_call"), ("spaced", "reader_call"), ("spaced", "execute_raw"),
        ("inner", "eval_form_raw"), ("outer", "load_file_raw"), ("generic", "reader_call"), ("generic", "execute_args"), ("subr", "safe_call"), ("collects", "collect"), ("production_after", "reader_call"), ("arms", "reader_call"), ("after", "finish_request"),
        ("in_a_leaf", "eval_form_raw"), ("in_a_lend", "reader_call")];
    let found: Vec<_> = found.iter().map(|(f, c, _)| (f.as_str(), c.as_str())).collect();
    assert_eq!(found, expect);
}

#[test]
fn annotations_match_one_call_and_need_reasons() {
    let source = "fn task() {\n    // REENTRY(safe_call, clean): no locals\n    safe_call(); safe_call();\n\
                  // REENTRY(execute, clean):\n    execute();\n\
                  // REENTRY(unwind, rooted): stale\n    resume();\n}";
    assert_eq!(annotations(source, &calls(source)), [
        "4: REENTRY needs a known class and a reason",
        "6: no unaudited call of unwind below REENTRY annotation",
        "3: unclassified task → safe_call",
    ]);
}

#[test]
fn every_reentry_call_site_is_classified() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&src, &src, &mut files);
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut count = 0;
    let mut problems = Vec::new();
    for (file, source) in files.into_iter().filter(|(file, _)| production(file)) {
        let calls = calls(&source);
        count += calls.len();
        problems.extend(annotations(&source, &calls).into_iter().map(|problem| format!("{file}:{problem}")));
    }
    assert!(count > 100, "the scan found {count} sites");
    assert!(problems.is_empty(), "classify each site with a REENTRY annotation:\n{}", problems.join("\n"));
}

/// The `#[cfg(test)]` modules declared in SOURCE whose own file isn't named
/// `*_tests.rs`, by that file: the scan skips test code by that name or by a
/// `#[cfg(test)]` inside the file, so such a module's calls would be read as
/// production sites. Attributes are taken on the lines before the `mod`.
fn misnamed_test_modules(source: &str) -> Vec<String> {
    let mut out = vec![];
    let mut attributes: Vec<String> = vec![];
    for line in source.lines().map(str::trim) {
        let mut rest = line;
        while let Some(attribute) = rest.strip_prefix("#[") {
            let end = attribute.find(']').unwrap_or(attribute.len());
            attributes.push(attribute[..end].replace(' ', ""));
            rest = attribute.get(end + 1..).unwrap_or("").trim_start();
        }
        if rest.is_empty() {
            continue;
        }
        let item = ["pub(crate) ", "pub(super) ", "pub "].iter().find_map(|p| rest.strip_prefix(p)).unwrap_or(rest);
        if let Some(name) = item.strip_prefix("mod ").and_then(|m| m.strip_suffix(';')) {
            if attributes.iter().any(|a| a == "cfg(test)") {
                let file = attributes.iter().find_map(|a| a.strip_prefix("path=")).map_or(format!("{name}.rs"), |p| p.trim_matches('"').to_owned());
                if !file.rsplit('/').next().unwrap_or(&file).ends_with("_tests.rs") {
                    out.push(file);
                }
            }
        }
        attributes.clear();
    }
    out
}

/// Every source file under DIR, relative to ROOT, with its text.
fn sources(dir: &Path, root: &Path, out: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, root, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push((path.strip_prefix(root).unwrap().to_string_lossy().into_owned(), std::fs::read_to_string(&path).unwrap()));
        }
    }
}

/// A test module in a file of its own is named `*_tests.rs`, so the scan
/// above skips it as the test code it is.
#[test]
fn a_test_module_in_its_own_file_is_named_for_its_tests() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = vec![];
    sources(&src, &src, &mut files);
    let problems: Vec<String> = files.iter()
        .flat_map(|(file, text)| misnamed_test_modules(text).into_iter().map(move |m| format!("{file}: #[cfg(test)] mod in {m}, not *_tests.rs")))
        .collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    let control = "#[cfg(test)]\nmod tests;\n#[cfg(test)]\nmod good_tests;\n#[cfg(test)]\n#[path = \"x_tests.rs\"]\nmod x;\n\
                   #[path = \"y.rs\"]\n#[cfg(test)]\npub(crate) mod y;\n#[cfg(test)] mod z;\n#[cfg(test)]\nmod inline {}\nmod plain;\n";
    assert_eq!(misnamed_test_modules(control), ["tests.rs", "y.rs", "z.rs"]);
}
