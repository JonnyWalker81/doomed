//! Turns that wait off the native stack (`CORE-SEAM.md` §2). A run whose
//! outermost engine reaches a `Step::Park` leaves it parked, nothing
//! unwound (`threaded::ParkedEngine`); the turn's whole state is taken out
//! of the Vm (`Vm::take_turn`) and kept by its id until the host resumes it
//! with what its wait woke with, in any order. Opt-in per run
//! (`Mutator::parkable`): anywhere else a park blocks in place.
use romacs_core::{Step, TurnId, Wait, Woke};

use crate::{CommandOutcome, Known, Result, Value, Vm, command::{HostRan, host_outcome}, prim::Leaf, quit::BusyState, threaded};

/// How far a host command's turn got (`Vm::run_command_turn`).
#[derive(Debug)]
pub enum CommandStep {
    /// It ended, as `Vm::host_command`'s does.
    Ended(CommandOutcome),
    /// It is parked at its wait, its buffer busy, until the host resumes it.
    Waiting(Wait),
}

impl Vm {
    /// Whether a `Step::Park` may leave its engine: the outermost engine of
    /// a run that opted in. A nested engine has native frames above it.
    pub(crate) fn may_park(&self) -> bool {
        self.mutator.parkable && self.mutator.entries == 1
    }

    /// Run the one form SOURCE as turn ID, until it ends or parks at a wait.
    ///
    /// # Errors
    /// The form's read, compile or uncaught signal; or ID already waits.
    pub fn run_turn(&mut self, id: TurnId, source: &str) -> Result<Step> {
        self.begin_turn()?;
        let outer = self.mutator.quit.busy_state();
        self.claims_run(id);
        let outcome = self.run_parkable(source);
        match self.settle_turn(id, outer)? {
            Some(wait) => Ok(Step::Waiting(wait)),
            // REENTRY(finish_request, collector): the turn ended and its value is not kept
            None => self.finish_request(outcome).map(|_| Step::Done),
        }
    }

    /// Run one ripe timer as turn ID, as a command runs: None when none is
    /// ripe, else whether it ended or parked (a write of a buffer another
    /// turn holds waits for it). The host runs ripe ones until none is.
    ///
    /// # Errors
    /// As `run_turn`'s.
    pub fn run_timer_turn(&mut self, id: TurnId) -> Result<Option<Step>> {
        self.begin_turn()?;
        let outer = self.mutator.quit.busy_state();
        self.claims_run(id);
        let outcome = self.run_parkable("(romacs--timer-run-ripe)");
        match self.settle_turn(id, outer)? {
            Some(wait) => Ok(Some(Step::Waiting(wait))),
            // REENTRY(finish_request, collector): t or nil, plain
            None => Ok((self.finish_request(outcome)? != Value::NIL).then_some(Step::Done)),
        }
    }

    /// Run this redisplay's Lisp before the host's next frame: the
    /// `pre-redisplay-function` in place, then the window change functions
    /// as turn ID, which a write of a buffer another turn holds parks as a
    /// command's does. The frame's snapshot then runs none of it.
    ///
    /// # Errors
    /// As `run_turn`'s.
    pub fn run_redisplay_turn(&mut self, id: TurnId) -> Result<Option<Wait>> {
        if self.redisplay_inhibited()? { return Ok(None); }
        self.run_pre_redisplay()?;
        self.owner_turns.redisplay_hosted = true;
        if self.window_change_unchanged()? { return Ok(None); }
        self.begin_turn()?;
        let outer = self.mutator.quit.busy_state();
        self.claims_run(id);
        let outcome = self.run_parkable("(and (fboundp 'romacs--run-window-change-functions)
                                             (condition-case err (romacs--run-window-change-functions)
                                               (error (message \"Error in window change functions: %S\" err))))");
        let wait = self.settle_turn(id, outer)?;
        // REENTRY(finish_request, collector): its value is not kept
        if wait.is_none() { self.finish_request(outcome)?; }
        self.window_change_seen_now()?;
        Ok(wait)
    }

    /// Opt in (ON) to host commands that park at their waits
    /// (`run_command_turn`).
    pub fn set_host_parking(&mut self, on: bool) {
        self.owner_turns.host_parks = on;
    }

    pub(crate) fn host_parks(&self) -> bool {
        self.owner_turns.host_parks
    }

    /// Run the next host command, `host_command`'s, as turn ID, until it
    /// ends or parks at a wait: its buffer is busy while it waits, and the
    /// host resumes it with `resume_command_turn` when the wait ends.
    ///
    /// # Errors
    /// As `host_command`'s; or ID already waits.
    pub fn run_command_turn(&mut self, id: TurnId) -> Result<CommandStep> {
        self.begin_turn()?;
        let outer = self.mutator.quit.busy_state();
        // As `host_command`'s run, its engine outermost so that it may park.
        self.claims_run(id);
        let outcome = self.run_parkable("(romacs--run-host-command)");
        let ran = host_outcome(self, (), outcome);
        self.settle_command(id, outer, ran)
    }

    /// The one form SOURCE, compiled once (the source cache), run with
    /// its engine outermost: it ends, or parks at a wait (`settle_turn`).
    fn run_parkable(&mut self, source: &str) -> Result<Value> {
        // REENTRY(read_source_raw, clean): the source is text and nothing is held
        let (value, used) = self.read_source_raw(source)?.ok_or("a turn runs one form")?;
        let form = self.source_form(value, 0)?;
        // REENTRY(cached_source_form, held): an open compiler builder holds collection
        let function = self.cached_source_form(&source[..used], &form)?;
        // REENTRY(execute_raw, clean): a compiled form, nothing held
        self.parkable(|vm| vm.execute_raw(function))
    }

    /// Resume host command turn ID, parked at its wait, with what woke it.
    ///
    /// # Errors
    /// As `resume_turn`'s, and as the command's end (`host_command`).
    pub fn resume_command_turn(&mut self, id: TurnId, woke: Woke) -> Result<CommandStep> {
        // REENTRY(resume_parked, clean): the host holds no Value; the turn's are in its parked state
        let (outer, outcome) = self.resume_parked(id, woke)?;
        let ran = host_outcome(self, (), outcome);
        self.settle_command(id, outer, ran)
    }

    fn settle_command(&mut self, id: TurnId, outer: BusyState, ran: Result<HostRan>) -> Result<CommandStep> {
        if let Some(wait) = self.settle_turn(id, outer)? {
            return Ok(CommandStep::Waiting(wait));
        }
        self.end_command(ran, true).map(CommandStep::Ended)
    }

    /// The waiting command turns C-g was typed in the buffers of, since the
    /// last look: the host resumes each with `Woke::Quit`.
    pub fn take_turn_quits(&mut self) -> Vec<TurnId> {
        std::mem::take(&mut self.owner_turns.quits)
    }

    /// Whether a waiting turn is due a wake the host has not taken: its
    /// loop must not block on input then.
    pub fn turn_wakes_pending(&self) -> bool {
        !self.owner_turns.quits.is_empty() || self.claims_handed_pending()
    }

    /// Resume turn ID, parked at its wait, with what woke it: a C-g quits it
    /// there, at its next poll, unless it inhibits quitting.
    ///
    /// # Errors
    /// Its uncaught signal; or no turn ID waits, or it waits on no poll.
    pub fn resume_turn(&mut self, id: TurnId, woke: Woke) -> Result<Step> {
        // REENTRY(resume_parked, clean): the host holds no Value; the turn's are in its parked state
        let (outer, outcome) = self.resume_parked(id, woke)?;
        match self.settle_turn(id, outer)? {
            Some(wait) => Ok(Step::Waiting(wait)),
            // REENTRY(finish_request, collector): the turn ended and its value is not kept
            None => self.finish_request(outcome).map(|_| Step::Done),
        }
    }

    /// Turn ID back in place and run on from its wait with WOKE: the host's
    /// busy state it replaced, and what the run came to.
    fn resume_parked(&mut self, id: TurnId, woke: Woke) -> Result<(BusyState, Result<Value>)> {
        self.begin_turn()?;
        let buffer = self.owner_turns.waiting.get(&id).ok_or("no turn waits with that id")?.wait_buffer();
        match (&woke, buffer) {
            (Woke::Claimed(claimed), Some(buffer)) if *claimed == buffer => {}
            (Woke::Claimed(_), _) => return Err("the turn waits on no claim of that buffer".into()),
            (Woke::Polled(_), Some(_)) => return Err("the turn waits on a claim, not a poll".into()),
            _ => {}
        }
        let mut turn = self.owner_turns.waiting.remove(&id).expect("looked up above");
        let outer = self.mutator.quit.busy_state();
        let busy = turn.busy.take();
        self.record_buried(&turn);
        let own = turn.selection;
        // The one quit signal goes back to the turn, in place before its state is.
        std::mem::swap(&mut turn.mutator.quit, &mut self.mutator.quit);
        self.put_turn(turn);
        // It runs in its own window again, the user's selection kept to give
        // back; that window is the one it may park in (`turn_blocks_at`).
        // With its window gone and none to stand in, it wakes as a C-g does,
        // each wait's own cleanup run, and its quit look signals the loss.
        let woke = if self.swap_in_selection(own) { woke } else {
            self.owner_turns.window_lost = true;
            Woke::Quit
        };
        self.mutator.turn_window = self.selected_window_id_peek();
        if let Some(busy) = busy.filter(|&busy| busy != outer) { self.restore_busy_state(busy); }
        let parked = self.mutator_rest.parked_engine.take().expect("a waiting turn's parked engine");
        let events = match woke {
            Woke::Polled(events) => events,
            Woke::Quit => {
                self.set_var(self.known_captured(Known::QuitFlag), Value::TRUE);
                vec![0; parked.wait.fds.len()]
            }
            Woke::Claimed(_) => Vec::new(),
        };
        self.claims_run(id);
        // REENTRY(resume_parked, clean): the parked engine's Values are its turn's registers and suspended record
        let outcome = self.parkable(|vm| threaded::resume_parked(vm, parked, Ok(events)));
        Ok((outer, outcome))
    }

    /// A turn begins or resumes, from the top level only, between turns: it
    /// notes the window selected now, and no window configuration held
    /// (`turn_blocks_at`).
    fn begin_turn(&mut self) -> Result<()> {
        if self.mutator.entries != 0 || !self.mutator.dynamic.is_empty() || !self.mutator.stack.is_empty() {
            return Err("a turn runs between turns".into());
        }
        if self.mutator_rest.parked_engine.is_some() {
            return Err("a parked turn is in place".into());
        }
        self.mutator.turn_window = self.selected_window_id_peek();
        self.mutator.window_configs = 0;
        Ok(())
    }

    /// Where the running turn's wait blocks in place instead of parking:
    /// inside a minibuffer (one is active, or the selection has left the
    /// window the turn began or resumed in), or holding a window
    /// configuration it took to restore (`save-window-excursion'). Neither
    /// is a parked turn's to keep: the frame shows the minibuffer, the next
    /// turn would run in its windows, and a restore after the park would
    /// undo the windows later commands made. There a refused claim writes
    /// through.
    pub(crate) fn turn_blocks_at(&self) -> Option<&'static str> {
        let level = self.known_slot_peek(Known::RomacsMinibufLevel).map(|slot| self.var(slot));
        if level.and_then(Value::integer_value).is_some_and(|level| level > 0)
            || self.mutator.turn_window.is_some_and(|began| Some(began) != self.selected_window_id_peek()) {
            return Some("minibuffer");
        }
        (self.mutator.window_configs > 0).then_some("window-excursion")
    }

    fn parkable<T>(&mut self, run: impl FnOnce(&mut Vm) -> T) -> T {
        let outer = std::mem::replace(&mut self.mutator.parkable, true);
        let out = run(self);
        self.mutator.parkable = outer;
        out
    }

    /// A run's end: turn ID ended (None), or its engine parked and the turn
    /// goes out of the Vm to wait, a fresh turn's state in its place, its
    /// owner published busy. Either way the quit signal's busy state is
    /// OUTER again, the host's as it ran it.
    fn settle_turn(&mut self, id: TurnId, outer: BusyState) -> Result<Option<Wait>> {
        debug_assert!(self.mutator.entries == 0 && self.mutator.running_engines == 0 && self.mutator.eval_depth == 0,
            "a turn settles with no engine running");
        debug_assert_eq!(self.mutator_rest.suspended.len(), usize::from(self.mutator_rest.parked_engine.is_some()),
            "only a parked engine stays suspended");
        // Its owner is published before the evaluator's idle, which wakes a
        // shown busy mark to look again: the mark stays on a turn that parks
        // and goes once it ends.
        if self.mutator_rest.parked_engine.is_none() {
            self.mutator.quit.end_waiting(id.0);
        } else if let Some(owner) = self.owner_turns.owner.and_then(|owner| self.assign_busy_buffer_id(owner)) {
            self.mutator.quit.set_waiting_owner(id.0, owner);
        }
        let busy = self.mutator.quit.busy_state();
        if busy != outer { self.restore_busy_state(outer); }
        self.owner_turns.window_lost = false;
        let Some(parked) = &self.mutator_rest.parked_engine else {
            self.swap_out_selection();
            self.end_turn_blocks(id);
            self.claims_end(id);
            return Ok(None);
        };
        let record = parked.wait.clone();
        let current = self.buffer_cell();
        let variables = self.turn_command_variables();
        let bindings = self.park_bindings(0)?;
        let mut turn = self.take_turn(bindings, current, variables, Some(&record));
        self.swap_out_selection();
        // The process's signals stay with the state that runs: the one quit
        // signal, held by it alone (a second holder reads as a host sharing
        // it, `Vm::block`), and the OS signals it took. The turn gets the
        // signal back at its resume.
        std::mem::swap(&mut self.mutator.quit, &mut turn.mutator.quit);
        self.mutator.process_signals = turn.mutator.process_signals;
        turn.busy = Some(busy);
        self.claims_park(id, turn.owner());
        self.fresh_turn_context();
        self.owner_turns.waiting.insert(id, turn);
        Ok(Some(match record.buffer {
            Some(buffer) => Wait::Buffer(buffer),
            None => Wait::Poll { fds: record.fds, deadline: record.deadline },
        }))
    }
}

/// What a parked step's continuation gets (`prim::Step::Park`): each
/// descriptor's poll events, a list of fixnums, or the wait's errno negated.
pub(crate) fn woke_value(vm: &mut Vm, woke: std::result::Result<Vec<i16>, i32>) -> Value {
    match woke {
        Ok(events) => {
            let items: Vec<Value> = events.iter().map(|&e| Value::integer(i64::from(e)).expect("poll events")).collect();
            vm.list_value(&items)
        }
        Err(errno) => Value::integer(-i64::from(errno)).expect("an errno"),
    }
}

/// `woke_value`'s WOKE read back.
pub(crate) fn woke_events(cx: &Leaf<'_>, woke: Value) -> std::result::Result<Vec<i16>, i32> {
    if let Some(errno) = woke.integer_value() {
        return Err(i32::try_from(-errno).unwrap_or(libc::EIO));
    }
    let mut events = Vec::new();
    let mut list = woke;
    while let Some((head, rest)) = cx.pair(list) {
        events.push(head.integer_value().and_then(|n| i16::try_from(n).ok()).unwrap_or(0));
        list = rest;
    }
    Ok(events)
}
