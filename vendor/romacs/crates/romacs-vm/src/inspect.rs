//! A snapshot of a busy evaluator's call stack: frames as bounded JSON,
//! taken at an engine safe point and read off the main VM (`host::inspect_*`).
//!
//! The reader runs no Lisp: it allocates no Lisp object, collects nothing,
//! calls nothing back and changes no VM state, so it is safe wherever the
//! engine polls, nested engines and `inhibit-quit' included. It never uses
//! the printers, which walk whole objects, keep print-number state and can
//! dispatch to Lisp. Work is bounded, not only output: a cons or vector is
//! walked within a node budget and cut with `elided', so a circular list
//! costs what a long one does. Redaction here needs no Lisp policy.
use super::*;
use crate::data::Object;

/// The frames kept, innermost first; the rest are counted.
const FRAMES: usize = 256;
/// The snapshot's size past which no more is added.
const BYTES: usize = 64 * 1024;
/// How deep a value is walked.
const DEPTH: usize = 3;
/// The arguments shown per frame; the rest are counted.
const ARGS: usize = 16;
/// The nodes walked per argument.
const NODES: usize = 64;
/// The characters of a string shown.
const STRING_CHARS: usize = 80;
/// A string longer than this cannot be scanned within budget, so it is
/// redacted whole.
const SCAN_BYTES: usize = 4096;
/// A name or string holding one of these is sensitive, in any case.
const MARKERS: [&str; 5] = ["auth-source", "password", "passwd", "secret", "token"];

fn sensitive(text: &[u8]) -> bool {
    MARKERS.iter().any(|marker| text.windows(marker.len()).any(|window| window.eq_ignore_ascii_case(marker.as_bytes())))
}

fn json_string(out: &mut String, text: &str) {
    out.push_str(&serde_json::Value::from(text).to_string());
}

/// A name, cut to what is shown: nothing past the cut is scanned or copied.
fn name(out: &mut String, text: &str) {
    let shown: String = text.chars().take(STRING_CHARS).collect();
    json_string(out, &shown);
    if shown.len() < text.len() { out.push_str(r#","cut":true"#); }
}

/// A private string's bytes, with no walk of them. An image string gives
/// none: reading one verifies and validates its whole body.
fn string_bytes(vm: &Vm, value: Value) -> Option<&[u8]> {
    match vm.object_if(value)? {
        Object::String(s) | Object::RawString(s) => Some(s.view().bytes),
        Object::Bytes(bytes) => Some(bytes),
        _ => None,
    }
}

fn string(out: &mut String, bytes: &[u8]) {
    if bytes.len() > SCAN_BYTES || sensitive(bytes) {
        out.push_str(&format!(r#"{{"len":{},"redacted":true}}"#, bytes.len()));
        return;
    }
    let text = String::from_utf8_lossy(bytes);
    let shown: String = text.chars().take(STRING_CHARS).collect();
    out.push_str(r#"{"str":"#);
    json_string(out, &shown);
    out.push_str(&format!(r#","len":{}}}"#, bytes.len()));
}

fn object_kind(object: &Object) -> &'static str {
    match object {
        Object::Buffer(_) | Object::ByteBuffer(_) => "buffer",
        Object::Marker(_) => "marker",
        Object::Overlay(_) => "overlay",
        Object::Window(_) => "window",
        Object::Frame(_) => "frame",
        Object::Process(_) => "process",
        Object::Bignum(_) => "bignum",
        Object::CharTable(_) => "char-table",
        _ => "object",
    }
}

/// The frames by name, for a poll inside a native loop that holds other
/// parts of the VM: only what never changes while it runs, with no values.
pub(crate) fn snapshot_names(backtrace: &backtrace::Backtrace, frames: &[crate::threaded::Frame], symbols: &[String], place: &str) -> String {
    let mut out = String::from(r#"{"frames":["#);
    let mut depth = 0;
    for function in backtrace::functions(&backtrace.frames, frames) {
        depth += 1;
        if depth > FRAMES { continue; }
        if depth > 1 { out.push(','); }
        let symbol = function.index_if(7).and_then(|n| n.checked_sub(1)).and_then(|n| symbols.get(n));
        out.push_str(r#"{"fn":"#);
        match symbol {
            Some(symbol) => name(&mut out, symbol),
            None => out.push_str(r#"{"type":"function"}"#),
        }
        out.push_str(r#","args":"unavailable: in native"}"#);
    }
    out.push_str(&format!(r#"],"depth":{depth},"in":"#));
    json_string(&mut out, place);
    out.push('}');
    out
}

impl Vm {
    fn inspect_symbol(&self, value: Value) -> Option<&str> {
        self.symbol_names.get(value.index_if(7)?.checked_sub(1)?).map(String::as_str)
    }
    fn inspect_items(&self, items: &[Value], depth: usize, nodes: &mut usize, out: &mut String) {
        out.push_str(r#"{"vector":["#);
        let mut shown = 0;
        for &item in items {
            if *nodes == 0 { break; }
            if shown > 0 { out.push(','); }
            self.inspect_value(item, depth - 1, nodes, out);
            shown += 1;
        }
        out.push_str(&format!(r#"],"len":{}}}"#, items.len()));
    }
    fn inspect_list(&self, list: Value, depth: usize, nodes: &mut usize, out: &mut String) {
        out.push_str(r#"{"list":["#);
        let (mut tail, mut first) = (list, true);
        while *nodes > 0 && let Ok((car, cdr)) = self.cons_pair(tail) {
            if !first { out.push(','); }
            first = false;
            self.inspect_value(car, depth - 1, nodes, out);
            tail = cdr;
        }
        out.push(']');
        if tail.tag() == 3 {
            out.push_str(r#","elided":true"#);
        } else if tail != Value::NIL {
            out.push_str(r#","tail":"#);
            self.inspect_value(tail, 1, nodes, out);
        }
        out.push('}');
    }
    fn inspect_value(&self, value: Value, depth: usize, nodes: &mut usize, out: &mut String) {
        // Past the byte limit the walk is over: a container's loop ends on
        // the node count, and a circular list would never end otherwise.
        if out.len() > BYTES { *nodes = 0; }
        if *nodes == 0 { return out.push_str(r#"{"elided":true}"#); }
        *nodes -= 1;
        if value == Value::NIL { return out.push_str("null"); }
        if value == Value::TRUE { return out.push_str("true"); }
        if value == Value::UNBOUND { return out.push_str(r#"{"type":"unbound"}"#); }
        if let Some(n) = value.integer_value() { return out.push_str(&n.to_string()); }
        match value.tag() {
            7 => match self.inspect_symbol(value) {
                Some(symbol) => { out.push_str(r#"{"sym":"#); name(out, symbol); out.push('}'); }
                None => out.push_str(r#"{"type":"symbol"}"#),
            },
            3 if depth == 0 => out.push_str(r#"{"type":"cons"}"#),
            3 => self.inspect_list(value, depth, nodes, out),
            0 => self.inspect_object(value, depth, nodes, out),
            4 => out.push_str(r#"{"type":"function"}"#),
            6 => out.push_str(r#"{"type":"primitive"}"#),
            _ => out.push_str(r#"{"type":"other"}"#),
        }
    }
    fn inspect_object(&self, value: Value, depth: usize, nodes: &mut usize, out: &mut String) {
        if let Some(bytes) = string_bytes(self, value) { return string(out, bytes); }
        match self.object_if(value) {
            Some(Object::Float(f)) if f.is_finite() => out.push_str(&f.to_string()),
            Some(Object::Vector(items) | Object::Record(items)) if depth > 0 => self.inspect_items(items, depth, nodes, out),
            Some(object) => out.push_str(&format!(r#"{{"type":"{}"}}"#, object_kind(object))),
            None => out.push_str(r#"{"type":"unknown"}"#),
        }
    }
    fn inspect_frame(&self, entry: backtrace::Entry, out: &mut String) {
        let function = self.backtrace_function(entry);
        let symbol = self.inspect_symbol(function);
        out.push_str(r#"{"fn":"#);
        match symbol {
            Some(symbol) => name(out, symbol),
            None => self.inspect_value(function, 0, &mut 1, out),
        }
        let args = self.backtrace_arguments_if(entry).unwrap_or(&[]);
        out.push_str(&format!(r#","argc":{}"#, args.len()));
        // Past the scan budget a name counts as sensitive, as a string does.
        if symbol.is_some_and(|symbol| symbol.len() > SCAN_BYTES || sensitive(symbol.as_bytes())) {
            out.push_str(r#","args":"redacted"}"#);
            return;
        }
        out.push_str(r#","args":["#);
        for (at, &arg) in args.iter().take(ARGS).enumerate() {
            if out.len() > BYTES { break; }
            if at > 0 { out.push(','); }
            self.inspect_value(arg, DEPTH, &mut { NODES }, out);
        }
        out.push_str("]}");
    }
    /// The call stack as JSON, innermost frame first.
    pub(crate) fn inspect_snapshot(&self) -> String {
        let mut out = String::from(r#"{"frames":["#);
        let (mut total, mut shown) = (0, 0);
        for entry in self.backtrace_entries() {
            total += 1;
            if total > FRAMES || out.len() > BYTES { continue; }
            if shown > 0 { out.push(','); }
            self.inspect_frame(entry, &mut out);
            shown += 1;
        }
        out.push_str(&format!(r#"],"depth":{total},"shown":{shown}"#));
        let buffer = self.buffer_cell();
        if let Some(name) = self.buffer_state(buffer).ok().and_then(|state| state.name.as_deref()) {
            out.push_str(r#","buffer":"#);
            string(&mut out, name.as_bytes());
        }
        out.push('}');
        out
    }
    /// Answer the pending inspect request. Out of line, so the poll that
    /// calls it keeps its sibling-call dispatch.
    #[cold]
    #[inline(never)]
    pub(crate) fn inspect_capture(&self) {
        // A request (SIGUSR2, the listener) is the process's own mutator's
        // to answer: a second one never marks it served.
        if !self.mutator.process_signals { return; }
        let generation = crate::host::inspect_generation();
        crate::host::inspect_publish(generation, self.inspect_snapshot());
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// One process, one inspection target: these tests take turns at it.
    static INSPECTION: std::sync::Mutex<()> = std::sync::Mutex::new(());

    pub(crate) fn inspection() -> std::sync::MutexGuard<'static, ()> {
        INSPECTION.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Redisplay reaches the display iterator without `quittable_motion`,
    /// through the route the host's layout takes. A press waits for it, and
    /// an inspection is answered inside it. The same press ends a motion
    /// Lisp asked for: the iterator does poll here.
    #[test]
    fn redisplay_keeps_a_quit_pending_and_answers_inspection() {
        let _turn = inspection();
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        let signal = std::sync::Arc::new(QuitSignal::new());
        vm.share_quit_signal(signal.clone());
        vm.enter_busy();
        vm.eval_source("(progn (insert (make-string 20000 ?x)) (goto-char 1))").unwrap();
        let window = vm.selected_window_value().unwrap();
        assert!(signal.interrupt(), "a busy evaluator takes the press");
        crate::host::inspect_request();
        let shown = crate::prim::window_shown_elements(&mut vm, window, 1, 20001);
        // Each character delivered, plain ones in runs.
        let characters = |elements: Vec<crate::prim::Shown>| elements.iter().map(|e| match e.kind { crate::prim::ShownKind::Run { len, .. } => len, _ => 1 }).sum::<usize>();
        assert_eq!(shown.map(|(elements, ..)| characters(elements)).ok(), Some(20000));
        assert!(vm.mutator.quit.due(), "redisplay took the quit");
        assert!(!crate::host::inspect_pending(), "redisplay left the inspection unanswered");
        vm.mutator.native_quit = true;
        assert!(crate::prim::window_shown_elements(&mut vm, window, 1, 20001).is_err(), "a Lisp-called motion did not quit");
    }

    /// An inspection a loop answers inside a leaf a site runs with no
    /// activation shows the leaf's frame, and leaves nothing behind.
    #[test]
    fn an_inspection_inside_a_site_leaf_shows_its_frame() {
        let _turn = inspection();
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        vm.eval_source("(progn (insert (make-string 8000 ?x)) (put-text-property 1 8000 'display \"d\")
          (let ((i 1)) (while (< i 8000) (put-text-property i (1+ i) 'face (if (= 0 (% i 2)) 'bold 'italic)) (setq i (1+ i))))
          (defun walk-display () (next-single-char-property-change 1 'display)))").unwrap();
        let depth = vm.mutator.backtrace.frames.len();
        crate::host::inspect_request();
        vm.eval_source("(walk-display)").unwrap();
        assert!(!crate::host::inspect_pending(), "the walk left the inspection unanswered");
        let answer = crate::host::inspect_answer().expect("an answer");
        assert!(answer.contains(r#""fn":"next-single-char-property-change""#), "{answer}");
        assert_eq!((vm.mutator.backtrace.frames.len(), vm.mutator_rest.site_leaf), (depth, (0, 0)));
    }

    /// The matcher answers an inspection without a VM to record on: a search
    /// a leaf reaches records the leaf's frame first.
    #[test]
    fn an_inspection_inside_a_leafs_search_shows_its_frame() {
        let _turn = inspection();
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        vm.eval_source("(progn (setq font-encoding-alist '((\"[bc]\" . hit)))
          (setq long-name (make-string 300000 ?a))
          (defun font-of (name) (romacs--font-encoding name))
          ;; Settle the poll the string's allocation asked for: it would
          ;; answer the inspection at the call's first tick instead.
          (garbage-collect))").unwrap();
        let depth = vm.mutator.backtrace.frames.len();
        crate::host::inspect_enable(true);
        crate::host::inspect_request();
        let found = vm.eval_source("(font-of long-name)");
        crate::host::inspect_enable(false);
        assert!(found.is_ok());
        assert!(!crate::host::inspect_pending(), "the search left the inspection unanswered");
        let answer = crate::host::inspect_answer().expect("an answer");
        assert!(answer.contains(r#""fn":"romacs--font-encoding""#), "{answer}");
        assert_eq!((vm.mutator.backtrace.frames.len(), vm.mutator_rest.site_leaf), (depth, (0, 0)));
    }

    /// The store's writer has ended once the listener stops: its directory,
    /// removed then, as a test's private state is, stays removed.
    #[test]
    fn a_stopped_listener_writes_nothing_after() {
        let _turn = inspection();
        let root = std::env::temp_dir().join(format!("romacs-inspect-stop-{}", std::process::id()));
        let store = root.join("state/romacs/debug");
        for _ in 0..20 {
            std::fs::create_dir_all(&root).unwrap();
            crate::host::inspect_listen(root.to_str().unwrap(), store.to_str()).unwrap();
            crate::host::inspect_stop();
            std::fs::remove_dir_all(&root).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
            assert!(!root.exists(), "the store's writer made {} after the listener stopped", store.display());
        }
    }

    /// A stop finds the store's writer pruning a full store: the writer ends
    /// at its next file call rather than finish, and the store stays as the
    /// stop left it.
    #[test]
    fn a_stop_ends_a_long_prune_at_once() {
        use std::os::unix::fs::PermissionsExt;
        let _turn = inspection();
        let root = std::env::temp_dir().join(format!("romacs-inspect-prune-{}", std::process::id()));
        let store = root.join("debug");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700)).unwrap();
        for n in 0..20_000 { std::fs::write(store.join(format!("inspect-0-{n}.json")), "").unwrap(); }
        crate::host::inspect_listen(root.to_str().unwrap(), store.to_str()).unwrap();
        let generation = crate::host::inspect_generation();
        crate::host::inspect_publish(generation, "{}".into());
        let saved = store.join(format!("inspect-{}-{generation}.json", std::process::id()));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !saved.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(saved.exists(), "the snapshot was never saved");
        crate::host::inspect_stop();
        let count = || std::fs::read_dir(&store).unwrap().count();
        let left = count();
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(count(), left, "the writer pruned after the stop");
        assert!(left > 1_000, "the stop waited for the whole prune: {left} files left");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A native stretch that never polls, then Lisp that polls often: an
    /// inspection asked during the stretch is answered at the next poll, in
    /// the Lisp after it, while `stall_sample::current_native()` names the
    /// stuck primitive immediately (for both named calls and direct primitive
    /// objects via `funcall`).
    #[test]
    fn a_stall_sample_blames_the_loop_a_poll_would_miss() {
        if !crate::alone_tests::in_child() { return; }
        let _turn = inspection();
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        let probe_iters = 500u64;
        let t0 = std::time::Instant::now();
        vm.eval_source(&format!("(romacs-pbkdf2-hmac 'sha256 \"p\" \"s\" {probe_iters})")).unwrap();
        let probe_us = (t0.elapsed().as_micros() as u64).max(1);
        let iters = (probe_iters.saturating_mul(400_000) / probe_us).max(1_000);
        vm.eval_source(&format!("(progn
          (defun burn () (funcall (symbol-function 'romacs-pbkdf2-hmac) 'sha256 \"p\" \"s\" {iters}))
          (defun poll-often () (let ((i 0)) (while (< i 50000) (setq i (1+ i)))))
          (defun repro () (burn) (poll-often))
          (garbage-collect))")).unwrap();
        crate::host::inspect_target();
        crate::host::stall_sample_watch().unwrap();
        let sampler = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(80));
            let generation = crate::host::inspect_raise();
            let state = crate::host::stall_sample_state();
            let native = crate::stall_sample::current_native();
            (generation, state, native)
        });
        vm.eval_source("(repro)").unwrap();
        let (generation, state, native) = sampler.join().unwrap();
        crate::host::stall_sample_unwatch();
        let polled = crate::host::inspect_answer_since(generation).expect("the poll's answer");
        let polled: serde_json::Value = serde_json::from_str(&polled.json).unwrap();
        assert_eq!(polled["frames"][0]["fn"], "poll-often", "the poll blamed {polled}");
        assert_eq!(state.as_ref().map(|(c, _)| *c), Some('R'), "evaluator state was {state:?}");
        assert_eq!(native, Some("romacs-pbkdf2-hmac"), "direct sample blamed {native:?}");
    }

    /// A blocked evaluator thread reports state `S` and a kernel `wchan`.
    #[test]
    fn a_blocked_evaluator_reports_waiting_state() {
        let _turn = inspection();
        crate::host::stall_sample_watch().unwrap();
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let sampler = {
            let done = done.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(60));
                let state = crate::host::stall_sample_state();
                done.store(true, std::sync::atomic::Ordering::Release);
                state
            })
        };
        while !done.load(std::sync::atomic::Ordering::Acquire) {
            std::thread::sleep(std::time::Duration::from_millis(120));
        }
        let state = sampler.join().unwrap();
        crate::host::stall_sample_unwatch();
        assert!(matches!(state, Some(('S', _))), "expected state S, got {state:?}");
    }

    /// A `Step::Call` primitive (`romacs--write-region-body`) clears
    /// `ACTIVE_NATIVE` while its Lisp callback runs and restores its own
    /// primitive id while its resumed Rust continuation (`write_locked`) stalls.
    #[test]
    fn a_resumed_step_continuation_publishes_its_primitive() {
        use std::io::Read as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        if !crate::alone_tests::in_child() { return; }
        let _turn = inspection();
        let dir = std::env::temp_dir().join(format!("romacs-s1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("slow.fifo");
        rustix::fs::mknodat(rustix::fs::CWD, &fifo, rustix::fs::FileType::Fifo,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR, 0).unwrap();
        let reader_fd = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(&fifo).unwrap();
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        let flag = dir.join("in-lock");
        let saw_in_cb = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let saw_in_write = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (cb_s, wr_s, d_s, flag_s) = (saw_in_cb.clone(), saw_in_write.clone(), done.clone(), flag.clone());
        let worker = std::thread::spawn(move || {
            let mut reader = reader_fd;
            while !flag_s.exists() && !d_s.load(std::sync::atomic::Ordering::Acquire) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            for _ in 0..4 {
                cb_s.lock().unwrap().push(crate::stall_sample::current_native());
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            while flag_s.exists() && !d_s.load(std::sync::atomic::Ordering::Acquire) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            std::thread::sleep(std::time::Duration::from_millis(80));
            for _ in 0..6 {
                wr_s.lock().unwrap().push(crate::stall_sample::current_native());
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            let mut buf = [0u8; 8192];
            while !d_s.load(std::sync::atomic::Ordering::Acquire) {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
                }
            }
        });
        let form = format!(
            "(let ((write-region-inhibit-fsync t))
               (defun lock-file (_f)
                 (make-directory-internal {:?})
                 ;; Lisp, not `float-time' (a leaf that publishes itself
                 ;; while it runs), takes the callback's time.
                 (let ((end (+ (float-time) 0.12)))
                   (while (< (float-time) end) (let ((i 0)) (while (< i 2000) (setq i (1+ i))))))
                 (delete-directory-internal {:?})
                 nil)
               (defun unlock-file (_f) nil)
               (write-region (make-string 262144 ?x) nil {:?} nil 'quiet))",
            flag.to_str().unwrap(), flag.to_str().unwrap(), fifo.to_str().unwrap()
        );
        vm.eval_source(&form).unwrap();
        done.store(true, std::sync::atomic::Ordering::Release);
        worker.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let cb = saw_in_cb.lock().unwrap();
        let wr = saw_in_write.lock().unwrap();
        assert!(cb.contains(&None), "expected ACTIVE_NATIVE cleared during Lisp callback, saw {cb:?}");
        assert!(wr.contains(&Some("romacs--write-region-body")),
            "expected ACTIVE_NATIVE to blame romacs--write-region-body in resumed continuation, saw {wr:?}");
    }

    /// A display span's end is found past every other run inside it: the walk
    /// polls, for a motion that wants a quit and for an inspection.
    #[test]
    fn a_property_walk_over_many_runs_polls() {
        let _turn = inspection();
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        let signal = std::sync::Arc::new(QuitSignal::new());
        vm.share_quit_signal(signal.clone());
        vm.enter_busy();
        vm.eval_source("(progn (insert (make-string 8000 ?x)) (put-text-property 1 8000 'display \"d\")
          (let ((i 1)) (while (< i 8000) (put-text-property i (1+ i) 'face (if (= 0 (% i 2)) 'bold 'italic)) (setq i (1+ i)))))").unwrap();
        let (display, buffer) = (vm.intern("display"), vm.buffer_cell());
        let start = Value::integer(1).unwrap();
        crate::host::inspect_request();
        assert!(vm.next_single_char_property_change_values(start, display, buffer, Value::NIL).is_ok());
        assert!(!crate::host::inspect_pending(), "the walk left the inspection unanswered");
        assert!(signal.interrupt(), "a busy evaluator takes the press");
        vm.mutator.native_quit = true;
        assert!(vm.next_single_char_property_change_values(start, display, buffer, Value::NIL).is_err(), "the walk did not quit");
    }
}
