//! Equality of a fixed number of bytes, compared in wide pieces where `memcmp` was called.
//!
//! `rustc_codegen_cranelift` writes `raw_eq` of a type larger than 16 bytes (`[u128; 2] == [0, 0]`, the derived
//! `PartialEq` of an array of plain integers) as a call of `memcmp` with a constant length and a test of the result
//! against zero. `memcmp` is the C library's byte loop, which no pass of this program sees: 21 WASM operators for
//! every equal byte. LLVM compares a constant size inline.
//!
//! The rewrite: a call `v = memcmp(a, b, N)`, with `N` a constant from 1 to [`LONGEST_BYTES`], whose every use only
//! asks whether `v` is zero (`icmp eq` or `icmp ne` against a constant zero), becomes loads of both sides in the
//! widest pieces that cover exactly `N` bytes, one `icmp ne` a piece, joined by `bor`. `v` becomes 0 when every piece
//! is equal and 1 otherwise.
//!
//! No byte is read that `memcmp` was not entitled to read: it may read all `N` bytes of both sides whatever they
//! hold, so both are readable that far. A call whose result is used in any other way (its sign orders two strings,
//! it is returned, stored or passed on) is left as it is, and so is a length that is not a constant.

use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    ExternalName, FuncRef, Function, Inst, InstBuilder, InstructionData, MemFlagsData, Opcode, Type, UserExternalName,
    Value, ValueDef, types,
};
use std::collections::BTreeMap;

/// The longest compare rewritten: eight 64-bit pieces a side.
const LONGEST_BYTES: i32 = 64;

/// The pieces a compare is cut into, widest first, each with its size in bytes.
const PIECES: [(Type, i32); 4] = [(types::I64, 8), (types::I32, 4), (types::I16, 2), (types::I8, 1)];

/// What one run of the pass rewrote.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Rewritten {
    /// Calls of `memcmp` replaced by wide compares.
    pub(super) calls: usize,
}

impl Rewritten {
    pub(super) const fn any(self) -> bool {
        self.calls > 0
    }
}

/// One call of `memcmp` with a constant length.
#[derive(Debug, Clone, Copy)]
struct Site {
    call: Inst,
    left: Value,
    right: Value,
    bytes: i32,
}

/// Rewrites the calls of `memcmp`, the unit's function of that name, that only decide whether two runs of a constant
/// number of bytes are equal.
pub(super) fn rewrite(func: &mut Function, memcmp: &UserExternalName) -> Rewritten {
    let mut sites = constant_compares(func, memcmp);
    if sites.is_empty() {
        return Rewritten::default();
    }
    keep_zero_tests(func, &mut sites);

    for (result, site) in &sites {
        replace(func, *result, site);
    }
    Rewritten { calls: sites.len() }
}

/// Every call of `memcmp` with a constant length in range, by its result.
fn constant_compares(func: &Function, memcmp: &UserExternalName) -> BTreeMap<Value, Site> {
    let mut sites = BTreeMap::new();
    for block in func.layout.blocks() {
        for call in func.layout.block_insts(block) {
            let InstructionData::Call { opcode: Opcode::Call, func_ref, .. } = func.dfg.insts[call] else {
                continue;
            };
            if !names(func, func_ref, memcmp) {
                continue;
            }
            let (&[left, right, length], &[result]) = (func.dfg.inst_args(call), func.dfg.inst_results(call)) else {
                continue;
            };
            let Some(bytes) = constant(func, length).and_then(|bytes| i32::try_from(bytes).ok()) else {
                continue;
            };

            let in_range = (1..=LONGEST_BYTES).contains(&bytes);
            let plain_result = func.dfg.value_type(result) == types::I32;
            if in_range && plain_result {
                sites.insert(result, Site { call, left, right, bytes });
            }
        }
    }
    sites
}

/// Whether `callee` is the function `name` of the unit.
fn names(func: &Function, callee: FuncRef, name: &UserExternalName) -> bool {
    match func.dfg.ext_funcs[callee].name {
        ExternalName::User(reference) => func.params.user_named_funcs()[reference] == *name,
        ExternalName::TestCase(_) | ExternalName::LibCall(_) | ExternalName::KnownSymbol(_) => false,
    }
}

/// The constant `value` is, when an `iconst` defines it.
fn constant(func: &Function, value: Value) -> Option<i64> {
    let ValueDef::Result(inst, _) = func.dfg.value_def(func.dfg.resolve_aliases(value)) else {
        return None;
    };
    match func.dfg.insts[inst] {
        InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } => Some(imm.bits()),
        _ => None,
    }
}

/// Drops every site whose result is used for more than whether it is zero.
fn keep_zero_tests(func: &Function, sites: &mut BTreeMap<Value, Site>) {
    for block in func.layout.blocks() {
        for inst in func.layout.block_insts(block) {
            if tests_zero(func, inst) {
                continue;
            }
            for used in func.dfg.inst_values(inst) {
                sites.remove(&func.dfg.resolve_aliases(used));
            }
        }
    }
}

/// Whether `inst` compares a value with a constant zero for equality, and so reads no more of the value than
/// whether it is zero.
fn tests_zero(func: &Function, inst: Inst) -> bool {
    let InstructionData::IntCompare { opcode: Opcode::Icmp, cond, args } = func.dfg.insts[inst] else {
        return false;
    };
    let equality = matches!(cond, IntCC::Equal | IntCC::NotEqual);
    let against_zero = args.iter().any(|&side| constant(func, side) == Some(0));
    equality && against_zero
}

/// The offset and type of each piece of a compare of `bytes` bytes, widest first, covering every byte once.
fn pieces(bytes: i32) -> Vec<(i32, Type)> {
    let mut cut = Vec::new();
    let mut offset = 0;
    for (piece, size) in PIECES {
        while bytes - offset >= size {
            cut.push((offset, piece));
            offset += size;
        }
    }
    cut
}

/// Puts the wide compares where the call is and makes the call's result 0 for equal, 1 for different.
fn replace(func: &mut Function, result: Value, site: &Site) {
    let flags = MemFlagsData::new().with_notrap();
    let mut cursor = FuncCursor::new(func).at_inst(site.call);
    let differing: Vec<Value> = pieces(site.bytes)
        .into_iter()
        .map(|(offset, piece)| {
            let left = cursor.ins().load(piece, flags, site.left, offset);
            let right = cursor.ins().load(piece, flags, site.right, offset);
            cursor.ins().icmp(IntCC::NotEqual, left, right)
        })
        .collect();
    let Some(any) = differing.into_iter().reduce(|joined, one| cursor.ins().bor(joined, one)) else {
        return;
    };
    let answer = cursor.ins().uextend(types::I32, any);

    func.dfg.clear_results(site.call);
    func.dfg.change_to_alias(result, answer);
    func.layout.remove_inst(site.call);
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEMCMP: u32 = 7;

    fn parse(text: &str) -> Function {
        cranelift_reader::parse_functions(text).unwrap().pop().unwrap()
    }

    fn verify(func: &Function) {
        let flags = cranelift_codegen::settings::Flags::new(cranelift_codegen::settings::builder());
        cranelift_codegen::verify_function(func, &flags).unwrap();
    }

    /// A function that calls `u0:7` on its two arguments with `length` and then runs `rest` on the result `v3`.
    fn caller(length: &str, rest: &str) -> Function {
        parse(&format!(
            "function u0:0(i32, i32, i32) -> i8 system_v {{
                sig0 = (i32, i32, i32) -> i32 system_v
                fn0 = u0:7 sig0
                fn1 = u0:8 sig0
            block0(v0: i32, v1: i32, v9: i32):
                {length}
                v3 = call fn0(v0, v1, v2)
                {rest}
            }}"
        ))
    }

    fn run(func: &mut Function) -> Rewritten {
        let rewritten = rewrite(func, &UserExternalName::new(0, MEMCMP));
        verify(func);
        rewritten
    }

    /// Each load of the function, as its type and offset.
    fn loads(func: &Function) -> Vec<(Type, i32)> {
        let entry = func.layout.entry_block().unwrap();
        func.layout
            .block_insts(entry)
            .filter_map(|inst| match func.dfg.insts[inst] {
                InstructionData::Load { opcode: Opcode::Load, offset, .. } => {
                    Some((func.dfg.value_type(func.dfg.first_result(inst)), offset.into()))
                }
                _ => None,
            })
            .collect()
    }

    fn calls(func: &Function) -> usize {
        let entry = func.layout.entry_block().unwrap();
        func.layout.block_insts(entry).filter(|inst| func.dfg.insts[*inst].opcode() == Opcode::Call).count()
    }

    const EQUAL: &str = "v4 = iconst.i32 0
                v5 = icmp eq v3, v4
                return v5";

    #[test]
    fn equality_of_32_bytes_is_four_compares_of_64_bits() {
        let mut func = caller("v2 = iconst.i32 32", EQUAL);
        assert_eq!(run(&mut func).calls, 1);
        assert_eq!(calls(&func), 0);
        let both_sides = [0, 0, 8, 8, 16, 16, 24, 24].map(|offset| (types::I64, offset));
        assert_eq!(loads(&func), both_sides);
    }

    #[test]
    fn a_length_that_is_no_multiple_of_eight_ends_in_narrower_pieces() {
        let mut func = caller(
            "v2 = iconst.i32 15",
            "v4 = iconst.i32 0
                v5 = icmp ne v4, v3
                return v5",
        );
        assert_eq!(run(&mut func).calls, 1);
        let one_side = [(types::I64, 0), (types::I32, 8), (types::I16, 12), (types::I8, 14)];
        let both_sides: Vec<(Type, i32)> = one_side.iter().flat_map(|piece| [*piece, *piece]).collect();
        assert_eq!(loads(&func), both_sides);
    }

    #[test]
    fn a_result_whose_sign_is_read_is_left_alone() {
        let mut func = caller(
            "v2 = iconst.i32 32",
            "v4 = iconst.i32 0
                v5 = icmp slt v3, v4
                return v5",
        );
        assert_eq!(run(&mut func).calls, 0);
        assert_eq!(calls(&func), 1);
    }

    #[test]
    fn a_result_that_is_also_used_as_a_value_is_left_alone() {
        let mut func = caller(
            "v2 = iconst.i32 32",
            "v4 = iconst.i32 0
                v5 = icmp eq v3, v4
                v6 = ireduce.i8 v3
                v7 = bor v5, v6
                return v7",
        );
        assert_eq!(run(&mut func).calls, 0);
        assert_eq!(calls(&func), 1);
    }

    #[test]
    fn a_result_tested_against_another_constant_is_left_alone() {
        let mut func = caller(
            "v2 = iconst.i32 32",
            "v4 = iconst.i32 1
                v5 = icmp eq v3, v4
                return v5",
        );
        assert_eq!(run(&mut func).calls, 0);
    }

    #[test]
    fn a_length_that_is_not_a_constant_or_is_out_of_range_is_left_alone() {
        for length in ["v2 = iadd v9, v9", "v2 = iconst.i32 0", "v2 = iconst.i32 65", "v2 = iconst.i32 -8"] {
            let mut func = caller(length, EQUAL);
            assert_eq!(run(&mut func).calls, 0, "{length}");
            assert_eq!(calls(&func), 1, "{length}");
        }
    }

    #[test]
    fn another_function_of_the_same_shape_is_left_alone() {
        let mut func = parse(
            "function u0:0(i32, i32) -> i8 system_v {
                sig0 = (i32, i32, i32) -> i32 system_v
                fn0 = u0:8 sig0
            block0(v0: i32, v1: i32):
                v2 = iconst.i32 32
                v3 = call fn0(v0, v1, v2)
                v4 = iconst.i32 0
                v5 = icmp eq v3, v4
                return v5
            }",
        );
        assert_eq!(run(&mut func).calls, 0);
        assert_eq!(calls(&func), 1);
    }
}
