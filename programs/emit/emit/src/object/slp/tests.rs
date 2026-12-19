use super::*;
use cranelift_codegen::ir::{MemFlagsData, types};
use cranelift_codegen::settings::{self, Flags};
use std::collections::BTreeMap;

const ALL: Parts = Parts { constants: true, copies: true, split: true, joined: true };
const NONE: Parts = Parts { constants: false, copies: false, split: false, joined: false };

/// The bytes of memory a test function runs on: each holds its own place plus one, so that no two runs of bytes
/// are alike and none is the zero a missing store would leave.
const MEMORY_BYTES: usize = 160;

fn parse(text: &str) -> Function {
    cranelift_reader::parse_functions(text).unwrap().pop().unwrap()
}

/// A function of two addresses, `v0` and `v1`, whose one block is `body` and a `return`.
fn of_two_addresses(body: &str) -> Function {
    parse(&format!(
        "function u0:0(i32, i32) system_v {{
            sig0 = () system_v
            fn0 = u0:1 sig0
        block0(v0: i32, v1: i32):
            {body}
            return
        }}"
    ))
}

fn merged(func: &Function, parts: Parts) -> (Function, Merged) {
    let mut after = func.clone();
    let found = find(&after, parts);
    let merged = write(&mut after, &found);
    cranelift_codegen::verify_function(&after, &Flags::new(settings::builder())).unwrap();
    (after, merged)
}

fn accesses(func: &Function, opcode: Opcode) -> Vec<(Type, MemFlagsData, i32)> {
    let insts = func.layout.blocks().flat_map(|block| func.layout.block_insts(block));
    insts
        .filter_map(|inst| match func.dfg.insts[inst] {
            InstructionData::Store { opcode: found, args, flags, offset } if found == opcode => {
                Some((func.dfg.value_type(args[0]), func.dfg.mem_flags[flags], i32::from(offset)))
            }
            InstructionData::Load { opcode: found, flags, offset, .. } if found == opcode => {
                Some((func.dfg.value_type(func.dfg.first_result(inst)), func.dfg.mem_flags[flags], i32::from(offset)))
            }
            _ => None,
        })
        .collect()
}

fn stores(func: &Function) -> Vec<(Type, i32)> {
    accesses(func, Opcode::Store).into_iter().map(|(ty, _, offset)| (ty, offset)).collect()
}

fn loads(func: &Function) -> Vec<(Type, i32)> {
    accesses(func, Opcode::Load).into_iter().map(|(ty, _, offset)| (ty, offset)).collect()
}

/// The memory the function's one block leaves, started from [`MEMORY_BYTES`] bytes that each hold their place
/// plus one, with the function's two parameters the addresses `first` and `second`. It runs constants, sums,
/// shifts, extensions by zeros, reductions, `bor`, and little-endian loads and stores; a call and a division
/// leave memory as it is.
fn memory_after(func: &Function, first: u64, second: u64) -> Vec<u8> {
    let mut memory: Vec<u8> = (1..=MEMORY_BYTES).map(|place| place as u8).collect();
    let mut values: BTreeMap<Value, u64> = BTreeMap::new();
    let block = func.layout.entry_block().unwrap();
    for (&parameter, address) in func.dfg.block_params(block).iter().zip([first, second]) {
        values.insert(parameter, address);
    }
    let get = |values: &BTreeMap<Value, u64>, value: Value| values[&func.dfg.resolve_aliases(value)];
    let place = |address: u64, offset: i32| (address as i64 + i64::from(offset)) as usize;
    for inst in func.layout.block_insts(block) {
        let computed = match func.dfg.insts[inst] {
            InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } => imm.bits().cast_unsigned(),
            InstructionData::Binary { opcode, args } => {
                let (left, right) = (get(&values, args[0]), get(&values, args[1]));
                match opcode {
                    Opcode::Iadd => left.wrapping_add(right),
                    Opcode::Bor => left | right,
                    Opcode::Ishl => left << right,
                    Opcode::Ushr => left >> right,
                    Opcode::Udiv => continue,
                    other => panic!("the test memory does not run {other}"),
                }
            }
            InstructionData::Unary { opcode: Opcode::Uextend | Opcode::Ireduce, arg } => get(&values, arg),
            InstructionData::Load { opcode: Opcode::Load, arg, offset, .. } => {
                let from = place(get(&values, arg), i32::from(offset));
                let bytes = func.dfg.value_type(func.dfg.first_result(inst)).bytes() as usize;
                (0..bytes).fold(0, |bits, at| bits | u64::from(memory[from + at]) << (8 * at))
            }
            InstructionData::Store { opcode: Opcode::Store, args, offset, .. } => {
                let bits = get(&values, args[0]);
                let to = place(get(&values, args[1]), i32::from(offset));
                for at in 0..func.dfg.value_type(args[0]).bytes() as usize {
                    memory[to + at] = (bits >> (8 * at)) as u8;
                }
                continue;
            }
            InstructionData::Call { .. } | InstructionData::MultiAry { opcode: Opcode::Return, .. } => continue,
            other => panic!("the test memory does not run {other:?}"),
        };
        let result = func.dfg.first_result(inst);
        let kept = u64::MAX >> (u64::BITS - func.dfg.value_type(result).bits());
        values.insert(result, computed & kept);
    }
    memory
}

/// Rewrites `body` and checks that memory is left as before, wherever the two addresses lie: apart, the same,
/// and overlapping by every distance up to twelve bytes either way.
fn rewritten(body: &str, parts: Parts) -> (Function, Merged) {
    let before = of_two_addresses(body);
    let (after, merged) = self::merged(&before, parts);
    for (first, second) in (4..=28).map(|second| (16, second)).chain([(16, 60), (60, 16)]) {
        assert_eq!(
            memory_after(&after, first, second),
            memory_after(&before, first, second),
            "addresses {first} and {second}"
        );
    }
    (after, merged)
}

#[test]
fn two_bytes_are_one_store_with_the_first_byte_lowest() {
    let (after, merged) = rewritten(
        "v2 = iconst.i8 0x12
         v3 = iconst.i8 -2
         store v2, v0
         store v3, v0+1",
        ALL,
    );
    assert_eq!(merged, Merged { constant_runs: 1, stores: 1, ..Merged::default() });
    assert_eq!(stores(&after), [(types::I16, 0)]);
}

#[test]
fn four_bytes_of_mixed_widths_are_one_store() {
    let (after, merged) = rewritten(
        "v2 = iconst.i8 0x11
         v3 = iconst.i16 0x3322
         v4 = iconst.i8 0x44
         store v2, v0+8
         store v3, v0+9
         store v4, v0+11",
        ALL,
    );
    assert_eq!(merged.stores, 2);
    assert_eq!(stores(&after), [(types::I32, 8)]);
}

#[test]
fn eight_bytes_are_one_store_whatever_order_they_were_stored_in() {
    let (after, merged) = rewritten(
        "v2 = iconst.i32 0x8765_4321
         v3 = iconst.i16 0x0bca
         v4 = iconst.i8 0x7f
         v5 = iconst.i8 0x80
         store v5, v0+7
         store v3, v0+4
         store v2, v0
         store v4, v0+6",
        ALL,
    );
    assert_eq!(merged.stores, 3);
    assert_eq!(stores(&after), [(types::I64, 0)]);
}

#[test]
fn sixteen_bytes_are_two_stores() {
    let (after, merged) = rewritten(
        "v2 = iconst.i32 1
         v3 = iconst.i32 -1
         v4 = iconst.i32 0x7fff_ffff
         v5 = iconst.i32 0
         store v2, v0+4
         store v3, v0+8
         store v4, v0+12
         store v5, v0+16",
        ALL,
    );
    assert_eq!(merged.stores, 2);
    assert_eq!(stores(&after), [(types::I64, 4), (types::I64, 12)]);
}

#[test]
fn twelve_bytes_are_a_wide_store_and_the_rest() {
    let (after, _) = rewritten(
        "v2 = iconst.i32 0
         v3 = iconst.i32 4
         store v2, v0
         store v3, v0+4
         store v2, v0+8",
        ALL,
    );
    assert_eq!(stores(&after), [(types::I64, 0), (types::I32, 8)]);
}

#[test]
fn a_run_that_would_be_as_many_stores_is_left() {
    let (after, merged) = rewritten(
        "v2 = iconst.i32 5
         v3 = iconst.i64 6
         store v2, v0
         store v3, v0+4",
        ALL,
    );
    assert_eq!(merged, Merged::default());
    assert_eq!(stores(&after), [(types::I32, 0), (types::I64, 4)]);
}

#[test]
fn bytes_that_are_not_adjacent_are_two_runs() {
    let (after, _) = rewritten(
        "v2 = iconst.i8 7
         store v2, v0
         store v2, v0+1
         store v2, v0+3
         store v2, v0+4",
        ALL,
    );
    assert_eq!(stores(&after), [(types::I16, 0), (types::I16, 3)]);
}

#[test]
fn an_address_written_as_a_sum_is_followed_to_its_base() {
    let (after, merged) = rewritten(
        "v2 = iconst.i32 0x0102_0304
         v3 = iconst.i32 -4
         v4 = iadd v0, v3
         store v2, v4
         store v2, v0",
        ALL,
    );
    assert_eq!(merged.stores, 1);
    assert_eq!(stores(&after), [(types::I64, 0)]);
}

#[test]
fn a_store_through_another_address_between_ends_the_run() {
    let body = "v2 = iconst.i8 7
         v3 = iconst.i8 9
         store v2, v0
         store v3, v1
         store v2, v0+1";
    let (after, merged) = rewritten(body, ALL);
    assert_eq!(merged, Merged::default());
    assert_eq!(stores(&after).len(), 3);
}

#[test]
fn a_store_of_the_same_base_elsewhere_between_does_not_end_the_run() {
    let (after, merged) = rewritten(
        "v2 = iconst.i8 7
         v3 = iconst.i32 9
         v4 = iadd v0, v3
         store v2, v0
         store v4, v0+4
         store v2, v0+1",
        ALL,
    );
    assert_eq!(merged.stores, 1);
    assert_eq!(stores(&after), [(types::I32, 4), (types::I16, 0)]);
}

#[test]
fn a_store_over_a_waiting_one_is_written_after_it() {
    let (after, _) = rewritten(
        "v2 = iconst.i16 0x1111
         v3 = iconst.i16 0x2222
         v4 = iconst.i16 0x3333
         store v2, v0
         store v3, v0+2
         store v4, v0+1
         store v2, v0+3",
        ALL,
    );
    assert_eq!(stores(&after), [(types::I32, 0), (types::I32, 1)]);
}

#[test]
fn a_call_between_ends_the_run() {
    let (after, merged) = rewritten(
        "v2 = iconst.i8 7
         store v2, v0
         call fn0()
         store v2, v0+1",
        ALL,
    );
    assert_eq!(merged, Merged::default());
    assert_eq!(stores(&after).len(), 2);
}

#[test]
fn an_instruction_that_may_trap_between_ends_the_run() {
    let (after, merged) = rewritten(
        "v2 = iconst.i8 7
         store v2, v0
         v3 = udiv v0, v1
         store v2, v0+1",
        ALL,
    );
    assert_eq!(merged, Merged::default());
    assert_eq!(stores(&after).len(), 2);
}

#[test]
fn a_load_that_may_read_a_waiting_store_ends_the_run() {
    let (after, merged) = rewritten(
        "v2 = iconst.i8 7
         store v2, v0
         v3 = load.i32 v1
         store v2, v0+1
         store v3, v0+8",
        ALL,
    );
    assert_eq!(merged, Merged::default());
    assert_eq!(stores(&after).len(), 3);
}

#[test]
fn a_load_of_other_bytes_of_the_base_does_not_end_the_run() {
    let (after, merged) = rewritten(
        "v2 = iconst.i8 7
         store v2, v0
         v3 = load.i32 v0+2
         store v2, v0+1
         store v3, v0+8",
        ALL,
    );
    assert_eq!(merged.stores, 1);
    assert_eq!(stores(&after), [(types::I16, 0), (types::I32, 8)]);
}

#[test]
fn a_run_ends_with_its_block() {
    let func = parse(
        "function u0:0(i32) system_v {
        block0(v0: i32):
            v1 = iconst.i8 7
            store v1, v0
            jump block1
        block1:
            store.i8 v1, v0+1
            return
        }",
    );
    assert_eq!(merged(&func, ALL).1, Merged::default());
}

#[test]
fn a_wide_store_may_trap_only_as_its_parts_might_and_claims_no_alignment() {
    let flags = |body: &str| {
        let (after, _) = rewritten(body, ALL);
        accesses(&after, Opcode::Store).into_iter().map(|(_, flags, _)| flags).collect::<Vec<_>>()
    };
    let constants = "v2 = iconst.i32 7";
    let trusted = flags(&format!("{constants}\n store notrap aligned v2, v0\n store notrap aligned v2, v0+4"));
    assert_eq!(trusted, [MemFlagsData::new().with_notrap()]);
    let plain = flags(&format!("{constants}\n store v2, v0\n store v2, v0+4"));
    assert_eq!(plain, [MemFlagsData::new()]);
    // One part that may trap and one that may not name two trap codes: the run is left.
    let mixed = flags(&format!("{constants}\n store notrap v2, v0\n store v2, v0+4"));
    assert_eq!(mixed.len(), 2);
}

#[test]
fn a_big_endian_store_is_no_part_of_a_run() {
    let (after, merged) = merged(
        &of_two_addresses(
            "v2 = iconst.i16 7
             store big v2, v0
             store big v2, v0+2",
        ),
        ALL,
    );
    assert_eq!(merged, Merged::default());
    assert_eq!(stores(&after).len(), 2);
}

#[test]
fn loads_stored_side_by_side_are_one_wide_copy() {
    let (after, merged) = rewritten(
        "v2 = load.i32 v1
         v3 = load.i32 v1+4
         store v2, v0
         store v3, v0+4",
        ALL,
    );
    assert_eq!(merged, Merged { copy_runs: 1, stores: 1, ..Merged::default() });
    assert_eq!(loads(&after), [(types::I64, 0)]);
    assert_eq!(stores(&after), [(types::I64, 0)]);
}

#[test]
fn a_copy_within_one_base_that_overlaps_itself_loads_everything_first() {
    let (after, merged) = rewritten(
        "v2 = load.i16 v0
         v3 = load.i16 v0+2
         v4 = load.i32 v0+4
         store v2, v0+3
         store v3, v0+5
         store v4, v0+7",
        ALL,
    );
    assert_eq!(merged.stores, 2);
    assert_eq!(loads(&after), [(types::I64, 0)]);
    assert_eq!(stores(&after), [(types::I64, 3)]);
}

#[test]
fn a_copy_of_twelve_bytes_is_cut_the_same_on_both_sides() {
    let (after, _) = rewritten(
        "v2 = load.i32 v1+8
         v3 = load.i32 v1+12
         v4 = load.i32 v1+16
         store v2, v0
         store v3, v0+4
         store v4, v0+8",
        ALL,
    );
    assert_eq!(loads(&after), [(types::I64, 8), (types::I32, 16)]);
    assert_eq!(stores(&after), [(types::I64, 0), (types::I32, 8)]);
}

#[test]
fn a_copy_stored_between_its_loads_is_left_when_the_sides_may_overlap() {
    let body = "v2 = load.i32 v1
         store v2, v0
         v3 = load.i32 v1+4
         store v3, v0+4";
    let (after, merged) = rewritten(body, ALL);
    assert_eq!(merged, Merged::default());
    assert_eq!(loads(&after).len(), 2);
}

#[test]
fn a_copy_stored_between_its_loads_is_joined_when_the_sides_are_apart() {
    let (after, merged) = rewritten(
        "v2 = load.i32 v0+16
         store v2, v0
         v3 = load.i32 v0+20
         store v3, v0+4",
        ALL,
    );
    assert_eq!(merged.copy_runs, 1);
    assert_eq!(loads(&after), [(types::I64, 16)]);
    assert_eq!(stores(&after), [(types::I64, 0)]);
}

#[test]
fn a_copy_stored_between_its_loads_is_left_when_a_store_writes_what_a_load_read() {
    let (after, merged) = rewritten(
        "v2 = load.i32 v0
         store v2, v0+4
         v3 = load.i32 v0+4
         store v3, v0+8",
        ALL,
    );
    assert_eq!(merged, Merged::default());
    assert_eq!(loads(&after).len(), 2);
}

#[test]
fn a_store_between_the_loads_that_may_write_what_they_read_keeps_them_apart() {
    let (after, merged) = rewritten(
        "v2 = load.i32 v1
         v4 = iadd v0, v1
         store v4, v0+32
         v3 = load.i32 v1+4
         store v2, v0
         store v3, v0+4",
        ALL,
    );
    assert_eq!(merged, Merged::default());
    assert_eq!(loads(&after).len(), 2);
}

#[test]
fn a_call_between_the_loads_keeps_them_apart() {
    let (after, merged) = rewritten(
        "v2 = load.i32 v1
         call fn0()
         v3 = load.i32 v1+4
         store v2, v0
         store v3, v0+4",
        ALL,
    );
    assert_eq!(merged, Merged::default());
    assert_eq!(loads(&after).len(), 2);
}

#[test]
fn a_load_with_another_use_is_no_copy() {
    let (after, merged) = rewritten(
        "v2 = load.i32 v1
         v3 = load.i32 v1+4
         store v2, v0
         store v3, v0+4
         store v3, v0+16",
        ALL,
    );
    assert_eq!(merged, Merged::default());
    assert_eq!(loads(&after).len(), 2);
}

#[test]
fn loads_that_are_not_adjacent_in_the_order_stored_are_no_copy() {
    let (after, merged) = rewritten(
        "v2 = load.i32 v1+4
         v3 = load.i32 v1
         store v2, v0
         store v3, v0+4",
        ALL,
    );
    assert_eq!(merged, Merged::default());
    assert_eq!(stores(&after).len(), 2);
}

#[test]
fn constants_and_copies_side_by_side_are_runs_of_their_own() {
    let (after, merged) = rewritten(
        "v2 = load.i16 v1
         v3 = load.i16 v1+2
         v4 = iconst.i16 0x0605
         store v4, v0
         store v4, v0+2
         store v2, v0+4
         store v3, v0+6",
        ALL,
    );
    assert_eq!(merged, Merged { constant_runs: 1, copy_runs: 1, stores: 2, ..Merged::default() });
    assert_eq!(stores(&after), [(types::I32, 0), (types::I32, 4)]);
}

#[test]
fn each_part_is_left_when_it_is_off() {
    let body = "v2 = load.i16 v1
         v3 = load.i16 v1+2
         v4 = iconst.i16 0x0605
         store v4, v0
         store v4, v0+2
         store v2, v0+4
         store v3, v0+6";
    let (_, constants) = rewritten(body, Parts { constants: true, ..NONE });
    assert_eq!(constants, Merged { constant_runs: 1, stores: 1, ..Merged::default() });
    let (_, copies) = rewritten(body, Parts { copies: true, ..NONE });
    assert_eq!(copies, Merged { copy_runs: 1, stores: 1, ..Merged::default() });
    let func = of_two_addresses(body);
    assert!(find(&func, NONE).is_empty());
}

#[test]
fn a_wide_load_may_trap_only_as_its_parts_might() {
    let (after, _) = rewritten(
        "v2 = load.i32 notrap aligned v1
         v3 = load.i32 notrap aligned v1+4
         store v2, v0
         store v3, v0+4",
        ALL,
    );
    let flags: Vec<MemFlagsData> = accesses(&after, Opcode::Load).into_iter().map(|(_, flags, _)| flags).collect();
    assert_eq!(flags, [MemFlagsData::new().with_notrap()]);
}

#[test]
fn loads_stored_to_two_places_are_loaded_wide_once() {
    let (after, merged) = rewritten(
        "v2 = load.i32 v1
         v3 = load.i32 v1+4
         store v2, v0
         store v3, v0+4
         store v2, v0+20
         store v3, v0+24",
        ALL,
    );
    assert_eq!(merged, Merged { copy_runs: 2, stores: 2, ..Merged::default() });
    assert_eq!(loads(&after), [(types::I64, 0)]);
    assert_eq!(stores(&after), [(types::I64, 0), (types::I64, 20)]);
}

#[test]
fn loads_stored_to_two_places_and_used_elsewhere_are_left_in_both() {
    let (after, merged) = rewritten(
        "v2 = load.i32 v1
         v3 = load.i32 v1+4
         store v2, v0
         store v3, v0+4
         store v2, v0+20
         store v3, v0+24
         v4 = iadd v3, v3
         store v4, v0+16",
        ALL,
    );
    assert_eq!(merged, Merged::default());
    assert_eq!(loads(&after).len(), 2);
}

/// The `i64` at the second address, then `rest`.
fn with_a_word(rest: &str) -> String {
    format!("v2 = load.i64 v1\n v9 = iconst.i64 32\n v8 = iconst.i64 16\n {rest}")
}

#[test]
fn the_halves_of_a_value_stored_side_by_side_are_the_value_stored() {
    let (after, merged) = rewritten(
        &with_a_word(
            "v3 = ireduce.i32 v2
             v4 = ushr v2, v9
             v5 = ireduce.i32 v4
             store v5, v0+12
             store v3, v0+8",
        ),
        ALL,
    );
    assert_eq!(merged, Merged { split_runs: 1, stores: 1, ..Merged::default() });
    assert_eq!(stores(&after), [(types::I64, 8)]);
}

#[test]
fn the_quarters_of_a_value_are_the_value_stored() {
    let (after, merged) = rewritten(
        &with_a_word(
            "v3 = ireduce.i16 v2
             v4 = ushr v2, v8
             v5 = ireduce.i16 v4
             v6 = ushr v2, v9
             v7 = ireduce.i32 v6
             store v3, v0
             store v5, v0+2
             store v7, v0+4",
        ),
        ALL,
    );
    assert_eq!(merged.stores, 2);
    assert_eq!(stores(&after), [(types::I64, 0)]);
}

#[test]
fn halves_stored_the_other_way_round_are_left() {
    let (after, merged) = rewritten(
        &with_a_word(
            "v3 = ireduce.i32 v2
             v4 = ushr v2, v9
             v5 = ireduce.i32 v4
             store v5, v0+8
             store v3, v0+12",
        ),
        ALL,
    );
    assert_eq!(merged, Merged::default());
    assert_eq!(stores(&after).len(), 2);
}

#[test]
fn parts_that_are_not_the_whole_value_are_left() {
    let (after, merged) = rewritten(
        &with_a_word(
            "v3 = ireduce.i16 v2
             v4 = ushr v2, v8
             v5 = ireduce.i16 v4
             store v3, v0
             store v5, v0+2",
        ),
        ALL,
    );
    assert_eq!(merged, Merged::default());
    assert_eq!(stores(&after).len(), 2);
}

#[test]
fn a_shift_that_is_not_of_whole_bytes_is_no_part() {
    let (after, merged) = rewritten(
        &with_a_word(
            "v3 = ireduce.i32 v2
             v7 = iconst.i64 31
             v4 = ushr v2, v7
             v5 = ireduce.i32 v4
             store v3, v0+8
             store v5, v0+12",
        ),
        ALL,
    );
    assert_eq!(merged, Merged::default());
    assert_eq!(stores(&after).len(), 2);
}

/// Two loads joined into `v7`, an `i64` stored at the first address: `low` and `high` are the loads, the high
/// one shifted up by `shift` bits, and `between` stands between them.
fn joining(low: &str, high: &str, shift: u32, between: &str) -> String {
    format!(
        "v2 = {low}
         {between}
         v3 = {high}
         v4 = uextend.i64 v2
         v5 = uextend.i64 v3
         v6 = ishl_imm v5, {shift}
         v7 = bor v4, v6
         store v7, v0"
    )
}

/// As [`rewritten`], for a body the reader writes with `ishl_imm`: the shift by a constant the pass reads is
/// the legalised one.
fn rewritten_joining(body: &str) -> (Function, Merged) {
    let legal = body.replace("ishl_imm v5, ", "ishl v5, v90 ;");
    let shift = body.split("ishl_imm v5, ").nth(1).unwrap().split_whitespace().next().unwrap();
    rewritten(&format!("v90 = iconst.i64 {shift}\n {legal}"), ALL)
}

#[test]
fn two_adjacent_loads_joined_by_a_shift_are_one_load() {
    let (after, merged) = rewritten_joining(&joining("load.i32 v1+4", "load.i32 v1+8", 32, ""));
    assert_eq!(merged, Merged { joined_loads: 1, ..Merged::default() });
    assert_eq!(loads(&after), [(types::I64, 4)]);
}

#[test]
fn loads_joined_into_a_wider_value_are_one_load_extended() {
    let (after, merged) = rewritten_joining(&joining("load.i8 v1+4", "load.i8 v1+5", 8, ""));
    assert_eq!(merged.joined_loads, 1);
    assert_eq!(loads(&after), [(types::I16, 4)]);
}

#[test]
fn the_higher_load_may_come_first() {
    let body = "v3 = load.i32 v1+8
         v2 = load.i32 v1+4
         v4 = uextend.i64 v2
         v5 = uextend.i64 v3
         v90 = iconst.i64 32
         v6 = ishl v5, v90
         v7 = bor v6, v4
         store v7, v0";
    let (after, merged) = rewritten(body, ALL);
    assert_eq!(merged.joined_loads, 1);
    assert_eq!(loads(&after), [(types::I64, 4)]);
}

#[test]
fn loads_that_are_not_adjacent_or_are_joined_the_other_way_round_are_left() {
    for (low, high) in [("load.i32 v1+4", "load.i32 v1+12"), ("load.i32 v1+8", "load.i32 v1+4")] {
        let (after, merged) = rewritten_joining(&joining(low, high, 32, ""));
        assert_eq!(merged, Merged::default(), "{low} and {high}");
        assert_eq!(loads(&after).len(), 2);
    }
}

#[test]
fn a_shift_by_another_amount_joins_nothing() {
    let (after, merged) = rewritten_joining(&joining("load.i32 v1+4", "load.i32 v1+8", 24, ""));
    assert_eq!(merged, Merged::default());
    assert_eq!(loads(&after).len(), 2);
}

#[test]
fn a_store_between_joined_loads_that_may_write_what_they_read_keeps_them_apart() {
    let (after, merged) = rewritten_joining(&joining("load.i32 v1+4", "load.i32 v1+8", 32, "store v1, v0+24"));
    assert_eq!(merged, Merged::default());
    assert_eq!(loads(&after).len(), 2);
}

#[test]
fn a_store_between_joined_loads_shown_to_write_elsewhere_does_not() {
    let (after, merged) = rewritten_joining(&joining("load.i32 v1+4", "load.i32 v1+8", 32, "store v0, v1+24"));
    assert_eq!(merged.joined_loads, 1);
    assert_eq!(loads(&after), [(types::I64, 4)]);
}

#[test]
fn a_joined_load_with_another_use_is_left() {
    let body = joining("load.i32 v1+4", "load.i32 v1+8", 32, "") + "\n store v2, v0+16";
    let (after, merged) = rewritten_joining(&body);
    assert_eq!(merged, Merged::default());
    assert_eq!(loads(&after).len(), 2);
}

#[test]
fn the_parts_for_split_values_and_joined_loads_are_left_when_off() {
    let split = with_a_word(
        "v3 = ireduce.i32 v2
         v4 = ushr v2, v9
         v5 = ireduce.i32 v4
         store v3, v0+8
         store v5, v0+12",
    );
    let (_, merged) = rewritten(&split, Parts { split: false, ..ALL });
    assert_eq!(merged, Merged::default());
    let joined = "v2 = load.i32 v1+4
         v3 = load.i32 v1+8
         v4 = uextend.i64 v2
         v5 = uextend.i64 v3
         v90 = iconst.i64 32
         v6 = ishl v5, v90
         v7 = bor v4, v6
         store v7, v0";
    let (_, merged) = rewritten(joined, Parts { joined: false, ..ALL });
    assert_eq!(merged, Merged::default());
}

#[test]
fn a_load_used_elsewhere_parts_the_copies_on_either_side_of_it() {
    let (after, merged) = rewritten(
        "v2 = load.i16 v1
         v3 = load.i16 v1+2
         v4 = load.i16 v1+4
         v5 = load.i16 v1+6
         v6 = load.i16 v1+8
         store v2, v0
         store v3, v0+2
         store v4, v0+4
         store v5, v0+6
         store v6, v0+8
         v7 = iadd v4, v4
         store v7, v0+16",
        ALL,
    );
    assert_eq!(merged, Merged { copy_runs: 2, stores: 2, ..Merged::default() });
    assert_eq!(loads(&after), [(types::I32, 0), (types::I16, 4), (types::I32, 6)]);
}

/// A sequence of numbers that is the same on every run.
struct Numbers(u64);

impl Numbers {
    /// The next number below `bound`.
    fn below(&mut self, bound: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % bound
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len() as u64) as usize]
    }
}

/// A block of chance: runs of stores of constants and of loads at adjacent offsets, the halves of a load stored
/// side by side, pairs of loads joined by a shift, and between them single loads, stores and calls at offsets
/// that often touch the runs.
fn a_body_of_chance(numbers: &mut Numbers) -> String {
    const TYPES: [(&str, u64); 4] = [("i8", 1), ("i16", 2), ("i32", 4), ("i64", 8)];
    let mut lines = vec!["v90 = iconst.i64 32".to_owned(), "v91 = iconst.i32 16".to_owned()];
    // The loaded values so far, each with its type.
    let mut loaded: Vec<(u32, &str)> = Vec::new();
    let mut next = 2;
    let mut fresh = || {
        next += 1;
        next
    };
    for _ in 0..3 + numbers.below(8) {
        let base = numbers.pick(&["v0", "v1"]);
        let offset = numbers.below(10) * numbers.pick(&[1, 1, 2, 4]);
        match numbers.below(10) {
            0..=1 => {
                let mut at = offset;
                for _ in 0..2 + numbers.below(3) {
                    let (value, (ty, bytes)) = (fresh(), numbers.pick(&TYPES));
                    lines.push(format!("v{value} = iconst.{ty} {}", numbers.below(120)));
                    lines.push(format!("store v{value}, {base}+{at}"));
                    at += bytes;
                }
            }
            2 => {
                let (value, (ty, _)) = (fresh(), numbers.pick(&TYPES));
                lines.push(format!("v{value} = iconst.{ty} {}", numbers.below(120)));
                lines.push(format!("store v{value}, {base}+{offset}"));
            }
            3 => {
                let (value, (ty, _)) = (fresh(), numbers.pick(&TYPES));
                lines.push(format!("v{value} = load.{ty} {base}+{offset}"));
                loaded.push((value, ty));
            }
            4..=5 => {
                let interleaved = numbers.below(3) == 0;
                // Half the copies stored between their loads go a few bytes down their own base, where each
                // store writes what the load before it read.
                let onto_itself = interleaved && numbers.below(2) == 0;
                let to = match onto_itself {
                    true => base,
                    false => numbers.pick(&["v0", "v1"]),
                };
                let mut from_at = offset + 4;
                let mut to_at = match onto_itself {
                    true => from_at - numbers.pick(&[1, 2, 3, 4]),
                    false => numbers.below(10) * numbers.pick(&[1, 2, 4]),
                };
                let mut stores = Vec::new();
                for _ in 0..2 + numbers.below(2) {
                    let (value, (ty, bytes)) = (fresh(), numbers.pick(&TYPES));
                    lines.push(format!("v{value} = load.{ty} {base}+{from_at}"));
                    let store = format!("store v{value}, {to}+{to_at}");
                    match interleaved {
                        true => lines.push(store),
                        false => stores.push(store),
                    }
                    from_at += bytes;
                    to_at += bytes;
                }
                lines.append(&mut stores);
            }
            6 if !loaded.is_empty() => {
                let (value, _) = numbers.pick(&loaded);
                lines.push(format!("store v{value}, {base}+{offset}"));
            }
            7 if !loaded.is_empty() => {
                let (value, ty) = numbers.pick(&loaded);
                let (half, shift, bytes) = match ty {
                    "i64" => ("i32", "v90", 4),
                    "i32" => ("i16", "v91", 2),
                    _ => continue,
                };
                let (low, shifted, high) = (fresh(), fresh(), fresh());
                lines.push(format!("v{low} = ireduce.{half} v{value}"));
                lines.push(format!("v{shifted} = ushr v{value}, {shift}"));
                lines.push(format!("v{high} = ireduce.{half} v{shifted}"));
                lines.push(format!("store v{low}, {base}+{offset}"));
                lines.push(format!("store v{high}, {base}+{}", offset + bytes));
            }
            8 if numbers.below(3) == 0 => lines.push("call fn0()".to_owned()),
            _ => {
                let (low, high, wide_low, wide_high, shifted, joined) =
                    (fresh(), fresh(), fresh(), fresh(), fresh(), fresh());
                lines.push(format!("v{low} = load.i32 {base}+{offset}"));
                lines.push(format!("v{high} = load.i32 {base}+{}", offset + numbers.pick(&[4, 4, 4, 8])));
                lines.push(format!("v{wide_low} = uextend.i64 v{low}"));
                lines.push(format!("v{wide_high} = uextend.i64 v{high}"));
                lines.push(format!("v{shifted} = ishl v{wide_high}, v90"));
                lines.push(format!("v{joined} = bor v{wide_low}, v{shifted}"));
                loaded.push((joined, "i64"));
            }
        }
    }
    lines.join("\n")
}

#[test]
fn blocks_of_chance_leave_memory_as_they_did() {
    let mut numbers = Numbers(0x5eed);
    let mut merged_in_all = Merged::default();
    for _ in 0..4000 {
        let body = a_body_of_chance(&mut numbers);
        let (_, merged) = rewritten(&body, ALL);
        merged_in_all.constant_runs += merged.constant_runs;
        merged_in_all.copy_runs += merged.copy_runs;
        merged_in_all.split_runs += merged.split_runs;
        merged_in_all.joined_loads += merged.joined_loads;
        merged_in_all.stores += merged.stores;
    }
    // The blocks are worth running only while each kind of rewrite is made among them.
    let Merged { constant_runs, copy_runs, split_runs, joined_loads, .. } = merged_in_all;
    let each_often = [constant_runs, copy_runs, split_runs, joined_loads].iter().all(|&count| count > 400);
    assert!(each_often, "{merged_in_all:?}");
}
