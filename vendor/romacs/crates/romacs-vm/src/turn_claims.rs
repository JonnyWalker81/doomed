//! Buffer write claims of the turns a host parks (`romacs_core::Claims`,
//! `Vm::set_host_parking`): a turn's first write of a buffer's text or
//! point claims it until the turn ends (a minibuffer's, until its read
//! exits), so a turn parked at a wait keeps its buffers as it left them.
//! Another turn's write there parks it on the buffer, queued in the order
//! the turns asked, before anything of the write has run; the host resumes
//! it when the claim is handed on, and the write's primitive runs again. A
//! write that cannot park (no host turn, a nested engine, a continuation, a
//! turn inside a minibuffer) goes through, counted by its site, and so does
//! a process filter's or sentinel's, which claims nothing (D3).
use std::collections::BTreeMap;

use romacs_core::claims::Claims;
use romacs_core::{BufferId, TurnId};

use crate::data::Object;
use crate::prim::{Fault, Leaf, Next, Step};
use crate::{Value, Vm};

#[derive(Default)]
pub(crate) struct TurnClaims {
    claims: Claims,
    /// The host turn running now, whose writes claim.
    running: Option<TurnId>,
    /// The running turn's last claimed buffer: the gate's one compare.
    granted: Option<BufferId>,
    /// Whether a refused claim may park the running turn: inside a
    /// primitive's body entered from a call, until its first claimed write
    /// (`Vm::call_generated`), whose retry would repeat that write.
    pub(crate) parks: bool,
    /// Turns handed a buffer by a release, for the host to resume.
    handed: Vec<(TurnId, BufferId)>,
    /// Turns woken from a claim wait that closed a cycle, each the
    /// youngest of its cycle: its retried write signals
    /// `buffer-lock-cycle' (`claim_write`).
    cycled: std::collections::BTreeSet<TurnId>,
    /// Writes into a buffer another turn holds that went through, by site.
    through: BTreeMap<&'static str, u64>,
    /// Whether the primitive running now has counted its write through:
    /// one count a call, however many gates its write passes.
    counted: bool,
    /// A process's output goes into its buffer with no Lisp run
    /// (`romacs--read-process-output''s quiet insertion): a filter's write.
    quiet_filter: bool,
}

impl TurnClaims {
    /// A primitive's body begins, at a call: it may park until it writes.
    pub(crate) fn enter(&mut self) {
        self.parks = true;
        self.counted = false;
    }

    fn count(&mut self, site: &'static str) {
        if !std::mem::replace(&mut self.counted, true) {
            *self.through.entry(site).or_default() += 1;
        }
    }
}

impl Vm {
    /// Gate a write of the buffer at INDEX, by SITE: claimed for the running
    /// turn, or parked on its holder (`Fault::Claim`, at a primitive's entry
    /// only), or let through and counted.
    pub(crate) fn claim_write(&mut self, index: usize, site: &'static str) -> Result<(), Fault> {
        let Some(turn) = self.turn_claims.running else {
            if !self.turn_claims.claims.is_empty() { self.count_through(index, site); }
            return Ok(());
        };
        let Some(buffer) = self.claim_id(index) else { return Ok(()) };
        if self.turn_claims.granted == Some(buffer) { return Ok(()); }
        if self.filtering() {
            self.count_through(index, site);
            return Ok(());
        }
        let claims = &mut self.turn_claims;
        if claims.claims.grant(buffer, turn) {
            claims.granted = Some(buffer);
            claims.parks = false;
            return Ok(());
        }
        // Woken out of a cycle's wait: its retried write signals, before any
        // gate lets it through.
        if self.turn_claims.cycled.remove(&turn) {
            return Err(self.lock_cycle());
        }
        if self.turn_claims.parks && self.may_park() && self.turn_blocks_at().is_none() {
            let _ = self.turn_claims.claims.claim(buffer, turn);
            if let Some(cycle) = self.turn_claims.claims.cycle(turn)
                && let Some(&(youngest, waits_on)) = cycle.iter().max_by_key(|(turn, _)| *turn) {
                // CORE-SEAM §3: the youngest turn of the cycle signals, its
                // claims released as it unwinds; the others wait on.
                self.turn_claims.claims.withdraw(youngest);
                if youngest == turn { return Err(self.lock_cycle()); }
                self.turn_claims.cycled.insert(youngest);
                self.turn_claims.handed.push((youngest, waits_on));
            }
            let written = self.buffer_id_at(index).unwrap_or(buffer.0);
            return Err(Fault::Claim(buffer.0, written));
        }
        self.turn_claims.count(site);
        Ok(())
    }

    /// A write of the buffer at INDEX on a path that cannot park or count
    /// (an in-place or quiet case): claimed and true, or false when another
    /// turn holds it, for the general path, which parks or counts.
    pub(crate) fn claim_free(&mut self, index: usize) -> bool {
        if self.turn_claims.claims.is_empty() && self.turn_claims.running.is_none() { return true; }
        let Some(buffer) = self.claim_id(index) else { return true };
        let Some(turn) = self.turn_claims.running else { return self.turn_claims.claims.holder(buffer).is_none() };
        if self.turn_claims.granted == Some(buffer) { return true; }
        if self.filtering() { return self.turn_claims.claims.holder(buffer).is_none_or(|holder| holder == turn); }
        let granted = self.turn_claims.claims.grant(buffer, turn);
        if granted { self.turn_claims.granted = Some(buffer); }
        granted
    }

    /// Put point of the buffer at INDEX at AT, which the caller has checked:
    /// claimed for the running turn as `claim_write`'s when it moves, and
    /// nothing when it stays where it was.
    pub(crate) fn put_point(&mut self, index: usize, at: crate::coordinates::ByteOffset) -> Result<(), Fault> {
        if self.text_at(index).map_err(Fault::Error)?.point() != at { self.claim_write(index, "point")?; }
        self.text_at_mut(index).map_err(Fault::Error)?.set_point(at);
        Ok(())
    }

    /// `(buffer-lock-cycle)`: the running turn's write would close a cycle
    /// of turns waiting on each other's buffers.
    fn lock_cycle(&mut self) -> Fault {
        Fault::Signal(self.known_symbol(crate::known::Known::BufferLockCycle), Value::NIL)
    }

    /// Whether a process filter or sentinel runs now, in the running turn or none: its
    /// writes claim nothing and go through, counted where another turn
    /// holds the buffer (D3).
    fn filtering(&self) -> bool {
        self.turn_claims.quiet_filter
            || self.known_slot_peek(crate::known::Known::RomacsFiltering).is_some_and(|slot| self.var(slot) != Value::NIL)
    }

    /// Process output goes into its buffer with no Lisp run while ON: a
    /// filter's write (`filtering`).
    pub(crate) fn set_quiet_filter(&mut self, on: bool) {
        self.turn_claims.quiet_filter = on;
    }

    fn count_through(&mut self, index: usize, site: &'static str) {
        let Some(buffer) = self.claim_id(index) else { return };
        if self.turn_claims.claims.holder(buffer).is_some_and(|holder| Some(holder) != self.turn_claims.running) {
            self.turn_claims.count(site);
        }
    }

    /// The claim key of the buffer at INDEX: its base's, for an indirect
    /// buffer, which shares the base's text.
    fn claim_id(&mut self, index: usize) -> Option<BufferId> {
        let index = match self.objects.get(index)? {
            Object::Buffer(b) if b.base != Value::NIL => b.base.index(0).ok()?.checked_sub(1)?,
            Object::Buffer(_) | Object::ByteBuffer(_) => index,
            _ => return None,
        };
        self.buffer_id_at(index).map(BufferId)
    }

    /// The host turn running now, if any.
    pub(crate) fn running_turn(&self) -> Option<TurnId> {
        self.turn_claims.running
    }

    /// Turn ID runs: its writes claim.
    pub(crate) fn claims_run(&mut self, id: TurnId) {
        self.turn_claims.running = Some(id);
        self.turn_claims.granted = None;
    }

    /// Turn ID parked: it keeps its claims, and claims OWNER, the buffer it
    /// runs for, when free (the type-ahead in that buffer waits for it).
    pub(crate) fn claims_park(&mut self, id: TurnId, owner: Option<Value>) {
        if let Some(index) = owner.and_then(|owner| owner.index(0).ok()?.checked_sub(1))
            && let Some(buffer) = self.claim_id(index) {
            self.turn_claims.claims.grant(buffer, id);
        }
        self.turn_claims.running = None;
        self.turn_claims.granted = None;
    }

    /// Turn ID ended: its buffers go to the turns queued for them.
    pub(crate) fn claims_end(&mut self, id: TurnId) {
        let handed = self.turn_claims.claims.release(id);
        self.turn_claims.handed.extend(handed.into_iter().map(|(buffer, turn)| (turn, buffer)));
        self.turn_claims.cycled.remove(&id);
        self.turn_claims.running = None;
        self.turn_claims.granted = None;
    }

    /// The running turn's claim on the buffer at INDEX ends now, before the
    /// turn does, handed to the turn queued first for it.
    pub(crate) fn claims_release_buffer(&mut self, index: usize) {
        let (Some(turn), Some(buffer)) = (self.turn_claims.running, self.claim_id(index)) else { return };
        if let Some(next) = self.turn_claims.claims.release_buffer(buffer, turn) {
            self.turn_claims.handed.push((next, buffer));
        }
        if self.turn_claims.granted == Some(buffer) { self.turn_claims.granted = None; }
    }

    /// The turn writing the buffer at INDEX, if any.
    pub(crate) fn claim_holder(&mut self, index: usize) -> Option<TurnId> {
        let buffer = self.claim_id(index)?;
        self.turn_claims.claims.holder(buffer)
    }

    /// The waiting turns handed a buffer since the last look, each with it:
    /// the host resumes each with `Woke::Claimed`, in this order.
    pub fn take_handed_turns(&mut self) -> Vec<(TurnId, BufferId)> {
        std::mem::take(&mut self.turn_claims.handed)
    }

    pub(crate) fn claims_handed_pending(&self) -> bool {
        !self.turn_claims.handed.is_empty()
    }

    /// Writes into a buffer another turn held that went through, by site.
    pub(crate) fn claim_throughs(&self) -> Vec<(&'static str, u64)> {
        self.turn_claims.through.iter().map(|(&site, &n)| (site, n)).collect()
    }
}

/// A primitive's refused claim of BUFFER (`Fault::Claim`) as its step: park
/// on the buffer, then call TARGET with ARGS again, on the buffer WRITTEN.
pub(crate) fn park_for_claim(buffer: u64, written: u64, target: Value, args: &[Value]) -> Step {
    let mut saved = Vec::with_capacity(args.len() + 2);
    saved.push(Value::integer(i64::try_from(written).expect("a buffer id")).expect("a buffer id is a fixnum"));
    saved.push(target);
    saved.extend_from_slice(args);
    Step::Park { wait: Box::new(crate::quit::WaitRecord::claim(BufferId(buffer))), then: claimed, saved }
}

/// The claim is the turn's, or a C-g quits it: the primitive runs again,
/// unless the buffer it wrote was killed while it waited. Then it signals,
/// as writing a killed buffer does: the retry never lands in another.
fn claimed(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    if cx.vm_mut().poll_quit().is_err() { return Err(Fault::Escape); }
    let written = saved[0].integer_value().and_then(|id| u64::try_from(id).ok());
    if !written.is_some_and(|id| cx.vm_mut().buffer_with_id_live(id)) {
        return Err(Fault::Error("Selecting deleted buffer".into()));
    }
    Ok(Step::Call { f: saved[1], args: saved[2..].to_vec(), then: crate::prim::prims::returned, saved: Vec::new() })
}
