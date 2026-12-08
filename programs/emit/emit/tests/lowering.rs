//! The lowering's own rewrites (`patches/clif-to-wasm/0018` onwards), each with its switch on and off, on small
//! functions given as IR text. Each case states the body the lowering writes, and each rewrite has a case of the
//! neighbour it must leave alone.

use clif_to_wasm::wasm_encoder::{BlockType, Encode, Instruction as I, MemArg, MemArgTarget};
use clif_to_wasm::{
    BulkHelper, Config, Env, FuncIndex, GlobalIndex, MemoryInstruction, Name, Optimizations, Result, SymbolValue,
    compile_function,
};

/// Every callee is function 7 and every data symbol is at address `DATA`; nothing else is asked of the environment.
struct Callees;

impl Env for Callees {
    fn func_index(&mut self, _name: Name<'_>) -> Result<FuncIndex> {
        Ok(FuncIndex(7))
    }

    fn symbol_value(&mut self, _name: Name<'_>) -> Result<SymbolValue> {
        Ok(SymbolValue::Const(DATA))
    }
}

const DATA: u64 = 4096;

const STACK_POINTER: u32 = 3;

/// The default configuration with a stack pointer global, and `switch` set as given.
fn config(switch: impl Fn(&mut Optimizations)) -> Config {
    let mut config = Config::default();
    config.module.stack_pointer_global = Some(GlobalIndex(STACK_POINTER));
    switch(&mut config.opts);
    config
}

fn body(text: &str, config: &Config) -> Vec<u8> {
    let func = cranelift_reader::parse_functions(text).unwrap().pop().unwrap();
    compile_function(&func, config, &mut Callees).unwrap().body
}

/// As [`Callees`], but every callee is `memset`, written as `memory.fill`.
struct Fills;

impl Env for Fills {
    fn func_index(&mut self, _name: Name<'_>) -> Result<FuncIndex> {
        Ok(FuncIndex(7))
    }

    fn symbol_value(&mut self, _name: Name<'_>) -> Result<SymbolValue> {
        Ok(SymbolValue::Const(DATA))
    }

    fn memory_instruction(&mut self, _name: Name<'_>) -> Result<Option<MemoryInstruction>> {
        Ok(Some(MemoryInstruction::Fill))
    }
}

fn filled_body(text: &str, config: &Config) -> Vec<u8> {
    let func = cranelift_reader::parse_functions(text).unwrap().pop().unwrap();
    compile_function(&func, config, &mut Fills).unwrap().body
}

/// As [`Callees`], but every callee is `memcpy`, written as `memory.copy`, and every data symbol is read-only when
/// `read_only` says so.
struct Copies {
    read_only: bool,
}

impl Env for Copies {
    fn func_index(&mut self, _name: Name<'_>) -> Result<FuncIndex> {
        Ok(FuncIndex(7))
    }

    fn symbol_value(&mut self, _name: Name<'_>) -> Result<SymbolValue> {
        Ok(SymbolValue::Const(DATA))
    }

    fn memory_instruction(&mut self, _name: Name<'_>) -> Result<Option<MemoryInstruction>> {
        Ok(Some(MemoryInstruction::Copy))
    }

    fn read_only(&mut self, _name: Name<'_>) -> Result<bool> {
        Ok(self.read_only)
    }
}

fn copied_body(text: &str, config: &Config, read_only: bool) -> Vec<u8> {
    let func = cranelift_reader::parse_functions(text).unwrap().pop().unwrap();
    compile_function(&func, config, &mut Copies { read_only }).unwrap().body
}

fn encoded(instructions: &[I<'_>]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for instruction in instructions {
        instruction.encode(&mut bytes);
    }
    bytes
}

fn memarg(offset: u64) -> MemArg {
    MemArg { offset, align: 0, target: MemArgTarget::Memory(0), ordering: None }
}

const FIELD_LOAD: &str = "
function %f(i32) -> i32 {
block0(v0: i32):
    v1 = iconst.i32 8
    v2 = iadd v0, v1
    v3 = load.i32 v2+4
    return v3
}";

#[test]
fn a_constant_added_to_an_address_goes_into_the_offset() {
    let folded = body(FIELD_LOAD, &config(|_| {}));
    let added = body(FIELD_LOAD, &config(|opts| opts.fold_offsets = false));

    assert_eq!(folded, encoded(&[I::LocalGet(0), I::I32Load(memarg(12)), I::End]));
    assert_eq!(added, encoded(&[I::LocalGet(0), I::I32Const(8), I::I32Add, I::I32Load(memarg(4)), I::End]));
}

#[test]
fn a_constant_that_makes_the_offset_negative_stays_an_add() {
    let text = "
function %f(i32) -> i32 {
block0(v0: i32):
    v1 = iconst.i32 -8
    v2 = iadd v1, v0
    v3 = load.i32 v2+4
    return v3
}";

    let kept = body(text, &config(|_| {}));

    assert_eq!(kept, encoded(&[I::I32Const(-8), I::LocalGet(0), I::I32Add, I::I32Load(memarg(4)), I::End]));
}

#[test]
fn a_constant_added_to_a_slot_address_goes_into_the_slot_offset() {
    let text = "
function %f(i32) -> i32 {
    ss0 = explicit_slot 16, align = 8
block0(v0: i32):
    v1 = stack_addr.i32 ss0+4
    v2 = iconst.i32 8
    v3 = iadd v1, v2
    store v0, v3
    v4 = stack_addr.i32 ss0+12
    v5 = load.i32 v4
    return v5
}";

    let folded = body(text, &config(|_| {}));

    let frame = 1;
    let expected = encoded(&[
        I::GlobalGet(STACK_POINTER),
        I::I32Const(16),
        I::I32Sub,
        I::LocalTee(frame),
        I::LocalGet(0),
        I::I32Store(memarg(12)),
        I::LocalGet(frame),
        I::I32Load(memarg(12)),
        I::End,
    ]);
    assert_eq!(folded, expected);
}

const TWO_ARMS: &str = "
function %f(i32, i32) {
    sig0 = (i32)
    fn0 = %g sig0
block0(v0: i32, v1: i32):
    brif v0, block1, block2
block1:
    call fn0(v1)
    jump block3
block2:
    jump block3
block3:
    return
}";

#[test]
fn a_branch_to_the_code_that_follows_is_left_out() {
    let fallen = body(TWO_ARMS, &config(|_| {}));
    let branched = body(
        TWO_ARMS,
        &config(|opts| {
            opts.fall_through = false;
            opts.skip_empty_else = false;
            opts.trailing_return = false;
        }),
    );

    let expected = encoded(&[
        I::Block(BlockType::Empty),
        I::LocalGet(0),
        I::If(BlockType::Empty),
        I::LocalGet(1),
        I::Call(7),
        I::End,
        I::End,
        I::End,
    ]);
    assert_eq!(fallen, expected);
    let before = encoded(&[
        I::Block(BlockType::Empty),
        I::LocalGet(0),
        I::If(BlockType::Empty),
        I::LocalGet(1),
        I::Call(7),
        I::Br(1),
        I::Else,
        I::Br(1),
        I::End,
        I::End,
        I::Return,
        I::Unreachable,
        I::End,
    ]);
    assert_eq!(branched, before);
}

#[test]
fn a_branch_to_a_block_other_than_the_one_that_follows_stays() {
    let text = "
function %f(i32, i32) {
    sig0 = (i32)
    fn0 = %g sig0
block0(v0: i32, v1: i32):
    brif v0, block1, block2
block1:
    brif v1, block3, block4
block2:
    brif v1, block3, block4
block3:
    call fn0(v1)
    jump block4
block4:
    return
}";

    let kept = body(text, &config(|_| {}));

    // `block3` follows the two `if`s, so the edges to it run on; the edges to `block4` branch past it.
    let expected = encoded(&[
        I::Block(BlockType::Empty),
        I::Block(BlockType::Empty),
        I::LocalGet(0),
        I::If(BlockType::Empty),
        I::LocalGet(1),
        I::BrIf(1),
        I::Br(2),
        I::Else,
        I::LocalGet(1),
        I::BrIf(1),
        I::Br(2),
        I::End,
        I::End,
        I::LocalGet(1),
        I::Call(7),
        I::End,
        I::End,
    ]);
    assert_eq!(kept, expected);
}

#[test]
fn a_return_before_other_code_stays() {
    let text = "
function %f(i32) -> i32 {
block0(v0: i32):
    brif v0, block1, block2
block1:
    v1 = iconst.i32 1
    return v1
block2:
    v2 = iconst.i32 2
    return v2
}";

    let kept = body(text, &config(|_| {}));

    let expected = encoded(&[
        I::LocalGet(0),
        I::If(BlockType::Empty),
        I::I32Const(1),
        I::Return,
        I::End,
        I::I32Const(2),
        I::End,
    ]);
    assert_eq!(kept, expected);
}

const UNNAMED_SLOT: &str = "
function %f(i32) -> i32 {
    ss0 = explicit_slot 8, align = 8
block0(v0: i32):
    return v0
}";

#[test]
fn a_slot_no_live_instruction_names_takes_no_frame() {
    let frameless = body(UNNAMED_SLOT, &config(|_| {}));
    let framed = body(UNNAMED_SLOT, &config(|opts| opts.frame_by_reference = false));

    assert_eq!(frameless, encoded(&[I::LocalGet(0), I::End]));
    assert_ne!(framed, frameless);
}

const CALL_WITH_FRAME: &str = "
function %f(i32) {
    ss0 = explicit_slot 8, align = 8
    sig0 = (i32)
    fn0 = %g sig0
block0(v0: i32):
    v1 = stack_addr.i32 ss0
    store v0, v1
    call fn0(v1)
    return
}";

#[test]
fn a_function_that_calls_writes_its_frame_back_to_the_stack_pointer() {
    let written = body(CALL_WITH_FRAME, &config(|_| {}));

    let frame = 1;
    let expected = encoded(&[
        I::GlobalGet(STACK_POINTER),
        I::I32Const(16),
        I::I32Sub,
        I::LocalTee(frame),
        I::GlobalSet(STACK_POINTER),
        I::LocalGet(frame),
        I::LocalGet(0),
        I::I32Store(memarg(0)),
        I::LocalGet(frame),
        I::Call(7),
        I::LocalGet(frame),
        I::I32Const(16),
        I::I32Add,
        I::GlobalSet(STACK_POINTER),
        I::End,
    ]);
    assert_eq!(written, expected);
}

const LEAF_WITH_FRAME: &str = "
function %f(i32) -> i32 {
    ss0 = explicit_slot 8, align = 8
block0(v0: i32):
    v1 = stack_addr.i32 ss0
    store v0, v1
    v2 = load.i32 v1
    return v2
}";

#[test]
fn a_function_that_calls_nothing_keeps_its_frame_without_moving_the_stack_pointer() {
    let leaf = body(LEAF_WITH_FRAME, &config(|_| {}));
    let written = body(LEAF_WITH_FRAME, &config(|opts| opts.leaf_frames = false));

    let frame = 1;
    let expected = encoded(&[
        I::GlobalGet(STACK_POINTER),
        I::I32Const(16),
        I::I32Sub,
        I::LocalTee(frame),
        I::LocalGet(0),
        I::I32Store(memarg(0)),
        I::LocalGet(frame),
        I::I32Load(memarg(0)),
        I::End,
    ]);
    assert_eq!(leaf, expected);
    assert_ne!(written, leaf);
}

const COUNTED_LOOP: &str = "
function %f(i32) {
block0(v0: i32):
    jump block1
block1:
    v1 = load.i32 v0
    brif v1, block1, block2
block2:
    return
}";

#[test]
fn a_branch_whose_taken_edge_is_only_a_br_is_a_br_if() {
    let branched = body(COUNTED_LOOP, &config(|_| {}));
    let nested = body(COUNTED_LOOP, &config(|opts| opts.branch_if = false));

    let expected = encoded(&[
        I::Loop(BlockType::Empty),
        I::LocalGet(0),
        I::I32Load(memarg(0)),
        I::BrIf(0),
        I::Return,
        I::End,
        I::Unreachable,
        I::End,
    ]);
    assert_eq!(branched, expected);
    assert_ne!(nested, branched);
}

#[test]
fn a_taken_edge_that_moves_a_block_argument_stays_an_if() {
    let text = "
function %f(i32) -> i32 {
block0(v0: i32):
    v1 = iconst.i32 7
    brif v0, block2(v1), block1
block1:
    v2 = load.i32 v0
    jump block2(v2)
block2(v3: i32):
    return v3
}";

    let kept = body(text, &config(|_| {}));

    let parameter = 1;
    let expected = encoded(&[
        I::Block(BlockType::Empty),
        I::LocalGet(0),
        I::If(BlockType::Empty),
        I::I32Const(7),
        I::LocalSet(parameter),
        I::Else,
        I::LocalGet(0),
        I::I32Load(memarg(0)),
        I::LocalSet(parameter),
        I::End,
        I::End,
        I::LocalGet(parameter),
        I::End,
    ]);
    assert_eq!(kept, expected);
}

const TRAP_ARM: &str = "
function %f(i32) -> i32 {
block0(v0: i32):
    brif v0, block1, block2
block1:
    trap user2
block2:
    v1 = load.i32 v0
    return v1
}";

#[test]
fn an_else_edge_after_a_then_arm_that_traps_follows_the_if() {
    let after = body(TRAP_ARM, &config(|_| {}));
    let inside = body(TRAP_ARM, &config(|opts| opts.exit_then_arm = false));

    let expected = encoded(&[
        I::LocalGet(0),
        I::If(BlockType::Empty),
        I::Unreachable,
        I::End,
        I::LocalGet(0),
        I::I32Load(memarg(0)),
        I::End,
    ]);
    assert_eq!(after, expected);
    let before = encoded(&[
        I::LocalGet(0),
        I::If(BlockType::Empty),
        I::Unreachable,
        I::Else,
        I::LocalGet(0),
        I::I32Load(memarg(0)),
        I::Return,
        I::End,
        I::Unreachable,
        I::End,
    ]);
    assert_eq!(inside, before);
}

const TABLE_IN_LOOP: &str = "
function %f(i32) -> i32 {
block0(v0: i32):
    v5 = iconst.i32 9
    jump block1
block1:
    v1 = load.i32 v0
    br_table v1, block2, [block1, block3(v5)]
block2:
    v2 = iconst.i32 2
    return v2
block3(v4: i32):
    return v4
}";

#[test]
fn a_table_entry_whose_edge_is_only_a_br_names_the_br_label() {
    let direct = body(TABLE_IN_LOOP, &config(|_| {}));
    let wrapped = body(TABLE_IN_LOOP, &config(|opts| opts.br_table_direct = false));

    // The back edge to the loop is taken straight from the table (depth 2, the `loop`); the default edge, written
    // in place, and the edge that moves `9` into `v4` each keep a `block` of their own.
    let parameter = 1;
    let expected = encoded(&[
        I::Loop(BlockType::Empty),
        I::Block(BlockType::Empty),
        I::Block(BlockType::Empty),
        I::LocalGet(0),
        I::I32Load(memarg(0)),
        I::BrTable(vec![2, 1].into(), 0),
        I::End,
        I::I32Const(2),
        I::Return,
        I::End,
        I::I32Const(9),
        I::LocalTee(parameter),
        I::Return,
        I::End,
        I::Unreachable,
        I::End,
    ]);
    assert_eq!(direct, expected);

    // Switched off, the back edge lands in a third `block` and branches from there.
    let before = encoded(&[
        I::Loop(BlockType::Empty),
        I::Block(BlockType::Empty),
        I::Block(BlockType::Empty),
        I::Block(BlockType::Empty),
        I::LocalGet(0),
        I::I32Load(memarg(0)),
        I::BrTable(vec![1, 2].into(), 0),
        I::End,
        I::I32Const(2),
        I::Return,
        I::End,
        I::Br(1),
        I::End,
        I::I32Const(9),
        I::LocalTee(parameter),
        I::Return,
        I::End,
        I::Unreachable,
        I::End,
    ]);
    assert_eq!(wrapped, before);
}

const SYMBOL_READ_TWICE: &str = "
function %f() -> i32 {
    gv0 = symbol %data
block0:
    v0 = symbol_value.i32 gv0
    v1 = load.i32 v0
    v2 = load.i32 v0+4
    v3 = iadd v1, v2
    return v3
}";

#[test]
fn a_data_address_used_twice_is_written_at_each_use() {
    let written = body(SYMBOL_READ_TWICE, &config(|_| {}));
    let held = body(SYMBOL_READ_TWICE, &config(|opts| opts.remat_symbols = false));

    let address = DATA as i32;
    let expected = encoded(&[
        I::I32Const(address),
        I::I32Load(memarg(0)),
        I::I32Const(address),
        I::I32Load(memarg(4)),
        I::I32Add,
        I::End,
    ]);
    assert_eq!(written, expected);
    let local = 0;
    let before = encoded(&[
        I::I32Const(address),
        I::LocalTee(local),
        I::I32Load(memarg(0)),
        I::LocalGet(local),
        I::I32Load(memarg(4)),
        I::I32Add,
        I::End,
    ]);
    assert_eq!(held, before);
}

const THREAD_LOCAL_READ_TWICE: &str = "
function %f() -> i32 {
    gv0 = symbol tls %data
block0:
    v0 = tls_value.i32 gv0
    v1 = load.i32 v0
    v2 = load.i32 v0+4
    v3 = iadd v1, v2
    return v3
}";

#[test]
fn a_thread_local_address_used_twice_stays_in_a_local() {
    let tls_base = 5;
    let mut with_tls = config(|_| {});
    with_tls.module.tls_base_global = Some(GlobalIndex(tls_base));
    let kept = body(THREAD_LOCAL_READ_TWICE, &with_tls);

    // Its address is a `global.get` and an add: two instructions more than the `local.get` at each use.
    let local = 0;
    let expected = encoded(&[
        I::GlobalGet(tls_base),
        I::I32Const(DATA as i32),
        I::I32Add,
        I::LocalTee(local),
        I::I32Load(memarg(0)),
        I::LocalGet(local),
        I::I32Load(memarg(4)),
        I::I32Add,
        I::End,
    ]);
    assert_eq!(kept, expected);
}

const BOTH_ARMS_EMPTY: &str = "
function %f(i32, i32) -> i32 {
block0(v0: i32, v1: i32):
    brif v0, block1, block2
block1:
    jump block2
block2:
    return v1
}";

#[test]
fn an_if_whose_arms_are_both_empty_is_a_drop() {
    let dropped = body(BOTH_ARMS_EMPTY, &config(|_| {}));
    let kept = body(BOTH_ARMS_EMPTY, &config(|opts| opts.drop_empty_if = false));

    // Both edges run on into `block2`, so neither arm writes anything.
    let expected = encoded(&[
        I::Block(BlockType::Empty),
        I::LocalGet(0),
        I::Drop,
        I::End,
        I::LocalGet(1),
        I::End,
    ]);
    assert_eq!(dropped, expected);
    let before = encoded(&[
        I::Block(BlockType::Empty),
        I::LocalGet(0),
        I::If(BlockType::Empty),
        I::End,
        I::End,
        I::LocalGet(1),
        I::End,
    ]);
    assert_eq!(kept, before);
}

#[test]
fn an_if_with_code_in_an_arm_stays() {
    let text = "
function %f(i32, i32) -> i32 {
    sig0 = (i32)
    fn0 = %g sig0
block0(v0: i32, v1: i32):
    brif v0, block1, block2
block1:
    call fn0(v1)
    jump block2
block2:
    return v1
}";
    let kept = body(text, &config(|_| {}));

    let expected = encoded(&[
        I::Block(BlockType::Empty),
        I::LocalGet(0),
        I::If(BlockType::Empty),
        I::LocalGet(1),
        I::Call(7),
        I::End,
        I::End,
        I::LocalGet(1),
        I::End,
    ]);
    assert_eq!(kept, expected);
}

#[test]
fn a_small_constant_fill_is_a_store() {
    let text = "
function %f(i32) {
    sig0 = (i32, i32, i32) -> i32
    fn0 = %memset sig0
block0(v0: i32):
    v1 = iconst.i32 0
    v2 = iconst.i32 8
    v3 = iadd v0, v2
    v4 = call fn0(v3, v1, v2)
    return
}";
    let stored = filled_body(text, &config(|_| {}));
    let filled = filled_body(text, &config(|opts| opts.small_fills = false));

    let expected = encoded(&[I::LocalGet(0), I::I64Const(0), I::I64Store(memarg(8)), I::End]);
    assert_eq!(stored, expected);
    let before = encoded(&[
        I::LocalGet(0),
        I::I32Const(8),
        I::I32Add,
        I::I32Const(0),
        I::I32Const(8),
        I::MemoryFill(0),
        I::End,
    ]);
    assert_eq!(filled, before);
}

#[test]
fn a_fill_of_six_bytes_is_two_stores_of_the_byte_repeated() {
    let text = "
function %f(i32) {
    sig0 = (i32, i32, i32) -> i32
    fn0 = %memset sig0
block0(v0: i32):
    v1 = iconst.i32 128
    v2 = iconst.i32 6
    v3 = call fn0(v0, v1, v2)
    return
}";
    let stored = filled_body(text, &config(|_| {}));

    let expected = encoded(&[
        I::LocalGet(0),
        I::LocalTee(1),
        I::I32Const(0x8080_8080_u32 as i32),
        I::I32Store(memarg(0)),
        I::LocalGet(1),
        I::I32Const(0x8080),
        I::I32Store16(memarg(4)),
        I::End,
    ]);
    assert_eq!(stored, expected);
}

#[test]
fn a_fill_of_a_length_not_known_or_whose_result_is_used_stays_a_fill() {
    let unknown_length = "
function %f(i32, i32) {
    sig0 = (i32, i32, i32) -> i32
    fn0 = %memset sig0
block0(v0: i32, v1: i32):
    v2 = iconst.i32 0
    v3 = call fn0(v0, v2, v1)
    return
}";
    let used = "
function %f(i32) -> i32 {
    sig0 = (i32, i32, i32) -> i32
    fn0 = %memset sig0
block0(v0: i32):
    v1 = iconst.i32 0
    v2 = iconst.i32 8
    v3 = call fn0(v0, v1, v2)
    return v3
}";
    let unknown = filled_body(unknown_length, &config(|_| {}));
    let kept = filled_body(used, &config(|_| {}));

    let expected = encoded(&[I::LocalGet(0), I::I32Const(0), I::LocalGet(1), I::MemoryFill(0), I::End]);
    assert_eq!(unknown, expected);
    let fill = encoded(&[I::MemoryFill(0)]);
    let kept_fill = kept.windows(fill.len()).any(|bytes| bytes == fill.as_slice());
    assert!(kept_fill, "a fill whose destination is used stays `memory.fill`: {kept:02x?}");
}

#[test]
fn a_small_fill_of_a_byte_not_known_repeats_the_byte_by_a_multiplication() {
    let text = "
function %f(i32, i32) {
    sig0 = (i32, i32, i32) -> i32
    fn0 = %memset sig0
block0(v0: i32, v1: i32):
    v2 = iconst.i32 8
    v3 = call fn0(v0, v1, v2)
    return
}";
    let stored = filled_body(text, &config(|_| {}));
    let filled = filled_body(text, &config(|opts| opts.splat_fills = false));

    let expected = encoded(&[
        I::LocalGet(0),
        I::LocalGet(1),
        I::I64ExtendI32U,
        I::I64Const(0xff),
        I::I64And,
        I::I64Const(0x0101_0101_0101_0101),
        I::I64Mul,
        I::I64Store(memarg(0)),
        I::End,
    ]);
    assert_eq!(stored, expected);
    let before = encoded(&[I::LocalGet(0), I::LocalGet(1), I::I32Const(8), I::MemoryFill(0), I::End]);
    assert_eq!(filled, before);
}

#[test]
fn a_fill_of_six_bytes_not_known_holds_the_repeated_byte_for_both_stores() {
    let text = "
function %f(i32, i32) {
    sig0 = (i32, i32, i32) -> i32
    fn0 = %memset sig0
block0(v0: i32, v1: i32):
    v2 = iconst.i32 6
    v3 = call fn0(v0, v1, v2)
    return
}";
    let stored = filled_body(text, &config(|_| {}));

    let expected = encoded(&[
        I::LocalGet(0),
        I::LocalGet(1),
        I::I32Const(0xff),
        I::I32And,
        I::I32Const(0x0101_0101),
        I::I32Mul,
        I::LocalSet(3),
        I::LocalTee(2),
        I::LocalGet(3),
        I::I32Store(memarg(0)),
        I::LocalGet(2),
        I::LocalGet(3),
        I::I32Store16(memarg(4)),
        I::End,
    ]);
    assert_eq!(stored, expected);
}

const COPY_OF_A_LENGTH_NOT_KNOWN: &str = "
function %f(i32, i32, i32) {
    sig0 = (i32, i32, i32) -> i32
    fn0 = %memcpy sig0
block0(v0: i32, v1: i32, v2: i32):
    v3 = call fn0(v0, v1, v2)
    return
}";

#[test]
fn a_copy_of_a_length_not_known_is_loads_and_stores_up_to_sixteen_bytes() {
    let tested = copied_body(COPY_OF_A_LENGTH_NOT_KNOWN, &config(|_| {}), false);
    let copied = copied_body(COPY_OF_A_LENGTH_NOT_KNOWN, &config(|opts| opts.short_copies = false), false);

    // Locals: 3 the destination, 4 the source, 5 the length, 6 a piece's place.
    let mut expected = vec![
        I::LocalGet(0),
        I::LocalGet(1),
        I::LocalGet(2),
        I::LocalSet(5),
        I::LocalSet(4),
        I::LocalSet(3),
        I::LocalGet(5),
        I::I32Const(16),
        I::I32GtU,
        I::If(BlockType::Empty),
        I::LocalGet(3),
        I::LocalGet(4),
        I::LocalGet(5),
        I::MemoryCopy { src_mem: 0, dst_mem: 0 },
        I::Else,
    ];
    let widths = [
        (8, I::I64Load(memarg(0)), I::I64Store(memarg(0))),
        (4, I::I32Load(memarg(0)), I::I32Store(memarg(0))),
    ];
    for (width, load, store) in widths {
        expected.extend([
            I::LocalGet(5),
            I::I32Const(width),
            I::I32GeU,
            I::If(BlockType::Empty),
            I::LocalGet(3),
            I::LocalGet(4),
            load.clone(),
            I::LocalGet(5),
            I::I32Const(width),
            I::I32Sub,
            I::LocalTee(6),
            I::LocalGet(3),
            I::I32Add,
            I::LocalGet(4),
            I::LocalGet(6),
            I::I32Add,
            load,
            store.clone(),
            store,
            I::Else,
        ]);
    }
    expected.extend([
        I::LocalGet(5),
        I::If(BlockType::Empty),
        I::LocalGet(3),
        I::LocalGet(4),
        I::I32Load8U(memarg(0)),
    ]);
    for operation in [I::I32Sub, I::I32ShrU] {
        expected.extend([
            I::LocalGet(5),
            I::I32Const(1),
            operation,
            I::LocalTee(6),
            I::LocalGet(3),
            I::I32Add,
            I::LocalGet(4),
            I::LocalGet(6),
            I::I32Add,
            I::I32Load8U(memarg(0)),
        ]);
    }
    expected.extend([
        I::I32Store8(memarg(0)),
        I::I32Store8(memarg(0)),
        I::I32Store8(memarg(0)),
        I::End,
        I::End,
        I::End,
        I::End,
        I::End,
    ]);
    assert_eq!(tested, encoded(&expected));
    let before = encoded(&[
        I::LocalGet(0),
        I::LocalGet(1),
        I::LocalGet(2),
        I::MemoryCopy { src_mem: 0, dst_mem: 0 },
        I::End,
    ]);
    assert_eq!(copied, before);
}

#[test]
fn a_copy_of_a_constant_length_stays_memory_copy() {
    let text = "
function %f(i32, i32) {
    sig0 = (i32, i32, i32) -> i32
    fn0 = %memcpy sig0
block0(v0: i32, v1: i32):
    v2 = iconst.i32 24
    v3 = call fn0(v0, v1, v2)
    return
}";
    let tested = copied_body(text, &config(|_| {}), false);

    let expected = encoded(&[
        I::LocalGet(0),
        I::LocalGet(1),
        I::I32Const(24),
        I::MemoryCopy { src_mem: 0, dst_mem: 0 },
        I::End,
    ]);
    assert_eq!(tested, expected);
}

const TABLE_COPIED_THEN_READ: &str = "
function %f(i32) -> i32 {
    ss0 = explicit_slot 16
    gv0 = symbol %table
    sig0 = (i32, i32, i32) -> i32
    fn0 = %memcpy sig0
block0(v0: i32):
    v1 = stack_addr.i32 ss0
    v2 = symbol_value.i32 gv0
    v3 = iconst.i32 16
    v4 = call fn0(v1, v2, v3)
    v5 = iadd v1, v0
    v6 = uload8.i32 v5
    return v6
}";

#[test]
fn a_slot_only_a_copy_of_read_only_data_fills_is_read_from_the_data() {
    let read = copied_body(TABLE_COPIED_THEN_READ, &config(|_| {}), true);
    let copied = copied_body(TABLE_COPIED_THEN_READ, &config(|opts| opts.const_slots = false), true);

    // No copy, no slot, so no frame: the load reads the table.
    let expected = encoded(&[I::I32Const(DATA as i32), I::LocalGet(0), I::I32Add, I::I32Load8U(memarg(0)), I::End]);
    assert_eq!(read, expected);
    let copy = encoded(&[I::MemoryCopy { src_mem: 0, dst_mem: 0 }]);
    let kept_copy = copied.windows(copy.len()).any(|bytes| bytes == copy.as_slice());
    assert!(kept_copy, "with the switch off the copy stays: {copied:02x?}");
}

#[test]
fn a_slot_copied_from_writable_data_or_also_stored_to_keeps_its_copy() {
    let stored = "
function %f(i32) -> i32 {
    ss0 = explicit_slot 16
    gv0 = symbol %table
    sig0 = (i32, i32, i32) -> i32
    fn0 = %memcpy sig0
block0(v0: i32):
    v1 = stack_addr.i32 ss0
    v2 = symbol_value.i32 gv0
    v3 = iconst.i32 16
    v4 = call fn0(v1, v2, v3)
    store.i32 v0, v1+4
    v5 = iadd v1, v0
    v6 = uload8.i32 v5
    return v6
}";
    let writable = copied_body(TABLE_COPIED_THEN_READ, &config(|_| {}), false);
    let written_to = copied_body(stored, &config(|_| {}), true);

    let copy = encoded(&[I::MemoryCopy { src_mem: 0, dst_mem: 0 }]);
    for body in [writable, written_to] {
        let kept_copy = body.windows(copy.len()).any(|bytes| bytes == copy.as_slice());
        assert!(kept_copy, "the copy stays: {body:02x?}");
    }
}

/// The bytes every data symbol holds for [`Constants`].
const TABLE: [u8; 16] = [0x10, 0, 0, 0, 0x14, 0, 0, 0, 0x08, 0xf0, 0, 0, 0, 0, 0, 0];

/// As [`Callees`], but every data symbol holds [`TABLE`], whose bytes the environment gives when `read_only` says so.
struct Constants {
    read_only: bool,
}

impl Env for Constants {
    fn func_index(&mut self, _name: Name<'_>) -> Result<FuncIndex> {
        Ok(FuncIndex(7))
    }

    fn symbol_value(&mut self, _name: Name<'_>) -> Result<SymbolValue> {
        Ok(SymbolValue::Const(DATA))
    }

    fn read_only_bytes(&mut self, _name: Name<'_>, offset: i64, width: u8) -> Result<Option<u64>> {
        let start = usize::try_from(offset).unwrap();
        let end = start + usize::from(width);
        let given = self.read_only && end <= TABLE.len();
        if !given {
            return Ok(None);
        }
        let mut bytes = [0u8; 8];
        bytes[..usize::from(width)].copy_from_slice(&TABLE[start..end]);
        Ok(Some(u64::from_le_bytes(bytes)))
    }
}

fn constant_body(text: &str, config: &Config, read_only: bool) -> Vec<u8> {
    let func = cranelift_reader::parse_functions(text).unwrap().pop().unwrap();
    compile_function(&func, config, &mut Constants { read_only }).unwrap().body
}

const READ_FROM_DATA: &str = "
function %f() -> i32 {
    gv0 = symbol %data
block0:
    v0 = symbol_value.i32 gv0
    v1 = iconst.i32 1
    v2 = iadd v0, v1
    v3 = load.i32 v2+3
    v4 = sload8.i32 v2+8
    v5 = iadd v3, v4
    return v5
}";

#[test]
fn a_load_of_read_only_data_at_a_known_address_is_the_value_read() {
    let constant = constant_body(READ_FROM_DATA, &config(|_| {}), true);
    let loaded = constant_body(READ_FROM_DATA, &config(|opts| opts.const_loads = false), true);

    // The word at 4 is 0x14; the byte at 9 is 0xf0, extended by its sign.
    let expected = encoded(&[I::I32Const(0x14), I::I32Const(-0x10), I::I32Add, I::End]);
    assert_eq!(constant, expected);
    let load = encoded(&[I::I32Load(memarg(3))]);
    let kept_load = loaded.windows(load.len()).any(|bytes| bytes == load.as_slice());
    assert!(kept_load, "with the switch off the loads stay: {loaded:02x?}");
}

const READ_AT_AN_INDEX: &str = "
function %f(i32) -> i32 {
    gv0 = symbol %data
block0(v0: i32):
    v1 = symbol_value.i32 gv0
    v2 = iadd v1, v0
    v3 = uload8.i32 v2
    return v3
}";

#[test]
fn a_load_of_data_not_read_only_or_at_an_index_stays_a_load() {
    let writable = constant_body(READ_FROM_DATA, &config(|_| {}), false);
    let indexed = constant_body(READ_AT_AN_INDEX, &config(|_| {}), true);

    let load = encoded(&[I::I32Load(memarg(3))]);
    let kept_load = writable.windows(load.len()).any(|bytes| bytes == load.as_slice());
    assert!(kept_load, "a load of data the environment gives no bytes for stays: {writable:02x?}");
    let byte = encoded(&[I::I32Load8U(memarg(0))]);
    let kept_byte = indexed.windows(byte.len()).any(|bytes| bytes == byte.as_slice());
    assert!(kept_byte, "a load at an index stays: {indexed:02x?}");
}

/// As [`Copies`] over writable data, but the environment defines a short-copy helper, function 9.
struct CopyHelper;

impl Env for CopyHelper {
    fn func_index(&mut self, _name: Name<'_>) -> Result<FuncIndex> {
        Ok(FuncIndex(7))
    }

    fn symbol_value(&mut self, _name: Name<'_>) -> Result<SymbolValue> {
        Ok(SymbolValue::Const(DATA))
    }

    fn memory_instruction(&mut self, _name: Name<'_>) -> Result<Option<MemoryInstruction>> {
        Ok(Some(MemoryInstruction::Copy))
    }

    fn bulk_helper(&mut self, helper: BulkHelper) -> Result<Option<FuncIndex>> {
        let defined = helper == BulkHelper::ShortCopy;
        Ok(defined.then_some(FuncIndex(9)))
    }
}

const COPY_RETURNED: &str = "
function %f(i32, i32, i32) -> i32 {
    sig0 = (i32, i32, i32) -> i32
    fn0 = %memcpy sig0
block0(v0: i32, v1: i32, v2: i32):
    v3 = call fn0(v0, v1, v2)
    return v3
}";

#[test]
fn a_short_copy_calls_the_helper_the_environment_defines() {
    let func = cranelift_reader::parse_functions(COPY_OF_A_LENGTH_NOT_KNOWN).unwrap().pop().unwrap();
    let dropped = compile_function(&func, &config(|_| {}), &mut CopyHelper).unwrap().body;
    let written_out = compile_function(&func, &config(|opts| opts.short_copies_helper = false), &mut CopyHelper).unwrap().body;
    let func = cranelift_reader::parse_functions(COPY_RETURNED).unwrap().pop().unwrap();
    let returned = compile_function(&func, &config(|_| {}), &mut CopyHelper).unwrap().body;
    let without_helper = copied_body(COPY_OF_A_LENGTH_NOT_KNOWN, &config(|_| {}), false);

    let operands = [I::LocalGet(0), I::LocalGet(1), I::LocalGet(2), I::Call(9)];
    let expected = encoded(&[&operands[..], &[I::Drop, I::End]].concat());
    assert_eq!(dropped, expected);
    let expected = encoded(&[&operands[..], &[I::End]].concat());
    assert_eq!(returned, expected);
    assert_eq!(written_out, without_helper, "with the switch off, or no helper, the copy is written at the site");
}

/// As [`Fills`], but the environment defines a short-fill helper, function 9.
struct FillHelper;

impl Env for FillHelper {
    fn func_index(&mut self, _name: Name<'_>) -> Result<FuncIndex> {
        Ok(FuncIndex(7))
    }

    fn symbol_value(&mut self, _name: Name<'_>) -> Result<SymbolValue> {
        Ok(SymbolValue::Const(DATA))
    }

    fn memory_instruction(&mut self, _name: Name<'_>) -> Result<Option<MemoryInstruction>> {
        Ok(Some(MemoryInstruction::Fill))
    }

    fn bulk_helper(&mut self, helper: BulkHelper) -> Result<Option<FuncIndex>> {
        let defined = helper == BulkHelper::ShortFill;
        Ok(defined.then_some(FuncIndex(9)))
    }
}

const FILL_OF_A_LENGTH_NOT_KNOWN: &str = "
function %f(i32, i32) {
    sig0 = (i32, i32, i32) -> i32
    fn0 = %memset sig0
block0(v0: i32, v1: i32):
    v2 = iconst.i32 0
    v3 = call fn0(v0, v2, v1)
    return
}";

const FILL_OF_EIGHT_BYTES: &str = "
function %f(i32) {
    sig0 = (i32, i32, i32) -> i32
    fn0 = %memset sig0
block0(v0: i32):
    v1 = iconst.i32 0
    v2 = iconst.i32 8
    v3 = call fn0(v0, v1, v2)
    return
}";

fn fill_helper_body(text: &str, config: &Config) -> Vec<u8> {
    let func = cranelift_reader::parse_functions(text).unwrap().pop().unwrap();
    compile_function(&func, config, &mut FillHelper).unwrap().body
}

#[test]
fn a_fill_of_a_length_not_known_calls_the_helper_the_environment_defines() {
    let called = fill_helper_body(FILL_OF_A_LENGTH_NOT_KNOWN, &config(|_| {}));
    let switched_off = fill_helper_body(FILL_OF_A_LENGTH_NOT_KNOWN, &config(|opts| opts.short_fills = false));

    let expected = encoded(&[I::LocalGet(0), I::I32Const(0), I::LocalGet(1), I::Call(9), I::Drop, I::End]);
    assert_eq!(called, expected);
    let filled = encoded(&[I::LocalGet(0), I::I32Const(0), I::LocalGet(1), I::MemoryFill(0), I::End]);
    assert_eq!(switched_off, filled, "with the switch off the fill stays `memory.fill`");
}

#[test]
fn a_fill_of_a_constant_length_does_not_call_the_helper() {
    let with_helper = fill_helper_body(FILL_OF_EIGHT_BYTES, &config(|_| {}));
    let without_helper = filled_body(FILL_OF_EIGHT_BYTES, &config(|_| {}));

    assert_eq!(with_helper, without_helper, "a constant length is the small fill's, helper or not");
}

const MATCH_OF_TWO: &str = "
function %f(i32) -> i32 {
block0(v0: i32):
    br_table v0, block3, [block1, block2]
block1:
    v1 = iconst.i32 10
    return v1
block2:
    v2 = iconst.i32 20
    return v2
block3 cold:
    trap user1
}";

const BRIF_OF_TWO: &str = "
function %f(i32) -> i32 {
block0(v0: i32):
    brif v0, block2, block1
block1:
    v1 = iconst.i32 10
    return v1
block2:
    v2 = iconst.i32 20
    return v2
}";

const MATCH_WITH_A_DEFAULT: &str = "
function %f(i32) -> i32 {
block0(v0: i32):
    br_table v0, block3, [block1, block2]
block1:
    v1 = iconst.i32 10
    return v1
block2:
    v2 = iconst.i32 20
    return v2
block3 cold:
    trap user2
}";

const MATCH_OF_THREE: &str = "
function %f(i32) -> i32 {
block0(v0: i32):
    br_table v0, block4, [block1, block2, block3]
block1:
    v1 = iconst.i32 10
    return v1
block2:
    v2 = iconst.i32 20
    return v2
block3:
    v3 = iconst.i32 30
    return v3
block4 cold:
    trap user1
}";

const MATCH_OF_ONE_CASE_AND_TWO: &str = "
function %f(i32) -> i32 {
block0(v0: i32):
    br_table v0, block3, [block1, block3, block2, block2]
block1:
    v1 = iconst.i32 10
    return v1
block2:
    v2 = iconst.i32 20
    return v2
block3 cold:
    trap user1
}";

const RANGE_TEST_INTO_UNREACHABLE: &str = "
function %f(i64) -> i32 {
block0(v0: i64):
    v1 = iconst.i64 0xffff_ffff
    v3 = icmp ugt v0, v1
    brif v3, block2, block1
block1:
    v2 = iconst.i32 10
    return v2
block2 cold:
    trap user1
}";

const JUMP_ONLY: &str = "
function %f(i64) -> i32 {
block0(v0: i64):
    jump block1
block1:
    v2 = iconst.i32 10
    return v2
}";

#[test]
fn a_table_of_two_whose_default_is_unreachable_is_one_branch() {
    let rewritten = body(MATCH_OF_TWO, &config(|_| {}));
    let kept = body(MATCH_OF_TWO, &config(|opts| opts.unreachable_edges = false));

    assert_eq!(rewritten, body(BRIF_OF_TWO, &config(|_| {})));
    let kept_table = kept.contains(&0x0e);
    assert!(kept_table, "with the switch off the table stays: {kept:02x?}");
}

#[test]
fn a_table_with_a_reachable_default_or_three_destinations_stays_a_table() {
    let with_default = body(MATCH_WITH_A_DEFAULT, &config(|_| {}));
    let of_three = body(MATCH_OF_THREE, &config(|opts| opts.unreachable_chains = false));

    assert_eq!(with_default, body(MATCH_WITH_A_DEFAULT, &config(|opts| opts.unreachable_edges = false)));
    assert_eq!(of_three, body(MATCH_OF_THREE, &config(|opts| opts.unreachable_edges = false)));
}

const CHAIN_OF_THREE: &str = "
function %f(i32) -> i32 {
block0(v0: i32):
    brif v0, block5, block1
block5:
    v4 = iconst.i32 1
    v5 = icmp eq v0, v4
    brif v5, block2, block3
block1:
    v1 = iconst.i32 10
    return v1
block2:
    v2 = iconst.i32 20
    return v2
block3:
    v3 = iconst.i32 30
    return v3
}";

#[test]
fn a_table_of_three_whose_default_is_unreachable_is_a_chain_of_tests() {
    let rewritten = body(MATCH_OF_THREE, &config(|_| {}));

    assert_eq!(rewritten, body(CHAIN_OF_THREE, &config(|_| {})));
}

#[test]
fn a_destination_of_one_case_is_tested_for_that_case() {
    let rewritten = body(MATCH_OF_ONE_CASE_AND_TWO, &config(|_| {}));

    // Case 0 alone goes to block1: the index itself is the condition, as in the brif written by hand.
    assert_eq!(rewritten, body(BRIF_OF_TWO, &config(|_| {})));
}

#[test]
fn a_branch_into_unreachable_is_a_jump() {
    let rewritten = body(RANGE_TEST_INTO_UNREACHABLE, &config(|_| {}));

    assert_eq!(rewritten, body(JUMP_ONLY, &config(|_| {})));
}

const JUMP_WITH_AN_ARGUMENT: &str = "
function %f(i32) -> i32 {
block0(v0: i32):
    v8 = iconst.i32 3
    v1 = iadd v0, v8
    jump block1(v1)
block1(v2: i32):
    v9 = iconst.i32 5
    v3 = iadd v2, v9
    return v3
}";

const ONE_BLOCK: &str = "
function %f(i32) -> i32 {
block0(v0: i32):
    v8 = iconst.i32 3
    v1 = iadd v0, v8
    v9 = iconst.i32 5
    v3 = iadd v1, v9
    return v3
}";

const JUMPS_INTO_A_JOIN: &str = "
function %f(i32) -> i32 {
block0(v0: i32):
    brif v0, block1, block2
block1:
    v1 = iconst.i32 10
    jump block3(v1)
block2:
    v2 = iconst.i32 20
    jump block3(v2)
block3(v3: i32):
    v9 = iconst.i32 5
    v4 = iadd v3, v9
    return v4
}";

#[test]
fn a_block_reached_by_one_jump_is_one_block_with_the_jump_s_block() {
    let merged = body(JUMP_WITH_AN_ARGUMENT, &config(|_| {}));
    let apart = body(JUMP_WITH_AN_ARGUMENT, &config(|opts| opts.merge_jumps = false));

    assert_eq!(merged, body(ONE_BLOCK, &config(|_| {})));
    assert!(merged.len() < apart.len(), "merged {merged:02x?} against apart {apart:02x?}");
}

#[test]
fn a_block_reached_by_two_jumps_stays() {
    let join = body(JUMPS_INTO_A_JOIN, &config(|_| {}));

    assert_eq!(join, body(JUMPS_INTO_A_JOIN, &config(|opts| opts.merge_jumps = false)));
}

const LOADS_IN_TURN: &str = "
function %f(i32, i32) -> i32 {
block0(v0: i32, v1: i32):
    v2 = load.i32 v0
    v3 = load.i32 v1
    v4 = isub v3, v2
    return v4
}";

const LOAD_PAST_A_STORE: &str = "
function %f(i32, i32) -> i32 {
block0(v0: i32, v1: i32):
    v2 = load.i32 v0
    store v1, v1
    v3 = load.i32 v1
    v4 = isub v3, v2
    return v4
}";

#[test]
fn a_load_read_after_a_later_load_moves_past_it() {
    let moved = body(LOADS_IN_TURN, &config(|_| {}));
    let kept = body(LOADS_IN_TURN, &config(|opts| opts.loads_pass_loads = false));

    let sets_local = |code: &[u8]| code.contains(&0x21);
    assert!(!sets_local(&moved), "both loads on the stack: {moved:02x?}");
    assert!(sets_local(&kept), "with the switch off the first load goes through a local: {kept:02x?}");
}

#[test]
fn a_load_does_not_move_past_a_store() {
    let past_store = body(LOAD_PAST_A_STORE, &config(|_| {}));

    assert_eq!(past_store, body(LOAD_PAST_A_STORE, &config(|opts| opts.loads_pass_loads = false)));
}
