//! Post-link cross-CGU and cross-crate WASM function inlining and dead-function removal.
//!
//! Within a single codegen unit, `emit.wasm` inlines small Cranelift IR callees before mid-end optimisation. Calls
//! across codegen units (such as `RawVecInner::try_allocate_in` across a 16-CGU crate) and across crates (such as
//! `core::char::methods::encode_utf8_raw_unchecked` or folded empty `drop_in_place` bodies) remain direct WASM
//! `call` instructions that WASM runtimes compile one function at a time without cross-function inlining.
//!
//! Because this pass runs inside `link.wasm` on the complete linked module (after ICF has collapsed duplicate bodies),
//! it sees every defined function across all CGUs and crates:
//! - calls to empty void functions (such as folded no-op `drop_in_place` bodies) are replaced by `drop`s;
//! - tiny functions (`<= 24` code bytes) and single-call non-pinned functions (`<= 480` code bytes) inline at any
//!   reachable call site;
//! - medium functions (`<= 320` code bytes) inline only at call sites inside a WASM `loop`;
//! - non-pinned functions made unreachable by inlining are removed, and the resulting module is checked with
//!   `wasmparser::Validator`.
//!
//! A link given a profile (`profile.rs`) decides a call it knows more of otherwise: a hot callee (`<= 480` code
//! bytes) is taken at its hot calls whether or not a loop holds them, and a call in a function that never ran, or
//! to one, takes no copy of a callee that has other calls. The profile reaches nothing but these choices.
//!
//! One run splices each callee as its body was before the run, so the calls inside a spliced body are not looked
//! at; with `inline_rounds` above 1, `lib.rs` runs the step again on its own output to take them.

use crate::Limit;
use crate::Numbering;
use crate::Read;
use crate::Refusal;
use crate::Switches;
use crate::Through;
use crate::body;
use crate::body::Template;
use crate::leb;
use crate::module::Module;
use crate::module::Now;
use crate::profile::Heat;
use wasmparser::BinaryReader;
use wasmparser::Chunk;
use wasmparser::CompositeInnerType;
use wasmparser::FuncValidatorAllocations;
use wasmparser::FunctionBody;
use wasmparser::Operator;
use wasmparser::Parser;
use wasmparser::TypeSectionReader;
use wasmparser::ValType;
use wasmparser::Validator;
use wasmparser::WasmFeatures;

/// The numbers one round of step 11 decides by, read from the link's settings (`switches.rs`, the `inline_` limits).
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    /// A callee of at most this many code bytes is taken at every reachable call.
    tiny_bytes: usize,
    /// The most code bytes of a callee taken at a call inside a WASM `loop`.
    loop_bytes: usize,
    /// A callee of at most this many code bytes is taken inside a loop however many calls it has.
    loop_any_sites_bytes: usize,
    /// The most call sites a callee larger than `loop_any_sites_bytes` may have and still be taken inside a loop.
    loop_few_sites: usize,
    /// The most code bytes of a callee with one call, not pinned, taken at that call anywhere (its body then goes).
    single_call_bytes: usize,
    /// The most code bytes one caller takes in over all its calls in the round.
    caller_added_bytes: usize,
    /// The most locals one caller takes in over all its calls in the round.
    caller_added_locals: usize,
    /// The most code bytes of a callee with one call, not pinned, moved into its caller beyond `single_call_bytes`.
    moved_bytes: usize,
    /// The most code bytes a caller reaches by taking moved callees.
    moved_caller_bytes: usize,
    /// The most code bytes of a hot callee taken at a hot call, however many calls it has.
    hot_bytes: usize,
    /// The most code bytes one caller takes in over all its calls in the round, at a hot call.
    hot_caller_added_bytes: usize,
    /// The most code bytes of a callee with more than one call that is taken at a cold call.
    cold_bytes: usize,
}

impl Limits {
    /// The limits of round `round` of a link with `switches` (0 is the first round). A later round takes a callee
    /// with more than one call only up to `inline_later_round_bytes`, and grows each caller at most
    /// `inline_later_round_caller_added_bytes`.
    pub(crate) fn of_round(switches: Switches, round: usize) -> Self {
        let moves = round >= switches.limit(Limit::InlineMovedFromRound);
        let moved_bytes = match moves {
            true => switches.limit(Limit::InlineMovedBytes),
            false => 0,
        };
        let first = Self {
            tiny_bytes: switches.limit(Limit::InlineTinyBytes),
            loop_bytes: switches.limit(Limit::InlineLoopBytes),
            loop_any_sites_bytes: switches.limit(Limit::InlineLoopAnySitesBytes),
            loop_few_sites: switches.limit(Limit::InlineLoopFewSites),
            single_call_bytes: switches.limit(Limit::InlineSingleCallBytes),
            caller_added_bytes: switches.limit(Limit::InlineCallerAddedBytes),
            caller_added_locals: switches.limit(Limit::InlineCallerAddedLocals),
            moved_bytes,
            moved_caller_bytes: switches.limit(Limit::InlineMovedCallerBytes),
            hot_bytes: switches.limit(Limit::InlineHotBytes),
            hot_caller_added_bytes: switches.limit(Limit::InlineHotCallerAddedBytes),
            cold_bytes: switches.limit(Limit::InlineColdBytes),
        };
        if round == 0 {
            return first;
        }
        let later_bytes = switches.limit(Limit::InlineLaterRoundBytes);
        Self {
            tiny_bytes: first.tiny_bytes.min(later_bytes),
            loop_bytes: first.loop_bytes.min(later_bytes),
            loop_any_sites_bytes: first.loop_any_sites_bytes.min(later_bytes),
            caller_added_bytes: switches.limit(Limit::InlineLaterRoundCallerAddedBytes),
            ..first
        }
    }
}

#[derive(Clone)]
struct FuncSig {
    params: Vec<ValType>,
    results: Vec<ValType>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tier {
    EmptyVoid,
    AnySite,
    LoopOnly,
    /// A hot callee past what a loop takes: taken at hot calls alone.
    HotOnly,
    /// One call, not pinned, above the one-call size: moved into its caller, which it does not grow the module by.
    Moved,
}

struct ParsedOp {
    start: usize,
    end: usize,
    kind: OpKind,
}

enum OpKind {
    Block,
    Loop,
    If,
    Else,
    End,
    Unreachable,
    Return,
    Branch,
    I32Const(i32),
    I32ConstOp,
    LocalGet(u32),
    LocalSet(u32),
    LocalTee(u32),
    Call(u32),
    Other,
}

struct Callee {
    sig: FuncSig,
    extra_locals: Vec<ValType>,
    /// Whether each extra local may be read before being unconditionally written at function entry.
    needs_zero_init: Vec<bool>,
    /// Whether each parameter local is ever written inside `inner_ops`.
    param_mutated: Vec<bool>,
    bytes: Vec<u8>,
    /// Instructions strictly before the function's closing `end`.
    inner_ops: Vec<ParsedOp>,
    code_bytes: usize,
    tier: Tier,
    /// One call, not pinned, within `inline_moved_bytes`: when its tier does not take it, it may move into its
    /// caller within the caller's cap.
    moves: bool,
    /// One call, not pinned: taking it removes its body, so the module does not grow by it.
    single_call: bool,
    /// What the link's profile says of it.
    heat: Heat,
}

/// How a round checks the module it leaves.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Validation {
    /// Only the bodies it rewrote: every other body was valid before the round, and the sweep renumbers each call to a
    /// function of the same type. The link checks the module it writes once, after the last round.
    Rewritten,
    /// The whole module, written.
    Every,
}

/// What one round of step 11 did, in the numbering of the module it was given.
pub(crate) struct Round {
    /// Each body it rewrote, by its function's place among the defined functions, in that order.
    pub(crate) rewritten: Vec<(usize, Template)>,
    /// Where its sweep put each function: kept (and renumbered) or removed.
    pub(crate) swept: Vec<Now>,
}

/// Runs post-link WASM inlining and dead-function removal on an already-folded module.
///
/// Returns `Ok(Some(round))` if at least one call was inlined/eliminated and the rewritten module validates as
/// `validation` says, `Ok(None)` if nothing changed, or `Err(refusal)` if the module contains unsupported constructs.
/// The module is not changed: [`Module::take`] takes the round.
pub(crate) fn optimize(module: &Module<'_>, limits: Limits, validation: Validation) -> Result<Option<Round>, Refusal> {
    let read = &module.read;
    let sigs = read_signatures(read)?;

    let defined = read.templates.len();
    let total = read.imported + defined;
    let identity: Vec<u32> = (0..total as u32).collect();
    let heats = module.heats();

    // Reconstruct raw function bodies in the current function index space.
    let mut bodies: Vec<Vec<u8>> = Vec::with_capacity(defined);
    for template in &read.templates {
        let mut raw = Vec::with_capacity(template.bytes.len() + template.cuts.len() * 2);
        template.write(&identity, &mut raw);
        bodies.push(raw);
    }

    // Count direct call sites to each function across the module.
    let mut call_counts = vec![0usize; total];
    for template in &read.templates {
        for cut in &template.cuts {
            if cut.reference == body::Reference::Call {
                call_counts[cut.function as usize] += 1;
            }
        }
    }

    // Analyse eligible callees.
    let mut callees: Vec<Option<Callee>> = Vec::with_capacity(defined);
    for def_index in 0..defined {
        let func_index = (read.imported + def_index) as u32;
        let type_index = read.types[def_index] as usize;
        let Some(Some(sig)) = sigs.get(type_index) else {
            callees.push(None);
            continue;
        };
        let callee = analyse_callee(
            func_index,
            sig,
            &bodies[def_index],
            read.pinned[func_index as usize],
            call_counts[func_index as usize],
            heats[func_index as usize],
            limits,
        )?;
        callees.push(callee);
    }

    // Inline into each caller body. A body that calls no callee this round may take is not read again: reading every
    // body again is most of what a round costs.
    let mut rewritten: Vec<(usize, Template)> = Vec::new();
    for (def_index, template) in read.templates.iter().enumerate() {
        let caller_index = (read.imported + def_index) as u32;
        let type_index = read.types[def_index] as usize;
        let Some(Some(sig)) = sigs.get(type_index) else {
            continue;
        };
        if !calls_a_callee(template, read.imported, &callees) {
            continue;
        }
        let caller = CallerIn {
            index: caller_index,
            params: sig.params.len(),
            bytes: &bodies[def_index],
            heat: heats[caller_index as usize],
        };
        let inlined = inline_into_caller(&caller, read.imported, &callees, limits)?;
        if let Some(rewritten_body) = inlined {
            rewritten.push((def_index, body::function_body(&rewritten_body)?));
        }
    }

    if rewritten.is_empty() {
        return Ok(None);
    }

    // Every body after the round: the rewritten ones in place of their callers'.
    let mut taken = rewritten.iter().peekable();
    let mut templates: Vec<&Template> = Vec::with_capacity(defined);
    for (def_index, template) in read.templates.iter().enumerate() {
        let after = match taken.next_if(|(index, _)| *index == def_index) {
            Some((_, rewritten_template)) => rewritten_template,
            None => template,
        };
        templates.push(after);
    }

    // Sweep defined functions that became unreachable after inlining (only non-pinned ones can be dropped).
    let mut reachable = vec![false; total];
    let mut stack: Vec<usize> = Vec::new();
    for (func_idx, &is_pinned) in read.pinned.iter().enumerate() {
        if is_pinned {
            reachable[func_idx] = true;
            if func_idx >= read.imported {
                stack.push(func_idx - read.imported);
            }
        }
    }
    while let Some(def_index) = stack.pop() {
        for cut in &templates[def_index].cuts {
            let target = cut.function as usize;
            if !reachable[target] {
                reachable[target] = true;
                if target >= read.imported {
                    stack.push(target - read.imported);
                }
            }
        }
    }

    let mut swept: Vec<Now> = (0..read.imported as u32).map(Now::Itself).collect();
    let mut next = read.imported as u32;
    for def_index in 0..defined {
        match reachable[read.imported + def_index] {
            true => {
                swept.push(Now::Itself(next));
                next += 1;
            }
            false => swept.push(Now::Removed),
        }
    }

    let parts = crate::Parts { sections: &read.sections, imported: read.imported, types: &read.types, templates };
    let bodies = Numbering::of(&swept);
    let references = module.references_after(&swept);
    match validation {
        Validation::Rewritten => rewritten_valid(&parts, &bodies, &references, &rewritten)?,
        Validation::Every => {
            let written = crate::emit(&parts, &bodies, &references, Through::Module)?.module;
            Validator::new_with_features(WasmFeatures::default()).validate_all(&written)?;
        }
    }
    Ok(Some(Round { rewritten, swept }))
}

/// Checks each rewritten body that the sweep kept against the module the round leaves: its sections before the code,
/// written, then every kept body's place in the code section, the rewritten ones' bodies read in full.
fn rewritten_valid(
    parts: &crate::Parts<'_, '_>,
    bodies: &Numbering,
    references: &Numbering,
    rewritten: &[(usize, Template)],
) -> Result<(), Refusal> {
    let header = crate::emit(parts, bodies, references, Through::Header)?.module;
    let mut validator = Validator::new_with_features(WasmFeatures::default());
    // Read as a module that goes on: the end of a module checks its code section against its function section, and
    // the code is checked here instead.
    let mut parser = Parser::new(0);
    let mut at = 0;
    while let Chunk::Parsed { consumed, payload } = parser.parse(&header[at..], false)? {
        at += consumed;
        validator.payload(&payload)?;
    }
    validator.code_section_start(&(0..0))?;

    let mut taken = rewritten.iter().map(|(index, _)| *index).peekable();
    let mut allocations = FuncValidatorAllocations::default();
    let mut written = Vec::new();
    for (def_index, template) in parts.templates.iter().enumerate() {
        let is_rewritten = taken.next_if_eq(&def_index).is_some();
        if !bodies.kept[parts.imported + def_index] {
            continue;
        }
        written.clear();
        if is_rewritten {
            template.write(&bodies.renumbered, &mut written);
        }
        let body = FunctionBody::new(BinaryReader::new(&written, 0));
        let function = validator.code_section_entry(&body)?;
        if is_rewritten {
            let mut checker = function.into_validator(allocations);
            checker.validate(&body)?;
            allocations = checker.into_allocations();
        }
    }
    Ok(())
}

/// Whether `template` has a direct call to a callee this round may take.
fn calls_a_callee(template: &Template, imported: usize, callees: &[Option<Callee>]) -> bool {
    let takeable = |function: u32| {
        let defined = (function as usize).checked_sub(imported);
        defined.and_then(|index| callees.get(index)).is_some_and(Option::is_some)
    };
    template.cuts.iter().any(|cut| cut.reference == body::Reference::Call && takeable(cut.function))
}

fn read_signatures(read: &Read<'_>) -> Result<Vec<Option<FuncSig>>, Refusal> {
    let mut sigs = Vec::new();
    for section in &read.sections {
        if section.id != 1 {
            continue;
        }
        let reader = TypeSectionReader::new(BinaryReader::new(section.payload, section.offset as u64))?;
        for rec_group in reader {
            for sub_ty in rec_group?.into_types() {
                let sig = match &sub_ty.composite_type.inner {
                    CompositeInnerType::Func(func_ty) if sub_ty.is_final && sub_ty.supertype_idxs.is_empty() => {
                        Some(FuncSig { params: func_ty.params().to_vec(), results: func_ty.results().to_vec() })
                    }
                    _ => None,
                };
                sigs.push(sig);
            }
        }
    }
    Ok(sigs)
}

fn supported_val_type(ty: ValType) -> Option<u8> {
    match ty {
        ValType::I32 => Some(0x7f),
        ValType::I64 => Some(0x7e),
        ValType::F32 => Some(0x7d),
        ValType::F64 => Some(0x7c),
        ValType::V128 => Some(0x7b),
        _ => None,
    }
}

fn read_locals(bytes: &[u8]) -> Result<Option<(Vec<ValType>, usize)>, Refusal> {
    let mut at = 0usize;
    let groups = leb::read_index(bytes, &mut at)?;
    let mut locals = Vec::new();
    for _ in 0..groups {
        let count = leb::read_index(bytes, &mut at)? as usize;
        let Some(&ty_byte) = bytes.get(at) else {
            return Err(Refusal::unsupported("truncated local type"));
        };
        at += 1;
        let ty = match ty_byte {
            0x7f => ValType::I32,
            0x7e => ValType::I64,
            0x7d => ValType::F32,
            0x7c => ValType::F64,
            0x7b => ValType::V128,
            _ => return Ok(None),
        };
        if locals.len().saturating_add(count) > 4096 {
            return Ok(None);
        }
        locals.resize(locals.len() + count, ty);
    }
    Ok(Some((locals, at)))
}

fn parse_ops(bytes: &[u8], code_start: usize) -> Result<Option<Vec<ParsedOp>>, Refusal> {
    let mut reader = FunctionBody::new(BinaryReader::new(bytes, 0)).get_operators_reader()?;
    if reader.original_position() as usize != code_start {
        return Err(Refusal::unsupported("locals end disagrees with operators reader"));
    }
    let mut ops = Vec::new();
    while !reader.eof() {
        let (op, start_u64) = reader.read_with_offset()?;
        let start = start_u64 as usize;
        let end = reader.original_position() as usize;
        let kind = match op {
            Operator::Block { .. } => OpKind::Block,
            Operator::Loop { .. } => OpKind::Loop,
            Operator::If { .. } => OpKind::If,
            Operator::Else => OpKind::Else,
            Operator::End => OpKind::End,
            Operator::Unreachable => OpKind::Unreachable,
            Operator::Return => OpKind::Return,
            Operator::Br { .. } | Operator::BrIf { .. } | Operator::BrTable { .. } => OpKind::Branch,
            Operator::I32Const { value } => OpKind::I32Const(value),
            Operator::I32Eqz
            | Operator::I32Eq
            | Operator::I32Ne
            | Operator::I32LtS
            | Operator::I32LtU
            | Operator::I32GtS
            | Operator::I32GtU
            | Operator::I32LeS
            | Operator::I32LeU
            | Operator::I32GeS
            | Operator::I32GeU
            | Operator::I32And
            | Operator::I32Or
            | Operator::I32Xor => OpKind::I32ConstOp,
            Operator::LocalGet { local_index } => OpKind::LocalGet(local_index),
            Operator::LocalSet { local_index } => OpKind::LocalSet(local_index),
            Operator::LocalTee { local_index } => OpKind::LocalTee(local_index),
            Operator::Call { function_index } => OpKind::Call(function_index),
            Operator::ReturnCall { .. }
            | Operator::ReturnCallIndirect { .. }
            | Operator::Try { .. }
            | Operator::TryTable { .. }
            | Operator::Delegate { .. }
            | Operator::Throw { .. }
            | Operator::Rethrow { .. }
            | Operator::ThrowRef => return Ok(None),
            _ => OpKind::Other,
        };
        ops.push(ParsedOp { start, end, kind });
    }
    reader.finish()?;
    Ok(Some(ops))
}

fn analyse_callee(
    func_index: u32,
    sig: &FuncSig,
    bytes: &[u8],
    pinned: bool,
    call_count: usize,
    heat: Heat,
    limits: Limits,
) -> Result<Option<Callee>, Refusal> {
    if sig.results.len() > 1 {
        return Ok(None);
    }
    if !sig.params.iter().chain(&sig.results).all(|&t| supported_val_type(t).is_some()) {
        return Ok(None);
    }
    let Some((extra_locals, code_start)) = read_locals(bytes)? else {
        return Ok(None);
    };
    let code_bytes = bytes.len().saturating_sub(code_start);
    let single_call = !pinned && call_count == 1;
    let hot_bytes = match heat {
        Heat::Hot => limits.hot_bytes,
        Heat::Unlisted | Heat::Cold | Heat::Ran => 0,
    };
    let multiple_calls_limit = limits.loop_bytes.max(limits.tiny_bytes).max(hot_bytes);
    let max_limit = match single_call {
        true => limits.single_call_bytes.max(limits.moved_bytes).max(multiple_calls_limit),
        false => multiple_calls_limit,
    };
    if code_bytes > max_limit {
        return Ok(None);
    }
    let Some(mut ops) = parse_ops(bytes, code_start)? else {
        return Ok(None);
    };
    let Some(last) = ops.pop() else {
        return Ok(None);
    };
    if !matches!(last.kind, OpKind::End) {
        return Ok(None);
    }
    // Skip direct self-recursive callees and noreturn/panic callees ending in `unreachable`.
    if ops.iter().any(|op| matches!(op.kind, OpKind::Call(target) if target == func_index)) {
        return Ok(None);
    }
    let ends_in_trap = ops.last().is_some_and(|op| matches!(op.kind, OpKind::Unreachable));
    let has_return = ops.iter().any(|op| matches!(op.kind, OpKind::Return));
    if ends_in_trap && !has_return {
        return Ok(None);
    }

    let empty_void = sig.results.is_empty() && ops.iter().all(|op| op.end == op.start + 1 && bytes[op.start] == 0x01);

    let tiny = code_bytes <= limits.tiny_bytes;
    let single_call_fits = single_call && code_bytes <= limits.single_call_bytes;
    let fits_loop = code_bytes <= limits.loop_bytes;
    let few_sites_or_small = code_bytes <= limits.loop_any_sites_bytes || call_count <= limits.loop_few_sites;
    let loop_fits = fits_loop && few_sites_or_small;
    let moves = single_call && code_bytes <= limits.moved_bytes;
    let tier = if empty_void {
        Tier::EmptyVoid
    } else if tiny || single_call_fits {
        Tier::AnySite
    } else if moves {
        Tier::Moved
    } else if loop_fits {
        Tier::LoopOnly
    } else if code_bytes <= hot_bytes {
        Tier::HotOnly
    } else {
        return Ok(None);
    };

    let params_len = sig.params.len();
    let mut param_mutated = vec![false; params_len];
    for op in &ops {
        if let OpKind::LocalSet(idx) | OpKind::LocalTee(idx) = op.kind
            && (idx as usize) < params_len
        {
            param_mutated[idx as usize] = true;
        }
    }

    let mut needs_zero_init = vec![true; extra_locals.len()];
    let mut seen_read = vec![false; extra_locals.len()];
    for op in &ops {
        match op.kind {
            OpKind::Block
            | OpKind::Loop
            | OpKind::If
            | OpKind::Else
            | OpKind::End
            | OpKind::Branch
            | OpKind::Return
            | OpKind::Unreachable => {
                break;
            }
            OpKind::LocalGet(idx) => {
                if let Some(j) = (idx as usize).checked_sub(params_len)
                    && j < seen_read.len()
                {
                    seen_read[j] = true;
                }
            }
            OpKind::LocalSet(idx) | OpKind::LocalTee(idx) => {
                if let Some(j) = (idx as usize).checked_sub(params_len)
                    && j < needs_zero_init.len()
                    && !seen_read[j]
                {
                    needs_zero_init[j] = false;
                }
            }
            _ => {}
        }
    }

    Ok(Some(Callee {
        sig: sig.clone(),
        extra_locals,
        needs_zero_init,
        param_mutated,
        bytes: bytes.to_vec(),
        inner_ops: ops,
        code_bytes,
        tier,
        moves,
        single_call,
        heat,
    }))
}

/// A caller a round reads for calls to take.
struct CallerIn<'a> {
    /// Its index among all functions, imports first.
    index: u32,
    params: usize,
    /// Its body.
    bytes: &'a [u8],
    /// What the link's profile says of it.
    heat: Heat,
}

/// What a caller took so far in a round, and what it was before.
struct Taken {
    /// The caller's code bytes before the round.
    caller_bytes: usize,
    caller_heat: Heat,
    added_bytes: usize,
    moved_bytes: usize,
    added_locals: usize,
}

fn inline_into_caller(
    caller: &CallerIn<'_>,
    imported: usize,
    callees: &[Option<Callee>],
    limits: Limits,
) -> Result<Option<Vec<u8>>, Refusal> {
    let CallerIn { index: caller_index, params: caller_params, bytes, .. } = *caller;
    let Some((mut caller_locals, code_start)) = read_locals(bytes)? else {
        return Ok(None);
    };
    let Some(ops) = parse_ops(bytes, code_start)? else {
        return Ok(None);
    };

    let mut out_code = Vec::with_capacity(bytes.len() - code_start);
    let mut trailing_i32_consts: Vec<(usize, i32)> = Vec::new();
    let mut block_is_loop: Vec<bool> = Vec::new();
    let mut loop_depth: u32 = 0;
    let mut dead_at_depth: Option<usize> = None;
    let mut taken = Taken {
        caller_bytes: bytes.len() - code_start,
        caller_heat: caller.heat,
        added_bytes: 0,
        moved_bytes: 0,
        added_locals: 0,
    };
    let mut changed = false;
    let mut may_fold_consts = false;

    for (op_index, op) in ops.iter().enumerate() {
        if !matches!(op.kind, OpKind::I32Const(_) | OpKind::Call(_)) {
            trailing_i32_consts.clear();
        }
        match op.kind {
            OpKind::I32Const(val) => {
                let start_pos = out_code.len();
                out_code.extend_from_slice(&bytes[op.start..op.end]);
                trailing_i32_consts.push((start_pos, val));
            }
            OpKind::Block | OpKind::If => {
                block_is_loop.push(false);
                out_code.extend_from_slice(&bytes[op.start..op.end]);
            }
            OpKind::Loop => {
                block_is_loop.push(true);
                loop_depth += 1;
                out_code.extend_from_slice(&bytes[op.start..op.end]);
            }
            OpKind::Else => {
                if dead_at_depth == Some(block_is_loop.len()) {
                    dead_at_depth = None;
                }
                out_code.extend_from_slice(&bytes[op.start..op.end]);
            }
            OpKind::End => {
                if let Some(was_loop) = block_is_loop.pop() {
                    if was_loop {
                        loop_depth -= 1;
                    }
                    if dead_at_depth.is_some_and(|d| block_is_loop.len() < d) {
                        dead_at_depth = None;
                    }
                }
                out_code.extend_from_slice(&bytes[op.start..op.end]);
            }
            OpKind::Unreachable => {
                if dead_at_depth.is_none() {
                    dead_at_depth = Some(block_is_loop.len());
                }
                out_code.extend_from_slice(&bytes[op.start..op.end]);
            }
            OpKind::Call(target)
                if dead_at_depth.is_none()
                    && target != caller_index
                    && !ops.get(op_index + 1).is_some_and(|next| matches!(next.kind, OpKind::Unreachable)) =>
            {
                let callee = (target as usize)
                    .checked_sub(imported)
                    .and_then(|def_idx| callees.get(def_idx))
                    .and_then(Option::as_ref);
                let take = match callee {
                    Some(callee) => taken_as(callee, loop_depth, &taken, limits),
                    None => Take::Left,
                };
                if let (Take::Spliced | Take::Moved | Take::Dropped, Some(callee)) = (take, callee) {
                    if emit_inlined_call(
                        callee,
                        loop_depth,
                        caller_params,
                        &mut caller_locals,
                        &mut trailing_i32_consts,
                        &mut out_code,
                    ) {
                        may_fold_consts = true;
                    }
                    trailing_i32_consts.clear();
                    match take {
                        Take::Moved => taken.moved_bytes += callee.code_bytes,
                        Take::Spliced => taken.added_bytes += callee.code_bytes,
                        Take::Dropped | Take::Left => {}
                    }
                    if callee.tier != Tier::EmptyVoid {
                        taken.added_locals += callee.sig.params.len() + callee.extra_locals.len();
                    }
                    changed = true;
                } else {
                    trailing_i32_consts.clear();
                    out_code.extend_from_slice(&bytes[op.start..op.end]);
                }
            }
            // A call to the caller itself, or one in dead code, stays as it is: it takes the constants before it, so
            // none of them is an argument of the next call.
            OpKind::Call(_) => {
                trailing_i32_consts.clear();
                out_code.extend_from_slice(&bytes[op.start..op.end]);
            }
            _ => {
                out_code.extend_from_slice(&bytes[op.start..op.end]);
            }
        }
    }

    if !changed {
        return Ok(None);
    }

    let mut body = encode_locals(&caller_locals);
    body.extend_from_slice(&out_code);
    if may_fold_consts && let (Some(folded), _) = crate::blocks::fold_const_ifs(&body)? {
        body = folded;
    }
    Ok(Some(body))
}

/// What a caller does with one call to a callee step 11 may take.
#[derive(Clone, Copy)]
enum Take {
    /// An empty void callee: the call becomes `drop`s.
    Dropped,
    /// Spliced within the caller's budget.
    Spliced,
    /// A one-call callee moved in within the caller's cap: it adds no code.
    Moved,
    Left,
}

/// How the caller takes a call to `callee`, given what it took so far: within its budget if the callee's tier allows
/// it there, else moved within its cap if the callee has one call and is within `inline_moved_bytes`.
///
/// A link with a profile knows more of the call. At a hot call (a hot callee, in a loop of a caller that ran or
/// anywhere in a hot caller) a loop's callee is taken outside a loop too, a hot callee past a loop's size is taken,
/// and the caller's budget is `inline_hot_caller_added_bytes`. At a cold call (the caller or the callee never ran) a
/// callee is taken only where that adds no code: its one call, or within `inline_cold_bytes`.
fn taken_as(callee: &Callee, loop_depth: u32, taken: &Taken, limits: Limits) -> Take {
    let in_loop = loop_depth > 0;
    let cold_call = taken.caller_heat == Heat::Cold || callee.heat == Heat::Cold;
    let caller_runs_it_often = match taken.caller_heat {
        Heat::Hot => true,
        Heat::Ran => in_loop,
        Heat::Unlisted | Heat::Cold => false,
    };
    let hot_call = callee.heat == Heat::Hot && caller_runs_it_often;
    let caller_added_bytes = match hot_call {
        true => limits.hot_caller_added_bytes.max(limits.caller_added_bytes),
        false => limits.caller_added_bytes,
    };

    let extra = callee.sig.params.len() + callee.extra_locals.len();
    let locals_fit = taken.added_locals + extra <= limits.caller_added_locals;
    let budget_fits = taken.added_bytes + callee.code_bytes <= caller_added_bytes && locals_fit;
    let grown = taken.caller_bytes + taken.added_bytes + taken.moved_bytes + callee.code_bytes;
    let moves = callee.moves && grown <= limits.moved_caller_bytes && locals_fit;
    let adds_no_code = callee.single_call || callee.code_bytes <= limits.cold_bytes;
    let spliced = match callee.tier {
        Tier::EmptyVoid => return Take::Dropped,
        Tier::AnySite => !cold_call || adds_no_code,
        Tier::LoopOnly => hot_call || (in_loop && (!cold_call || adds_no_code)),
        Tier::HotOnly => hot_call,
        Tier::Moved => false,
    };
    match (spliced && budget_fits, moves) {
        (true, _) => Take::Spliced,
        (false, true) => Take::Moved,
        (false, false) => Take::Left,
    }
}

fn emit_inlined_call(
    callee: &Callee,
    loop_depth: u32,
    caller_params: usize,
    caller_locals: &mut Vec<ValType>,
    trailing_i32_consts: &mut Vec<(usize, i32)>,
    out: &mut Vec<u8>,
) -> bool {
    if callee.tier == Tier::EmptyVoid {
        for _ in 0..callee.sig.params.len() {
            if let Some((start_pos, _)) = trailing_i32_consts.pop() {
                out.truncate(start_pos);
            } else {
                out.push(0x1a); // drop
            }
        }
        return false;
    }

    let params_len = callee.sig.params.len();
    let mut const_params: Vec<Option<i32>> = vec![None; params_len];
    for i in (0..params_len).rev() {
        if callee.sig.params[i] == ValType::I32
            && !callee.param_mutated[i]
            && let Some((start_pos, val)) = trailing_i32_consts.pop()
        {
            out.truncate(start_pos);
            const_params[i] = Some(val);
        } else {
            break;
        }
    }

    let base = (caller_params + caller_locals.len()) as u32;
    let params_len_u32 = params_len as u32;
    caller_locals.extend_from_slice(&callee.sig.params);
    caller_locals.extend_from_slice(&callee.extra_locals);

    // Pop remaining (non-constant) call arguments into the callee's parameter locals in reverse stack order.
    for i in (0..params_len).rev() {
        if const_params[i].is_some() {
            continue;
        }
        out.push(0x21); // local.set
        leb::write_unsigned(out, u64::from(base + i as u32));
    }

    // Zero-initialise only extra locals that can be observed across loop iterations before being overwritten.
    if loop_depth > 0 {
        for (j, &ty) in callee.extra_locals.iter().enumerate() {
            if !callee.needs_zero_init[j] {
                continue;
            }
            emit_zero_const(ty, out);
            out.push(0x21); // local.set
            leb::write_unsigned(out, u64::from(base + params_len_u32 + j as u32));
        }
    }

    // Wrap the callee body in `block <result> ... end` so `return` and outer `br` land cleanly after the call.
    out.push(0x02); // block
    let block_type = match callee.sig.results.as_slice() {
        [] => 0x40,
        [ty] => supported_val_type(*ty).expect("checked supported result type"),
        _ => unreachable!("checked results.len() <= 1"),
    };
    out.push(block_type);

    let mut rel_depth: u32 = 0;
    let mut const_run: u8 = 0;
    let mut emitted_fold_site = false;
    for op in &callee.inner_ops {
        match op.kind {
            OpKind::Block | OpKind::Loop => {
                const_run = 0;
                rel_depth += 1;
                out.extend_from_slice(&callee.bytes[op.start..op.end]);
            }
            OpKind::If => {
                if const_run >= 1 {
                    emitted_fold_site = true;
                }
                const_run = 0;
                rel_depth += 1;
                out.extend_from_slice(&callee.bytes[op.start..op.end]);
            }
            OpKind::I32Const(_) => {
                const_run = const_run.saturating_add(1);
                out.extend_from_slice(&callee.bytes[op.start..op.end]);
            }
            OpKind::I32ConstOp => {
                if const_run >= 1 {
                    emitted_fold_site = true;
                }
                const_run = 0;
                out.extend_from_slice(&callee.bytes[op.start..op.end]);
            }
            OpKind::End => {
                const_run = 0;
                rel_depth -= 1;
                out.extend_from_slice(&callee.bytes[op.start..op.end]);
            }
            OpKind::LocalGet(idx) => {
                if let Some(&Some(val)) = const_params.get(idx as usize) {
                    const_run = const_run.saturating_add(1);
                    out.push(0x41);
                    leb::write_signed(out, i64::from(val));
                } else {
                    const_run = 0;
                    out.push(0x20);
                    leb::write_unsigned(out, u64::from(base + idx));
                }
            }
            OpKind::LocalSet(idx) => {
                const_run = 0;
                out.push(0x21);
                leb::write_unsigned(out, u64::from(base + idx));
            }
            OpKind::LocalTee(idx) => {
                const_run = 0;
                out.push(0x22);
                leb::write_unsigned(out, u64::from(base + idx));
            }
            OpKind::Return => {
                const_run = 0;
                out.push(0x0c); // br
                leb::write_unsigned(out, u64::from(rel_depth));
            }
            _ => {
                const_run = 0;
                out.extend_from_slice(&callee.bytes[op.start..op.end]);
            }
        }
    }

    out.push(0x0b); // end
    emitted_fold_site
}

fn emit_zero_const(ty: ValType, out: &mut Vec<u8>) {
    match ty {
        ValType::I32 => out.extend_from_slice(&[0x41, 0x00]),
        ValType::I64 => out.extend_from_slice(&[0x42, 0x00]),
        ValType::F32 => out.extend_from_slice(&[0x43, 0, 0, 0, 0]),
        ValType::F64 => out.extend_from_slice(&[0x44, 0, 0, 0, 0, 0, 0, 0, 0]),
        ValType::V128 => {
            out.extend_from_slice(&[0xfd, 0x0c]);
            out.extend_from_slice(&[0u8; 16]);
        }
        _ => unreachable!("checked supported local type"),
    }
}

fn encode_locals(locals: &[ValType]) -> Vec<u8> {
    let mut groups: Vec<(u32, u8)> = Vec::new();
    for &ty in locals {
        let byte = supported_val_type(ty).expect("checked supported local type");
        if let Some(last) = groups.last_mut()
            && last.1 == byte
        {
            last.0 += 1;
        } else {
            groups.push((1, byte));
        }
    }
    let mut out = Vec::new();
    leb::write_unsigned(&mut out, groups.len() as u64);
    for (count, byte) in groups {
        leb::write_unsigned(&mut out, u64::from(count));
        out.push(byte);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sections;

    fn sized(content: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        leb::write_sized(&mut out, content);
        out
    }

    fn counted(items: &[Vec<u8>]) -> Vec<u8> {
        let mut out = vec![items.len() as u8];
        out.extend(items.concat());
        out
    }

    fn export(name: &str, function: u8) -> Vec<u8> {
        [sized(name.as_bytes()), vec![0x00, function]].concat()
    }

    /// The module after one first round, written, or `None` when the round takes nothing.
    fn optimized(module: &[u8]) -> Result<Option<Vec<u8>>, Refusal> {
        let mut carried = Module::read(module)?;
        let Some(round) = optimize(&carried, Limits::of_round(Switches::default(), 0), Validation::Every)? else {
            return Ok(None);
        };
        carried.take(round);
        carried.emitted_through(Through::Module).map(|written| Some(written.module))
    }

    #[test]
    fn empty_void_callee_becomes_drop_and_is_removed() {
        // Type 0: (i32) -> (), Type 1: () -> ()
        let types = vec![0x02, 0x60, 0x01, 0x7f, 0x00, 0x60, 0x00, 0x00];
        // func 0 (exported main, type 1): i32.const 7; call 1; end
        let main_body = sized(&[0x00, 0x41, 0x07, 0x10, 0x01, 0x0b]);
        // func 1 (empty void, type 0): end
        let empty_body = sized(&[0x00, 0x0b]);
        let module = sections::write_module(&[
            (1, types),
            (3, vec![0x02, 0x01, 0x00]),
            (7, counted(&[export("main", 0)])),
            (10, counted(&[main_body, empty_body])),
        ]);
        assert!(Validator::new().validate_all(&module).is_ok());

        let rewritten = optimized(&module).unwrap().expect("expected empty call to be eliminated");
        assert!(Validator::new().validate_all(&rewritten).is_ok());
        // Only func 0 remains after GC drops func 1.
        let read = crate::read(&rewritten).unwrap();
        assert_eq!(read.types.len(), 1);
    }

    #[test]
    fn tiny_callee_with_local_and_return_inlines_cleanly() {
        // Type 0: (i32) -> i32
        let types = vec![0x01, 0x60, 0x01, 0x7f, 0x01, 0x7f];
        // func 0 (exported): local.get 0; call 1; end
        let caller = sized(&[0x00, 0x20, 0x00, 0x10, 0x01, 0x0b]);
        // func 1 (1 extra i32 local): local.get 0; local.get 1; i32.add; i32.const 1; i32.add; return; end
        let callee = sized(&[0x01, 0x01, 0x7f, 0x20, 0x00, 0x20, 0x01, 0x6a, 0x41, 0x01, 0x6a, 0x0f, 0x0b]);
        let module = sections::write_module(&[
            (1, types),
            (3, vec![0x02, 0x00, 0x00]),
            (7, counted(&[export("f", 0)])),
            (10, counted(&[caller, callee])),
        ]);
        assert!(Validator::new().validate_all(&module).is_ok());

        let rewritten = optimized(&module).unwrap().expect("expected tiny callee to be inlined");
        assert!(Validator::new().validate_all(&rewritten).is_ok());
        let read = crate::read(&rewritten).unwrap();
        assert_eq!(read.types.len(), 1);
    }

    /// `local.get 0; call <callee>; end`.
    const fn calling(callee: u8) -> [u8; 6] {
        [0x00, 0x20, 0x00, 0x10, callee, 0x0b]
    }

    /// Function 0, exported as `f`, calls 1; functions 1 and 2 have the bodies given; all three are `(i32) -> i32`.
    fn chain(one: &[u8], two: &[u8]) -> Vec<u8> {
        let types = vec![0x01, 0x60, 0x01, 0x7f, 0x01, 0x7f];
        let module = sections::write_module(&[
            (1, types),
            (3, vec![0x03, 0x00, 0x00, 0x00]),
            (7, counted(&[export("f", 0)])),
            (10, counted(&[sized(&calling(1)), sized(one), sized(two)])),
        ]);
        assert!(Validator::new().validate_all(&module).is_ok());
        module
    }

    /// The defined functions and the direct calls left once the link's passes ran with `settings`.
    fn after(module: &[u8], settings: &[(&str, &str)]) -> (usize, usize) {
        let folded = crate::folded(module.to_vec(), crate::Switches::read(settings.iter().copied()).unwrap());
        assert!(Validator::new().validate_all(&folded).is_ok());
        let read = crate::read(&folded).unwrap();
        let cuts = read.templates.iter().flat_map(|template| &template.cuts);
        let calls = cuts.filter(|cut| cut.reference == body::Reference::Call).count();
        (read.types.len(), calls)
    }

    // Catches a second round that does not run, or that runs when `inline_rounds` is 1: one round splices 1 into 0 as 1 was
    // before the round, so 0 still calls 2; the second round takes that call and 2 goes.
    #[test]
    fn a_call_a_splice_brought_in_is_taken_by_the_next_round() {
        let module = chain(&calling(2), &[0x00, 0x20, 0x00, 0x41, 0x01, 0x6a, 0x0b]);

        assert_eq!(after(&module, &[("inline_rounds", "1")]), (2, 1));
        assert_eq!(after(&module, &[("inline_rounds", "2")]), (1, 0));
    }

    // Catches a limit a link sets that step 11 does not read, or reads off by one: 1 has 5 code bytes and 2 has 6,
    // each one call. With the one-call and tiny sizes at 4 and nothing moved, both calls stay; at 5, 1 is taken (its
    // call to 2 comes along) and 2 stays in every round.
    #[test]
    fn a_limit_set_below_a_callee_keeps_its_call() {
        let module = chain(&calling(2), &[0x00, 0x20, 0x00, 0x41, 0x01, 0x6a, 0x0b]);
        let at = |bytes: &'static str| {
            [("inline_single_call_bytes", bytes), ("inline_tiny_bytes", bytes), ("inline_moved_bytes", "0")]
        };

        assert_eq!(after(&module, &at("4")), (3, 2));
        assert_eq!(after(&module, &at("5")), (2, 1));
    }

    // Catches a moved tier that does not reach one-call callees above the one-call size, or does not hold a caller to
    // its cap: with the one-call and tiny sizes at 4, 1 (5 code bytes) and 2 (6) each have one call. Moving up to 6
    // bytes, two rounds take both; a cap of 10 code bytes lets 0 (5) take 1 but keeps 2 out of every caller; at 9
    // nothing moves.
    #[test]
    fn a_moved_callee_goes_into_its_one_caller_within_the_callers_cap() {
        let module = chain(&calling(2), &[0x00, 0x20, 0x00, 0x41, 0x01, 0x6a, 0x0b]);
        let moved = |cap: &'static str| {
            [
                ("inline_rounds", "2"),
                ("inline_single_call_bytes", "4"),
                ("inline_tiny_bytes", "4"),
                ("inline_moved_bytes", "6"),
                ("inline_moved_caller_bytes", cap),
            ]
        };

        assert_eq!(after(&module, &moved("8192")), (1, 0));
        assert_eq!(after(&module, &moved("10")), (2, 1));
        assert_eq!(after(&module, &moved("9")), (3, 2));
    }

    // Catches `inline_later_round_bytes` not reaching the later rounds: 0 calls 1 twice, so the first round splices
    // 1 (tiny) twice and brings two calls of 2 (6 code bytes, two calls) along; the second round takes them only if
    // 6 bytes is within the later rounds' size.
    #[test]
    fn a_later_round_takes_only_callees_within_its_size() {
        let types = vec![0x01, 0x60, 0x01, 0x7f, 0x01, 0x7f];
        let twice = [0x00, 0x20, 0x00, 0x10, 0x01, 0x10, 0x01, 0x0b];
        let module = sections::write_module(&[
            (1, types),
            (3, vec![0x03, 0x00, 0x00, 0x00]),
            (7, counted(&[export("f", 0)])),
            (10, counted(&[sized(&twice), sized(&calling(2)), sized(&[0x00, 0x20, 0x00, 0x41, 0x01, 0x6a, 0x0b])])),
        ]);
        assert!(Validator::new().validate_all(&module).is_ok());

        assert_eq!(after(&module, &[("inline_rounds", "2")]), (1, 0));
        assert_eq!(after(&module, &[("inline_rounds", "2"), ("inline_later_round_bytes", "5")]), (2, 2));
        assert_eq!(after(&module, &[("inline_rounds", "2"), ("inline_later_round_bytes", "6")]), (1, 0));
    }

    // The neighbour: 1 and 2 call each other. The first round leaves a function calling itself (the fold then finds 0
    // equal to it), which no round splices, so the rounds stop with that call standing and the module valid.
    #[test]
    fn mutually_recursive_callees_keep_a_call_through_every_round() {
        let module = chain(&calling(2), &calling(1));

        assert_eq!(after(&module, &[("inline_rounds", "2")]), (1, 1));
    }

    // Catches a carried module that renumbers otherwise than writing it and reading it again would: 1 and 2 call each
    // other, so the round leaves 1 calling itself, its sweep removes 2 and the fold then folds 0 into 1. Carried through
    // the round and the fold, the module writes the bytes the fold gives on the round's module written.
    #[test]
    fn a_carried_round_and_fold_write_what_writing_and_reading_again_gives() {
        let module = chain(&calling(2), &calling(1));
        let switches = Switches::default();
        let mut carried = Module::read(&module).unwrap();
        let round = optimize(&carried, Limits::of_round(switches, 0), Validation::Rewritten).unwrap().unwrap();
        carried.take(round);
        let written = carried.emitted_through(Through::Module).unwrap().module;

        carried.fold(switches);
        let crate::Folded::Rewritten { module: refolded, report } = crate::fold_with(&written, switches) else {
            panic!("the fold refused the round's module");
        };
        assert_eq!(report.functions_removed, 1);
        assert_eq!(carried.emitted_through(Through::Module).unwrap().module, refolded);
    }

    #[test]
    fn trapping_callee_and_call_before_unreachable_are_not_inlined() {
        let types = vec![0x01, 0x60, 0x00, 0x00];
        // func 0 (exported): call 1; unreachable; end
        let caller = sized(&[0x00, 0x10, 0x01, 0x00, 0x0b]);
        // func 1: unreachable; end
        let trapper = sized(&[0x00, 0x00, 0x0b]);
        let module = sections::write_module(&[
            (1, types),
            (3, vec![0x02, 0x00, 0x00]),
            (7, counted(&[export("f", 0)])),
            (10, counted(&[caller, trapper])),
        ]);
        assert!(Validator::new().validate_all(&module).is_ok());
        assert!(optimized(&module).unwrap().is_none());
    }

    #[test]
    fn constant_arg_substitution_folds_branch_and_skips_non_loop_zero_init() {
        // Callee (func 0): (i32) -> i32, 1 extra i32 local; if param0 { 42 } else { 99 }
        // Caller (func 1, exported): () -> i32; i32.const 1; call 0
        let callee_body = [
            0x01, 0x01, 0x7f, // 1 local i32
            0x20, 0x00, // local.get 0
            0x04, 0x7f, // if (result i32)
            0x41, 0x2a, // i32.const 42
            0x05, // else
            0x41, 0xe3, 0x00, // i32.const 99
            0x0b, // end if
            0x21, 0x01, // local.set 1
            0x20, 0x01, // local.get 1
            0x0b, // end func
        ];
        let caller_body = [
            0x00, // 0 locals
            0x41, 0x01, // i32.const 1
            0x10, 0x00, // call 0
            0x0b, // end func
        ];
        let mut types = vec![0x02];
        types.extend_from_slice(&[0x60, 0x01, 0x7f, 0x01, 0x7f]); // type 0: (i32) -> i32
        types.extend_from_slice(&[0x60, 0x00, 0x01, 0x7f]); // type 1: () -> i32
        let funcs = vec![0x02, 0x00, 0x01];
        let mut exports = vec![0x01];
        exports.extend_from_slice(&[0x04, b'm', b'a', b'i', b'n', 0x00, 0x01]);
        let mut code = vec![0x02];
        leb::write_sized(&mut code, &callee_body);
        leb::write_sized(&mut code, &caller_body);
        let module = crate::sections::write_module(&[
            (1, types),
            (crate::sections::FUNCTION, funcs),
            (crate::sections::EXPORT, exports),
            (crate::sections::CODE, code),
        ]);
        let rewritten = optimized(&module).unwrap().expect("callee inlined");
        // Verify valid WASM and that the dead `99` else branch and non-loop zero-init are gone.
        Validator::new_with_features(WasmFeatures::default()).validate_all(&rewritten).unwrap();
        let code_sec =
            crate::sections::sections(&rewritten).unwrap().into_iter().find(|s| s.id == crate::sections::CODE).unwrap();
        let mut at = 0usize;
        let count = leb::read_index(code_sec.payload, &mut at).unwrap();
        assert_eq!(count, 1, "single-call callee should be removed after inlining");
        let size = leb::read_index(code_sec.payload, &mut at).unwrap() as usize;
        let caller_after = &code_sec.payload[at..at + size];
        let ops: Vec<Operator<'_>> = FunctionBody::new(BinaryReader::new(caller_after, 0))
            .get_operators_reader()
            .unwrap()
            .into_iter()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(!ops.iter().any(|op| matches!(op, Operator::If { .. })), "constant if should have folded: {ops:?}");
        assert!(ops.iter().any(|op| matches!(op, Operator::I32Const { value: 42 })), "then arm kept: {ops:?}");
        assert!(!ops.iter().any(|op| matches!(op, Operator::I32Const { value: 99 })), "dead else dropped: {ops:?}");
        assert!(
            !ops.iter().any(|op| matches!(op, Operator::I32Const { value: 0 })),
            "non-loop zero-init skipped: {ops:?}"
        );
    }

    /// The operators of function 0 after one first round over two functions: 0, exported, is `(i32) -> i32` with the
    /// body `caller`, and 1 is of type `callee_type` with the body `callee`.
    fn caller_after_a_round(caller: &[u8], callee_type: &[u8], callee: &[u8]) -> Vec<String> {
        let types = [&[0x02, 0x60, 0x01, 0x7f, 0x01, 0x7f], callee_type].concat();
        let module = sections::write_module(&[
            (1, types),
            (3, vec![0x02, 0x00, 0x01]),
            (7, counted(&[export("f", 0)])),
            (10, counted(&[sized(caller), sized(callee)])),
        ]);
        Validator::new().validate_all(&module).unwrap();

        let rewritten = optimized(&module).unwrap().expect("the second call is taken");
        Validator::new().validate_all(&rewritten).unwrap();
        let code = sections::sections(&rewritten).unwrap().into_iter().find(|section| section.id == sections::CODE);
        let bodies = wasmparser::CodeSectionReader::new(BinaryReader::new(code.unwrap().payload, 0)).unwrap();
        let body = bodies.into_iter().next().unwrap().unwrap();
        body.get_operators_reader().unwrap().into_iter().map(|operator| format!("{:?}", operator.unwrap())).collect()
    }

    // Catches a constant that a call left standing has consumed being taken for an argument of the next call, which
    // cuts the output back to the constant and so deletes the call that stood: `f(10)` handed to a small function.
    #[test]
    fn a_call_left_standing_keeps_the_constant_before_it() {
        // i32.const 10; call 0; call 1; end
        let caller = [0x00, 0x41, 0x0a, 0x10, 0x00, 0x10, 0x01, 0x0b];
        // local.get 0; i32.const 1; i32.add; end
        let callee = [0x00, 0x20, 0x00, 0x41, 0x01, 0x6a, 0x0b];
        let operators = caller_after_a_round(&caller, &[0x60, 0x01, 0x7f, 0x01, 0x7f], &callee);

        assert_eq!(operators[..2], ["I32Const { value: 10 }", "Call { function_index: 0 }"], "{operators:?}");
    }

    // The same before a callee with an empty body, whose call becomes a `drop` of its argument.
    #[test]
    fn a_call_left_standing_before_an_empty_callee_keeps_its_constant() {
        // i32.const 10; call 0; call 1; local.get 0; end
        let caller = [0x00, 0x41, 0x0a, 0x10, 0x00, 0x10, 0x01, 0x20, 0x00, 0x0b];
        let operators = caller_after_a_round(&caller, &[0x60, 0x01, 0x7f, 0x00], &[0x00, 0x0b]);

        assert_eq!(operators[..3], ["I32Const { value: 10 }", "Call { function_index: 0 }", "Drop"], "{operators:?}");
    }
}
