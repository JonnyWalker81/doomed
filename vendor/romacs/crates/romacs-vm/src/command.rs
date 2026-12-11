//! Owned command boundary. Lisp-visible state stays in ordinary traced slots.
use super::*;
use crate::brand::{Gc, Mx};
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandEvent {
    Character(i64),
    Named(String),
    /// A wheel or button event at a pixel of the top frame: the reader
    /// makes it Lisp's event, its position and click count with it
    /// (`romacs--pointer-event').
    Pointer(PointerEvent),
}
impl CommandEvent {
    /// The key as the keymaps' event, or None for a pointer.
    pub(super) fn key_value(&self, vm: &mut Vm) -> Option<Result<Value>> {
        Some(match self {
            Self::Character(code) => Value::integer(*code),
            Self::Named(name) => Ok(vm.intern(name)),
            Self::Pointer(_) => return None,
        })
    }
}
/// What the pointer did at (X, Y) of the top-level frame, in its pixels.
/// MODIFIERS is the event symbol's modifier prefix (`C-M-').
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PointerEvent {
    pub x: i32,
    pub y: i32,
    pub modifiers: String,
    pub action: PointerAction,
}
/// A button's edge, or a wheel turned LINES lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerAction {
    Press(u32),
    Release(u32),
    Wheel { direction: &'static str, lines: u32 },
}
impl PointerAction {
    /// The symbol's base: `down-mouse-1', `mouse-1', `wheel-down'.
    #[must_use]
    pub fn base(self) -> String {
        match self {
            Self::Press(button) => format!("down-mouse-{button}"),
            Self::Release(button) => format!("mouse-{button}"),
            Self::Wheel { direction, .. } => format!("wheel-{direction}"),
        }
    }
    fn lines(self) -> u32 {
        match self { Self::Wheel { lines, .. } => lines, _ => 1 }
    }
}
impl PointerEvent {
    /// The event as the reader's Lisp takes it, which makes it a mouse
    /// event: `(romacs-pointer PREFIX BASE X Y LINES AGE)', PREFIX and BASE
    /// symbols, PREFIX nil for none, AGE the milliseconds since it arrived.
    pub(super) fn value(&self, vm: &mut Vm, age: std::time::Duration) -> Result<Value> {
        let head = vm.intern("romacs-pointer");
        let prefix = if self.modifiers.is_empty() { Value::NIL } else { vm.intern(&self.modifiers) };
        let base = vm.intern(&self.action.base());
        let (x, y) = (Value::integer(i64::from(self.x))?, Value::integer(i64::from(self.y))?);
        let lines = Value::integer(i64::from(self.action.lines()))?;
        let age = Value::integer(i64::try_from(age.as_millis()).unwrap_or(i64::MAX >> 3))?;
        Ok(vm.list_value(&[head, prefix, base, x, y, lines, age]))
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSignal {
    pub condition: String,
    pub data: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandOutcome {
    pub command: Option<String>,
    pub signal: Option<CommandSignal>,
    pub bell: bool,
    pub message: Option<String>,
    pub redisplay: bool,
}
fn sym(s: &str) -> Form {
    Form::Sym(s.into())
}
/// A lambda's executable FORMS, never empty: GNU's `function' makes an
/// empty body `(nil)'. A body that has forms is borrowed as it is.
fn executable_forms(forms: &[Form]) -> std::borrow::Cow<'_, [Form]> {
    if forms.is_empty() { std::borrow::Cow::Owned(vec![sym("nil")]) } else { std::borrow::Cow::Borrowed(forms) }
}
fn call(s: &str, a: Vec<Form>) -> Form {
    Form::List(std::iter::once(sym(s)).chain(a).collect())
}
fn quote(f: Form) -> Form {
    call("quote", vec![f])
}
/// A signal as text: its condition and its data.
type SignalText = (String, String);
/// What `romacs--host-command` came to: the command it ran and the signal
/// it ended in, or None for a park at a wait, its turn waiting (`park.rs`).
pub(crate) type HostRan = Option<(Option<String>, Option<SignalText>)>;
/// keyboard.c `command_loop_2` for one command through ENTRY,
/// `romacs--run-host-command` or `romacs--run-transport-command`: the
/// command it ran and the signal it ended in. It holds the permission and
/// no Value (`crate::brand`): the value goes straight to a leaf.
fn run_host_command<'b>(mut m: Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, entry: &'static str) -> Result<HostRan> {
    let frame = m.leaf(entry, |vm, entry| {
        let f = vm.intern(entry);
        vm.root_frame(&[f])
    });
    let ran = threaded::call_frame(&mut m, gc, &frame, (), host_outcome);
    m.leaf(frame, Vm::drop_frame);
    ran
}

/// `romacs--host-command`'s (COMMAND . ERROR) as text: COMMAND nil for a
/// key that ran no command, ERROR nil or (CONDITION . DATA). A run whose
/// engine parked (`MutatorRest::parked_engine`) has no value yet.
pub(crate) fn host_outcome(vm: &mut Vm, (): (), ran: Result<Value>) -> Result<HostRan> {
    let ran = ran?;
    if vm.mutator_rest.parked_engine.is_some() { return Ok(None); }
    let (command, error) = vm.cons_pair(ran)?;
    let command = if command == Value::NIL { None } else { Some(vm.display(command)?) };
    let signal = if error == Value::NIL { None } else {
        let (condition, data) = vm.cons_pair(error)?;
        Some((vm.display(condition)?, vm.display(data)?))
    };
    Ok(Some((command, signal)))
}
impl Vm {
    pub(super) fn form_is_string(&self, form: &Form) -> bool {
        match form {
            Form::String(_) | Form::Bytes(_) => true,
            Form::Object(object) => object.value(self).is_ok_and(|value| self.str_view(value).is_some()),
            _ => false,
        }
    }
    /// A lambda expression, compiled as GNU `Ffunction' (eval.c:575-623) builds
    /// an interpreted closure: after an optional docstring (a string with more
    /// body after it, or `(:documentation FORM)'), a leading `(interactive
    /// SPEC . MODES)' is taken out of the body and becomes the closure's
    /// interactive spec, `[SPEC MODES]' when MODES is non-nil, as
    /// make-interpreted-closure makes CLOSURE_INTERACTIVE (`command-modes'
    /// reads MODES; `interactive-form' gives SPEC alone).
    /// For a `defun' body, GNU's `defun' macro (byte-run.el) also lets the
    /// `declare' forms come before it. VM2 closures have no
    /// CLOSURE_INTERACTIVE slot, so the spec is registered against the closure
    /// object by `#:vm2-set-interactive-form', with a thunk compiled in the
    /// same lexical environment when SPEC must be evaluated (callint.c:309-319
    /// evaluates it in the closure's environment).
    pub(super) fn closure(
        &mut self,
        builder: &mut Builder,
        args: &Form,
        body: &[Form],
        definition: bool,
        exposed: bool,
    ) -> Result<usize> {
        let head_is = |form: Option<&Form>, name: &str| match form {
            Some(Form::List(items) | Form::Dotted(items, _)) => {
                matches!(items.first(), Some(Form::Sym(s)) if s == name)
            }
            _ => false,
        };
        let params = args.list()?;
        // `defun' (byte-run.el:462-487) first takes its metadata forms in any
        // order, as `byte-run--parse-body' does (byte-run.el:324-356): the
        // first docstring (a string with more body, or `(:documentation
        // FORM)') unless a `declare' or `interactive' came before it, the
        // `declare' forms, and the first `interactive'. Out-of-order or
        // repeated ones are dropped (GNU warns). It rebuilds the lambda as
        // DOC, INTERACTIVE, BODY, with `(nil)' for an empty body.
        let parsed: Vec<Form>;
        let body: &[Form] = if definition {
            let (mut doc, mut declared, mut iform, mut j) = (None, false, None, 0);
            while let Some(form) = body.get(j) {
                let docstring = self.form_is_string(form) && j + 1 < body.len()
                    || head_is(Some(form), ":documentation");
                if docstring {
                    if doc.is_none() && !declared && iform.is_none() {
                        doc = Some(form.clone());
                    }
                } else if head_is(Some(form), "declare") {
                    declared |= iform.is_none();
                } else if head_is(Some(form), "interactive") {
                    iform.get_or_insert_with(|| form.clone());
                } else {
                    break;
                }
                j += 1;
            }
            let mut rebuilt: Vec<Form> = doc.into_iter().chain(iform).chain(body[j..].iter().cloned()).collect();
            if rebuilt.is_empty() {
                rebuilt.push(sym("nil"));
            }
            parsed = rebuilt;
            &parsed
        } else {
            body
        };
        // `(:documentation FORM)': GNU evaluates FORM when the closure is
        // made (eval_sub, eval.c:594-600) and takes it out of the body. VM2
        // retains the resulting object in CLOSURE_DOC_STRING, as it does a
        // string docstring taken from the body below.
        let (mut doc_register, body) = if head_is(body.first(), ":documentation") {
            (Some(self.closure_documentation(builder, &body[0])?), &body[1..])
        } else {
            (None, body)
        };
        let documented = doc_register.is_some();
        let i = match body.first() {
            Some(form) if self.form_is_string(form) && !documented && body.len() > 1 => 1,
            _ => 0,
        };
        if i == 1 {
            let doc = self.literal(&body[0])?;
            let register = builder.reg();
            builder.emit(Op::Const(register, doc));
            doc_register = Some(register);
        }
        // The metadata is parsed once, here, as Ffunction parses it: what
        // follows the docstring and the interactive form is the executable
        // body, all that compiling, a lazy body and the closure's key see.
        let interactive = head_is(body.get(i), "interactive");
        let executable = executable_forms(&body[i + usize::from(interactive)..]);
        let iform = interactive.then(|| &body[i]);
        self.closure_tail(builder, params, doc_register, iform, &crate::node::form_nodes(&executable), exposed)
    }
    /// The register of the docstring a `(:documentation FORM)' element
    /// DOCUMENTATION makes: FORM evaluated.
    pub(super) fn closure_documentation(&mut self, builder: &mut Builder, documentation: &Form) -> Result<usize> {
        let doc = match documentation {
            // Fcar (XCDR (docstring)): a dotted tail after FORM is ignored.
            Form::List(items) | Form::Dotted(items, _) if items.len() >= 2 => items[1].clone(),
            Form::List(_) => sym("nil"),
            // `(:documentation . X)': Fcar of the atom X signals as GNU's does.
            other => call("car", vec![call("cdr", vec![quote(other.clone())])]),
        };
        self.expr(builder, &doc)
    }
    /// A closure of PARAMS and its EXECUTABLE body, its metadata parsed
    /// (`closure'): the docstring in DOC_REGISTER, the interactive form
    /// IFORM.
    pub(super) fn closure_tail(
        &mut self,
        builder: &mut Builder,
        params: &[Form],
        doc_register: Option<usize>,
        iform: Option<&Form>,
        executable: &[crate::node::Node<'_>],
        exposed: bool,
    ) -> Result<usize> {
        let Some(iform) = iform else {
            let result = self.lambda_with_metadata(builder, params, executable, exposed)?;
            return Ok(if let Some(doc) = doc_register { self.closure_native_call(builder, Primitive::ClosureDocument, &[result, doc]) } else { result });
        };
        // make-interpreted-closure (eval.c:539-544): the spec is (car (cdr
        // IFORM)); a non-nil cdr after it is MODES, kept with it as
        // [SPEC MODES]; `(interactive . X)' with X not a list signals `listp'.
        let (spec, modes) = match iform {
            Form::List(items) => (
                items.get(1).cloned().unwrap_or_else(|| sym("nil")),
                (items.len() > 2).then(|| Form::List(items[2..].to_vec())),
            ),
            Form::Dotted(items, tail) if items.len() >= 2 => (
                items[1].clone(),
                Some(if items.len() > 2 { Form::Dotted(items[2..].to_vec(), tail.clone()) } else { (**tail).clone() }),
            ),
            Form::Dotted(_, tail) => {
                return self.expr(builder, &call("car", vec![quote((**tail).clone())]));
            }
            _ => unreachable!("head_is matched a list"),
        };
        let thunk = match &spec {
            form if self.form_is_string(form) => sym("nil"),
            Form::Sym(s) if s == "nil" => sym("nil"),
            form => call("function", vec![Form::List(vec![sym("lambda"), Form::List(vec![]), form.clone()])]),
        };
        // One slot value, registered and in the closure's slot 5, as GNU's
        // closure holds it once. [SPEC MODES] is a fresh vector for each
        // closure, as make-interpreted-closure's Fvector makes it.
        // The closure's key covers the spec and modes (`closure_key_extra').
        let key_extra = vec![spec.clone(), modes.clone().unwrap_or_else(|| sym("nil"))];
        let spec_value = self.literal(&spec)?;
        let spec_reg = builder.reg();
        builder.emit(Op::Const(spec_reg, spec_value));
        let spec_reg = match modes {
            Some(modes) => {
                let modes_value = self.literal(&modes)?;
                let modes_reg = builder.reg();
                builder.emit(Op::Const(modes_reg, modes_value));
                self.closure_native_call(builder, Primitive::Vector, &[spec_reg, modes_reg])
            }
            None => spec_reg,
        };
        let saved_captures = std::mem::replace(&mut self.mutator.keep_captures, exposed);
        self.mutator.closure_key_extra = key_extra;
        let parts = self.lambda(builder, params, executable)
            .and_then(|closure| Ok((closure, self.expr(builder, &thunk)?)));
        self.mutator.closure_key_extra.clear();
        self.mutator.keep_captures = saved_captures;
        let (closure, thunk) = parts?;
        let register = crate::prim::subr_named("#:vm2-set-interactive-form").expect("registration subr");
        let result = Self::native_call(builder, register, &[closure, spec_reg, thunk]);
        let result = if exposed { self.expose_closure(builder, params, executable, result)? } else { result };
        let doc = match doc_register { Some(doc) => doc, None => { let doc = builder.reg(); builder.emit(Op::Const(doc, Value::NIL)); doc } };
        Ok(self.closure_native_call(builder, Primitive::ClosureDocument, &[result, doc, spec_reg]))
    }
    pub(super) fn initialize_command_bindings(&mut self, global: Value) {
        for (code, name) in [
            (1, "beginning-of-line"),
            (2, "backward-char"),
            (4, "delete-char"),
            (5, "end-of-line"),
            (6, "forward-char"),
            (8, "delete-backward-char"),
            (127, "delete-backward-char"),
            (10, "self-insert-command"),
            (13, "self-insert-command"),
        ] {
            let command = self.intern(name);
            self.keymap_store(global, Value::integer(code).unwrap(), command, false)
                .unwrap();
        }
        for (low, high) in [(32, 126), (160, 0x10ffff)] {
            let range =
                self.keymap_cons(Value::integer(low).unwrap(), Value::integer(high).unwrap());
            let command = self.intern("self-insert-command");
            self.keymap_store(global, range, command, false).unwrap();
        }
        for (event, name) in [
            ("left", "backward-char"),
            ("right", "forward-char"),
            ("home", "beginning-of-line"),
            ("end", "end-of-line"),
            ("delete", "delete-char"),
            ("backspace", "delete-backward-char"),
        ] {
            let event = self.intern(event);
            let command = self.intern(name);
            self.keymap_store(global, event, command, false).unwrap();
        }
    }
    /// One command whose keys the command loop reads
    /// (`romacs--run-host-command`): from the unread queues, a keyboard
    /// macro, then the host keyboard. What ran, and the signal it ended in,
    /// reported by the loop's error report as any command's; every outcome
    /// requests redraw. The host GUI calls it whenever input waits.
    ///
    /// # Errors
    /// When the command loop cannot run, and when a signal leaves the loop's
    /// own error report (a `command-error-function` that signals): the loop's
    /// top reset is then skipped, as for the live GUI.
    pub fn host_command(&mut self) -> Result<CommandOutcome> {
        // REENTRY(run_command_step, boundary): the host request holds no Lisp value
        self.run_command_step("romacs--run-host-command")
    }
    pub(super) fn run_command_step(&mut self, entry: &'static str) -> Result<CommandOutcome> {
        let owns_owner = self.owner_turns.owner.is_none();
        let ran = threaded::toplevel(self, entry, run_host_command);
        self.end_command(ran, owns_owner)
    }
    /// A host command's end, RAN what it came to: the owner it set cleared
    /// when OWNS_OWNER, and its outcome. Only a parkable run parks.
    pub(super) fn end_command(&mut self, ran: Result<HostRan>, owns_owner: bool) -> Result<CommandOutcome> {
        let ran = ran.map(|ran| ran.expect("only a parkable host command parks"));
        // An embedder's request ends as `eval_source`'s does: a pending escape
        // retired, a collection due served, then what collections left.
        // REENTRY(finish_request, collector): the outcome is owned text, no Value is held
        let finished = self.finish_request(ran.as_ref().map(|_| Value::NIL).map_err(Clone::clone));
        if owns_owner { self.clear_command_owner(); }
        self.finish_turn_exit();
        finished?;
        let (command, signal) = ran?;
        let signal = signal.map(|(condition, data)| CommandSignal { condition, data });
        let message = signal.as_ref().map(|s| format!("{}: {}", s.condition, s.data));
        Ok(CommandOutcome { command, bell: signal.is_some(), signal, message, redisplay: true })
    }
    /// One complete key sequence, EVENTS, run as a command for an embedder
    /// with no host keyboard: queued as host keys, (t . EVENT), ahead of
    /// `unread-command-events`, and read by the command loop
    /// (`romacs--run-transport-command`). A read past them ends input at once
    /// (`romacs--queue-transport`): a lone prefix ends so, as a batch read
    /// with nothing left does, and so does a recursive edit a command enters.
    ///
    /// # Errors
    /// For an event no key can be (a negative character, an empty name), and
    /// as `host_command`.
    pub fn command_keys(&mut self, events: &[CommandEvent]) -> Result<CommandOutcome> {
        self.queue_command_keys(events)?;
        // REENTRY(run_command_step, boundary): the transport events are in the VM's unread queue
        self.run_command_step("romacs--run-transport-command")
    }

    pub(super) fn queue_command_keys(&mut self, events: &[CommandEvent]) -> Result<()> {
        let unread = self.slot("unread-command-events");
        let mut queue = self.variable_value(unread)?;
        if queue == Value::UNBOUND { queue = Value::NIL; }
        // Nothing is queued until the write below, so a bad event leaves no trace.
        for event in events.iter().rev() {
            let event = match event {
                CommandEvent::Character(c) if *c < 0 => return Err("invalid event".into()),
                CommandEvent::Character(c) => Value::integer(*c)?,
                CommandEvent::Named(name) if name.is_empty() => return Err("empty event symbol".into()),
                CommandEvent::Named(name) => self.intern(name),
                CommandEvent::Pointer(_) => return Err("a pointer event needs a host keyboard".into()),
            };
            let key = self.alloc_cons(Value::TRUE, event);
            queue = self.alloc_cons(key, queue);
        }
        // A native write, telling no watcher, as GNU's C stores unread events.
        self.assign_variable(unread, queue)
    }
    /// EVENT as one complete key sequence (`command_keys`).
    ///
    /// # Errors
    /// As `command_keys`.
    pub fn command_event(&mut self, event: CommandEvent) -> Result<CommandOutcome> {
        self.command_keys(std::slice::from_ref(&event))
    }
}

impl Vm {
    /// record_char for an event, or with COMMAND the command loop's
    /// (nil . COMMAND), as the Lisp half reads them. Only the shapes
    /// `RecentKey' holds are recorded: characters, symbol events and symbol
    /// commands; a mouse event or an anonymous command is left out.
    pub(crate) fn record_recent_value(&mut self, value: Value, command: bool) {
        let name = |vm: &Self| value.index_if(7).and_then(|i| vm.symbol_names.get(i.checked_sub(1)?)).cloned();
        let key = if command {
            if value == Value::NIL { Some(RecentKey::Command("nil".into())) } else { name(self).map(RecentKey::Command) }
        } else if let Some(c) = value.integer_value() {
            Some(RecentKey::Char(c))
        } else {
            name(self).map(RecentKey::Event)
        };
        if let Some(key) = key { self.record_recent_key(key); }
    }
    /// record_char: keep the last `lossage_limit' entries.
    fn record_recent_key(&mut self, key: RecentKey) {
        self.recent_keys.push_back(key);
        self.set_lossage_limit(self.lossage_limit);
    }
    /// update_recent_keys: keep at most LIMIT entries, the newest.
    pub(crate) fn set_lossage_limit(&mut self, limit: usize) {
        self.lossage_limit = limit;
        while self.recent_keys.len() > limit { self.recent_keys.pop_front(); }
    }
    pub(crate) fn lossage_limit(&self) -> usize { self.lossage_limit }
    /// Frecent_keys: the recorded input events, oldest first, and with
    /// INCLUDE_CMDS the commands as (nil . COMMAND).
    pub(crate) fn recent_keys_value(&mut self, include_commands: bool) -> Value {
        let keys: Vec<RecentKey> = self.recent_keys.iter().cloned().collect();
        let mut values = Vec::with_capacity(keys.len());
        for key in keys {
            match key {
                RecentKey::Char(c) => values.push(Value::integer(c).expect("event fixnum")),
                RecentKey::Event(name) => values.push(self.intern(&name)),
                RecentKey::Command(name) if include_commands => {
                    let command = if name == "nil" { Value::NIL } else { self.intern(&name) };
                    values.push(self.keymap_cons(Value::NIL, command));
                }
                RecentKey::Command(_) => {}
            }
        }
        self.allocate_object(data::Object::Vector(values))
    }
}
