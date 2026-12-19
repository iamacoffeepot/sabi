//! The loop passes are tested by what a function does: each test runs the function before and after on the same
//! arguments in the same memory (`interpret.rs`) and compares how it ended, every byte it stored and every call it
//! made, and then reads the shape of what the pass wrote.

use super::super::interpret::{self, Ended, World};
use super::carried::{self, Carried, Parts};
use super::rotate::{self, Limits, Rotated, Wanted};
use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::{Block, Function, InstructionData, Opcode};
use cranelift_codegen::loop_analysis::LoopAnalysis;

const ROOMY: Limits = Limits { header: 8 };

/// Where the functions' pointers point: far enough apart that no test's offsets meet.
const HERE: u64 = 0x1000;
const THERE: u64 = 0x2000;

fn parse(text: &str) -> Function {
    let func = cranelift_reader::parse_functions(text).unwrap().pop().unwrap();
    verify(&func);
    func
}

fn verify(func: &Function) {
    let flags = cranelift_codegen::settings::Flags::new(cranelift_codegen::settings::builder());
    if let Err(errors) = cranelift_codegen::verify_function(func, &flags) {
        panic!("{errors}\n{}", func.display());
    }
}

/// How a run ended and what it left: the bytes stored and the calls made.
fn outcome(func: &Function, arguments: &[u64], call_writes: Option<u64>) -> (Ended, World) {
    let mut world = World { call_writes, ..World::default() };
    let ended = interpret::run_in(func, &mut world, arguments);
    (ended, world)
}

/// Asserts that `after` does on each of `runs` what `before` does.
fn assert_same(before: &Function, after: &Function, runs: &[&[u64]], call_writes: Option<u64>) {
    verify(after);
    for arguments in runs {
        let expected = outcome(before, arguments, call_writes);
        let got = outcome(after, arguments, call_writes);
        assert_eq!(got, expected, "arguments {arguments:?}\n{}", after.display());
    }
}

fn nest(func: &Function) -> LoopAnalysis {
    let cfg = ControlFlowGraph::with_function(func);
    let domtree = DominatorTree::with_function(func, &cfg);
    let mut nest = LoopAnalysis::new();
    nest.compute(func, &cfg, &domtree);
    nest
}

/// How many loops of the function are tested at their head: the header ends in a branch with one side out of the
/// loop and the other on into it, not back to the header.
fn tested_at_the_head(func: &Function) -> usize {
    let nest = nest(func);
    let tests = |lp| {
        let header = nest.loop_header(lp);
        let last = func.layout.last_inst(header).unwrap();
        let sides = func.dfg.insts[last].branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables);
        let targets: Vec<Block> = sides.iter().map(|side| side.block(&func.dfg.value_lists)).collect();
        let leaves = targets.iter().any(|&target| !nest.is_in_loop(target, lp));
        let goes_on = targets.iter().any(|&target| nest.is_in_loop(target, lp) && target != header);
        leaves && goes_on
    };
    nest.loops().filter(|&lp| tests(lp)).count()
}

/// How many loads stand in blocks of loops.
fn loads_in_loops(func: &Function) -> usize {
    let nest = nest(func);
    let in_a_loop = func.layout.blocks().filter(|&block| nest.innermost_loop(block).is_some());
    let insts = in_a_loop.flat_map(|block| func.layout.block_insts(block));
    insts.filter(|&inst| matches!(func.dfg.insts[inst], InstructionData::Load { .. })).count()
}

fn count(func: &Function, opcode: Opcode) -> usize {
    let insts = func.layout.blocks().flat_map(|block| func.layout.block_insts(block));
    insts.filter(|&inst| func.dfg.insts[inst].opcode() == opcode).count()
}

fn rotated(text: &str, wanted: Wanted) -> (Function, Function, Rotated) {
    let before = parse(text);
    let mut after = before.clone();
    let done = rotate::rotate(&mut after, ROOMY, wanted);
    verify(&after);
    (before, after, done)
}

fn taken(text: &str, parts: Parts) -> (Function, Function, Carried) {
    let before = parse(text);
    let mut after = before.clone();
    let done = carried::carry(&mut after, parts);
    verify(&after);
    (before, after, done)
}

/// `while i < n { sum += i; {body}; i += 1 }; {after}`: the header defines the test `v5` and takes the counter
/// `v3` and the sum `v4`. `v0` is the bound and `v1` a pointer.
fn summing(body: &str, after: &str) -> String {
    format!(
        "function u0:0(i32, i32) -> i32 system_v {{
            fn0 = u0:1(i32) system_v
        block0(v0: i32, v1: i32):
            v2 = iconst.i32 0
            jump block1(v2, v2)
        block1(v3: i32, v4: i32):
            v5 = icmp ult v3, v0
            brif v5, block2, block3
        block2:
            v6 = iadd v4, v3
            {body}
            v7 = iconst.i32 1
            v8 = iadd v3, v7
            jump block1(v8, v6)
        block3:
            {after}
        }}"
    )
}

const TURNS: &[&[u64]] = &[&[0, HERE], &[1, HERE], &[2, HERE], &[7, HERE]];

#[test]
fn a_rotated_loop_does_the_same_for_no_turn_and_for_many() {
    let (before, after, done) = rotated(&summing("store notrap v6, v1", "return v4"), Wanted::Every);

    assert_eq!(done, Rotated { loops: 1 });
    assert_eq!(tested_at_the_head(&after), 0, "{}", after.display());
    assert_same(&before, &after, TURNS, None);
}

#[test]
fn a_value_of_the_header_used_behind_the_exit_is_the_exit_s_parameter() {
    let (before, after, done) = rotated(
        &summing("", "v9 = uextend.i64 v5\n v10 = ireduce.i32 v9\n v11 = iadd v10, v3\n return v11"),
        Wanted::Every,
    );

    assert_eq!(done, Rotated { loops: 1 });
    assert_same(&before, &after, TURNS, None);
}

/// A `break` from the body meets the header's exit in `block3`, which reads the header's counter: neither a
/// parameter of the body's first block nor one of the exit reaches that use on both ways.
#[test]
fn a_loop_whose_header_s_value_is_used_where_a_break_meets_the_exit_is_left() {
    let text = "function u0:0(i32, i32) -> i32 system_v {
        block0(v0: i32, v1: i32):
            v2 = iconst.i32 0
            jump block1(v2)
        block1(v3: i32):
            v5 = icmp ult v3, v0
            brif v5, block2, block3
        block2:
            v6 = icmp eq v3, v1
            brif v6, block3, block4
        block4:
            v7 = iconst.i32 1
            v8 = iadd v3, v7
            jump block1(v8)
        block3:
            return v3
        }";

    let (_, after, done) = rotated(text, Wanted::Every);

    assert_eq!(done, Rotated { loops: 0 });
    assert_eq!(tested_at_the_head(&after), 1);
}

/// The header stores, calls and traps before it tests. Each copy runs on its own path, so the stores, the calls
/// and the turn that traps are as they were.
#[test]
fn a_header_that_stores_calls_and_traps_runs_each_as_often_and_in_order() {
    let text = "function u0:0(i32, i32) -> i32 system_v {
            fn0 = u0:1(i32) system_v
        block0(v0: i32, v1: i32):
            v2 = iconst.i32 0
            jump block1(v2)
        block1(v3: i32):
            store notrap v3, v1
            call fn0(v3)
            v4 = iconst.i32 5
            v9 = icmp eq v3, v4
            trapnz v9, user1
            v5 = icmp ult v3, v0
            brif v5, block2, block3
        block2:
            v6 = iconst.i32 1
            v7 = iadd v3, v6
            store notrap v7, v1+4
            jump block1(v7)
        block3:
            return v3
        }";

    let (before, after, done) = rotated(text, Wanted::Every);

    assert_eq!(done, Rotated { loops: 1 });
    assert_same(&before, &after, &[&[0, HERE], &[3, HERE], &[5, HERE], &[9, HERE]], None);
    assert_eq!(outcome(&after, &[9, HERE], None).0, Ended::Trapped);
}

#[test]
fn a_header_over_the_limit_is_left() {
    let text = summing("", "return v4");

    let before = parse(&text);
    let mut after = before.clone();
    let done = rotate::rotate(&mut after, Limits { header: 0 }, Wanted::Every);

    assert_eq!(done, Rotated { loops: 0 });
    assert_eq!(after.display().to_string(), before.display().to_string());
}

/// Two loops one after the other: the first's exit is the second's header, which the first rotation gives a new
/// way in, so the second is put off to another reading of the graph.
#[test]
fn a_loop_whose_header_is_another_s_exit_is_rotated_on_the_next_reading() {
    let text = "function u0:0(i32, i32) -> i32 system_v {
        block0(v0: i32, v1: i32):
            v2 = iconst.i32 0
            jump block1(v2)
        block1(v3: i32):
            v4 = icmp ult v3, v0
            brif v4, block2, block3(v3)
        block2:
            v5 = iconst.i32 2
            v6 = iadd v3, v5
            jump block1(v6)
        block3(v7: i32):
            v8 = icmp ult v7, v1
            brif v8, block4, block5
        block4:
            v9 = iadd v7, v0
            v10 = iconst.i32 1
            v11 = iadd v9, v10
            jump block3(v11)
        block5:
            v12 = iadd v7, v0
            return v12
        }";

    let (before, after, done) = rotated(text, Wanted::Every);

    assert_eq!(done, Rotated { loops: 2 });
    assert_eq!(tested_at_the_head(&after), 0, "{}", after.display());
    assert_same(&before, &after, &[&[0, 0], &[0, 9], &[5, 0], &[5, 40], &[6, 7]], None);
}

/// A loop in a loop: the inner header is the outer body's first block, entered from the outer header and from
/// its own jump back. Once the inner loop is rotated, the outer body begins with the copy of the inner header,
/// which only the outer header enters, and the next reading rotates the outer loop. The inner test reads the
/// outer header's counter.
#[test]
fn a_loop_in_a_loop_is_rotated_with_the_loop_around_it() {
    let text = "function u0:0(i32, i32) -> i32 system_v {
        block0(v0: i32, v1: i32):
            v2 = iconst.i32 0
            jump block1(v2, v2)
        block1(v3: i32, v4: i32):
            v5 = icmp ult v3, v0
            brif v5, block2(v2, v4), block5
        block2(v6: i32, v7: i32):
            v8 = icmp ult v6, v3
            brif v8, block3, block4
        block3:
            v9 = iadd v7, v6
            store notrap v9, v1
            v10 = iconst.i32 1
            v11 = iadd v6, v10
            jump block2(v11, v9)
        block4:
            v12 = iconst.i32 1
            v13 = iadd v3, v12
            jump block1(v13, v7)
        block5:
            return v4
        }";

    let (before, after, done) = rotated(text, Wanted::Every);

    assert_eq!(done, Rotated { loops: 2 });
    assert_eq!(tested_at_the_head(&after), 0, "{}", after.display());
    assert_same(&before, &after, &[&[0, HERE], &[1, HERE], &[2, HERE], &[6, HERE]], None);
}

#[test]
fn only_a_loop_whose_body_begins_with_a_repeated_load_is_rotated_for_loads() {
    let plain = summing("", "return v4");
    let loading = summing("v9 = load.i32 notrap v1+8", "return v4");

    assert_eq!(rotated(&plain, Wanted::ForLoads).2, Rotated { loops: 0 });
    assert_eq!(rotated(&loading, Wanted::ForLoads).2, Rotated { loops: 1 });
}

/// Rotation and then the loads: the body's load from `v1` is repeated on every turn of a loop that writes
/// nothing, and ends up before the loop, behind the test that the loop turns at all.
#[test]
fn a_load_the_body_repeats_leaves_a_rotated_loop_and_runs_only_when_the_loop_turns() {
    let text = summing("v9 = load.i32 notrap v1+8\n v10 = iadd v6, v9", "return v4");
    let before = parse(&text);
    let mut after = before.clone();

    let unrotated = carried::carry(&mut after, Parts::ALL);
    assert!(!unrotated.any(), "the body may turn no time: its load stays");

    rotate::rotate(&mut after, ROOMY, Wanted::ForLoads);
    let done = carried::carry(&mut after, Parts::ALL);

    assert_eq!(done, Carried { known: 0, moved: 1, carried: 0, preheaders: 1 });
    assert_eq!(loads_in_loops(&after), 0, "{}", after.display());
    let entry = after.layout.entry_block().unwrap();
    let first_test = after.layout.block_insts(entry).chain(after.layout.block_insts(Block::from_u32(4)));
    assert!(first_test.into_iter().all(|inst| !matches!(after.dfg.insts[inst], InstructionData::Load { .. })));
    assert_same(&before, &after, TURNS, None);
}

/// A loop tested at its foot whose top is `{top}` and whose foot is `{foot}`: `v0` and `v1` are pointers, `v2`
/// the number of turns. `{before}` stands in the block before the loop.
fn turning(before: &str, top: &str, foot: &str) -> String {
    format!(
        "function u0:0(i32, i32, i32) -> i32 system_v {{
            fn0 = u0:1(i32) system_v
        block0(v0: i32, v1: i32, v2: i32):
            v3 = iconst.i32 0
            {before}
            jump block1(v3, v3)
        block1(v4: i32, v5: i32):
            {top}
            v6 = iconst.i32 1
            v7 = iadd v4, v6
            {foot}
            v8 = icmp ult v7, v2
            brif v8, block1(v7, v40), block2
        block2:
            return v40
        }}"
    )
}

/// The runs of a [`turning`] loop: one turn and several, with the two pointers apart and the same.
const POINTERS: &[&[u64]] =
    &[&[HERE, THERE, 1], &[HERE, THERE, 4], &[HERE, HERE, 1], &[HERE, HERE, 4], &[HERE, HERE + 2, 3]];

#[test]
fn a_load_of_bytes_the_code_before_the_loop_read_is_that_value() {
    let text = turning("v30 = load.i32 notrap v0+4", "v31 = load.i32 notrap v0+4\n v40 = iadd v5, v31", "");

    let (before, after, done) = taken(&text, Parts { known: true, moved: false, carried: false });

    assert_eq!(done, Carried { known: 1, moved: 0, carried: 0, preheaders: 0 });
    assert_eq!(count(&after, Opcode::Load), 1);
    assert_same(&before, &after, POINTERS, None);
}

#[test]
fn a_load_of_bytes_the_code_before_the_loop_stored_is_the_value_stored() {
    let text = turning("store notrap v2, v0+4", "v31 = load.i32 notrap v0+4\n v40 = iadd v5, v31", "");

    let (before, after, done) = taken(&text, Parts { known: true, moved: false, carried: false });

    assert_eq!(done, Carried { known: 1, moved: 0, carried: 0, preheaders: 0 });
    assert_eq!(count(&after, Opcode::Load), 0);
    assert_same(&before, &after, POINTERS, None);
}

/// Between the load before the loop and the loop, a store through another pointer: the two may be one address.
#[test]
fn a_store_between_the_earlier_load_and_the_loop_keeps_the_loop_s_load() {
    let before_loop = "v30 = load.i32 notrap v0+4\n store notrap v2, v1+4";
    let text = turning(before_loop, "v31 = load.i32 notrap v0+4\n v32 = iadd v31, v30\n v40 = iadd v5, v32", "");

    let (before, after, done) = taken(&text, Parts { known: true, moved: false, carried: false });

    assert_eq!(done.known, 0);
    assert_same(&before, &after, POINTERS, None);
}

#[test]
fn a_load_at_the_top_of_a_loop_that_writes_nothing_moves_before_it() {
    let text = turning("", "v31 = load.i32 notrap v0+4\n v40 = iadd v5, v31", "");

    let (before, after, done) = taken(&text, Parts::ALL);

    assert_eq!(done, Carried { known: 0, moved: 1, carried: 0, preheaders: 0 });
    assert_eq!(loads_in_loops(&after), 0);
    assert_same(&before, &after, POINTERS, None);
}

/// The loop stores through another pointer. With the two pointers the same, each turn reads what the turn before
/// stored: a load moved or carried on the strength of the names would give the first turn's value every time.
#[test]
fn a_load_stays_when_the_loop_stores_through_another_pointer() {
    let text = turning("", "v31 = load.i32 notrap v0+4\n v40 = iadd v5, v31", "store notrap v7, v1+4");

    let (before, after, done) = taken(&text, Parts::ALL);

    assert!(!done.any(), "{}", after.display());
    assert_same(&before, &after, POINTERS, None);
}

/// The loop calls, and the callee writes the byte the load reads.
#[test]
fn a_load_stays_when_the_loop_calls() {
    let text = turning("", "v31 = load.i32 notrap v0+4\n v40 = iadd v5, v31", "call fn0(v7)");

    let (before, after, done) = taken(&text, Parts::ALL);

    assert!(!done.any(), "{}", after.display());
    assert_same(&before, &after, POINTERS, Some(HERE + 4));
}

/// A store to other bytes of the same base cannot reach the load, which leaves.
#[test]
fn a_load_moves_when_the_loop_stores_beside_it_at_the_same_base() {
    let text = turning("", "v31 = load.i32 notrap v0+4\n v40 = iadd v5, v31", "store notrap v7, v0+8");

    let (before, after, done) = taken(&text, Parts::ALL);

    assert_eq!(done, Carried { known: 0, moved: 1, carried: 0, preheaders: 0 });
    assert_same(&before, &after, POINTERS, None);
}

/// `*p += i` on every turn: the load at the top reads what the foot of the turn before stored.
#[test]
fn a_load_of_what_the_turn_before_stored_is_carried_by_the_header() {
    let text = turning("", "v31 = load.i32 notrap v0+4\n v40 = iadd v31, v4", "store notrap v40, v0+4");

    let (before, after, done) = taken(&text, Parts::ALL);

    assert_eq!(done, Carried { known: 0, moved: 0, carried: 1, preheaders: 0 });
    assert_eq!(loads_in_loops(&after), 0, "{}", after.display());
    assert_eq!(count(&after, Opcode::Store), 1, "the store stays: memory is as it was at every point");
    assert_same(&before, &after, POINTERS, None);
}

/// Behind the store of the bytes, a store through another pointer: what the bytes hold at the jump back is not
/// known, and with the pointers the same it is the other store's value.
#[test]
fn a_load_is_not_carried_past_a_store_through_another_pointer() {
    let foot = "store notrap v40, v0+4\n store notrap v7, v1+4";
    let text = turning("", "v31 = load.i32 notrap v0+4\n v40 = iadd v31, v4", foot);

    let (before, after, done) = taken(&text, Parts::ALL);

    assert!(!done.any(), "{}", after.display());
    assert_same(&before, &after, POINTERS, None);
}

/// A store through the other pointer before the store of the bytes is overwritten by it: the load is carried.
#[test]
fn a_load_is_carried_when_the_store_of_its_bytes_is_the_last() {
    let foot = "store notrap v7, v1+4\n store notrap v40, v0+4";
    let text = turning("", "v31 = load.i32 notrap v0+4\n v40 = iadd v31, v4", foot);

    let (before, after, done) = taken(&text, Parts::ALL);

    assert_eq!(done.carried, 1);
    assert_same(&before, &after, POINTERS, None);
}

#[test]
fn a_load_is_not_carried_past_a_call() {
    let text = turning("", "v31 = load.i32 notrap v0+4\n v40 = iadd v31, v4", "store notrap v40, v0+4\n call fn0(v7)");

    let (before, after, done) = taken(&text, Parts::ALL);

    assert!(!done.any(), "{}", after.display());
    assert_same(&before, &after, POINTERS, Some(HERE + 4));
}

/// A narrower store into the bytes leaves a value no instruction holds.
#[test]
fn a_load_is_not_carried_from_a_store_of_part_of_its_bytes() {
    let text = turning("", "v31 = load.i32 notrap v0+4\n v40 = iadd v31, v4", "istore8 notrap v40, v0+5");

    let (before, after, done) = taken(&text, Parts::ALL);

    assert!(!done.any(), "{}", after.display());
    assert_same(&before, &after, POINTERS, None);
}

/// One path of the turn stores the bytes and the other leaves them: the first jumps back with what it stored,
/// the second with what the turn read.
#[test]
fn each_path_back_gives_the_header_what_it_knows() {
    let text = "function u0:0(i32, i32, i32) -> i32 system_v {
        block0(v0: i32, v1: i32, v2: i32):
            v3 = iconst.i32 0
            jump block1(v3)
        block1(v4: i32):
            v5 = load.i32 notrap v0
            v6 = iconst.i32 1
            v7 = iadd v4, v6
            v8 = band v4, v6
            brif v8, block2, block3
        block2:
            v9 = iadd v5, v4
            store notrap v9, v0
            v10 = icmp ult v7, v2
            brif v10, block1(v7), block4(v9)
        block3:
            v11 = icmp ult v7, v2
            brif v11, block1(v7), block4(v5)
        block4(v12: i32):
            return v12
        }";

    let (before, after, done) = taken(text, Parts::ALL);

    assert_eq!(done, Carried { known: 0, moved: 0, carried: 1, preheaders: 0 });
    assert_eq!(loads_in_loops(&after), 0, "{}", after.display());
    assert_same(&before, &after, &[&[HERE, 0, 1], &[HERE, 0, 2], &[HERE, 0, 7]], None);
}

/// The turn stores, and then traps on its fourth time round, before the store of the carried bytes: memory when
/// the trap fires holds what three whole turns and the start of the fourth left.
#[test]
fn a_trap_in_a_loop_that_carries_finds_memory_as_it_was() {
    let top = "v31 = load.i32 notrap v0+4\n v40 = iadd v31, v4\n store notrap v4, v0+8";
    let foot = "v33 = iconst.i32 3\n v34 = icmp eq v4, v33\n trapnz v34, user1\n store notrap v40, v0+4";
    let text = turning("", top, foot);

    let (before, after, done) = taken(&text, Parts::ALL);

    assert_eq!(done.carried, 1, "{}", after.display());
    assert_same(&before, &after, &[&[HERE, 0, 2], &[HERE, 0, 9]], None);
    assert_eq!(outcome(&after, &[HERE, 0, 9], None).0, Ended::Trapped);
}

/// A load that may trap stands behind a store: moved before the loop it would trap with the store not yet done.
#[test]
fn a_load_that_may_trap_stays_behind_a_store() {
    let text = turning("", "store notrap v4, v0+8\n v31 = load.i32 v0+4\n v40 = iadd v5, v31", "");

    let (_, after, done) = taken(&text, Parts::ALL);

    assert!(!done.any(), "{}", after.display());
}

/// A load behind a conditional trap or a call is not certain to run when the loop is entered.
#[test]
fn a_load_behind_a_trap_or_a_call_stays() {
    let behind_a_trap = turning("", "trapz v2, user1\n v31 = load.i32 notrap v0+4\n v40 = iadd v5, v31", "");
    let behind_a_call = turning("", "call fn0(v4)\n v31 = load.i32 notrap v0+4\n v40 = iadd v5, v31", "");

    assert!(!taken(&behind_a_trap, Parts::ALL).2.any());
    assert!(!taken(&behind_a_call, Parts::ALL).2.any());
}

/// The loop is entered by a branch that also goes elsewhere: the moved load gets a block of its own on the way
/// in, and does not run on the other way.
#[test]
fn a_loop_entered_by_a_branch_gets_a_block_for_its_loads() {
    let text = "function u0:0(i32, i32, i32) -> i32 system_v {
        block0(v0: i32, v1: i32, v2: i32):
            v3 = iconst.i32 0
            brif v2, block1(v3), block2(v3)
        block1(v4: i32):
            v5 = load.i32 notrap v0+4
            v6 = iadd v4, v5
            v7 = icmp ult v6, v2
            brif v7, block1(v6), block2(v6)
        block2(v8: i32):
            return v8
        }";

    let (before, after, done) = taken(text, Parts::ALL);

    assert_eq!(done, Carried { known: 0, moved: 1, carried: 0, preheaders: 1 });
    let entry = after.layout.entry_block().unwrap();
    assert!(after.layout.block_insts(entry).all(|inst| !matches!(after.dfg.insts[inst], InstructionData::Load { .. })));
    assert_same(&before, &after, &[&[HERE, 0, 0], &[HERE, 0, 1], &[HERE, 0, 40_000]], None);
}
