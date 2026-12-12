//! The command-loop entry points of GNU src/callint.c (`call-interactively`,
//! `funcall-interactively`, `prefix-numeric-value`) and data.c's
//! `interactive-form`, which `call-interactively` calls through its symbol.
//!
//! All of them may run Lisp, so they are T2 call-request state machines
//! (PRIMITIVE-DOCTRINE section 3): every Value needed after a callback is a
//! saved register of the continuation activation, never a Rust local.
use super::*;
use crate::known::Known;
use crate::prim::leaf::Kind;

fn symbolp(cx: &Leaf<'_>, v: Value) -> bool {
    v == Value::NIL || v == Value::TRUE || cx.kind(v) == Kind::Symbol
}
fn fixnum(n: i64) -> Value {
    Value::integer(n).expect("fixnum")
}
fn index(v: Value) -> usize {
    v.integer_value().expect("index register") as usize
}

/// GNU `indirect_function` (data.c): follow symbol function cells; a void
/// cell ends the chain as nil. `fset`/`defalias` refuse cycles; the bound
/// only keeps a cycle VM2 could not build from becoming a hang.
fn indirect(cx: &Leaf<'_>, f: Value) -> std::result::Result<Value, Fault> {
    let mut f = cx.sympos_bare(f);
    for _ in 0..=cx.symbol_limit() {
        if f == Value::NIL || !symbolp(cx, f) { return Ok(f); }
        f = cx.sympos_bare(cx.symbol_function(f)?);
    }
    Err(Fault::CyclicFunctionIndirection(f))
}

/// GNU `Fget` on a symbol's own plist (fns.c `plist_get`, eq keys).
fn get(cx: &Leaf<'_>, symbol: Value, property: Value) -> std::result::Result<Value, Fault> {
    let mut tail = cx.symbol_plist(symbol)?;
    for _ in 0..=cx.list_limit() {
        let Some((key, rest)) = cx.pair(tail) else { return Ok(Value::NIL) };
        let Some((value, rest)) = cx.pair(rest) else { return Ok(Value::NIL) };
        if key == property {
            return Ok(value);
        }
        tail = rest;
    }
    Ok(Value::NIL)
}

/// GNU `Fcar`/`Fcdr`: nil gives nil, a non-list signals `listp`.
fn car(cx: &Leaf<'_>, v: Value) -> std::result::Result<Value, Fault> {
    if v == Value::NIL { return Ok(v) }
    cx.pair(v).map(|p| p.0).ok_or_else(|| Fault::Wrong("listp", v))
}
fn cdr(cx: &Leaf<'_>, v: Value) -> std::result::Result<Value, Fault> {
    if v == Value::NIL { return Ok(v) }
    cx.pair(v).map(|p| p.1).ok_or_else(|| Fault::Wrong("listp", v))
}

/// The elements of a proper list, as `Fapply` spreads them (eval.c
/// `list_length`): a non-list value signals `(wrong-type-argument listp
/// VALUE)`, a dotted list names its final tail (recorded: `'(1 . 2)` signals
/// `(wrong-type-argument listp 2)`), a cycle signals `(circular-list LIST)`.
fn proper_list(cx: &Leaf<'_>, list: Value) -> std::result::Result<Vec<Value>, Fault> {
    let mut out = Vec::new();
    let mut tail = list;
    while let Some((head, rest)) = cx.pair(tail) {
        out.push(head);
        if out.len() > cx.list_limit() {
            return Err(Fault::Circular(list));
        }
        tail = rest;
    }
    if tail != Value::NIL {
        return Err(Fault::Wrong("listp", tail));
    }
    Ok(out)
}

fn list(cx: &mut Leaf<'_>, items: &[Value]) -> Value {
    items.iter().rev().fold(Value::NIL, |tail, &v| cx.cons(v, tail))
}

// ---------------------------------------------------------------------------
// prefix-numeric-value

defsubr! { name = "prefix-numeric-value", gnu = "callint.c:803", effect = Pure,
fn prefix_numeric_value(cx, raw: Value) {
    Ok(prefix_numeric(cx, raw))
}}

/// GNU `Fprefix_numeric_value` (callint.c:810-823).
pub(super) fn prefix_numeric(cx: &mut Leaf<'_>, raw: Value) -> Value {
    if raw == Value::NIL {
        return fixnum(1);
    }
    if raw == cx.intern("-") {
        return fixnum(-1);
    }
    if let Some((head, _)) = cx.pair(raw) {
        if head.integer_value().is_some() {
            return head;
        }
    } else if raw.integer_value().is_some() {
        return raw;
    }
    fixnum(1)
}

// ---------------------------------------------------------------------------
// funcall-interactively

// GNU's body is `Ffuncall' inside a specpdl frame; `called-interactively-p'
// (subr.el) finds the frame by walking the backtrace. VM2 has no backtrace
// frames, so the mark itself is not observable (ledger/divergences VM2-CALLINT1).
defsubr! { name = "funcall-interactively", gnu = "callint.c:239", effect = Global,
fn funcall_interactively(cx, function: Value; rest args) -> Step {
    Ok(Step::Call { f: function, args: args.to_vec(), then: super::returned, saved: vec![] })
}}

// ---------------------------------------------------------------------------
// interactive-form

defsubr! { name = "interactive-form", gnu = "data.c:1134", effect = Global,
fn interactive_form(cx, cmd: Value) -> Step {
    form_of(cx, cmd)
}}

/// GNU `Finteractive_form` (data.c:1139-1210).
fn form_of(cx: &mut Leaf<'_>, cmd: Value) -> Next {
    if indirect(cx, cmd)? == Value::NIL {
        return Ok(Step::Done(Value::NIL));
    }
    // An `interactive-form' property anywhere on the alias chain wins.
    let property = cx.intern("interactive-form");
    let mut fun = cmd;
    for _ in 0..=cx.symbol_limit() {
        if !symbolp(cx, fun) {
            break;
        }
        let spec = get(cx, fun, property)?;
        if spec != Value::NIL {
            return Ok(Step::Done(spec));
        }
        fun = cx.sympos_bare(cx.symbol_function(fun)?);
    }
    let interactive = cx.intern("interactive");
    match cx.kind(fun) {
        Kind::Subr => match subr_intspec(fun) {
            None => Ok(Step::Done(Value::NIL)),
            Some(None) => Ok(Step::Done(list(cx, &[interactive, Value::NIL]))),
            Some(Some(spec)) => {
                let spec = if spec.starts_with('(') {
                    let text = cx.string(spec);
                    let read = cx.read_from_string(text, Value::NIL, Value::NIL)?;
                    cx.pair(read).expect("read-from-string returns a cons").0
                } else {
                    cx.string(spec)
                };
                Ok(Step::Done(list(cx, &[interactive, spec])))
            }
        },
        // GNU's CLOSURE_INTERACTIVE slot is VM2's registration table; without it an OClosure asks
        // the generic `oclosure-interactive-form' (data.c:1186), other closures give nil.
        Kind::Closure => match cx.interactive_spec(fun) {
            // emacs-module.c module_make_interactive: (interactive nil) is (interactive).
            Some((Value::NIL, _)) if cx.is_module_function(fun) => Ok(Step::Done(list(cx, &[interactive]))),
            Some((spec, _)) => Ok(Step::Done(list(cx, &[interactive, spec]))),
            None if oclosure_p(cx, fun) =>
                Ok(Step::Call { f: cx.intern("oclosure-interactive-form"), args: vec![fun], then: super::returned, saved: vec![] }),
            None => Ok(Step::Done(Value::NIL)) },
        Kind::Cons => {
            let head = cx.pair(fun).expect("cons").0;
            if head == cx.intern("autoload") {
                // Finteractive_form (Fautoload_do_load (fun, cmd, Qnil)).
                let f = cx.intern("autoload-do-load");
                return Ok(Step::Call { f, args: vec![fun, cmd, Value::NIL], then: loaded, saved: vec![] });
            }
            if head == cx.intern("lambda") {
                let body = cdr(cx, cdr(cx, fun)?)?;
                let spec = assq(cx, interactive, body)?;
                if cdr(cx, cdr(cx, spec)?)? == Value::NIL {
                    return Ok(Step::Done(spec));
                }
                let spec = car(cx, cdr(cx, spec)?)?;
                return Ok(Step::Done(list(cx, &[interactive, spec])));
            }
            Ok(Step::Done(Value::NIL))
        }
        _ => Ok(Step::Done(Value::NIL)),
    }
}

fn loaded(cx: &mut Leaf<'_>, definition: Value, _: &[Value]) -> Next {
    form_of(cx, definition)
}

/// GNU `Fassq`: non-cons elements are skipped; a dotted tail signals `listp'
/// with the whole list (CHECK_LIST_END), a cycle `circular-list'.
fn assq(cx: &Leaf<'_>, key: Value, alist: Value) -> std::result::Result<Value, Fault> {
    let mut tail = alist;
    for _ in 0..=cx.list_limit() {
        let Some((element, rest)) = cx.pair(tail) else {
            return if tail == Value::NIL { Ok(Value::NIL) } else { Err(Fault::Wrong("listp", alist)) };
        };
        if cx.pair(element).is_some_and(|(k, _)| k == key) {
            return Ok(element);
        }
        tail = rest;
    }
    Err(Fault::Circular(alist))
}

/// The interactive specs of the VM2 subrs that GNU defines as commands. The
/// strings are GNU's own DEFUN intspec arguments (each recorded live through
/// `interactive-form`, evidence `interactive-form.json`, and every GNU C
/// command VM2 defines checked by `tests/journey_primitives.rs`); `delete-backward-char`
/// and `emacs-lisp-mode` are Lisp in GNU (simple.el, elisp-mode.el) and VM2
/// stand-ins here, with GNU's Lisp spec. GNU subrs not listed are not commands.
fn subr_intspec(subr: Value) -> Option<Option<&'static str>> {
    Some(Some(match crate::prim::name(subr)? {
        "forward-char" | "backward-char" | "beginning-of-line" | "end-of-line" | "forward-line" => "^p",
        "delete-char" | "delete-backward-char" => "p\nP",
        "self-insert-command" => "(list (prefix-numeric-value current-prefix-arg) last-command-event)", "transpose-regions" => "(if (< (length mark-ring) 2) (error \"Other region must be marked before transposing two regions\") (let* ((num (if current-prefix-arg (prefix-numeric-value current-prefix-arg) 0)) (ring-length (length mark-ring)) (eltnum (mod num ring-length)) (eltnum2 (mod (1+ num) ring-length))) (list (point) (mark) (elt mark-ring eltnum) (elt mark-ring eltnum2))))",
        "goto-char" => "(goto-char--read-natnum-interactive \"Go to char: \")", "replace-region-contents" => "(list (if (use-region-p) (region-beginning) (point-min)) (if (use-region-p) (region-end) (point-max)) (get-buffer (read-buffer-to-switch \"Source buffer: \")))",
        "delete-region" | "narrow-to-region" | "base64-encode-region" | "base64url-encode-region" | "base64-decode-region" => "r",
        "upcase-region" | "downcase-region" | "capitalize-region" | "upcase-initials-region" => "(list (region-beginning) (region-end) (region-noncontiguous-p))",
        "widen" | "garbage-collect" | "redraw-display" | "unix-sync" | "do-auto-save" | "recursive-edit" | "top-level" | "exit-recursive-edit" | "abort-recursive-edit" => "",
        "decode-coding-region" | "encode-coding-region" => "r\nzCoding system: ", "erase-buffer" => "*", "scroll-up" | "scroll-down" => "^P", "scroll-left" | "scroll-right" => "^P\np", "recenter" => "P\np", "move-to-window-line" | "kill-emacs" | "start-kbd-macro" => "P", "end-kbd-macro" | "call-last-kbd-macro" => "p", "kill-buffer" => "bKill buffer: ",
        "search-forward" => "MSearch: ", "lossage-size" => "(list (read-number \"Set maximum keystrokes to: \" (lossage-size)))",
        "re-search-forward" => "sRE search: ",
        "re-search-backward" => "sRE search backward: ",
        "modify-syntax-entry" => "cSet syntax for character: \nsSet syntax for %s to: ",
        "make-variable-buffer-local" => "vMake Variable Buffer Local: ",
        "make-local-variable" => "vMake Local Variable: ",
        "kill-local-variable" => "vKill Local Variable: ",
        "forward-word" => "^p",
        // Lisp in GNU (window.el), with a native twin here.
        "other-window" => "p\ni\np", "keyboard-quit" => "",
        "upcase-word" | "downcase-word" | "capitalize-word" => "p",
        "search-backward" => "MSearch backward: ",
        "posix-search-forward" => "sPosix search: ",
        "posix-search-backward" => "sPosix search backward: ",
        "indent-to" => "NIndent to column: ", "move-to-column" => "NMove to column: ",
        "insert-char" => "(list (read-char-by-name \"Insert character (Unicode name or hex): \") (prefix-numeric-value current-prefix-arg) t))",
        "kill-buffer" => "bKill buffer: ", "make-indirect-buffer" => "bMake indirect buffer (to buffer): \nBName of indirect buffer: ",
        "rename-buffer" => "(list (read-string \"Rename buffer (to new name): \" nil 'buffer-name-history (buffer-name (current-buffer))) current-prefix-arg)",
        "buffer-enable-undo" | "delete-other-windows-internal" | "iconify-frame" | "lower-frame" | "raise-frame"
            | "make-frame-invisible" | "make-frame-visible" | "delete-frame" => "",
        "select-frame" => "e", "set-frame-width" => "(set-frame-property--interactive \"Frame width: \" (frame-width))", "set-frame-height" => "(set-frame-property--interactive \"Frame height: \" (frame-height))",
        "copy-file" => "fCopy file: \nGCopy %s to file: \np\nP",
        "rename-file" => "fRename file: \nGRename %s to file: \np",
        "add-name-to-file" => "fAdd name to file: \nGName to add to %s: \np",
        "make-symbolic-link" => "FMake symbolic link to file: \nGMake symbolic link to file %s: \np",
        "set-file-modes" => "(let ((file (read-file-name \"File: \"))) (list file (read-file-modes nil file)))",
        "write-region" => "r\nFWrite region to file: \ni\ni\ni\np",
        // Lisp in GNU (elisp-mode.el, subr.el): (interactive) with no spec.
        "emacs-lisp-mode" | "ignore" => return Some(None),
        _ => return None,
    }))
}

// ---------------------------------------------------------------------------
// call-interactively

// Saved registers of the call-interactively walk.
const FUNCTION: usize = 0;
const RECORD: usize = 1;
const KEYS: usize = 2; // the KEYS vector, or nil for this-command-keys
const PREFIX: usize = 3; // current-prefix-arg at entry
const SAVED_VARS: usize = 4; // this-command, this-original-command, real-this-command, last-command
const SPEC: usize = 8;
const POS: usize = 9; // byte offset into SPEC
const NEXT_EVENT: usize = 10;
const ARGS: usize = 11; // reversed argument list
const HISTORY: usize = 12; // reversed command-history items
const FLAGS: usize = 13; // RECORD_THEN_FAIL | ARG_FROM_TTY
const POSITION_ARGS: usize = 14;
const STREAM: usize = 15; // the input stream the command variables were saved from
const WIDTH: usize = 16;
const RECORD_THEN_FAIL: i64 = 1;
const ARG_FROM_TTY: i64 = 2;

defsubr! { name = "call-interactively", gnu = "callint.c:256", effect = Global,
fn call_interactively(cx, function: Value; optional record_flag: Value, keys: Value) -> Step {
    // callint.c:282-299, in GNU's order: save the command variables, check
    // KEYS (CHECK_VECTOR), take the prefix, then ask `interactive-form'
    // through its symbol (so advice on it applies).
    // The command variables and the prefix are the current input stream's
    // cells; they are restored into that stream (`run_command`).
    let mut saved = vec![Value::NIL; WIDTH];
    let (context, stream) = cx.command_context();
    saved[SAVED_VARS..SAVED_VARS + 4].copy_from_slice(&context[..4]);
    saved[STREAM] = stream;
    if keys != Value::NIL && cx.kind(keys) != Kind::Vector {
        return Err(Fault::Wrong("vectorp", keys));
    }
    saved[FUNCTION] = function;
    saved[RECORD] = record_flag;
    saved[KEYS] = keys;
    saved[PREFIX] = context[4];
    saved[POS] = fixnum(0);
    saved[NEXT_EVENT] = fixnum(0);
    saved[FLAGS] = fixnum(0);
    let f = cx.known_symbol(Known::InteractiveForm);
    if crate::prim::name(cx.symbol_function(f)?) == Some("interactive-form") {
        // `interactive-form' is the primitive: its answer in this leaf, a
        // subr's string spec read in place (`spec_bytes'), unless it would
        // call Lisp (an autoload, an OClosure).
        if let Some(target) = spec_target(cx, function)? {
            if self_insert_spec(cx, target)? {
                let prefix = spec_variable(cx, Known::CurrentPrefixArg)?;
                let count = prefix_numeric(cx, prefix);
                let event = spec_variable(cx, Known::LastCommandEvent)?;
                let values = list(cx, &[count, event]);
                return got_values(cx, values, &saved);
            }
            if let Some(spec) = plain_subr_spec(cx, target) {
                saved[SPEC] = target;
                return prefix_codes_in(cx, saved, std::borrow::Cow::Borrowed(spec));
            }
        }
        if let Step::Done(form) = form_of(cx, function)? {
            return got_form(cx, form, &saved);
        }
    }
    Ok(Step::Call { f, args: vec![function], then: got_form, saved })
}}

/// The function FUNCTION's alias chain ends in, when no symbol on the way
/// has an `interactive-form' property: the one whose own spec
/// `interactive-form' reads. None for a void chain or one with a property.
fn spec_target(cx: &mut Leaf<'_>, function: Value) -> std::result::Result<Option<Value>, Fault> {
    let property = cx.known_symbol(Known::InteractiveForm);
    let mut fun = function;
    for _ in 0..=cx.symbol_limit() {
        if fun == Value::NIL { return Ok(None); }
        if !symbolp(cx, fun) { return Ok(Some(fun)); }
        if get(cx, fun, property)? != Value::NIL { return Ok(None); }
        fun = cx.symbol_function(fun)?;
    }
    Ok(None)
}

/// TARGET's spec when it is a subr whose spec is codes, not a Lisp form.
fn plain_subr_spec(cx: &Leaf<'_>, target: Value) -> Option<&'static [u8]> {
    if cx.kind(target) != Kind::Subr { return None; }
    subr_intspec(target).flatten().filter(|spec| !spec.starts_with('(')).map(str::as_bytes)
}

/// Whether TARGET is `self-insert-command', whose Lisp spec is answered
/// here while the functions it calls are the primitives.
fn self_insert_spec(cx: &mut Leaf<'_>, target: Value) -> std::result::Result<bool, Fault> {
    if crate::prim::name(target) != Some("self-insert-command") {
        return Ok(false);
    }
    for (name, symbol) in [("eval", Known::Eval), ("list", Known::List), ("prefix-numeric-value", Known::PrefixNumericValue)] {
        let symbol = cx.known_symbol(symbol);
        if crate::prim::name(cx.symbol_function(symbol)?) != Some(name) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn spec_variable(cx: &mut Leaf<'_>, name: Known) -> std::result::Result<Value, Fault> {
    let symbol = cx.known_symbol(name);
    cx.variable_value(symbol)?.ok_or_else(|| Fault::VoidVariable(symbol))
}

fn got_form(cx: &mut Leaf<'_>, form: Value, saved: &[Value]) -> Next {
    let function = saved[FUNCTION];
    if cx.pair(form).is_none() {
        return Err(Fault::Wrong("commandp", function));
    }
    let specs = car(cx, cdr(cx, form)?)?;
    // `(interactive)': GNU's `Feval' of nil is nil, and enters no Lisp.
    if specs == Value::NIL { return got_values(cx, Value::NIL, saved); }
    let mut saved = saved.to_vec();
    if !matches!(cx.kind(specs), Kind::String | Kind::Bytes) {
        // callint.c:309-340: evaluate the spec. GNU evaluates it in an
        // interpreted closure's lexical environment; VM2 calls the closure's
        // registered spec thunk, compiled in that same environment, when the
        // spec is the closure's own. Any other spec (an `interactive-form'
        // property, a lambda list, a subr's) is evaluated as GNU does for a
        // non-closure: `(eval SPEC nil)'.
        let target = indirect(cx, function)?;
        if cx.kind(target) == Kind::Closure {
            if let Some((own, thunk)) = cx.interactive_spec(target) {
                if own == specs && thunk != Value::NIL {
                    return Ok(Step::Call { f: thunk, args: vec![], then: got_values, saved });
                }
            }
        }
        let eval = cx.intern("eval");
        return Ok(Step::Call { f: eval, args: vec![specs, Value::NIL], then: got_values, saved });
    }
    // callint.c:343-349 copies the string first, so a prefix callback (`^')
    // that edits the spec cannot change the codes still to be read.
    let multibyte = cx.kind(specs) == Kind::String;
    let bytes = cx.string_bytes(specs)?;
    saved[SPEC] = cx.make_string(bytes, multibyte);
    prefix_codes(cx, saved)
}

/// The arguments of a non-string spec. RECORD-FLAG puts the call on
/// `command-history' (callint.c:322-333; no input events exist in VM2, so the
/// other condition never holds), then the command runs through the symbol
/// `funcall-interactively' as `Fapply' would.
fn got_values(cx: &mut Leaf<'_>, values: Value, saved: &[Value]) -> Next {
    let mut saved = saved.to_vec();
    let args = proper_list(cx, values)?;
    saved[ARGS] = list(cx, &args.iter().rev().copied().collect::<Vec<_>>());
    if saved[RECORD] != Value::NIL {
        let mut quoted: Vec<Value> = args.iter().map(|&a| quotify(cx, a)).collect();
        fix_command(cx, saved[FUNCTION], &mut quoted)?;
        quoted.insert(0, saved[FUNCTION]);
        let item = list(cx, &quoted);
        return add_to_history(cx, item, saved);
    }
    run_command(cx, &saved)
}

/// GNU `fix_command` (callint.c:175-197): an `interactive-args' alist on the
/// command's symbol replaces recorded values by index.
fn fix_command(cx: &mut Leaf<'_>, function: Value, values: &mut [Value]) -> std::result::Result<(), Fault> {
    if values.is_empty() || !symbolp(cx, function) {
        return Ok(());
    }
    let key = cx.intern("interactive-args");
    let reps = get(cx, function, key)?;
    if cx.pair(reps).is_none() {
        return Ok(());
    }
    for (i, value) in values.iter_mut().enumerate() {
        let rep = assq(cx, fixnum(i as i64), reps)?;
        if let Some((_, form)) = cx.pair(rep) {
            *value = form;
        }
    }
    Ok(())
}

/// GNU `quotify_arg` (callint.c:127-135).
fn quotify(cx: &mut Leaf<'_>, v: Value) -> Value {
    if cx.pair(v).is_some() || (symbolp(cx, v) && v != Value::NIL && v != Value::TRUE) {
        let quote = cx.intern("quote");
        list(cx, &[quote, v])
    } else {
        v
    }
}

fn add_to_history(cx: &mut Leaf<'_>, item: Value, saved: Vec<Value>) -> Next {
    // calln (Qadd_to_history, Qcommand_history, ITEM, Qnil, Qt).
    let f = cx.intern("add-to-history");
    let history = cx.intern("command-history");
    if cx.symbol_function(f)? != Value::NIL {
        return Ok(Step::Call { f, args: vec![history, item, Value::NIL, Value::TRUE], then: recorded, saved });
    }
    // add-to-history is subr.el Lisp, not yet loadable in VM2; this is its
    // body for KEEP-ALL t (subr.el:2703-2735).
    keep_all_history(cx, history, item)?;
    recorded(cx, Value::NIL, &saved)
}

fn keep_all_history(cx: &mut Leaf<'_>, var: Value, item: Value) -> std::result::Result<(), Fault> {
    let key = cx.intern("history-length");
    let mut maxelt = get(cx, var, key)?;
    if maxelt == Value::NIL {
        maxelt = cx.variable_value(key)?.unwrap_or(Value::NIL);
    }
    let history = cx.variable_value(var)?.ok_or_else(|| Fault::VoidVariable(var))?;
    if history != Value::NIL && cx.pair(history).is_none() {
        return Ok(());
    }
    let duplicates = cx.intern("history-delete-duplicates");
    if cx.variable_value(duplicates)?.unwrap_or(Value::NIL) != Value::NIL {
        return Err(unsupported("history-delete-duplicates"));
    }
    let mut history = cx.cons(item, history);
    if let Some(max) = maxelt.integer_value() {
        if max <= 0 {
            history = Value::NIL;
        } else {
            let mut tail = history;
            for _ in 1..max {
                match cx.pair(tail) {
                    Some((_, rest)) => tail = rest,
                    None => break,
                }
            }
            if cx.pair(tail).is_some() {
                cx.setcdr(tail, Value::NIL)?;
            }
        }
    }
    cx.variable_set(var, history)
}

fn recorded(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    if index(saved[FLAGS]) as i64 & RECORD_THEN_FAIL != 0 {
        super::buffer_state::barf_if_read_only(cx, Value::NIL)?;
    }
    run_command(cx, saved)
}

/// Restore the command variables (callint.c:792-795) into the stream they
/// were saved from, which an interactive spec may have switched away from,
/// and call `funcall-interactively` through its symbol with the arguments.
fn run_command(cx: &mut Leaf<'_>, saved: &[Value]) -> Next {
    cx.restore_command_context(saved[STREAM], [saved[SAVED_VARS], saved[SAVED_VARS + 1], saved[SAVED_VARS + 2], saved[SAVED_VARS + 3]])?;
    // The arguments were pushed last first: read them so, then turn them.
    let mut args = Vec::with_capacity(8);
    args.push(saved[FUNCTION]);
    let mut tail = saved[ARGS];
    let mut positions = saved[POSITION_ARGS];
    while let Some((head, rest)) = cx.pair(tail) {
        let (position, next) = cx.pair(positions).unwrap_or((Value::NIL, Value::NIL));
        let value = if position == Value::NIL { head } else {
            match cx.marker_position(head) {
                Some(Some(position)) => fixnum(position),
                _ => head,
            }
        };
        args.push(value);
        positions = next;
        tail = rest;
    }
    args[1..].reverse();
    let f = cx.known_symbol(Known::FuncallInteractively);
    Ok(Step::Call { f, args, then: super::returned, saved: vec![] })
}

/// The spec's codes: a subr's own spec in place (`plain_subr_spec'), else
/// the copy of the string `got_form' made.
fn spec_bytes(cx: &Leaf<'_>, saved: &[Value]) -> std::result::Result<std::borrow::Cow<'static, [u8]>, Fault> {
    let spec = saved[SPEC];
    if cx.kind(spec) == Kind::Subr {
        if let Some(Some(codes)) = subr_intspec(spec) { return Ok(std::borrow::Cow::Borrowed(codes.as_bytes())); }
    }
    Ok(std::borrow::Cow::Owned(cx.string_bytes(spec)?))
}

/// The KEYS vector (callint.c:286-292): the argument, else this-command-keys.
fn keys(cx: &mut Leaf<'_>, saved: &[Value]) -> std::result::Result<Vec<Value>, Fault> {
    let keys = saved[KEYS];
    if keys == Value::NIL { return Ok(cx.command_keys().to_vec()); }
    Ok(if cx.kind(keys) == Kind::Vector { cx.vector_values(keys)? } else { vec![] })
}

/// The special leading characters `+ * - @ ^' (callint.c:358-411).
fn prefix_codes(cx: &mut Leaf<'_>, saved: Vec<Value>) -> Next {
    let spec = spec_bytes(cx, &saved)?;
    prefix_codes_in(cx, saved, spec)
}

/// `prefix_codes' of SPEC, the spec's codes already read.
fn prefix_codes_in(cx: &mut Leaf<'_>, mut saved: Vec<Value>, spec: std::borrow::Cow<'static, [u8]>) -> Next {
    if index(saved[POS]) == 0 && !inhibit_mouse_event_check(cx)? {
        // The first event with parameters (EVENT_HAS_PARAMETERS is CONSP).
        let first = if saved[KEYS] == Value::NIL {
            let keys = cx.command_keys();
            keys.iter().position(|&k| cx.pair(k).is_some()).unwrap_or(keys.len())
        } else {
            let keys = keys(cx, &saved)?;
            keys.iter().position(|&k| cx.pair(k).is_some()).unwrap_or(keys.len())
        };
        saved[NEXT_EVENT] = fixnum(first as i64);
    }
    let mut pos = index(saved[POS]);
    while let Some(&c) = spec.get(pos) {
        match c {
            b'+' => return Err(Fault::Error("‘+’ is not used in ‘interactive’ for ordinary commands".into())),
            b'*' => {
                let read_only = cx.known_symbol(Known::BufferReadOnly);
                if cx.variable_value(read_only)?.unwrap_or(Value::NIL) != Value::NIL {
                    if saved[RECORD] != Value::NIL {
                        if spec[pos + 1..].iter().any(|b| !b"rRpP\n".contains(b)) {
                            super::buffer_state::barf_if_read_only(cx, Value::NIL)?;
                        }
                        saved[FLAGS] = fixnum(index(saved[FLAGS]) as i64 | RECORD_THEN_FAIL);
                    } else {
                        super::buffer_state::barf_if_read_only(cx, Value::NIL)?;
                    }
                }
            }
            b'-' => {}
            b'@' => {
                let keys = keys(cx, &saved)?;
                let event = keys.get(index(saved[NEXT_EVENT])).copied().unwrap_or(Value::NIL);
                let window = cx.pair(event).and_then(|(_, w)| cx.pair(w)).and_then(|(w, _)| cx.pair(w)).map(|(w, _)| w);
                if window.is_some_and(|w| cx.kind(w) == Kind::Window) {
                    return Err(unsupported("@ with a window event"));
                }
            }
            b'^' => {
                // `call0 (Qhandle_shift_selection)'. GNU always has it (simple.el
                // is preloaded); in a VM2 world without simple.el it is void and
                // the shift-selection step is skipped (VM2-CALLINT1).
                let f = cx.known_symbol(Known::HandleShiftSelection);
                if cx.symbol_function(f)? != Value::NIL && !shift_selection_idle(cx)? {
                    saved[POS] = fixnum(pos as i64 + 1);
                    return Ok(Step::Call { f, args: vec![], then: resume_prefix, saved });
                }
            }
            _ => break,
        }
        pos += 1;
    }
    saved[POS] = fixnum(pos as i64);
    arg_codes(cx, saved, spec)
}

/// Whether simple.el's `handle-shift-selection', still the world's own,
/// would do nothing: the keys were not shift-translated under
/// `shift-select-mode', and no region is active only for shift selection
/// (`transient-mark-mode' `(only . OLD)').
fn shift_selection_idle(cx: &mut Leaf<'_>) -> std::result::Result<bool, Fault> {
    if !cx.typing_function_own(Known::HandleShiftSelection) { return Ok(false); }
    let value = |cx: &mut Leaf<'_>, name: Known| -> std::result::Result<Value, Fault> {
        let symbol = cx.known_symbol(name);
        Ok(cx.variable_value(symbol)?.unwrap_or(Value::NIL))
    };
    let shifted = value(cx, Known::ShiftSelectMode)? != Value::NIL && value(cx, Known::ThisCommandKeysShiftTranslated)? != Value::NIL;
    let mode = value(cx, Known::TransientMarkMode)?;
    let only = cx.known_symbol(Known::Only);
    Ok(!shifted && cx.pair(mode).is_none_or(|(head, _)| head != only))
}

/// callint.c DEFVAR_BOOL `inhibit-mouse-event-check' (default false).
fn inhibit_mouse_event_check(cx: &mut Leaf<'_>) -> std::result::Result<bool, Fault> {
    let symbol = cx.known_symbol(Known::InhibitMouseEventCheck);
    Ok(cx.variable_value(symbol)?.unwrap_or(Value::NIL) != Value::NIL)
}

fn resume_prefix(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    prefix_codes(cx, saved.to_vec())
}

fn unsupported(what: &str) -> Fault {
    Fault::Error(format!("call-interactively: {what} is not supported in VM2 yet"))
}

fn push(cx: &mut Leaf<'_>, saved: &mut [Value], arg: Value, history: Value) {
    saved[ARGS] = cx.cons(arg, saved[ARGS]);
    saved[HISTORY] = cx.cons(history, saved[HISTORY]);
    saved[POSITION_ARGS] = cx.cons(Value::NIL, saved[POSITION_ARGS]);
}

fn push_position(cx: &mut Leaf<'_>, saved: &mut [Value], arg: Value, history: Value) -> std::result::Result<(), Fault> {
    push(cx, saved, arg, history);
    cx.setcar(saved[POSITION_ARGS], Value::TRUE)?;
    Ok(())
}

fn call_form(cx: &mut Leaf<'_>, name: &str) -> Value {
    let f = cx.intern(name);
    list(cx, &[f])
}

/// One code letter per line (callint.c:449-762), from byte POS onward.
fn arg_codes(cx: &mut Leaf<'_>, mut saved: Vec<Value>, spec: std::borrow::Cow<'static, [u8]>) -> Next {
    let mut pos = index(saved[POS]);
    while pos < spec.len() {
        let line_end = spec[pos + 1..].iter().position(|&b| b == b'\n').map_or(spec.len(), |i| pos + 1 + i);
        let prompt = &spec[pos + 1..line_end];
        // callint_message = Fformat_message (prompt, previous args): VM2 has
        // no format-message, so a prompt with a `%' is not supported yet.
        if prompt.contains(&b'%') {
            return Err(unsupported("a `%' in an interactive prompt"));
        }
        let prefix = saved[PREFIX];
        match spec[pos] {
            b'i' => push(cx, &mut saved, Value::NIL, Value::NIL),
            b'P' => { let h = quotify(cx, prefix); push(cx, &mut saved, prefix, h) }
            b'p' => { let n = prefix_numeric(cx, prefix); push(cx, &mut saved, n, n) }
            b'N' if prefix != Value::NIL => { let n = prefix_numeric(cx, prefix); push(cx, &mut saved, n, n) }
            b'Z' if prefix == Value::NIL => push(cx, &mut saved, Value::NIL, Value::NIL),
            b'd' => {
                let point = fixnum(cx.point()?);
                let h = call_form(cx, "point");
                push(cx, &mut saved, point, h);
            }
            b'm' => {
                cx.editor_checked_mark(false)?;
                let mark = cx.editor_mark_marker()?;
                let h = call_form(cx, "mark");
                push_position(cx, &mut saved, mark, h)?;
            }
            b'r' => push_region(cx, &mut saved, false)?,
            b'R' => {
                saved[POS] = fixnum(pos as i64);
                let f = cx.intern("use-region-p");
                return Ok(Step::Call { f, args: vec![], then: region_p, saved });
            }
            b'e' => {
                let keys = keys(cx, &saved)?;
                let next = index(saved[NEXT_EVENT]);
                let Some(&event) = keys.get(next) else {
                    let function = saved[FUNCTION];
                    let name = if symbolp(cx, function) { cx.symbol_name(function)? } else { "command".into() };
                    return Err(Fault::Error(format!("{name} must be bound to an event with parameters")));
                };
                let after = if inhibit_mouse_event_check(cx)? {
                    next + 1
                } else {
                    keys[next + 1..].iter().position(|&k| cx.pair(k).is_some()).map_or(keys.len(), |i| next + 1 + i)
                };
                saved[NEXT_EVENT] = fixnum(after as i64);
                let history = quotify(cx, event);
                push(cx, &mut saved, event, history);
            }
            // No `k'/`K' code is supported, so no up-event is ever saved; an
            // argument with varies == 0 makes the call arg_from_tty.
            b'U' => {
                push(cx, &mut saved, Value::NIL, Value::NIL);
                saved[FLAGS] = fixnum(index(saved[FLAGS]) as i64 | ARG_FROM_TTY);
            }
            // read_file_name (callint.c:229): `read-file-name' through its
            // symbol with DEFAULT, MUSTMATCH, INITIAL and PREDICATE; and
            // Fread_string, called directly, not through its symbol.
            b'D' | b'f' | b'F' | b'G' | b's' => {
                // make_string (callint.c:456): the prompt's bytes, multibyte
                // only if they form multibyte text.
                let template = cx.make_string(prompt.to_vec(), crate::environment::multibyte(prompt));
                let message = cx.format_message(template, &[])?;
                let (f, args) = if spec[pos] == b's' {
                    let f = crate::prim::subr_named("read-string").expect("read-string subr");
                    (f, vec![message, Value::NIL, Value::NIL, Value::NIL, Value::NIL])
                } else {
                    let lambda = cx.intern("lambda");
                    let [default, mustmatch, initial, predicate] = match spec[pos] {
                        b'D' => {
                            let directory = cx.intern("default-directory");
                            let directory = cx.variable_value(directory)?.unwrap_or(Value::NIL);
                            [directory, lambda, Value::NIL, cx.intern("file-directory-p")]
                        }
                        b'f' => [Value::NIL, lambda, Value::NIL, Value::NIL],
                        b'F' => [Value::NIL; 4],
                        _ => [Value::NIL, Value::NIL, cx.make_string(vec![], false), Value::NIL],
                    };
                    (cx.intern("read-file-name"), vec![message, Value::NIL, default, mustmatch, initial, predicate])
                };
                saved[POS] = fixnum(line_end.min(spec.len()) as i64);
                return Ok(Step::Call { f, args, then: read_argument, saved });
            }
            // callint.c:503-514: Fread_buffer, `b' an existing buffer that
            // defaults to the current one (from the minibuffer, another
            // one), `B' any name, defaulting to another buffer.
            b'b' | b'B' => {
                saved[POS] = fixnum(pos as i64);
                let current = cx.current_buffer()?;
                if spec[pos] == b'b' && cx.windows().window_minibuffer_p(Value::NIL)? == Value::NIL {
                    return buffer_default(cx, current, &saved);
                }
                let f = cx.intern("other-buffer");
                return Ok(Step::Call { f, args: vec![current, Value::NIL, Value::NIL], then: buffer_default, saved });
            }
            // callint.c:495, 698: a command's or an option's name.
            b'C' | b'v' => {
                let template = cx.make_string(prompt.to_vec(), crate::environment::multibyte(prompt));
                let message = cx.format_message(template, &[])?;
                let f = cx.intern(if spec[pos] == b'C' { "read-command" } else { "read-variable" });
                saved[POS] = fixnum(line_end.min(spec.len()) as i64);
                return Ok(Step::Call { f, args: vec![message, Value::NIL], then: read_argument, saved });
            }
            // callint.c:484-697, each code's reader called as its C calls
            // it; `a' and `S' intern what was read.
            b'a' | b'c' | b'k' | b'K' | b'M' | b'n' | b'N' | b'S' | b'x' | b'X' => {
                let code = spec[pos];
                let template = cx.make_string(prompt.to_vec(), crate::environment::multibyte(prompt));
                let message = cx.format_message(template, &[])?;
                let nil = Value::NIL;
                let (name, args) = match code {
                    b'a' => {
                        let obarray = cx.intern("obarray");
                        let obarray = cx.variable_value(obarray)?.unwrap_or(nil);
                        ("completing-read", vec![message, obarray, cx.intern("fboundp"), Value::TRUE])
                    }
                    // GNU also puts `minibuffer-prompt' on the prompt.
                    b'c' => ("read-char", vec![message, nil, nil]),
                    b'k' => ("read-key-sequence", vec![message, nil, nil, nil, nil]),
                    b'K' => ("read-key-sequence-vector", vec![message, nil, Value::TRUE, nil, nil]),
                    b'M' => ("read-string", vec![message, nil, nil, nil, Value::TRUE]),
                    b'n' | b'N' => ("read-number", vec![message]),
                    b'S' => ("read-string", vec![message, nil, nil, nil, nil]),
                    b'x' => ("read-minibuffer", vec![message]),
                    _ => ("eval-minibuffer", vec![message]),
                };
                saved[POS] = fixnum(line_end.min(spec.len()) as i64);
                let f = cx.intern(name);
                let then = match code { b'a' | b'S' => intern_argument, b'c' => char_argument, _ => read_argument };
                return Ok(Step::Call { f, args, then, saved });
            }
            b'z' | b'Z' => {
                let code = spec[pos] as char;
                return Err(unsupported(&format!("the input-reading code `{code}'")));
            }
            _ => {
                let text = String::from_utf8_lossy(&spec[pos..]);
                let letter = text.chars().next().map_or(spec[pos] as u32, |c| c as u32);
                let shown = char::from_u32(letter).unwrap_or('\u{fffd}');
                return Err(Fault::Error(format!(
                    "Invalid control letter ‘{shown}’ (#o{letter:03o}, #x{letter:04x}) in interactive calling string"
                )));
            }
        }
        pos = if line_end < spec.len() { line_end + 1 } else { spec.len() };
    }
    saved[POS] = fixnum(pos as i64);
    finish(cx, saved)
}

/// `b' and `B' with their DEFAULT: read the buffer name.
fn buffer_default(cx: &mut Leaf<'_>, default: Value, saved: &[Value]) -> Next {
    let spec = spec_bytes(cx, saved)?;
    let pos = index(saved[POS]);
    let line_end = spec[pos + 1..].iter().position(|&b| b == b'\n').map_or(spec.len(), |i| pos + 1 + i);
    let prompt = spec[pos + 1..line_end].to_vec();
    let template = cx.make_string(prompt.clone(), crate::environment::multibyte(&prompt));
    let message = cx.format_message(template, &[])?;
    let mustmatch = if spec[pos] == b'b' { Value::TRUE } else { Value::NIL };
    let mut saved = saved.to_vec();
    saved[POS] = fixnum(line_end.min(spec.len()) as i64);
    let f = cx.intern("read-buffer");
    Ok(Step::Call { f, args: vec![message, default, mustmatch, Value::NIL], then: read_argument, saved })
}

/// An argument read from the user: it varies == 0, so the call is
/// arg_from_tty and the history quotes the value. Continue after its line.
/// The character `c' read, its prompt then cleared (message1_nolog (0)).
fn char_argument(cx: &mut Leaf<'_>, value: Value, saved: &[Value]) -> Next {
    let mut saved = saved.to_vec();
    saved.push(value);
    Ok(Step::Call { f: cx.intern("message"), args: vec![Value::NIL], then: char_cleared, saved })
}

fn char_cleared(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    let mut saved = saved.to_vec();
    let value = saved.pop().expect("char_argument saved the character");
    read_argument(cx, value, &saved)
}

/// The symbol named VALUE, the argument `a' and `S' read.
fn intern_argument(cx: &mut Leaf<'_>, value: Value, saved: &[Value]) -> Next {
    Ok(Step::Call { f: cx.intern("intern"), args: vec![value], then: read_argument, saved: saved.to_vec() })
}

fn read_argument(cx: &mut Leaf<'_>, value: Value, saved: &[Value]) -> Next {
    let mut saved = saved.to_vec();
    let history = quotify(cx, value);
    push(cx, &mut saved, value, history);
    saved[FLAGS] = fixnum(index(saved[FLAGS]) as i64 | ARG_FROM_TTY);
    let spec = spec_bytes(cx, &saved)?;
    let pos = index(saved[POS]);
    saved[POS] = fixnum((pos + 1).min(spec.len()) as i64);
    arg_codes(cx, saved, spec)
}

fn push_region(cx: &mut Leaf<'_>, saved: &mut Vec<Value>, optional: bool) -> std::result::Result<(), Fault> {
    let mark_position = cx.editor_checked_mark(true)?.integer_value().unwrap();
    let mark = cx.editor_mark_marker()?;
    let point_position = cx.point()?;
    let point = cx.editor_point_marker()?;
    let (begin, end) = if point_position < mark_position { (point, mark) } else { (mark, point) };
    let h_begin = call_form(cx, if optional { "use-region-beginning" } else { "region-beginning" });
    let h_end = call_form(cx, if optional { "use-region-end" } else { "region-end" });
    push_position(cx, saved, begin, h_begin)?;
    push_position(cx, saved, end, h_end)?;
    Ok(())
}

fn region_p(cx: &mut Leaf<'_>, active: Value, saved: &[Value]) -> Next {
    let mut saved = saved.to_vec();
    if active != Value::NIL {
        push_region(cx, &mut saved, true)?;
    } else {
        let begin = call_form(cx, "use-region-beginning");
        let end = call_form(cx, "use-region-end");
        push(cx, &mut saved, Value::NIL, begin);
        push(cx, &mut saved, Value::NIL, end);
    }
    let spec = spec_bytes(cx, &saved)?;
    let pos = index(saved[POS]);
    let next = spec[pos + 1..].iter().position(|&b| b == b'\n').map_or(spec.len(), |i| pos + 2 + i);
    saved[POS] = fixnum(next.min(spec.len()) as i64);
    arg_codes(cx, saved, spec)
}

/// callint.c:763-801: record, fail if `*' deferred it, restore, call.
fn finish(cx: &mut Leaf<'_>, saved: Vec<Value>) -> Next {
    let from_tty = index(saved[FLAGS]) as i64 & ARG_FROM_TTY != 0;
    if from_tty || saved[RECORD] != Value::NIL {
        let mut items = vec![saved[FUNCTION]];
        let mut tail = saved[HISTORY];
        let mut reversed = Vec::new();
        while let Some((head, rest)) = cx.pair(tail) {
            reversed.push(head);
            tail = rest;
        }
        items.extend(reversed.into_iter().rev());
        let item = list(cx, &items);
        return add_to_history(cx, item, saved);
    }
    recorded(cx, Value::NIL, &saved)
}

// ---------------------------------------------------------------------------
// The compiler's registration of a closure's interactive spec.

// `(function (lambda ARGS [DOC] (interactive SPEC . MODES) . BODY))' compiles
// to a call of this with the closure, SPEC, and a thunk evaluating SPEC in
// the closure's lexical environment (nil when SPEC is a string or nil). It
// stands in for GNU's CLOSURE_INTERACTIVE slot (eval.c:604-612,
// make-interpreted-closure), which VM2 closures do not have.
defsubr! { name = "#:vm2-set-interactive-form", gnu = "eval.c:604", effect = Global,
fn set_interactive_form(cx, closure: Value, spec: Value, thunk: Value) {
    if cx.kind(closure) != Kind::Closure {
        return Err(Fault::Wrong("closurep", closure));
    }
    cx.set_interactive_spec(closure, spec, thunk)?;
    Ok(closure)
}}

defsubr! { name = "commandp", gnu = "eval.c:2301", effect = Global,
fn commandp(cx, function: Value; optional for_call_interactively: Value) -> Step {
    command_predicate(cx, function, for_call_interactively, command_result, vec![])
}}

fn command_result(_: &mut Leaf<'_>, value: Value, _: &[Value]) -> Next {
    Ok(Step::Done(if value == Value::NIL { Value::NIL } else { Value::TRUE }))
}

/// What `commandp` answers without running Lisp.
pub(crate) enum Verdict {
    Known(bool),
    /// An `OClosure`, whose interactive form the generic `interactive-form`
    /// computes (eval.c:2330-2345).
    Ask(Value),
}

/// `commandp` of FUNCTION up to its one Lisp call: a caller that walks
/// many candidates loops on it rather than nesting a continuation each.
pub(crate) fn command_verdict(
    cx: &mut Leaf<'_>, function: Value, for_call: Value,
) -> std::result::Result<Verdict, Fault> {
    let fun = indirect(cx, function)?;
    let mut generic = false;
    let accepted = match cx.kind(fun) {
        Kind::Subr => subr_intspec(fun).is_some(),
        Kind::Closure => {
            if cx.interactive_spec(fun).is_some() {
                true
            } else {
                // A docstring slot holding no docstring marks an OClosure,
                // such as nadvice's advice.
                generic = oclosure_p(cx, fun);
                false
            }
        }
        Kind::String | Kind::Bytes | Kind::Vector => return Ok(Verdict::Known(for_call == Value::NIL)),
        Kind::Cons => {
            let head = car(cx, fun)?;
            if head == cx.intern("autoload") {
                car(cx, cdr(cx, cdr(cx, cdr(cx, fun)?)?)?)? != Value::NIL
            } else if head == cx.intern("lambda") {
                let interactive = cx.intern("interactive");
                let body = cdr(cx, cdr(cx, fun)?)?;
                return Ok(Verdict::Known(assq(cx, interactive, body)? != Value::NIL));
            } else {
                return Ok(Verdict::Known(false));
            }
        }
        _ => return Ok(Verdict::Known(false)),
    };
    if accepted { return Ok(Verdict::Known(true)); }
    let property = cx.intern("interactive-form");
    let mut symbol = function;
    while symbolp(cx, symbol) {
        if get(cx, symbol, property)? != Value::NIL {
            return Err(Fault::Error("Found an 'interactive-form' property!".into()));
        }
        symbol = cx.symbol_function(symbol)?;
    }
    Ok(if generic { Verdict::Ask(fun) } else { Verdict::Known(false) })
}

fn command_predicate(
    cx: &mut Leaf<'_>, function: Value, for_call: Value,
    then: crate::prim::Then, saved: Vec<Value>,
) -> Next {
    match command_verdict(cx, function, for_call)? {
        Verdict::Known(accepted) => then(cx, if accepted { Value::TRUE } else { Value::NIL }, &saved),
        Verdict::Ask(fun) => {
            let f = cx.intern("interactive-form");
            Ok(Step::Call { f, args: vec![fun], then, saved })
        }
    }
}

// ---------------------------------------------------------------------------
// command-modes

// GNU `Fcommand_modes` (data.c:1218-1278). VM2 subrs declare no modes.
defsubr! { name = "command-modes", gnu = "data.c:1218", effect = Reads,
fn command_modes(cx, command: Value) {
    if indirect(cx, command)? == Value::NIL {
        return Ok(Value::NIL);
    }
    // A `command-modes' property anywhere on the alias chain wins.
    let property = cx.intern("command-modes");
    let mut fun = command;
    for _ in 0..=cx.list_limit() {
        if !symbolp(cx, fun) {
            break;
        }
        let modes = get(cx, fun, property)?;
        if modes != Value::NIL {
            return Ok(modes);
        }
        fun = cx.symbol_function(fun)?;
    }
    match cx.kind(fun) {
        Kind::Closure => Ok(cx.interactive_modes(fun)),
        Kind::Cons => {
            let head = car(cx, fun)?;
            if head == cx.intern("autoload") {
                // (nth 3 FUN), the autoload's INTERACTIVE, when it is a list.
                let modes = car(cx, cdr(cx, cdr(cx, cdr(cx, fun)?)?)?)?;
                Ok(if cx.pair(modes).is_some() { modes } else { Value::NIL })
            } else if head == cx.intern("lambda") {
                let interactive = cx.intern("interactive");
                let form = assq(cx, interactive, cdr(cx, cdr(cx, fun)?)?)?;
                cdr(cx, cdr(cx, form)?)
            } else {
                Ok(Value::NIL)
            }
        }
        _ => Ok(Value::NIL),
    }
}}

/// eval.c/data.c: a closure whose docstring slot holds neither nil nor a
/// valid docstring (a string, an integer, a (FILE . OFFSET) reference) is
/// an OClosure, whose interactive form a generic function computes.
fn oclosure_p(cx: &mut Leaf<'_>, fun: Value) -> bool {
    let doc = cx.closure_document(fun);
    let saved_doc = cx.pair(doc).is_some_and(|(file, offset)|
        matches!(cx.kind(file), Kind::String | Kind::Bytes) && offset.integer_value().is_some());
    doc != Value::NIL && !matches!(cx.kind(doc), Kind::String | Kind::Bytes)
        && doc.integer_value().is_none() && !saved_doc
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every subr's interactive form that is Lisp, `(...)', reads without the
    /// permission, as `call-interactively' reads it in a leaf: no `\N{NAME}'
    /// by name in them.
    #[test]
    fn subr_interactive_forms_read_without_lisp() {
        let mut vm = Vm::new();
        let mut forms = 0;
        for index in 0.. {
            if crate::prim::descriptor(index).is_none() { break }
            let Some(Some(spec)) = subr_intspec(Value::reference(index, 6)) else { continue };
            if !spec.starts_with('(') { continue }
            let string = vm.make_lisp_string(spec.as_bytes().to_vec(), true);
            let end = vm.str_view(string).unwrap().len();
            assert!(matches!(vm.read_string_unlent(string, 0, end), Ok(Some(_))), "{spec}");
            forms += 1;
        }
        assert!(forms > 0, "no interactive form is Lisp");
    }
}
