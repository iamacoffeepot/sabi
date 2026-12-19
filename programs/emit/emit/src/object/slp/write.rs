//! Writes what the pass found: the pieces of each run, and the wide load of each joined pair.

use super::joined::Join;
use super::runs::{Run, Stored};
use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::ir::{Function, Inst, InstBuilder, Value};
use std::collections::BTreeMap;

/// The wide loads written so far, each by the load it stands before, its address and its width in bits: two runs that
/// store the same loads share theirs.
#[derive(Default)]
pub(super) struct WideLoads {
    written: BTreeMap<(Inst, Value, i32, u32), Value>,
}

/// Stores the run's pieces before the last of its stores, loading each piece of a copy before the last of its
/// loads. A constant is written right before its store. The stores and loads the run replaces are added to
/// `replaced` and stay where they are for now: another run may be written before one of them.
pub(super) fn run(func: &mut Function, run: &Run, wide_loads: &mut WideLoads, replaced: &mut Vec<Inst>) {
    let Some(&last_store) = run.stores.last() else {
        return;
    };
    let mut loaded: Vec<Option<Value>> = vec![None; run.pieces.len()];
    if let Some(&last_load) = run.loads.last() {
        let flags = run.load_flags();
        let mut cursor = FuncCursor::new(func).at_inst(last_load);
        cursor.use_srcloc(last_load);
        for (piece, value) in run.pieces.iter().zip(&mut loaded) {
            if let Stored::Loaded(from) = piece.stored {
                let key = (last_load, from.base, from.offset, piece.ty.bits());
                let wide = wide_loads
                    .written
                    .entry(key)
                    .or_insert_with(|| cursor.ins().load(piece.ty, flags, from.base, from.offset));
                *value = Some(*wide);
            }
        }
    }

    let flags = run.store_flags();
    let mut cursor = FuncCursor::new(func).at_inst(last_store);
    cursor.use_srcloc(last_store);
    for (piece, loaded) in run.pieces.iter().zip(loaded) {
        let value = match (piece.stored, loaded) {
            (Stored::Constant(bits), _) => cursor.ins().iconst(piece.ty, bits),
            (Stored::Whole(value), _) | (Stored::Loaded(_), Some(value)) => value,
            (Stored::Loaded(_), None) => continue,
        };
        cursor.ins().store(flags, value, piece.to.base, piece.to.offset);
    }
    replaced.extend(run.stores.iter().chain(&run.loads));
}

/// Loads the joined value before the later of the two loads and makes the `bor`'s result that value, extended by
/// zeros when the `bor` is wider. The `bor`, what it joined and the two loads are added to `replaced`.
pub(super) fn join(func: &mut Function, join: &Join, replaced: &mut Vec<Inst>) {
    let result = func.dfg.first_result(join.bor);
    let joined = func.dfg.value_type(result);
    let mut cursor = FuncCursor::new(func).at_inst(join.before);
    cursor.use_srcloc(join.before);
    let loaded = cursor.ins().load(join.loaded, join.flags(), join.from.base, join.from.offset);
    let value = match joined == join.loaded {
        true => loaded,
        false => cursor.ins().uextend(joined, loaded),
    };
    func.dfg.clear_results(join.bor);
    func.dfg.change_to_alias(result, value);
    replaced.push(join.bor);
    replaced.extend(join.unused);
    replaced.extend(join.loads);
}

/// Removes the instructions the rewrites replaced, each once.
pub(super) fn remove(func: &mut Function, replaced: &[Inst]) {
    for &inst in replaced {
        if func.layout.inst_block(inst).is_some() {
            func.layout.remove_inst(inst);
        }
    }
}
