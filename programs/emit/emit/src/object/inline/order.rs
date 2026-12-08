//! The order the unit's functions are expanded in: each after every function it calls, so that a callee is measured
//! and offered with its own calls already taken in.
//!
//! A call that closes a cycle (recursion, direct or through other functions) cannot have its callee finished first:
//! that callee is still on the walk's stack when the call is met, is not on offer yet, and the call stays a call in
//! that expansion. The walk is a depth-first post-order over the calls between the given functions, started from
//! each function in id order and following each function's calls in layout order, so the order is the same on every
//! run. It keeps an explicit stack: a chain of calls in one unit can be thousands deep.

use super::shape::direct_callees;
use crate::object::function::Prepared;
use cranelift_codegen::ir;
use std::collections::{BTreeMap, BTreeSet};

/// The given functions' ids, each after every function it calls except along a call that closes a cycle.
pub(super) fn callees_first(functions: &BTreeMap<u32, &Prepared>) -> Vec<u32> {
    let calls: BTreeMap<u32, Vec<u32>> =
        functions.iter().map(|(&id, function)| (id, callees_among(&function.body, functions))).collect();

    // A function is met when the walk first reaches it; it is in the order once every call it makes is walked.
    let mut met: BTreeSet<u32> = BTreeSet::new();
    let mut order = Vec::with_capacity(functions.len());
    for &root in functions.keys() {
        if !met.insert(root) {
            continue;
        }
        let mut stack = vec![(root, 0usize)];
        while let Some(top) = stack.last_mut() {
            let (id, next) = *top;
            top.1 += 1;
            match calls[&id].get(next) {
                Some(&callee) => {
                    if met.insert(callee) {
                        stack.push((callee, 0));
                    }
                }
                None => {
                    stack.pop();
                    order.push(id);
                }
            }
        }
    }
    order
}

/// The ids among `functions` that the body calls directly, each once, in the order of their first call.
fn callees_among(body: &ir::Function, functions: &BTreeMap<u32, &Prepared>) -> Vec<u32> {
    let mut seen = BTreeSet::new();
    direct_callees(body).filter(|id| functions.contains_key(id) && seen.insert(*id)).collect()
}
