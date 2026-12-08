use super::*;
use cranelift_codegen::entity::EntityRef;

fn parse(text: &str) -> Function {
    cranelift_reader::parse_functions(text).unwrap().pop().unwrap()
}

/// Threads the function with at most `copies` instructions copied onto an edge, and checks what is left.
fn threaded_within(text: &str, copies: usize) -> (Threaded, Function) {
    let mut func = parse(text);
    let threaded = thread(&mut func, Limits { copies });
    let flags = cranelift_codegen::settings::Flags::new(cranelift_codegen::settings::builder());
    cranelift_codegen::verify_function(&func, &flags).unwrap();
    (threaded, func)
}

fn threaded(text: &str) -> (Threaded, Function) {
    threaded_within(text, 2)
}

/// The numbers of the blocks the last instruction of block `number` names, in its order.
fn leaves_to(func: &Function, number: usize) -> Vec<usize> {
    let branch = func.layout.last_inst(Block::new(number)).unwrap();
    let calls = func.dfg.insts[branch].branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables);
    calls.iter().map(|call| call.block(&func.dfg.value_lists).index()).collect()
}

/// An `Option` made on two arms and matched after the join: `-1` is `None`, a byte is `Some`.
const MATCHED_AFTER_JOIN: &str = "function u0:0(i32, i32) -> i32 system_v {
    block0(v0: i32, v1: i32):
        brif v1, block1, block2
    block1:
        v2 = iconst.i32 -1
        jump block3(v2)
    block2:
        v3 = load.i8 notrap v0
        v4 = uextend.i32 v3
        jump block3(v4)
    block3(v5: i32):
        v6 = iconst.i32 -1
        v7 = icmp eq v5, v6
        brif v7, block4, block5
    block4:
        v8 = iconst.i32 0
        return v8
    block5:
        v9 = iadd v5, v0
        return v9
    }";

#[test]
fn each_arm_goes_to_the_arm_its_value_decides() {
    let (threaded, func) = threaded(MATCHED_AFTER_JOIN);
    assert_eq!(threaded, Threaded { edges: 2, copies: 0 });
    assert_eq!((leaves_to(&func, 1), leaves_to(&func, 2)), (vec![4], vec![5]));

    // The byte the `Some` arm read is what the arm after the test adds: it arrives as a parameter.
    assert_eq!(func.dfg.block_params(Block::new(5)).len(), 1);
}

/// Would catch an edge taken past a test on a value of which nothing is known.
#[test]
fn an_edge_that_decides_nothing_stays() {
    let text = MATCHED_AFTER_JOIN.replace("v3 = load.i8 notrap v0\n        v4 = uextend.i32 v3", "v4 = iadd v0, v1");
    let (threaded, func) = threaded(&text);
    assert_eq!(threaded.edges, 1);
    assert_eq!((leaves_to(&func, 1), leaves_to(&func, 2)), (vec![4], vec![3]));
}

/// The form before the mid-end: the constant goes through blocks that only pass it on, and the match is a
/// `select` of the arm's number and a `br_table`.
#[test]
fn a_constant_is_followed_through_forwarding_blocks_to_a_table_branch() {
    let (threaded, func) = threaded(
        "function u0:0(i32, i32) -> i32 system_v {
        block0(v0: i32, v1: i32):
            brif v1, block1, block2
        block1:
            v2 = iconst.i32 -1
            jump block6(v2, v0)
        block2:
            jump block6(v0, v1)
        block6(v20: i32, v21: i32):
            jump block3(v20, v21)
        block3(v5: i32, v22: i32):
            v6 = iconst.i32 -1
            v7 = icmp eq v5, v6
            v8 = iconst.i32 0
            v9 = iconst.i32 1
            v10 = select v7, v8, v9
            br_table v10, block7, [block4, block5]
        block4:
            return v22
        block5:
            v11 = iadd v5, v22
            return v11
        block7 cold:
            trap user1
        }",
    );
    assert_eq!(threaded.edges, 1);
    assert_eq!((leaves_to(&func, 1), leaves_to(&func, 2)), (vec![4], vec![6]));
}

/// Would catch a loop given a second entry: the first turn's test is decided, and the header must still be
/// entered.
#[test]
fn an_edge_is_not_taken_past_a_loop_header() {
    let (threaded, func) = threaded(
        "function u0:0(i32) -> i32 system_v {
        block0(v0: i32):
            v1 = iconst.i32 0
            jump block1(v1)
        block1(v2: i32):
            v3 = iconst.i32 10
            v4 = icmp ult v2, v3
            brif v4, block2, block3
        block2:
            v5 = iconst.i32 1
            v6 = iadd v2, v5
            jump block1(v6)
        block3:
            return v2
        }",
    );
    assert_eq!((threaded.edges, leaves_to(&func, 0)), (0, vec![1]));
}

/// A store ahead of the test is done on every way through the join, so the edge taken out carries a copy.
const STORE_BEFORE_TEST: &str = "function u0:0(i32, i32) -> i32 system_v {
    block0(v0: i32, v1: i32):
        brif v1, block1, block2
    block1:
        v2 = iconst.i32 0
        jump block3(v2)
    block2:
        jump block3(v1)
    block3(v5: i32):
        store notrap v5, v0
        brif v5, block4, block5
    block4:
        return v5
    block5:
        return v0
    }";

#[test]
fn what_the_join_did_is_copied_onto_the_edge() {
    let (threaded, func) = threaded(STORE_BEFORE_TEST);
    assert_eq!(threaded, Threaded { edges: 1, copies: 1 });

    // Block 1 now enters a block of its own that stores the constant and goes on to the decided arm.
    let [fresh] = leaves_to(&func, 1)[..] else {
        panic!("block 1 leaves by a jump");
    };
    let stores = func.layout.block_insts(Block::new(fresh)).filter(|&inst| func.dfg.insts[inst].opcode().can_store());
    assert_eq!((stores.count(), leaves_to(&func, fresh)), (1, vec![5]));
}

#[test]
fn an_edge_that_would_copy_more_than_the_limit_stays() {
    let (threaded, func) = threaded_within(STORE_BEFORE_TEST, 0);
    assert_eq!((threaded.edges, leaves_to(&func, 1)), (0, vec![3]));
}

/// Would catch a value of the join read where the edge's way and the old way meet again without a parameter
/// there: the verifier refuses a read its definition does not dominate.
#[test]
fn a_value_read_after_the_arms_meet_arrives_as_a_parameter() {
    let (threaded, func) = threaded(
        "function u0:0(i32, i32) -> i32 system_v {
        block0(v0: i32, v1: i32):
            brif v1, block1, block2
        block1:
            v2 = iconst.i32 0
            jump block3(v2, v1)
        block2:
            jump block3(v0, v0)
        block3(v5: i32, v6: i32):
            brif v5, block4, block5
        block4:
            jump block6
        block5:
            jump block6
        block6:
            v9 = iadd v5, v6
            return v9
        }",
    );
    assert_eq!((threaded.edges, leaves_to(&func, 1)), (1, vec![5]));
    assert_eq!(func.dfg.block_params(Block::new(6)).len(), 2);
}
