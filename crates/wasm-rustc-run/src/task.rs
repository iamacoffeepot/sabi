//! Tasks: pieces of work a program does on what it has paused, each in an instance of its own, and the record the
//! runner keeps of each answer.
//!
//! A task's answer is remembered under a key, as a run's result is remembered under its program and input. The
//! key is a digest of the program, the pause, the task, and the task's dependencies: a list of names, each with
//! the digest of what the answer depended on under that name. Nothing reads the key apart: it is found or it is
//! not. Today a task has one dependency, the whole input of the run it was forked from, so any change to the crate
//! gives every task of it a new key. A task that depends on less (the crate's interface and one body, say) names
//! those in the same list, and the key and the record are as they are now.
//!
//! The record is a line of the run log (`"event":"task"`): the key, the answer's digest, and the dependencies.
//!
//! Tasks are run today only where the runner's environment asks (`WASM_RUSTC_PAUSE_TASK`, with
//! `WASM_RUSTC_PAUSES`): every paused program of a run in parts is given the named task, twice. The answers of one
//! pause must be the same artifact, and the same as the one remembered under the key; a difference is the fault
//! `Impure`. A task that faults has no answer, which is recorded (`"event":"task-fault"`) and does not fail the
//! run it was forked from.

use crate::engine::{Stop, TaskRun};
use crate::log::RunLog;
use crate::parts::Tasks;
use crate::view::View;
use crate::{Fault, FaultReason, Request, check};
use std::collections::BTreeSet;
use std::env;
use std::fmt::Write as _;
use std::sync::Arc;
use wasm_rustc_contracts::{Bodies, BodiesTask, Kind, Tag, frame};
use wasm_rustc_digest::Digest;
use wasm_rustc_store::Store;

/// The runner's own environment variable naming the task every paused program of a run in parts is given.
const TASK_VARIABLE: &str = "WASM_RUSTC_PAUSE_TASK";

/// One thing a task's answer depended on: a name the task's kind gives it, and the digest of what was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependency {
    /// A word without spaces, such as `input`.
    pub name: &'static str,
    pub digest: Digest,
}

/// The key the answer of `task` is remembered under, for `program` paused at `pause`, given what the answer
/// depends on. The order `dependencies` are given in does not matter.
#[must_use]
pub fn key(program: Digest, pause: i32, task: Digest, dependencies: &[Dependency]) -> Digest {
    let mut sorted: Vec<&Dependency> = dependencies.iter().collect();
    sorted.sort_by_key(|dependency| (dependency.name, dependency.digest));

    let mut text = format!("wasm-rustc task key 1\nprogram {program}\npause {pause}\ntask {task}\n");
    for dependency in sorted {
        let _ = writeln!(text, "dependency {} {}", dependency.name, dependency.digest);
    }
    Digest::of(text.as_bytes())
}

/// What the answer of any task depends on today: the whole input of the run it was forked from.
fn dependencies_of(request: &Request) -> Vec<Dependency> {
    vec![Dependency { name: "input", digest: request.input }]
}

/// A task the runner's environment names.
pub struct Named {
    /// The framed bytes of the task's artifact.
    framed: Arc<[u8]>,
    /// The kind the task's answer must be.
    answer_kind: Tag,
}

/// The task the runner's environment asks every paused program be given.
pub enum Asked {
    NoTask,
    Task(Named),
}

impl Asked {
    /// The task, as a run in parts carries it.
    pub fn tasks(&self) -> Tasks {
        match self {
            Self::NoTask => Tasks::NoTask,
            Self::Task(named) => Tasks::Each(Arc::clone(&named.framed)),
        }
    }
}

/// The task the runner's environment names.
///
/// # Errors
///
/// A [`Fault`] of the runner's when the environment names no task these contracts have.
pub fn asked() -> Result<Asked, Fault> {
    #[allow(clippy::disallowed_methods)] // the runner's own setting, never the program's
    let Ok(named) = env::var(TASK_VARIABLE) else {
        return Ok(Asked::NoTask);
    };
    let (framed, answer_kind) = match named.as_str() {
        "bodies" => (frame(&BodiesTask), Bodies::TAG),
        _ => return Err(Fault::runner(format!("{TASK_VARIABLE}={named} names no task"))),
    };
    let framed = framed.map_err(Fault::runner)?;
    Ok(Asked::Task(Named { framed: framed.into(), answer_kind }))
}

/// Checks and records what the tasks of one run left. The answers of the tasks run at one pause must be one
/// artifact, and the one remembered under the task's key if one is.
///
/// # Errors
///
/// The fault `Impure` when two runs of a task from one kept program differ, or the answer differs from the one
/// remembered; the runner's own [`Fault`] when the log cannot be read or written.
pub fn settle(
    store: &Store,
    request: &Request,
    view: &View,
    closure: &BTreeSet<Digest>,
    named: &Named,
    runs: Vec<TaskRun>,
) -> Result<(), Fault> {
    let log = RunLog::of(store);
    let task = Digest::of(&named.framed);
    let dependencies = dependencies_of(request);

    let mut answered: Vec<(i32, Result<Digest, Fault>)> = Vec::new();
    for TaskRun { pause, stop, wasi } in runs {
        let answer = match stop {
            Stop::Exited => check::accept(store, view.left(wasi.into_files()), closure, named.answer_kind),
            Stop::Fault(fault) => Err(fault),
        };
        answered.push((pause, answer));
    }

    for at_one_pause in answered.chunk_by(|first, second| first.0 == second.0) {
        let (pause, first) = &at_one_pause[0];
        let key = key(request.program, *pause, task, &dependencies);
        if let Some((_, other)) = at_one_pause.iter().find(|(_, answer)| !same_answer(first, answer)) {
            let detail = format!("the task at pause {pause} gave {} and then {}", said(first), said(other));
            return Err(Fault::new(FaultReason::Impure, detail));
        }

        match first {
            Ok(answer) => {
                let remembered = log.remembered_task(key).map_err(Fault::runner)?;
                if let Some(remembered) = remembered.filter(|remembered| remembered != answer) {
                    let detail =
                        format!("the task at pause {pause} gave {answer} and the answer remembered is {remembered}");
                    return Err(Fault::new(FaultReason::Impure, detail));
                }
                log.task(request, *pause, task, key, *answer, &dependencies).map_err(Fault::runner)?;
            }
            Err(fault) => log.task_fault(request, *pause, task, key, fault).map_err(Fault::runner)?,
        }
    }
    Ok(())
}

/// Whether two runs of a task ended alike: in the same answer, or both in a fault of the same reason.
fn same_answer(first: &Result<Digest, Fault>, second: &Result<Digest, Fault>) -> bool {
    match (first, second) {
        (Ok(first), Ok(second)) => first == second,
        (Err(first), Err(second)) => first.reason == second.reason,
        _ => false,
    }
}

/// How a task ended, for a fault's detail.
fn said(answer: &Result<Digest, Fault>) -> String {
    match answer {
        Ok(answer) => answer.to_string(),
        Err(fault) => format!("the fault {}", fault.reason),
    }
}

#[cfg(test)]
mod tests {
    use super::{Dependency, key};
    use wasm_rustc_digest::Digest;

    #[test]
    fn a_key_follows_what_the_answer_depends_on_and_not_the_order_it_is_listed_in() {
        // Catches the two ways a key goes wrong when a task comes to depend on more than one thing: a dependency
        // left out of the key (an answer found for a crate whose body changed), and a key that follows the order
        // the dependencies were listed in (the same task missed, and done again, for nothing but the order).
        let (program, task) = (Digest::of(b"program"), Digest::of(b"task"));
        let interface = Dependency { name: "interface", digest: Digest::of(b"interface") };
        let body = Dependency { name: "body", digest: Digest::of(b"body") };
        let edited = Dependency { name: "body", digest: Digest::of(b"edited body") };

        let both = [interface.clone(), body.clone()];
        let one = key(program, 1, task, &both);
        assert_eq!(one, key(program, 1, task, &[body, interface.clone()]));
        assert_ne!(one, key(program, 1, task, &[interface, edited]));
        assert_ne!(one, key(program, 1, task, &both[..1]));
        assert_ne!(one, key(program, 2, task, &both));
    }
}
