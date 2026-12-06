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
//! - medium functions (`<= 360` code bytes) inline only at call sites inside a WASM `loop`;
//! - non-pinned functions made unreachable by inlining are removed, and the resulting module is checked with
//!   `wasmparser::Validator`.

use crate::Read;
use crate::Refusal;
use crate::body;
use crate::body::Template;
use crate::leb;
use wasmparser::BinaryReader;
use wasmparser::CompositeInnerType;
use wasmparser::FunctionBody;
use wasmparser::Operator;
use wasmparser::TypeSectionReader;
use wasmparser::ValType;
use wasmparser::Validator;
use wasmparser::WasmFeatures;

/// Maximum code bytes of a tiny callee inlined at any reachable call site.
const TINY_CODE_BYTES: usize = 24;

/// Maximum code bytes of a medium callee inlined inside a WASM `loop`.
const LOOP_CODE_BYTES: usize = 320;

/// Maximum code bytes of a single-call non-pinned callee inlined anywhere (so GC can remove its standalone body).
const SINGLE_CALL_CODE_BYTES: usize = 480;

/// Maximum bytes added to any single caller body.
const MAX_CALLER_ADDED_BYTES: usize = 1_600;

/// Maximum extra locals added to any single caller body.
const MAX_CALLER_ADDED_LOCALS: usize = 256;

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
    LocalGet(u32),
    LocalSet(u32),
    LocalTee(u32),
    Call(u32),
    Other,
}

struct Callee {
    sig: FuncSig,
    extra_locals: Vec<ValType>,
    bytes: Vec<u8>,
    /// Instructions strictly before the function's closing `end`.
    inner_ops: Vec<ParsedOp>,
    code_bytes: usize,
    tier: Tier,
}

/// Runs post-link WASM inlining and dead-function removal on an already-folded module.
///
/// Returns `Ok(Some(rewritten))` if at least one call was inlined/eliminated and the rewritten module validates,
/// `Ok(None)` if nothing changed, or `Err(refusal)` if the module contains unsupported constructs.
pub(crate) fn optimize(module: &[u8]) -> Result<Option<Vec<u8>>, Refusal> {
    let mut read = crate::read(module)?;
    let sigs = read_signatures(&read)?;

    let defined = read.templates.len();
    let total = read.imported + defined;
    let identity: Vec<u32> = (0..total as u32).collect();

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
        )?;
        callees.push(callee);
    }

    // Inline into each caller body.
    let mut any_changed = false;
    let mut new_templates: Vec<Template> = Vec::with_capacity(defined);
    for def_index in 0..defined {
        let caller_index = (read.imported + def_index) as u32;
        let type_index = read.types[def_index] as usize;
        let caller_params = match sigs.get(type_index) {
            Some(Some(sig)) => sig.params.len(),
            _ => {
                new_templates.push(body::function_body(&bodies[def_index])?);
                continue;
            }
        };
        if let Some(rewritten_body) =
            inline_into_caller(caller_index, caller_params, &bodies[def_index], read.imported, &callees)?
        {
            any_changed = true;
            new_templates.push(body::function_body(&rewritten_body)?);
        } else {
            new_templates.push(body::function_body(&bodies[def_index])?);
        }
    }

    if !any_changed {
        return Ok(None);
    }

    read.templates = new_templates;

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
        for cut in &read.templates[def_index].cuts {
            let target = cut.function as usize;
            if !reachable[target] {
                reachable[target] = true;
                if target >= read.imported {
                    stack.push(target - read.imported);
                }
            }
        }
    }

    let mut kept = vec![true; total];
    let mut renumbered: Vec<u32> = (0..total as u32).collect();
    let mut next = read.imported as u32;
    for def_index in 0..defined {
        let func_idx = read.imported + def_index;
        kept[func_idx] = reachable[func_idx];
        if kept[func_idx] {
            renumbered[func_idx] = next;
            next += 1;
        }
    }

    let rewritten = crate::emit_sections(&read, &kept, &renumbered)?;
    Validator::new_with_features(WasmFeatures::default())
        .validate_all(&rewritten)
        .map_err(|error| Refusal::unsupported(format!("inlined module failed validation: {error}")))?;
    Ok(Some(rewritten))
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
    let max_limit = if !pinned && call_count == 1 {
        SINGLE_CALL_CODE_BYTES
    } else {
        LOOP_CODE_BYTES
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

    let tier = if empty_void {
        Tier::EmptyVoid
    } else if code_bytes <= TINY_CODE_BYTES || (!pinned && call_count == 1 && code_bytes <= SINGLE_CALL_CODE_BYTES) {
        Tier::AnySite
    } else if code_bytes <= LOOP_CODE_BYTES && (code_bytes <= 120 || call_count <= 24) {
        Tier::LoopOnly
    } else {
        return Ok(None);
    };

    Ok(Some(Callee { sig: sig.clone(), extra_locals, bytes: bytes.to_vec(), inner_ops: ops, code_bytes, tier }))
}

fn inline_into_caller(
    caller_index: u32,
    caller_params: usize,
    bytes: &[u8],
    imported: usize,
    callees: &[Option<Callee>],
) -> Result<Option<Vec<u8>>, Refusal> {
    let Some((mut caller_locals, code_start)) = read_locals(bytes)? else {
        return Ok(None);
    };
    let Some(ops) = parse_ops(bytes, code_start)? else {
        return Ok(None);
    };

    let mut out_code = Vec::with_capacity(bytes.len() - code_start);
    let mut block_is_loop: Vec<bool> = Vec::new();
    let mut loop_depth: u32 = 0;
    let mut dead_at_depth: Option<usize> = None;
    let mut added_bytes = 0usize;
    let mut added_locals = 0usize;
    let mut changed = false;

    for (op_index, op) in ops.iter().enumerate() {
        match op.kind {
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
                let should_inline = callee.is_some_and(|c| match c.tier {
                    Tier::EmptyVoid => true,
                    Tier::AnySite => {
                        let extra = c.sig.params.len() + c.extra_locals.len();
                        added_bytes + c.code_bytes <= MAX_CALLER_ADDED_BYTES
                            && added_locals + extra <= MAX_CALLER_ADDED_LOCALS
                    }
                    Tier::LoopOnly => {
                        let extra = c.sig.params.len() + c.extra_locals.len();
                        loop_depth > 0
                            && added_bytes + c.code_bytes <= MAX_CALLER_ADDED_BYTES
                            && added_locals + extra <= MAX_CALLER_ADDED_LOCALS
                    }
                });
                if let (true, Some(callee)) = (should_inline, callee) {
                    emit_inlined_call(callee, caller_params, &mut caller_locals, &mut out_code);
                    if callee.tier != Tier::EmptyVoid {
                        added_bytes += callee.code_bytes;
                        added_locals += callee.sig.params.len() + callee.extra_locals.len();
                    }
                    changed = true;
                } else {
                    out_code.extend_from_slice(&bytes[op.start..op.end]);
                }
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
    Ok(Some(body))
}

fn emit_inlined_call(callee: &Callee, caller_params: usize, caller_locals: &mut Vec<ValType>, out: &mut Vec<u8>) {
    if callee.tier == Tier::EmptyVoid {
        for _ in 0..callee.sig.params.len() {
            out.push(0x1a); // drop
        }
        return;
    }

    let base = (caller_params + caller_locals.len()) as u32;
    let params_len = callee.sig.params.len() as u32;
    caller_locals.extend_from_slice(&callee.sig.params);
    caller_locals.extend_from_slice(&callee.extra_locals);

    // Pop call arguments into the callee's parameter locals in reverse stack order.
    for i in (0..params_len).rev() {
        out.push(0x21); // local.set
        leb::write_unsigned(out, u64::from(base + i));
    }

    // Zero-initialise the callee's own locals so repeated loop iterations never observe stale values.
    for (j, &ty) in callee.extra_locals.iter().enumerate() {
        emit_zero_const(ty, out);
        out.push(0x21); // local.set
        leb::write_unsigned(out, u64::from(base + params_len + j as u32));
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
    for op in &callee.inner_ops {
        match op.kind {
            OpKind::Block | OpKind::Loop | OpKind::If => {
                rel_depth += 1;
                out.extend_from_slice(&callee.bytes[op.start..op.end]);
            }
            OpKind::End => {
                rel_depth -= 1;
                out.extend_from_slice(&callee.bytes[op.start..op.end]);
            }
            OpKind::LocalGet(idx) => {
                out.push(0x20);
                leb::write_unsigned(out, u64::from(base + idx));
            }
            OpKind::LocalSet(idx) => {
                out.push(0x21);
                leb::write_unsigned(out, u64::from(base + idx));
            }
            OpKind::LocalTee(idx) => {
                out.push(0x22);
                leb::write_unsigned(out, u64::from(base + idx));
            }
            OpKind::Return => {
                out.push(0x0c); // br
                leb::write_unsigned(out, u64::from(rel_depth));
            }
            _ => {
                out.extend_from_slice(&callee.bytes[op.start..op.end]);
            }
        }
    }

    out.push(0x0b); // end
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

        let rewritten = optimize(&module).unwrap().expect("expected empty call to be eliminated");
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

        let rewritten = optimize(&module).unwrap().expect("expected tiny callee to be inlined");
        assert!(Validator::new().validate_all(&rewritten).is_ok());
        let read = crate::read(&rewritten).unwrap();
        assert_eq!(read.types.len(), 1);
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
        assert!(optimize(&module).unwrap().is_none());
    }
}
