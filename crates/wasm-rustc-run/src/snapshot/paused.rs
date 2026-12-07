//! A paused program, kept whole and given to fresh instances.
//!
//! A program that has returned to the runner part of the way through its work, with nothing on its stack, is three
//! things: the state of its instance (its memory, its mutable globals and the fuel it has burned, as a
//! library-set snapshot keeps them), its world (the files it wrote, what each of its descriptors is open on, and
//! how far its clock and its random bytes have run), and the run's standard streams, which are the runner's own.
//! [`Paused::keep`] takes the first two as values that share nothing with the instance, and [`Paused::give`] makes
//! a fresh instance of them that is where the kept one stopped.
//!
//! What was kept can be given more than once. [`Paused::replace`] gives it to the instance the run goes on in, and
//! [`Paused::task`] to an instance that does one task and stops, which the run never hears of again.
//! [`Paused::step`] is for a task that prepares what later tasks need: the program that answered it is kept in
//! its turn, and the later tasks are given that one.
//!
//! Where the platform has it, the kept memory is an image the kernel holds, mapped copy-on-write into every
//! instance it is given to ([`super::image`]); elsewhere the pages that differ from a fresh instance's are held
//! here and copied in.

#[cfg(target_os = "linux")]
use super::image::Imaged;
#[cfg(target_os = "linux")]
use super::restore::Restore;
#[cfg(not(target_os = "linux"))]
use super::take;
use super::{Made, call_for_status, instantiate};
use crate::Fault;
use crate::engine::{self, Limits, State, Stop};
use crate::parts::Called;
use crate::wasi::{Files, Wasi, World};
use std::io::{self, Write};
use std::sync::Arc;
use wasmtime::{Engine, Instance, Module, Store};

/// The entry of a program that does the task its world holds at `/in/task` on what it has paused, and answers a
/// status as `main` does.
pub const TASK: &str = "rp_analyse_task";

/// Everything a paused program is, apart from the run's standard streams.
pub struct Paused {
    state: KeptState,
    world: World,
}

/// The state of a kept program's instance, by how its memory is held.
enum KeptState {
    /// The whole memory as an image, mapped into each instance it is given to.
    #[cfg(target_os = "linux")]
    Imaged(Imaged),
    /// The pages that differ from a fresh instance's, copied into each instance: a platform without an image.
    #[cfg_attr(target_os = "linux", expect(dead_code, reason = "a platform with an image keeps every program as one"))]
    Paged(Made),
}

impl KeptState {
    #[cfg(target_os = "linux")]
    fn take(
        _engine: &Engine,
        module: &Module,
        store: &mut Store<State>,
        instance: &Instance,
        limits: Limits,
    ) -> Result<Self, Fault> {
        Imaged::take(module, store, instance, limits).map(Self::Imaged)
    }

    #[cfg(not(target_os = "linux"))]
    fn take(
        engine: &Engine,
        module: &Module,
        store: &mut Store<State>,
        instance: &Instance,
        limits: Limits,
    ) -> Result<Self, Fault> {
        take(engine, module, store, instance, limits).map(Self::Paged)
    }

    #[cfg_attr(
        not(target_os = "linux"),
        expect(unused_variables, reason = "only an image asks how the engine restores")
    )]
    fn give(
        &self,
        engine: &Engine,
        store: &mut Store<State>,
        instance: &Instance,
        limits: Limits,
    ) -> Result<(), Fault> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Imaged(imaged) => imaged.give(store, instance, limits, Restore::for_engine(engine)),
            Self::Paged(made) => made.give(store, instance, limits),
        }
    }
}

/// How a task ended whose program is kept when it answers ([`Paused::step`]).
#[allow(clippy::large_enum_variant, reason = "one per step, matched at once")]
pub enum Stepped {
    /// The task answered: its world as it left it, and the program as it left it.
    Answered(Wasi, Paused),
    /// The task's instance stopped without an answer: how, and its world.
    Stopped(Stop, Wasi),
}

impl Paused {
    /// Keeps the program of `instance`, which has returned to the runner with nothing on its stack.
    ///
    /// # Errors
    ///
    /// The runner's own [`Fault`] when the instance's state or its world cannot be read.
    pub fn keep(
        engine: &Engine,
        module: &Module,
        store: &mut Store<State>,
        instance: &Instance,
        limits: Limits,
    ) -> Result<Self, Fault> {
        let state = KeptState::take(engine, module, store, instance, limits)?;
        let world = store.data().wasi.world().map_err(world_fault)?;
        Ok(Self { state, world })
    }

    /// A fresh instance of `module` given what was kept. `wasi` brings the instance's standard streams, and its
    /// world becomes a copy of the kept one.
    ///
    /// # Errors
    ///
    /// The runner's own [`Fault`] when the module does not instantiate or does not take the state.
    pub fn give(
        &self,
        engine: &Engine,
        module: &Module,
        mut wasi: Wasi,
        limits: Limits,
    ) -> Result<(Store<State>, Instance), Fault> {
        wasi.enter(self.world.copy().map_err(world_fault)?);
        let (mut store, instance) = instantiate(engine, module, wasi, limits)?;
        self.state.give(engine, &mut store, &instance, limits)?;
        Ok((store, instance))
    }

    /// Moves the run to a fresh instance: drops `store`, which the program was kept from, and gives what was kept
    /// to a new instance in a new store, which has the run's standard streams and what the run has gathered.
    ///
    /// # Errors
    ///
    /// Those of [`Paused::give`].
    pub fn replace(
        &self,
        engine: &Engine,
        module: &Module,
        store: Store<State>,
        limits: Limits,
    ) -> Result<(Store<State>, Instance), Fault> {
        let State { wasi, memory_refused, tasks, tasks_millis, .. } = store.into_data();

        let (mut fresh_store, fresh) = self.give(engine, module, wasi, limits)?;
        fresh_store.data_mut().carry_on_from(memory_refused, tasks, tasks_millis);
        Ok((fresh_store, fresh))
    }

    /// Runs one task on what was kept: a fresh instance is given it, with `task` (an artifact's framed bytes) at
    /// `/in/task` and `error` as its standard error, and its entry [`TASK`] is called. How the instance stopped,
    /// and its world as it left it, where the task's answer lies under `/out` as a run's result does.
    ///
    /// # Errors
    ///
    /// Those of [`Paused::give`], and the runner's own [`Fault`] when the kept world has no `/in`.
    pub fn task(
        &self,
        engine: &Engine,
        module: &Module,
        task: &Arc<[u8]>,
        limits: Limits,
        error: Box<dyn Write + Send>,
    ) -> Result<(Stop, Wasi), Fault> {
        let (called, store, _) = self.tasked(engine, module, task, limits, error)?;
        let State { mut wasi, .. } = store.into_data();
        let stop = engine::stopped(called, &mut wasi);
        Ok((stop, wasi))
    }

    /// Runs one task as [`Paused::task`] does and, when the task answers, keeps the program as the task left it:
    /// what the task made the program work out is then there for every task given the kept program.
    ///
    /// # Errors
    ///
    /// Those of [`Paused::task`] and [`Paused::keep`].
    pub fn step(
        &self,
        engine: &Engine,
        module: &Module,
        task: &Arc<[u8]>,
        limits: Limits,
        error: Box<dyn Write + Send>,
    ) -> Result<Stepped, Fault> {
        let (called, mut store, instance) = self.tasked(engine, module, task, limits, error)?;
        if called.is_ok() {
            let kept = Self::keep(engine, module, &mut store, &instance, limits)?;
            return Ok(Stepped::Answered(store.into_data().wasi, kept));
        }

        let State { mut wasi, .. } = store.into_data();
        let stop = engine::stopped(called, &mut wasi);
        Ok(Stepped::Stopped(stop, wasi))
    }

    /// A fresh instance given what was kept, with `task` at `/in/task`, after its entry [`TASK`] was called: how
    /// the call ended, and the store and the instance.
    fn tasked(
        &self,
        engine: &Engine,
        module: &Module,
        task: &Arc<[u8]>,
        limits: Limits,
        error: Box<dyn Write + Send>,
    ) -> Result<Called, Fault> {
        let quiet = Wasi::new(Files::new(), Box::new(io::empty()), Box::new(io::sink()), error);
        let (mut store, instance) = self.give(engine, module, quiet, limits)?;

        let files = store.data_mut().wasi.files_mut();
        let input_directory =
            files.find(Files::ROOT, "in").map_err(|_| Fault::runner("a paused program's world has no /in"))?;
        files.place_artifact(input_directory, "task", Box::new(Arc::clone(task)));

        let called = call_for_status(&mut store, &instance, TASK);
        Ok((called, store, instance))
    }
}

fn world_fault(errno: wasm_rustc_wasi::Errno) -> Fault {
    Fault::runner(format!("a paused program's world: error number {}", errno.0))
}
