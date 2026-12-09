//! The clock and the random bytes a program is given. Neither comes from the host: each is a fixed sequence, so a
//! program that reads them twice in the same way gets the same answers in every run, on every machine.

use crate::errno::Errno;
use std::time::Instant;

/// What every clock starts at for the real-time clock: 2026-01-01T00:00:00Z, in nanoseconds since 1970.
const REALTIME_START_NANOS: u64 = 1_767_225_600_000_000_000;

/// How far every clock moves on each read in fixed mode. Time passes only because the program looks at it.
pub const STEP_NANOS: u64 = 1_000;

#[derive(Debug, Clone)]
enum ClockKind {
    Fixed { elapsed_nanos: u64 },
    Host { started: Instant },
}

/// The clock behind every preview 1 clock id: deterministic fixed steps by default, or the host's real monotonic
/// clock when constructed with [`Clock::host`] for profiling.
#[derive(Debug, Clone)]
pub struct Clock {
    kind: ClockKind,
}

impl Default for Clock {
    fn default() -> Self {
        Self { kind: ClockKind::Fixed { elapsed_nanos: 0 } }
    }
}

impl Clock {
    /// A real monotonic host clock intended for profiling (such as `-Z time-passes`). Keep [`Clock::default`] for
    /// reproducible builds.
    #[must_use]
    pub fn host() -> Self {
        Self { kind: ClockKind::Host { started: Instant::now() } }
    }

    /// The time on clock `id` (0 real time, 1 monotonic, 2 and 3 processor time).
    pub fn read(&mut self, id: u32) -> Result<u64, Errno> {
        let elapsed_nanos = match &mut self.kind {
            ClockKind::Fixed { elapsed_nanos } => {
                *elapsed_nanos = elapsed_nanos.saturating_add(STEP_NANOS);
                *elapsed_nanos
            }
            ClockKind::Host { started } => u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX),
        };
        match id {
            0 => Ok(REALTIME_START_NANOS.saturating_add(elapsed_nanos)),
            1..=3 => Ok(elapsed_nanos),
            _ => Err(Errno::INVAL),
        }
    }

    /// A wait the program asked for: it ends at once, and a fixed clock moves by its length.
    pub fn pass(&mut self, nanos: u64) {
        if let ClockKind::Fixed { elapsed_nanos } = &mut self.kind {
            *elapsed_nanos = elapsed_nanos.saturating_add(nanos);
        }
    }
}

/// The random bytes: the `SplitMix64` sequence from a fixed seed. The bytes differ from call to call, so code that
/// retries on a collision ends, and they are the same in every run.
#[derive(Debug, Clone)]
pub struct Random {
    state: u64,
}

impl Default for Random {
    fn default() -> Self {
        Self { state: 0x7270_2d72_756e_2031 }
    }
}

impl Random {
    pub fn fill(&mut self, bytes: &mut [u8]) {
        for chunk in bytes.chunks_mut(8) {
            self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut mixed = self.state;
            mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            mixed ^= mixed >> 31;
            chunk.copy_from_slice(&mixed.to_le_bytes()[..chunk.len()]);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::{Clock, Random};

    #[test]
    fn two_programs_reading_alike_see_the_same_clock_and_bytes() {
        // Catches host time or host entropy leaking in: two fresh runs must agree read for read.
        let (mut first, mut second) = (Clock::default(), Clock::default());
        assert_eq!(first.read(0), second.read(0));
        assert_eq!(first.read(1), second.read(1));

        let (mut one, mut other) = (Random::default(), Random::default());
        let (mut left, mut right) = ([0_u8; 13], [0_u8; 13]);
        one.fill(&mut left);
        other.fill(&mut right);
        assert_eq!(left, right);
    }

    #[test]
    fn a_second_read_moves_on() {
        // Catches a frozen clock or repeated bytes, on which a wait loop or a retry on a name collision never ends.
        let mut clock = Clock::default();
        let first = clock.read(1).unwrap();
        assert!(first < clock.read(1).unwrap());

        let mut random = Random::default();
        let (mut left, mut right) = ([0_u8; 8], [0_u8; 8]);
        random.fill(&mut left);
        random.fill(&mut right);
        assert_ne!(left, right);
    }

    #[test]
    fn host_clock_returns_monotonic_non_decreasing_nanos() {
        let mut clock = Clock::host();
        let first = clock.read(1).unwrap();
        let second = clock.read(1).unwrap();
        assert!(second >= first);
        assert!(clock.read(0).unwrap() >= super::REALTIME_START_NANOS);
        assert!(clock.read(99).is_err());
    }
}
