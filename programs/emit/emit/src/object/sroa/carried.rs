//! Block parameters that only carry a slot address, taken out: each use reads a `stack_addr` of its own block.
//!
//! An inlined callee that is handed `&mut iterator` and loops receives the address in the parameter of its loop's
//! header, and the edge that closes the loop passes the parameter back. Once the parameter is gone, every access
//! through it is an access through a `stack_addr`, which is all promotion asks before it takes the slot.

use super::places::{Place, Places};
use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::ir::{Block, Function, InstBuilder, InstructionData, JumpTable, Value, ValueDef};
use std::collections::{BTreeMap, BTreeSet};

/// Replaces every block parameter `places` found to hold one place by a `stack_addr` of that place, and takes the
/// argument out of every edge. Returns how many parameters went.
pub(super) fn settle(func: &mut Function, places: &mut Places) -> usize {
    let Some(address_type) = places.address_type else {
        return 0;
    };
    if places.parameters.is_empty() {
        return 0;
    }

    let mut gone: BTreeMap<Block, Vec<(usize, Value, Place)>> = BTreeMap::new();
    for (parameter, place) in std::mem::take(&mut places.parameters) {
        let ValueDef::Param(block, position) = func.dfg.value_def(parameter) else {
            unreachable!("a carried address is a block parameter")
        };
        gone.entry(block).or_default().push((position, parameter, place));
    }
    // Last first, so that the positions of the others hold while they go.
    for parameters in gone.values_mut() {
        parameters.sort_unstable_by_key(|&(position, _, _)| std::cmp::Reverse(position));
    }

    // Two branches may share one jump table, whose edges are then rewritten once.
    let mut tables: BTreeSet<JumpTable> = BTreeSet::new();
    let blocks: Vec<Block> = func.layout.blocks().collect();
    for &block in &blocks {
        let Some(last) = func.layout.last_inst(block) else {
            continue;
        };
        if let InstructionData::BranchTable { table, .. } = func.dfg.insts[last]
            && !tables.insert(table)
        {
            continue;
        }
        let dfg = &mut func.dfg;
        for call in dfg.insts[last].branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables) {
            if let Some(parameters) = gone.get(&call.block(&dfg.value_lists)) {
                for &(position, _, _) in parameters {
                    call.remove(position, &mut dfg.value_lists);
                }
            }
        }
    }

    let mut settled = 0;
    for (block, parameters) in gone {
        for (_, parameter, place) in parameters {
            func.dfg.remove_block_param(parameter);
            let mut cursor = FuncCursor::new(func).at_first_insertion_point(block);
            let offset = i32::try_from(place.offset).expect("an offset inside a frame slot");
            let address = cursor.ins().stack_addr(address_type, place.slot, offset);
            func.dfg.change_to_alias(parameter, address);
            places.found(address, place);
            settled += 1;
        }
    }
    settled
}
