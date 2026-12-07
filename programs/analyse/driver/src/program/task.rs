//! A task: one piece of work on the paused compilation, done in an instance that is dropped afterwards.
//!
//! The runner pauses a run ([`super::run_until`]), keeps the program, and gives what it kept to as many instances
//! as it has tasks, each with its task at `/in/task`. A task looks at the compilation without going on with it
//! (`rustc_interface::pause::enter`), so whatever it makes the compiler compute stays in its own instance, and it
//! writes its answer where a run writes its result. The run's own result is never written there: the instance
//! that goes on with the compilation is another one.
//!
//! A task names an item by its def path hash (`ItemName`), which is the same in every compilation of the crate,
//! and never by an index of this one.

use std::panic::{self, AssertUnwindSafe};

use rustc_middle::ty::TyCtxt;
use rustc_span::def_id::DefId;
use wasm_rustc_analyse_lower::facts::CrateFacts;
use wasm_rustc_analyse_lower::units;
use wasm_rustc_contracts::{Bodies, BodiesTask, ItemName, Kind, LowerUnitTask, Units, UnitsTask, tag_of, unframe};
use wasm_rustc_program::{ProgramError, Run};

use super::Fault;

/// Does the task the run was given on the compilation this program has paused, and writes its answer.
///
/// # Errors
///
/// [`Fault::NotCarried`] when no compilation is paused, the task is of a kind this program does not do, or the
/// compiler panicked in it; and the [`Fault`] of a task that cannot be read or an answer that cannot be written.
pub fn task(run: &Run) -> Result<(), Fault> {
    if !rustc_interface::pause::is_paused() {
        return Err(Fault::NotCarried("a task for a program that has no compilation paused".to_owned()));
    }

    let framed = run.task()?;
    let undecoded = |error| Fault::Program(ProgramError::Decode("/in/task".into(), error));
    let kind = tag_of(&framed).map_err(undecoded)?;
    if kind == BodiesTask::TAG {
        let BodiesTask = unframe(&framed).map_err(undecoded)?;
        let bodies = looking(bodies)?;
        run.finish(&Bodies { bodies })?;
        return Ok(());
    }
    if kind == UnitsTask::TAG {
        let UnitsTask = unframe(&framed).map_err(undecoded)?;
        let names = looking(unit_names)?;
        run.finish(&Units { names })?;
        return Ok(());
    }
    if kind == LowerUnitTask::TAG {
        let LowerUnitTask { name } = unframe(&framed).map_err(undecoded)?;
        let lowered = looking(|tcx| units::named(tcx, &name, &CrateFacts::of(tcx)))?;
        let Some(unit) = lowered else {
            return Err(Fault::NotCarried(format!("the crate has no unit named {name}")));
        };
        run.finish(&unit)?;
        return Ok(());
    }
    Err(Fault::NotCarried(format!("a task of the kind {kind}")))
}

/// Runs `look` inside the paused compilation. A panic of the compiler is the task's failure and not the program's
/// end, so that the runner hears a status.
fn looking<T>(look: impl for<'tcx> FnOnce(TyCtxt<'tcx>) -> T) -> Result<T, Fault> {
    let looked = panic::catch_unwind(AssertUnwindSafe(|| rustc_interface::pause::enter(|_, tcx| look(tcx))));
    looked.map_err(|_| Fault::NotCarried("the compiler panicked in a task".to_owned()))
}

/// Every item of the crate that has a body, in ascending order of its name.
fn bodies(tcx: TyCtxt<'_>) -> Vec<ItemName> {
    let mut names: Vec<ItemName> = tcx.hir_body_owners().map(|owner| item_name(tcx, owner.to_def_id())).collect();
    names.sort_unstable_by_key(|name| (name.crate_id, name.path_hash));
    names
}

/// The name of every unit the crate is lowered as: none for a crate the compiler would not lower. The split is
/// the compiler's own, made here before the compilation reaches it, and the program keeps it.
///
/// Whether the crate is lowered at all is upstream's to say when the compilation goes on (`start_codegen`); the
/// same conditions are asked here only so that a crate that will not be lowered is not split for nothing.
fn unit_names(tcx: TyCtxt<'_>) -> Vec<String> {
    let failed = tcx.dcx().has_errors_or_delayed_bugs().is_some();
    let code_wanted = tcx.sess.opts.output_types.should_codegen() && !tcx.sess.opts.unstable_opts.no_codegen;
    let lowered = code_wanted && !failed;
    if !lowered {
        return Vec::new();
    }
    units::names(tcx)
}

/// The name an item keeps across compilations.
fn item_name(tcx: TyCtxt<'_>, item: DefId) -> ItemName {
    let hash = tcx.def_path_hash(item);
    ItemName { crate_id: hash.stable_crate_id().as_u64(), path_hash: hash.local_hash().as_u64() }
}
