//! Buffer write claims: one writer turn per buffer, the others queued in
//! the order they asked (`CORE-SEAM.md` §3, step 4).

use std::collections::{BTreeMap, VecDeque};

use crate::turn::{BufferId, Busy, TurnId};

/// The holder of each claimed buffer and the turns queued behind it.
#[derive(Debug, Default)]
pub struct Claims {
    held: BTreeMap<BufferId, Claim>,
}

#[derive(Debug)]
struct Claim {
    holder: TurnId,
    queued: VecDeque<TurnId>,
}

impl Claims {
    /// Claim BUFFER for TURN: granted when free or already TURN's.
    ///
    /// # Errors
    /// [`Busy`] with the holder, TURN queued once behind it.
    pub fn claim(&mut self, buffer: BufferId, turn: TurnId) -> Result<(), Busy> {
        let claim = self.held.entry(buffer).or_insert_with(|| Claim {
            holder: turn,
            queued: VecDeque::new(),
        });
        if claim.holder == turn {
            return Ok(());
        }
        if !claim.queued.contains(&turn) {
            claim.queued.push_back(turn);
        }
        Err(Busy {
            holder: claim.holder,
        })
    }

    /// Claim BUFFER for TURN only when it is free or already TURN's: a
    /// refusal queues nothing, for a write that goes on regardless or a
    /// claim a turn need not wait for.
    pub fn grant(&mut self, buffer: BufferId, turn: TurnId) -> bool {
        let claim = self.held.entry(buffer).or_insert_with(|| Claim {
            holder: turn,
            queued: VecDeque::new(),
        });
        claim.holder == turn
    }

    /// Whether no buffer is claimed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    /// The turn writing BUFFER, if any.
    #[must_use]
    pub fn holder(&self, buffer: BufferId) -> Option<TurnId> {
        self.held.get(&buffer).map(|claim| claim.holder)
    }

    /// Release what TURN holds, each buffer handed to its first queued turn.
    /// Gives the (buffer, turn) pairs handed on, to resume in that order.
    pub fn release(&mut self, turn: TurnId) -> Vec<(BufferId, TurnId)> {
        let mut handed = Vec::new();
        self.held.retain(|&buffer, claim| {
            claim.queued.retain(|&queued| queued != turn);
            if claim.holder != turn {
                return true;
            }
            let Some(next) = claim.hand_on() else {
                return false;
            };
            handed.push((buffer, next));
            true
        });
        handed
    }

    /// The buffer TURN is queued for and the turn holding it, if TURN waits.
    fn waits_for(&self, turn: TurnId) -> Option<(BufferId, TurnId)> {
        self.held
            .iter()
            .find(|(_, claim)| claim.queued.contains(&turn))
            .map(|(&buffer, claim)| (buffer, claim.holder))
    }

    /// The turns that wait on each other through TURN's wait, if it closes
    /// a cycle: TURN first, then each holder it waits for in turn, each
    /// with the buffer it is queued for.
    #[must_use]
    pub fn cycle(&self, turn: TurnId) -> Option<Vec<(TurnId, BufferId)>> {
        let mut chain = Vec::new();
        let mut at = turn;
        // A turn waits for one buffer, so a chain longer than the claims
        // repeats a turn: one not through TURN, which is not its cycle.
        for _ in 0..=self.held.len() {
            let (buffer, holder) = self.waits_for(at)?;
            chain.push((at, buffer));
            if holder == turn {
                return Some(chain);
            }
            at = holder;
        }
        None
    }

    /// Take TURN out of the queue it waits in.
    pub fn withdraw(&mut self, turn: TurnId) {
        for claim in self.held.values_mut() {
            claim.queued.retain(|&queued| queued != turn);
        }
    }

    /// Release BUFFER alone when TURN holds it, before the turn ends: the
    /// turn it is handed to, if one was queued.
    pub fn release_buffer(&mut self, buffer: BufferId, turn: TurnId) -> Option<TurnId> {
        let claim = self.held.get_mut(&buffer).filter(|claim| claim.holder == turn)?;
        let next = claim.hand_on();
        if next.is_none() {
            self.held.remove(&buffer);
        }
        next
    }
}

impl Claim {
    /// The first queued turn made the holder, if any.
    fn hand_on(&mut self) -> Option<TurnId> {
        let next = self.queued.pop_front()?;
        self.holder = next;
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_closing_a_cycle_names_its_turns_and_one_that_does_not_none() {
        const C: BufferId = BufferId(3);
        let mut claims = Claims::default();
        for (buffer, turn) in [(A, 1), (B, 2), (C, 3)] {
            assert_eq!(claims.claim(buffer, TurnId(turn)), Ok(()));
        }
        assert!(claims.claim(B, TurnId(1)).is_err());
        assert_eq!(claims.cycle(TurnId(1)), None, "1 waits for 2, which waits for nothing");
        assert!(claims.claim(C, TurnId(2)).is_err());
        assert_eq!(claims.cycle(TurnId(2)), None);
        assert!(claims.claim(A, TurnId(3)).is_err());
        assert_eq!(claims.cycle(TurnId(3)), Some(vec![(TurnId(3), A), (TurnId(1), B), (TurnId(2), C)]));
        claims.withdraw(TurnId(3));
        assert_eq!(claims.cycle(TurnId(1)), None, "withdrawn: the chain ends at 3");
        assert_eq!(claims.release(TurnId(3)), [(C, TurnId(2))]);
    }

    const A: BufferId = BufferId(1);
    const B: BufferId = BufferId(2);

    #[test]
    fn a_buffer_goes_to_its_queued_turns_in_order() {
        let mut claims = Claims::default();
        assert_eq!(claims.claim(A, TurnId(1)), Ok(()));
        assert_eq!(claims.claim(A, TurnId(1)), Ok(()));
        let busy = Busy { holder: TurnId(1) };
        assert_eq!(claims.claim(A, TurnId(3)), Err(busy));
        assert_eq!(claims.claim(A, TurnId(2)), Err(busy));
        assert_eq!(claims.claim(A, TurnId(3)), Err(busy));
        assert_eq!(claims.claim(B, TurnId(2)), Ok(()));
        assert_eq!(claims.release(TurnId(1)), [(A, TurnId(3))]);
        assert_eq!(claims.release(TurnId(3)), [(A, TurnId(2))]);
        assert_eq!(claims.release(TurnId(2)), []);
        assert_eq!((claims.holder(A), claims.holder(B)), (None, None));
    }

    #[test]
    fn one_buffer_released_early_goes_on_and_the_rest_stay() {
        let mut claims = Claims::default();
        assert_eq!(claims.claim(A, TurnId(1)), Ok(()));
        assert_eq!(claims.claim(B, TurnId(1)), Ok(()));
        assert!(claims.claim(A, TurnId(2)).is_err());
        assert_eq!(claims.release_buffer(A, TurnId(2)), None, "only the holder releases");
        assert_eq!(claims.release_buffer(A, TurnId(1)), Some(TurnId(2)));
        assert_eq!(claims.release_buffer(B, TurnId(1)), None);
        assert_eq!((claims.holder(A), claims.holder(B)), (Some(TurnId(2)), None));
    }

    #[test]
    fn a_grant_takes_a_free_buffer_and_queues_nothing() {
        let mut claims = Claims::default();
        assert!(claims.is_empty());
        assert!(claims.grant(A, TurnId(1)));
        assert!(claims.grant(A, TurnId(1)));
        assert!(!claims.grant(A, TurnId(2)));
        assert_eq!(claims.release(TurnId(1)), [], "the refused grant queued no turn");
        assert!(claims.is_empty());
    }

    #[test]
    fn a_released_turn_leaves_the_queues_it_was_in() {
        let mut claims = Claims::default();
        assert_eq!(claims.claim(A, TurnId(1)), Ok(()));
        assert!(claims.claim(A, TurnId(2)).is_err());
        assert_eq!(claims.release(TurnId(2)), []);
        assert_eq!(claims.release(TurnId(1)), []);
        assert_eq!(claims.holder(A), None);
    }
}
