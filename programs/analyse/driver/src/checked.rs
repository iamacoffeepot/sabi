//! What checking bodies works out, written for another instance, and read back against what this one works out.
//!
//! Checking a body here is what upstream's analysis does for each body of a crate
//! (`rustc_interface::passes::run_required_analyses`), step for step: its unsafety, its borrows, its transmutes,
//! its calls that unwind across a foreign boundary, its liveness, its MIR with drops elaborated where code is
//! wanted or the body is a constant's, and the layout of a coroutine. What is kept of that are the values the
//! rest of a compilation reads: the body's types, the hidden types its borrow check settled, whether it calls
//! across a foreign boundary that may unwind, what its liveness found, its MIR with drops elaborated, and its
//! promoted constants.
//!
//! [`write`] checks some bodies and writes those values ([`crate::relocate`]), each where a reader can find it
//! without reading the others ([`Places`]), behind what a reader must know before it uses any ([`Root`]).
//! [`compare`] reads what another instance wrote, checks the same bodies itself, and says whether each value read
//! is the value it worked out. Two values are the same when their stable hashes are, which is the compiler's own
//! word for "the same value in another session": a hash over what things are named, never over where an
//! instance holds them. A compilation that is handed what was written answers its own queries from it
//! ([`crate::handed`]).
//!
//! Two orders matter, and both are the order a whole compilation keeps. A constant written among types (a
//! const argument, say) has its type from whoever lowered the path it stands in, so the item that holds it is
//! checked for well-formedness, and that item's body type-checked, before the constant is. And a constant's MIR
//! is taken out of the query that made it the first time the constant is evaluated, which another body's check
//! may do: the MIR written for a body is the MIR as far as this instance has taken it ([`Stage`]).
//!
//! Bodies with errors are not written. An error cannot be written at all (the compiler refuses to encode the
//! proof that one was reported), and what a body with errors means to the rest of a compilation is the error.

use rustc_data_structures::fingerprint::Fingerprint;
use rustc_data_structures::stable_hash::{StableHash, StableHasher};
use rustc_data_structures::steal::Steal;
use rustc_hir::ConstContext;
use rustc_hir::def::DefKind;
use rustc_index::IndexVec;
use rustc_middle::mir::{Body, Promoted};
use rustc_middle::ty::{self, DefinitionSiteHiddenType, Ty, TyCtxt, TypeVisitableExt, TypeckResults};
use rustc_serialize::{Decodable, Decoder as _, Encodable, Encoder as _};
use rustc_span::Symbol;
use rustc_span::def_id::{DefPathHash, LocalDefId};
use wasm_rustc_contracts::ItemName;

use crate::relocate::{Encoder, Opened, Relocated};

/// The hidden types a borrow check settled, in the order it settled them.
pub(crate) type HiddenTypes<'tcx> = Vec<(LocalDefId, DefinitionSiteHiddenType<'tcx>)>;

/// What the liveness of a body found: the captures of a closure that are never read.
pub(crate) type Liveness<'tcx> = rustc_middle::queries::check_liveness::ProvidedValue<'tcx>;

/// What checking one body worked out, as this instance holds it.
struct Checked<'tcx> {
    /// The body's types: none for a body whose types are checked with the body around it, as a closure's are.
    types: Option<&'tcx TypeckResults<'tcx>>,
    /// The hidden types the body's borrow check settled: none for a body borrow-checked with the body around it,
    /// and for a constant plain enough to have no MIR.
    hidden_types: Option<HiddenTypes<'tcx>>,
    /// Whether the body calls across a foreign boundary that may unwind, and what its liveness found: none for a
    /// constant plain enough to have no MIR.
    effects: Option<(bool, &'tcx Liveness<'tcx>)>,
    /// The body's MIR with drops elaborated, and its promoted constants: none where the analysis does not ask
    /// for them (no code is wanted and the body is not a constant's).
    mir: Option<(&'tcx Steal<Body<'tcx>>, &'tcx IndexVec<Promoted, Body<'tcx>>)>,
}

/// How far an instance has taken a body's MIR: which query holds it now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    /// With drops elaborated (`mir_drops_elaborated_and_const_checked`).
    Elaborated,
    /// Ready for evaluation at compile time (`mir_for_ctfe`): the MIR of a constant or a static that has been
    /// evaluated, which took it from the stage before.
    Evaluated,
}

/// Looks at the MIR of `body` as far as this instance has taken it, given the query result that held it with
/// drops elaborated.
///
/// # Errors
///
/// A body whose MIR was taken for a stage that is not written: a function's, optimised.
fn latest_mir<'tcx, R>(
    tcx: TyCtxt<'tcx>,
    body: LocalDefId,
    elaborated: &Steal<Body<'tcx>>,
    look: impl FnOnce(Stage, &Body<'tcx>) -> R,
) -> Result<R, String> {
    if !elaborated.is_stolen() {
        return Ok(look(Stage::Elaborated, &elaborated.borrow()));
    }
    let context = tcx.hir_body_const_context(body);
    let evaluated = matches!(context, Some(ConstContext::Const { .. } | ConstContext::Static(_)));
    if evaluated {
        return Ok(look(Stage::Evaluated, tcx.mir_for_ctfe(body)));
    }
    Err(format!("the MIR of {} was taken for a later step", tcx.def_path_str(body)))
}

/// How much of a body's check is done and written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wanted {
    /// Everything upstream's analysis does for a body, its MIR with drops elaborated and its promoted constants
    /// among what is written.
    Everything,
    /// What a compilation that goes on takes ([`crate::handed`]): the types, the borrow check, and the checks
    /// done with them. The MIR is neither elaborated nor written, and the compilation that goes on builds its own.
    WhatARunTakes,
}

/// Checks `body` as upstream's analysis checks each body of a crate, as far as `wanted`.
fn check<'tcx>(tcx: TyCtxt<'tcx>, body: LocalDefId, wanted: Wanted) -> Result<Checked<'tcx>, String> {
    // A constant among types takes its type from the lowering of the path it stands in, which is done when the
    // item that holds it is checked for well-formedness (a path in the item's signature) or type-checked (a path
    // in its body). A whole compilation has done both for every item before it checks any body.
    if tcx.def_kind(body) == DefKind::AnonConst {
        let holder = tcx.local_def_id_to_hir_id(body).owner.def_id;
        tcx.ensure_ok().check_well_formed(holder);
        if tcx.hir_maybe_body_owned_by(holder).is_some() {
            tcx.ensure_ok().typeck(holder);
        }
    }

    let alone = !tcx.is_typeck_child(body.to_def_id());
    let types = alone.then(|| tcx.typeck(body));
    if alone {
        tcx.ensure_ok().check_unsafety(body);
    }
    if tcx.is_trivial_const(body) {
        return Ok(Checked { types, hidden_types: None, effects: None, mir: None });
    }

    let mut hidden_types = None;
    if alone {
        let settled = tcx.mir_borrowck(body);
        let settled = settled.map_err(|_| format!("{} does not pass the borrow check", tcx.def_path_str(body)))?;
        hidden_types = Some(settled.iter().map(|(of, hidden)| (*of, *hidden)).collect());
        tcx.ensure_ok().check_transmutes(body);
        if !tcx.sess.opts.unstable_opts.offload.is_empty() {
            tcx.ensure_ok().check_offloads(body);
        }
    }
    let effects = Some((tcx.has_ffi_unwind_calls(body), tcx.check_liveness(body)));

    if wanted == Wanted::WhatARunTakes {
        return Ok(Checked { types, hidden_types, effects, mir: None });
    }

    let wants_mir = tcx.sess.opts.output_types.should_codegen() || tcx.hir_body_const_context(body).is_some();
    let mir = wants_mir.then(|| (tcx.mir_drops_elaborated_and_const_checked(body), tcx.promoted_mir(body)));

    let is_coroutine = tcx.is_coroutine(body.to_def_id());
    if is_coroutine && !tcx.is_async_drop_in_place_coroutine(body.to_def_id()) {
        let coroutine = tcx.type_of(body).instantiate_identity().skip_norm_wip();
        tcx.ensure_ok().layout_of(ty::TypingEnv::codegen(tcx, body.to_def_id()).as_query_input(coroutine));
    }
    Ok(Checked { types, hidden_types, effects, mir })
}

/// Where the values of one body are written: a position for each value there is, so that a reader takes one
/// without reading the others.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Places {
    types: Option<u64>,
    hidden_types: Option<u64>,
    effects: Option<u64>,
    /// The stage the MIR was written at, the MIR, and the promoted constants.
    mir: Option<(Stage, u64, u64)>,
}

impl Stage {
    fn of_number(number: u8) -> Self {
        match number {
            0 => Self::Elaborated,
            1 => Self::Evaluated,
            number => panic!("MIR written at the stage {number}"),
        }
    }
}

impl Places {
    fn write(self, encoder: &mut Encoder<'_>) {
        let mir = self.mir.map(|(stage, mir, promoted)| (stage as u8, mir, promoted));
        (self.types, self.hidden_types, self.effects, mir).encode(encoder);
    }

    /// The places written at `at`.
    pub(crate) fn read(from: &Relocated<'_, '_>, at: u64) -> Self {
        type Written = (Option<u64>, Option<u64>, Option<u64>, Option<(u8, u64, u64)>);
        let (types, hidden_types, effects, mir) = Written::decode(&mut from.at(at as usize));
        let mir = mir.map(|(stage, mir, promoted)| (Stage::of_number(stage), mir, promoted));
        Self { types, hidden_types, effects, mir }
    }

    /// Whether the body's types were written: it was type-checked alone, and its unsafety checked with it.
    pub(crate) fn has_types(&self) -> bool {
        self.types.is_some()
    }

    /// Whether the body's hidden types were written: it was borrow-checked alone, and its transmutes checked.
    pub(crate) fn has_hidden_types(&self) -> bool {
        self.hidden_types.is_some()
    }

    /// The body's types, when they were written.
    pub(crate) fn types<'tcx>(&self, from: &Relocated<'_, 'tcx>) -> Option<TypeckResults<'tcx>> {
        self.types.map(|at| TypeckResults::decode(&mut from.at(at as usize)))
    }

    /// The hidden types the body's borrow check settled, when it was borrow-checked alone.
    pub(crate) fn hidden_types<'tcx>(&self, from: &Relocated<'_, 'tcx>) -> Option<HiddenTypes<'tcx>> {
        self.hidden_types.map(|at| HiddenTypes::decode(&mut from.at(at as usize)))
    }

    /// Whether the body calls across a foreign boundary that may unwind, and what its liveness found.
    pub(crate) fn effects<'tcx>(&self, from: &Relocated<'_, 'tcx>) -> Option<(bool, Liveness<'tcx>)> {
        self.effects.map(|at| <(bool, Liveness<'tcx>)>::decode(&mut from.at(at as usize)))
    }

    /// The stage the body's MIR was written at, when it was written.
    pub(crate) fn stage(&self) -> Option<Stage> {
        self.mir.map(|(stage, _, _)| stage)
    }

    /// The body's MIR, as far as the writer had taken it.
    pub(crate) fn mir<'tcx>(&self, from: &Relocated<'_, 'tcx>) -> Option<Body<'tcx>> {
        self.mir.map(|(_, at, _)| Body::decode(&mut from.at(at as usize)))
    }

    /// The body's promoted constants.
    pub(crate) fn promoted<'tcx>(&self, from: &Relocated<'_, 'tcx>) -> Option<IndexVec<Promoted, Body<'tcx>>> {
        self.mir.map(|(_, _, at)| IndexVec::decode(&mut from.at(at as usize)))
    }
}

impl<'tcx> Checked<'tcx> {
    /// Writes the values, and then where each is: the position of those [`Places`].
    fn write(&self, tcx: TyCtxt<'tcx>, of: LocalDefId, encoder: &mut Encoder<'tcx>) -> Result<u64, String> {
        let mut places = Places { types: None, hidden_types: None, effects: None, mir: None };
        if let Some(types) = self.types {
            places.types = Some(encoder.position() as u64);
            types.encode(encoder);
        }
        if let Some(hidden_types) = &self.hidden_types {
            places.hidden_types = Some(encoder.position() as u64);
            hidden_types.encode(encoder);
        }
        if let Some((unwinds, liveness)) = self.effects {
            places.effects = Some(encoder.position() as u64);
            (unwinds, liveness).encode(encoder);
        }
        if let Some((elaborated, promoted)) = self.mir {
            let at = encoder.position() as u64;
            let stage = latest_mir(tcx, of, elaborated, |stage, mir| {
                mir.encode(encoder);
                stage
            })?;
            places.mir = Some((stage, at, encoder.position() as u64));
            promoted.encode(encoder);
        }

        let at = encoder.position() as u64;
        places.write(encoder);
        Ok(at)
    }
}

/// What a reader starts from: what it must know before it uses any value, and where each body's values are.
pub(crate) struct Root<'tcx> {
    /// Whether checking the bodies said anything: emitted a diagnostic, or met a lint the source expects. What
    /// was said went to the writer's instance and is lost with it, so a compilation that would have said it too
    /// must check these bodies itself.
    pub(crate) said_something: bool,
    /// Every feature of the language or the library the writer had used by the time it had checked the bodies. A
    /// compilation that takes the values without doing the work has not used them, and would report one as
    /// declared and never used.
    pub(crate) features_used: Vec<Symbol>,
    /// The type of each constant written among types that an item of these bodies holds, by the constant's
    /// name. No query works such a type out: the constant is given it, by side effect, when the path it stands
    /// in is lowered, which for a path in a body is the body's type-check. A compilation that takes a body's
    /// types without checking it gives its constants their types from here.
    pub(crate) constant_types: Vec<(DefPathHash, Ty<'tcx>)>,
    /// Where the [`Places`] of each body are, by the body's name.
    pub(crate) bodies: Vec<(DefPathHash, u64)>,
}

impl<'tcx> Root<'tcx> {
    fn write(&self, encoder: &mut Encoder<'tcx>) {
        encoder.emit_bool(self.said_something);
        self.features_used.encode(encoder);
        self.constant_types.encode(encoder);
        self.bodies.encode(encoder);
    }

    /// The root of what `from` reads.
    pub(crate) fn read(from: &Relocated<'_, 'tcx>) -> Self {
        let mut decoder = from.root();
        let said_something = decoder.read_bool();
        let features_used = Vec::<Symbol>::decode(&mut decoder);
        let constant_types = Vec::<(DefPathHash, Ty<'tcx>)>::decode(&mut decoder);
        let bodies = Vec::<(DefPathHash, u64)>::decode(&mut decoder);
        Self { said_something, features_used, constant_types, bodies }
    }
}

/// The type of each constant written among types that the items of `bodies` hold, as this instance has it once
/// the bodies are checked, in the order of the constants' names. A constant that was given no type (its path did
/// not resolve) has an error for one, and is left out.
fn constant_types<'tcx>(tcx: TyCtxt<'tcx>, bodies: &[LocalDefId]) -> Vec<(DefPathHash, Ty<'tcx>)> {
    let item_of = |body: LocalDefId| tcx.local_def_id_to_hir_id(body).owner.def_id;
    let items: Vec<LocalDefId> = bodies.iter().copied().map(item_of).collect();

    let mut types = Vec::new();
    for constant in tcx.hir_body_owners() {
        let among_types = tcx.def_kind(constant) == DefKind::AnonConst
            && tcx.anon_const_kind(constant) != ty::AnonConstKind::NonTypeSystemInline;
        if !among_types || !items.contains(&item_of(constant)) {
            continue;
        }
        let given = tcx.type_of(constant).skip_binder();
        if !given.references_error() {
            types.push((tcx.def_path_hash(constant.to_def_id()), given));
        }
    }
    types.sort_unstable_by_key(|(name, _)| *name);
    types
}

/// The stable hash of each value checking a body works out: what [`Checked`] holds, by value.
#[derive(Debug, PartialEq, Eq)]
struct Prints {
    types: Option<Fingerprint>,
    hidden_types: Option<Fingerprint>,
    effects: Option<Fingerprint>,
    /// The stage the MIR is at, the MIR, and the promoted constants.
    mir: Option<(Stage, Fingerprint, Fingerprint)>,
}

impl Prints {
    /// Of what this instance worked out.
    fn of<'tcx>(tcx: TyCtxt<'tcx>, body: LocalDefId, checked: &Checked<'tcx>) -> Result<Self, String> {
        let mut mir = None;
        if let Some((elaborated, promoted)) = checked.mir {
            let (stage, latest) = latest_mir(tcx, body, elaborated, |stage, mir| (stage, print(tcx, mir)))?;
            mir = Some((stage, latest, print(tcx, promoted)));
        }
        let types = checked.types.map(|types| print(tcx, types));
        let hidden_types = checked.hidden_types.as_ref().map(|hidden_types| print(tcx, hidden_types));
        let effects = checked.effects.map(|(unwinds, liveness)| print(tcx, &(unwinds, liveness)));
        Ok(Self { types, hidden_types, effects, mir })
    }

    /// Of what another instance wrote at `places`, and the MIR it wrote, kept to say where a difference lies.
    fn read<'tcx>(tcx: TyCtxt<'tcx>, from: &Relocated<'_, 'tcx>, places: Places) -> (Self, Option<Body<'tcx>>) {
        let types = places.types(from).map(|types| print(tcx, &types));
        let hidden_types = places.hidden_types(from).map(|hidden_types| print(tcx, &hidden_types));
        let effects = places.effects(from).map(|(unwinds, liveness)| print(tcx, &(unwinds, &liveness)));
        let written = places.mir(from);
        let latest = written.as_ref().map(|written| print(tcx, written));
        let promoted = places.promoted(from).map(|promoted| print(tcx, &promoted));
        let mir = match (places.stage(), latest, promoted) {
            (Some(stage), Some(latest), Some(promoted)) => Some((stage, latest, promoted)),
            _ => None,
        };
        (Self { types, hidden_types, effects, mir }, written)
    }
}

/// Where two MIR bodies that should be one first differ, as the compiler prints them. An allocation's number is
/// left out: it is the instance's own.
fn first_difference(read: &Body<'_>, own: &Body<'_>) -> String {
    let unnumbered = |line: &str| {
        let unnumbered = |part: &str| part.trim_start_matches(|digit: char| digit.is_ascii_digit()).to_owned();
        line.trim().split("alloc").map(unnumbered).collect::<Vec<String>>().join("alloc")
    };
    let (read, own) = (format!("{read:#?}"), format!("{own:#?}"));
    let lines = read.lines().map(unnumbered).zip(own.lines().map(unnumbered));
    let differing = lines.enumerate().find(|(_, (read, own))| read != own);
    match differing {
        Some((line, (read, own))) => format!("at line {line} of the MIR, read `{read}` and worked out `{own}`"),
        None => "the MIR prints alike".to_owned(),
    }
}

/// The stable hash of `value`.
fn print<T: StableHash>(tcx: TyCtxt<'_>, value: &T) -> Fingerprint {
    tcx.with_stable_hashing_context(|mut context| {
        let mut hasher = StableHasher::new();
        value.stable_hash(&mut context, &mut hasher);
        hasher.finish()
    })
}

/// The body of this crate named `name`.
fn named(tcx: TyCtxt<'_>, name: DefPathHash) -> Result<LocalDefId, String> {
    let item = tcx.def_path_hash_to_def_id(name).and_then(|item| item.as_local());
    let item = item.ok_or_else(|| format!("the crate has no item named {name:?}"))?;
    if tcx.hir_maybe_body_owned_by(item).is_none() {
        return Err(format!("{} has no body", tcx.def_path_str(item)));
    }
    Ok(item)
}

/// Checks each of `bodies`, as far as `wanted`, and writes what that worked out, behind its [`Root`].
/// `said_something` is asked once the bodies are checked: whether this instance has emitted a diagnostic since
/// the caller began to count.
///
/// This is for an instance that does nothing else with its compilation: the lints the source expects that were
/// met before the checks are forgotten, so that the ones the checks meet can be told apart.
///
/// # Errors
///
/// What stops the bodies being written: a name that is no body of this crate, an error in a body, or a report of
/// its own fault that the compiler holds back to its end.
pub(crate) fn write(
    tcx: TyCtxt<'_>,
    bodies: &[ItemName],
    wanted: Wanted,
    said_something: impl FnOnce() -> bool,
) -> Result<Vec<u8>, String> {
    drop(tcx.dcx().steal_fulfilled_expectation_ids());

    let mut checked = Vec::new();
    for body in bodies {
        let name = DefPathHash(Fingerprint::new(body.crate_id, body.path_hash));
        let body = named(tcx, name)?;
        checked.push((name, body, check(tcx, body, wanted)?));
    }
    if tcx.dcx().has_errors().is_some() {
        return Err("the bodies have errors".to_owned());
    }
    // The compiler holds some reports back to its end: a fault of its own, which it reports only when no error
    // was, and a diagnostic kept for a later check to finish. Both would be lost with this instance. The first
    // stops the bodies being written; the second is emitted here, so that it counts as something said.
    if tcx.dcx().has_errors_or_delayed_bugs().is_some() {
        return Err("the compiler holds a report of its own fault".to_owned());
    }
    tcx.dcx().emit_stashed_diagnostics();
    let met_an_expected_lint = !tcx.dcx().steal_fulfilled_expectation_ids().is_empty();
    let said_something = said_something() || met_an_expected_lint;

    // Symbols are numbered by the instance, so the features are put in the order of their names.
    let mut features_used: Vec<Symbol> = tcx.query_system.used_features.lock().keys().copied().collect();
    features_used.sort_unstable_by(|first, second| first.as_str().cmp(second.as_str()));

    let checked_bodies: Vec<LocalDefId> = checked.iter().map(|(_, body, _)| *body).collect();
    let constant_types = constant_types(tcx, &checked_bodies);

    let mut encoder = Encoder::new(tcx);
    let mut places: Vec<(DefPathHash, u64)> = Vec::new();
    for (name, body, checked) in &checked {
        places.push((*name, checked.write(tcx, *body, &mut encoder)?));
    }
    let root = encoder.position();
    Root { said_something, features_used, constant_types, bodies: places }.write(&mut encoder);
    Ok(encoder.finish(root))
}

/// Reads what [`write`] wrote in another instance, checks the same bodies here, and compares: how many bodies
/// there were, when every value read is the value this instance worked out. Everything is read before anything
/// is checked here, so what is read cannot lean on what this instance has already worked out.
///
/// # Errors
///
/// The first body whose values differ, what stops this instance checking a body, and a definition or an expansion
/// that what was written names and this instance does not have: one that checking the bodies made.
pub(crate) fn compare(tcx: TyCtxt<'_>, written: &[u8]) -> Result<u64, String> {
    let opened = Opened::open(written.into())?;
    opened
        .names_only_what_is_held_by(tcx)
        .map_err(|unheld| format!("what was written cannot be read here: {unheld}"))?;
    let relocated = opened.read_by(tcx);
    let places = Root::read(&relocated).bodies;

    let mut read = Vec::new();
    for (name, at) in &places {
        let body = named(tcx, *name)?;
        read.push((body, Prints::read(tcx, &relocated, Places::read(&relocated, *at))));
    }

    // Every body is checked before any is looked at, as the writer checked every body before it wrote any: how
    // far a constant's MIR has been taken depends on which bodies have been checked.
    let mut checked = Vec::new();
    for (body, _) in &read {
        checked.push(check(tcx, *body, Wanted::Everything)?);
    }

    for ((body, (read, written)), checked) in read.iter().zip(&checked) {
        let own = Prints::of(tcx, *body, checked)?;
        if *read == own {
            continue;
        }
        let mut whereabouts = String::new();
        if let (Some(written), Some((elaborated, _))) = (written, checked.mir) {
            whereabouts = latest_mir(tcx, *body, elaborated, |_, own| first_difference(written, own))?;
        }
        let body = tcx.def_path_str(*body);
        return Err(format!("{body}: {whereabouts}; read {read:?}, and this instance works out {own:?}"));
    }
    Ok(places.len() as u64)
}
