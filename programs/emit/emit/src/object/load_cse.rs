//! Forward redundant load elimination and store-to-load forwarding on Cranelift IR.
//!
//! Cranelift's egraph mid-end does not deduplicate memory loads across blocks (or even within a block when
//! separated by a bounds-check branch), so patterns like `a[i] = f(a[i])` reload the slice's `ptr` and `len`
//! twice with no intervening store. Because the second `len` load produces a fresh SSA value, `bounds_fold`
//! also misses the duplicate bounds check.
//!
//! This pass walks reachable blocks in reverse post-order, tracking available `(location, opcode, type, endianness)`
//! values within each block, across single-predecessor edges, and across non-loop join blocks where every
//! predecessor agrees on the exact same value. Any aliasing store, call, or memory-writing instruction clears
//! affected entries using [`Location::apart_from`].

use super::hoist::Location;
use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::entity::SecondaryMap;
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::{Block, Function, Inst, InstructionData, MemFlagsData, Opcode, Type, Value};

/// Maximum live load/store entries tracked per block so the pass stays strictly linear in function size.
const MAX_TRACKED: usize = 64;

/// What one run of the pass replaced.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Eliminated {
    /// Redundant loads replaced by an earlier dominating load or forwarded store value.
    pub(super) loads: usize,
}

#[derive(Clone)]
struct Available {
    location: Location,
    opcode: Opcode,
    result_type: Type,
    flags: MemFlagsData,
    value: Value,
}

/// Eliminates redundant loads and forwards exact-width stores within blocks, across single-predecessor edges,
/// and across non-loop merges where all predecessors agree on the value.
pub(super) fn eliminate(func: &mut Function, cfg: &ControlFlowGraph, domtree: &DominatorTree) -> Eliminated {
    let mut exit_state: SecondaryMap<Block, Option<Vec<Available>>> = SecondaryMap::new();
    let mut stats = Eliminated::default();

    let blocks: Vec<Block> = domtree.cfg_postorder().iter().rev().copied().collect();
    for block in blocks {
        let mut available = entry_state(block, cfg, &exit_state);
        let mut cursor = func.layout.first_inst(block);
        while let Some(inst) = cursor {
            let next = func.layout.next_inst(inst);
            process_inst(func, inst, &mut available, &mut stats);
            cursor = next;
        }
        exit_state[block] = Some(available);
    }

    stats
}

/// Computes the available-load set at `block` entry: inherited directly from a unique processed predecessor,
/// intersected across predecessors when every predecessor has already been visited (non-loop join), or empty
/// for the entry block and loop headers.
fn entry_state(
    block: Block,
    cfg: &ControlFlowGraph,
    exit_state: &SecondaryMap<Block, Option<Vec<Available>>>,
) -> Vec<Available> {
    let mut preds = cfg.pred_iter(block).map(|pred| pred.block);
    let Some(first) = preds.next() else {
        return Vec::new();
    };
    if first == block {
        return Vec::new();
    }
    let Some(first_state) = exit_state[first].as_ref() else {
        return Vec::new();
    };
    let Some(second) = preds.next() else {
        return first_state.clone();
    };
    if first_state.is_empty() {
        return Vec::new();
    }

    let mut rest = Vec::new();
    for pred in std::iter::once(second).chain(preds) {
        if pred == block {
            return Vec::new();
        }
        let Some(state) = exit_state[pred].as_ref() else {
            return Vec::new();
        };
        if state.is_empty() {
            return Vec::new();
        }
        rest.push(state);
    }

    first_state
        .iter()
        .filter(|candidate| {
            rest.iter().all(|other| {
                other.iter().any(|entry| {
                    entry.value == candidate.value
                        && entry.opcode == candidate.opcode
                        && entry.result_type == candidate.result_type
                        && entry.flags.explicit_endianness() == candidate.flags.explicit_endianness()
                        && entry.location.same_bytes(&candidate.location)
                })
            })
        })
        .cloned()
        .collect()
}

fn process_inst(func: &mut Function, inst: Inst, available: &mut Vec<Available>, stats: &mut Eliminated) {
    let data = func.dfg.insts[inst];
    let opcode = data.opcode();
    match data {
        InstructionData::Load { opcode, flags, .. } => {
            let Some(location) = Location::read_by(func, inst) else {
                if opcode.can_store() || opcode.other_side_effects() {
                    available.clear();
                }
                return;
            };
            let result = func.dfg.first_result(inst);
            let result_type = func.dfg.value_type(result);
            let mem_flags = func.dfg.mem_flags[flags];

            if let Some(hit) = available.iter().find(|entry| {
                entry.opcode == opcode
                    && entry.result_type == result_type
                    && entry.flags.explicit_endianness() == mem_flags.explicit_endianness()
                    && entry.location.same_bytes(&location)
            }) {
                let replacement = func.dfg.resolve_aliases(hit.value);
                func.dfg.clear_results(inst);
                func.dfg.change_to_alias(result, replacement);
                func.layout.remove_inst(inst);
                stats.loads += 1;
                return;
            }

            record(available, Available { location, opcode, result_type, flags: mem_flags, value: result });
        }
        InstructionData::Store { opcode, args, flags, .. } => {
            if let Some(written) = Location::written_by(func, inst) {
                available.retain(|entry| entry.location.apart_from(&written, func));
                if opcode == Opcode::Store {
                    let stored = func.dfg.resolve_aliases(args[0]);
                    let stored_type = func.dfg.value_type(stored);
                    let mem_flags = func.dfg.mem_flags[flags];
                    record(
                        available,
                        Available {
                            location: written,
                            opcode: Opcode::Load,
                            result_type: stored_type,
                            flags: mem_flags,
                            value: stored,
                        },
                    );
                }
            } else {
                available.clear();
            }
        }
        _ => {
            if opcode.can_store() || opcode.is_call() || opcode.other_side_effects() {
                available.clear();
            }
        }
    }
}

fn record(available: &mut Vec<Available>, entry: Available) {
    if let Some(existing) = available.iter_mut().find(|other| {
        other.opcode == entry.opcode
            && other.result_type == entry.result_type
            && other.flags == entry.flags
            && other.location.same_bytes(&entry.location)
    }) {
        existing.value = entry.value;
        return;
    }
    if available.len() < MAX_TRACKED {
        available.push(entry);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "unit tests")]
mod tests {
    use super::*;
    use cranelift_codegen::ir::Opcode;
    use cranelift_codegen::settings::{self, Flags};
    use cranelift_reader::parse_functions;

    fn run(text: &str) -> (Function, Eliminated) {
        let mut func = parse_functions(text).unwrap().pop().unwrap();
        let mut cfg = ControlFlowGraph::new();
        cfg.compute(&func);
        let mut domtree = DominatorTree::new();
        domtree.compute(&func, &cfg);
        let eliminated = eliminate(&mut func, &cfg, &domtree);
        cranelift_codegen::verify_function(&func, &Flags::new(settings::builder())).unwrap();
        (func, eliminated)
    }

    fn load_count(func: &Function) -> usize {
        func.layout
            .blocks()
            .flat_map(|block| func.layout.block_insts(block))
            .filter(|&inst| {
                matches!(
                    func.dfg.insts[inst].opcode(),
                    Opcode::Load
                        | Opcode::Uload8
                        | Opcode::Sload8
                        | Opcode::Uload16
                        | Opcode::Sload16
                        | Opcode::Uload32
                        | Opcode::Sload32
                )
            })
            .count()
    }

    #[test]
    fn eliminates_duplicate_loads_across_bounds_check_chain() {
        let (func, eliminated) = run("function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                v2 = load.i32 v0+16
                v3 = load.i32 v0+20
                v4 = icmp ult v1, v3
                brif v4, block1, block2
            block1:
                v5 = load.i32 v0+16
                v6 = load.i32 v0+20
                v7 = iadd v5, v6
                return v7
            block2:
                trap user1
            }");
        assert_eq!(eliminated.loads, 2);
        assert_eq!(load_count(&func), 2);
    }

    #[test]
    fn forwards_exact_width_store_and_preserves_disjoint_fields() {
        let (func, eliminated) = run("function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                v2 = load.i32 v0+0
                store v1, v0+4
                v3 = load.i32 v0+0
                v4 = load.i32 v0+4
                v5 = iadd v3, v4
                return v5
            }");
        assert_eq!(eliminated.loads, 2);
        assert_eq!(load_count(&func), 1);
    }

    #[test]
    fn aliasing_store_invalidates_prior_load() {
        let (func, eliminated) = run("function u0:0(i32, i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32, v2: i32):
                v3 = load.i32 v0+0
                store v2, v1+0
                v4 = load.i32 v0+0
                v5 = iadd v3, v4
                return v5
            }");
        assert_eq!(eliminated.loads, 0);
        assert_eq!(load_count(&func), 2);
    }

    #[test]
    fn loop_header_does_not_inherit_preheader_load_across_storing_backedge() {
        let (func, eliminated) = run("function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                v2 = load.i32 v0+0
                jump block1(v1)
            block1(v3: i32):
                v4 = load.i32 v0+0
                store v3, v0+0
                v5 = iconst.i32 1
                v6 = isub v3, v5
                brif v6, block1(v6), block2
            block2:
                return v4
            }");
        assert_eq!(eliminated.loads, 0);
        assert_eq!(load_count(&func), 2);
    }
    #[test]
    fn forwards_store_to_load_across_alignment_flag_difference() {
        let text = "function u0:0(i32, i64) -> i64 system_v {
        block0(v0: i32, v1: i64):
            store notrap aligned v1, v0
            v2 = load.i64 notrap v0
            return v2
        }";
        let mut func = cranelift_reader::parse_functions(text).unwrap().pop().unwrap();
        let cfg = ControlFlowGraph::with_function(&func);
        let domtree = DominatorTree::with_function(&func, &cfg);
        let res = eliminate(&mut func, &cfg, &domtree);
        assert_eq!(res.loads, 1);
        let ir = func.display().to_string();
        assert!(!ir.contains("load.i64"), "ir:\n{ir}");
    }
}
