//! Lisp positions are one-based scalars; retained buffer state is byte-canonical.
use crate::{coordinates::*, data::Object, properties::{Key, Plist}, text::Text, *};
mod plan;
fn position(v: Value) -> Result<CharOffset> {
    usize::try_from(v.as_integer()?)
        .ok()
        .and_then(|n| n.checked_sub(1))
        .map(CharOffset)
        .ok_or_else(|| "index out of range".into())
}
#[cfg(test)]
mod model_tests {
    use super::*;

    #[test]
    fn named_temporary_buffer_dies_on_normal_error_and_throw_exits() {
        for source in [
            "(with-temp-buffer (setq escaped-temp (current-buffer)))",
            "(condition-case nil (with-temp-buffer (setq escaped-temp (current-buffer)) (error \"unwind\")) (error nil))",
            "(catch 'escape (with-temp-buffer (setq escaped-temp (current-buffer)) (throw 'escape 7)))",
        ] {
            let mut vm = Vm::new();
            vm.eval_source_raw(source).unwrap();
            let slot = vm.slot("escaped-temp");
            let buffer = vm.var(slot);
            assert!(!vm.buffer_state(buffer).unwrap().live, "{source}");
            assert!(vm.buffer_state(buffer).unwrap().name.is_none());
            assert!(vm.require_live_buffer(buffer).is_err());
            assert!(vm.named_buffer(" *temp*").is_none());
        }
    }

    /// What killing a buffer visits: its own Lisp locals, markers and
    /// overlays (GNU's local_var_alist and BUF_MARKERS), and the windows.
    /// Another buffer's size does not change it.
    fn kill_work(others: usize) -> (usize, usize, usize) {
        let mut vm = Vm::new();
        vm.eval_source_raw(&format!(r#"
          (setq big (get-buffer-create "big") kb-markers nil kb-overlays nil i 0)
          (set-buffer big)
          (insert (make-string {others} ?x))
          (while (< i {others})
            (set (make-local-variable (intern (format "kb-local-%d" i))) i)
            (setq kb-markers (cons (copy-marker (1+ i)) kb-markers))
            (setq kb-overlays (cons (make-overlay (1+ i) (1+ i)) kb-overlays))
            (setq i (1+ i)))"#)).unwrap();
        // Listed now, so what follows reaches the indices through allocation,
        // `set-marker', `move-overlay' and `make-local-variable'.
        vm.referrers();
        vm.local_slots(0);
        vm.eval_source_raw(r#"
          (setq tmp (get-buffer-create " tmp" t))
          (set-buffer tmp)
          (insert "xy")
          (set (make-local-variable 'kb-tmp) 1)
          (setq own (copy-marker 1) moved (car kb-markers) moved-overlay (car kb-overlays))
          (set-marker moved 2 tmp)
          (move-overlay moved-overlay 1 2 tmp)
          (set-buffer big)"#).unwrap();
        let slot = vm.slot("tmp");
        let tmp = vm.var(slot);
        let index = tmp.index(0).unwrap() - 1;
        let work = (vm.local_slots(index).len(), vm.buffer_referrers(index).len(), vm.referrers().windows.len());
        vm.eval_source_raw("(kill-buffer tmp)").unwrap();
        let checks = vm.eval_source_raw(r#"
          (list (marker-buffer own) (marker-buffer moved) (overlay-buffer moved-overlay)
                (local-variable-p 'kb-tmp tmp)
                (eq (marker-buffer (nth 1 kb-markers)) big) (eq (overlay-buffer (nth 1 kb-overlays)) big)
                (buffer-local-value 'kb-local-0 big))"#).unwrap();
        let checks = vm.list_values(checks).unwrap();
        assert_eq!(&checks[..4], &[Value::NIL; 4], "the killed buffer's markers, overlays and locals are released");
        assert_eq!(&checks[4..], &[Value::TRUE, Value::TRUE, Value::integer(0).unwrap()], "the other buffer's are untouched");
        work
    }

    #[test]
    fn killing_a_buffer_visits_its_own_state() {
        let small = kill_work(10);
        assert_eq!(small, kill_work(2000));
        // Its own local, and the `deactivate-mark' its edits made local.
        assert!(small.0 <= 2 && small.1 <= 3, "{small:?}");
    }

    /// After a collection, which keeps the referrers index and drops the
    /// local one for the local tables to list again, a kill still releases
    /// only the killed buffer's state.
    #[test]
    fn kill_after_collection_releases_own_state() {
        let mut vm = Vm::new();
        vm.eval_source_raw(r#"
          (setq a (get-buffer-create "a") b (get-buffer-create "b"))
          (set-buffer a) (insert "abc") (set (make-local-variable 'kb-x) 'a) (setq ma (copy-marker 2))
          (set-buffer b) (insert "abc") (set (make-local-variable 'kb-x) 'b) (setq mb (copy-marker 2))
          (garbage-collect)
          (kill-buffer b)"#).unwrap();
        let checks = vm.eval_source_raw("(list (marker-buffer mb) (local-variable-p 'kb-x b) (eq (marker-buffer ma) a) (buffer-local-value 'kb-x a))").unwrap();
        let a = vm.intern("a");
        assert_eq!(vm.list_values(checks).unwrap(), [Value::NIL, Value::NIL, Value::TRUE, a]);
    }

    /// The windows, and each buffer's markers and overlays that name it,
    /// sorted; the chains' members that left them are no part of it.
    fn referrers_meaning(vm: &Vm, referrers: &Referrers) -> (Vec<usize>, Vec<(usize, Vec<usize>)>) {
        let mut windows = referrers.windows.clone();
        windows.sort_unstable();
        let mut chains: Vec<(usize, Vec<usize>)> = referrers.chains.iter().map(|(&buffer, chain)| {
            let named = Value::reference(buffer + 1, 0);
            let mut members: Vec<usize> = chain.members.iter().copied().filter(|&i| match vm.objects.get(i) {
                Some(Object::Marker(m)) => m.buffer == named,
                Some(Object::Overlay(o)) => o.buffer == named,
                _ => false,
            }).collect();
            members.sort_unstable();
            members.dedup();
            (buffer, members)
        }).filter(|(_, members)| !members.is_empty()).collect();
        chains.sort_unstable();
        (windows, chains)
    }

    /// A window made, and one made and deleted, from the window primitives
    /// alone (`window_tests.rs`): a bare VM has no `window.el`.
    const KR_WINDOWS: &str = "
      (defun kr-window ()
        (let ((a (selected-window))) (set-window-new-pixel a 230) (split-window-internal a 230 nil 0.5)))
      (defun kr-window-dies ()
        (let* ((a (selected-window)) (b (kr-window)))
          (set-window-new-pixel (window-parent a) 460) (set-window-new-pixel a 460) (delete-window-internal b)))";

    /// The index VM kept is the one a walk of its heap lists now, and
    /// every entry names a live window, marker or overlay.
    fn assert_referrers_kept(vm: &Vm) {
        let kept = vm.referrers.as_ref().expect("the index survives the collection");
        let mut afresh = Referrers::default();
        for (i, object) in vm.objects.iter().enumerate() { afresh.list(i, object); }
        assert_eq!(referrers_meaning(vm, kept), referrers_meaning(vm, &afresh));
        for &i in &kept.windows { assert!(matches!(vm.objects.get(i), Some(Object::Window(_))), "window entry {i}"); }
        for &i in kept.chains.values().flat_map(|chain| &chain.members) {
            assert!(matches!(vm.objects.get(i), Some(Object::Marker(_) | Object::Overlay(_))), "chain entry {i}");
        }
    }

    /// A collection keeps the referrers index rather than dropping it for a
    /// walk of the heap: the windows, markers, overlays and buffers that
    /// died leave it, and what a compaction moved is found where it went.
    /// In place, as a minor and compacting, then with the slots it freed
    /// used again, and under stress collections, whose compactions put
    /// fillers below what moves.
    #[test]
    fn a_collection_keeps_the_referrers_index() {
        let collections: [fn(&mut Vm); 3] = [|vm| vm.collect(&mut []), |vm| assert!(vm.collect_minor(&[])), Vm::collect_compacting];
        for collect in collections {
            let mut vm = Vm::new();
            vm.eval_source_raw(KR_WINDOWS).unwrap();
            // Settled, so that a minor finds the objects below young.
            vm.collect(&mut []);
            vm.eval_source_raw(r#"
              (setq kr-garbage (make-list 50 nil))
              (dotimes (i 50) (setcar (nthcdr i kr-garbage) (make-string 3 ?x)))
              (setq kr (get-buffer-create "kr"))
              (set-buffer kr) (insert "abcdef")
              (copy-marker 2)
              (delete-overlay (make-overlay 1 3))
              (setq kr-marker (copy-marker 3) kr-overlay (make-overlay 2 4))
              (with-current-buffer (get-buffer-create "kr-dead") (insert "ab") (copy-marker 1) (make-overlay 1 2))
              (kill-buffer "kr-dead")
              (kr-window-dies)
              (setq kr-garbage nil)"#).unwrap();
            let before = vm.referrers().clone();
            collect(&mut vm);
            assert_referrers_kept(&vm);
            let after = vm.referrers.as_ref().unwrap();
            assert!(after.windows.len() < before.windows.len(), "a window died");
            let index = |vm: &mut Vm, name: &str| { let slot = vm.slot(name); vm.var(slot).index(0).unwrap() - 1 };
            let (kr, marker, overlay) = (index(&mut vm, "kr"), index(&mut vm, "kr-marker"), index(&mut vm, "kr-overlay"));
            let mut expected = vec![marker, overlay];
            expected.sort_unstable();
            assert_eq!(vm.buffer_referrers(kr), expected, "the dead marker and overlay left, the live ones are where they are");
            vm.eval_source_raw("(with-current-buffer kr (delete-region 1 5))").unwrap();
            let checks = vm.eval_source_raw("(list (marker-position kr-marker) (overlay-start kr-overlay) (overlay-end kr-overlay))").unwrap();
            assert_eq!(vm.list_values(checks).unwrap(), [Value::integer(1).unwrap(); 3]);
            // The freed slots, used again.
            vm.eval_source_raw(r#"
              (setq kr-again (list (copy-marker 2) (make-overlay 1 2) (kr-window)
                                   (with-current-buffer (get-buffer-create "kr-new") (copy-marker 1))))"#).unwrap();
            assert_referrers_kept(&vm);
            collect(&mut vm);
            assert_referrers_kept(&vm);
        }
        let mut vm = Vm::new();
        vm.eval_source_raw(KR_WINDOWS).unwrap();
        vm.referrers();
        vm.eval_source_raw(r#"
          (setq ks-a (get-buffer-create "ks-a") ks-b (get-buffer-create "ks-b") ks-kept nil)
          (with-current-buffer ks-a (insert "abcdef"))
          (with-current-buffer ks-b (insert "abcdef"))
          (defun ks-step (i)
            (let ((m (with-current-buffer ks-a (copy-marker 2))) (o (with-current-buffer ks-b (make-overlay 1 3))))
              (when (= (% i 3) 0) (set-marker m 3 ks-b))
              (when (= (% i 5) 0) (push m ks-kept) (push o ks-kept))
              (unless (memq o ks-kept) (delete-overlay o))
              (when (= (% i 50) 0) (kr-window-dies))))"#).unwrap();
        // A stress collection comes at an engine's entry: each step is one,
        // so collections land among the steps' markers, overlays and windows.
        vm.set_gc_stress(3);
        let before = vm.gc.stats.collections;
        for i in 0..200 { vm.eval_source_raw(&format!("(ks-step {i})")).unwrap(); }
        vm.set_gc_stress(0);
        assert!(vm.gc.stats.collections - before >= 50, "{} stress collections", vm.gc.stats.collections - before);
        assert_referrers_kept(&vm);
    }

    /// A marker that moved to another buffer, or left every buffer, and
    /// died leaves every chain a sweep finds it in, not only its last
    /// buffer's: no entry names a freed or cut slot, so a kill and a
    /// compaction after the sweep read only live objects. Without the
    /// verifying mode, whose sweep keeps the table's tail.
    #[test]
    fn a_sweep_drops_dead_markers_from_chains_they_left() {
        let mut vm = Vm::new();
        vm.eval_source_raw(r#"
          (setq sa (get-buffer-create "sa") sb (get-buffer-create "sb"))
          (with-current-buffer sa (insert "abcdef"))
          (with-current-buffer sb (insert "abcdef"))"#).unwrap();
        vm.referrers();
        vm.eval_source_raw("
          (let ((moved (with-current-buffer sa (copy-marker 2)))
                (detached (with-current-buffer sa (copy-marker 3))))
            (set-marker moved 2 sb)
            (set-marker detached nil))
          (dotimes (_ 100) (with-current-buffer sa (save-excursion (goto-char 4))))").unwrap();
        vm.collect(&mut []);
        let referrers = vm.referrers.as_ref().expect("the index survives the collection");
        for &i in referrers.chains.values().flat_map(|chain| &chain.members) {
            assert!(matches!(vm.objects.get(i), Some(Object::Marker(_) | Object::Overlay(_))), "entry {i} names a dead object");
        }
        vm.eval_source_raw("(kill-buffer sa)").unwrap();
        vm.collect_compacting();
        assert_eq!(vm.eval_source_raw("(buffer-live-p sb)").unwrap(), Value::TRUE);
    }

    /// `save-excursion` markers are listed in their buffer as they are made
    /// and die detached: collections between excursions keep the chain to
    /// what is live.
    #[test]
    fn excursions_between_collections_keep_chains_bounded() {
        let mut vm = Vm::new();
        vm.eval_source_raw(r#"(setq ex (get-buffer-create "ex")) (with-current-buffer ex (insert "abcdef"))"#).unwrap();
        vm.referrers();
        let slot = vm.slot("ex");
        let ex = vm.var(slot).index(0).unwrap() - 1;
        for _ in 0..20 {
            vm.eval_source_raw("(dotimes (_ 200) (with-current-buffer ex (save-excursion (goto-char 3))))").unwrap();
            vm.collect(&mut []);
        }
        let referrers = vm.referrers.as_ref().expect("the index survives the collections");
        let listed = referrers.chains.get(&ex).map_or(0, |c| c.members.len());
        assert!(listed < 64, "{listed}");
    }

    /// A marker moved back and forth between two buffers stays listed once
    /// per move only until its chain is pruned.
    #[test]
    fn moving_markers_keeps_chains_bounded() {
        let mut vm = Vm::new();
        vm.eval_source_raw(r#"
          (setq a (get-buffer-create "a") b (get-buffer-create "b") m (make-marker) i 0)
          (with-current-buffer a (insert "abc"))
          (with-current-buffer b (insert "abc"))"#).unwrap();
        vm.referrers();
        vm.eval_source_raw(r#"
          (while (< i 5000) (set-marker m 1 a) (set-marker m 1 b) (setq i (1+ i)))"#).unwrap();
        let slot = vm.slot("a");
        let a = vm.var(slot).index(0).unwrap() - 1;
        let listed = vm.referrers.as_ref().and_then(|r| r.chains.get(&a)).map_or(0, |c| c.members.len());
        assert!(listed < 128, "{listed}");
    }

    /// A marker that moved from a base buffer to its indirect buffer is in
    /// both chains; a deletion of the shared text records its adjustment once.
    #[test]
    fn family_marker_moved_between_buffers_is_adjusted_once() {
        let mut vm = Vm::new();
        vm.eval_source_raw(r#"
          (setq base (get-buffer-create "base"))
          (set-buffer base) (insert "abcdefgh")
          (setq ind (make-indirect-buffer base "ind"))"#).unwrap();
        vm.referrers();
        let entries = vm.eval_source_raw(r#"
          (setq m (copy-marker 4))
          (set-marker m 4 ind)
          (setq buffer-undo-list nil)
          (delete-region 2 6)
          (let ((n 0) (tail buffer-undo-list))
            (while tail (if (and (consp (car tail)) (eq (car (car tail)) m)) (setq n (1+ n))) (setq tail (cdr tail)))
            n)"#).unwrap();
        assert_eq!(entries, Value::integer(1).unwrap());
    }

    /// `substring' finds a multibyte string's positions from its cursors:
    /// slicing a string from start to end scans it about once, not once
    /// per slice, and each slice holds the characters asked for.
    #[test]
    fn substring_walks_multibyte_strings_once() {
        let mut vm = Vm::new();
        let ok = vm.eval_source_raw(r#"
          (setq s (apply #'string (let ((i 0) l) (while (< i 6000) (setq l (cons (aref [?é ?a ?字 4194303] (% i 4)) l) i (1+ i))) l))
                i 0 ok t)
          (while (< i 5990)
            (let ((piece (substring s i (+ i 10))) (k 0))
              (while (< k 10) (or (eq (aref piece k) (aref s (+ i k))) (setq ok nil)) (setq k (1+ k))))
            (setq i (+ i 10)))
          ok"#).unwrap();
        assert_eq!(ok, Value::TRUE);
        let slot = vm.slot("s");
        let Some(Object::String(s) | Object::RawString(s)) = vm.object_if(vm.var(slot)) else { panic!("string") };
        let scanned = s.scanned.get();
        assert!(scanned > 0 && scanned < 4 * 6000, "{scanned}");
    }

    /// The current buffer's fresh resolutions and the character
    /// conversions SOURCE costs, run in a multibyte buffer already current.
    fn resolutions_and_conversions(vm: &mut Vm, source: &str) -> (usize, usize) {
        let (resolved, converted) = (vm.test_stats.buffer_resolutions, crate::text::char_conversions());
        vm.eval_source_raw(source).unwrap();
        (vm.test_stats.buffer_resolutions - resolved, crate::text::char_conversions() - converted)
    }

    /// `eobp` and `bobp` compare point with the accessible bounds, and a
    /// character loop finds the current buffer once, not per call: the
    /// buffer is resolved once per value of its slot, and resolved again
    /// after a kill or a collection.
    #[test]
    fn point_primitives_resolve_the_current_buffer_once() {
        let mut vm = Vm::new();
        vm.eval_source_raw("(set-buffer (get-buffer-create \"once\")) (insert (make-string 400 ?é)) (goto-char 200) (eobp)").unwrap();
        let (resolved, converted) = resolutions_and_conversions(&mut vm, "(dotimes (_ 200) (eobp) (bobp))");
        assert_eq!((resolved, converted), (0, 0), "eobp and bobp");
        let (resolved, _) = resolutions_and_conversions(&mut vm,
            "(goto-char (point-min)) (while (not (eobp)) (char-after) (forward-char 1))");
        assert_eq!(resolved, 0, "a char-after and forward-char loop over 400 characters");
        let (resolved, _) = resolutions_and_conversions(&mut vm,
            "(with-temp-buffer (insert \"x\") (eobp) (eobp)) (eobp) (eobp)");
        assert!(resolved <= 4, "one resolution per buffer made current, not per call: {resolved}");
        vm.collect(&mut []);
        // The point reads read the buffer cell in place (`crate::point_reads`).
        let (resolved, _) = resolutions_and_conversions(&mut vm, "(line-end-position) (line-end-position)");
        assert_eq!(resolved, 1, "a collection may move the buffer: resolved again, once");
        let killed = vm.eval_source("(let ((k (current-buffer))) (kill-buffer k) (list (buffer-live-p (current-buffer)) (eq (current-buffer) k) (eobp)))")
            .and_then(crate::Local::display);
        assert_eq!(killed.as_deref(), Ok("(t nil t)"), "killing the current buffer makes another current");
    }

    #[test]
    fn killed_buffer_loses_its_locals() {
        let mut vm = Vm::new();
        vm.eval_source_raw("(setq lifecycle-buffer (get-buffer-create \"locals-cleanup\" t)) (with-current-buffer lifecycle-buffer (set (make-local-variable 'lifecycle-local) 9))").unwrap();
        let buffer_slot = vm.slot("lifecycle-buffer");
        let index = vm.var(buffer_slot).index(0).unwrap() - 1;
        let variable = vm.slot("lifecycle-local");
        assert_eq!(vm.local_slots(index), [variable], "the buffer holds its local");
        vm.eval_source_raw("(kill-buffer lifecycle-buffer)").unwrap();
        assert!(vm.local_slots(index).is_empty(), "and drops it when killed");
    }

    #[test]
    fn buffer_identity_and_ticks_survive_representation_changes_and_collection() {
        let mut vm = Vm::new();
        let buffer = vm.create_named_buffer("model-test", false).unwrap();
        vm.set_buffer_cell(buffer);
        vm.eval_source_raw("(insert \"abc\") (put-text-property 1 2 'model-property t)").unwrap();
        let buffer = vm.buffer_cell();
        assert_eq!((vm.buffer_state(buffer).unwrap().modiff, vm.buffer_state(buffer).unwrap().chars_modiff), (4, 3));
        vm.convert_buffer_utf8(false).unwrap();
        vm.collect(&mut []);
        let buffer = vm.buffer_cell();
        let state = vm.buffer_state(buffer).unwrap();
        assert_eq!(state.name.as_deref(), Some("model-test"));
        assert_eq!((state.modiff, state.chars_modiff), (4, 3));
        assert!(state.live && state.modified());
        vm.convert_buffer_utf8(true).unwrap();
        assert_eq!(vm.named_buffer("model-test"), Some(vm.buffer_cell()));
    }
}

/// GNU buffer names are Lisp strings, raw bytes included; the model keys
/// buffers by a Rust string, so a raw-byte character of byte B stands in a
/// name as the character U+10FF00+B, which no real name uses
/// (ledger/divergences VM2-BUFNAME-RAW1). `buffer_name_text` and
/// `buffer_name_value` convert at the Lisp boundary; `buffer_name_shown`
/// gives the text GNU shows for it (`\NNN`).
const RAW_NAME_BASE: u32 = 0x10ff00;

/// F of the key text of the slot registering the buffer named NAME,
/// `#:vm2-buffer:NAME`, built in one string the thread reuses (F may build
/// another).
fn with_buffer_key<R>(name: &str, f: impl FnOnce(&str) -> R) -> R {
    thread_local! { static KEY: std::cell::Cell<String> = const { std::cell::Cell::new(String::new()) }; }
    let mut key = KEY.take();
    key.clear();
    key.push_str("#:vm2-buffer:");
    key.push_str(name);
    let result = f(&key);
    KEY.set(key);
    result
}

pub(crate) fn buffer_name_from_view(view: &lstring::StrView<'_>) -> String {
    if let Some(text) = view.as_str() {
        return text.to_owned();
    }
    view.chars().map(|code| {
        let raw = if code > lstring::MAX_5_BYTE_CHAR { Some(code - lstring::BYTE8_OFFSET) }
            else if !view.is_multibyte() && code >= 0x80 { Some(code) } else { None };
        match raw {
            Some(byte) => char::from_u32(RAW_NAME_BASE + byte).expect("raw name placeholder"),
            None => char::from_u32(code).unwrap_or('\u{fffd}'),
        }
    }).collect()
}

/// Whether NAME holds a raw-byte placeholder.
fn buffer_name_has_raw(name: &str) -> bool {
    name.chars().any(|c| u32::from(c) >= RAW_NAME_BASE + 0x80)
}

/// A model name character in Lisp's character space.
pub(crate) fn buffer_name_code(c: char) -> u32 {
    let code = u32::from(c);
    if code >= RAW_NAME_BASE + 0x80 { code - RAW_NAME_BASE + lstring::BYTE8_OFFSET } else { code }
}

/// NAME encoded for a matcher that reads GNU internal bytes.
pub(crate) fn buffer_name_bytes(name: &str) -> std::borrow::Cow<'_, [u8]> {
    if !buffer_name_has_raw(name) {
        return std::borrow::Cow::Borrowed(name.as_bytes());
    }
    let mut bytes = Vec::with_capacity(name.len());
    for code in name.chars().map(buffer_name_code) {
        let mut encoded = [0; 5];
        let n = lstring::char_string(code, &mut encoded);
        bytes.extend_from_slice(&encoded[..n]);
    }
    std::borrow::Cow::Owned(bytes)
}

/// A buffer name ready to enter Lisp's heap.
pub(crate) fn buffer_name_object(name: &str) -> Object {
    match buffer_name_bytes(name) {
        std::borrow::Cow::Borrowed(_) => Object::String(Box::new(data::LispString::new(name))),
        std::borrow::Cow::Owned(bytes) => data::string_object(data::LispString::from_bytes(bytes, true)),
    }
}

/// The text GNU displays for the name: a raw byte as `\NNN`.
pub(crate) fn buffer_name_shown(name: &str) -> std::borrow::Cow<'_, str> {
    if !buffer_name_has_raw(name) {
        return std::borrow::Cow::Borrowed(name);
    }
    std::borrow::Cow::Owned(name.chars().map(|c| match u32::from(c) {
        code if code >= RAW_NAME_BASE + 0x80 => format!("\\{:03o}", code - RAW_NAME_BASE),
        _ => c.to_string(),
    }).collect())
}

/// The properties of a unibyte string of OCTETS copied INTO at BASE for
/// its multibyte form (`octets_to_multibyte`): each byte above 127 grows
/// to a two-byte raw character, and the runs stretch with it.
pub(crate) fn widened_properties(
    from: &data::StringProperties,
    octets: &[u8],
    base: usize,
    into: &mut data::StringProperties,
) {
    let _ = widened_properties_polled(from, octets, base, into, widened_widths(|| false));
}

/// Count widened octets with a shared budget across property runs and parts.
pub(crate) fn widened_widths(mut stopped: impl FnMut() -> bool)
    -> impl FnMut(&[u8]) -> std::result::Result<usize, crate::quit::Stopped> {
    let mut left = crate::quit::KERNEL_CHUNK;
    let mut steps = crate::quit::Steps::default();
    move |mut octets| {
        if steps.tick() && stopped() { return Err(crate::quit::Stopped); }
        let mut width = octets.len();
        while !octets.is_empty() {
            if left == 0 {
                if stopped() { return Err(crate::quit::Stopped); }
                left = crate::quit::KERNEL_CHUNK;
            }
            let count = left.min(octets.len());
            let (chunk, rest) = octets.split_at(count);
            width += chunk.iter().filter(|&&byte| byte >= 128).count();
            left -= count;
            octets = rest;
        }
        Ok(width)
    }
}

/// The destination may be partial if WIDTH stops with a quit pending.
pub(crate) fn widened_properties_polled(
    from: &data::StringProperties,
    octets: &[u8],
    base: usize,
    into: &mut data::StringProperties,
    mut width: impl FnMut(&[u8]) -> std::result::Result<usize, crate::quit::Stopped>,
) -> std::result::Result<(), crate::quit::Stopped> {
    if from.is_empty() {
        return Ok(());
    }
    let mut out = Vec::new();
    for (range, set) in from.runs().iter(0..octets.len()) {
        let len = width(&octets[range])?;
        if len > 0 {
            out.push((len, set.clone()));
        }
    }
    into.append_runs_at(base, romacs_store::Runs::from_runs(out), from.has_uninterned_key());
    Ok(())
}

/// The objects that name a buffer, by index in `objects` (`Vm::referrers`).
#[derive(Clone, Default, romacs_snapshot::Snapshot)]
pub(crate) struct Referrers {
    /// Every window.
    pub(crate) windows: Vec<usize>,
    /// Each buffer's markers and overlays, by the buffer's index: GNU's
    /// BUF_MARKERS and overlay tree.
    chains: HashMap<usize, Chain>,
}
/// One buffer's markers and overlays. A member may since have moved to
/// another buffer or died, or be listed again after it came back.
#[derive(Clone, Default, romacs_snapshot::Snapshot)]
pub(crate) struct Chain {
    members: Vec<usize>,
    /// The length when members that left were last dropped.
    pruned: usize,
}
impl Referrers {
    /// Note OBJECT, at index I, if it names a buffer.
    pub(crate) fn list(&mut self, i: usize, object: &Object) {
        match object {
            Object::Window(_) => self.windows.push(i),
            Object::Marker(m) => { self.attach(m.buffer, i); }
            Object::Overlay(o) => { self.attach(o.buffer, i); }
            _ => {}
        }
    }
    /// List the object at index I in BUFFER's chain, returned.
    fn attach(&mut self, buffer: Value, i: usize) -> Option<&mut Chain> {
        let chain = self.chains.entry(chain_key(buffer)?).or_default();
        chain.members.push(i);
        Some(chain)
    }
    /// After a collection that moved the heap: each entry at the index TO
    /// gives it, or gone with what died (None).
    pub(crate) fn forward(&mut self, to: impl Fn(usize) -> Option<usize>) {
        self.windows = self.windows.iter().filter_map(|&i| to(i)).collect();
        self.chains = std::mem::take(&mut self.chains).into_iter().filter_map(|(buffer, mut chain)| {
            chain.members = chain.members.iter().filter_map(|&i| to(i)).collect();
            chain.pruned = chain.pruned.min(chain.members.len());
            Some((to(buffer)?, chain))
        }).collect();
    }
    /// After a sweep in place, which frees DEAD in OBJECTS and moves
    /// nothing: every list drops the dead windows, markers, overlays and
    /// buffers, read before they are freed. A dead marker may be in chains
    /// it left, or have left every buffer, so all of them are walked: the
    /// index's size, not the heap's.
    pub(crate) fn forget(&mut self, dead: &[u32], objects: &table::Table<Object>) {
        let gone: HashSet<usize> = dead.iter().map(|&i| i as usize).filter(|&i| matches!(&objects[i],
            Object::Window(_) | Object::Marker(_) | Object::Overlay(_) | Object::Buffer(_) | Object::ByteBuffer(_))).collect();
        if !gone.is_empty() { self.forward(|i| (!gone.contains(&i)).then_some(i)); }
    }
}

/// The key of BUFFER's chain: its index in `objects`, or None for nil.
fn chain_key(buffer: Value) -> Option<usize> {
    buffer.index_if(0)?.checked_sub(1)
}

impl Vm {
    /// ENCODE_FILE under a UTF-8 `file-name-coding-system': the host bytes
    /// of the file name VALUE (a raw-byte character as its byte), or None
    /// for another object.
    pub(crate) fn file_name_bytes(&self, value: Value) -> Option<Vec<u8>> {
        let view = self.str_view(value)?;
        if !view.is_multibyte() || view.as_str().is_some() {
            return Some(view.bytes().to_vec());
        }
        let mut out = Vec::with_capacity(view.bytes().len());
        for code in view.chars() {
            if code > lstring::MAX_5_BYTE_CHAR {
                out.push((code - lstring::BYTE8_OFFSET) as u8);
            } else {
                let mut encoded = [0; 5];
                let n = lstring::char_string(code, &mut encoded);
                out.extend_from_slice(&encoded[..n]);
            }
        }
        Some(out)
    }
    /// The Lisp string of the buffer name NAME.
    pub(crate) fn buffer_name_value(&mut self, name: &str) -> Value {
        self.allocate_object(buffer_name_object(name))
    }
    /// buffer-name: the one string BUFFER keeps as its name, as GNU's
    /// BVAR (name) is, or nil once killed. It is made when the buffer holds
    /// none, or holds one that no longer spells the name: another buffer's,
    /// copied with its store (an indirect buffer's), or one since changed.
    pub(crate) fn buffer_name_of(&mut self, buffer: Value) -> Result<Value> {
        let index = buffer.index(0)? - 1;
        let (name, kept) = match self.object(buffer)? {
            Object::Buffer(b) => (b.state.name.as_deref(), b.per_buffer.name_string()),
            Object::ByteBuffer(b) => (b.state.name.as_deref(), b.per_buffer.name_string()),
            _ => return Err("buffer required".into()),
        };
        let Some(name) = name else { return Ok(Value::NIL) };
        if let Some(kept) = kept && self.str_view(kept).is_some_and(|view| view.bytes == &*buffer_name_bytes(name)) {
            return Ok(kept);
        }
        let name = name.to_owned();
        let made = self.buffer_name_value(&name);
        if let Some(store) = self.per_buffer_mut(index) { store.set_name_string(made); }
        Ok(made)
    }
    /// The model's name for the Lisp string VALUE, or None for another
    /// object.
    pub(crate) fn buffer_name_text(&self, value: Value) -> Option<String> {
        self.str_view(value).map(|view| buffer_name_from_view(&view))
    }
    pub(crate) fn buffer_state(&self, value: Value) -> Result<&bytes::BufferState> {
        Ok(self.text(value)?.state())
    }
    pub(crate) fn buffer_state_mut(&mut self, value: Value) -> Result<&mut bytes::BufferState> {
        match self.objects.get_entry_mut(value.index(0)?.checked_sub(1).ok_or("buffer required")?).ok_or("buffer required")? {
            Object::Buffer(b) => Ok(&mut b.state),
            Object::ByteBuffer(b) => Ok(&mut b.state),
            _ => Err("buffer required".into()),
        }
    }
    /// The published owner identity, as read by the display.
    pub(super) fn busy_buffer_id(&self, buffer: Value) -> Option<u64> {
        let id = self.buffer_state(buffer).ok()?.display_id;
        (id != 0).then_some(id)
    }

    /// Whether the buffer with busy id ID (`buffer_id_at`) is live.
    pub(super) fn buffer_with_id_live(&self, id: u64) -> bool {
        self.buffer_order().into_iter().any(|buffer| self.buffer_state(buffer).is_ok_and(|state| state.live && state.display_id == id))
    }

    /// Publish an identity on the first parked turn in BUFFER.
    pub(super) fn assign_busy_buffer_id(&mut self, buffer: Value) -> Option<u64> {
        self.buffer_id_at(buffer.index(0).ok()?.checked_sub(1)?)
    }

    /// The buffer at INDEX's published identity, assigned on first use:
    /// stable across moving collections.
    pub(super) fn buffer_id_at(&mut self, index: usize) -> Option<u64> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let state = match self.objects.get_entry_mut(index)? {
            Object::Buffer(b) => &mut b.state,
            Object::ByteBuffer(b) => &mut b.state,
            _ => return None,
        };
        if state.display_id == 0 { state.display_id = NEXT.fetch_add(1, Ordering::Relaxed); }
        Some(state.display_id)
    }

    /// BUFFER's point as a character position, multibyte or unibyte.
    pub(crate) fn buffer_point_position(&self, buffer: Value) -> Result<i64> {
        self.text(buffer)?.pt()
    }
    pub(crate) fn require_live_buffer(&self, value: Value) -> Result<()> {
        if self.buffer_state(value)?.live { Ok(()) }
        else { Err("Selecting deleted buffer".into()) }
    }
    /// The slot registering the buffer named NAME (`#:vm2-buffer:NAME`),
    /// None when no buffer was ever named so: a lookup makes nothing.
    pub(crate) fn buffer_name_slot(&self, name: &str) -> Option<usize> {
        with_buffer_key(name, |key| self.names.get(key).copied())
    }
    /// The slot registering the buffer named NAME, made if need be.
    pub(crate) fn buffer_name_slot_made(&mut self, name: &str) -> usize {
        with_buffer_key(name, |key| self.slot(key))
    }
    /// The live buffer named NAME. A lookup makes nothing, as GNU's: a name
    /// no buffer ever had has no slot, and answers None.
    pub(crate) fn named_buffer(&mut self, name: &str) -> Option<Value> {
        let slot = self.buffer_name_slot(name)?;
        self.buffer_at(slot)
    }
    /// The live buffer SLOT registers under its name.
    fn buffer_at(&self, slot: usize) -> Option<Value> {
        let value = self.var(slot);
        let state = match self.object_if(value)? {
            Object::Buffer(b) => &b.state,
            Object::ByteBuffer(b) => &b.state,
            _ => return None,
        };
        (state.live && state.name_slot == Some(slot)).then_some(value)
    }
    /// Fget_buffer_create: the live buffer named NAME, else a new empty
    /// one so named, and whether it is new; the name is looked up once.
    pub(crate) fn get_or_make_buffer(&mut self, name: String) -> Result<(Value, bool)> {
        if name.is_empty() { return Err("empty buffer name".into()); }
        let slot = self.buffer_name_slot_made(&name);
        if let Some(value) = self.buffer_at(slot) { return Ok((value, false)); }
        Ok((self.register_buffer(Text::empty().into(), name, slot)?, true))
    }
    pub(crate) fn create_named_buffer(&mut self, name: &str, unique: bool) -> Result<Value> {
        let mut actual = name.to_owned();
        let mut suffix = 2;
        while let Some(value) = self.named_buffer(&actual) {
            if !unique { return Ok(value); }
            actual = format!("{name}<{suffix}>");
            suffix += 1;
        }
        self.make_buffer(actual)
    }
    /// A new empty buffer named NAME, which no live buffer has.
    fn make_buffer(&mut self, name: String) -> Result<Value> {
        if name.is_empty() { return Err("empty buffer name".into()); }
        let slot = self.buffer_name_slot_made(&name);
        self.register_buffer(Text::empty().into(), name, slot)
    }
    /// A new live buffer of BUFFER's storage named NAME, which no live
    /// buffer has, registered at SLOT (`buffer_name_slot_made`): standard
    /// case tables, the current buffer's directory, at the end of the
    /// buffer list.
    pub(crate) fn register_buffer(&mut self, mut buffer: crate::annotations::AnnotatedBuffer, name: String, slot: usize) -> Result<Value> {
        let space = name.starts_with(' ');
        buffer.state.name = Some(name);
        buffer.state.name_slot = Some(slot);
        buffer.case_tables = self.buffer_standard_case_roots()?;
        let indirect = buffer.base != Value::NIL;
        let directory = self.inherited_directory();
        let value = self.allocate_object(Object::Buffer(Box::new(buffer)));
        self.set_directory_of(value.index(0)? - 1, directory);
        self.set_var(slot, value);
        // Fget_buffer_create: no undo for buffers whose names start with a
        // space. An indirect buffer shares its base's (Bug#18180).
        if !indirect {
            let undo = if space { Value::TRUE } else { Value::NIL };
            self.set_undo_list_of(value.index(0)? - 1, undo);
        }
        let node = self.buffer_order.push_back(value);
        self.buffer_state_mut(value)?.order_node = Some(node);
        Ok(value)
    }
    /// GNU's Vbuffer_alist order (buffer_order.rs), copied out for a reader
    /// that walks it whole.
    pub(crate) fn buffer_order(&self) -> Vec<Value> {
        self.buffer_order.iter().collect()
    }
    /// *scratch* exists from startup in GNU; VM2 makes it on first use, so
    /// until it has been made once, its name counts as taken.
    pub(crate) fn scratch_unmade(&self) -> bool {
        !self.names.contains_key("#:vm2-buffer:*scratch*")
    }
    /// Frename_buffer's renaming: BUFFER (live) is now NAME, keeping its
    /// place in the buffer list.
    /// BUFFER takes NAME; STRING, unless nil, is the string `buffer-name`
    /// then gives (`buffer_name_of`), as Frename_buffer keeps its own.
    pub(crate) fn rename_buffer_model(&mut self, buffer: Value, name: &str, string: Value) -> Result<()> {
        let old = self.buffer_state(buffer)?.name.clone().ok_or("buffer has no name")?;
        let old_slot = self.buffer_name_slot_made(&old);
        if self.var(old_slot) == buffer { self.set_var(old_slot, Value::UNBOUND); }
        let slot = self.buffer_name_slot_made(name);
        self.set_var(slot, buffer);
        let state = self.buffer_state_mut(buffer)?;
        state.name = Some(name.to_owned());
        state.name_slot = Some(slot);
        if string != Value::NIL && let Some(store) = self.per_buffer_mut(buffer.index(0)? - 1) {
            store.set_name_string(string);
        }
        self.display_state.version += 1;
        Ok(())
    }
    /// buffer.c record_buffer's list: BUFFER, when in it, first.
    pub(crate) fn record_buffer_model(&mut self, buffer: Value) {
        if let Some(node) = self.order_node(buffer) { self.buffer_order.move_to_front(node); }
    }
    /// Fbury_buffer_internal: BUFFER, when in the buffer list, moves to its
    /// end. A killed buffer is in no list and stays out (GNU's own crashes).
    pub(crate) fn bury_buffer_model(&mut self, buffer: Value) {
        if let Some(node) = self.order_node(buffer) { self.buffer_order.move_to_back(node); }
    }
    /// The buffers LEAD, in their order and each once, move to the front of
    /// the buffer list, ahead of the rest in theirs; one not in it is skipped.
    pub(crate) fn lead_buffer_order(&mut self, lead: &[Value]) {
        let mut seen = std::collections::HashSet::new();
        let leaders: Vec<u32> = lead.iter().filter(|b| seen.insert(b.0)).filter_map(|&b| self.order_node(b)).collect();
        for &node in leaders.iter().rev() { self.buffer_order.move_to_front(node); }
    }
    /// BUFFER leaves the buffer list (its kill).
    pub(crate) fn unlist_buffer(&mut self, buffer: Value) {
        if let Ok(state) = self.buffer_state_mut(buffer) && let Some(node) = state.order_node.take() {
            self.buffer_order.release(node);
        }
    }
    pub(crate) fn order_node(&self, buffer: Value) -> Option<u32> {
        self.buffer_state(buffer).ok().and_then(|s| s.order_node)
    }
    /// buffer.c other_buffer_safely, the last defence of Fkill_buffer once
    /// `replace-buffer-in-windows' and `other-buffer' (`kill-buffer''s
    /// phases, prims/buffer_lifecycle.rs) have had their say: the first buffer in
    /// ORDER other than BUFFER that is live, not hidden and not the
    /// minibuffer's, a text buffer when a window will SHOW it, else a new
    /// *scratch*.
    fn other_buffer_safely(&mut self, order: &[Value], buffer: Value, show: bool) -> Result<Value> {
        let found = order.iter().copied().find(|&candidate| {
            candidate != buffer
                && (!show || matches!(self.object_if(candidate), Some(Object::Buffer(_))))
                && self.buffer_state(candidate).is_ok_and(|state| {
                    state.live && state.name.as_deref().is_some_and(|n| !n.starts_with(' '))
                })
                && self.minibuffer_window_buffer() != Some(candidate)
        });
        found.map(Ok).unwrap_or_else(|| self.create_named_buffer("*scratch*", true))
    }
    /// The heap's windows and each buffer's markers and overlays
    /// (`Vm::referrers`), listed by one walk of the heap when unknown.
    pub(crate) fn referrers(&mut self) -> &Referrers {
        let objects = &self.objects;
        self.referrers.get_or_insert_with(|| {
            let mut referrers = Referrers::default();
            for (i, object) in objects.iter().enumerate() { referrers.list(i, object); }
            referrers
        })
    }
    /// The chain of the buffer at object INDEX as it stands, members that
    /// left it and repeats included, once `referrers` has made the chains.
    pub(crate) fn referrer_chain(&self, index: usize) -> &[usize] {
        self.referrers.as_ref().and_then(|r| r.chains.get(&index)).map_or(&[], |c| &c.members)
    }
    /// The markers and overlays the buffer at object INDEX may hold, each
    /// once, in heap order.
    pub(crate) fn buffer_referrers(&mut self, index: usize) -> Vec<usize> {
        let mut members = self.referrers().chains.get(&index).map(|c| c.members.clone()).unwrap_or_default();
        members.sort_unstable();
        members.dedup();
        members
    }
    /// The marker or overlay at object INDEX is now in BUFFER. A chain twice
    /// as long as when it was last pruned drops the members that left it,
    /// so moving markers between buffers keeps it bounded.
    pub(crate) fn note_referrer(&mut self, buffer: Value, index: usize) {
        let (Some(referrers), objects) = (&mut self.referrers, &self.objects) else { return };
        let Some(chain) = referrers.attach(buffer, index) else { return };
        if chain.members.len() < 2 * chain.pruned.max(32) { return; }
        chain.members.retain(|&i| match objects.get(i) {
            Some(Object::Marker(m)) => m.buffer == buffer,
            Some(Object::Overlay(o)) => o.buffer == buffer,
            _ => false,
        });
        chain.members.sort_unstable();
        chain.members.dedup();
        chain.pruned = chain.members.len();
    }
    /// The slots of the variables the buffer at object INDEX has a Lisp
    /// local of, in slot order: its own store's. The tests' view of it;
    /// `Vm::held_local_slots` reads the store directly.
    #[cfg(test)]
    pub(crate) fn local_slots(&self, index: usize) -> Vec<usize> {
        self.per_buffer(index).map_or_else(Vec::new, |b| b.locals().iter().filter_map(|(symbol, _)| symbol.index_if(7).map(|i| i - 1)).collect())
    }
    /// The slots of the variables the buffer at object INDEX holds a local
    /// value of, in slot order: the always local
    /// `enable-multibyte-characters', its Lisp locals and the per-buffer
    /// built-ins it set. What it holds, not a lookup per built-in: one pass
    /// over its stored per-buffer values into one vector, and a name lookup
    /// and a sort for each of the K it holds.
    pub(crate) fn held_local_slots(&self, index: usize) -> Vec<usize> {
        let mut slots = Vec::with_capacity(8);
        slots.push(self.known_captured(Known::EnableMultibyteCharacters));
        if let Some(b) = self.per_buffer(index) {
            slots.extend(b.locals().iter().filter_map(|(symbol, _)| symbol.index_if(7).map(|i| i - 1)));
            slots.extend(b.set_indices().filter(|&i| !self.per_buffer_always_local(i as u16)).filter_map(|i| self.per_buffer_slot(i)));
        }
        slots.sort_unstable();
        slots.dedup();
        slots
    }
    /// The slots of the variables the buffer at object INDEX has a local
    /// binding of, in slot order: what it holds (`Vm::held_local_slots`) and
    /// the per-buffer built-ins local in every buffer.
    pub(crate) fn local_candidates(&mut self, index: usize) -> Vec<usize> {
        let mut slots = self.held_local_slots(index);
        slots.extend(crate::forwarded::always_local_indices().filter_map(|i| self.per_buffer_slot(i)));
        slots.sort_unstable();
        slots.dedup();
        slots
    }
    pub(crate) fn kill_buffer_model(&mut self, value: Value) -> Result<()> {
        if !self.buffer_state(value)?.live || self.minibuffer_window_buffer() == Some(value) { return Ok(()); }
        self.kill_indirect_buffers(value)?;
        // A live buffer is registered under its name alone (rename_buffer_model).
        if let Some(slot) = self.buffer_state(value)?.name_slot
            && self.var(slot) == value
        {
            self.set_var(slot, Value::UNBOUND);
        }
        self.unlist_buffer(value);
        let index = value.index(0)? - 1;
        let windows: Vec<Value> = self.referrers().windows.clone().into_iter().filter_map(|i| {
            match &self.objects[i] {
                Object::Window(w) if w.buffer == value => Some(Value::reference(i + 1, 0)),
                _ => None,
            }
        }).collect();
        if self.buffer_cell() == value || !windows.is_empty() {
            let order = self.buffer_order();
            let replacement = self.other_buffer_safely(&order, value, !windows.is_empty())?;
            let point = Value::integer(self.text(replacement)?.pt()?)?;
            for window in windows {
                let (pt, start) = (self.window(window)?.point, self.window(window)?.start);
                self.set_marker_object(pt, point, replacement)?;
                self.set_marker_object(start, Value::integer(1)?, replacement)?;
                self.show_in_window(window, replacement)?;
                let w = self.window_mut(window)?;
                // replace_buffer_in_windows_safely undedicates the window.
                w.dedicated = Value::NIL;
                w.end_distance = 0;
                w.end_valid = false;
                w.vscroll_px = 0;
            }
            if self.buffer_cell() == value {
                self.set_buffer_cell(replacement);
            }
        }
        // A killed buffer's markers keep where they were, as charpos does:
        // read now, while their anchors stand.
        let mut last_positions = std::collections::HashMap::new();
        for i in self.buffer_referrers(index) {
            if matches!(&self.objects[i], Object::Marker(m) if m.buffer == value)
                && let Some(position) = self.marker_position_value(Value::reference(i + 1, 0))?.integer_value() {
                last_positions.insert(i, position);
            }
        }
        self.leave_base(value)?;
        for i in self.buffer_referrers(index) {
            match self.objects.entry_mut(i) {
                Object::Marker(m) if m.buffer == value => {
                    m.buffer = Value::NIL;
                    m.anchor = None;
                    if let Some(&position) = last_positions.get(&i) { m.last_position = position; }
                }
                Object::Overlay(o) if o.buffer == value => {
                    o.buffer = Value::NIL; o.id = None;
                }
                _ => {}
            }
        }
        if let Some(referrers) = &mut self.referrers { referrers.chains.remove(&index); }
        // GNU kill-buffer resets ordinary locals but retains the visited filename.
        // Reuse the native per-buffer storage without retaining other locals:
        // the buffer's own Lisp locals go with it, and no other's are touched.
        let fields = match self.object(value)? {
            Object::Buffer(b) => &b.per_buffer,
            Object::ByteBuffer(b) => &b.per_buffer,
            _ => unreachable!(),
        };
        let kept = &crate::forwarded::LIFECYCLE_PLACES[1..];
        let has_filename = kept.iter().any(|&i| fields.get(i).is_some_and(|v| v != Value::NIL));
        let mut retained = if has_filename { fields.clone() } else { Default::default() };
        retained.retain_locals(kept);
        self.mutator.resolved_buffer = None;
        match self.objects.entry_mut(index) {
            Object::ByteBuffer(b) => {
                let mut state = b.state.clone();
                // HOST(pure): the buffer's own state, not a process
                state.kill();
                **b = bytes::ByteBuffer::empty(state, retained);
            }
            // HOST(pure): the buffer's own state, not a process
            Object::Buffer(b) => b.kill(retained),
            _ => unreachable!("buffer"),
        }
        self.display_state.version += 1;
        Ok(())
    }
    /// get-text-property on a string.
    fn string_property_primitive(
        &mut self,
        start: usize,
        object: Value,
    ) -> Result<Value> {
        let key = Key::of(self.mutator.stack[start + 1]).ok_or("symbol required")?;
        let at =
            usize::try_from(self.mutator.stack[start].as_integer()?).map_err(|_| "index out of range")?;
        let (Object::String(s) | Object::RawString(s)) = self.object(object)? else {
            return Err("string required".into());
        };
        let b = s.byte_offset(CharOffset(at)).ok_or("index out of range")?;
        if at == s.len() {
            return Ok(Value::NIL);
        }
        Ok(s.properties
            .runs()
            .at(b)
            .and_then(|(set, _)| set.get(crate::store_val::store_key(key)))
            .map_or(Value::NIL, |p| self.store_pool.resolve(&p.value)))
    }
    pub(super) fn string_bytes(&self, v: Value) -> Result<Vec<u8>> {
        match self.object(v)? {
            Object::String(s) => Ok(s.as_str().as_bytes().to_vec()),
            Object::Bytes(b) if b.is_ascii() => Ok(b.clone()),
            Object::RawString(_) | Object::Bytes(_) => Err("not-unicode-string".into()),
            _ => Err("string required".into()),
        }
    }
    pub(super) fn buffer_text_p(&self) -> bool {
        let current = self.buffer_cell();
        current == Value::NIL || matches!(self.object_if(current), Some(Object::Buffer(_)))
    }
    /// The current buffer's object index: nil makes `*scratch*` current, a
    /// killed buffer signals. Resolved once per value of the slot.
    #[inline]
    pub(super) fn buffer_index(&mut self) -> Result<usize> {
        if let Some((value, index)) = self.mutator.resolved_buffer
            && value == self.buffer_cell()
        {
            #[cfg(any(test, debug_assertions))]
            self.verify_resolved_buffer(value, index);
            return Ok(index);
        }
        self.resolve_buffer()
    }
    #[inline(never)]
    fn resolve_buffer(&mut self) -> Result<usize> {
        #[cfg(test)]
        { self.test_stats.buffer_resolutions += 1; }
        if self.buffer_cell() == Value::NIL {
            let cell_value = self.create_named_buffer("*scratch*", false)?;
            self.set_buffer_cell(cell_value);
        }
        let v = self.buffer_cell();
        self.require_live_buffer(v)?;
        let index = v.index(0)? - 1;
        self.mutator.resolved_buffer = Some((v, index));
        Ok(index)
    }
    /// The record still says what resolving afresh would: a missed drop
    /// (a kill, a moving collection) fails here, in every test build.
    #[cfg(any(test, debug_assertions))]
    fn verify_resolved_buffer(&self, value: Value, index: usize) {
        let live = matches!(self.objects.get(index), Some(Object::Buffer(b)) if b.state.live)
            || matches!(self.objects.get(index), Some(Object::ByteBuffer(b)) if b.state.live);
        assert!(live && value.index(0).ok() == Some(index + 1), "the resolved current buffer is stale");
    }
    pub(super) fn ensure_buffer_writable(&mut self) -> Result<()> {
        self.buffer_index()?;
        if self.mutator.change_prepared {
            return Ok(());
        }
        let read_only = self.slot("buffer-read-only");
        let inhibited = self.slot("inhibit-read-only");
        if self.variable_value(read_only)? != Value::NIL
            && self.variable_value(inhibited)? == Value::NIL
        {
            return Err("buffer mutation refused: read-only".into());
        }
        Ok(())
    }
    pub(super) fn buffer_primitive(
        &mut self,
        p: Primitive,
        start: usize,
        n: usize,
    ) -> Result<Value> {
        let result = self.buffer_primitive_inner(p, start, n);
        if result.is_ok()
            && matches!(
                p,
                Primitive::Insert
                    | Primitive::DeleteRegion
                    | Primitive::Narrow
                    | Primitive::Widen
            )
        {
            self.display_state.version += 1;
        }
        result
    }
    fn buffer_primitive_inner(&mut self, p: Primitive, start: usize, n: usize) -> Result<Value> {
        use Primitive::*;
        if (p as usize) >= MakeMarker as usize {
            return self.annotation_primitive(p, start, n);
        }
        if (p as usize) >= SetMultibyte as usize {
            return self.edge_primitive(p, start, n);
        }
        let args = self.buffer_primitive_args(p, start, n)?;
        let valid = match p {
            DeleteRegion | Substring | Narrow => n == 2,
            CharToByte | ByteToChar => n == 1,
            Widen => n == 0,
            Insert => true,
            GetProperty => (2..=3).contains(&n),
            _ => false,
        };
        if !valid {
            return Err("wrong primitive arity".into());
        }
        let object = if p == GetProperty && n == 3 {
            args[n - 1]
        } else {
            Value::NIL
        };
        if object != Value::NIL
            && matches!(self.object(object), Ok(Object::String(_) | Object::RawString(_)))
        {
            return self.string_property_primitive(start, object);
        }
        let index = if object != Value::NIL {
            if !matches!(
                self.object(object)?,
                Object::Buffer(_) | Object::ByteBuffer(_)
            ) {
                return Err("buffer or string required".into());
            }
            object.index(0)? - 1
        } else {
            self.buffer_index()?
        };
        // A labeled restriction bounds narrowing and widening
        // (prim/leaf/labeled_restrictions.rs): a labeled `widen` narrows.
        if matches!(p, Narrow | Widen) {
            let (_, args) = self.labeled_bounds_call(index, p, args)?;
            return self.set_restriction(index, &args);
        }
        if matches!(p, Insert | DeleteRegion) {
            self.ensure_buffer_writable()?;
        }
        if matches!(self.objects[index], Object::ByteBuffer(_)) {
            return self.byte_buffer_primitive(p, start, n, index, &args);
        }
        let mut inserted_properties = data::StringProperties::default();
        let inserted = if p == Insert {
            self.insertion_text(&self.mutator.stack[start..start + n].to_vec(), &mut inserted_properties)?
        } else {
            vec![]
        };
        let marks = if matches!(p, Insert | DeleteRegion) { self.family_record(index) } else { None };
        match p {
            Insert => {
                let at = self.text_at(index)?.point();
                let edited = self.text_at_mut(index)?.replace(at..at, &inserted);
                if edited.is_ok() {
                    self.splice_inserted_props(index, at, inserted.len(), inserted_properties);
                }
                self.family_fetch(marks);
                edited.map(|()| Value::NIL)
            }
            DeleteRegion => {
                let deleted = self.checked_text_region(index, args[0], args[1]);
                let edited = match deleted {
                    Ok(r) => self.text_at_mut(index)?.replace_emptied(r, b""),
                    Err(error) => Err(error),
                };
                self.family_fetch(marks);
                let emptied = edited?;
                self.evaporate_overlays(self.buffer_cell(), emptied)?;
                Ok(Value::NIL)
            }
            Substring => {
                let r = self.checked_text_region(index, args[0], args[1])?;
                let object = self.text_substring_object(index, r, false)?;
                Ok(self.allocate_object(object))
            }
            CharToByte | ByteToChar => {
                let value = args[0].as_integer()?;
                if value < 1 {
                    return Ok(Value::NIL);
                }
                let at = (value - 1) as usize;
                let text = self.text_at(index)?;
                let result = if p == CharToByte {
                    text.byte_of_char(CharOffset(at)).map(|b| b.0)
                } else {
                    let mut b = at;
                    if b <= text.len_bytes() {
                        while b > 0 && !text.is_boundary(ByteOffset(b)) {
                            b -= 1;
                        }
                    }
                    text.char_of_byte(ByteOffset(b)).map(|c| c.0)
                };
                result
                    .map(|p| Value::integer((p + 1) as i64))
                    .unwrap_or(Ok(Value::NIL))
            }
            GetProperty => {
                let key = Key::of(args[1]).ok_or("symbol required")?;
                let Object::Buffer(t) = &self.objects[index] else { unreachable!() };
                let accessible = t.accessible();
                let at = t.byte_of_char(position(args[0])?)?;
                if at < accessible.start || at > accessible.end {
                    return Err("index out of range".into());
                }
                Ok(self.runs_get_property(self.buffer_cell(), at, key).unwrap_or(Value::NIL))
            }
            _ => unreachable!(),
        }
    }
}

impl Vm {
    /// I/O embeddings can retain arbitrary octets without passing through text.
    /// The arguments of a legacy buffer primitive, a marker in a position
    /// slot replaced by its position (CHECK_FIXNUM_COERCE_MARKER); other
    /// arguments, such as a property value, are left alone.
    /// Ordered accessible byte range for Lisp character positions A and B of buffer INDEX.
    fn checked_text_region(&self, index: usize, a: Value, b: Value) -> Result<std::ops::Range<ByteOffset>> {
        let t = self.text_at(index)?;
        let accessible = t.accessible();
        let a = t.byte_of_char(position(a)?)?;
        let b = t.byte_of_char(position(b)?)?;
        let r = a.min(b)..a.max(b);
        if r.start < accessible.start || r.end > accessible.end {
            return Err("index out of range".into());
        }
        Ok(r)
    }

    fn buffer_primitive_args(&self, p: Primitive, start: usize, n: usize) -> Result<Vec<Value>> {
        use Primitive::*;
        let positions: &[usize] = match p {
            CharToByte | GetProperty => &[0],
            DeleteRegion | Substring | Narrow => &[0, 1],
            _ => &[],
        };
        let mut args = self.mutator.stack[start..start + n].to_vec();
        for &slot in positions {
            if let Some(&value) = args.get(slot)
                && matches!(self.object_if(value), Some(Object::Marker(_)))
            {
                let position = self.marker_position_value(value)?;
                if position == Value::NIL {
                    return Err("Marker does not point anywhere".into());
                }
                args[slot] = position;
            }
        }
        Ok(args)
    }
    pub(crate) fn byte_string(&mut self, bytes: &[u8]) -> Value {
        self.allocate_object(data::unibyte_object(bytes.to_vec()))
    }
    pub(crate) fn bytes_value(&self, v: Value) -> Result<&[u8]> {
        match self.object(v)? {
            Object::Bytes(b) => Ok(b),
            Object::String(s) | Object::RawString(s) if !s.is_multibyte() => Ok(s.bytes()),
            _ => Err("bytes required".into()),
        }
    }
    pub(crate) fn string_as_unibyte<const SCOPED: bool>(&mut self, value: Value) -> Result<Value> {
        let view = self.str_view(value).ok_or("string required")?;
        if !view.is_multibyte() { return Ok(value); }
        let ascii = view.len() == view.bytes().len();
        let bytes = match lstring::unibyte_octets(view, || self.kernel_stop_due::<SCOPED>()) {
            Ok(bytes) => bytes,
            Err(crate::quit::Stopped) => {
                self.kernel_poll::<SCOPED>()?;
                let view = self.str_view(value).ok_or("string required")?;
                lstring::unibyte_octets(view, || false).unwrap_or_else(|_| unreachable!())
            }
        };
        let object = if ascii {
            data::string_object(data::LispString::from_ascii(bytes, false))
        } else {
            Object::Bytes(bytes)
        };
        Ok(self.allocate_object(object))
    }

    fn edge_primitive(&mut self, p: Primitive, start: usize, n: usize) -> Result<Value> {
        use Primitive::*;
        if matches!(p, EncodeBufferUtf8 | DecodeBufferUtf8) {
            if n != 0 {
                return Err("wrong primitive arity".into());
            }
            return self.convert_buffer_utf8(p == DecodeBufferUtf8);
        }
        if p == ByteString {
            let b = self.mutator.stack[start..start + n]
                .iter()
                .map(|v| u8::try_from(v.as_integer()?).map_err(|_| "invalid octet".into()))
                .collect::<Result<Vec<_>>>()?;
            return Ok(self.allocate_object(data::unibyte_object(b)));
        }
        if n != if p == BufferString { 0 } else { 1 } {
            return Err("wrong primitive arity".into());
        }
        if p == EncodeUtf8 {
            return self.string_as_unibyte::<false>(self.mutator.stack[start]);
        }
        if matches!(p, DecodeUtf8 | StringToBytes | IsMultibyte) {
            let v = self.mutator.stack[start];
            if p == IsMultibyte {
                return Ok(if self.str_view(v).is_some_and(|view|view.is_multibyte()) { Value::TRUE } else { Value::NIL });
            }
            let view = self.str_view(v).ok_or("string required")?.to_owned();
            if p == DecodeUtf8 {
                if view.is_multibyte() { return Ok(v); }
                let (bytes, _) = crate::text::internal_as_multibyte(view.bytes());
                return Ok(self.make_lisp_string(bytes, true));
            }
            if !view.is_multibyte() { return Ok(v); }
            let mut bytes = Vec::with_capacity(view.len());
            for (index, code) in view.chars().enumerate() {
                let byte = if code > lstring::MAX_5_BYTE_CHAR { code - lstring::BYTE8_OFFSET } else { code };
                if code >= 128 && code <= lstring::MAX_5_BYTE_CHAR { return Err(format!("Cannot convert character at index {index} to unibyte")); }
                bytes.push(byte as u8);
            }
            return Ok(self.allocate_object(data::unibyte_object(bytes)));
        }
        let index = self.buffer_index()?;
        if p == BufferString {
            let accessible = self.text_at(index)?.accessible();
            let o = self.text_substring_object(index, accessible, true)?;
            return Ok(self.allocate_object(o));
        }
        if p == InsertFileBytes {
            self.ensure_buffer_writable()?;
            let replacement = match &self.objects[index] {
                Object::Buffer(t) => Some(Object::ByteBuffer(Box::new(Self::unibyte_buffer(t)?))),
                _ => None,
            };
            if let Some(o) = replacement {
                *self.objects.entry_mut(index) = o;
            }
            if n != 1 {
                return Err("wrong primitive arity".into());
            }
            let args = self.mutator.stack[start..start + n].to_vec();
            let result = self.byte_buffer_primitive(InsertFileBytes, start, n, index, &args);
            if result.is_ok() {
                self.display_state.version += 1;
            }
            return result;
        }
        self.convert_buffer_utf8(self.mutator.stack[start] != Value::NIL)
    }
    fn convert_buffer_utf8(&mut self, text: bool) -> Result<Value> {
        let index = self.buffer_index()?;
        if matches!(&self.objects[index], Object::Buffer(t) if t.base != Value::NIL) {
            return Err("Cannot do ‘set-buffer-multibyte’ on an indirect buffer".into());
        }
        // This is an explicit text/byte boundary, not a second text encoding.
        // Conversion preserves octets and byte-canonical metadata or fails atomically.
        let buffer = self.buffer_cell();
        let mut overlays = self.overlay_ends(buffer)?;
        let replacement = match (&self.objects[index], text) {
            (Object::Buffer(t), false) => {
                let b = Self::unibyte_storage(t)?;
                // A position moves back one byte per raw-byte character before it.
                let raw_bytes = t.raw_byte_offsets();
                let compact = |at: usize| at - raw_bytes.partition_point(|&p| (p as usize) < at);
                for (_, start, end) in &mut overlays {
                    (*start, *end) = (compact(*start), compact(*end));
                }
                Some(Object::ByteBuffer(Box::new(b)))
            }
            (Object::ByteBuffer(b), true) => Some(Object::Buffer(Box::new(Self::multibyte_storage(b, &mut overlays)?))),
            _ => None,
        };
        if let Some(o) = replacement {
            *self.objects.entry_mut(index) = o;
            self.adopt_overlays(buffer, overlays)?;
            self.setup_buffer_process_decoder(buffer)?;
        }
        Ok(if text { Value::TRUE } else { Value::NIL })
    }
    /// B decoded to a multibyte buffer, advancing its markers, pins and OVERLAYS
    /// past any character a raw byte's expansion leaves them inside.
    fn multibyte_storage(b: &bytes::ByteBuffer, overlays: &mut [(Value, usize, usize)]) -> Result<crate::annotations::AnnotatedBuffer> {
        // VM2-IFC-HELD1: insert-file-contents holds its text buffer.
        if b.held.is_some() {
            return Err("cannot decode buffer while insert-file-contents decides its coding".into());
        }
        let (text, grown) = Text::decode_binary(b)?;
        let mut a: crate::annotations::AnnotatedBuffer = text.into();
        let len = a.len_bytes();
        let map = |i: usize| i + grown.partition_point(|&g| g < i);
        let character = |i: usize| {
            (map(i)..=len).find(|&at| a.boundary(ByteOffset(at)).is_ok()).unwrap_or(len)
        };
        for (_, start, end) in overlays { (*start, *end) = (character(*start), character(*end)); }
        let moved: Vec<_> = {
            let markers = b.store().markers();
            markers
                .in_range(0, b.len_bytes())
                .into_iter()
                .filter_map(|id| Some((id, character(markers.resolve(id)?), markers.bias(id)?)))
                .collect()
        };
        for (id, at, bias) in moved {
            crate::text::apply_store_marker(a.store_mut(), id, Some((at, bias)))?;
        }
        a.state = b.state.clone();
        a.per_buffer = b.per_buffer.clone();
        a.case_tables = b.case_tables;
        a.local_keymap = b.local_keymap;
        Ok(a)
    }
    /// T's unibyte storage, where its overlays cannot follow (VM2-MD2).
    fn unibyte_buffer(t: &crate::annotations::AnnotatedBuffer) -> Result<bytes::ByteBuffer> {
        if !t.overlay_values.is_empty() {
            return Err("cannot encode buffer with overlays".into());
        }
        Self::unibyte_storage(t)
    }
    /// T's unibyte storage: the same bytes, per-buffer variables and
    /// markers.  Its overlays stay with T.
    fn unibyte_storage(t: &crate::annotations::AnnotatedBuffer) -> Result<bytes::ByteBuffer> {
        // ledger/divergences VM2-INDIRECT1.
        if t.base != Value::NIL || !t.indirect.is_empty() {
            return Err("VM2 cannot make a buffer sharing its text unibyte".into());
        }
        let mut b = t.binary();
        b.state = t.state.clone();
        b.per_buffer = t.per_buffer.clone();
        b.case_tables = t.case_tables;
        b.local_keymap = t.local_keymap;
        let markers = t.store().markers();
        if !markers.is_empty() {
            let raw_bytes = t.raw_byte_offsets();
            let compact = |at: usize| at - raw_bytes.partition_point(|&p| (p as usize) < at);
            for id in markers.in_range(0, t.len_bytes()) {
                if let (Some(pos), Some(bias)) = (markers.resolve(id), markers.bias(id)) {
                    crate::text::apply_store_marker(b.store_mut(), id, Some((compact(pos), bias)))?;
                }
            }
        }
        Ok(b)
    }
    /// insert_from_string's text for VALUES, characters and strings, in a
    /// multibyte buffer: GNU's internal form, a unibyte string's bytes
    /// above 127 as raw-byte characters (copy_text). PROPERTIES
    /// receives each string's properties at its offset.
    pub(crate) fn insertion_text(&self, values: &[Value], properties: &mut data::StringProperties) -> Result<Vec<u8>> {
        let mut bytes = vec![];
        for &v in values {
            if let Some(code) = v.integer_value() {
                let code = u32::try_from(code).ok().filter(|&c| c <= lstring::MAX_CHAR).ok_or("invalid character")?;
                let mut encoded = [0; 5];
                let n = lstring::char_string(code, &mut encoded);
                bytes.extend_from_slice(&encoded[..n]);
                continue;
            }
            match self.object(v)? {
                // ASCII is the same bytes either way.
                Object::String(s) | Object::RawString(s) if s.is_multibyte() || s.bytes().is_ascii() => {
                    properties.append_at(bytes.len(), &s.properties);
                    bytes.extend_from_slice(s.bytes());
                }
                Object::String(s) | Object::RawString(s) => {
                    widened_properties(&s.properties, s.bytes(), bytes.len(), properties);
                    bytes.extend(crate::text::octets_to_multibyte(s.bytes()));
                }
                Object::Bytes(b) => bytes.extend(crate::text::octets_to_multibyte(b)),
                _ => return Err("string required".into()),
            }
        }
        Ok(bytes)
    }
    /// A unibyte insertion of ARGS: their bytes, and each string's text
    /// properties at its offset in them (insert_from_string_1 grafts them
    /// onto the new text).
    pub(crate) fn unibyte_insertion(&self, args: &[Value]) -> Result<(Vec<u8>, data::StringProperties)> {
        let (mut bytes, mut properties) = (Vec::new(), data::StringProperties::default());
        for &v in args {
            if let Some(Object::String(s) | Object::RawString(s)) = self.object_if(v)
                && !s.properties.is_empty()
            {
                let (text, multibyte) = (s.bytes(), s.is_multibyte());
                if !multibyte || text.is_ascii() {
                    properties.append_at(bytes.len(), &s.properties);
                } else {
                    let mut shrunk = Vec::new();
                    for (r, set) in s.properties.runs().iter(0..text.len()) {
                        let chars = text[r].iter().filter(|&&b| b & 0xC0 != 0x80).count();
                        if chars > 0 {
                            shrunk.push((chars, set.clone()));
                        }
                    }
                    properties.append_runs_at(bytes.len(), romacs_store::Runs::from_runs(shrunk), s.properties.has_uninterned_key());
                }
            }
            bytes.extend(self.unibyte_text(v)?);
        }
        Ok((bytes, properties))
    }
    /// The bytes TEXT, a character or a string, puts in a unibyte buffer:
    /// a unibyte string's bytes as they are; each character of multibyte
    /// text, its low byte (insdel.c's copy_text, CHAR_TO_BYTE8), so a raw
    /// byte's character is that byte and ASCII is itself.
    pub(crate) fn unibyte_text(&self, text: Value) -> Result<Vec<u8>> {
        if let Some(c) = text.integer_value() {
            if !(0..=0x3F_FFFF).contains(&c) { return Err("invalid octet".into()); }
            return Ok(vec![c as u8]);
        }
        match self.object(text)? {
            Object::Bytes(b) => Ok(b.clone()),
            Object::String(s) | Object::RawString(s) if !s.is_multibyte() || s.bytes().is_ascii() => Ok(s.bytes().to_vec()),
            Object::String(s) | Object::RawString(s) => Ok(s.view().chars().map(|c| c as u8).collect()),
            _ => Err("string required".into()),
        }
    }
    /// `narrow-to-region` with ARGS, its two positions, or `widen` with
    /// none, on the buffer at object INDEX.
    fn set_restriction(&mut self, index: usize, args: &[Value]) -> Result<Value> {
        let mut text = self.text_at_mut(index)?;
        if let [start, end] = args {
            let a = text.read().byte_of_char(position(*start)?)?;
            let b = text.read().byte_of_char(position(*end)?)?;
            text.narrow(a.min(b)..a.max(b))?;
        } else {
            text.widen();
        }
        Ok(Value::NIL)
    }

    fn byte_buffer_primitive(
        &mut self,
        p: Primitive,
        start: usize,
        n: usize,
        index: usize,
        args: &[Value],
    ) -> Result<Value> {
        use Primitive::*;
        // A marker stands for its position (CHECK_FIXNUM_COERCE_MARKER).
        let args = &args.iter().map(|&v| match self.object_if(v) {
            Some(Object::Marker(_)) => self.marker_position_value(v),
            _ => Ok(v),
        }).collect::<Result<Vec<Value>>>()?;
        let mut grafted = Default::default();
        let inserted = if p == Insert {
            let (bytes, properties) = self.unibyte_insertion(&self.mutator.stack[start..start + n])?;
            grafted = properties;
            bytes
        } else if p == InsertFileBytes {
            let path = String::from_utf8(self.string_bytes(args[0])?)
                .map_err(|_| "invalid filename")?;
            crate::host::read_file(path).map_err(|e| e.to_string())?
        } else {
            vec![]
        };
        let pos = |v: Value| -> Result<ByteOffset> { Ok(ByteOffset(position(v)?.0)) };
        match p {
            Insert | InsertFileBytes => {
                let at = self.text_at(index)?.point();
                self.text_at_mut(index)?.replace(at..at, &inserted)?;
                self.splice_inserted_props(index, at, inserted.len(), grafted);
                if p == InsertFileBytes {
                    self.text_at_mut(index)?.set_point(at);
                    let count = Value::integer(inserted.len() as i64)?;
                    Ok(self.list_value(&[args[0], count]))
                } else {
                    Ok(Value::NIL)
                }
            }
            DeleteRegion => {
                let deleted = self.checked_text_region(index, args[0], args[1])?;
                let emptied = self.text_at_mut(index)?.replace_emptied(deleted, b"")?;
                self.evaporate_overlays(self.buffer_cell(), emptied)?;
                Ok(Value::NIL)
            }
            Substring => {
                let r = self.checked_text_region(index, args[0], args[1])?;
                let object = self.text_substring_object(index, r, false)?;
                Ok(self.allocate_object(object))
            }
            CharToByte | ByteToChar => {
                let p = args[0].as_integer()?;
                if p < 1 || p as u64 > self.text_at(index)?.len_bytes() as u64 + 1 {
                    Ok(Value::NIL)
                } else {
                    Ok(args[0])
                }
            }
            GetProperty => {
                let key = Key::of(args[1]).ok_or("symbol required")?;
                let Object::ByteBuffer(b) = &self.objects[index] else { unreachable!() };
                let r = b.restriction.clone();
                let p = pos(args[0])?;
                if p < r.start || p > r.end {
                    return Err("index out of range".into());
                }
                Ok(self.runs_get_property(self.buffer_cell(), p, key).unwrap_or(Value::NIL))
            }
            _ => Err("unsupported byte buffer operation".into()),
        }
    }

    /// Splice non-empty string properties onto buffer INDEX after inserting LEN bytes at AT.
    fn splice_inserted_props(
        &mut self,
        index: usize,
        at: ByteOffset,
        len: usize,
        props: data::StringProperties,
    ) {
        if props.is_empty() || len == 0 {
            return;
        }
        let (runs, uninterned) = props.into_runs_of_len(len);
        match self.objects.entry_mut(index) {
            Object::Buffer(t) => t.prop_splice(at.0..at.0 + len, runs, uninterned),
            Object::ByteBuffer(b) => {
                b.had_intervals = true;
                b.has_uninterned_key |= uninterned;
                b.store_mut().splice_props(at.0..at.0 + len, runs);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn form(v: serde_json::Value) -> Form {
        Form::from_json(v).unwrap()
    }
    #[test]
    fn multibyte_variable_reports_real_buffer_type_and_is_read_only() {
        let mut vm = Vm::new();
        let f = vm
            .compile(&form(serde_json::json!([
                "with-temp-buffer",
                [
                    "vector",
                    "enable-multibyte-characters",
                    [
                        "progn",
                        ["set-buffer-multibyte", "nil"],
                        "enable-multibyte-characters"
                    ],
                    [
                        "progn",
                        ["set-buffer-multibyte", "t"],
                        "enable-multibyte-characters"
                    ],
                    [
                        "condition-case",
                        "err",
                        ["let", [["enable-multibyte-characters", "nil"]], 0],
                        ["setting-constant", 7]
                    ],
                    [
                        "condition-case",
                        "err",
                        ["setq", "enable-multibyte-characters", "nil"],
                        ["setting-constant", 9]
                    ]
                ]
            ])))
            .unwrap();
        let result = vm.execute_raw(f);
        assert!(result.is_ok(), "buffer representation variable: {result:?}");
        assert_eq!(vm.display(result.unwrap()).unwrap(), "[t nil t 7 9]");
    }
    #[test]
    fn casetab_four_disconnected_roots_survive_conversion_and_gc() {
        let mut vm = Vm::new();
        vm.set_gc_moving(true);
        vm.eval_source_raw("(set-buffer-multibyte t)").unwrap();
        let index = vm.buffer_index().unwrap();
        vm.allocate_object(Object::Bytes(vec![0; 37]));
        let mut roots = [Value::NIL; 4];
        for (i, root) in roots.iter_mut().enumerate() {
            let mut table = crate::char_table::CharTable::new(Value::NIL);
            table.set(65, Value::integer((i + 100) as i64).unwrap()).unwrap();
            *root = vm.allocate_object(Object::CharTable(Box::new(table)));
        }
        let Object::Buffer(buffer) = vm.objects.entry_mut(index) else { panic!() };
        buffer.case_tables = roots;
        vm.collect(&mut []);
        let index = vm.buffer_index().unwrap();
        let Object::Buffer(buffer) = &vm.objects[index] else { panic!() };
        for i in 0..4 {
            assert_ne!(roots[i], buffer.case_tables[i]);
            assert_eq!(vm.char_table_get(buffer.case_tables[i], 65).unwrap().integer_value(), Some((i + 100) as i64));
        }
        for multibyte in [false, true, false] {
            vm.eval_source_raw(if multibyte { "(set-buffer-multibyte t)" } else { "(set-buffer-multibyte nil)" }).unwrap();
            vm.collect(&mut []);
            let index = vm.buffer_index().unwrap();
            let roots = match &vm.objects[index] {
                Object::Buffer(b) => b.case_tables,
                Object::ByteBuffer(b) => b.case_tables,
                _ => panic!(),
            };
            for i in 0..4 { assert_eq!(vm.char_table_get(roots[i], 65).unwrap().integer_value(), Some((i + 100) as i64)); }
        }
    }
    #[test]
    fn failed_byte_decoding_is_atomic_and_byte_properties_are_gc_edges() {
        let mut vm = Vm::new();
        vm.allocate_object(Object::Bytes(vec![42]));
        let leaf = vm.allocate_object(Object::String(Box::new(data::LispString::new(
            "retained",
        ))));
        let mut b = bytes::ByteBuffer::from_bytes(Default::default(), Default::default(), &[0xce, 0xbb]);
        b.point = ByteOffset(1);
        let x_key = crate::store_val::store_key(vm.intern_property_key("x"));
        let leaf_sv = vm.intern_store_val(leaf);
        b.store_mut().put_props(1..2, &[(x_key, leaf_sv, romacs_store::Typed::None)]);
        let buffer = vm.allocate_object(Object::ByteBuffer(Box::new(b)));
        vm.set_buffer_cell(buffer);
        let f = vm
            .compile(&form(serde_json::json!(["set-buffer-multibyte", "t"])))
            .unwrap();
        assert!(
            vm.execute_raw(f).is_err(),
            "an interior byte boundary cannot become text"
        );
        let mut roots = [buffer];
        vm.collect(&mut roots);
        let Object::ByteBuffer(b) = vm.object(roots[0]).unwrap() else {
            panic!()
        };
        assert_eq!(b.all_bytes().as_ref(), [0xce, 0xbb]);
        assert_eq!(b.point, ByteOffset(1));
        let leaf = vm.store_pool.resolve(&b.store().props_ref_at(1).unwrap().0.get(x_key).unwrap().value);
        assert_eq!(vm.display(leaf).unwrap(), "\"retained\"");
        let Object::ByteBuffer(b) = vm.objects.entry_mut(roots[0].index(0).unwrap() - 1) else {
            panic!()
        };
        b.point = ByteOffset(0);
        b.store_mut().reset_props();
        assert!(vm.execute_raw(f).is_ok());
        assert!(vm.buffer_text_p());
        assert_eq!(vm.text(roots[0]).unwrap().all_internal_bytes().as_ref(), "λ".as_bytes());
    }
    #[test]
    fn byte_string_shims_keep_encoding_distinct_from_checked_octets() {
        // GNU: string-to-unibyte of "é" signals
        // (error "Cannot convert character at index 0 to unibyte").
        // The old successful-octet expectation was Unicode, not GNU semantics.
        let mut vm = Vm::new();
        let f = vm
            .compile(&form(serde_json::json!(["vector",
                ["string-as-unibyte", {"string":"é"}],
                ["condition-case", "e", ["string-to-unibyte", {"string":"é"}], ["error", "e"]],
                ["string-as-multibyte", ["unibyte-string", 0xce, 0xbb]],
                ["multibyte-string-p", ["unibyte-string", 255]],
                ["multibyte-string-p", {"string":"λ"}]
            ])))
            .unwrap();
        let result = vm.execute_raw(f).unwrap();
        assert_eq!(
            vm.display(result).unwrap(),
            "[#u8(195 169) (error \"Cannot convert character at index 0 to unibyte\") \"λ\" nil t]"
        );
        let bad = vm
            .compile(&form(serde_json::json!([
                "string-as-multibyte",
                ["unibyte-string", 255]
            ])))
            .unwrap();
        // GNU now: (t 1 2 4194303), not the old UTF-8 rejection.
        let raw = vm.execute_raw(bad).unwrap();
        let view = vm.str_view(raw).unwrap();
        assert!(view.is_multibyte());
        assert_eq!(view.len(), 1);
        assert_eq!(view.bytes().len(), 2);
        assert_eq!(view.chars().next(), Some(4194303));
    }
    #[test]
    fn explicit_buffer_boundaries_preserve_utf8_and_reject_invalid_octets() {
        let mut vm = Vm::new();
        let f = vm
            .compile(&form(serde_json::json!(["with-temp-buffer",
                ["insert", {"string":"λ🦀"}],
                ["vector", ["buffer-encode-utf8"], ["buffer-string"], "enable-multibyte-characters",
                    ["buffer-decode-utf8"], ["buffer-string"], "enable-multibyte-characters"]
            ])))
            .unwrap();
        let v = vm.execute_raw(f).unwrap();
        assert_eq!(
            vm.display(v).unwrap(),
            "[nil #u8(206 187 240 159 166 128) nil t \"λ🦀\" t]"
        );
        // An invalid octet decodes as GNU's raw-byte character.
        let raw = vm
            .compile(&form(serde_json::json!([
                "with-temp-buffer",
                ["buffer-encode-utf8"],
                ["insert", 255],
                ["buffer-decode-utf8"],
                ["char-after", 1]
            ])))
            .unwrap();
        let v = vm.execute_raw(raw).unwrap();
        assert_eq!(vm.display(v).unwrap(), "4194303");
    }
    #[test]
    fn byte_boundary_shim_preserves_non_utf8_through_gc() {
        let mut vm = Vm::new();
        let compiled = vm.compile(&form(serde_json::json!([
            "with-temp-buffer",
            ["set-buffer-multibyte", "nil"],
            ["insert", 255, 128, 0],
            [
                "vector",
                ["buffer-string"],
                ["char-after", 1],
                ["buffer-size"]
            ]
        ])));
        assert!(
            compiled.is_ok(),
            "byte-boundary compatibility shim: {compiled:?}"
        );
        let executed = vm.execute_raw(compiled.unwrap());
        assert!(executed.is_ok(), "byte-boundary execution: {executed:?}");
        let mut roots = [executed.unwrap()];
        vm.collect(&mut roots);
        assert_eq!(vm.display(roots[0]).unwrap(), "[#u8(255 128 0) 255 3]");
    }
    #[test]
    fn unicode_string_replacement_is_not_a_gnu_mode_operation() {
        let mut vm = Vm::new();
        let f = vm.compile(&form(serde_json::json!(["let", [["s", {"string":"aλz"}]], ["aset", "s", 0, 128578], ["aset", "s", 1, 98], ["vector", ["length", "s"], ["aref", "s", 0], ["aref", "s", 1]]]))).unwrap();
        let result = vm.execute_raw(f);
        assert!(result.is_ok(), "Unicode scalar replacement: {result:?}");
        assert_eq!(vm.display(result.unwrap()).unwrap(), "[3 128578 98]");
    }
    #[test]
    fn annotation_default_resolution_is_not_raw_storage() {
        let mut vm = Vm::new();
        vm.declare_special_raw("default-text-properties", Value::NIL);
        let f = vm.compile(&form(serde_json::json!(["let", [["default-text-properties", ["quote", ["p", 99]]]], ["with-temp-buffer", ["insert", {"string":"x"}], ["get-text-property", 1, ["quote", "p"]]]]))).unwrap();
        let value = vm.execute_raw(f).unwrap();
        assert_eq!(
            value,
            Value::integer(99).unwrap(),
            "absent key must resolve default, not raw nil"
        );
    }
    #[test]
    fn dense_property_write_uses_runs_not_character_maps() {
        let mut vm = Vm::new();
        let f = vm.compile(&form(serde_json::json!(["with-current-buffer", ["get-buffer-create", {"string": "dense-runs"}], ["insert", {"string": "a".repeat(4096)}], ["put-text-property", 1, 4097, ["quote", "face"], "nil"], ["current-buffer"]]))).unwrap();
        let buffer = vm.execute_raw(f).unwrap();
        let Object::Buffer(text) = vm.object(buffer).unwrap() else {
            panic!()
        };
        assert_eq!(
            text.store().props().count(),
            1,
            "dense equal properties should collapse to one run: {}",
            text.store().props().count()
        );
    }
    #[test]
    fn string_property_identity_edges_move_with_compaction_and_width_changes() {
        let mut vm = Vm::new();
        vm.set_gc_moving(true);
        vm.allocate_object(Object::Bytes(vec![0]));
        let f = vm.compile(&form(serde_json::json!(["let", [["s", {"string":"aλz"}]], ["put-text-property",1,2,["quote","x"],["vector",7],"s"], ["aset","s",1,128578], "s"]))).unwrap();
        let string = vm.execute_raw(f).unwrap();
        let Object::String(s) = vm.object(string).unwrap() else {
            panic!()
        };
        assert_eq!(s.as_str(), "a🙂z");
        let x = crate::store_val::store_key(vm.property_key("x").unwrap());
        let get_x = |vm: &Vm, s: &data::LispString, at: usize| {
            s.properties.runs().at(at).and_then(|(set, _)| set.get(x)).map(|p| vm.store_pool.resolve(&p.value))
        };
        let before = get_x(&vm, s, 1).unwrap();
        assert_eq!(get_x(&vm, s, 4), Some(before));
        assert_eq!(get_x(&vm, s, 5), None);
        let mut roots = [string];
        vm.collect(&mut roots);
        let Object::String(s) = vm.object(roots[0]).unwrap() else {
            panic!()
        };
        let after = get_x(&vm, s, 1).unwrap();
        assert_ne!(before, after, "test must exercise moving Value indices");
        assert!(
            matches!(vm.object(after), Ok(Object::Vector(v)) if v == &vec![Value::integer(7).unwrap()])
        );
        // This form's literal string is also rooted by compiled code. Retire
        // those legitimate roots before asserting unreachable graph reclamation.
        vm.functions.clear();
        vm.mutator_rest.execution = Default::default();
        vm.collect(&mut []);
        assert_eq!(vm.heap_objects(), 0);
    }
    #[test]
    fn equal_but_not_eq_values_are_not_interned_together() {
        let mut vm = Vm::new();
        let a = vm.allocate_object(Object::String(Box::new(data::LispString::new("same"))));
        let b = vm.allocate_object(Object::String(Box::new(data::LispString::new("same"))));
        assert_ne!(a, b);
        let mut text = Text::new(b"ab").unwrap();
        let sv_a = vm.intern_store_val(a);
        let sv_b = vm.intern_store_val(b);
        let fk = crate::store_val::store_key(Key::FACE);
        text.prop_put(0..1, &[(fk, sv_a, romacs_store::Typed::None)], false);
        text.prop_put(1..2, &[(fk, sv_b, romacs_store::Typed::None)], false);
        let get = |t: &Text, at: usize| vm.store_pool.resolve(&t.store().props_ref_at(at).unwrap().0.get(fk).unwrap().value);
        assert_eq!(get(&text, 0), a);
        assert_eq!(get(&text, 1), b);
        let copy = text.clone();
        assert_eq!(get(&copy, 1), b);
    }
    #[test]
    fn buffer_properties_are_strong_rewritten_edges_and_cycles_reclaim() {
        let mut vm = Vm::new();
        vm.allocate_object(Object::String(Box::new(data::LispString::new("d"))));
        let leaf = vm.allocate_object(Object::String(Box::new(data::LispString::new("λ"))));
        let vector = vm.allocate_object(Object::Vector(vec![leaf]));
        let mut text = Text::new("aλЖ🙂z".as_bytes()).unwrap();
        let probe = vm.intern_property_key("probe");
        let sv = vm.intern_store_val(vector);
        text.prop_put(1..3, &[(crate::store_val::store_key(probe), sv, romacs_store::Typed::None)], false);
        let buffer = vm.allocate_object(Object::Buffer(Box::new(text.into())));
        if let Object::Vector(v) = vm.objects.entry_mut(2) {
            v.push(buffer);
        }
        let mut roots = [buffer];
        vm.collect(&mut roots);
        assert_eq!(vm.heap_objects(), 3);
        let Object::Buffer(t) = vm.object(roots[0]).unwrap() else {
            panic!()
        };
        assert_eq!(t.byte_of_char(CharOffset(4)), Ok(ByteOffset(9)));
        let property = vm.store_pool.resolve(&t.store().props_ref_at(1).unwrap().0.get(crate::store_val::store_key(probe)).unwrap().value);
        let Object::Vector(v) = vm.object(property).unwrap() else {
            panic!()
        };
        assert_eq!(v[1], roots[0]);
        assert!(matches!(vm.object(v[0]).unwrap(),Object::String(s) if s.as_str()=="λ"));
        vm.collect(&mut []);
        assert_eq!(vm.heap_objects(), 0);
        assert_eq!(vm.heap_stats().reclaimed, 4);
    }
    #[test]
    fn buffers_and_property_graphs_survive_execute_rooted_and_nested_unwind() {
        let mut vm = Vm::new();
        vm.set_collection_floor(1);
        let f = vm.compile(&form(serde_json::json!(["with-current-buffer",["get-buffer-create",{"string":"rooted-live"},"t"],["insert",{"string":"aλЖ🙂z"}], ["put-text-property",2,4,["quote","x"],["vector",{"string":"λ"},7]], ["current-buffer"]]))).unwrap();
        let mut roots = [vm.execute_raw(f).unwrap()];
        // Keep the GC assertion about external roots, not the name registry.
        let registry = vm.slot("#:vm2-buffer:rooted-live");
        vm.set_var(registry, Value::UNBOUND);
        let churn = vm.compile(&form(serde_json::json!(["let",[["i",0]],["while",["<","i",100000],["with-temp-buffer",["insert",{"string":"🙂"}]],["setq","i",["1+","i"]]],7]))).unwrap();
        assert_eq!(
            vm.execute_rooted(churn, &mut roots)
                .unwrap()
                .as_integer()
                .unwrap(),
            7
        );
        assert!(vm.heap_stats().collections > 0);
        vm.collect(&mut roots);
        let Object::Buffer(t) = vm.object(roots[0]).unwrap() else {
            panic!()
        };
        assert_eq!(t.slice(ByteOffset(1)..ByteOffset(9)).unwrap(), "λЖ🙂");
        let xk = crate::store_val::store_key(vm.property_key("x").unwrap());
        let val = vm.store_pool.resolve(&t.store().props_ref_at(1).unwrap().0.get(xk).unwrap().value);
        let Object::Vector(v) = vm.object(val).unwrap() else {
            panic!()
        };
        assert!(matches!(vm.object(v[0]).unwrap(),Object::String(s) if s.as_str()=="λ"));
    }
    #[test]
    fn lazy_suffix_property_edges_are_rewritten_and_cycles_reclaimed() {
        use crate::{
            Vm,
            data::{Object, LispString},
            text::Text,
        };
        let mut vm = Vm::new();
        vm.allocate_object(Object::Bytes(vec![0]));
        let leaf = vm.allocate_object(Object::String(Box::new(LispString::new("λ"))));
        let vector = vm.allocate_object(Object::Vector(vec![leaf]));
        let mut text = Text::new(&vec![b'a'; 8192]).unwrap();
        let x = vm.intern_property_key("x");
        let sv = vm.intern_store_val(vector);
        let xk = crate::store_val::store_key(x);
        for at in (0..8192).step_by(8) {
            text.prop_put(at..at + 1, &[(xk, sv.clone(), romacs_store::Typed::None)], false);
        }
        drop(sv);
        text.replace(ByteOffset(0)..ByteOffset(0), "λ🙂".as_bytes())
            .unwrap();
        let buffer = vm.allocate_object(Object::Buffer(Box::new(text.into())));
        if let Object::Vector(v) = vm.objects.entry_mut(2) {
            v.push(buffer);
        }
        let mut roots = [buffer];
        vm.collect(&mut roots);
        let Object::Buffer(t) = vm.object(roots[0]).unwrap() else {
            panic!()
        };
        let xk = crate::store_val::store_key(x);
        for at in (0..8192).step_by(8) {
            let property = vm.store_pool.resolve(&t.store().props_ref_at(at + 6).unwrap().0.get(xk).unwrap().value);
            let Object::Vector(v) = vm.object(property).unwrap() else {
                panic!()
            };
            assert_eq!(v[1], roots[0]);
            assert!(matches!(vm.object(v[0]).unwrap(), Object::String(s) if s.as_str()=="λ"));
        }
        vm.collect(&mut []);
        assert_eq!(vm.heap_objects(), 0);
        assert_eq!(vm.heap_stats().reclaimed, 4);
    }
}

/// The hidden slot holding the buffer list's order.

fn buffer_object(vm: &Vm, object: Value) -> bool {
    matches!(vm.object_if(object), Some(Object::Buffer(_) | Object::ByteBuffer(_)))
}

/// A text-property primitive's change: an Add or Set plist, one property
/// to Put (an Add that needs no plist), the names to Remove, or a Face
/// combined into each character's `face` (append or prepend,
/// `add-face-text-property`).
pub(crate) enum PropertyEdit { Add(Value), Put(Value, Value), Set(Value), Remove(Vec<Value>), Face { face: Value, append: bool } }

/// What a property primitive will install on OBJECT's characters
/// START..END (buffer positions; 0 for strings).
pub(crate) struct PropertyPlan {
    pub object: Value,
    pub start: i64,
    pub end: i64,
    pub range: std::ops::Range<ByteOffset>,
    /// Where GNU's interval walk starts changing text (the interval its
    /// retry check watches).
    pub first: ByteOffset,
    change: Change,
}

/// A property primitive's validated range: its bytes, its ends as
/// character positions, whether the text is a buffer's, whether it has an
/// interval tree, and whether the range is all of a string.
struct Region { range: std::ops::Range<ByteOffset>, chars: (i64, i64), buffer: bool, has_intervals: bool, whole: bool }

/// How a plan changes OBJECT's properties when installed.  It holds the
/// keys and values alone: what the text has is read when it is installed,
/// so a change costs the runs it touches.
enum Change {
    /// Every interval dropped: a nil plist over a whole string.
    Reset,
    /// `add_properties`: each key takes its value.
    Add(Pairs),
    /// `set_properties`: these pairs and nothing else.
    Set(Pairs),
    /// `remove_properties`.
    Remove(Vec<Key>),
    /// `add_properties` with `TEXT_PROPERTY_APPEND` or `_PREPEND`.
    Face { face: Value, append: bool },
}

/// A plist's pairs.  The one pair of put-text-property is held in place.
enum Pairs { One([(Key, Value); 1]), Many(Vec<(Key, Value)>) }
impl std::ops::Deref for Pairs {
    type Target = [(Key, Value)];
    fn deref(&self) -> &Self::Target {
        match self { Self::One(pair) => pair, Self::Many(pairs) => pairs }
    }
}

impl Vm {
    pub(crate) fn object_prop_runs(&self, object: Value) -> Option<&romacs_store::Runs<romacs_store::PropSet<crate::store_val::StoreVal>>> {
        match self.object_if(object) {
            Some(Object::Buffer(b)) => Some(b.store().props()),
            Some(Object::ByteBuffer(b)) => Some(b.store().props()),
            Some(Object::String(s) | Object::RawString(s)) => Some(s.properties.runs()),
            _ => None,
        }
    }
    fn runs_get_property(&self, object: Value, at: ByteOffset, key: Key) -> Option<Value> {
        self.object_prop_runs(object)?.at(at.0).and_then(|(s, _)| s.get(crate::store_val::store_key(key))).map(|p| self.store_pool.resolve(&p.value))
    }
    fn runs_properties_at(&self, object: Value, at: ByteOffset) -> Vec<(Key, Value)> {
        self.object_prop_runs(object).and_then(|r| r.at(at.0)).map_or_else(Vec::new, |(set, _)| {
            set.props().iter().map(|p| (crate::store_val::key_from_store(p.key), self.store_pool.resolve(&p.value))).collect()
        })
    }
    fn runs_next_change(&self, object: Value, at: ByteOffset, limit: ByteOffset) -> ByteOffset {
        self.object_prop_runs(object).map_or(limit, |r| ByteOffset(r.next_change(at.0, limit.0)))
    }
    fn runs_first_unlike(&self, object: Value, range: std::ops::Range<ByteOffset>, key: Key, value: Option<Value>) -> Option<ByteOffset> {
        if range.is_empty() { return None; }
        let Some(runs) = self.object_prop_runs(object).filter(|r| !r.is_empty()) else { return value.is_some().then_some(range.start); };
        let (sk, pool) = (crate::store_val::store_key(key), &self.store_pool);
        runs.prop_unlike_by(romacs_store::Dir::Forward, range.start.0..range.end.0, sk, |p| p.map(|x| pool.resolve(&x.value)) == value).map(ByteOffset)
    }
}

impl Vm {
    /// The pending change of a property primitive: what textprop.c's
    /// `add_text_properties_1` (Add, Put), `set_text_properties` (Set) and
    /// `Fremove_text_properties` / `Fremove_list_of_text_properties` (Remove)
    /// would do to OBJECT's START..END, or None when GNU returns nil before
    /// touching the buffer. With FORCE, the change hooks have already run
    /// and the plan stands even when nothing differs any more.
    pub(crate) fn property_plan(
        &mut self,
        edit: &PropertyEdit,
        start: Value,
        end: Value,
        object: Value,
        force: bool,
    ) -> std::result::Result<Option<PropertyPlan>, crate::prim::Fault> {
        use crate::prim::Fault;
        let object = if object == Value::NIL {
            self.buffer_index().map_err(Fault::Error)?;
            self.buffer_cell()
        } else {
            object
        };
        // validate_plist comes before the range.
        let plist = match edit {
            PropertyEdit::Add(plist) | PropertyEdit::Set(plist) => self.text_property_pairs(*plist)?,
            _ => Vec::new(),
        };
        let nothing = match edit {
            PropertyEdit::Add(_) => plist.is_empty(),
            PropertyEdit::Remove(names) => names.is_empty(),
            _ => false,
        };
        if nothing && !force { return Ok(None); }
        let Some(region) = self.text_property_region(start, end, object)? else { return Ok(None) };
        self.plan_over_region(edit, &plist, object, &region, force)
    }

    /// The undo entries (BEG END PROP OLD-VALUE) of CHANGE over RANGE of a
    /// buffer, interval by interval in order, as `add_properties`,
    /// `remove_properties` and `set_properties` record them.
    fn property_undo(&self, object: Value, range: std::ops::Range<ByteOffset>, change: &Change) -> std::result::Result<Vec<(i64, i64, Value, Value)>, crate::prim::Fault> {
        let mut undo = Vec::new();
        let mut at = range.start;
        while at < range.end {
            let next = self.runs_next_change(object, at, range.end);
            let (b, e) = (self.char_position(object, at)?, self.char_position(object, next)?);
            let mut record = |key: Key, old: Option<Value>| undo.push((b, e, key.symbol(), old.unwrap_or(Value::NIL)));
            match change {
                Change::Reset => {}
                Change::Add(pairs) => for &(key, value) in pairs.iter() {
                    let before = self.runs_get_property(object, at, key);
                    if before != Some(value) { record(key, before); }
                },
                Change::Remove(keys) => for &key in keys {
                    let before = self.runs_get_property(object, at, key);
                    if before.is_some() { record(key, before); }
                },
                Change::Face { face, .. } => {
                    let before = self.runs_get_property(object, at, Key::FACE);
                    if before != Some(*face) { record(Key::FACE, before); }
                }
                Change::Set(pairs) => {
                    // set_properties: each old property PROPERTIES gives
                    // another value, then each new one the text lacked.
                    let present = self.runs_properties_at(object, at);
                    for &(key, value) in &present {
                        // property_value is Qunbound for a key PROPERTIES lacks.
                        if pairs.property(key) != Some(value) { record(key, Some(value)); }
                    }
                    for &(key, _) in pairs.iter() {
                        if present.property(key).is_none() { record(key, None); }
                    }
                }
            }
            at = next;
        }
        Ok(undo)
    }

    /// The `face` of `add_properties` over RANGE of OBJECT: each interval whose face
    /// is not FACE, with the list that combines them.
    fn combined_faces(&mut self, object: Value, range: std::ops::Range<ByteOffset>, face: Value, append: bool) -> Vec<(std::ops::Range<ByteOffset>, Value)> {
        let mut runs = Vec::new();
        let mut at = range.start;
        while at < range.end {
            let next = self.runs_next_change(object, at, range.end);
            let before = self.runs_get_property(object, at, Key::FACE);
            if before != Some(face) { runs.push((at..next, before)); }
            at = next;
        }
        runs.into_iter().map(|(run, before)| (run, match before {
            None => face,
            Some(old) => self.combined_face(old, face, append),
        })).collect()
    }

    /// modify_text_properties' tail for BUFFER, after its hooks: with HOOKS
    /// (modification hooks not inhibited) deactivate-mark is set; then the
    /// first-change entry and the modification count.
    pub(crate) fn property_modify_tail(&mut self, buffer: Value, hooks: bool) -> std::result::Result<(), crate::prim::Fault> {
        use crate::prim::Fault;
        let current = self.buffer_cell();
        self.set_buffer_cell(buffer);
        let result = (|| -> std::result::Result<(), Fault> {
            if hooks {
                self.mark_deactivated()?;
            }
            if !self.buffer_state(buffer).map_err(Fault::Error)?.modified() {
                self.record_first_change().map_err(Fault::Error)?;
            }
            let index = buffer.object_index().map_err(Fault::Error)?;
            match self.objects.entry_mut(index) {
                Object::Buffer(b) => b.state.record_change(false),
                Object::ByteBuffer(b) => b.state.record_change(false),
                _ => {}
            }
            Ok(())
        })();
        self.set_buffer_cell(current);
        result
    }

    /// Whether BUFFER keeps undo: its undo list is not t.
    pub(crate) fn keeps_undo(&mut self, buffer: Value) -> std::result::Result<bool, crate::prim::Fault> {
        let index = buffer.object_index().map_err(crate::prim::Fault::Error)?;
        Ok(self.undo_list_of(index) != Value::TRUE)
    }

    /// Install PLAN, recording its undo entries first with UNDO, for a
    /// buffer that keeps undo.
    pub(crate) fn property_install(&mut self, plan: PropertyPlan, undo: bool) -> std::result::Result<(), crate::prim::Fault> {
        use crate::prim::Fault;
        if Self::image_value(plan.object) {
            let (condition, data) = self.read_only_signal(plan.object);
            return Err(Fault::Signal(condition, data));
        }
        let index = plan.object.object_index().map_err(Fault::Error)?;
        if undo {
            let undo = self.property_undo(plan.object, plan.range.clone(), &plan.change)?;
            let current = self.buffer_cell();
            self.set_buffer_cell(plan.object);
            let result = undo.iter().try_for_each(|(beg, end, prop, value)| {
                self.record_property_change(*beg, *end, *prop, *value).map_err(Fault::Error)
            });
            self.set_buffer_cell(current);
            result?;
        }
        let faces = match plan.change {
            Change::Face { face, append } => self.combined_faces(plan.object, plan.range.clone(), face, append),
            _ => Vec::new(),
        };
        let (change, range) = (plan.change, plan.range);
        if let Object::Bytes(bytes) = self.objects.entry_mut(index) {
            let string = Box::new(data::LispString::from_bytes(bytes.clone(), false));
            *self.objects.entry_mut(index) = if string.is_utf8() { Object::String(string) } else { Object::RawString(string) };
        }
        let is_buffer = matches!(self.objects.get(index), Some(Object::Buffer(_) | Object::ByteBuffer(_)));
        self.install_property_change(index, change, range, faces);
        if is_buffer {
            self.display_state.version += 1;
        } else {
            self.display_state.string_written(Some(index));
        }
        Ok(())
    }

    fn install_property_change(
        &mut self,
        index: usize,
        change: Change,
        range: std::ops::Range<ByteOffset>,
        faces: Vec<(std::ops::Range<ByteOffset>, Value)>,
    ) {
        use crate::store_val::{StoreVal, store_key};
        use romacs_store::{PropSet, Typed};
        let bytes = range.start.0..range.end.0;
        match change {
            Change::Reset => match self.objects.entry_mut(index) {
                Object::Buffer(b) => b.prop_reset(),
                Object::ByteBuffer(b) => b.store_mut().reset_props(),
                Object::String(s) | Object::RawString(s) => s.properties.reset(),
                _ => unreachable!(),
            },
            Change::Add(pairs) => {
                let uninterned = pairs.iter().any(|&(k, _)| self.is_uninterned_key(k));
                let mut one = [(romacs_store::Key(0), StoreVal::Nil, Typed::None)];
                let mut many = Vec::new();
                let slice: &[_] = if let [(k, v)] = &*pairs {
                    one[0] = (store_key(*k), self.intern_store_val(*v), Typed::None);
                    &one
                } else {
                    many.extend(pairs.iter().map(|&(k, v)| (store_key(k), self.intern_store_val(v), Typed::None)));
                    &many
                };
                self.apply_prop_put(index, bytes, slice, uninterned);
            }
            Change::Remove(keys) => self.apply_prop_remove(index, bytes, &keys),
            Change::Face { .. } => {
                let fk = store_key(Key::FACE);
                let sv_faces: Vec<_> = faces.into_iter().map(|(r, f)| (r.start.0..r.end.0, self.intern_store_val(f))).collect();
                for (r, f) in sv_faces {
                    self.apply_prop_put(index, r, &[(fk, f, Typed::None)], false);
                }
            }
            Change::Set(pairs) => {
                let uninterned = pairs.iter().any(|&(k, _)| self.is_uninterned_key(k));
                let store_pairs: Vec<_> = pairs.iter().map(|&(k, v)| (store_key(k), self.intern_store_val(v), Typed::None)).collect();
                let set = PropSet::from_pairs(&store_pairs);
                match self.objects.entry_mut(index) {
                    Object::Buffer(b) => { b.prop_set(bytes, set, uninterned); }
                    Object::ByteBuffer(b) => b.prop_set(bytes, set, uninterned),
                    Object::String(s) | Object::RawString(s) => {
                        let len = s.bytes().len();
                        s.properties.set_props(len, bytes, set, uninterned);
                    }
                    _ => unreachable!(),
                }
            }
        }
    }

    fn apply_prop_remove(&mut self, index: usize, bytes: std::ops::Range<usize>, keys: &[Key]) {
        use crate::store_val::store_key;
        let mut one = [romacs_store::Key(0)];
        let mut many = Vec::new();
        let slice: &[_] = if let [k] = keys {
            one[0] = store_key(*k);
            &one
        } else {
            many.extend(keys.iter().map(|&k| store_key(k)));
            &many
        };
        match self.objects.entry_mut(index) {
            Object::Buffer(b) => { b.prop_remove(bytes, slice); }
            Object::ByteBuffer(b) => b.prop_remove(bytes, slice),
            Object::String(s) | Object::RawString(s) => s.properties.remove_keys(bytes, slice),
            _ => unreachable!(),
        }
    }

    fn apply_prop_put(
        &mut self,
        index: usize,
        bytes: std::ops::Range<usize>,
        pairs: &[(romacs_store::Key, crate::store_val::StoreVal, romacs_store::Typed)],
        uninterned: bool,
    ) {
        match self.objects.entry_mut(index) {
            Object::Buffer(b) => { b.prop_put(bytes, pairs, uninterned); }
            Object::ByteBuffer(b) => b.prop_put(bytes, pairs, uninterned),
            Object::String(s) | Object::RawString(s) => {
                let len = s.bytes().len();
                s.properties.put_pairs(len, bytes, pairs, uninterned);
            }
            _ => unreachable!(),
        }
    }

    /// The whole of a property change that runs no Lisp: HOOKS says whether
    /// modification hooks were not inhibited (none being set), UNDO whether
    /// a buffer keeps undo.
    pub(crate) fn property_apply(&mut self, plan: PropertyPlan, hooks: bool, undo: bool) -> std::result::Result<(), crate::prim::Fault> {
        if buffer_object(self, plan.object) { self.property_modify_tail(plan.object, hooks)?; }
        self.property_install(plan, undo)
    }

    /// A property edit on a string, which has no change hooks.
    pub(crate) fn property_edit_now(&mut self, edit: &PropertyEdit, start: Value, end: Value, object: Value) -> crate::prim::Out {
        match self.property_plan(edit, start, end, object, false)? {
            Some(plan) => {
                let undo = buffer_object(self, plan.object) && self.keeps_undo(plan.object)?;
                self.property_apply(plan, false, undo)?;
                Ok(Value::TRUE)
            }
            None => Ok(Value::NIL),
        }
    }

    /// A marker in BUFFER at character POSITION, advancing over text inserted
    /// there with ADVANCES (insertion-type t).
    pub(crate) fn watch_marker(&mut self, buffer: Value, position: i64, advances: bool) -> std::result::Result<Value, crate::prim::Fault> {
        let bias = if advances { romacs_store::Bias::Right } else { romacs_store::Bias::Left };
        let marker = self.allocate_object(Object::Marker(Box::new(crate::annotations::Marker { buffer: Value::NIL, anchor: None, bias, last_position: 0 })));
        let position = Value::integer(position).map_err(crate::prim::Fault::Error)?;
        self.set_marker_object(marker, position, buffer).map_err(crate::prim::Fault::Error)?;
        Ok(marker)
    }
    /// MARKER's position, then point it nowhere.
    pub(crate) fn release_marker(&mut self, marker: Value) -> std::result::Result<i64, crate::prim::Fault> {
        use crate::prim::Fault;
        let position = self.marker_position_value(marker).map_err(Fault::Error)?.as_integer().map_err(Fault::Error)?;
        self.set_marker_object(marker, Value::NIL, Value::NIL).map_err(Fault::Error)?;
        Ok(position)
    }
    /// The byte offset of character POSITION in BUFFER.
    pub(crate) fn byte_position(&self, buffer: Value, position: i64) -> std::result::Result<ByteOffset, crate::prim::Fault> {
        let index = usize::try_from(position - 1).map_err(|_| crate::prim::Fault::Error("position out of range".into()))?;
        match self.object_if(buffer) {
            Some(Object::Buffer(b)) => b.byte_of_char(CharOffset(index)).map_err(|e| crate::prim::Fault::Error(e.to_string())),
            _ => Ok(ByteOffset(index)),
        }
    }
    /// The character position of byte AT in BUFFER.
    pub(crate) fn char_position(&self, buffer: Value, at: ByteOffset) -> std::result::Result<i64, crate::prim::Fault> {
        match self.object_if(buffer) {
            Some(Object::Buffer(b)) => Ok(b.char_of_byte(at).map_err(|e| crate::prim::Fault::Error(e.to_string()))?.0 as i64 + 1),
            _ => Ok(at.0 as i64 + 1),
        }
    }

    /// The run of BUFFER's properties at AT: where it ends, and its
    /// properties as a plist (symbols and values, traced once returned).
    pub(crate) fn property_run_at(&mut self, buffer: Value, at: ByteOffset) -> std::result::Result<(ByteOffset, Value), crate::prim::Fault> {
        use crate::prim::Fault;
        let end = ByteOffset(self.text(buffer).map_err(Fault::Error)?.len_bytes());
        let run_end = if at < end { self.runs_next_change(buffer, at, end) } else { end };
        let items: Vec<Value> = self.runs_properties_at(buffer, at).into_iter().flat_map(|(key, value)| [key.symbol(), value]).collect();
        Ok((run_end, self.list_value(&items)))
    }

    /// add_properties' face combination: a list (other than an anonymous
    /// face, which starts with a keyword) gains FACE in front or, copied, at
    /// the end; a single face becomes a two-element list.
    fn combined_face(&mut self, old: Value, face: Value, append: bool) -> Value {
        let cons = |vm: &mut Self, car, cdr| vm.alloc_cons(car, cdr);
        let anonymous = self.cons_pair(old).ok().is_some_and(|(head, _)| {
            head.index_if(7).and_then(|n| n.checked_sub(1)).and_then(|n| self.symbol_names.get(n)).is_some_and(|n| n.starts_with(':'))
        });
        if self.cons_pair(old).is_ok() && !anonymous {
            if !append { return cons(self, face, old); }
            let items = self.list_values(old).unwrap_or_default();
            let tail = cons(self, face, Value::NIL);
            return items.into_iter().rev().fold(tail, |rest, item| cons(self, item, rest));
        }
        let tail = cons(self, if append { face } else { old }, Value::NIL);
        cons(self, if append { old } else { face }, tail)
    }

    /// verify_interval_modification's hooks: the distinct `modification-hooks'
    /// values of the characters in RANGE of BUFFER, in order.
    pub(crate) fn modification_hooks_in(&mut self, buffer: Value, range: std::ops::Range<ByteOffset>) -> std::result::Result<Vec<Value>, crate::prim::Fault> {
        if self.textget_nowhere(buffer, &[Key::MODIFICATION_HOOKS]) { return Ok(Vec::new()); }
        let runs = self.property_runs(buffer, range, &[Key::MODIFICATION_HOOKS]);
        let current = self.buffer_cell();
        self.set_buffer_cell(buffer);
        let mut hooks = Vec::new();
        let result = runs.iter().try_for_each(|(_, plist)| {
            let value = self.text_property_in(plist, Key::MODIFICATION_HOOKS)?;
            if value != Value::NIL && hooks.last() != Some(&value) { hooks.push(value); }
            Ok(())
        });
        self.set_buffer_cell(current);
        result.map(|()| hooks)
    }

    fn text_property_pairs(
        &self,
        plist: Value,
    ) -> std::result::Result<Vec<(Value, Value)>, crate::prim::Fault> {
        use crate::prim::Fault;
        if plist == Value::NIL {
            return Ok(vec![]);
        }
        if !matches!(self.cons_pair(plist), Ok(_)) {
            return Ok(vec![(plist, Value::NIL)]);
        }
        let mut pairs = Vec::new();
        let mut tail = plist;
        let mut seen = HashSet::default();
        while let Ok((key, rest)) = self.cons_pair(tail) {
            if !seen.insert(tail.0) {
                return Err(Fault::Circular(plist));
            }
            let (value, next) = self
                .cons_pair(rest)
                .map_err(|_| Fault::Error("Odd length text property list".into()))?;
            pairs.push((key, value));
            tail = next;
        }
        Ok(pairs)
    }

    /// The name of KEY's symbol when the initial obarray holds it: what a
    /// format that writes keys by name can read back as the same key.
    pub(crate) fn property_key_name(&self, key: Key) -> Option<&str> {
        let symbol = key.symbol();
        if symbol == Value::NIL {
            return Some("nil");
        }
        if symbol == Value::TRUE {
            return Some("t");
        }
        let slot = symbol.index_if(7)?.checked_sub(1)?;
        let name = self.symbol_names.get(slot)?;
        (self.names.get(name) == Some(&slot)).then_some(name.as_str())
    }

    /// The key of the initial obarray's symbol NAME, if there is one: no
    /// text has a property under a name never interned.
    pub(crate) fn property_key(&self, name: &str) -> Option<Key> {
        match name {
            "nil" => Key::of(Value::NIL),
            "t" => Key::of(Value::TRUE),
            _ => self.names.get(name).and_then(|&slot| Key::of(Value::reference(slot + 1, 7))),
        }
    }

    /// The key of the symbol NAME, interned if need be.
    pub(crate) fn intern_property_key(&mut self, name: &str) -> Key {
        Key::of(self.property_key_symbol(name)).expect("a symbol")
    }

    /// A property's key: its symbol.  GNU takes any object (VM2-FR5-3).
    fn text_property_key(&self, key: Value) -> std::result::Result<Key, crate::prim::Fault> {
        Key::of(key).ok_or_else(|| crate::prim::Fault::Error("text property keys other than symbols are not implemented".into()))
    }

    pub(super) fn text_property_position(
        &self,
        value: Value,
    ) -> std::result::Result<i64, crate::prim::Fault> {
        if let Some(number) = value.integer_value() {
            return Ok(number);
        }
        if let Some(Object::Bignum(number)) = self.object_if(value) {
            return Ok(if number.sign() == num_bigint::Sign::Minus {
                Value::MIN_FIXNUM
            } else {
                Value::MAX_FIXNUM
            });
        }
        if matches!(self.object_if(value), Some(Object::Marker(_))) {
            return self
                .marker_position_value(value)
                .map_err(crate::prim::Fault::Error)?
                .integer_value()
                .ok_or_else(|| crate::prim::Fault::Error("Marker does not point anywhere".into()));
        }
        Err(crate::prim::Fault::Wrong("integer-or-marker-p", value))
    }

    fn text_property_region(
        &self,
        start: Value,
        end: Value,
        object: Value,
    ) -> std::result::Result<Option<Region>, crate::prim::Fault> {
        use crate::prim::Fault;
        // CHECK_STRING_OR_BUFFER comes before the positions.
        let text = self.object_if(object);
        let string = if matches!(text, Some(Object::Buffer(_) | Object::ByteBuffer(_))) { None } else {
            Some(self.str_view(object).ok_or_else(|| Fault::Wrong("buffer-or-string-p", object))?)
        };
        let (a, z) = (
            self.text_property_position(start)?,
            self.text_property_position(end)?,
        );
        if a == z {
            return Ok(None);
        }
        let (a, z) = (a.min(z), a.max(z));
        let range_error = || Fault::Range(start, end);
        let (range, has_intervals, whole) = if let Some(string) = string {
            if a < 0 || z as u64 > string.len() as u64 {
                return Err(range_error());
            }
            let offset = |index| {
                ByteOffset(if string.is_multibyte() {
                    string
                        .chars()
                        .take(index)
                        .map(|code| crate::lstring::char_string(code, &mut [0; 5]))
                        .sum()
                } else {
                    index
                })
            };
            let range = offset(a as usize)..offset(z as usize);
            let has = matches!(text, Some(Object::String(s) | Object::RawString(s)) if s.properties.has_intervals());
            let whole = range.start.0 == 0 && range.end.0 == string.bytes().len();
            (range, has, whole)
        } else {
            if a < 1 {
                return Err(range_error());
            }
            match text {
                Some(Object::Buffer(buffer)) => {
                    let a = buffer
                        .byte_of_char(CharOffset(a as usize - 1))
                        .map_err(|_| range_error())?;
                    let z = buffer
                        .byte_of_char(CharOffset(z as usize - 1))
                        .map_err(|_| range_error())?;
                    if a < buffer.accessible().start || z > buffer.accessible().end {
                        return Err(range_error());
                    }
                    (a..z, buffer.has_intervals(), false)
                }
                Some(Object::ByteBuffer(buffer)) => {
                    let range = ByteOffset(a as usize - 1)..ByteOffset(z as usize - 1);
                    if range.start < buffer.restriction.start || range.end > buffer.restriction.end
                    {
                        return Err(range_error());
                    }
                    (range, buffer.has_intervals(), false)
                }
                _ => unreachable!(),
            }
        };
        Ok(Some(Region { range, chars: (a, z), buffer: string.is_none(), has_intervals, whole }))
    }

    pub(crate) fn text_property_find(
        &self,
        list: Value,
        matches: impl Fn(Value) -> bool,
    ) -> std::result::Result<Option<Value>, crate::prim::Fault> {
        let mut tail = list;
        let mut walk = annotations::TailWalk::new(list);
        // A tail that is no cons ends the walk; testing the tag first spares
        // the error `cons_pair' would format for it.
        while tail.index_if(3).is_some() && let Ok((value, next)) = self.cons_pair(tail) {
            if matches(value) {
                return Ok(Some(value));
            }
            tail = next;
            if walk.cycle(tail) {
                return Err(crate::prim::Fault::Circular(list));
            }
        }
        if tail != Value::NIL {
            return Err(crate::prim::Fault::Wrong("listp", list));
        }
        Ok(None)
    }

    fn text_property_category(
        &mut self,
        category: Value,
        property: Value,
    ) -> std::result::Result<Value, crate::prim::Fault> {
        use crate::prim::Fault;
        let slot = self.known_slot(Known::OverridingPlistEnvironment);
        let environment = self.change_value(slot)?;
        if let Some(entry) = self.text_property_find(environment, |entry| {
            self.cons_pair(entry).is_ok_and(|(key, _)| key == category)
        })? {
            let (_, plist) = self.cons_pair(entry).map_err(Fault::Error)?;
            let value = self.plist_lookup(plist, property);
            if value != Value::NIL {
                return Ok(value);
            }
        }
        self.symbol_property(category, property)
            .map_err(Fault::Error)
    }

    /// textget over one character's properties PLIST (`char_properties'):
    /// the property itself, else its category's, an alias's, or the default.
    pub(crate) fn text_property_in(
        &mut self,
        plist: &[(Key, Value)],
        key: Key,
    ) -> std::result::Result<Value, crate::prim::Fault> {
        use crate::prim::Fault;
        if let Some(value) = plist.property(key) {
            return Ok(value);
        }
        let symbol = key.symbol();
        if let Some(category) = plist.property(Key::CATEGORY)
            && Key::of(category).is_some()
        {
            let value = self.text_property_category(category, symbol)?;
            if value != Value::NIL {
                return Ok(value);
            }
        }
        let (aliases, defaults) = self.textget_variables();
        if let Some(entry) = self.text_property_find(aliases, |entry| {
            entry.index_if(3).is_some() && self.cons_pair(entry).is_ok_and(|(key, _)| key == symbol)
        })? {
            let (_, mut tail) = self.cons_pair(entry).map_err(Fault::Error)?;
            let mut walk = annotations::TailWalk::new(tail);
            while tail.index_if(3).is_some() && let Ok((alias, next)) = self.cons_pair(tail) {
                // GNU aliases consult the direct plist, never the category.
                if let Some(value) = Key::of(alias).and_then(|alias| plist.property(alias))
                    && value != Value::NIL
                {
                    return Ok(value);
                }
                tail = next;
                if walk.cycle(tail) {
                    return Err(Fault::Circular(tail));
                }
            }
        }
        Ok(self.plist_lookup(defaults, symbol))
    }

    /// The properties of BUFFER's character at AT, newest first.
    pub(crate) fn char_properties(&self, buffer: Value, at: ByteOffset) -> Vec<(Key, Value)> {
        self.runs_properties_at(buffer, at)
    }

    /// The property runs of BUFFER over RANGE as `text_property_in' sees
    /// PROPERTIES: each run's start and its characters' values of the keys
    /// that textget reads for them, so a run ends only where one could change.
    pub(crate) fn property_runs(
        &mut self,
        buffer: Value,
        range: std::ops::Range<ByteOffset>,
        properties: &[Key],
    ) -> Vec<(ByteOffset, Vec<(Key, Value)>)> {
        let keys = self.textget_keys(properties);
        let Some(runs) = self.object_prop_runs(buffer) else { return Vec::new() };
        let pool = &self.store_pool;
        match &keys {
            Some(keys) => {
                let mut out = Vec::new();
                let mut at = range.start.0;
                while at < range.end.0 {
                    let next = keys.iter().fold(range.end.0, |lim, &k| {
                        lim.min(runs.single_prop_change(romacs_store::Dir::Forward, at, lim, crate::store_val::store_key(k)).0)
                    });
                    let pairs = runs.at(at).map_or_else(Vec::new, |(set, _)| {
                        keys.iter().filter_map(|&k| set.get(crate::store_val::store_key(k)).map(|p| (k, pool.resolve(&p.value)))).collect()
                    });
                    out.push((ByteOffset(at), pairs));
                    at = next;
                }
                out
            }
            None => runs
                .iter(range.start.0..range.end.0)
                .map(|(r, set)| {
                    let pairs = set.props().iter().map(|p| (crate::store_val::key_from_store(p.key), pool.resolve(&p.value))).collect();
                    (ByteOffset(r.start), pairs)
                })
                .collect(),
        }
    }

    /// The keys `text_property_in' reads for PROPERTIES: each, `category',
    /// and their `char-property-alias-alist' aliases.  None, meaning every
    /// key, when that list is malformed, so its error surfaces as before.
    fn textget_keys(&self, properties: &[Key]) -> Option<Vec<Key>> {
        let aliases = self.textget_variables().0;
        let mut keys = vec![Key::CATEGORY];
        for &property in properties {
            keys.push(property);
            let entry = self.text_property_find(aliases, |entry| entry.index_if(3).is_some() && self.cons_pair(entry).is_ok_and(|(key, _)| key == property.symbol())).ok()?;
            let Some(entry) = entry else { continue };
            let (_, mut tail) = self.cons_pair(entry).ok()?;
            let mut walk = annotations::TailWalk::new(tail);
            while tail.index_if(3).is_some() && let Ok((alias, next)) = self.cons_pair(tail) {
                keys.extend(Key::of(alias));
                tail = next;
                if walk.cycle(tail) {
                    return None;
                }
            }
        }
        Some(keys)
    }

    /// Whether textget reads nil for each of PROPERTIES at every character
    /// of BUFFER: the text has none of them, nor `category`, nor one of
    /// their aliases, and no default gives one.  One look at the text's
    /// keys, whatever its runs; false when in doubt.
    fn textget_nowhere(&self, buffer: Value, properties: &[Key]) -> bool {
        let (aliases, defaults) = self.textget_variables();
        let has_key = |k: Key| self.object_prop_runs(buffer).is_some_and(|r| r.has_prop_key(crate::store_val::store_key(k)));
        if has_key(Key::CATEGORY) || properties.iter().any(|&property| has_key(property)) { return false; }
        // Without an alias or a default, the text's own keys were all there
        // is to ask.
        if aliases == Value::NIL && defaults == Value::NIL { return true; }
        properties.iter().all(|&property| {
            if self.plist_lookup(defaults, property.symbol()) != Value::NIL { return false; }
            let Ok(entry) = self.text_property_find(aliases, |entry| entry.index_if(3).is_some() && self.cons_pair(entry).is_ok_and(|(key, _)| key == property.symbol())) else { return false };
            let Some(Ok((_, mut tail))) = entry.map(|entry| self.cons_pair(entry)) else { return entry.is_none() };
            let mut walk = annotations::TailWalk::new(tail);
            while tail.index_if(3).is_some() && let Ok((alias, next)) = self.cons_pair(tail) {
                if Key::of(alias).is_some_and(has_key) { return false; }
                tail = next;
                if walk.cycle(tail) { return false; }
            }
            true
        })
    }

    /// Whether BUFFER's text has an interval tree (verify_interval_modification
    /// checks nothing without one).
    pub(crate) fn buffer_has_intervals(&self, buffer: Value) -> bool {
        match self.object_if(buffer) {
            Some(Object::Buffer(b)) => b.has_intervals(),
            Some(Object::ByteBuffer(b)) => b.has_intervals(),
            _ => false,
        }
    }

    pub(crate) fn text_property_signal(&mut self, name: &str, data: &[Value]) -> crate::prim::Fault {
        let symbol = Value::reference(self.slot(name) + 1, 7);
        crate::prim::Fault::Signal(symbol, self.list_value(data))
    }

    /// prepare_to_modify_buffer's read-only checks over RANGE of buffer
    /// OBJECT (verify_interval_modification's text-read-only, and
    /// buffer-read-only).
    pub(crate) fn check_text_property_edit(
        &mut self,
        object: Value,
        range: std::ops::Range<ByteOffset>,
    ) -> std::result::Result<(), crate::prim::Fault> {
        let slot = self.known_slot(Known::BufferReadOnly);
        let read_only = self.change_value(slot)?;
        self.check_text_edit(object, range, read_only)
    }

    /// `check_text_property_edit' given `buffer-read-only', which the
    /// caller has read.
    pub(crate) fn check_text_edit(
        &mut self,
        object: Value,
        range: std::ops::Range<ByteOffset>,
        read_only: Value,
    ) -> std::result::Result<(), crate::prim::Fault> {
        // No character reads either property: the buffer's own state decides.
        let nowhere = self.textget_nowhere(object, &[Key::READ_ONLY, Key::INHIBIT_READ_ONLY]);
        if nowhere && read_only == Value::NIL { return Ok(()); }
        let slot = self.known_slot(Known::InhibitReadOnly);
        let inhibit = self.change_value(slot)?;
        let read_only = read_only != Value::NIL && inhibit == Value::NIL;
        if nowhere {
            return if read_only { Err(self.text_property_signal("buffer-read-only", &[object])) } else { Ok(()) };
        }
        let runs = self.property_runs(object, range.clone(), &[Key::READ_ONLY, Key::INHIBIT_READ_ONLY]);
        let first = self.char_properties(object, range.start);
        if read_only && self.text_property_in(&first, Key::INHIBIT_READ_ONLY)? == Value::NIL {
            return Err(self.text_property_signal("buffer-read-only", &[object]));
        }
        let selective = self.cons_pair(inhibit).is_ok();
        let ignore = inhibit != Value::NIL && !selective;
        for (_, plist) in &runs {
            let value = self.text_property_in(plist, Key::READ_ONLY)?;
            let express = self.text_property_in(plist, Key::INHIBIT_READ_ONLY)?
                != Value::NIL
                || (value != Value::NIL
                    && selective
                    && self
                        .text_property_find(inhibit, |item| item == value)?
                        .is_some());
            if value != Value::NIL && !ignore && !express {
                let data = if self.str_view(value).is_some() {
                    vec![value]
                } else {
                    vec![]
                };
                return Err(self.text_property_signal("text-read-only", &data));
            }
            if read_only && !express {
                return Err(self.text_property_signal("buffer-read-only", &[object]));
            }
        }
        Ok(())
    }
}
