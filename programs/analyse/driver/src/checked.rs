//! What checking bodies works out, written for another instance, and read back against what this one works out.
//!
//! Checking a body here is what upstream's analysis does for each body of a crate
//! (`rustc_interface::passes::run_required_analyses`), step for step: its unsafety, its borrows, its transmutes,
//! its calls that unwind across a foreign boundary, its liveness, its MIR with drops elaborated where code is
//! wanted or the body is a constant's, and the layout of a coroutine. What is kept of that are the values the
//! rest of a compilation reads: the body's types, the hidden types its borrow check settled, its MIR with drops
//! elaborated, and its promoted constants.
//!
//! [`write`] checks some bodies and writes those values ([`crate::relocate`]). [`compare`] reads what another
//! instance wrote, checks the same bodies itself, and says whether each value read is the value it worked out.
//! Two values are the same when their stable hashes are, which is the compiler's own word for "the same value in
//! another session": a hash over what things are named, never over where an instance holds them.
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
use rustc_middle::ty::{self, DefinitionSiteHiddenType, TyCtxt, TypeckResults};
use rustc_serialize::{Decodable, Decoder as _, Encodable, Encoder as _};
use rustc_span::def_id::{DefPathHash, LocalDefId};
use wasm_rustc_contracts::ItemName;

use crate::relocate::{Decoder, Encoder, Relocated};

/// The hidden types a borrow check settled, in the order it settled them.
type HiddenTypes<'tcx> = Vec<(LocalDefId, DefinitionSiteHiddenType<'tcx>)>;

/// What checking one body worked out, as this instance holds it.
struct Checked<'tcx> {
    /// The body's types: none for a body whose types are checked with the body around it, as a closure's are.
    types: Option<&'tcx TypeckResults<'tcx>>,
    /// The hidden types the body's borrow check settled: none for a body borrow-checked with the body around it,
    /// and for a constant plain enough to have no MIR.
    hidden_types: Option<HiddenTypes<'tcx>>,
    /// The body's MIR with drops elaborated, and its promoted constants: none where the analysis does not ask
    /// for them (no code is wanted and the body is not a constant's).
    mir: Option<(&'tcx Steal<Body<'tcx>>, &'tcx IndexVec<Promoted, Body<'tcx>>)>,
}

/// How far an instance has taken a body's MIR: which query holds it now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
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

/// Checks `body` as upstream's analysis checks each body of a crate.
fn check<'tcx>(tcx: TyCtxt<'tcx>, body: LocalDefId) -> Result<Checked<'tcx>, String> {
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
        return Ok(Checked { types, hidden_types: None, mir: None });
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
    tcx.ensure_ok().has_ffi_unwind_calls(body);
    tcx.ensure_ok().check_liveness(body);

    let wants_mir = tcx.sess.opts.output_types.should_codegen() || tcx.hir_body_const_context(body).is_some();
    let mir = wants_mir.then(|| (tcx.mir_drops_elaborated_and_const_checked(body), tcx.promoted_mir(body)));

    let is_coroutine = tcx.is_coroutine(body.to_def_id());
    if is_coroutine && !tcx.is_async_drop_in_place_coroutine(body.to_def_id()) {
        let coroutine = tcx.type_of(body).instantiate_identity().skip_norm_wip();
        tcx.ensure_ok().layout_of(ty::TypingEnv::codegen(tcx, body.to_def_id()).as_query_input(coroutine));
    }
    Ok(Checked { types, hidden_types, mir })
}

impl<'tcx> Checked<'tcx> {
    /// Writes the values, each after whether there is one.
    fn write(&self, tcx: TyCtxt<'tcx>, of: LocalDefId, encoder: &mut Encoder<'tcx>) -> Result<(), String> {
        encoder.emit_bool(self.types.is_some());
        if let Some(types) = self.types {
            types.encode(encoder);
        }

        encoder.emit_bool(self.hidden_types.is_some());
        if let Some(hidden_types) = &self.hidden_types {
            hidden_types.encode(encoder);
        }

        encoder.emit_bool(self.mir.is_some());
        if let Some((elaborated, promoted)) = self.mir {
            latest_mir(tcx, of, elaborated, |stage, mir| {
                encoder.emit_u8(stage as u8);
                mir.encode(encoder);
            })?;
            promoted.encode(encoder);
        }
        Ok(())
    }
}

/// The stable hash of each value checking a body works out: what [`Checked`] holds, by value.
#[derive(Debug, PartialEq, Eq)]
struct Prints {
    types: Option<Fingerprint>,
    hidden_types: Option<Fingerprint>,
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
        Ok(Self { types, hidden_types, mir })
    }

    /// Of what another instance wrote with [`Checked::write`], and the MIR it wrote, kept to say where a
    /// difference lies.
    fn read<'tcx>(tcx: TyCtxt<'tcx>, decoder: &mut Decoder<'_, '_, 'tcx>) -> (Self, Option<Body<'tcx>>) {
        let types = decoder.read_bool().then(|| print(tcx, &TypeckResults::decode(decoder)));
        let hidden_types = decoder.read_bool().then(|| print(tcx, &HiddenTypes::decode(decoder)));
        let mut mir = None;
        let mut written = None;
        if decoder.read_bool() {
            let stage = match decoder.read_u8() {
                0 => Stage::Elaborated,
                1 => Stage::Evaluated,
                stage => panic!("MIR written at the stage {stage}"),
            };
            let latest = Body::decode(decoder);
            let promoted = print(tcx, &IndexVec::<Promoted, Body<'tcx>>::decode(decoder));
            mir = Some((stage, print(tcx, &latest), promoted));
            written = Some(latest);
        }
        (Self { types, hidden_types, mir }, written)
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

/// Checks each of `bodies` and writes what that worked out: where each body's values are, by its name, is the
/// root of what is written.
///
/// # Errors
///
/// What stops the bodies being written: a name that is no body of this crate, or an error in a body.
pub(crate) fn write(tcx: TyCtxt<'_>, bodies: &[ItemName]) -> Result<Vec<u8>, String> {
    let mut checked = Vec::new();
    for body in bodies {
        let name = DefPathHash(Fingerprint::new(body.crate_id, body.path_hash));
        let body = named(tcx, name)?;
        checked.push((name, body, check(tcx, body)?));
    }
    if tcx.dcx().has_errors().is_some() {
        return Err("the bodies have errors".to_owned());
    }

    let mut encoder = Encoder::new(tcx);
    let mut places: Vec<(DefPathHash, u64)> = Vec::new();
    for (name, body, checked) in &checked {
        places.push((*name, encoder.position() as u64));
        checked.write(tcx, *body, &mut encoder)?;
    }
    let root = encoder.position();
    places.encode(&mut encoder);
    Ok(encoder.finish(root))
}

/// Reads what [`write`] wrote in another instance, checks the same bodies here, and compares: how many bodies
/// there were, when every value read is the value this instance worked out. Everything is read before anything
/// is checked here, so what is read cannot lean on what this instance has already worked out.
///
/// # Errors
///
/// The first body whose values differ, and what stops this instance checking a body.
pub(crate) fn compare(tcx: TyCtxt<'_>, written: &[u8]) -> Result<u64, String> {
    let relocated = Relocated::open(tcx, written)?;
    let places = Vec::<(DefPathHash, u64)>::decode(&mut relocated.root());

    let mut read = Vec::new();
    for (name, at) in &places {
        let body = named(tcx, *name)?;
        read.push((body, Prints::read(tcx, &mut relocated.at(*at as usize))));
    }

    // Every body is checked before any is looked at, as the writer checked every body before it wrote any: how
    // far a constant's MIR has been taken depends on which bodies have been checked.
    let mut checked = Vec::new();
    for (body, _) in &read {
        checked.push(check(tcx, *body)?);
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
