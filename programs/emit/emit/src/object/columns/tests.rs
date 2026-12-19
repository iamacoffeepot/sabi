use super::super::interpret::{self, Ended};
use super::*;
use cranelift_codegen::Context;
use cranelift_codegen::settings::{self, Flags};

const WITH_UNREACHABLE: Parts = Parts { unreachable: true };
const WITHOUT_UNREACHABLE: Parts = Parts { unreachable: false };

fn parse(text: &str) -> Function {
    cranelift_reader::parse_functions(text).unwrap().pop().unwrap()
}

/// More instructions than any lookup of these tests runs: with it, every switch that can be a lookup is one.
const ANY_COST: usize = 64;

/// The function after the pass, with every lookup taken whatever it costs.
fn looked_up_in(text: &str, parts: Parts) -> (Looked, Function, Vec<Table>) {
    looked_up_within(text, parts, ANY_COST)
}

/// The function after the pass, where a lookup may run `extra` instructions more than its branch, with the
/// blocks nothing enters removed as the step does, and checked.
fn looked_up_within(text: &str, parts: Parts, extra: usize) -> (Looked, Function, Vec<Table>) {
    let mut context = Context::for_function(parse(text));
    let mut tables = Vec::new();
    let looked = look_up(&mut context.func, types::I32, parts, Limits { extra }, &mut tables);

    let flags = Flags::new(settings::builder());
    context.compute_cfg();
    context.compute_domtree();
    context.eliminate_unreachable_code(&flags).unwrap();
    cranelift_codegen::verify_function(&context.func, &flags).unwrap();
    (looked, context.func, tables)
}

fn count(func: &Function, opcode: Opcode) -> usize {
    let instructions = func.layout.blocks().flat_map(|block| func.layout.block_insts(block));
    instructions.filter(|&inst| func.dfg.insts[inst].opcode() == opcode).count()
}

/// Checks that the function ends the same way before and after the pass for each key, with `other` as its
/// second argument when it takes one.
fn assert_same_for(text: &str, after: &Function, tables: &[Table], keys: impl Iterator<Item = u64>) {
    let before = parse(text);
    for key in keys {
        let arguments = [key, 1000];
        let arguments = &arguments[..before.signature.params.len()];
        let expected = interpret::run(&before, &[], arguments);
        assert_eq!(interpret::run(after, tables, arguments), expected, "key {key}");
    }
}

/// Keys around a switch's own, and the ends of a 32-bit key's range.
fn keys_to(last: u64) -> impl Iterator<Item = u64> {
    (0..=last + 2).chain([u64::from(u32::MAX) - 1, u64::from(u32::MAX)])
}

/// A `match` of six cases that answers yes or no, with the default Rust marks unreachable.
const YES_OR_NO: &str = "function u0:0(i32) -> i8 system_v {
    block0(v0: i32):
        br_table v0, block9, [block1, block2, block2, block1, block1, block2]
    block1:
        v1 = iconst.i8 1
        jump block3(v1)
    block2:
        v2 = iconst.i8 0
        jump block3(v2)
    block3(v3: i8):
        return v3
    block9:
        trap user1
    }";

/// Would catch a field read at the wrong bit, and a load written where a word serves: no memory is read for
/// rows that fit one constant.
#[test]
fn a_switch_that_gives_small_constants_reads_them_from_one_word() {
    let (looked, func, tables) = looked_up_in(YES_OR_NO, WITH_UNREACHABLE);
    assert_eq!(looked, Looked { switches: 1, columns: 1 });
    assert_eq!((count(&func, Opcode::BrTable), count(&func, Opcode::Brif)), (0, 0));
    assert_eq!((count(&func, Opcode::Ushr), tables.len()), (1, 0));
    assert_same_for(YES_OR_NO, &func, &tables, 0..6);
}

/// Would catch the licence of `lower_unreachable_edges` taken with the switch off: the default is then a
/// destination like any other, and a key with no row must still reach its trap.
#[test]
fn a_default_marked_unreachable_is_still_reached_when_the_unit_turns_that_part_off() {
    let (looked, func, tables) = looked_up_in(YES_OR_NO, WITHOUT_UNREACHABLE);
    assert_eq!(looked.switches, 1);
    assert_eq!(count(&func, Opcode::Brif), 1);
    assert_same_for(YES_OR_NO, &func, &tables, keys_to(6));
    assert_eq!(interpret::run(&func, &tables, &[6]), Ended::Trapped);
}

/// Nine cases of numbers too wide for one word, a default that gives a number too, and a default that traps.
fn wide(default: &str) -> String {
    let numbers = [70_000, 3, 512, 0, 91, 65_535, 4, 4, 250];
    let mut text = String::from(
        "function u0:0(i32) -> i32 system_v {
        block0(v0: i32):
            br_table v0, block20, [block1, block2, block3, block4, block5, block6, block7, block8, block9]\n",
    );
    for (number, place) in numbers.iter().zip(1..) {
        text += &format!("block{place}:\n v{place} = iconst.i32 {number}\n jump block30(v{place})\n");
    }
    text + &format!("block20:\n {default}\n block30(v30: i32):\n return v30\n }}")
}

/// Would catch an entry of the wrong width or at the wrong offset, a row read for a key that has none, and a
/// default that no longer gives what it gave.
#[test]
fn a_switch_that_gives_wide_constants_loads_them_from_a_table_behind_a_test_of_the_row() {
    let text = wide("v20 = iconst.i32 77\n jump block30(v20)");
    let (looked, func, tables) = looked_up_in(&text, WITH_UNREACHABLE);
    assert_eq!(looked, Looked { switches: 1, columns: 1 });
    assert_eq!((count(&func, Opcode::BrTable), count(&func, Opcode::Brif)), (0, 1));
    assert_eq!(tables.len(), 1);
    assert_eq!((tables[0].bytes.len(), tables[0].align_bytes), (9 * 4, 4));
    assert_same_for(&text, &func, &tables, keys_to(9));
}

/// Would catch a lookup that swallows a trap: a key with no row trapped before, with a code that is not Rust's
/// mark for unreachable, and must trap after.
#[test]
fn a_default_that_traps_still_traps() {
    let text = wide("trap user2");
    let (looked, func, tables) = looked_up_in(&text, WITH_UNREACHABLE);
    assert_eq!(looked.switches, 1);
    assert_same_for(&text, &func, &tables, keys_to(9));
    assert_eq!(interpret::run(&func, &tables, &[9]), Ended::Trapped);
}

/// A switch whose arms give the join two constants and one value computed before it.
const TWO_COLUMNS: &str = "function u0:0(i32, i32) -> i32, i64, i32 system_v {
    block0(v0: i32, v1: i32):
        v2 = iadd v1, v1
        br_table v0, block9, [block1, block2, block3, block4]
    block1:
        v10 = iconst.i32 400
        v11 = iconst.i64 -1
        jump block5(v10, v11, v2)
    block2:
        v12 = iconst.i32 7
        v13 = iconst.i64 0x1_0000_0000
        jump block5(v12, v13, v2)
    block3:
        v14 = iconst.i32 90000
        v15 = iconst.i64 12
        jump block5(v14, v15, v2)
    block4:
        v16 = iconst.i32 1
        v17 = iconst.i64 13
        jump block5(v16, v17, v2)
    block5(v20: i32, v21: i64, v22: i32):
        return v20, v21, v22
    block9:
        trap user1
    }";

/// Would catch columns that share one table's rows or one width, and a value every arm passes on being looked
/// up or lost.
#[test]
fn each_parameter_the_arms_give_constants_is_a_column_of_its_own() {
    let (looked, func, tables) = looked_up_in(TWO_COLUMNS, WITH_UNREACHABLE);
    assert_eq!(looked, Looked { switches: 1, columns: 2 });
    assert_eq!(count(&func, Opcode::BrTable), 0);
    let widths: Vec<u8> = tables.iter().map(|table| table.align_bytes).collect();
    assert_eq!(widths, [4, 8]);
    assert_same_for(TWO_COLUMNS, &func, &tables, 0..4);
}

/// Would catch an arm's work skipped: an arm that computes, loads or calls is no row, and the switch stays.
#[test]
fn a_switch_with_an_arm_that_computes_is_left() {
    let text = YES_OR_NO.replace("v2 = iconst.i8 0", "v2 = ireduce.i8 v0");
    let (looked, func, _) = looked_up_in(&text, WITH_UNREACHABLE);
    assert_eq!(looked, Looked::default());
    assert_eq!(count(&func, Opcode::BrTable), 1);
}

/// Would catch a constant given by one arm and a value by another read as a column.
#[test]
fn a_parameter_given_a_constant_by_one_arm_and_a_value_by_another_is_left() {
    let text = YES_OR_NO.replace("function u0:0(i32) -> i8", "function u0:0(i32, i8) -> i8");
    let text =
        text.replace("block0(v0: i32):", "block0(v0: i32, v7: i8):").replace("jump block3(v2)", "jump block3(v7)");
    let (looked, _, _) = looked_up_in(&text, WITH_UNREACHABLE);
    assert_eq!(looked, Looked::default());
}

/// A table whose every row leads to one block with nothing to tell them apart: the niche of an enum whose
/// variants all drop the same way.
const DECIDES_NOTHING_IN_RANGE: &str = "function u0:0(i32) -> i32 system_v {
    block0(v0: i32):
        br_table v0, block2, [block1, block1, block1]
    block1:
        v1 = iconst.i32 5
        return v1
    block2:
        v2 = iconst.i32 6
        return v2
    }";

/// Would catch a table kept where one test of the range says everything, and the test written the wrong way
/// round or off by one.
#[test]
fn a_table_whose_rows_all_lead_to_one_block_is_one_test_of_the_range() {
    let (looked, func, tables) = looked_up_in(DECIDES_NOTHING_IN_RANGE, WITH_UNREACHABLE);
    assert_eq!(looked, Looked { switches: 1, columns: 0 });
    assert_eq!((count(&func, Opcode::BrTable), count(&func, Opcode::Brif)), (0, 1));
    assert_same_for(DECIDES_NOTHING_IN_RANGE, &func, &tables, keys_to(3));
}

/// A ladder as Cranelift's `Switch` writes cases that do not neighbour each other, on a 64-bit value.
const LADDER: &str = "function u0:0(i64) -> i32 system_v {
    block0(v0: i64):
        v1 = iconst.i64 3
        v2 = icmp eq v0, v1
        brif v2, block10, block1
    block1:
        v3 = iconst.i64 9
        v4 = icmp ne v0, v3
        brif v4, block2, block11
    block2:
        v5 = iconst.i64 5
        v6 = icmp eq v0, v5
        brif v6, block12, block3
    block3:
        v7 = iconst.i64 6
        v8 = icmp eq v0, v7
        brif v8, block10, block13
    block10:
        v20 = iconst.i32 1000
        jump block20(v20)
    block11:
        v21 = iconst.i32 2000
        jump block20(v21)
    block12:
        v22 = iconst.i32 3000
        jump block20(v22)
    block13:
        v23 = iconst.i32 4000
        jump block20(v23)
    block20(v30: i32):
        return v30
    }";

/// Would catch a row at the wrong distance from the least key, a key between two tested keys given a
/// neighbour's number, a `ne` rung read the wrong way round, and a key far outside the 32 bits a row is held in
/// taken for one inside.
#[test]
fn a_ladder_of_tests_is_one_lookup() {
    let (looked, func, tables) = looked_up_in(LADDER, WITH_UNREACHABLE);
    assert_eq!(looked, Looked { switches: 1, columns: 1 });
    assert_eq!(count(&func, Opcode::Brif), 1);
    // The first rung's compare went with its branch.
    assert_eq!(count(&func, Opcode::Icmp), 1);
    let keys = (0..12).chain([u64::MAX, (1 << 32) + 5, (1 << 32) + 3]);
    assert_same_for(LADDER, &func, &tables, keys);
}

/// Would catch a rung left out of the way of a block that reads what the rung defines: the constant of the
/// second rung is read where the ladder ends, so the ladder is read no further than that rung, and two tests
/// are no ladder.
#[test]
fn a_rung_whose_values_are_read_further_on_ends_the_ladder() {
    let text = LADDER
        .replace("v23 = iconst.i32 4000\n        jump block20(v23)", "v23 = ireduce.i32 v3\n        jump block20(v23)");
    let (looked, func, tables) = looked_up_in(&text, WITH_UNREACHABLE);
    assert_eq!(looked, Looked::default());
    assert_same_for(&text, &func, &tables, 0..12);
}

/// A switch on a byte with a default that gives a number, as a lexer classes a character.
const ON_A_BYTE: &str = "function u0:0(i8) -> i32 system_v {
    block0(v0: i8):
        v1 = uextend.i32 v0
        br_table v1, block4, [block1, block2, block1, block3]
    block1:
        v2 = iconst.i32 10
        jump block5(v2)
    block2:
        v3 = iconst.i32 11
        jump block5(v3)
    block3:
        v4 = iconst.i32 300
        jump block5(v4)
    block4:
        v5 = iconst.i32 12
        jump block5(v5)
    block5(v6: i32):
        return v6
    }";

/// Would catch the default's rows missing or misplaced when the table is made whole, and a test left that the
/// key's width already answers.
#[test]
fn a_key_that_cannot_pass_the_last_row_needs_no_test() {
    let (looked, func, tables) = looked_up_in(ON_A_BYTE, WITH_UNREACHABLE);
    assert_eq!(looked, Looked { switches: 1, columns: 1 });
    assert_eq!((count(&func, Opcode::BrTable), count(&func, Opcode::Brif)), (0, 0));
    assert_eq!(tables[0].bytes.len(), 256 * 2);
    assert_same_for(ON_A_BYTE, &func, &tables, 0..256);
}

/// Would catch the count of instructions not kept: with nothing allowed above the branch's own, a line that
/// costs less than the arms is taken, and a word, a table behind a test and a lone test of the range, which each
/// cost more, are left until the unit allows them the difference.
#[test]
fn a_lookup_is_taken_only_when_it_runs_no_more_instructions_than_the_unit_allows() {
    let line = YES_OR_NO.replace("[block1, block2, block2, block1, block1, block2]", "[block2, block1]");
    assert_eq!(looked_up_within(&line, WITH_UNREACHABLE, 0).0, Looked { switches: 1, columns: 1 });

    let behind_a_test = wide("v20 = iconst.i32 77\n jump block30(v20)");
    for dearer in [YES_OR_NO, &behind_a_test, DECIDES_NOTHING_IN_RANGE] {
        assert_eq!(looked_up_within(dearer, WITH_UNREACHABLE, 0).0, Looked::default());
        assert_eq!(looked_up_within(dearer, WITH_UNREACHABLE, 8).0.switches, 1);
    }
}
