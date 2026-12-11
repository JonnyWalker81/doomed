//! The busy mark's burst timing, shared by scheduling and drawing.

use std::time::Duration;

const PERIOD: u128 = 1_600_000_000;
const BURST: u128 = 150_000_000;
const STEP: u128 = 16_666_667;

pub struct BusyLogoSample {
    /// Stable seed for this burst frame. The opening hold has no burst.
    pub glitch: Option<u64>,
    /// Time to the next burst frame, including the return to the still mark.
    pub next: Duration,
}

impl BusyLogoSample {
    pub fn at(age: Duration) -> Self {
        let cycle = age.as_nanos() / PERIOD;
        let relative = age.as_nanos() % PERIOD;
        let step = relative / STEP;
        let (glitch, next) = if cycle > 0 && relative < BURST {
            (
                Some((cycle as u64).wrapping_mul(11).wrapping_add(step as u64)),
                ((step + 1) * STEP).min(BURST),
            )
        } else {
            (None, PERIOD)
        };
        Self {
            glitch,
            next: Duration::from_nanos((next - relative) as u64),
        }
    }
}
