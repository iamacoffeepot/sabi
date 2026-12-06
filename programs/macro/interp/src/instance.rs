//! One instance of a macro program in the interpreter, run until it waits for its standard input or stops.
//!
//! A macro program is synchronous code that blocks in a read while it waits for an answer. Here that read is a
//! host function, and the interpreter can leave a call at a host function and be resumed there with the
//! function's result. So "the program blocks" is "the call is suspended, its whole state in the instance's
//! store", and no thread and no second stack is needed: an expansion nested inside the answer to a call is simply
//! another instance, started and finished while this one is suspended.

use wasmi::{Engine, Instance, Linker, Module, ResumableCall, ResumableCallHostTrap, Store, Val};

use crate::preview1::{Leave, WaitingRead, World};

/// The deepest chain of calls inside the program, and the most its values may take. Both are far above what the
/// program's own stack in its memory allows (1 MiB as the toolchain links it), so that the program's stack is
/// what a deep recursion runs out of, as it is under the runner, and never these.
const MAX_RECURSION_DEPTH: usize = 1 << 20;
const MAX_STACK_HEIGHT_BYTES: usize = 256 << 20;

/// The most of the interpreter's fuel one expansion may spend, about one unit an instruction of the macro
/// program. A macro that never ends is stopped here and reported on its invocation. Native rustc has no such
/// limit and waits for ever, so this is a difference (`EXCLUSIONS.md`): an expansion that would end after more
/// than this is refused too. The largest expansion of team macro's cases, one of `serde_derive`'s, spends
/// 38 million units, a 260th of it (`bin/prove`, the `measured-fuel` line).
pub const EXPANSION_FUEL: u64 = 10_000_000_000;

/// An engine for macro programs.
pub fn engine() -> Engine {
    let mut config = wasmi::Config::default();
    config.set_max_recursion_depth(MAX_RECURSION_DEPTH).set_max_stack_height(MAX_STACK_HEIGHT_BYTES).consume_fuel(true);
    // simd128 on, relaxed-simd off: wasmi's `simd` feature turns both on, and relaxed-simd's results are
    // implementation-defined by its proposal. No program is compiled with relaxed-simd; a module that uses it is
    // refused at validation.
    config.wasm_simd(true).wasm_relaxed_simd(false);

    Engine::new(&config)
}

/// Where an instance stands between two runs of it.
enum Standing {
    /// `_start` has not been called.
    Fresh,
    /// It read standard input and nothing was there; the call can be resumed with the read's answer.
    Waiting(ResumableCallHostTrap, WaitingRead),
    /// It stopped, in the way [`Stopped`] says.
    Stopped(Stopped),
}

/// How a program stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stopped {
    /// `_start` returned, or the program called `proc_exit`, with this status.
    Exited(u32),
    /// A trap, or an error of the interpreter.
    Trapped(String),
    /// It spent the fuel of one expansion, this many units, and was stopped.
    OutOfFuel(u64),
}

/// What running the instance further came to.
#[derive(Debug, PartialEq, Eq)]
pub enum Ran {
    /// It ran, and waits for its standard input again.
    UntilItWaits,
    /// It has stopped; nothing more will be written.
    UntilItStopped,
    /// It waits for its standard input and nothing has been written to it: running it would change nothing.
    NotAtAll,
}

pub struct Running {
    store: Store<World>,
    instance: Instance,
    standing: Standing,
    fuel: u64,
}

impl Running {
    /// A fresh instance of `module` in `world`, not yet started, which may spend `fuel` units in all.
    pub fn new(linker: &Linker<World>, module: &Module, world: World, fuel: u64) -> Result<Self, String> {
        let mut store = Store::new(linker.engine(), world);
        store.set_fuel(fuel).map_err(|error| error.to_string())?;
        let instance = linker.instantiate_and_start(&mut store, module).map_err(|error| error.to_string())?;

        Ok(Running { store, instance, standing: Standing::Fresh, fuel })
    }

    /// The fuel the program has spent so far.
    pub fn fuel_spent(&self) -> u64 {
        self.fuel - self.store.get_fuel().unwrap_or(0)
    }

    /// How the program stopped, when it has.
    pub fn stopped(&self) -> Option<&Stopped> {
        match &self.standing {
            Standing::Stopped(stopped) => Some(stopped),
            Standing::Fresh | Standing::Waiting(..) => None,
        }
    }

    /// Runs the program until it next waits for its standard input, or stops.
    pub fn run(&mut self) -> Ran {
        let standing = std::mem::replace(&mut self.standing, Standing::Stopped(Stopped::Trapped("the interpreter was interrupted".to_string())));

        let called = match standing {
            Standing::Fresh => self.start(),
            Standing::Waiting(suspended, read) if self.store.data().input.is_empty() => {
                self.standing = Standing::Waiting(suspended, read);
                return Ran::NotAtAll;
            }
            Standing::Waiting(suspended, read) => self.resume(suspended, read),
            Standing::Stopped(stopped) => {
                self.standing = Standing::Stopped(stopped);
                return Ran::UntilItStopped;
            }
        };

        self.standing = match called {
            Ok(ResumableCall::Finished) => Standing::Stopped(Stopped::Exited(0)),
            Ok(ResumableCall::HostTrap(suspended)) => match suspended.host_error().downcast_ref::<Leave>().copied() {
                Some(Leave::Waiting(read)) => Standing::Waiting(suspended, read),
                Some(Leave::Exited(status)) => Standing::Stopped(Stopped::Exited(status)),
                None => Standing::Stopped(Stopped::Trapped(suspended.host_error().to_string())),
            },
            Ok(ResumableCall::OutOfFuel(_)) => Standing::Stopped(Stopped::OutOfFuel(self.fuel)),
            Err(error) => Standing::Stopped(Stopped::Trapped(error.to_string())),
        };

        match self.standing {
            Standing::Waiting(..) => Ran::UntilItWaits,
            Standing::Fresh | Standing::Stopped(_) => Ran::UntilItStopped,
        }
    }

    fn start(&mut self) -> Result<ResumableCall, wasmi::Error> {
        let start = self.instance.get_func(&self.store, "_start");
        let start = start.ok_or_else(|| wasmi::Error::new("the macro program exports no `_start`"))?;

        start.call_resumable(&mut self.store, &[], &mut [])
    }

    /// Answers the read the program was suspended in, now that there is something to read, and runs it on.
    fn resume(&mut self, suspended: ResumableCallHostTrap, read: WaitingRead) -> Result<ResumableCall, wasmi::Error> {
        let memory = self.instance.get_memory(&self.store, "memory");
        let memory = memory.ok_or_else(|| wasmi::Error::new("the macro program exports no memory"))?;

        let (bytes, world) = memory.data_and_store_mut(&mut self.store);
        let errno = read.answer(bytes, world);

        suspended.resume(&mut self.store, &[Val::I32(errno)], &mut [])
    }
}
