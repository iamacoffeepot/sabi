//! Tests of the slot pass: a small function as IR text in, and what the pass, and promotion after it, leave.

use super::super::promote;
use super::*;
use cranelift_codegen::ir::{Block, Inst, InstructionData, Opcode, Value, ValueDef, types};
use cranelift_codegen::settings;

fn parse(text: &str) -> Function {
    cranelift_reader::parse_functions(text).unwrap().pop().unwrap()
}

fn verified(func: &Function) {
    cranelift_codegen::verify_function(func, &settings::Flags::new(settings::builder())).unwrap();
}

fn instructions(func: &Function) -> Vec<Inst> {
    func.layout.blocks().flat_map(|block| func.layout.block_insts(block)).collect()
}

fn count(func: &Function, opcode: Opcode) -> usize {
    instructions(func).into_iter().filter(|&inst| func.dfg.insts[inst].opcode() == opcode).count()
}

/// The loads and stores left in the function.
fn memory_accesses(func: &Function) -> usize {
    count(func, Opcode::Load) + count(func, Opcode::Store)
}

fn block(func: &Function, number: usize) -> Block {
    func.layout.blocks().nth(number).unwrap()
}

/// The value the function's only `return` returns.
fn returned(func: &Function) -> Value {
    let returns: Vec<Inst> =
        instructions(func).into_iter().filter(|&inst| func.dfg.insts[inst].opcode() == Opcode::Return).collect();
    let [only] = returns.as_slice() else {
        panic!("the function has {} returns", returns.len())
    };
    func.dfg.resolve_aliases(func.dfg.inst_args(*only)[0])
}

/// The constant an `iconst` value is.
fn constant_of(func: &Function, value: Value) -> Option<i64> {
    let ValueDef::Result(inst, _) = func.dfg.value_def(func.dfg.resolve_aliases(value)) else {
        return None;
    };
    match func.dfg.insts[inst] {
        InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } => Some(imm.bits()),
        _ => None,
    }
}

/// Runs the pass with every part on, and verifies.
fn prepared(text: &str) -> (Prepared, Function) {
    let mut func = parse(text);
    let prepared = prepare_parts(&mut func, Parts::ALL);
    verified(&func);
    (prepared, func)
}

/// Runs the pass and then promotion, as the pipeline does, and verifies after each.
fn split(text: &str) -> (Prepared, promote::Promoted, Function) {
    let (prepared, mut func) = prepared(text);
    let promoted = promote::promote(&mut func, Switches::default(), &mut promote::Scratch::default());
    verified(&func);
    (prepared, promoted, func)
}

/// Removes the dead stores and verifies; returns how many went.
fn swept(text: &str) -> (usize, Function) {
    let mut func = parse(text);
    let cfg = ControlFlowGraph::with_function(&func);
    let domtree = DominatorTree::with_function(&func, &cfg);
    let removed = sweep(&mut func, &cfg, &domtree);
    verified(&func);
    (removed, func)
}

/// The offset and type of every store left, in layout order.
fn stores(func: &Function) -> Vec<(i32, types::Type)> {
    let mut stores = Vec::new();
    for inst in instructions(func) {
        let InstructionData::Store { args: [value, address], offset, .. } = func.dfg.insts[inst] else {
            continue;
        };
        let ValueDef::Result(maker, _) = func.dfg.value_def(func.dfg.resolve_aliases(address)) else {
            panic!("a store through a block parameter")
        };
        let InstructionData::StackAddr { offset: base, .. } = func.dfg.insts[maker] else {
            panic!("a store through something other than a stack_addr")
        };
        stores.push((i32::from(base) + i32::from(offset), func.dfg.value_type(value)));
    }
    stores
}

/// A struct of three fields that a `memset` zeroes first: without the fill rewritten the call keeps the slot, and
/// with it cut anywhere but at the fields the read of the middle field is no longer the value stored there.
#[test]
fn a_zeroed_struct_of_three_fields_becomes_three_values() {
    let (prepared, promoted, func) = split(
        "function u0:0(i32, i64, i16) -> i64 system_v {
            ss0 = explicit_slot 16, align = 8
            sig0 = (i32, i32, i32) -> i32 system_v
            fn0 = %Memset sig0
        block0(v0: i32, v1: i64, v2: i16):
            v3 = stack_addr.i32 ss0
            v4 = iconst.i8 0
            v5 = uextend.i32 v4
            v6 = iconst.i32 16
            v7 = call fn0(v3, v5, v6)
            store notrap v0, v3
            store notrap v2, v3+4
            store notrap v1, v3+8
            v8 = load.i64 notrap v3+8
            return v8
        }",
    );
    assert_eq!((prepared.fills, promoted.slots, func.sized_stack_slots.len()), (1, 1, 0));
    assert_eq!((memory_accesses(&func), count(&func, Opcode::Call)), (0, 0));
    let first = func.dfg.block_params(block(&func, 0))[1];
    assert_eq!(returned(&func), first);
}

/// A fill is cut where the slot's fields begin and end: a tag byte, three bytes nothing reads, a payload word.
/// One eight-byte store instead would make promotion hold tag and payload as one integer and cut it at each read.
#[test]
fn a_fill_is_cut_at_the_fields_of_a_tag_and_its_payload() {
    let (prepared, func) = prepared(
        "function u0:0(i32) -> i32 system_v {
            ss0 = explicit_slot 8, align = 4
            sig0 = (i32, i32, i32) -> i32 system_v
            fn0 = %Memset sig0
        block0(v0: i32):
            v1 = stack_addr.i32 ss0
            v2 = iconst.i32 255
            v3 = iconst.i32 8
            v4 = call fn0(v1, v2, v3)
            v5 = load.i8 notrap v1
            v6 = load.i32 notrap v1+4
            v7 = uextend.i32 v5
            v8 = iadd v6, v7
            return v8
        }",
    );
    assert_eq!(prepared.fills, 1);
    assert_eq!(stores(&func), [(0, types::I8), (1, types::I16), (3, types::I8), (4, types::I32)]);
    // Every byte of each store is 0xff.
    let values: Vec<Option<i64>> = instructions(&func)
        .into_iter()
        .filter_map(|inst| match func.dfg.insts[inst] {
            InstructionData::Store { args: [value, _], .. } => Some(constant_of(&func, value)),
            _ => None,
        })
        .collect();
    assert_eq!(values, [Some(0xff), Some(0xffff), Some(0xff), Some(0xffff_ffff)]);
}

/// An `Option`-like slot, tag and payload, written on two paths and read at the join after a zeroing fill: both
/// fields arrive as block parameters and nothing is left in memory.
#[test]
fn a_tag_and_payload_written_on_two_paths_join_as_parameters() {
    let (prepared, promoted, func) = split(
        "function u0:0(i32, i32) -> i32 system_v {
            ss0 = explicit_slot 8, align = 4
            sig0 = (i32, i32, i32) -> i32 system_v
            fn0 = %Memset sig0
        block0(v0: i32, v1: i32):
            v2 = stack_addr.i32 ss0
            v3 = iconst.i32 0
            v4 = iconst.i32 8
            v5 = call fn0(v2, v3, v4)
            brif v0, block1, block2
        block1:
            v6 = iconst.i8 1
            v7 = stack_addr.i32 ss0
            store notrap v6, v7
            store notrap v1, v7+4
            jump block2
        block2:
            v8 = stack_addr.i32 ss0
            v9 = load.i8 notrap v8
            v10 = load.i32 notrap v8+4
            v11 = uextend.i32 v9
            v12 = iadd v10, v11
            return v12
        }",
    );
    assert_eq!((prepared.fills, promoted.slots, memory_accesses(&func)), (1, 1, 0));
    assert_eq!(func.dfg.block_params(block(&func, 2)).len(), 2);
}

/// The result of a `memset` is the address it was given: a use of it must read that address once the call is gone.
#[test]
fn a_fill_whose_result_is_used_leaves_the_address() {
    let (prepared, func) = prepared(
        "function u0:0() -> i32 system_v {
            ss0 = explicit_slot 4, align = 4
            sig0 = (i32, i32, i32) -> i32 system_v
            fn0 = %Memset sig0
        block0:
            v0 = stack_addr.i32 ss0
            v1 = iconst.i32 0
            v2 = iconst.i32 4
            v3 = call fn0(v0, v1, v2)
            return v3
        }",
    );
    assert_eq!((prepared.fills, count(&func, Opcode::Call)), (1, 0));
    assert_eq!(stores(&func), [(0, types::I32)]);
    let ValueDef::Result(maker, _) = func.dfg.value_def(returned(&func)) else {
        panic!("the result is not an instruction's")
    };
    assert_eq!(func.dfg.insts[maker].opcode(), Opcode::StackAddr);
}

/// The fills that stay calls: a byte that is not constant, a count that is not, more bytes than the limit, and a
/// range that leaves the slot. Each rewritten would write the wrong bytes or bytes of another slot.
#[test]
fn a_fill_of_an_unknown_byte_or_count_or_past_the_slot_stays_a_call() {
    let (prepared, func) = prepared(
        "function u0:0(i32, i32) system_v {
            ss0 = explicit_slot 8, align = 4
            ss1 = explicit_slot 128, align = 4
            sig0 = (i32, i32, i32) -> i32 system_v
            fn0 = %Memset sig0
        block0(v0: i32, v1: i32):
            v2 = stack_addr.i32 ss0
            v3 = iconst.i32 0
            v4 = iconst.i32 8
            v5 = call fn0(v2, v0, v4)
            v6 = call fn0(v2, v3, v1)
            v7 = iconst.i32 12
            v8 = call fn0(v2, v3, v7)
            v9 = stack_addr.i32 ss1
            v10 = iconst.i32 128
            v11 = call fn0(v9, v3, v10)
            return
        }",
    );
    assert_eq!((prepared.fills, count(&func, Opcode::Call), count(&func, Opcode::Store)), (0, 4, 0));
}

/// An iterator in a slot, stepped by a loop that was handed its address: the header's parameter carries the address
/// and the back edge passes the parameter itself. The fields must become values the loop carries as parameters.
#[test]
fn an_iterator_whose_address_a_loop_carries_becomes_loop_parameters() {
    let (prepared, promoted, func) = split(
        "function u0:0(i32, i32) -> i32 system_v {
            ss0 = explicit_slot 8, align = 4
        block0(v0: i32, v1: i32):
            v2 = stack_addr.i32 ss0
            store notrap v0, v2
            v3 = stack_addr.i32 ss0+4
            store notrap v1, v3
            v4 = stack_addr.i32 ss0
            jump block1(v4)
        block1(v5: i32):
            v6 = load.i32 notrap v5
            v7 = load.i32 notrap v5+4
            v8 = icmp eq v6, v7
            brif v8, block3, block2
        block2:
            v9 = iconst.i32 16
            v10 = iadd v6, v9
            store notrap v10, v5
            jump block1(v5)
        block3:
            v11 = iconst.i32 4
            v12 = iadd v5, v11
            v13 = load.i32 notrap v12
            return v13
        }",
    );
    assert_eq!((prepared.carried, promoted.slots, func.sized_stack_slots.len()), (1, 1, 0));
    assert_eq!(memory_accesses(&func), 0);
    // The header now carries the cursor, the one field the loop writes, and no address.
    let header = func.dfg.block_params(block(&func, 1));
    assert_eq!(header.len(), 1);
    let end = func.dfg.block_params(block(&func, 0))[1];
    assert_eq!(returned(&func), end);
}

/// Two parameters that pass a slot address to each other around a loop both hold it; a parameter that is passed
/// two different slots, or a slot at two offsets, holds none and must stay.
#[test]
fn a_parameter_passed_two_places_keeps_its_slot_in_memory() {
    let (prepared, func) = prepared(
        "function u0:0(i32) -> i32 system_v {
            ss0 = explicit_slot 8, align = 4
            ss1 = explicit_slot 8, align = 4
        block0(v0: i32):
            v1 = stack_addr.i32 ss0
            v2 = stack_addr.i32 ss1
            v3 = stack_addr.i32 ss0+4
            brif v0, block1(v1, v1), block2(v1)
        block1(v4: i32, v5: i32):
            brif v0, block2(v4), block3(v2, v3)
        block2(v6: i32):
            brif v0, block1(v6, v3), block3(v6, v6)
        block3(v7: i32, v8: i32):
            v9 = load.i32 notrap v7
            v10 = load.i32 notrap v8
            v11 = iadd v9, v10
            return v11
        }",
    );
    // v4 and v6 pass ss0 to each other; v5 is passed ss0 and ss0+4; v7 ss1 and ss0; v8 ss0+4 and ss0.
    assert_eq!(prepared.carried, 2);
    assert_eq!(func.dfg.block_params(block(&func, 1)).len(), 1);
    assert_eq!(func.dfg.block_params(block(&func, 2)).len(), 0);
    assert_eq!(func.dfg.block_params(block(&func, 3)).len(), 2);
    assert_eq!(func.sized_stack_slots.len(), 2);
}

/// Two branches that share one jump table share its edges: the argument must be taken out of each edge once.
#[test]
fn a_carried_address_goes_once_from_a_shared_jump_table() {
    let (prepared, func) = prepared(
        "function u0:0(i32) -> i32 system_v {
            ss0 = explicit_slot 4, align = 4
        block0(v0: i32):
            v1 = stack_addr.i32 ss0
            store notrap v0, v1
            brif v0, block1, block2
        block1:
            br_table v0, block3(v1, v0), [block3(v1, v0), block4]
        block2:
            br_table v0, block3(v1, v0), [block3(v1, v0), block4]
        block3(v2: i32, v3: i32):
            v4 = load.i32 notrap v2
            v5 = iadd v4, v3
            return v5
        block4:
            trap user1
        }",
    );
    assert_eq!(prepared.carried, 1);
    assert_eq!(func.dfg.block_params(block(&func, 3)).len(), 1);
}

/// A slot whose address goes to a call is not the pass's to touch: the carried address, the fill and the accesses
/// are rewritten only in ways that keep the slot in memory for the callee, and promotion takes nothing.
#[test]
fn a_slot_whose_address_a_call_takes_stays_in_memory() {
    let (_, promoted, func) = split(
        "function u0:0(i32) -> i32 system_v {
            ss0 = explicit_slot 8, align = 4
            sig0 = (i32) system_v
            fn0 = u0:1 sig0
        block0(v0: i32):
            v1 = stack_addr.i32 ss0
            store notrap v0, v1
            store notrap v0, v1+4
            call fn0(v1)
            v2 = load.i32 notrap v1+4
            return v2
        }",
    );
    assert_eq!((promoted.slots, func.sized_stack_slots.len(), memory_accesses(&func)), (0, 1, 3));
}

/// A word stored and one of its bytes loaded: fields that overlap at different widths. The byte read must be cut
/// from the word, here the constant's second byte, and never a value of the wrong bytes.
#[test]
fn a_byte_read_from_a_stored_word_is_cut_from_it() {
    let (_, promoted, func) = split(
        "function u0:0() -> i8 system_v {
            ss0 = explicit_slot 3
        block0:
            v0 = stack_addr.i32 ss0
            v1 = iconst.i32 0x1122_3344
            store notrap v1, v0
            v2 = load.i8 notrap v0+1
            return v2
        }",
    );
    assert_eq!((promoted.slots, memory_accesses(&func)), (1, 0));
    let mut builder = settings::builder();
    settings::Configurable::set(&mut builder, "opt_level", "speed").unwrap();
    let flags = settings::Flags::new(builder);
    let isa = cranelift_codegen::isa::lookup_by_name("x86_64").unwrap().finish(flags).unwrap();
    let mut context = cranelift_codegen::Context::for_function(func);
    context.optimize(&*isa, &mut Default::default()).unwrap();
    assert_eq!(constant_of(&context.func, returned(&context.func)), Some(0x33));
}

/// Three bytes read as one word, which is how a three-byte struct is returned: the slot grows by the byte the load
/// overhangs, and promotion takes it. A slot that grew by more than the access, or a load that starts past the
/// end, would hide an access to another slot.
#[test]
fn a_three_byte_slot_read_as_a_word_grows_and_becomes_values() {
    let text = "function u0:0(i8, i8, i8) -> i32 system_v {
            ss0 = explicit_slot 3
            ss1 = explicit_slot 3
        block0(v0: i8, v1: i8, v2: i8):
            v3 = stack_addr.i32 ss0
            store notrap v0, v3
            store notrap v1, v3+1
            store notrap v2, v3+2
            v4 = load.i32 notrap v3
            v5 = stack_addr.i32 ss1
            v6 = load.i32 notrap v5+3
            v7 = iadd v4, v6
            return v7
        }";
    let (prepared, func) = prepared(text);
    assert_eq!(prepared.overhangs, 1);
    let sizes: Vec<u32> = func.sized_stack_slots.values().map(|slot| slot.size).collect();
    assert_eq!(sizes, [4, 3]);

    let (_, promoted, func) = split(text);
    assert_eq!((promoted.slots, func.sized_stack_slots.len(), memory_accesses(&func)), (1, 1, 1));
}

/// The stores nothing reads, in a slot a call sees: one written again before the call, and one after the last
/// call, before the return. The store the call reads must stay.
#[test]
fn stores_overwritten_or_left_at_the_return_go_and_the_one_a_call_reads_stays() {
    let (removed, func) = swept(
        "function u0:0(i32, i32) system_v {
            ss0 = explicit_slot 8, align = 4
            sig0 = (i32) system_v
            fn0 = u0:1 sig0
        block0(v0: i32, v1: i32):
            v2 = stack_addr.i32 ss0
            store notrap v0, v2
            store notrap v1, v2
            call fn0(v2)
            v3 = iconst.i32 4
            v4 = iadd v2, v3
            store notrap v0, v4
            return
        }",
    );
    assert_eq!(removed, 2);
    assert_eq!(count(&func, Opcode::Store), 1);
    let kept = instructions(&func).into_iter().find(|&inst| func.dfg.insts[inst].opcode() == Opcode::Store).unwrap();
    assert_eq!(func.dfg.inst_args(kept)[0], func.dfg.block_params(block(&func, 0))[1]);
    // The sum that only the dead store used goes with it.
    assert_eq!(count(&func, Opcode::Iadd), 0);
}

/// What reads a slot: its own load in a later turn of a loop, a load of one byte of a stored word, a call or a
/// load through another pointer once the address has got out. None of these stores may go.
#[test]
fn a_store_that_a_later_turn_a_part_load_or_a_foreign_load_reads_stays() {
    let (removed, func) = swept(
        "function u0:0(i32, i32) -> i32 system_v {
            ss0 = explicit_slot 4, align = 4
            ss1 = explicit_slot 4, align = 4
            ss2 = explicit_slot 4, align = 4
        block0(v0: i32, v1: i32):
            v2 = stack_addr.i32 ss0
            v3 = stack_addr.i32 ss1
            v4 = stack_addr.i32 ss2
            store notrap v0, v2
            store notrap v0, v3
            store notrap v4, v1
            store notrap v0, v4
            jump block1
        block1:
            v5 = load.i32 notrap v2
            v6 = load.i8 notrap v3+1
            v7 = iconst.i32 1
            v8 = iadd v5, v7
            store notrap v8, v2
            v9 = load.i32 notrap v1+8
            brif v9, block1, block2
        block2:
            v10 = uextend.i32 v6
            return v10
        }",
    );
    assert_eq!((removed, count(&func, Opcode::Store)), (0, 5));
}

/// A slot whose address never gets out is read by its own loads alone: a call, and a load through a pointer that
/// came from outside, read nothing of it, so a store with no load after it goes. The slot beside it, whose
/// address a variable is added to, is read by that load and keeps its store.
#[test]
fn a_private_slot_is_not_read_by_calls_and_an_indexed_one_is_read_by_any_load() {
    let (removed, func) = swept(
        "function u0:0(i32, i32) -> i32 system_v {
            ss0 = explicit_slot 4, align = 4
            ss1 = explicit_slot 16, align = 4
            sig0 = () system_v
            fn0 = u0:1 sig0
        block0(v0: i32, v1: i32):
            v2 = stack_addr.i32 ss0
            store notrap v0, v2
            v3 = stack_addr.i32 ss1
            store notrap v0, v3
            call fn0()
            v4 = iadd v3, v1
            v5 = load.i32 notrap v4
            return v5
        }",
    );
    assert_eq!((removed, count(&func, Opcode::Store)), (1, 1));
    assert_eq!(stores(&func), [(0, types::I32)]);
    assert_eq!(count(&func, Opcode::StackAddr), 1);
}

/// A slot longer than the pass follows keeps every store, and so does every slot of a function with an access
/// that reaches outside its slot, which reads bytes the pass has no name for.
#[test]
fn a_long_slot_and_a_function_with_an_access_outside_its_slot_keep_their_stores() {
    let (removed, _) = swept(
        "function u0:0(i32) system_v {
            ss0 = explicit_slot 512, align = 4
        block0(v0: i32):
            v1 = stack_addr.i32 ss0
            store notrap v0, v1
            return
        }",
    );
    assert_eq!(removed, 0);

    let (removed, _) = swept(
        "function u0:0(i32) -> i32 system_v {
            ss0 = explicit_slot 4, align = 4
            ss1 = explicit_slot 4, align = 4
        block0(v0: i32):
            v1 = stack_addr.i32 ss0
            store notrap v0, v1
            v2 = stack_addr.i32 ss1
            v3 = load.i32 notrap v2+2
            return v3
        }",
    );
    assert_eq!(removed, 0);
}
