//! Live call metadata. No lexical environment or Lisp source representation is retained.
//! The call stack is two records, merged: the native activations here (calls
//! from Rust, primitives', `apply`'s spreads, hooked calls) and the engine
//! frames of Lisp calls that recorded none (`threaded::Frame::derived`),
//! whose entries are read from the frame. Every reader of the call stack
//! goes through `Cursor`: GNU's backtrace primitives, `backtrace-eval`'s
//! unrewind, the debugger and the profilers.
use super::*;
use crate::threaded::Frame;

/// A point in the merged call stack: the frames and native activations
/// below it. Entries are stacks, so a cursor stays good while what is above
/// it comes and goes, and two cursors taken on one stack are ordered.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, romacs_snapshot::Snapshot)]
pub(super) struct Cursor {
    frames: usize,
    natives: usize,
}
/// The functions of the merged call stack NATIVES and FRAMES make,
/// innermost first, for a reader that holds no `Vm`.
pub(super) fn functions<'a>(natives: &'a [Activation], frames: &'a [Frame]) -> impl Iterator<Item = Value> + 'a {
    let mut at = Cursor { frames: frames.len(), natives: natives.len() };
    std::iter::from_fn(move || {
        let (entry, below) = step(natives, frames, at)?;
        at = below;
        Some(match entry {
            Entry::Native(k) => natives[k].function,
            Entry::Frame(j) => frames[j].call().map_or(Value::NIL, |(function, _)| function),
        })
    })
}
/// One entry of the merged call stack: native activation K, or frame J.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Entry {
    Native(usize),
    Frame(usize),
}
impl Cursor {
    /// Whether ENTRY lies below this point.
    pub fn includes(self, entry: Entry) -> bool {
        match entry {
            Entry::Native(k) => self.natives > k,
            Entry::Frame(j) => self.frames > j,
        }
    }
    /// Whether every entry below OTHER lies below this point too.
    pub fn contains(self, other: Self) -> bool {
        self.frames >= other.frames && self.natives >= other.natives
    }
    /// As a fixnum's worth for `mapbacktrace`'s saved state, 0 standing for
    /// none: frames in the high half, natives in the low.
    pub fn encode(self) -> usize {
        ((self.frames << 31) | self.natives) + 1
    }
    pub fn decode(token: usize) -> Option<Self> {
        let n = token.checked_sub(1)?;
        Some(Self { frames: n >> 31, natives: n & ((1 << 31) - 1) })
    }
}
/// The innermost entry below AT, and the point below it: frame `f - 1` when
/// it is derived and no native was made above it, else the innermost native.
/// A frame whose call recorded a native activation is not an entry: its
/// activation is, and no derived frame below it was entered above that, so
/// the natives above it are entries without a look further down. O(1) but
/// for frames that list nothing, each passed once over a walk.
pub(super) fn step(natives: &[Activation], frames: &[Frame], at: Cursor) -> Option<(Entry, Cursor)> {
    debug_assert!(at.natives <= natives.len(), "a cursor within the stack");
    for (j, frame) in frames[..at.frames].iter().enumerate().rev() {
        let Some((floor, derived)) = frame.floor() else { continue };
        if at.natives > floor {
            return Some((Entry::Native(at.natives - 1), Cursor { frames: j + 1, natives: at.natives - 1 }));
        }
        if derived && frame.listed() {
            return Some((Entry::Frame(j), Cursor { frames: j, natives: at.natives }));
        }
    }
    let natives = at.natives.checked_sub(1)?;
    Some((Entry::Native(natives), Cursor { frames: 0, natives }))
}
/// The point N entries out from AT's innermost, if it has an entry: N
/// `step`s, each run of natives above a frame passed in one move.
pub(super) fn skip(natives: &[Activation], frames: &[Frame], mut at: Cursor, mut n: usize) -> Option<Cursor> {
    debug_assert!(at.natives <= natives.len(), "a cursor within the stack");
    for (j, frame) in frames[..at.frames].iter().enumerate().rev() {
        let Some((floor, derived)) = frame.floor() else { continue };
        let run = at.natives.saturating_sub(floor);
        if run > n {
            return Some(Cursor { frames: j + 1, natives: at.natives - n });
        }
        at.natives -= run;
        n -= run;
        if derived && frame.listed() {
            let Some(rest) = n.checked_sub(1) else { return Some(Cursor { frames: j + 1, natives: at.natives }) };
            n = rest;
        }
    }
    (at.natives > n).then(|| Cursor { frames: 0, natives: at.natives - n })
}

/// Where a call's arguments are read from, as GNU's `record_in_backtrace`
/// keeps a pointer to the caller's pushed values (bytecode.c `Bcall`).
#[derive(romacs_snapshot::Snapshot)]
pub(super) enum Arguments {
    /// The caller's argument registers: OFFSET..OFFSET+COUNT of the register
    /// file STACK (`Registers::file`; the live one is at `Registers::depth`).
    /// Nothing writes them while the callee runs; widening keeps offsets;
    /// collection forwards them as registers; a nested run sets the whole
    /// stack aside unmoved.
    Registers { stack: usize, offset: usize, count: usize },
    /// Copied into `Backtrace::arguments`: a call through `apply`, whose
    /// spread window a nested `apply` reuses while the callee runs.
    Copied(std::ops::Range<usize>),
}
#[derive(romacs_snapshot::Snapshot)]
pub(super) struct Activation {
    pub token: usize,
    pub function: Value,
    args: Arguments,
    pub dynamic: usize,
}
/// A `save-excursion` in progress, for `backtrace-eval`'s unrewind (GNU
/// SPECPDL_UNWIND_EXCURSION): its marker, the selected window when it
/// showed the marker's buffer (else nil), and where it was made, as the
/// activation count and the binding depth then. The pair orders it against
/// both: one made in a caller just before a call is outside the callee's
/// entry even at the same binding depth. The point is the merged stack's
/// (`Cursor`).
#[derive(romacs_snapshot::Snapshot)]
pub(super) struct Excursion {
    pub marker: Value,
    pub window: Value,
    pub at: Cursor,
    pub dynamic: usize,
}
#[derive(Default, romacs_snapshot::Snapshot)]
pub(super) struct Backtrace {
    pub frames: Vec<Activation>,
    arguments: Vec<Value>,
    next_token: usize,
    /// The named dynamic bindings, as (depth, symbol), in depth order.
    pub bindings: Vec<(usize, Value)>,
    /// The tokens of activations whose debug-on-exit flag is set
    /// (`backtrace-debug`). Tokens are never reused, so a stale one names
    /// no activation.
    exit_flags: std::collections::BTreeSet<usize>,
    /// `exit_flags`' length when its stale tokens were last dropped.
    exit_pruned: usize,
    /// The `save-excursion`s in progress, innermost last.
    pub excursions: Vec<Excursion>,
    /// While a world build observes startup: the token counter, parked here
    /// so that `next_token` stays at its maximum and every call takes the
    /// counter's overflow path, which records the symbol called through.
    /// Symbols are stable slot IDs, so the record needs no tracing.
    observed: Option<(usize, Vec<usize>)>,
}
impl Backtrace {
    /// Continue the VM's activation sequence in the next active turn.
    pub(super) fn hand_off_tokens(&self, next: &mut Self) {
        next.next_token = self.next_token;
    }

    /// Whether `enter_within` can take a call: a token to give and room
    /// for the activation without growing.
    #[inline(always)]
    pub fn has_room(&self) -> bool {
        self.next_token != usize::MAX && self.frames.len() < self.frames.capacity()
    }
    /// Advance the call counter for a derived Lisp call while startup is not
    /// observed (`Vm::call_flags` has `CALL_OBSERVING` clear).
    #[inline(always)]
    pub fn bump_derived_token(&mut self) {
        debug_assert_ne!(self.next_token, usize::MAX);
        self.next_token += 1;
    }
    /// A Lisp call that records no activation, its frame being its entry
    /// (`threaded::Frame::derived`): its token, and the count of native
    /// activations below it. None while startup is observed, whose calls
    /// each record theirs.
    #[inline(always)]
    pub fn derive_call(&mut self) -> Option<usize> {
        if self.next_token == usize::MAX { return None; }
        self.next_token += 1;
        Some(self.frames.len())
    }
    /// `enter` when `has_room`: no call on its path.
    #[inline(always)]
    pub fn enter_within(&mut self, function: Value, args: Arguments, dynamic: usize) -> usize {
        let mark = self.frames.len();
        self.next_token += 1;
        self.frames.push(Activation { token: self.next_token, function, args, dynamic });
        mark
    }
    pub fn enter(
        &mut self,
        function: Value,
        args: Arguments,
        dynamic: usize,
    ) -> usize {
        let mark = self.frames.len();
        let token = match self.next_token.checked_add(1) {
            Some(token) => {
                self.next_token = token;
                token
            }
            None => self.observed_call(function),
        };
        self.frames.push(Activation {
            token,
            function,
            args,
            dynamic,
        });
        mark
    }
    /// Activation MARK's argument window in a register file, (STACK,
    /// OFFSET, COUNT), unless its arguments were copied.
    #[cfg(debug_assertions)]
    pub fn registers_window(&self, mark: usize) -> Option<(usize, usize, usize)> {
        match self.frames.get(mark)?.args {
            Arguments::Registers { stack, offset, count } => Some((stack, offset, count)),
            Arguments::Copied(_) => None,
        }
    }
    /// ARGS copied, for a call whose registers do not outlive its entry.
    pub fn copied(&mut self, args: &[Value]) -> Arguments {
        let start = self.arguments.len();
        self.arguments.extend_from_slice(args);
        Arguments::Copied(start..self.arguments.len())
    }
    /// A call while startup is observed: its token, from the parked counter.
    #[cold]
    #[inline(never)]
    fn observed_call(&mut self, function: Value) -> usize {
        let (counter, calls) = self.observed.as_mut().expect("backtrace token exhausted");
        *counter = counter.checked_add(1).expect("backtrace token exhausted");
        calls.extend(function.index_if(7).and_then(|i| i.checked_sub(1)));
        *counter
    }
    /// Every call entered so far, observed or not.
    pub fn calls_entered(&self) -> usize {
        self.observed.as_ref().map_or(self.next_token, |(counter, _)| *counter)
    }
    /// Whether calls are being observed (`observe`).
    pub fn observing(&self) -> bool {
        self.observed.is_some()
    }
    /// Record the functions every call names, from now until `observed`.
    pub fn observe(&mut self) {
        self.observed = Some((std::mem::replace(&mut self.next_token, usize::MAX), Vec::new()));
    }
    /// The symbols called through since `observe`, in call order, and the
    /// counter back.
    pub fn observed(&mut self) -> Vec<usize> {
        let (counter, calls) = self.observed.take().expect("observing calls");
        self.next_token = counter;
        calls
    }
    pub fn leave(&mut self, mark: usize) {
        // Only an `apply` call copies its arguments (`copied`).
        if self.arguments.is_empty() {
            self.frames.truncate(mark);
            return;
        }
        let copied = self.frames.get(mark..).into_iter().flatten().find_map(|frame| match &frame.args {
            Arguments::Copied(range) => Some(range.start),
            Arguments::Registers { .. } => None,
        });
        if let Some(start) = copied {
            self.arguments.truncate(start);
        }
        self.frames.truncate(mark);
    }
    pub fn bind(&mut self, at: usize, symbol: Value) {
        self.bindings.push((at, symbol));
    }
    pub fn unbind(&mut self, depth: usize) {
        while self.bindings.last().is_some_and(|(at, _)| *at >= depth) {
            self.bindings.pop();
        }
    }
    pub fn visit_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        for frame in &mut self.frames {
            visit(&mut frame.function);
        }
        for value in &mut self.arguments {
            visit(value);
        }
        for (_, symbol) in &mut self.bindings {
            visit(symbol);
        }
        for excursion in &mut self.excursions {
            visit(&mut excursion.marker);
            visit(&mut excursion.window);
        }
    }
    /// The symbol of the named binding at dynamic depth AT, if it has one.
    pub fn binding_symbol(&self, at: usize) -> Option<Value> {
        self.bindings.binary_search_by_key(&at, |(depth, _)| *depth).ok().map(|i| self.bindings[i].1)
    }
    /// The named bindings made at depths START..END.
    pub fn binding_range(&self, start: usize, end: usize) -> &[(usize, Value)] {
        let lo = self.bindings.partition_point(|(at, _)| *at < start);
        let hi = self.bindings.partition_point(|(at, _)| *at < end);
        &self.bindings[lo..hi]
    }
    pub fn debug_on_exit(&self, token: usize) -> bool {
        self.exit_flags.contains(&token)
    }
    /// Whether any activation's debug-on-exit flag is set.
    pub fn has_exit_flags(&self) -> bool {
        !self.exit_flags.is_empty()
    }
    /// Whether an activation from MARK up is flagged debug-on-exit. Tokens
    /// grow with the stack, so those are the tokens from MARK's.
    pub fn exit_flagged_from(&self, mark: usize) -> bool {
        self.frames.get(mark).is_some_and(|frame| self.exit_flags.range(frame.token..).next().is_some())
    }
    /// Drop the flags of the activations from MARK up, which are leaving.
    pub fn drop_exit_flags_from(&mut self, mark: usize) {
        if let Some(frame) = self.frames.get(mark) {
            self.exit_flags.split_off(&frame.token);
        }
    }
    /// GNU set_backtrace_debug_on_exit for the activation TOKEN names. The
    /// tokens of activations that left stay until the set has doubled since
    /// they were last dropped, so a flag costs O(log n) amortized.
    pub fn set_debug_on_exit(&mut self, token: usize, on: bool) {
        if on { self.exit_flags.insert(token); } else { self.exit_flags.remove(&token); }
        if self.exit_flags.len() > 2 * self.exit_pruned.max(32) {
            let frames = &self.frames;
            self.exit_flags.retain(|t| frames.binary_search_by_key(t, |frame| frame.token).is_ok());
            self.exit_pruned = self.exit_flags.len();
        }
    }
    /// A `save-excursion` begins at AT, at binding depth DYNAMIC: record
    /// MARKER and WINDOW there.
    pub fn excursion_begin(&mut self, marker: Value, window: Value, at: Cursor, dynamic: usize) {
        self.excursions.push(Excursion { marker, window, at, dynamic });
    }
    /// The `save-excursion` of MARKER ends: drop its record, and any newer
    /// one an abandoned body left. Returns the window it recorded, nil
    /// without a record.
    pub fn excursion_end(&mut self, marker: Value) -> Value {
        let Some(at) = self.excursions.iter().rposition(|e| e.marker == marker) else { return Value::NIL };
        let window = self.excursions[at].window;
        self.excursions.truncate(at);
        window
    }
}
/// One step of `backtrace-eval`'s unrewind, in the order the stack made
/// them: a dynamic binding at a depth, or an excursion record.
#[derive(Clone, Copy)]
enum Unrewind {
    Binding(usize),
    Excursion(usize),
}
impl Vm {
    /// The point above this mutator's whole call stack.
    pub(super) fn backtrace_top(&self) -> Cursor {
        Cursor { frames: self.mutator_rest.frames.len(), natives: self.mutator.backtrace.frames.len() }
    }
    /// The innermost entry below AT, and the point below it (`step`).
    pub(super) fn backtrace_step(&self, at: Cursor) -> Option<(Entry, Cursor)> {
        step(&self.mutator.backtrace.frames, &self.mutator_rest.frames, at)
    }
    /// The functions of the call stack's entries, innermost first.
    pub(super) fn backtrace_functions(&self) -> impl Iterator<Item = Value> + '_ {
        functions(&self.mutator.backtrace.frames, &self.mutator_rest.frames)
    }
    /// The call stack's entries, innermost first, read as the walk goes.
    pub(super) fn backtrace_entries(&self) -> impl Iterator<Item = Entry> + '_ {
        let mut at = self.backtrace_top();
        std::iter::from_fn(move || {
            let (entry, below) = self.backtrace_step(at)?;
            at = below;
            Some(entry)
        })
    }
    /// The function ENTRY called: a named call's symbol.
    pub(super) fn backtrace_function(&self, entry: Entry) -> Value {
        match entry {
            Entry::Native(k) => self.mutator.backtrace.frames[k].function,
            Entry::Frame(j) => self.mutator_rest.frames[j].call().map_or(Value::NIL, |(function, _)| function),
        }
    }
    /// The binding depth ENTRY was called at.
    pub(super) fn backtrace_dynamic(&self, entry: Entry) -> usize {
        match entry {
            Entry::Native(k) => self.mutator.backtrace.frames[k].dynamic,
            Entry::Frame(j) => self.mutator_rest.frames[j].entry_dynamic(),
        }
    }
    /// The arguments of ENTRY, where they were pushed.
    pub(super) fn backtrace_arguments(&self, entry: Entry) -> &[Value] {
        self.backtrace_arguments_if(entry).expect("an entry's arguments")
    }
    /// `backtrace_arguments' for a reader that must not panic.
    pub(super) fn backtrace_arguments_if(&self, entry: Entry) -> Option<&[Value]> {
        match entry {
            Entry::Native(k) => match &self.mutator.backtrace.frames.get(k)?.args {
                Arguments::Copied(range) => self.mutator.backtrace.arguments.get(range.clone()),
                &Arguments::Registers { stack, offset, count } => {
                    self.mutator.stack.file(stack).get(offset..offset.checked_add(count)?)
                }
            },
            Entry::Frame(j) => self.mutator_rest.frames.get(j)?.call().map(|(_, args)| args),
        }
    }
    /// Whether ENTRY's debug-on-exit flag is set.
    fn backtrace_debug_on_exit(&self, entry: Entry) -> bool {
        match entry {
            Entry::Native(k) => self.mutator.backtrace.debug_on_exit(self.mutator.backtrace.frames[k].token),
            Entry::Frame(j) => self.mutator_rest.frames[j].exit_flag(),
        }
    }
    pub(super) fn backtrace_resolve(
        &self,
        original: Value,
    ) -> std::result::Result<Value, prim::Fault> {
        let mut function = original;
        for _ in 0..=self.slots.len() {
            if function.tag() != 7 || function == Value::UNBOUND {
                return Ok(function);
            }
            let Some(slot) = function
                .payload()
                .checked_sub(1)
                .and_then(|i| self.slots.get(i as usize))
            else {
                return Ok(function);
            };
            function = slot.function;
        }
        Err(prim::Fault::CyclicFunctionIndirection(original))
    }
    /// GNU get_backtrace_starting_at: the point whose innermost entry is
    /// BASE's (the innermost when BASE is nil; with BASE (N . FUNCTION), N
    /// out from FUNCTION's), if there is one. A walk out from the top, as
    /// GNU's.
    pub(super) fn backtrace_start(
        &self,
        mut base: Value,
    ) -> std::result::Result<Option<Cursor>, prim::Fault> {
        let unbased = base == Value::NIL;
        let mut offset = 0;
        if let Ok((n, rest)) = self.cons_pair(base)
            && let Some(n) = n.integer_value()
        {
            offset = n.max(0) as usize;
            base = rest;
        }
        let mut at = self.backtrace_top();
        if !unbased {
            let target = self.backtrace_resolve(base)?;
            loop {
                let Some((entry, below)) = self.backtrace_step(at) else { return Ok(None) };
                if self.backtrace_resolve(self.backtrace_function(entry))? == target { break; }
                at = below;
            }
        }
        Ok(self.backtrace_out(at, offset))
    }
    /// The point N entries out from AT's innermost, if it has an entry.
    pub(super) fn backtrace_out(&self, at: Cursor, n: usize) -> Option<Cursor> {
        skip(&self.mutator.backtrace.frames, &self.mutator_rest.frames, at, n)
    }
    /// The innermost entry below AT, which has one.
    pub(super) fn backtrace_entry_at(&self, at: Cursor) -> Entry {
        self.backtrace_step(at).expect("a point with an entry").0
    }
    /// Whether the binding at AT is of a buffer's Lisp local (GNU
    /// `SPECPDL_LET_LOCAL` of a variable without per-buffer native storage).
    pub(super) fn backtrace_lisp_local(&self, at: usize) -> bool {
        // HOST(dynamic:saved): reads the bound variable, owner or flag, not the saved value
        let (slot, _, _, kind) = self.mutator.dynamic[at];
        kind == Let::Local && !matches!(self.forwarding_ref(slot), Some(forwarded::Fwd::Buffer(_)))
    }
    /// Whether the binding at AT still binds something: a buffer's local
    /// one, while its buffer lives and has the local.
    fn backtrace_binding_live(&self, at: usize) -> bool {
        // HOST(dynamic:saved): reads the bound variable, owner or flag, not the saved value
        let (slot, _, owner, kind) = self.mutator.dynamic[at];
        if self.backtrace_lisp_local(at) {
            return self.owner_local(slot, owner).is_some();
        }
        match self.forwarding_ref(slot) {
            Some(forwarded::Fwd::Buffer(i)) if kind != Let::Default => self.live_buffer_value(owner)
                && owner
                    .index_if(0)
                    .is_some_and(|index| self.per_buffer_local_p(index - 1, i)),
            _ => true,
        }
    }
    /// What makes the binding at AT and a newer one bindings of the same
    /// variable: its slot, whether it is a buffer's local, and whose; or, for
    /// a stream cell, the stream it was made on.
    fn backtrace_shadow_key(&self, at: usize) -> (usize, bool, u64) {
        // HOST(dynamic:saved): reads the bound variable, owner or flag, not the saved value
        let (slot, _, owner, kind) = self.mutator.dynamic[at];
        let local = kind == Let::Local;
        (slot, local, if local || self.binding_stream(slot, owner).is_some() { owner.0 } else { Value::NIL.0 })
    }
    /// The binding that saved the value of the one at AT: the nearest newer
    /// binding of the same variable. A scan of the newer bindings, as GNU's
    /// `backtrace--locals` unrewinds the whole distance per call;
    /// `backtrace_successors` gives every binding's in one sweep.
    fn backtrace_successor(&self, at: usize) -> Option<usize> {
        let key = self.backtrace_shadow_key(at);
        (at + 1..self.mutator.dynamic.len()).find(|&next| self.backtrace_shadow_key(next) == key)
    }
    /// Every binding's `backtrace_successor`, from the newest down: O(bindings).
    fn backtrace_successors(&self) -> Vec<Option<usize>> {
        let mut successors = vec![None; self.mutator.dynamic.len()];
        let mut newer = std::collections::HashMap::new();
        for at in (0..self.mutator.dynamic.len()).rev() {
            let key = self.backtrace_shadow_key(at);
            successors[at] = newer.insert(key, at);
        }
        successors
    }
    /// The value of the binding at AT, which SUCCESSOR saved if it is set.
    fn backtrace_binding_value(&mut self, at: usize, successor: Option<usize>) -> Result<Value> {
        // HOST(dynamic:saved): reads a later binding's saved value, the value of binding AT: a
        // let's own, never the root's
        let (slot, _, owner, kind) = self.mutator.dynamic[at];
        if let Some(next) = successor {
            if !self.backtrace_lisp_local(at) { self.tracked_binding(slot, at, owner); }
            // HOST(dynamic:saved): reads a later binding's saved value, the value of binding AT: a
            // let's own, never the root's
            return Ok(self.mutator.dynamic[next].1);
        }
        if self.backtrace_lisp_local(at) {
            let local = self.owner_local(slot, owner).ok_or("missing local binding")?;
            return Ok(self.local_value(local));
        }
        self.tracked_binding(slot, at, owner);
        self.untracked(slot, |vm| vm.backtrace_live_value(slot, owner, kind == Let::Default))
    }
    /// ENTRY's own bindings, up to binding depth END, where the next entry
    /// in was called: live ones only, as (SYMBOL . VALUE) conses, oldest
    /// first (GNU unrewind omits LET_LOCAL entries whose storage
    /// disappeared). SUCCESSORS, when given, are the sweep's.
    fn backtrace_frame_locals(&mut self, entry: Entry, end: usize, successors: Option<&[Option<usize>]>) -> Result<Vec<Value>> {
        let start = self.backtrace_dynamic(entry);
        let bindings = self.mutator.backtrace.binding_range(start, end).to_vec();
        let mut values = Vec::with_capacity(bindings.len());
        let inert = self.intern(crate::binding_exchange::INERT_BINDING);
        for (at, symbol) in bindings {
            if symbol == inert || !self.backtrace_binding_live(at) {
                continue;
            }
            let successor = match successors {
                Some(all) => all[at],
                None => self.backtrace_successor(at),
            };
            let value = self.backtrace_binding_value(at, successor)?;
            values.push(self.alloc_cons(symbol, value));
        }
        Ok(values)
    }
    /// The current value of the binding of SLOT that OWNER and DEFAULT name.
    pub(super) fn backtrace_live_value(&mut self, slot: usize, owner: Value, default: bool) -> Result<Value> {
        let fwd = self.localized_forwarded(slot).or_else(|| self.forwarding_ref(slot));
        match fwd {
            Some(forwarded::Fwd::Buffer(i)) if !default => {
                let buffer = owner
                    .index_if(0)
                    .and_then(|n| n.checked_sub(1))
                    .ok_or("buffer required")?;
                Ok(self.forwarded_buffer_value(buffer, i))
            }
            Some(forwarded::Fwd::Stream(i)) => {
                let stream = self.binding_stream(slot, owner).ok_or("a stream cell's binding records a live stream")?;
                Ok(self.streams().cell(stream, i))
            }
            Some(fwd) if default => self.forwarded_default(fwd),
            Some(fwd) => self.forwarded_value(fwd),
            None => Ok(self.var(slot)),
        }
    }
    pub(super) fn backtrace_locals(&mut self, n: Value, base: Value) -> prim::Out {
        let level = n
            .integer_value()
            .filter(|n| *n >= 0)
            .ok_or_else(|| prim::Fault::Wrong("wholenump", n))? as usize;
        if level == 0 {
            return Err(prim::Fault::Wrong("wholenump", Value::integer(-1).unwrap()));
        }
        let found = self.backtrace_start(base)?.and_then(|start| {
            let inner = self.backtrace_out(start, level - 1)?;
            let (inner, at) = self.backtrace_step(inner)?;
            Some((self.backtrace_step(at)?.0, self.backtrace_dynamic(inner)))
        });
        let (entry, end) = found.ok_or_else(|| prim::Fault::Error("Activation frame not found!".into()))?;
        let values = self.backtrace_frame_locals(entry, end, None).map_err(prim::Fault::Error)?;
        Ok(self.list_value(&values))
    }
    /// GNU get_backtrace_frame: the entry NFRAMES out from BASE's (the
    /// innermost when BASE is nil), if there is one.
    pub(super) fn backtrace_frame_index(&self, nframes: Value, base: Value) -> std::result::Result<Option<Entry>, prim::Fault> {
        let count = nframes.integer_value().filter(|&n| n >= 0).ok_or_else(|| prim::Fault::Wrong("wholenump", nframes))?;
        let Ok(count) = usize::try_from(count) else { return Ok(None) };
        Ok(self.backtrace_start(base)?.and_then(|start| self.backtrace_out(start, count)).map(|at| self.backtrace_entry_at(at)))
    }
    /// An entry's FLAGS as `mapbacktrace` passes them.
    pub(super) fn backtrace_flags(&mut self, entry: Entry) -> Value {
        if self.backtrace_debug_on_exit(entry) {
            let key = self.intern(":debug-on-exit");
            self.list_value(&[key, Value::TRUE])
        } else {
            Value::NIL
        }
    }
    /// `mapbacktrace`'s (EVALD FUNCTION ARGS FLAGS) for ENTRY.
    pub(super) fn backtrace_frame_values(&mut self, entry: Entry) -> [Value; 4] {
        let function = self.backtrace_function(entry);
        let args = self.backtrace_arguments(entry).to_vec();
        let args = self.list_value(&args);
        let flags = self.backtrace_flags(entry);
        [Value::TRUE, function, args, flags]
    }
    /// `backtrace--frames-and-locals`: every activation from BASE's outward
    /// as (EVALD FUNCTION ARGS FLAGS LOCALS), LOCALS as `backtrace--locals`
    /// gives them and nil for BASE's own (as `backtrace-get-frames` leaves
    /// frame 0's), in one walk: O(frames + bindings).
    pub(super) fn backtrace_frames_and_locals(&mut self, base: Value) -> prim::Out {
        let Some(mut at) = self.backtrace_start(base)? else { return Ok(Value::NIL); };
        let successors = self.backtrace_successors();
        let mut frames = Vec::new();
        // The binding depth the entry before, one further in, was called at.
        let mut inner = None;
        while let Some((entry, below)) = self.backtrace_step(at) {
            let locals = match inner {
                None => Value::NIL,
                Some(end) => {
                    let values = self.backtrace_frame_locals(entry, end, Some(&successors)).map_err(prim::Fault::Error)?;
                    self.list_value(&values)
                }
            };
            let [evald, function, args, flags] = self.backtrace_frame_values(entry);
            frames.push(self.list_value(&[evald, function, args, flags, locals]));
            inner = Some(self.backtrace_dynamic(entry));
            at = below;
        }
        Ok(self.list_value(&frames))
    }
    /// `backtrace-debug`: set ENTRY's debug-on-exit flag.
    pub(super) fn backtrace_set_debug(&mut self, entry: Entry, on: bool) {
        match entry {
            Entry::Native(k) => {
                let token = self.mutator.backtrace.frames[k].token;
                self.mutator.backtrace.set_debug_on_exit(token, on);
            }
            Entry::Frame(j) => {
                let rest = &mut self.mutator_rest;
                if rest.frames[j].set_exit_flag(on) {
                    rest.flagged_frames = if on { rest.flagged_frames + 1 } else { rest.flagged_frames - 1 };
                }
            }
        }
        self.debug_hooks_changed();
    }
    /// GNU specpdl_unrewind from the top of the stack to ENTRY's call, for
    /// `backtrace-eval`: each binding made since then, and each excursion
    /// begun inside ENTRY or a newer one, swaps its saved
    /// state with the current one, newest first. Watchers are not told
    /// (SET_INTERNAL_THREAD_SWITCH). What it swapped, for
    /// `backtrace_rewind`, which swaps it back in the other order.
    pub(super) fn backtrace_unrewind(&mut self, entry: Entry) -> Result<[usize; 4]> {
        if self.tracking.is_some() {
            return Err("backtrace-eval while a world is built".into());
        }
        let span = [
            self.backtrace_dynamic(entry),
            self.mutator.dynamic.len(),
            self.mutator.backtrace.excursions.partition_point(|e| !e.at.includes(entry)),
            self.mutator.backtrace.excursions.len(),
        ];
        self.backtrace_swap(span, true)?;
        Ok(span)
    }
    pub(super) fn backtrace_rewind(&mut self, span: [usize; 4]) -> Result<()> {
        let [_, end, _, excursions] = span;
        if end > self.mutator.dynamic.len() || excursions > self.mutator.backtrace.excursions.len() {
            return Err("backtrace-eval's stack changed under it".into());
        }
        self.backtrace_swap(span, false)
    }
    /// SPAN's steps (bindings START..END, excursions FROM..TO) newest first
    /// when DOWN, else oldest first; a step that fails undoes the ones before.
    fn backtrace_swap(&mut self, [start, end, from, to]: [usize; 4], down: bool) -> Result<()> {
        let mut steps = Vec::with_capacity(end - start + to - from);
        let (mut at, mut k) = (end, to);
        while at > start || k > from {
            // An excursion begun once the stack held K's depth of bindings is
            // newer than the bindings below that depth.
            if k > from && (at == start || self.mutator.backtrace.excursions[k - 1].dynamic >= at) {
                k -= 1;
                steps.push(Unrewind::Excursion(k));
            } else {
                at -= 1;
                steps.push(Unrewind::Binding(at));
            }
        }
        if !down {
            steps.reverse();
        }
        let trapped = std::mem::take(&mut self.trapped);
        let mut result = Ok(());
        for (done, step) in steps.iter().enumerate() {
            if let Err(error) = self.backtrace_swap_step(*step) {
                for step in steps[..done].iter().rev() {
                    let _ = self.backtrace_swap_step(*step);
                }
                result = Err(error);
                break;
            }
        }
        self.trapped = trapped;
        result
    }
    fn backtrace_swap_step(&mut self, step: Unrewind) -> Result<()> {
        match step {
            Unrewind::Binding(at) => self.exchange_binding(at),
            Unrewind::Excursion(k) => self.backtrace_swap_excursion(k),
        }
    }
    /// The selected window when it shows the current buffer, else nil (GNU
    /// save_excursion_save).
    pub(super) fn excursion_window(&mut self) -> Result<Value> {
        let window = self.selected_window_value()?;
        Ok(if self.window(window)?.buffer == self.buffer_cell() { window } else { Value::NIL })
    }
    /// One excursion: GNU save_excursion_save of the current state into its
    /// record, then save_excursion_restore of the state it held: the saved
    /// buffer and point (none when that buffer was killed), and the saved
    /// window's point when another window is selected and it still shows
    /// that buffer.
    fn backtrace_swap_excursion(&mut self, k: usize) -> Result<()> {
        let (marker, window) = (self.mutator.backtrace.excursions[k].marker, self.mutator.backtrace.excursions[k].window);
        let current = self.buffer_cell();
        let here = self.save_excursion_data()?;
        let here_window = self.excursion_window()?;
        let frame = self.root_frame(&[marker, window, here, current, here_window]);
        let mut result = self.backtrace_restore_excursion(marker, window);
        if result.is_ok() {
            let (marker, here, current) = (self.rooted(&frame, 0), self.rooted(&frame, 2), self.rooted(&frame, 3));
            result = self.set_marker_object(marker, here, current).map(drop);
        }
        let [_, _, here, _, here_window] = self.release_frame(frame);
        self.mutator.backtrace.excursions[k].window = here_window;
        let detached = self.set_marker_object(here, Value::NIL, Value::NIL).map(drop);
        result.and(detached)
    }
    fn backtrace_restore_excursion(&mut self, marker: Value, window: Value) -> Result<()> {
        let buffer = self.marker(marker)?.buffer;
        if buffer == Value::NIL || !self.live_buffer_value(buffer) {
            return Ok(());
        }
        self.restore_excursion_data(marker)?;
        let selected = self.selected_window_value()?;
        if window != Value::NIL && window != selected
            && matches!(self.object_if(window), Some(crate::data::Object::Window(w)) if w.live() && w.buffer == buffer)
        {
            // The point restored, clipped to the accessible portion.
            let here = self.save_excursion_data()?;
            let point = self.window(window)?.point;
            let set = self.set_marker_object(point, here, buffer).map(drop);
            self.set_marker_object(here, Value::NIL, Value::NIL)?;
            set?;
        }
        Ok(())
    }
}
