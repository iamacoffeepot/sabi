//! The unit-local functions the inlining step leaves uncalled.
//!
//! A unit-local function is reached only from its own unit. Once every caller has been through the inlining step, a
//! local callee whose every call was taken in is named by no body that is compiled: compiling it is work the linker
//! throws away. Three rules leave many such bodies: the single-call rule (the callee's body moves into its one
//! caller), and analyse's `copy_size` and `copy_branching_size`, which give a callee a local copy in each unit that
//! calls it so that the unit can take it in.

use super::FUNCTION_NAMESPACE;
use super::shape::unit_callee;
use cranelift_codegen::ir::{self, ExternalName};
use std::collections::{BTreeMap, BTreeSet};

/// Of `functions` (module id, whether local to the unit, body after the inlining step), the local ones that nothing
/// reaches from the unit's other functions and from the functions whose address the unit's data holds
/// (`addressed`): no reached body names them in a call of any kind, a `func_addr` or a symbol value. A local function
/// named only by another such function is among them. In module id order.
pub(in crate::object) fn uncalled<'a>(
    functions: impl Iterator<Item = (u32, bool, &'a ir::Function)>,
    addressed: &BTreeSet<u32>,
) -> BTreeSet<u32> {
    let bodies: BTreeMap<u32, (bool, &ir::Function)> = functions.map(|(id, local, body)| (id, (local, body))).collect();

    let outside = bodies.iter().filter(|(_, (local, _))| !local).map(|(id, _)| *id);
    let mut reached: BTreeSet<u32> = outside.chain(addressed.iter().copied()).collect();
    let mut to_read: Vec<u32> = reached.iter().copied().collect();
    while let Some(id) = to_read.pop() {
        let Some((_, body)) = bodies.get(&id) else {
            continue;
        };
        for named in named_functions(body) {
            if reached.insert(named) {
                to_read.push(named);
            }
        }
    }

    bodies.into_keys().filter(|id| !reached.contains(id)).collect()
}

/// The module ids of the unit's functions a body names, in an instruction or in a symbol value.
fn named_functions(body: &ir::Function) -> impl Iterator<Item = u32> + '_ {
    let instructions = body.layout.blocks().flat_map(|block| body.layout.block_insts(block));
    let by_instruction = instructions.filter_map(|inst| match body.dfg.insts[inst] {
        ir::InstructionData::Call { func_ref, .. }
        | ir::InstructionData::TryCall { func_ref, .. }
        | ir::InstructionData::FuncAddr { func_ref, .. } => unit_callee(body, func_ref),
        _ => None,
    });
    let by_symbol = body.global_values.values().filter_map(|value| match value {
        ir::GlobalValueData::Symbol { name: ExternalName::User(reference), .. } => {
            let name = &body.params.user_named_funcs()[*reference];
            let a_function = name.namespace == FUNCTION_NAMESPACE;
            a_function.then_some(name.index)
        }
        _ => None,
    });
    by_instruction.chain(by_symbol)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `u0:0` is the unit's entry; the text's other functions are local to the unit unless `outside` names them.
    fn uncalled_of(text: &str, outside: &[u32], addressed: &[u32]) -> Vec<u32> {
        let functions = cranelift_reader::parse_functions(text).unwrap();
        let ids = functions.iter().map(|function| match function.name {
            ir::UserFuncName::User(ref name) => name.index,
            ir::UserFuncName::Testcase(_) => panic!("every test function is named u0:<id>"),
        });
        let ids: Vec<u32> = ids.collect();
        let local = |id: u32| id != 0 && !outside.contains(&id);
        let bodies = ids.iter().zip(&functions).map(|(id, body)| (*id, local(*id), body));
        let addressed = addressed.iter().copied().collect();
        uncalled(bodies, &addressed).into_iter().collect()
    }

    const ENTRY_AND_TWO_LOCALS: &str = "
        function u0:0(i32) -> i32 system_v {
            sig0 = (i32) -> i32 system_v
            fn0 = colocated u0:1 sig0
            fn1 = colocated u0:2 sig0
        block0(v0: i32):
            v1 = call fn0(v0)
            return v1
        }
        function u0:1(i32) -> i32 system_v {
        block0(v0: i32):
            return v0
        }
        function u0:2(i32) -> i32 system_v {
        block0(v0: i32):
            return v0
        }";

    #[test]
    fn a_local_function_no_body_calls_any_more_is_uncalled() {
        // `fn1` stays in the entry's table of names after its call was taken in; only an instruction counts.
        assert_eq!(uncalled_of(ENTRY_AND_TWO_LOCALS, &[], &[]), [2]);
    }

    #[test]
    fn a_function_other_units_reach_or_data_holds_is_kept() {
        assert_eq!(uncalled_of(ENTRY_AND_TWO_LOCALS, &[2], &[]), [] as [u32; 0]);
        assert_eq!(uncalled_of(ENTRY_AND_TWO_LOCALS, &[], &[2]), [] as [u32; 0]);
    }

    const CHAIN_AND_ADDRESS: &str = "
        function u0:0(i32) -> i32 system_v {
            sig0 = (i32) -> i32 system_v
            fn0 = colocated u0:1 sig0
        block0(v0: i32):
            v1 = func_addr.i32 fn0
            v2 = call_indirect sig0, v1(v0)
            return v2
        }
        function u0:1(i32) -> i32 system_v {
            sig0 = (i32) -> i32 system_v
            fn0 = colocated u0:2 sig0
        block0(v0: i32):
            v1 = call fn0(v0)
            return v1
        }
        function u0:2(i32) -> i32 system_v {
        block0(v0: i32):
            return v0
        }
        function u0:3(i32) -> i32 system_v {
            sig0 = (i32) -> i32 system_v
            fn0 = colocated u0:2 sig0
        block0(v0: i32):
            v1 = call fn0(v0)
            return v1
        }";

    #[test]
    fn an_address_taken_reaches_the_function_and_what_it_calls() {
        // `u0:3` calls `u0:2` but nothing reaches `u0:3`: it is uncalled, and does not keep `u0:2`, which `u0:1`
        // keeps because the entry takes `u0:1`'s address.
        assert_eq!(uncalled_of(CHAIN_AND_ADDRESS, &[], &[]), [3]);
    }
}
