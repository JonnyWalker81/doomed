//! GNU doc.c: docstrings of primitives live in etc/DOC, named by byte
//! offsets (Snarf-documentation); Lisp formats them through
//! substitute-command-keys. A primitive Romacs adds has no DOC record: its
//! docstring is the comment above its defsubr!, which build.rs collects.
use super::*;
use crate::prim::leaf::Kind;

include!(concat!(env!("OUT_DIR"), "/primitive_docs.rs"));

/// The docstring of the Romacs primitive NAME, read in place from the table
/// build.rs writes; None for a primitive DOC documents.
fn romacs_doc(name: &str) -> Option<&'static str> {
    PRIMITIVE_DOCS.binary_search_by_key(&name, |&(n, _)| n).ok().map(|i| PRIMITIVE_DOCS[i].1)
}

fn doc_file(cx: &mut Leaf<'_>) -> std::result::Result<Option<std::path::PathBuf>, Fault> {
    let (dir, file) = (cx.intern("doc-directory"), cx.intern("internal-doc-file-name"));
    let dir = cx.variable_value(dir)?.unwrap_or(Value::NIL);
    let file = cx.variable_value(file)?.unwrap_or(Value::NIL);
    if !matches!(cx.kind(dir), Kind::String | Kind::Bytes) || !matches!(cx.kind(file), Kind::String | Kind::Bytes) {
        return Ok(None);
    }
    let file = cx.string_text(file)?;
    let path = std::path::Path::new(&file);
    Ok(Some(if path.is_absolute() { path.to_path_buf() } else { std::path::Path::new(&cx.string_text(dir)?).join(path) }))
}

/// A DOC file as read: its bytes, and Snarf-documentation's position for each
/// primitive, the byte after its "\037FNAME\n" record header. The positions
/// are found in one walk when the file is read: found by a scan at each
/// lookup, a docstring cost a read of the whole file.
#[derive(romacs_snapshot::Snapshot)]
pub(crate) struct DocFile {
    pub(crate) bytes: Vec<u8>,
    subrs: std::collections::HashMap<Vec<u8>, usize>,
}
// The VM keeps the file it read, and a world image holds every field of the
// VM: both fields are plain data (the image leaves the file out all the same).

impl DocFile {
    pub(crate) fn new(bytes: Vec<u8>) -> Self {
        let subrs = subr_records(&bytes);
        Self { bytes, subrs }
    }
    /// The position of primitive NAME's text, or None when DOC has no record for it.
    fn subr_position(&self, name: &str) -> Option<usize> {
        self.subrs.get(name.as_bytes()).copied()
    }
}

/// Each "\037FNAME\n" record's name with the position of its text; the first
/// record of a name is the one a scan from the start finds.
fn subr_records(bytes: &[u8]) -> std::collections::HashMap<Vec<u8>, usize> {
    let mut records = std::collections::HashMap::new();
    let mut at = 0;
    while let Some(found) = bytes[at..].windows(2).position(|w| w == b"\x1fF") {
        let name = at + found + 2;
        let Some(newline) = bytes[name..].iter().position(|&b| b == b'\n') else { break };
        let text = name + newline + 1;
        records.entry(bytes[name..name + newline].to_vec()).or_insert(text);
        at = text;
    }
    records
}

/// get_doc_string for a fixnum position: the text up to the next ^_, with
/// ^A^A, ^A0 and ^A_ unquoted; the data decide multibyteness.
fn doc_string(cx: &mut Leaf<'_>, position: i64) -> Out {
    let Some(path) = doc_file(cx)? else { return Ok(Value::NIL); };
    let Some(file) = cx.doc_file_read(&path) else {
        let name = path.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
        return Ok(cx.string(&format!("Cannot open doc string file \"{name}\"\n")));
    };
    let bytes = &file.bytes;
    // Reading at or past the end yields the empty text, as lseek+read does.
    let start = (position.unsigned_abs() as usize).min(bytes.len());
    let end = bytes[start..].iter().position(|&b| b == 0x1f).map_or(bytes.len(), |n| start + n);
    let mut text = Vec::with_capacity(end - start);
    let mut from = bytes[start..end].iter().copied();
    while let Some(b) = from.next() {
        if b != 1 { text.push(b); continue; }
        match from.next() {
            Some(1) => text.push(1),
            Some(b'0') => text.push(0),
            Some(b'_') => text.push(0x1f),
            other => return Err(Fault::Error(format!(
                "Invalid data in documentation file -- \u{1} followed by code {:03o}", other.unwrap_or(0)))),
        }
    }
    let multibyte = crate::environment::multibyte(&text);
    Ok(cx.make_string(text, multibyte))
}

/// Snarf-documentation's variable records (doc.c:606): each "\037VNAME\n"
/// record's name and the position of its text, unless the text is a SKIP
/// placeholder.
fn variable_records(bytes: &[u8]) -> Vec<(&[u8], usize)> {
    let mut records = vec![];
    let mut at = 0;
    while let Some(found) = bytes[at..].windows(2).position(|w| w == b"\x1fV") {
        let name = at + found + 2;
        let Some(newline) = bytes[name..].iter().position(|&b| b == b'\n') else { break };
        let text = name + newline + 1;
        if !bytes[text..].starts_with(b"SKIP") { records.push((&bytes[name..name + newline], text)); }
        at = text;
    }
    records
}

// Internal: the scan half of Snarf-documentation (doc.c:500), which
// lisp/session/romacs-loadup-bootstrap.el finishes in Lisp. FILENAME is in
// `doc-directory'; the value lists each variable record as (NAME . POSITION).
defsubr! { name = "romacs--doc-variable-records", gnu = "doc.c:500", effect = Reads,
fn doc_variable_records(cx, filename: Value) {
    let directory = cx.intern("doc-directory");
    let directory = cx.variable_value(directory)?.unwrap_or(Value::NIL);
    if !matches!(cx.kind(directory), Kind::String | Kind::Bytes) { return Err(Fault::Wrong("stringp", directory)); }
    if !matches!(cx.kind(filename), Kind::String | Kind::Bytes) { return Err(Fault::Wrong("stringp", filename)); }
    let path = std::path::Path::new(&cx.string_text(directory)?).join(cx.string_text(filename)?);
    let Some(file) = cx.doc_file_read(&path) else {
        return Err(Fault::Error(format!("Opening doc string file: No such file or directory, {}", path.display())));
    };
    let mut list = Value::NIL;
    for (name, position) in variable_records(&file.bytes).into_iter().rev() {
        let name = cx.make_string(name.to_vec(), crate::environment::multibyte(name));
        let position = Value::integer(position as i64).map_err(Fault::Error)?;
        let record = cx.cons(name, position);
        list = cx.cons(record, list);
    }
    Ok(list)
}}

defsubr! { name = "internal-subr-documentation", gnu = "doc.c:383", effect = Reads,
fn internal_subr_documentation(cx, function: Value) {
    // doc.c: a module function's docstring, which make_function gave it.
    if cx.is_module_function(function) { return Ok(cx.module_function_documentation(function)); }
    if cx.kind(function) != Kind::Subr { return Ok(Value::TRUE); }
    // XSUBR (function)->doc: 0 when DOC has no record for the primitive; a
    // Romacs primitive's is its text, as a native subr's is a string in GNU.
    let name = crate::prim::name(function).unwrap_or("");
    let position = doc_file(cx)?.and_then(|path| cx.doc_file_read(&path))
        .and_then(|file| file.subr_position(name)).unwrap_or(0);
    if position == 0 && let Some(doc) = romacs_doc(name) { return Ok(cx.string(doc)); }
    Ok(Value::integer(position as i64).map_err(Fault::Error)?)
}}

/// The DOC lookup and substitute-command-keys tail shared by both entries.
fn finish(cx: &mut Leaf<'_>, doc: Value, raw: Value, strings_only: bool) -> Next {
    let doc = if doc.integer_value() == Some(0) { Value::NIL } else { doc };
    let doc = if let Some(position) = doc.integer_value() {
        doc_string(cx, position)?
    } else if cx.pair(doc).is_some_and(|(_, pos)| pos.integer_value().is_some()) {
        return Err(super::fileio::refuse("documentation from a (FILE . POSITION) docstring"));
    } else { doc };
    let string = matches!(cx.kind(doc), Kind::String | Kind::Bytes);
    if raw != Value::NIL || (strings_only && !string) { return Ok(Step::Done(doc)); }
    Ok(Step::Call { f: cx.intern("substitute-command-keys"), args: vec![doc], then: done, saved: vec![] })
}
fn done(_: &mut Leaf<'_>, value: Value, _: &[Value]) -> Next { Ok(Step::Done(value)) }

defsubr! { name = "documentation-property", gnu = "doc.c:402", effect = Global,
fn documentation_property(cx, symbol: Value, prop: Value; optional raw: Value) -> Step {
    let mut doc = cx.face_property(symbol, prop)?;
    if doc == Value::NIL && prop == cx.intern("variable-documentation") {
        // Findirect_variable: the end of SYMBOL's alias chain.
        let mut indirect = symbol;
        let mut seen = Vec::new();
        while let Some(next) = cx.variable_alias(indirect)? {
            if seen.contains(&next) { break; }
            seen.push(next);
            indirect = next;
        }
        if indirect != symbol { doc = cx.face_property(indirect, prop)?; }
    }
    let lookup = doc.integer_value().is_some() || cx.pair(doc).is_some_and(|(_, pos)| pos.integer_value().is_some());
    if !lookup && doc != Value::NIL && !matches!(cx.kind(doc), Kind::String | Kind::Bytes) {
        // A non-string property is a form to evaluate.
        return Ok(Step::Call { f: cx.intern("eval"), args: vec![doc, Value::NIL], then: evaluated, saved: vec![raw] });
    }
    finish(cx, doc, raw, true)
}}
// An evaluated property is the documentation itself, never a DOC position.
fn evaluated(cx: &mut Leaf<'_>, value: Value, saved: &[Value]) -> Next {
    if saved[0] != Value::NIL || !matches!(cx.kind(value), Kind::String | Kind::Bytes) { return Ok(Step::Done(value)); }
    Ok(Step::Call { f: cx.intern("substitute-command-keys"), args: vec![value], then: done, saved: vec![] })
}

defsubr! { name = "documentation", gnu = "doc.c:333", effect = Global,
fn documentation(cx, function: Value; optional raw: Value) -> Step {
    let property = cx.intern("function-documentation");
    if cx.kind(function) == Kind::Symbol && cx.face_property(function, property)? != Value::NIL {
        return Ok(Step::Call { f: cx.intern("documentation-property"), args: vec![function, property, raw], then: done, saved: vec![] });
    }
    let mut fun = function;
    let mut seen = Vec::new();
    while fun != Value::NIL && cx.kind(fun) == Kind::Symbol {
        if seen.contains(&fun) { return Err(Fault::CyclicFunctionIndirection(function)); }
        seen.push(fun);
        fun = cx.symbol_definition(fun)?;
    }
    if fun == Value::NIL { return Err(Fault::Signal(cx.intern("void-function"), cx.cons(function, Value::NIL))); }
    if let Some((head, body)) = cx.pair(fun) { if head == cx.intern("macro") { fun = body; } }
    Ok(Step::Call { f: property, args: vec![fun], then: documented, saved: vec![raw] })
}}
fn documented(cx: &mut Leaf<'_>, doc: Value, saved: &[Value]) -> Next { finish(cx, doc, saved[0], false) }

#[cfg(test)]
mod doc_file_tests {
    use super::DocFile;

    /// A primitive's position is the one a scan of the file from its start
    /// finds: after its first record's header, whatever stands around it.
    #[test]
    fn a_primitives_position_is_after_its_first_record() {
        let text = b"\x1fFcar\nReturn the car.\x1fVfill-column\nA column.\x1fFcdr\nReturn the cdr.\x1fFcar\nAgain.\x1fFlast";
        let file = DocFile::new(text.to_vec());
        let scan = |name: &str| {
            let header = format!("\x1fF{name}\n");
            text.windows(header.len()).position(|w| w == header.as_bytes()).map(|at| at + header.len())
        };
        for name in ["car", "cdr", "fill-column", "ca", "last", "", "nowhere"] {
            assert_eq!(file.subr_position(name), scan(name), "{name}");
        }
        assert_eq!(file.subr_position("car"), Some(6));
        assert_eq!(file.subr_position("cdr").map(|at| &text[at..at + 6]), Some(&b"Return"[..]));
        assert_eq!(file.subr_position("fill-column"), None);
    }
}
