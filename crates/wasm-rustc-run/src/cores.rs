//! The cores a build runs on at once.
//!
//! Whatever runs a program holds a core for as long as the program runs: a crate's analysis, each unit's emit, a
//! link, and each task of a paused analysis. One [`Cores`] is shared by everything of one build, so the build
//! never runs more at once than it was given cores, however many crates it has under way.
//!
//! Who waits for a core is served by [`Priority`], the greater first, and among equals the one that came first.
//! Nothing is taken from a program that is running.
//!
//! A paused analysis asks for the cores nobody is using and nobody waits for ([`Cores::take_idle`]), and has as
//! many tasks as it got. Tasks repeat work: each warms up alone, and several of a wave optimise the same
//! functions. So they cost more of the cores' time than the run would alone, which nobody misses on idle cores and
//! everybody pays for on busy ones.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::env;
use std::fmt;
use std::ptr;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;

/// How soon a wait for a core is served: the greater first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Priority(u64);

impl Priority {
    /// By `first`, and among equals by `then`: the greater is served sooner.
    #[must_use]
    pub fn new(first: u8, then: usize) -> Self {
        const THEN_BITS: u32 = 48;
        let then = u64::try_from(then).unwrap_or(u64::MAX).min((1 << THEN_BITS) - 1);
        Self((u64::from(first) << THEN_BITS) | then)
    }
}

/// One wait for a core: its priority, and its number among the waits there have been.
type Wait = (Reverse<Priority>, u64);

/// The cores of one build.
pub struct Cores {
    limit: usize,
    taken: Mutex<Taken>,
    given_back: Condvar,
}

/// How many of a build's cores are free, and who waits for one.
struct Taken {
    free: usize,
    /// How many waits there have been. Each takes the next number, so equals are served in the order they came.
    came: u64,
    /// Who waits: the first of the set is served next.
    waiting: BTreeSet<Wait>,
}

impl Taken {
    /// Whether `wait` is served now: a core is free, and nobody is ahead of it.
    fn serves(&self, wait: Wait) -> bool {
        let is_next = self.waiting.first() == Some(&wait);
        self.free > 0 && is_next
    }

    /// How many cores are idle, at most `most`: free, with nobody waiting for one.
    fn idle(&self, most: usize) -> usize {
        if !self.waiting.is_empty() {
            return 0;
        }
        self.free.min(most)
    }
}

/// One core of a build, held: it is given back when this is dropped.
pub struct Core {
    of: Arc<Cores>,
}

impl Cores {
    /// A build's cores, `limit` of them and never fewer than one.
    #[must_use]
    pub fn new(limit: usize) -> Arc<Self> {
        let limit = limit.max(1);
        let taken = Taken { free: limit, came: 0, waiting: BTreeSet::new() };
        Arc::new(Self { limit, taken: Mutex::new(taken), given_back: Condvar::new() })
    }

    /// The cores of a run, or of a crate, that is part of no build: as many as the environment allows and the host
    /// has.
    #[must_use]
    pub fn alone() -> Arc<Self> {
        #[allow(clippy::disallowed_methods)] // the runner's own setting, never the program's
        let allowed = env::var(THREADS_VARIABLE).ok().and_then(|allowed| allowed.parse::<usize>().ok());
        let host = thread::available_parallelism().map_or(1, usize::from);
        Self::new(allowed.unwrap_or(DEFAULT_THREADS).min(host))
    }

    /// How many cores the build has.
    #[must_use]
    pub const fn limit(&self) -> usize {
        self.limit
    }

    /// Takes a core, waiting until one is free and no wait of a greater priority, or an equal one that came
    /// earlier, is still to be served.
    #[must_use]
    pub fn take(self: &Arc<Self>, priority: Priority) -> Core {
        let mut taken = self.taken.lock().unwrap_or_else(PoisonError::into_inner);
        let wait = (Reverse(priority), taken.came);
        taken.came += 1;
        taken.waiting.insert(wait);
        while !taken.serves(wait) {
            taken = self.given_back.wait(taken).unwrap_or_else(PoisonError::into_inner);
        }
        taken.waiting.remove(&wait);
        taken.free -= 1;
        drop(taken);

        // Another core may be free for whoever is next.
        self.given_back.notify_all();
        Core { of: Arc::clone(self) }
    }

    /// Takes the cores that are idle, at most `most`, without waiting: none while anybody waits for a core.
    #[must_use]
    pub fn take_idle(self: &Arc<Self>, most: usize) -> Vec<Core> {
        let mut taken = self.taken.lock().unwrap_or_else(PoisonError::into_inner);
        let idle = taken.idle(most);
        taken.free -= idle;
        drop(taken);
        (0..idle).map(|_| Core { of: Arc::clone(self) }).collect()
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        let mut taken = self.of.taken.lock().unwrap_or_else(PoisonError::into_inner);
        taken.free += 1;
        drop(taken);
        self.of.given_back.notify_all();
    }
}

/// Two are equal when they are the same build's cores.
impl PartialEq for Cores {
    fn eq(&self, other: &Self) -> bool {
        ptr::eq(self, other)
    }
}

impl Eq for Cores {}

impl fmt::Debug for Cores {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "Cores({})", self.limit)
    }
}

/// What a run is among: the cores it shares with everything else of its build, and how soon it is served when it
/// waits for one.
#[derive(Debug, Clone)]
pub struct Among {
    pub cores: Arc<Cores>,
    pub priority: Priority,
}

/// The runner's own environment variable giving the cores of a run that is alone: the most it runs at once, its
/// tasks and itself.
const THREADS_VARIABLE: &str = "WASM_RUSTC_TASK_THREADS";

/// The cores of a run that is alone when the environment does not say.
const DEFAULT_THREADS: usize = 16;

impl Among {
    /// A run that is part of no build: its cores are its own.
    #[must_use]
    pub fn alone() -> Self {
        Self { cores: Cores::alone(), priority: Priority::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::{Cores, Priority, Taken, Wait};
    use std::cmp::Reverse;
    use std::collections::BTreeSet;

    fn wait(first: u8, then: usize, came: u64) -> Wait {
        (Reverse(Priority::new(first, then)), came)
    }

    #[test]
    fn a_free_core_goes_to_the_greatest_priority_and_among_equals_to_the_first_that_came() {
        // Catches a core handed to whoever woke first (a leaf crate's unit emitted while the crate the whole build
        // waits on is not analysed), a priority whose second part outweighs its first, and equals served out of
        // order, which starves the one that came first.
        let emit_of_a_wanted_crate = wait(0, 9, 0);
        let analysis_of_a_leaf = wait(1, 0, 1);
        let analysis_of_a_wanted_crate = wait(1, 9, 2);
        let another_of_the_same = wait(1, 9, 3);
        let waiting = [emit_of_a_wanted_crate, analysis_of_a_leaf, analysis_of_a_wanted_crate, another_of_the_same];
        let mut taken = Taken { free: 1, came: 4, waiting: BTreeSet::from(waiting) };

        let served_in_turn =
            [analysis_of_a_wanted_crate, another_of_the_same, analysis_of_a_leaf, emit_of_a_wanted_crate];
        for next in served_in_turn {
            let served: Vec<Wait> = waiting.into_iter().filter(|wait| taken.serves(*wait)).collect();
            assert_eq!(served, [next]);
            taken.waiting.remove(&next);
        }

        taken.waiting.insert(emit_of_a_wanted_crate);
        taken.free = 0;
        assert!(!taken.serves(emit_of_a_wanted_crate));
    }

    #[test]
    fn idle_cores_are_the_free_ones_nobody_waits_for() {
        // Catches a paused analysis widening its wave with a core somebody is waiting for (its tasks would run
        // ahead of a program of any priority), taking more than it asked for, and a core never given back.
        let cores = Cores::new(4);
        let own = cores.take(Priority::default());
        let beside = cores.take_idle(2);
        assert_eq!(beside.len(), 2);
        let the_last = cores.take_idle(8);
        assert_eq!(the_last.len(), 1);
        assert_eq!(cores.take_idle(8).len(), 0);

        drop(the_last);
        drop(beside);
        drop(own);
        assert_eq!(cores.take_idle(8).len(), 4);

        let with_one_waiting = Taken { free: 3, came: 1, waiting: BTreeSet::from([wait(0, 0, 0)]) };
        assert_eq!(with_one_waiting.idle(8), 0);
    }
}
