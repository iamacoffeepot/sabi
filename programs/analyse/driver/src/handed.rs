//! What tasks worked out about bodies, handed to the compilation that goes on: it answers its own queries from it.
//!
//! A compilation paused after expansion can have its bodies checked by tasks, a group of them to a task, each
//! task in an instance of its own ([`crate::checked::write`]). When the compilation goes on it is handed what
//! they wrote ([`hand`]), and the
//! queries a body's check answers are answered here from that, for the bodies it covers: the body's types, its
//! borrow check, its unsafety and transmutes, its calls that unwind across a foreign boundary, and its liveness.
//! Every other query, and these for a body nothing was handed for, is upstream's own: the plain compiler is what
//! happens to anything a task did not carry.
//!
//! The compilation builds its own MIR, and a task that checks for it writes none
//! ([`crate::checked::Wanted::WhatARunTakes`]). MIR refers to allocations, which are written by their content,
//! and a compilation tells allocations apart by more than content: the same bytes are one allocation where a
//! literal made them and another where a constant was evaluated to them, and each is listed in the crate's
//! metadata. Until an allocation is written with where it came from, a compilation that took MIR from a task
//! would list them differently from one that built it. Building MIR is the smaller part of checking a body: the
//! types and the borrow check are the larger.
//!
//! The queries are replaced through upstream's hook for exactly that (`Config::override_queries`), so nothing in
//! the compiler is patched. A whole compilation, which is handed nothing, asks upstream's providers through one
//! look that finds nothing.
//!
//! Four rules keep a compilation that takes these values the same as one that does the work:
//!
//! - **What a task said is lost with its instance**, so what was written by a task that said anything (a
//!   diagnostic, or a lint the source expects) is not used, and the compilation checks those bodies itself.
//! - **A value names definitions and expansions**, and checking a body can make some. What was written is used
//!   only if the compilation has every one it names at the time it first looks.
//! - **Using a feature is remembered by the compiler**, to report the ones declared and never used. The features
//!   a task had used are used here when its values are taken.
//! - **A constant written among types is given its type by the type-check of the body it stands in**, by side
//!   effect and by no query. Those types are written with the bodies, and given here.
//!
//! What is handed is opened when a body's query is first asked, which in a compilation is after the crate is
//! lowered to HIR: upstream's analysis lowers the crate before it checks anything, and a task lowered it before
//! it wrote.

use std::cell::OnceCell;
use std::mem;
use std::sync::{Mutex, OnceLock};

use rustc_data_structures::fx::{FxHashMap, FxIndexMap};
use rustc_errors::ErrorGuaranteed;
use rustc_middle::ty::{self, DefinitionSiteHiddenType, TyCtxt, TypeckResults};
use rustc_middle::util::Providers;
use rustc_session::Session;
use rustc_span::def_id::LocalDefId;

use crate::checked::{Liveness, Places, Root};
use crate::relocate::{Opened, Relocated};

/// What the runner gave this program for the compilation it goes on with, until the compilation first looks.
static GIVEN: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

/// Upstream's providers, as they were when this module replaced some.
static UPSTREAM: OnceLock<Providers> = OnceLock::new();

thread_local! {
    /// What the compilation on this thread was handed, opened. A program compiles one crate, so this is that
    /// compilation's; a process that compiles more than one is handed nothing, and holds nothing here.
    static HANDED: OnceCell<Handed> = const { OnceCell::new() };
}

/// Hands the compilation this program goes on with what tasks wrote: each element what one
/// [`crate::checked::write`] returned.
pub(crate) fn hand(written: Vec<Vec<u8>>) {
    if let Ok(mut given) = GIVEN.lock() {
        given.extend(written);
    }
}

/// Upstream's hook to replace query providers: the queries a body's check answers are answered from what was
/// handed, and upstream's providers are kept for everything else.
pub(crate) fn answer_from_what_is_handed(_: &Session, providers: &mut Providers) {
    UPSTREAM.get_or_init(|| *providers);
    providers.queries.typeck_root = typeck_root;
    providers.queries.check_unsafety = check_unsafety;
    providers.queries.mir_borrowck = mir_borrowck;
    providers.queries.check_transmutes = check_transmutes;
    providers.queries.has_ffi_unwind_calls = has_ffi_unwind_calls;
    providers.queries.check_liveness = check_liveness;
}

/// Upstream's providers.
fn upstream() -> &'static Providers {
    let Some(upstream) = UPSTREAM.get() else {
        unreachable!("a provider of this module is asked only once the module has replaced upstream's");
    };
    upstream
}

/// What a compilation was handed and can use: what each task wrote, and where each body's values are.
struct Handed {
    written: Vec<Opened>,
    /// For each body, which element of `written` holds its values, and where.
    bodies: FxHashMap<LocalDefId, (usize, Places)>,
}

impl Handed {
    /// Opens what the program was given, and keeps what the compilation of `tcx` can use.
    fn open(tcx: TyCtxt<'_>) -> Self {
        let given = GIVEN.lock().map(|mut given| mem::take(&mut *given)).unwrap_or_default();
        let mut handed = Self { written: Vec::new(), bodies: FxHashMap::default() };
        for written in given {
            let Ok(opened) = Opened::open(written.into_boxed_slice()) else {
                continue;
            };
            let Some(bodies) = usable(tcx, &opened) else {
                continue;
            };
            let element = handed.written.len();
            handed.bodies.extend(bodies.into_iter().map(|(body, places)| (body, (element, places))));
            handed.written.push(opened);
        }
        handed
    }
}

/// The bodies `opened` holds values for, when the compilation of `tcx` can use it: nothing was said when it was
/// written, and the compilation has everything it names. The features its writer used are then used here, and
/// the constants among types that its bodies' items hold are given their types.
fn usable(tcx: TyCtxt<'_>, opened: &Opened) -> Option<Vec<(LocalDefId, Places)>> {
    opened.names_only_what_is_held_by(tcx).ok()?;
    let from = opened.read_by(tcx);
    let root = Root::read(&from);
    if root.said_something {
        return None;
    }

    for feature in root.features_used {
        // Asking is using: this is how the compiler comes to remember a feature as used.
        let _ = tcx.features().enabled(feature);
    }
    for (name, given) in root.constant_types {
        if let Some(constant) = tcx.def_path_hash_to_def_id(name).and_then(|constant| constant.as_local()) {
            tcx.feed_anon_const_type(constant, ty::EarlyBinder::bind(tcx, given));
        }
    }
    let local = |(name, at): &(_, u64)| {
        let body = tcx.def_path_hash_to_def_id(*name)?.as_local()?;
        Some((body, Places::read(&from, *at)))
    };
    Some(root.bodies.iter().filter_map(local).collect())
}

/// What `take` reads of the values handed for `body`: none when nothing was handed for it, or not that value.
fn handed<'tcx, T>(
    tcx: TyCtxt<'tcx>,
    body: LocalDefId,
    take: impl FnOnce(&Places, &Relocated<'_, 'tcx>) -> Option<T>,
) -> Option<T> {
    HANDED.with(|handed| {
        let handed = handed.get_or_init(|| Handed::open(tcx));
        let (element, places) = handed.bodies.get(&body)?;
        take(places, &handed.written[*element].read_by(tcx))
    })
}

fn typeck_root<'tcx>(tcx: TyCtxt<'tcx>, body: LocalDefId) -> &'tcx TypeckResults<'tcx> {
    match handed(tcx, body, |places, from| places.types(from)) {
        Some(types) => tcx.arena.alloc(types),
        None => (upstream().queries.typeck_root)(tcx, body),
    }
}

/// A body whose types were handed was checked alone, and its unsafety with them.
fn check_unsafety(tcx: TyCtxt<'_>, body: LocalDefId) {
    let checked = handed(tcx, body, |places, _| places.has_types().then_some(())).is_some();
    if !checked {
        (upstream().queries.check_unsafety)(tcx, body);
    }
}

fn mir_borrowck<'tcx>(
    tcx: TyCtxt<'tcx>,
    body: LocalDefId,
) -> Result<&'tcx FxIndexMap<LocalDefId, DefinitionSiteHiddenType<'tcx>>, ErrorGuaranteed> {
    match handed(tcx, body, |places, from| places.hidden_types(from)) {
        Some(hidden_types) => Ok(tcx.arena.alloc(hidden_types.into_iter().collect::<FxIndexMap<_, _>>())),
        None => (upstream().queries.mir_borrowck)(tcx, body),
    }
}

/// A body whose borrow check was handed had its transmutes checked after it.
fn check_transmutes(tcx: TyCtxt<'_>, body: LocalDefId) -> Result<(), ErrorGuaranteed> {
    let checked = handed(tcx, body, |places, _| places.has_hidden_types().then_some(())).is_some();
    if checked {
        return Ok(());
    }
    (upstream().queries.check_transmutes)(tcx, body)
}

fn has_ffi_unwind_calls(tcx: TyCtxt<'_>, body: LocalDefId) -> bool {
    match handed(tcx, body, |places, from| places.effects(from)) {
        Some((unwinds, _)) => unwinds,
        None => (upstream().queries.has_ffi_unwind_calls)(tcx, body),
    }
}

fn check_liveness<'tcx>(tcx: TyCtxt<'tcx>, body: LocalDefId) -> Liveness<'tcx> {
    match handed(tcx, body, |places, from| places.effects(from)) {
        Some((_, liveness)) => liveness,
        None => (upstream().queries.check_liveness)(tcx, body),
    }
}
