//! Tests of the pass as a whole: a small function as IR text in, and what comes out.

use super::vector::{extraction, uncast};
use super::*;
use cranelift_codegen::settings;

fn parse(text: &str) -> Function {
    cranelift_reader::parse_functions(text).unwrap().pop().unwrap()
}

fn verified(func: &Function) {
    cranelift_codegen::verify_function(func, &settings::Flags::new(settings::builder())).unwrap();
}

/// The loads and stores left in the function.
fn memory_accesses(func: &Function) -> usize {
    let instructions = func.layout.blocks().flat_map(|block| func.layout.block_insts(block));
    instructions
        .filter(|&inst| func.dfg.insts[inst].opcode().can_load() || func.dfg.insts[inst].opcode().can_store())
        .count()
}

/// Promotes and verifies; returns what the pass did and the accesses it left.
fn promoted(text: &str) -> (Promoted, usize, Function) {
    let mut func = parse(text);
    let promoted = promote_parts(&mut func, Parts::ALL, &mut Scratch::default());
    verified(&func);
    (promoted, memory_accesses(&func), func)
}

/// Catches a table of the scratch that a round reads as the function before left it: the graph or the dominator
/// tree of another function would place the parameters, and its instructions' marks would be taken for this
/// one's. Each function is promoted after one of another shape in the same scratch, and must come out as it does
/// in a scratch of its own.
#[test]
fn a_function_promoted_in_a_used_scratch_is_as_promoted_in_a_new_one() {
    let joined = "function u0:0(i32, i32) -> i32 system_v {
            ss0 = explicit_slot 4, align = 4
        block0(v0: i32, v1: i32):
            brif v0, block1, block2
        block1:
            v2 = stack_addr.i32 ss0
            store notrap v1, v2
            jump block3
        block2:
            v3 = iconst.i32 7
            v4 = stack_addr.i32 ss0
            store notrap v3, v4
            jump block3
        block3:
            v5 = stack_addr.i32 ss0
            v6 = load.i32 notrap v5
            return v6
        }";
    let offset = "function u0:0(i32) -> i32 system_v {
            ss0 = explicit_slot 8, align = 4
        block0(v0: i32):
            v1 = stack_addr.i32 ss0
            v2 = iconst.i32 4
            v3 = iadd v1, v2
            store notrap v0, v3
            v4 = iconst.i32 1
            v5 = iadd v0, v4
            store notrap v5, v1
            v6 = load.i32 notrap v3
            v7 = load.i32 notrap v1
            v8 = iadd v6, v7
            return v8
        }";
    for (first, second) in [(joined, offset), (offset, joined)] {
        let mut alone = parse(second);
        let alone_promoted = promote_parts(&mut alone, Parts::ALL, &mut Scratch::default());

        let mut scratch = Scratch::default();
        promote_parts(&mut parse(first), Parts::ALL, &mut scratch);
        let mut after = parse(second);
        let after_promoted = promote_parts(&mut after, Parts::ALL, &mut scratch);

        assert_eq!(after_promoted, alone_promoted);
        assert_eq!(alone_promoted.slots, 1);
        assert_eq!(after.display().to_string(), alone.display().to_string());
    }
}

#[test]
fn a_slot_written_on_two_paths_is_read_through_a_join_parameter() {
    let (promoted, left, func) = promoted(
        "function u0:0(i32, i32) -> i32 system_v {
            ss0 = explicit_slot 4, align = 4
        block0(v0: i32, v1: i32):
            brif v0, block1, block2
        block1:
            v2 = stack_addr.i32 ss0
            store notrap v1, v2
            jump block3
        block2:
            v3 = iconst.i32 7
            v4 = stack_addr.i32 ss0
            store notrap v3, v4
            jump block3
        block3:
            v5 = stack_addr.i32 ss0
            v6 = load.i32 notrap v5
            return v6
        }",
    );
    assert_eq!((promoted.slots, left, func.sized_stack_slots.len()), (1, 0, 0));
    let join = func.layout.blocks().last().unwrap();
    let returned = func.dfg.resolve_aliases(func.dfg.inst_args(func.layout.last_inst(join).unwrap())[0]);
    assert_eq!(func.dfg.block_params(join), &[returned]);
}

/// Would catch a vector piece left in memory, or read before any write as a scalar zero the verifier refuses.
#[test]
fn a_vector_slot_becomes_a_value_and_reads_a_vector_zero_where_unwritten() {
    let (promoted, left, func) = promoted(
        "function u0:0(i32, i8x16) -> i8x16 system_v {
            ss0 = explicit_slot 16, align = 16
        block0(v0: i32, v1: i8x16):
            brif v0, block1, block2
        block1:
            v2 = stack_addr.i32 ss0
            store notrap v1, v2
            jump block2
        block2:
            v3 = stack_addr.i32 ss0
            v4 = load.i8x16 notrap v3
            return v4
        }",
    );
    assert_eq!((promoted.slots, left, func.sized_stack_slots.len()), (1, 0, 0));
    let entry = func.layout.entry_block().unwrap();
    let first = func.layout.first_inst(entry).unwrap();
    assert_eq!(func.dfg.insts[first].opcode(), Opcode::Vconst);
}

/// The instruction that makes the value, under any `bitcast`s.
fn maker(func: &Function, value: Value) -> Inst {
    let ValueDef::Result(inst, _) = func.dfg.value_def(uncast(func, value)) else {
        panic!("{value} is not an instruction's result")
    };
    inst
}

/// Each lane a chain of `insertlane`s writes, outermost first, paired with the lane of `source` it copies through
/// an `extractlane`; and the opcode the chain starts from.
fn lane_copies(func: &Function, value: Value, source: Value) -> (Vec<(u8, u8)>, Opcode) {
    let mut copies = Vec::new();
    let mut inst = maker(func, value);
    while let InstructionData::TernaryImm8 { opcode: Opcode::Insertlane, args: [rest, lane], imm } =
        func.dfg.insts[inst]
    {
        let read = maker(func, lane);
        let InstructionData::BinaryImm8 { opcode: Opcode::Extractlane, arg, imm: from } = func.dfg.insts[read] else {
            panic!("lane {imm} is not copied from a lane")
        };
        assert_eq!(uncast(func, arg), source);
        copies.push((imm, from));
        inst = maker(func, rest);
    }
    (copies, func.dfg.insts[inst].opcode())
}

/// The function `v128::as_i8x16` becomes once inlined: a vector stored, read back as two `i64` halves, and the
/// halves written to a second slot that is read as a vector.
fn halves_moved(first: &str, second: &str) -> String {
    format!(
        "function u0:0(i8x16) -> i8x16 system_v {{
            ss0 = explicit_slot 16, align = 16
            ss1 = explicit_slot 16, align = 16
        block0(v0: i8x16):
            v1 = stack_addr.i32 ss0
            store notrap v0, v1
            v2 = load.i64 notrap aligned v1
            v3 = load.i64 notrap aligned v1+8
            v4 = stack_addr.i32 ss1
            store notrap aligned {first}, v4
            store notrap aligned {second}, v4+8
            v5 = load.i8x16 notrap v4
            return v5
        }}"
    )
}

/// Would catch the move left in memory, or left as lane reads and writes where the vector itself is copied, or a
/// lane write that does not read the rest of its piece (the second slot's first write has no zero to start from).
#[test]
fn a_vector_moved_as_two_i64_halves_is_the_vector_itself() {
    let (promoted, left, func) = promoted(&halves_moved("v2", "v3"));
    assert_eq!((promoted.slots, left, func.sized_stack_slots.len()), (2, 0, 0));
    let entry = func.layout.entry_block().unwrap();
    let returned = func.dfg.inst_args(func.layout.last_inst(entry).unwrap())[0];
    assert_eq!(func.dfg.resolve_aliases(returned), func.dfg.block_params(entry)[0]);
}

/// Would catch a half written to or read from the wrong lane, or halves taken for a copy of the whole vector when
/// they are swapped.
#[test]
fn swapped_i64_halves_of_a_vector_land_in_the_lanes_written() {
    let (promoted, left, func) = promoted(&halves_moved("v3", "v2"));
    assert_eq!((promoted.slots, left, func.sized_stack_slots.len()), (2, 0, 0));
    let entry = func.layout.entry_block().unwrap();
    let source = func.dfg.block_params(entry)[0];
    let returned = func.dfg.inst_args(func.layout.last_inst(entry).unwrap())[0];
    assert_eq!(lane_copies(&func, returned, source), (vec![(1, 0), (0, 1)], Opcode::Vconst));
}

/// Would catch a lane read after a lane write taken from the wrong lane, or from memory.
#[test]
fn a_lane_read_after_a_lane_write_is_the_value_written_and_other_lanes_are_the_vectors() {
    let (promoted, left, func) = promoted(
        "function u0:0(i8x16, i64) -> i64, i64 system_v {
            ss0 = explicit_slot 16, align = 16
        block0(v0: i8x16, v1: i64):
            v2 = stack_addr.i32 ss0
            store notrap v0, v2
            store notrap aligned v1, v2+8
            v3 = load.i64 notrap aligned v2+8
            v4 = load.i64 notrap aligned v2
            return v3, v4
        }",
    );
    assert_eq!((promoted.slots, left), (1, 0));
    let entry = func.layout.entry_block().unwrap();
    let [vector, written] = func.dfg.block_params(entry) else {
        panic!("two parameters")
    };
    let returned = func.dfg.inst_args(func.layout.last_inst(entry).unwrap());
    assert_eq!(func.dfg.resolve_aliases(returned[0]), *written);
    let (from, lane) = extraction(&func, returned[1]).unwrap();
    assert_eq!((uncast(&func, from), lane), (*vector, 0));
}

/// Would catch a scalar that straddles two lanes of a vector piece read as the lane it starts in.
#[test]
fn a_scalar_across_two_lanes_of_a_vector_keeps_the_slot() {
    let (promoted, left, _) = promoted(
        "function u0:0(i8x16) -> i64 system_v {
            ss0 = explicit_slot 16, align = 16
        block0(v0: i8x16):
            v1 = stack_addr.i32 ss0
            store notrap v0, v1
            v2 = load.i64 notrap aligned v1+4
            return v2
        }",
    );
    assert_eq!((promoted.slots, left), (0, 2));
}

#[test]
fn a_slot_whose_address_reaches_a_call_stays_in_memory() {
    let (promoted, left, _) = promoted(
        "function u0:0(i32) -> i32 system_v {
            ss0 = explicit_slot 4, align = 4
            sig0 = (i32) system_v
            fn0 = colocated u0:1 sig0
        block0(v0: i32):
            v1 = stack_addr.i32 ss0
            store notrap v0, v1
            call fn0(v1)
            v2 = load.i32 notrap v1
            return v2
        }",
    );
    assert_eq!((promoted.slots, left), (0, 2));
}

#[test]
fn an_access_past_the_end_of_its_slot_keeps_the_slot() {
    let (promoted, left, _) = promoted(
        "function u0:0(i32) -> i32 system_v {
            ss0 = explicit_slot 4, align = 4
        block0(v0: i32):
            v1 = stack_addr.i32 ss0
            store notrap v0, v1+4
            v2 = load.i32 notrap v1
            return v2
        }",
    );
    assert_eq!((promoted.slots, left), (0, 2));
}

#[test]
fn a_value_reaches_a_join_through_an_exception_edge() {
    let (promoted, left, _) = promoted(
        "function u0:0(i32) -> i32 system_v {
            ss0 = explicit_slot 4, align = 4
            sig0 = (i32) -> i32 system_v
            fn0 = colocated u0:1 sig0
        block0(v0: i32):
            v1 = stack_addr.i32 ss0
            store notrap v0, v1
            jump block1
        block1:
            v2 = stack_addr.i32 ss0
            v3 = load.i32 notrap v2
            v4 = iconst.i32 1
            v5 = iadd v3, v4
            store notrap v5, v2
            try_call fn0(v5), sig0, block2(ret0), [ default: block1() ]
        block2(v6: i32):
            return v6
        }",
    );
    assert_eq!((promoted.slots, left), (1, 0));
}

#[test]
fn chained_iadd_field_projections_promote_the_slot() {
    let (promoted, left, func) = promoted(
        "function u0:0(i32, i64) -> i64 system_v {
            ss0 = explicit_slot 32, align = 8
        block0(v0: i32, v1: i64):
            v2 = stack_addr.i32 ss0
            store notrap v0, v2
            v3 = iconst.i32 16
            v4 = iadd v2, v3
            v5 = iconst.i32 8
            v6 = iadd v4, v5
            store notrap v1, v6
            v7 = load.i64 notrap v6
            return v7
        }",
    );
    assert_eq!((promoted.slots, left, func.sized_stack_slots.len()), (1, 0, 0));
}

#[test]
fn escaped_iadd_projection_keeps_the_slot() {
    let (promoted, left, _) = promoted(
        "function u0:0(i32) -> i32 system_v {
            ss0 = explicit_slot 16, align = 4
            sig0 = (i32) system_v
            fn0 = colocated u0:1 sig0
        block0(v0: i32):
            v1 = stack_addr.i32 ss0
            v2 = iconst.i32 8
            v3 = iadd v1, v2
            store notrap v0, v3
            call fn0(v3)
            v4 = load.i32 notrap v3
            return v4
        }",
    );
    assert_eq!((promoted.slots, left), (0, 2));
}

/// What the entry block returns for these arguments: enough of an interpreter for the integer code the pass writes.
fn returned(func: &Function, arguments: &[u64]) -> Vec<u64> {
    let entry = func.layout.entry_block().unwrap();
    let parameters = func.dfg.block_params(entry).iter().copied();
    let mut values: BTreeMap<Value, u64> = parameters.zip(arguments.iter().copied()).collect();
    for inst in func.layout.block_insts(entry) {
        let operand = |values: &BTreeMap<Value, u64>, position: usize| {
            values[&func.dfg.resolve_aliases(func.dfg.inst_args(inst)[position])]
        };
        let computed = match func.dfg.insts[inst] {
            InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } => imm.bits() as u64,
            InstructionData::Binary { opcode: Opcode::Ushr, .. } => operand(&values, 0) >> operand(&values, 1),
            InstructionData::Binary { opcode: Opcode::Ishl, .. } => operand(&values, 0) << operand(&values, 1),
            InstructionData::Binary { opcode: Opcode::Band, .. } => operand(&values, 0) & operand(&values, 1),
            InstructionData::Binary { opcode: Opcode::Bor, .. } => operand(&values, 0) | operand(&values, 1),
            InstructionData::Unary { opcode: Opcode::Uextend | Opcode::Ireduce, .. } => operand(&values, 0),
            InstructionData::MultiAry { opcode: Opcode::Return, .. } => {
                return (0..func.dfg.inst_args(inst).len()).map(|position| operand(&values, position)).collect();
            }
            other => panic!("the test interpreter does not know {other:?}"),
        };
        let result = func.dfg.first_result(inst);
        let bits = func.dfg.value_type(result).bits();
        let kept = if bits == 64 {
            computed
        } else {
            computed & ((1 << bits) - 1)
        };
        values.insert(result, kept);
    }
    panic!("the entry block does not return")
}

/// The values the function's one `return` returns, under aliases.
fn results(func: &Function) -> Vec<Value> {
    let last = func.layout.blocks().last().unwrap();
    let returns = func.layout.last_inst(last).unwrap();
    func.dfg.inst_args(returns).iter().map(|&value| func.dfg.resolve_aliases(value)).collect()
}

/// The type and offset of each access of one direction.
type Accesses = Vec<(Type, i32)>;

/// The type and offset of each store left in the function, in layout order, and likewise each load.
fn left(func: &Function) -> (Accesses, Accesses) {
    let mut stores = Vec::new();
    let mut loads = Vec::new();
    for inst in func.layout.blocks().flat_map(|block| func.layout.block_insts(block)) {
        match func.dfg.insts[inst] {
            InstructionData::Store { args: [value, _], offset, .. } => {
                stores.push((func.dfg.value_type(value), i32::from(offset)));
            }
            InstructionData::Load { offset, .. } => {
                loads.push((func.dfg.value_type(func.dfg.first_result(inst)), i32::from(offset)));
            }
            _ => {}
        }
    }
    (stores, loads)
}

fn calls(func: &Function) -> usize {
    let instructions = func.layout.blocks().flat_map(|block| func.layout.block_insts(block));
    instructions.filter(|&inst| func.dfg.insts[inst].opcode().is_call()).count()
}

/// Would catch a narrow read or write of a wider field taking the wrong bytes, or a write of part of a field
/// losing the rest: the bytes are checked against what memory would hold.
#[test]
fn fields_inside_a_wider_field_are_cut_from_it_and_written_into_it() {
    let (promoted, left, func) = promoted(
        "function u0:0(i64, i8, i16) -> i32, i64, i16 system_v {
            ss0 = explicit_slot 8, align = 8
        block0(v0: i64, v1: i8, v2: i16):
            v3 = stack_addr.i32 ss0
            store notrap v0, v3
            store notrap v1, v3+3
            v4 = load.i32 notrap v3+2
            store notrap v2, v3+6
            v5 = load.i64 notrap v3
            v6 = load.i16 notrap v3+3
            return v4, v5, v6
        }",
    );
    assert_eq!((promoted.slots, left, func.sized_stack_slots.len()), (1, 0, 0));
    let out = returned(&func, &[0x8877_6655_4433_2211, 0xaa, 0xbbcc]);
    assert_eq!(out, vec![0x6655_aa33, 0xbbcc_6655_aa33_2211, 0x55aa]);
}

/// Would catch fields joined at the wrong bits when a chunk wider than them is read as a value.
#[test]
fn a_wide_read_of_narrow_fields_joins_them_in_byte_order() {
    let (promoted, left, func) = promoted(
        "function u0:0(i32, i16, i16) -> i64 system_v {
            ss0 = explicit_slot 8, align = 8
            ss1 = explicit_slot 8, align = 8
        block0(v0: i32, v1: i16, v2: i16):
            v3 = stack_addr.i32 ss0
            store notrap v0, v3
            store notrap v1, v3+4
            store notrap v2, v3+6
            v4 = load.i64 notrap v3
            v5 = stack_addr.i32 ss1
            store notrap v4, v5
            v6 = load.i64 notrap v5
            return v6
        }",
    );
    assert_eq!((promoted.slots, left), (2, 0));
    assert_eq!(returned(&func, &[0x4433_2211, 0x6655, 0x8877]), vec![0x8877_6655_4433_2211]);
}

/// Would catch a wide value cut into fields at the wrong bits.
#[test]
fn a_wide_write_over_narrow_fields_cuts_them_in_byte_order() {
    let (promoted, left, func) = promoted(
        "function u0:0(i64) -> i32, i16, i16 system_v {
            ss0 = explicit_slot 8, align = 8
            ss1 = explicit_slot 8, align = 8
        block0(v0: i64):
            v1 = stack_addr.i32 ss1
            store notrap v0, v1
            v2 = load.i64 notrap v1
            v3 = stack_addr.i32 ss0
            store notrap v2, v3
            v4 = load.i32 notrap v3
            v5 = load.i16 notrap v3+4
            v6 = load.i16 notrap v3+6
            return v4, v5, v6
        }",
    );
    assert_eq!((promoted.slots, left), (2, 0));
    assert_eq!(returned(&func, &[0x8877_6655_4433_2211]), vec![0x4433_2211, 0x6655, 0x8877]);
}

/// The case the pass exists for: an enum copied in 8-byte chunks while its tag is a byte. Would catch the copy
/// keeping either slot, or the fields coming out as shifts of a joined chunk where they are the values written.
#[test]
fn fields_copied_in_wider_chunks_between_slots_are_the_values_written() {
    let (promoted, left, func) = promoted(
        "function u0:0(i8, i32, i64) -> i8, i32, i64 system_v {
            ss0 = explicit_slot 16, align = 8
            ss1 = explicit_slot 16, align = 8
        block0(v0: i8, v1: i32, v2: i64):
            v3 = stack_addr.i32 ss0
            store notrap v0, v3
            store notrap v1, v3+4
            store notrap v2, v3+8
            v4 = load.i64 notrap v3
            v5 = load.i64 notrap v3+8
            v6 = stack_addr.i32 ss1
            store notrap v4, v6
            store notrap v5, v6+8
            v7 = load.i8 notrap v6
            v8 = load.i32 notrap v6+4
            v9 = load.i64 notrap v6+8
            return v7, v8, v9
        }",
    );
    assert_eq!((promoted.slots, left, func.sized_stack_slots.len()), (2, 0, 0));
    let entry = func.layout.entry_block().unwrap();
    assert_eq!(results(&func), func.dfg.block_params(entry));
}

/// The unsound neighbour of split fields: two fields that overlap with neither inside the other have no piece both
/// can be cut from whole.
#[test]
fn fields_that_overlap_without_one_containing_the_other_keep_the_slot() {
    let (promoted, left, _) = promoted(
        "function u0:0(i32) -> i32 system_v {
            ss0 = explicit_slot 8, align = 4
        block0(v0: i32):
            v1 = stack_addr.i32 ss0
            store notrap v0, v1
            v2 = load.i32 notrap v1+2
            return v2
        }",
    );
    assert_eq!((promoted.slots, left), (0, 2));
}

/// Promotes with only `parts` on and verifies.
fn promoted_with(text: &str, parts: Parts) -> Function {
    let mut func = parse(text);
    promote_parts(&mut func, parts, &mut Scratch::default());
    verified(&func);
    func
}

/// Would catch a struct copied out to memory through a joined chunk, the bytes between its fields not written, or
/// whole words taking a word that never arrives whole (one store of a word joined only to be stored).
#[test]
fn a_chunk_copied_to_memory_is_stored_field_by_field() {
    let (promoted, _, func) = promoted(
        "function u0:0(i32, i8, i32) system_v {
            ss0 = explicit_slot 8, align = 4
        block0(v0: i32, v1: i8, v2: i32):
            v3 = stack_addr.i32 ss0
            store notrap v1, v3
            store notrap v2, v3+4
            v4 = load.i64 notrap v3
            store notrap v4, v0
            return
        }",
    );
    assert_eq!((promoted.slots, func.sized_stack_slots.len()), (1, 0));
    let stores = vec![(types::I8, 0), (types::I8, 1), (types::I16, 2), (types::I32, 4)];
    assert_eq!(left(&func), (stores, Vec::new()));
}

/// A word that one arm writes field by field and the other takes whole from memory, then copied through a second
/// slot to memory; `read` is an instruction that may load from the second slot, and `returns` the value returned.
fn built_or_passed_on(read: &str, returns: &str) -> String {
    format!(
        "function u0:0(i32, i32, i32, i32) -> i32 system_v {{
            ss0 = explicit_slot 8, align = 8
            ss1 = explicit_slot 8, align = 8
        block0(v0: i32, v1: i32, v2: i32, v3: i32):
            v4 = stack_addr.i32 ss0
            brif v0, block1, block2
        block1:
            store notrap v2, v4
            store notrap v3, v4+4
            jump block3
        block2:
            v5 = load.i64 notrap aligned v1
            store notrap v5, v4
            jump block3
        block3:
            v6 = load.i64 notrap v4
            v7 = stack_addr.i32 ss1
            store notrap v6, v7
            v8 = load.i64 notrap v7
            store notrap v8, v1+8
            {read}
            return {returns}
        }}"
    )
}

/// Would catch a word that arrives whole on one path cut at the fields another path writes (the chunk in is then
/// two loads and the chunk out two stores, where the function had one of each), and whole words left on with the
/// switch off.
#[test]
fn a_word_that_arrives_whole_on_one_path_is_loaded_and_stored_whole() {
    let whole = promoted_with(&built_or_passed_on("", "v0"), Parts::ALL);
    assert_eq!(whole.sized_stack_slots.len(), 0);
    assert_eq!(left(&whole), (vec![(types::I64, 8)], vec![(types::I64, 0)]));

    let cut = promoted_with(&built_or_passed_on("", "v0"), Parts { words: false, ..Parts::ALL });
    assert_eq!(cut.sized_stack_slots.len(), 0);
    let halves = |offset| vec![(types::I32, offset), (types::I32, offset + 4)];
    assert_eq!(left(&cut), (halves(8), halves(0)));
}

/// Would catch a chunk copied in from a slot that stays in memory (a callee wrote its result there) not counted as
/// arriving whole: such a slot is memory to every other slot, and its chunks are the common way a word arrives.
#[test]
fn a_word_copied_in_from_a_slot_that_stays_in_memory_arrives_whole() {
    let text = "function u0:0(i32, i32, i32) system_v {
            ss0 = explicit_slot 8, align = 8
            ss1 = explicit_slot 8, align = 8
            sig0 = (i32) system_v
            fn0 = u0:1 sig0
        block0(v0: i32, v1: i32, v2: i32):
            v3 = stack_addr.i32 ss0
            v4 = stack_addr.i32 ss1
            brif v0, block1, block2
        block1:
            store notrap v1, v4
            store notrap v2, v4+4
            jump block3
        block2:
            call fn0(v3)
            v5 = load.i64 notrap v3
            store notrap v5, v4
            jump block3
        block3:
            v6 = load.i64 notrap v4
            store notrap v6, v0
            return
        }";
    let func = promoted_with(text, Parts::ALL);
    assert_eq!(func.sized_stack_slots.len(), 1);
    assert_eq!(left(&func), (vec![(types::I64, 0)], vec![(types::I64, 0)]));
}

/// Would catch whole words taking a word whose copy in another slot is read by field: the read would be a cut of a
/// word the first slot's writes were inserted into, where it is the value that reaches the join.
#[test]
fn a_word_whose_copy_in_another_slot_is_read_by_field_is_cut_at_its_fields() {
    let func = promoted_with(&built_or_passed_on("v9 = load.i32 notrap v7+4", "v9"), Parts::ALL);
    assert_eq!(func.sized_stack_slots.len(), 0);
    let join = func.layout.blocks().last().unwrap();
    assert!(func.dfg.block_params(join).contains(&results(&func)[0]));
}

/// Would catch the wide load kept beside the field loads, or a load made for bytes nothing reads.
#[test]
fn a_chunk_copied_in_from_memory_is_loaded_field_by_field() {
    let (promoted, _, func) = promoted(
        "function u0:0(i32) -> i8, i32 system_v {
            ss0 = explicit_slot 8, align = 4
        block0(v0: i32):
            v1 = load.i64 notrap aligned v0
            v2 = stack_addr.i32 ss0
            store notrap v1, v2
            v3 = load.i8 notrap v2
            v4 = load.i32 notrap v2+4
            return v3, v4
        }",
    );
    assert_eq!((promoted.slots, func.sized_stack_slots.len()), (1, 0));
    assert_eq!(left(&func), (Vec::new(), vec![(types::I8, 0), (types::I32, 4)]));
}

/// A bulk copy of a slot into another, then into memory, then out of memory again.
fn bulk_copied(count: &str, to: &str, from: &str, returns: &str) -> String {
    format!(
        "function u0:0(i32, i64, i32, i32) -> i32, i64, i32 system_v {{
            ss0 = explicit_slot 16, align = 8
            ss1 = explicit_slot 16, align = 8
            sig0 = (i32, i32, i32) -> i32 system_v
            fn0 = %Memcpy sig0
        block0(v0: i32, v1: i64, v2: i32, v20: i32):
            v3 = stack_addr.i32 ss0
            store notrap v0, v3
            store notrap v1, v3+8
            v4 = stack_addr.i32 ss1
            v5 = iconst.i32 16
            v6 = call fn0({to}, {from}, {count})
            v7 = load.i32 notrap v4
            v8 = load.i64 notrap v4+8
            return v7, v8, {returns}
        }}"
    )
}

/// Would catch a `memcpy` between two slots keeping either, or its fields not arriving as the values written.
#[test]
fn a_bulk_copy_between_slots_moves_the_fields_as_values() {
    let (promoted, left, func) = promoted(&bulk_copied("v5", "v4", "v3", "v2"));
    assert_eq!((promoted.slots, left, calls(&func), func.sized_stack_slots.len()), (2, 0, 0, 0));
    let entry = func.layout.entry_block().unwrap();
    assert_eq!(results(&func)[..2], func.dfg.block_params(entry)[..2]);
}

/// Would catch a `memcpy` between a slot and memory left as a call that pins the slot, a field stored at the
/// wrong offset, or a load made for the bytes between fields that nothing reads.
#[test]
fn a_bulk_copy_between_a_slot_and_memory_is_one_access_per_field() {
    let (out, _, func) = promoted(&bulk_copied("v5", "v2", "v3", "v2"));
    assert_eq!((out.slots, calls(&func)), (2, 0));
    assert_eq!(left(&func), (vec![(types::I32, 0), (types::I32, 4), (types::I64, 8)], Vec::new()));

    let (back, _, func) = promoted(&bulk_copied("v5", "v4", "v2", "v2"));
    assert_eq!((back.slots, calls(&func)), (2, 0));
    assert_eq!(left(&func), (Vec::new(), vec![(types::I32, 0), (types::I64, 8)]));
}

/// The unsound neighbours of a bulk copy: a count the pass cannot read, and a result something uses (the call
/// must stay, and it sees the slots).
#[test]
fn a_bulk_copy_of_unknown_length_or_with_a_used_result_keeps_its_slots() {
    let (unknown, left, func) = promoted(&bulk_copied("v20", "v4", "v3", "v2"));
    assert_eq!((unknown.slots, left, calls(&func)), (0, 4, 1));
    let (used, left, func) = promoted(&bulk_copied("v5", "v4", "v3", "v6"));
    assert_eq!((used.slots, left, calls(&func)), (0, 4, 1));
}

/// An address that reaches its load through a block parameter, as an inlined callee's returned `&mut self.field`
/// does: two blocks pass the addresses named.
fn through_a_parameter(first: &str, second: &str) -> String {
    format!(
        "function u0:0(i32, i32) -> i32 system_v {{
            ss0 = explicit_slot 8, align = 4
        block0(v0: i32, v1: i32):
            v2 = stack_addr.i32 ss0
            store notrap v1, v2+4
            brif v0, block1, block2
        block1:
            v3 = stack_addr.i32 {first}
            jump block3(v3)
        block2:
            v4 = iconst.i32 4
            v5 = iadd v2, v4
            jump block3({second})
        block3(v6: i32):
            v7 = load.i32 notrap v6
            return v7
        }}"
    )
}

/// Would catch a returned field address pinning its slot, or the parameter that carried it left behind with a
/// `stack_addr` of a slot that is gone.
#[test]
fn an_address_passed_the_same_on_every_edge_is_seen_through_its_parameter() {
    let (promoted, left, func) = promoted(&through_a_parameter("ss0+4", "v5"));
    assert_eq!((promoted.slots, left, func.sized_stack_slots.len()), (1, 0, 0));
    let join = func.layout.blocks().last().unwrap();
    let entry = func.layout.entry_block().unwrap();
    assert_eq!((func.dfg.block_params(join).len(), results(&func)[0]), (0, func.dfg.block_params(entry)[1]));
}

/// The unsound neighbour: a parameter that is one field on one edge and another on the other names no one place.
#[test]
fn a_parameter_passed_two_different_addresses_keeps_the_slot() {
    let (promoted, left, _) = promoted(&through_a_parameter("ss0+4", "v2"));
    assert_eq!((promoted.slots, left), (0, 2));
}

/// A slot whose address is stored: in another slot (a closure environment holding `&x`) or at `target`.
fn address_stored(target: &str) -> String {
    format!(
        "function u0:0(i32, i32) -> i32 system_v {{
            ss0 = explicit_slot 4, align = 4
            ss1 = explicit_slot 4, align = 4
        block0(v0: i32, v9: i32):
            v1 = stack_addr.i32 ss0
            store notrap v0, v1
            v2 = stack_addr.i32 ss1
            store notrap v1, {target}
            v3 = load.i32 notrap v2
            v4 = load.i32 notrap v3
            return v4
        }}"
    )
}

/// Would catch a slot staying in memory because its address sat in a slot that went.
#[test]
fn a_slot_whose_address_is_held_in_a_slot_that_goes_goes_in_the_next_round() {
    let (promoted, left, func) = promoted(&address_stored("v2"));
    assert_eq!((promoted.slots, left, func.sized_stack_slots.len()), (2, 0, 0));
    let entry = func.layout.entry_block().unwrap();
    assert_eq!(results(&func)[0], func.dfg.block_params(entry)[0]);
}

/// The unsound neighbour: an address stored to memory outside the frame can be read back by anyone.
#[test]
fn a_slot_whose_address_is_stored_to_memory_stays() {
    let (promoted, _, func) = promoted(&address_stored("v9"));
    assert_eq!((promoted.slots, func.sized_stack_slots.len()), (1, 1));
}

/// An array element at a constant index, written as cg_clif writes it: the index times the element's size.
const CONSTANT_INDEX: &str = "function u0:0(i64) -> i64 system_v {
        ss0 = explicit_slot 16, align = 8
    block0(v0: i64):
        v1 = stack_addr.i32 ss0
        v2 = iconst.i32 1
        v3 = iconst.i32 8
        v4 = imul v2, v3
        v5 = iadd v1, v4
        store notrap v0, v5
        v6 = load.i64 notrap v5
        return v6
    }";

/// Would catch an element at a constant index pinning its array: cg_clif writes the index as a multiplication.
#[test]
fn a_constant_index_times_a_size_is_a_field_address() {
    let (promoted, left, _) = promoted(CONSTANT_INDEX);
    assert_eq!((promoted.slots, left), (1, 0));
}

/// A byte read out of the middle of a wider field: the smallest case of fields that overlap.
const FIELD_IN_A_FIELD: &str = "function u0:0(i64) -> i8 system_v {
        ss0 = explicit_slot 8, align = 8
    block0(v0: i64):
        v1 = stack_addr.i32 ss0
        store notrap v0, v1
        v2 = load.i8 notrap v1+3
        return v2
    }";

/// Eight bytes copied from the middle of one slot to the middle of another, across the boundary of two fields.
/// As a field the chunk would overlap both without lying in either, so only as moved bytes can its slot go.
const STRADDLING_CHUNK: &str = "function u0:0(i64, i64) -> i32, i32 system_v {
        ss0 = explicit_slot 16, align = 8
        ss1 = explicit_slot 16, align = 8
    block0(v0: i64, v1: i64):
        v2 = stack_addr.i32 ss0
        store notrap v0, v2
        store notrap v1, v2+8
        v3 = load.i64 notrap v2+4
        v4 = stack_addr.i32 ss1
        store notrap v3, v4+4
        v5 = load.i32 notrap v4+4
        v6 = load.i32 notrap v4+8
        return v5, v6
    }";

/// Would catch the straddling chunk joined or cut at the wrong bits: the halves are checked against what memory
/// would hold.
#[test]
fn a_chunk_across_two_fields_moves_the_half_of_each_it_covers() {
    let (promoted, left, func) = promoted(STRADDLING_CHUNK);
    assert_eq!((promoted.slots, left, func.sized_stack_slots.len()), (2, 0, 0));
    assert_eq!(returned(&func, &[0x4444_3333_2222_1111, 0x8888_7777_6666_5555]), vec![0x4444_3333, 0x6666_5555]);
}

/// No part on: the pass as it was before fields were split.
const NO_PARTS: Parts = Parts {
    split: false,
    chunks: false,
    bulk: false,
    carried: false,
    index: false,
    rounds: false,
    words: false,
    diverging: false,
    diverging_cold: false,
};

/// For each part, by name: the function only that part takes, the slots of it that go with every part on, and
/// those that go without the part.
fn part_cases() -> [(&'static str, String, usize, usize); 6] {
    [
        ("split", FIELD_IN_A_FIELD.to_owned(), 1, 0),
        ("chunks", STRADDLING_CHUNK.to_owned(), 2, 1),
        ("bulk", bulk_copied("v5", "v4", "v3", "v2"), 2, 0),
        ("carried", through_a_parameter("ss0+4", "v5"), 1, 0),
        ("index", CONSTANT_INDEX.to_owned(), 1, 0),
        ("rounds", address_stored("v2"), 2, 1),
    ]
}

/// Promotes with only `parts` on and verifies; returns how many slots went.
fn slots_gone(text: &str, parts: Parts) -> usize {
    let mut func = parse(text);
    let promoted = promote_parts(&mut func, parts, &mut Scratch::default());
    verified(&func);
    promoted.slots
}

/// Would catch a switch that leaves its part running, or that turns another part off with it: the table of what
/// each part earns, and the bisection of a wrong output, would then blame the wrong part. Whole words has no case of
/// its own: it chooses a cutting, so with it off every case's slots go as with every part on.
#[test]
fn a_part_that_is_off_keeps_its_own_slots_and_no_other_parts() {
    let off_alone = [
        ("split", Parts { split: false, ..Parts::ALL }),
        ("chunks", Parts { chunks: false, ..Parts::ALL }),
        ("bulk", Parts { bulk: false, ..Parts::ALL }),
        ("carried", Parts { carried: false, ..Parts::ALL }),
        ("index", Parts { index: false, ..Parts::ALL }),
        ("rounds", Parts { rounds: false, ..Parts::ALL }),
        ("words", Parts { words: false, ..Parts::ALL }),
    ];
    for (off, parts) in off_alone {
        for (part, text, with_all, without) in part_cases() {
            let expected = if part == off {
                without
            } else {
                with_all
            };
            assert_eq!(slots_gone(&text, parts), expected, "the case of `{part}` with `{off}` off");
        }
    }
}

/// Would catch the pass with every part off taking a slot the pass before the round left, or leaving one it took:
/// "every part off" is the baseline the parts are scored against, and the state a wrong output falls back to.
#[test]
fn with_every_part_off_the_pass_takes_what_it_took_before_fields_were_split() {
    // Of the parts' own cases the pass took one slot before: the slot that held another slot's address.
    let went_before = [0, 0, 0, 0, 0, 1];
    for ((part, text, _, _), went) in part_cases().into_iter().zip(went_before) {
        assert_eq!(slots_gone(&text, NO_PARTS), went, "the case of `{part}`");
    }

    let fields_at_their_own_offsets = "function u0:0(i32, i64) -> i32, i64 system_v {
            ss0 = explicit_slot 16, align = 8
        block0(v0: i32, v1: i64):
            v2 = stack_addr.i32 ss0
            v3 = iconst.i32 8
            v4 = iadd v2, v3
            store notrap v0, v2
            store notrap v1, v4
            v5 = load.i32 notrap v2
            v6 = load.i64 notrap v2+8
            return v5, v6
        }";
    assert_eq!(slots_gone(fields_at_their_own_offsets, NO_PARTS), 1);
}

/// Would catch a float read back as an integer keeping the slot, or losing its bits.
#[test]
fn a_float_read_as_an_integer_is_its_bits() {
    let (promoted, left, func) = promoted(
        "function u0:0(f32) -> i32 system_v {
            ss0 = explicit_slot 4, align = 4
        block0(v0: f32):
            v1 = stack_addr.i32 ss0
            store notrap v0, v1
            v2 = load.i32 notrap v1
            return v2
        }",
    );
    assert_eq!((promoted.slots, left), (1, 0));
    let entry = func.layout.entry_block().unwrap();
    assert_eq!(uncast(&func, results(&func)[0]), func.dfg.block_params(entry)[0]);
}

/// Would catch a call counted when another call or a stored address also holds the slot, or accesses miscounted.
#[test]
fn only_a_call_that_alone_holds_a_slot_is_counted_as_pinning_it() {
    let func = parse(
        "function u0:0(i32) -> i32 system_v {
            ss0 = explicit_slot 4, align = 4
            ss1 = explicit_slot 4, align = 4
            sig0 = (i32) system_v
            fn0 = colocated u0:1 sig0
        block0(v0: i32):
            v1 = stack_addr.i32 ss0
            store notrap v0, v1
            call fn0(v1)
            v2 = load.i32 notrap v1
            v3 = stack_addr.i32 ss1
            store notrap v0, v3
            call fn0(v3)
            call fn0(v3)
            return v2
        }",
    );
    let pinned = pinned_by_calls(&func);
    assert_eq!(pinned.values().copied().collect::<Vec<_>>(), vec![2]);
}

/// Would catch the report blaming the wrong instruction for a slot that stays, or calling a slot kept that the
/// pass takes: the next rule is chosen from these reasons.
#[test]
fn the_report_names_what_keeps_each_slot_and_the_slot_that_goes() {
    let func = parse(
        "function u0:0(i32) -> i32 system_v {
            ss0 = explicit_slot 8, align = 4
            ss1 = explicit_slot 8, align = 4
            ss2 = explicit_slot 8, align = 4
            ss3 = explicit_slot 4, align = 4
            sig0 = (i32) system_v
            fn0 = u0:7 sig0
        block0(v0: i32):
            v1 = stack_addr.i32 ss0
            call fn0(v1)
            v2 = stack_addr.i32 ss1
            store notrap v2, v0
            v3 = stack_addr.i32 ss2
            v4 = iadd v3, v0
            v5 = load.i32 notrap v4
            v6 = stack_addr.i32 ss3
            store notrap v5, v6
            v7 = load.i32 notrap v6
            return v7
        }",
    );

    let kept: Vec<Kept> = left_in_memory(&func, Parts::ALL).into_iter().map(|left| left.kept).collect();

    let called = Reason::Call { callee: Callee::User { namespace: 0, index: 7 }, unwinding: false };
    assert_eq!(
        kept,
        [
            Kept::By(vec![called]),
            Kept::By(vec![Reason::Stored { into_frame: false }]),
            Kept::By(vec![Reason::Operand(Opcode::Iadd)]),
            Kept::No { pieces: 1 },
        ]
    );
}

const ASSERTED: &str = "function u0:0(i32, i32) -> i32 system_v {
        ss0 = explicit_slot 8, align = 4
        sig0 = (i32) system_v
        fn0 = u0:1 sig0
    block0(v0: i32, v1: i32):
        v2 = stack_addr.i32 ss0
        store notrap v0, v2
        store notrap v1, v2+4
        v3 = load.i32 notrap v2
        brif v1, block1, block2
    block1:
        return v3
    block2 cold:
        v4 = stack_addr.i32 ss0
        CALL
    }";

/// Would catch the slot of an `assert_eq!` or an `unwrap` left in memory on the path that does not panic, or the
/// callee handed bytes other than the slot's.
#[test]
fn a_slot_only_a_call_that_never_returns_takes_is_copied_for_the_call_and_goes() {
    let text = ASSERTED.replace("CALL", "call fn0(v4)\n        trap user1");
    let (_, left, func) = promoted(&text);
    assert_eq!((left, func.sized_stack_slots.len()), (2, 1));

    let cold = func.layout.blocks().last().unwrap();
    let stores: Vec<Inst> =
        func.layout.block_insts(cold).filter(|&inst| func.dfg.insts[inst].opcode().can_store()).collect();
    let stored: Vec<Value> = stores.iter().map(|&inst| func.dfg.resolve_aliases(func.dfg.inst_args(inst)[0])).collect();
    let entry = func.layout.entry_block().unwrap();
    assert_eq!(stored, func.dfg.block_params(entry));
}

/// The unsound neighbours: a call that returns may be followed by a read of what the callee wrote, and the
/// exception edge of a `try_call` runs this function's cleanup. Both keep the slot.
#[test]
fn a_call_that_returns_keeps_the_slot_it_takes() {
    let text = ASSERTED.replace("CALL", "call fn0(v4)\n        v5 = load.i32 notrap v4\n        return v5");
    let (promoted, _, func) = promoted(&text);
    assert_eq!((promoted.slots, func.sized_stack_slots.len()), (0, 1));
}

/// A slot whose address is also stored outside the frame is reachable by whoever reads that memory.
#[test]
fn a_slot_whose_address_is_also_stored_is_not_copied_for_a_call_that_never_returns() {
    let text = ASSERTED
        .replace("v3 = load.i32 notrap v2", "store notrap v2, v0\n        v3 = load.i32 notrap v2")
        .replace("CALL", "call fn0(v4)\n        trap user1");
    let (promoted, _, func) = promoted(&text);
    assert_eq!((promoted.slots, func.sized_stack_slots.len()), (0, 1));
}

/// Would catch the argument of a `panic!`, built and passed in the one block that panics, copied there for nothing.
#[test]
fn a_slot_touched_only_in_the_block_that_panics_is_left_alone() {
    let text = "function u0:0(i32, i32) -> i32 system_v {
        ss0 = explicit_slot 8, align = 4
        sig0 = (i32) system_v
        fn0 = u0:1 sig0
    block0(v0: i32, v1: i32):
        brif v1, block1, block2
    block1:
        return v0
    block2 cold:
        v4 = stack_addr.i32 ss0
        store notrap v0, v4
        store notrap v1, v4+4
        call fn0(v4)
        trap user1
    }";
    let func = promoted_with(text, Parts { diverging_cold: false, ..Parts::ALL });
    assert_eq!((func.sized_stack_slots.len(), memory_accesses(&func)), (1, 2));

    // With the cold slots on it is copied for the call, and the slot itself goes.
    let (promoted, _, _) = promoted(text);
    assert_eq!(promoted.slots, 1);
}

#[test]
fn with_never_returning_calls_off_the_slot_stays() {
    let text = ASSERTED.replace("CALL", "call fn0(v4)\n        trap user1");
    let func = promoted_with(&text, Parts { diverging: false, ..Parts::ALL });
    assert_eq!((memory_accesses(&func), func.sized_stack_slots.len()), (3, 1));
}
