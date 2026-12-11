//! GNU keyboard.c's command loop in Rust: `read_key_sequence` (`keyseq.rs`),
//! `read_char` (`read_char.rs`) with the keyremap scans (`keyremap.rs`),
//! over the input stream (`stream.rs`); one pass of `command_loop_1`
//! (`step.rs`) and the turn every command runs in (`turn.rs`). The hooks,
//! `command-execute`, input methods, filters, translation functions and the
//! error shells stay Lisp: the step and the reader call them.
//!
//! The reader is orchestration in the `crate::brand` style, as the host
//! wait is (`host_input.rs`): it holds the permission and never a `Value`
//! across a Lisp call. Its state lives in traced storage, the stream's
//! `KeyseqFrame`s and `Reads`, or a `RootFrame` its caller releases; leaves
//! read it back after each call. Each reading activation keeps its own
//! (`stream::Act`), so a read nested in its Lisp neither overwrites nor
//! drains it. The reader uses `Leaf` (`crate::prim`) as its toolkit of
//! Lisp-level operations on the VM. An escape out of a call comes back as
//! `Err(())` with the escape waiting in `propagated_escape`, and the exit
//! helper (`keyseq::read`) runs the read's cleanup before handing it on.
use crate::known::Known;
use crate::brand::{Gc, Mx};
use crate::gc::RootFrame;
use crate::prim::{Fault, ReadCall, land};
use crate::{Value, Vm, threaded};

pub(crate) mod stream;
mod dispatch;
mod idle;
mod keyremap;
pub(super) mod keyseq;
mod read_char;
mod step;
mod turn;
#[cfg(test)]
mod reader_tests;

pub(crate) use keyseq::{read_key_sequence, read_key_sequence_vs};
pub(crate) use idle::idle_round;
pub(crate) use dispatch::native as native_command;
pub use idle::IdleRound;
pub(crate) use read_char::read_filtered_event;
pub(crate) use step::{command_loop_read, command_loop_step, command_turn, finish, reset};
pub(crate) use turn::{command_loop_prologue, command_loop_recover};
pub(crate) use stream::{MAIN, Reads, Store, StreamId, Streams};
use stream::Act;

impl Vm {
    /// The in-flight command variables parked with its keys.
    pub(crate) fn turn_command_variables(&mut self) -> [Value; 9] {
        TURN_COMMAND_VARIABLES.map(|name| get(self, name))
    }

    pub(crate) fn restore_turn_command_variables(&mut self, values: [Value; 9]) -> crate::Result<()> {
        for (name, value) in TURN_COMMAND_VARIABLES.into_iter().zip(values) {
            put_raw(self, name, value)?;
        }
        Ok(())
    }

    /// The input streams.
    #[inline]
    pub(crate) fn streams(&self) -> &Streams {
        &self.streams
    }
    /// The input streams, to write through `Streams::store`.
    pub(crate) fn streams_mut(&mut self) -> &mut Streams {
        &mut self.streams
    }
    /// The stream current on this mutator: the one its step reads, and the
    /// one Lisp outside a step reads (GNU's `current_kboard`).
    #[inline]
    pub(crate) fn stream(&self) -> StreamId {
        self.mutator.current_stream
    }
    /// STORE to the current stream (`Streams::store`).
    pub(crate) fn store_stream(&mut self, store: Store<'_>) {
        let id = self.stream();
        self.streams.store(id, store);
    }
    /// Whether a Lisp unread queue holds an event, for the host's loop:
    /// `read_char`'s first sources (`take_queued`), read with no Lisp.
    pub fn unread_pending(&mut self) -> bool {
        unread_queues_pending(self)
    }
    /// Clear Lisp's unread input queues (keyboard.c `command_loop_1` on `C-g`).
    pub fn clear_unread_events(&mut self) {
        for name in UNREAD_QUEUES {
            let _ = put_raw(self, name, Value::NIL);
        }
    }
    /// The selected window's buffer made current, as the command loop
    /// makes it before a command.
    ///
    /// # Errors
    /// When the selected window is not a live window.
    pub fn window_buffer_current(&mut self) -> crate::Result<()> {
        step::window_buffer_current(self)
    }
    /// The variable NAME: None while void, else whether it is non-nil. A
    /// host's flag read with no Lisp.
    pub fn variable_non_nil(&mut self, name: &str) -> Option<bool> {
        let slot = self.slot(name);
        match self.variable_value(slot) {
            Ok(value) if value != Value::UNBOUND => Some(value != Value::NIL),
            _ => None,
        }
    }
    /// The number of the input stream current on this mutator.
    pub fn input_stream_current(&self) -> usize {
        self.stream().number()
    }
    /// A new input stream: its number. Refused, as a switch is, while a
    /// read is in progress, a command step runs or a world is built.
    ///
    /// # Errors
    /// A read in progress, a command step running or a world being built.
    pub fn input_stream_open(&mut self) -> std::result::Result<usize, String> {
        self.streams_idle()?;
        Ok(self.streams.open().number())
    }
    /// Whether streams may be opened or switched: no read in progress and
    /// no command step running, whose later writes would go to another
    /// stream, and no world being built. A build has no input streams to
    /// switch, and its tracking notes each access in the current stream
    /// only, so the stream a cell is saved from is always the current one
    /// there (a restriction for builds alone; P2's streams are not built).
    /// A command `Vm::command_event` runs has no step; C4 gives it one.
    fn streams_idle(&self) -> std::result::Result<(), String> {
        if !self.reads.idle() || self.typing_running() {
            return Err("Cannot open or switch input streams while a command is being read or run".into());
        }
        if self.tracking.is_some() {
            return Err("Cannot open or switch input streams while a world is built".into());
        }
        Ok(())
    }
    /// Where the single command's keys start in input stream N's keys
    /// (`this_single_command_key_start`), if there is such a stream.
    pub fn input_stream_single_key_start(&self, n: usize) -> Option<usize> {
        self.streams.id(n).map(|id| self.streams.single_key_start(id))
    }
    /// Make the input stream numbered N current on this mutator: the number
    /// of the one that was. Refused while a read is in progress or a
    /// command step runs, whose later writes would go to the other stream.
    /// No boundary settles the old stream yet (DESIGN §2.7: the switch's
    /// boundary lands with its consumer).
    ///
    /// # Errors
    /// No stream numbered N, a read in progress, a command step running or a
    /// world being built.
    pub fn input_stream_select(&mut self, n: usize) -> std::result::Result<usize, String> {
        let Some(id) = self.streams.id(n) else { return Err(format!("No input stream {n}")) };
        self.streams_idle()?;
        Ok(std::mem::replace(&mut self.mutator.current_stream, id).number())
    }
}

const UNREAD_QUEUES: [Known; 3] = [
    Known::UnreadPostInputMethodEvents,
    Known::UnreadCommandEvents,
    Known::UnreadInputMethodEvents,
];

/// Whether the unread queue NAME holds a cons cell (`pop` only consumes cons
/// cells, matching GNU keyboard.c's `CONSP` checks).
fn unread_queue_pending(vm: &mut Vm, name: Known) -> bool {
    let value = get(vm, name);
    crate::prim::Leaf::new(vm).pair(value).is_some()
}

/// Whether any Lisp unread queue holds a queued event cons cell.
pub(super) fn unread_queues_pending(vm: &mut Vm) -> bool {
    UNREAD_QUEUES.into_iter().any(|name| unread_queue_pending(vm, name))
}

/// A step of the reader: `Err(())` when an escape waits in
/// `propagated_escape` for the reader's caller.
type Done<T> = std::result::Result<T, ()>;
/// The reader's orchestration over the VM.
type M<'m, 'b> = Mx<'m, 'b, Vm>;

/// ERROR, an engine's failure text, as the escape a Lisp caller sees; one
/// already pending stays.
fn escape(vm: &mut Vm, error: String) {
    if vm.mutator.propagated_escape.is_none() {
        signal(vm, Fault::Error(error));
    }
}
/// FAULT as the escape a Lisp caller sees.
fn signal(vm: &mut Vm, fault: Fault) {
    if !matches!(fault, Fault::Escape) {
        let (condition, data) = vm.fault(fault);
        vm.mutator.propagated_escape = Some(crate::threaded::Escape::Signal(condition, data));
    }
}
/// A variable or symbol's name: its text, looked up each time, or a
/// `Known`, whose slot is captured once (`Vm::known_slot`).
trait Named: Copy {
    fn slot(self, vm: &mut Vm) -> usize;
}
impl Named for &str {
    fn slot(self, vm: &mut Vm) -> usize { vm.slot(self) }
}
impl Named for Known {
    fn slot(self, vm: &mut Vm) -> usize { vm.known_slot(self) }
}
impl<T: Named> Named for &T {
    fn slot(self, vm: &mut Vm) -> usize { (*self).slot(vm) }
}
/// The current value of the variable NAME, nil when void.
fn var(vm: &mut Vm, name: impl Named) -> Value {
    let slot = name.slot(vm);
    match vm.variable_value(slot) {
        Ok(value) if value != Value::UNBOUND => value,
        _ => Value::NIL,
    }
}

const TURN_COMMAND_VARIABLES: [Known; 9] = [Known::DeactivateMark, Known::ThisCommandKeysShiftTranslated,
    Known::RomacsCommandLoopLevel, Known::RomacsMinibufLevel, Known::ThisCommand,
    Known::RealThisCommand, Known::ThisOriginalCommand, Known::CurrentPrefixArg, Known::LastCommandEvent];

/// The input-stream cell the variable at SLOT is, when its redirect is that
/// cell's: not while a world build tracks it, nor before its first access
/// resolves it, when the variable's own path reaches the same cell.
fn stream_cell(vm: &Vm, slot: usize) -> Option<u16> {
    match vm.variable_redirects.get(slot) {
        Some(Some(crate::VariableRedirect::Forwarded(crate::forwarded::Fwd::Stream(i)))) => Some(*i),
        _ => None,
    }
}
/// The value of the variable at SLOT in STREAM's cell, or the variable's
/// current value when it is not one (`stream_cell`); nil when void. A cell
/// a world build tracks takes the variable's path, in the current stream,
/// which is STREAM: a build switches no streams (`streams_idle`).
fn read_at(vm: &mut Vm, slot: usize, stream: StreamId) -> Value {
    if let Some(i) = stream_cell(vm, slot) { return vm.streams().cell(stream, i); }
    match vm.variable_value(slot) {
        Ok(value) if value != Value::UNBOUND => value,
        _ => Value::NIL,
    }
}
/// Whether the variable at SLOT holds nil in STREAM's cell, or as a variable
/// when it is not one: nil itself, not void.
fn nil_at(vm: &mut Vm, slot: usize, stream: StreamId) -> bool {
    match stream_cell(vm, slot) {
        Some(i) => vm.streams().cell(stream, i) == Value::NIL,
        None => vm.variable_value(slot).is_ok_and(|value| value == Value::NIL),
    }
}
/// Set the variable at SLOT in STREAM's cell, or the variable when it is
/// not one (`stream_cell`), as GNU's C assigns it, telling no watcher; a
/// tracked cell as `read_at` reads it.
fn write_at(vm: &mut Vm, slot: usize, stream: StreamId, value: Value) -> crate::Result<()> {
    match stream_cell(vm, slot) {
        Some(i) => {
            vm.streams_mut().store(stream, Store::Cell(i, value));
            Ok(())
        }
        None => vm.assign_variable(slot, value),
    }
}
/// The current value of the variable NAME, nil when void: a context cell
/// read from the current stream.
fn get(vm: &mut Vm, name: Known) -> Value {
    let slot = vm.known_slot(name);
    let stream = vm.stream();
    read_at(vm, slot, stream)
}
/// Set the variable NAME as GNU's C assigns it, telling no watcher: the
/// command loop's own writes (DESIGN §2.3). A context cell is written in
/// the current stream through `Streams::store`, as GNU's `kset_*` and
/// `Vthis_command =` assign the KBOARD and the global.
fn put(vm: &mut Vm, name: Known, value: Value) -> Done<()> {
    put_raw(vm, name, value).map_err(|error| escape(vm, error))
}
/// `put`, its failure the engine's text.
fn put_raw(vm: &mut Vm, name: Known, value: Value) -> crate::Result<()> {
    let slot = vm.known_slot(name);
    let stream = vm.stream();
    write_at(vm, slot, stream, value)
}

/// `call-interactively`'s command variables (callint.c:282-299): read
/// from the current stream, and restored into the stream they were read
/// from, whatever stream the interactive spec made current
/// (`restore_command_context`).
const COMMAND_CONTEXT: [Known; 4] = [Known::ThisCommand, Known::ThisOriginalCommand, Known::RealThisCommand, Known::LastCommand];

impl Vm {
    /// `call-interactively`'s saved command variables and
    /// `current-prefix-arg`, from the current stream, and that stream.
    pub(crate) fn command_context(&mut self) -> ([Value; 5], StreamId) {
        let stream = self.stream();
        let mut values = [Value::NIL; 5];
        for (value, name) in values.iter_mut().zip(COMMAND_CONTEXT.iter().chain(&[Known::CurrentPrefixArg])) {
            let slot = self.known_slot(*name);
            *value = read_at(self, slot, stream);
        }
        (values, stream)
    }
    /// callint.c:792-795: the command variables restored into STREAM.
    pub(crate) fn restore_command_context(&mut self, stream: StreamId, values: [Value; 4]) -> crate::Result<()> {
        for (value, name) in values.into_iter().zip(COMMAND_CONTEXT) {
            let slot = self.known_slot(name);
            write_at(self, slot, stream, value)?;
        }
        Ok(())
    }
}
/// Whether NAME is a function, as `fboundp` answers.
fn fboundp_at(vm: &mut Vm, name: Known) -> bool {
    let symbol = vm.known_symbol(name);
    crate::prim::Leaf::new(vm).symbol_function(symbol).is_ok_and(|f| f != Value::NIL)
}
/// Set the variable NAME as GNU's C assigns it. A watched variable is set
/// by a request right after the leaf (`step`, `flush`), before anything else
/// happens, so its watchers run as they did when the reader was Lisp: a leaf
/// makes at most one such write, as its last effect.
fn store(vm: &mut Vm, at: usize, name: impl Named, value: Value) -> Done<()> {
    let slot = name.slot(vm);
    if vm.variable_trapped(vm.indirect_variable(slot)) {
        let act = vm.reads.act(at);
        assert!(act.write.is_none(), "one watched write per reader leaf");
        act.write = Some((slot, value));
        return Ok(());
    }
    if let Err(error) = vm.assign_variable(slot, value) {
        escape(vm, error);
        return Err(());
    }
    Ok(())
}
/// A leaf of the activation AT, then the watched write it left (`store`);
/// one that fails leaves none behind.
fn step<'b, A: crate::brand::Plain, R: crate::brand::Plain>(m: &mut M<'_, 'b>, gc: Gc<'_, 'b>, at: usize, a: A,
    f: impl FnOnce(&mut Vm, A) -> Done<R> + Copy + 'static) -> Done<R> {
    let out = m.leaf(a, f);
    if out.is_err() {
        m.leaf(at, |vm, at| vm.reads.act(at).write = None);
        return out;
    }
    flush(m, gc, at)?;
    out
}
/// The watched write the activation AT's last leaf left, a request whose
/// watchers may run Lisp.
fn flush<'b>(m: &mut M<'_, 'b>, gc: Gc<'_, 'b>, at: usize) -> Done<()> {
    let next = m.leaf(at, |vm, at| vm.reads.act(at).write.take().map(|(slot, value)| (slot, vm.root_frame(&[value]))));
    let Some((slot, frame)) = next else { return Ok(()) };
    let written = threaded::write_from(m, gc, slot, &frame, 0);
    m.leaf((frame, written), |vm, (frame, written)| {
        vm.drop_frame(frame);
        vm.reads.callouts += 1;
        written.map_err(|error| escape(vm, error))
    })
}
/// Call the function and arguments ARGS gives: its value in the activation
/// AT's result.
fn call<'b, A: crate::brand::Plain>(m: &mut M<'_, 'b>, gc: Gc<'_, 'b>, at: usize, a: A,
    args: impl FnOnce(&mut Vm, A) -> Done<Vec<Value>> + Copy + 'static) -> Done<()> {
    let frame = m.leaf(a, move |vm, a| args(vm, a).map(|values| vm.root_frame(&values)))?;
    called(m, gc, at, frame)
}
/// The function rooted first in FRAME called on the rest, FRAME released:
/// its value in the activation AT's result.
fn called<'b>(m: &mut M<'_, 'b>, gc: Gc<'_, 'b>, at: usize, frame: RootFrame) -> Done<()> {
    let outcome = threaded::call_frame(m, gc, &frame, at, |vm, at, value| match value {
        Ok(value) => {
            vm.reads.act(at).result = value;
            Ok(())
        }
        Err(error) => {
            escape(vm, error);
            Err(())
        }
    });
    m.leaf(frame, |vm, frame| {
        vm.drop_frame(frame);
        vm.reads.callouts += 1;
    });
    outcome
}
/// The function rooted first in ARGS called on the rest, ARGS released: its
/// value at SLOT of OUT, when OUT is given.
fn call_to<'b>(m: &mut M<'_, 'b>, gc: Gc<'_, 'b>, args: RootFrame, out: Option<(&RootFrame, usize)>) -> Done<()> {
    let outcome = threaded::call_frame(m, gc, &args, out, |vm, out, value| match value {
        Ok(value) => {
            if let Some((out, slot)) = out { vm.set_rooted(out, slot, value); }
            Ok(())
        }
        Err(error) => {
            escape(vm, error);
            Err(())
        }
    });
    m.leaf(args, |vm, args| {
        vm.drop_frame(args);
        vm.reads.callouts += 1;
    });
    outcome
}
/// The arguments of a call the loop makes by `Known`: at most two, rooted
/// with the function in one frame, with no list built for them.
pub(super) struct Args {
    values: [Value; 2],
    count: usize,
}

impl Args {
    pub(super) fn none() -> Self {
        Self { values: [Value::NIL; 2], count: 0 }
    }
    pub(super) fn one(a: Value) -> Self {
        Self { values: [a, Value::NIL], count: 1 }
    }
}

/// Run BODY in a fresh non-command busy scope (first `C-g` queues as key 7;
/// a second while still running force-quits), saving and restoring the outer
/// `BusyState` (including its `defer_first` flag) on every exit.
pub(crate) fn non_command_scope<'b, T>(
    m: &mut M<'_, 'b>,
    gc: Gc<'_, 'b>,
    body: impl FnOnce(&mut M<'_, 'b>, Gc<'_, 'b>) -> T,
) -> T {
    let saved = m.leaf((), |vm, ()| vm.enter_non_command_scope().as_u8());
    let outcome = body(m, gc);
    m.leaf(saved, |vm, saved| vm.restore_busy_state(crate::quit::BusyState::from_u8(saved)));
    outcome
}

/// `call` with the variables NAMES bound to the values BIND gives, as `let`
/// binds them, around the call.
fn call_bound<'b, A: crate::brand::Plain + Copy>(m: &mut M<'_, 'b>, gc: Gc<'_, 'b>, at: usize, names: &'static [&'static str], a: A,
    bind: impl FnOnce(&mut Vm, A) -> Done<Vec<Value>> + Copy + 'static,
    args: impl FnOnce(&mut Vm, A) -> Done<Vec<Value>> + Copy + 'static) -> Done<()> {
    let values = m.leaf(a, move |vm, a| bind(vm, a).map(|values| vm.root_frame(&values)))?;
    bound(m, gc, names, values, |m, gc| call(m, gc, at, a, args))
}
/// BODY with the variables NAMES bound to VALUES, as `let` binds them:
/// unbound after it, or unwound when it escapes. VALUES is released.
fn bound<'b>(m: &mut M<'_, 'b>, mut gc: Gc<'_, 'b>, names: &[&'static str], values: RootFrame,
    body: impl FnOnce(&mut M<'_, 'b>, Gc<'_, 'b>) -> Done<()>) -> Done<()> {
    let mark = m.leaf((), |vm, ()| vm.mutator.dynamic.len());
    let mut bound = Ok(());
    for (i, name) in names.iter().enumerate() {
        let slot = m.leaf(*name, Vm::slot);
        bound = threaded::bind_from(m, gc.by_ref(), slot, &values, i);
        if bound.is_err() { break; }
    }
    let outcome = match bound {
        Ok(()) => body(m, gc.by_ref()),
        Err(error) => {
            m.leaf(error, escape);
            Err(())
        }
    };
    let restored = restore(m, gc, mark, outcome, false);
    m.leaf(values, Vm::drop_frame);
    restored
}
/// The bindings above MARK restored after a body that ended with OUTCOME,
/// by request, so their watchers may run Lisp and collect: unbound after a
/// normal end, unwound under an escape, which an escape a watcher makes
/// replaces when REPLACE, as an engine's unwinding of a `let` does.
fn restore<'b>(m: &mut M<'_, 'b>, gc: Gc<'_, 'b>, mark: usize, outcome: Done<()>, replace: bool) -> Done<()> {
    let unbound = if outcome.is_ok() {
        threaded::unbind_to(m, gc, mark)
    } else if replace {
        threaded::unwind_replacing_to(m, gc, mark);
        Ok(())
    } else {
        threaded::unwind_to(m, gc, mark);
        Ok(())
    };
    m.leaf((outcome, unbound), |vm, (outcome, unbound)| {
        outcome?;
        unbound.map_err(|error| escape(vm, error))
    })
}
/// The Lisp half of the command loop (`prims/keyboard.rs`), evaluated now
/// unless it is: the reader calls its host and batch waits, its echo and
/// its macro recording. The keymaps it reads (`special-event-map`, C
/// variables in GNU) are installed first, on the first read and not with
/// the prelude, which GNU's subr.el follows (keymap.rs `ensure_keymaps`).
fn ensure_lisp_half<'b>(m: &mut M<'_, 'b>, gc: Gc<'_, 'b>, at: usize) -> Done<()> {
    let installed = m.leaf((), |vm, ()| {
        vm.ensure_keymaps();
        crate::prim::prims::keyboard::is_installed(&mut crate::prim::Leaf::new(vm)).unwrap_or(false)
    });
    if installed { return Ok(()); }
    call(m, gc, at, (), |vm, ()| {
        let form = crate::prim::prims::keyboard::lisp_half_form(vm).map_err(|fault| signal(vm, fault))?;
        let eval = vm.intern("eval");
        Ok(vec![eval, form, Value::TRUE])
    })
}
/// A string's character as `aref` gives it: a raw byte (`CHAR_BYTE8_P`) is
/// the byte itself.
fn byte_char(c: i64) -> i64 {
    if (0x3f_ff80..=0x3f_ffff).contains(&c) { c - 0x3f_ff00 } else { c }
}
/// A reading activation around BODY: pushed, then popped on every exit;
/// BODY's outcome, its value wherever BODY put it.
fn activation_value<'b>(m: &mut M<'_, 'b>, gc: Gc<'_, 'b>,
    body: impl FnOnce(&mut M<'_, 'b>, Gc<'_, 'b>, usize) -> Done<()>) -> Done<()> {
    let at = m.leaf((), |vm, ()| vm.reads.push(Act::new(None)));
    let outcome = body(m, gc, at);
    m.leaf(at, |vm, at| vm.reads.pop(at));
    outcome
}
/// A reading primitive's activation around BODY: pushed, then popped on
/// every exit, BODY's value (or escape) landed in OUT.
fn activation<'b>(m: &mut M<'_, 'b>, gc: Gc<'_, 'b>, out: &RootFrame,
    body: impl FnOnce(&mut M<'_, 'b>, Gc<'_, 'b>, usize) -> Done<()>) -> bool {
    let outcome = activation_value(m, gc, body);
    m.leaf((out, outcome), |vm, (out, outcome)| {
        let value = vm.rooted(out, 0);
        landed(vm, out, outcome.map(|()| value))
    })
}

/// A reading primitive's end: its value, or the escape that waits, to OUT.
fn landed(vm: &mut Vm, out: &RootFrame, outcome: Done<Value>) -> bool {
    land(vm, out, outcome.map_err(|()| Fault::Escape))
}
/// The argument at I of a reading primitive's call, nil past its count.
fn arg(vm: &Vm, (start, argc): (usize, usize), i: usize) -> Value {
    if i < argc { vm.mutator.stack[start + i] } else { Value::NIL }
}
/// A reading primitive's arguments' place, plain.
fn place(call: &ReadCall<'_, '_, '_, '_>) -> (usize, usize) {
    (call.start, call.argc)
}
