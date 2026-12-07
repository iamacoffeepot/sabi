//! A paused program, kept whole and given to a fresh instance.
//!
//! A program that has returned to the runner part of the way through its work, with nothing on its stack, is three
//! things: the state of its instance (its memory, its mutable globals and the fuel it has burned, as a
//! library-set snapshot keeps them), its world (the files it wrote, what each of its descriptors is open on, and
//! how far its clock and its random bytes have run), and the run's standard streams, which are the runner's own.
//! [`Paused::keep`] takes the first two as values that share nothing with the instance, and [`Paused::give`] makes
//! a fresh instance of them that goes on where the kept one stopped.
//!
//! The kept state is held in the runner's memory and given by copying: it is given once. Keeping it in a file and
//! mapping it, as a library-set snapshot is, is for a state given to many instances.

use super::{Made, instantiate, take};
use crate::Fault;
use crate::engine::{Limits, State};
use crate::wasi::{Wasi, World};
use wasmtime::{Engine, Instance, Module, Store};

/// Everything a paused program is, apart from the run's standard streams.
pub struct Paused {
    state: Made,
    world: World,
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
        let state = take(engine, module, store, instance, limits)?;
        let world = store.data().wasi.world();
        let world =
            world.map_err(|errno| Fault::runner(format!("a paused program's world: error number {}", errno.0)))?;
        Ok(Self { state, world })
    }

    /// A fresh instance of `module` given what was kept. `wasi` brings the run's standard streams, and its world
    /// becomes the kept one.
    ///
    /// # Errors
    ///
    /// The runner's own [`Fault`] when the module does not instantiate or does not take the state.
    pub fn give(
        self,
        engine: &Engine,
        module: &Module,
        mut wasi: Wasi,
        limits: Limits,
    ) -> Result<(Store<State>, Instance), Fault> {
        wasi.enter(self.world);
        let (mut store, instance) = instantiate(engine, module, wasi, limits)?;
        self.state.give(&mut store, &instance, limits)?;
        Ok((store, instance))
    }
}

/// Moves the paused program of `instance` to a fresh instance: keeps it, drops the store it ran in, and gives what
/// was kept to a new instance in a new store, which has the run's standard streams.
///
/// # Errors
///
/// Those of [`Paused::keep`] and [`Paused::give`].
pub fn moved(
    engine: &Engine,
    module: &Module,
    mut store: Store<State>,
    instance: &Instance,
    limits: Limits,
) -> Result<(Store<State>, Instance), Fault> {
    let paused = Paused::keep(engine, module, &mut store, instance, limits)?;
    let State { wasi, memory_refused, .. } = store.into_data();

    let (mut fresh_store, fresh) = paused.give(engine, module, wasi, limits)?;
    fresh_store.data_mut().carry_on_from(memory_refused);
    Ok((fresh_store, fresh))
}
