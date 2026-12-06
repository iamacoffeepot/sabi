//! Inlining within the unit.
//!
//! Nothing else in the pipeline inlines a call after monomorphisation: rustc's MIR inliner runs in analyse on generic
//! MIR, so a `Range::next`, a closure's `call_mut` or a `Try::branch` inside a generic `try_fold` stays a call;
//! Cranelift's mid-end works one function at a time; and Wasmtime compiles each WASM function on its own. The unit
//! holds every body a caller in it reaches through such calls (rustc gives each `#[inline]` and generic function a
//! local copy in every codegen unit that uses it), so here a direct call to a small function this same unit defines is
//! replaced by the callee's body before the mid-end runs, with Cranelift's own mechanism (`Context::inline`). Which
//! calls is decided here, as Cranelift asks of its users.
//!
//! Never inlined:
//! - a call that is not a plain `call`: a `try_call` keeps its handlers where the lowering put them, and a tail call
//!   keeps its frame;
//! - a call inside a cold or trap-only block of the caller, so panic and error paths do not bloat code size or spend
//!   the caller's inlining budget;
//! - a callee whose symbol another definition may replace at link time (`Linkage::Preemptible`, a weak symbol), since
//!   the call may reach that other body;
//! - a callee whose entry block is cold or cannot reach a return (for example a panic helper);
//! - the caller itself, and a callee whose signature differs from the call's (the inliner asserts they are equal);
//! - a callee holding a `try_call`, a tail call or a dynamic stack slot;
//! - anything past the size and growth bounds below.
//!
//! What is offered is a cleaned copy of each callee: Cranelift's unreachable-code pass takes out the blocks its entry
//! never reaches (cg_clif keeps unreachable MIR blocks, and the inliner would leave them empty in the caller), and its
//! confined frame slots become SSA values (`promote.rs`), as they would in the callee's own body. Size is measured on
//! hot blocks of the cleaned copy (blocks reachable from entry without crossing a `cold` block and able to reach a
//! return), skipping `nop`s and single-instruction jump forwarders. Small callees inline at any non-cold site;
//! medium callees inline only inside natural loops of the caller or when they are unit-local with a single direct
//! call site (so the linker can drop the standalone copy). A copy that fails Cranelift's verifier is not offered.
//!
//! The inlined instructions keep no source location: line tables lose those runs, as they lose the bodies rustc's MIR
//! inliner moved. Only units whose flags ask for optimisation are inlined into, so `-C opt-level=0` is unchanged.

use super::function::Prepared;
use super::promote;
use cranelift_codegen::CodegenResult;
use cranelift_codegen::Context;
use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::inline::{Inline, InlineCommand};
use cranelift_codegen::ir::{self, Block, ExternalName, Opcode};
use cranelift_codegen::settings::Flags;
use cranelift_codegen::traversals::Dfs;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

/// The namespace `cranelift_module` gives functions in a body's names (as in `function.rs`).
const FUNCTION_NAMESPACE: u32 = 0;

/// Small callee hot/total limits: inlined at any non-cold call site.
const SMALL_HOT_INSTRUCTIONS: usize = 48;
const SMALL_TOTAL_INSTRUCTIONS: usize = 112;

/// Medium callee hot/total limits: inlined only at call sites inside a natural loop of the caller.
const LOOP_HOT_INSTRUCTIONS: usize = 96;
const LOOP_TOTAL_INSTRUCTIONS: usize = 240;

/// Single-call unit-local callee hot/total limits: inlining removes the only call so the linker can drop the body.
const SINGLE_CALL_HOT_INSTRUCTIONS: usize = 144;
const SINGLE_CALL_TOTAL_INSTRUCTIONS: usize = 280;

/// A body of more instructions than this, as read, is not cleaned to be measured.
const READ_INSTRUCTIONS: usize = 480;

/// A caller takes in at most this many hot / total instructions in all, which also ends chains and mutual recursion.
const GROWTH_HOT_INSTRUCTIONS: usize = 1_600;
const GROWTH_TOTAL_INSTRUCTIONS: usize = 2_400;

/// Where a cleaned callee is allowed to inline.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tier {
    /// Inline at any non-cold call site (small helper or single-call unit-local helper).
    AnyHotSite,
    /// Inline only at call sites inside a natural loop of the caller.
    LoopOnly,
}

/// One cleaned callee offered to callers in the same unit.
struct Callee {
    body: ir::Function,
    hot_size: usize,
    total_size: usize,
    tier: Tier,
}

/// The bodies that may be inlined, by module function id, cleaned as above (not yet optimised).
pub(super) struct Inlinable {
    bodies: BTreeMap<u32, Callee>,
}

impl Inlinable {
    /// The unit's functions that pass the rules above, each cleaned; `flags` are the unit's, for the verifier.
    pub(super) fn of<'a>(functions: impl Iterator<Item = &'a Prepared>, flags: &Flags) -> Self {
        let functions: Vec<&'a Prepared> = functions.collect();
        let call_counts = direct_call_counts(&functions);

        let mut bodies = BTreeMap::new();
        for function in functions {
            let readable = instruction_count(&function.body) <= READ_INSTRUCTIONS;
            let candidate = readable && !function.overridable;
            if !candidate {
                continue;
            }
            let Some(body) = cleaned(&function.body, flags) else {
                continue;
            };
            let Some(entry) = body.layout.entry_block() else {
                continue;
            };
            let cold = cold_blocks(&body);
            if cold.contains(&entry) {
                continue;
            }
            let total_size = instruction_count(&body);
            let hot_size = hot_instruction_count(&body, &cold);
            let id = function.id.as_u32();
            let single_local_call = function.local && call_counts.get(&id).copied().unwrap_or(0) == 1;

            let tier = if (hot_size <= SMALL_HOT_INSTRUCTIONS && total_size <= SMALL_TOTAL_INSTRUCTIONS)
                || (single_local_call
                    && hot_size <= SINGLE_CALL_HOT_INSTRUCTIONS
                    && total_size <= SINGLE_CALL_TOTAL_INSTRUCTIONS)
            {
                Some(Tier::AnyHotSite)
            } else if hot_size <= LOOP_HOT_INSTRUCTIONS && total_size <= LOOP_TOTAL_INSTRUCTIONS {
                Some(Tier::LoopOnly)
            } else {
                None
            };

            if let Some(tier) = tier
                && plain_body(&body)
            {
                bodies.insert(id, Callee { body, hot_size, total_size, tier });
            }
        }
        Self { bodies }
    }

    /// Inlines into the body of the function with module id `caller` what the rules above allow. Returns whether
    /// anything was inlined.
    pub(super) fn inline_into(&self, caller: u32, context: &mut Context) -> CodegenResult<bool> {
        if self.bodies.is_empty() {
            return Ok(false);
        }
        let caller_cold = cold_blocks(&context.func);
        let caller_loop_blocks = loop_blocks(&context.func);
        let mut inliner = UnitInliner {
            bodies: &self.bodies,
            caller,
            caller_cold,
            caller_loop_blocks,
            added_hot: 0,
            added_total: 0,
            inlined: Vec::new(),
        };
        let inlined = context.inline(&mut inliner)?;
        inliner.rename_symbols(&mut context.func);
        Ok(inlined)
    }
}

/// Decides each direct call of one caller.
struct UnitInliner<'a> {
    bodies: &'a BTreeMap<u32, Callee>,
    caller: u32,
    /// Blocks in the original caller that are cold or cannot reach a return.
    caller_cold: BTreeSet<Block>,
    /// Blocks in the original caller that belong to a natural loop.
    caller_loop_blocks: BTreeSet<Block>,
    /// Hot instructions inlined into this caller so far.
    added_hot: usize,
    /// Total instructions inlined into this caller so far.
    added_total: usize,
    /// Each callee inlined, by module id, and where its global values start among the caller's.
    inlined: Vec<(u32, u32)>,
}

impl UnitInliner<'_> {
    /// Points each symbol global value an inlined callee brought at the name it had in the callee.
    ///
    /// Cranelift's inliner (0.135) copies a callee's `symbol` global value as it is, so its name keeps the callee's
    /// `UserExternalNameRef`, which in the caller is the index of another name or of none: a callee's reference to a
    /// static would reach another symbol. Every name the callee holds is already declared in the caller (the inliner
    /// declares them all, and a name is declared once), so each is looked up by value.
    fn rename_symbols(&self, func: &mut ir::Function) {
        for &(start, callee) in &self.inlined {
            let body = &self.bodies[&callee].body;
            for (value, data) in body.global_values.iter() {
                let ir::GlobalValueData::Symbol { name: ExternalName::User(reference), .. } = data else {
                    continue;
                };
                let renamed = func.declare_imported_user_function(body.params.user_named_funcs()[*reference].clone());
                let inlined = ir::GlobalValue::from_u32(start + value.as_u32());
                if let ir::GlobalValueData::Symbol { name, .. } = &mut func.global_values[inlined] {
                    *name = ExternalName::User(renamed);
                }
            }
        }
    }
}

impl Inline for UnitInliner<'_> {
    fn inline(
        &mut self,
        caller: &ir::Function,
        call: ir::Inst,
        opcode: Opcode,
        callee: ir::FuncRef,
        _arguments: &[ir::Value],
    ) -> InlineCommand<'_> {
        let Some(index) = unit_callee(caller, callee) else {
            return InlineCommand::KeepCall;
        };
        let Some(entry) = self.bodies.get(&index) else {
            return InlineCommand::KeepCall;
        };
        let block = caller.layout.inst_block(call);
        let in_cold_block =
            block.is_some_and(|block| self.caller_cold.contains(&block) || caller.layout.is_cold(block));
        if in_cold_block {
            return InlineCommand::KeepCall;
        }
        if entry.tier == Tier::LoopOnly && !block.is_some_and(|block| self.caller_loop_blocks.contains(&block)) {
            return InlineCommand::KeepCall;
        }

        let plain_call = opcode == Opcode::Call;
        let recursive = index == self.caller;
        let declared = &caller.dfg.signatures[caller.dfg.ext_funcs[callee].signature];
        let same_signature = *declared == entry.body.signature;
        let within_growth = self.added_hot + entry.hot_size <= GROWTH_HOT_INSTRUCTIONS
            && self.added_total + entry.total_size <= GROWTH_TOTAL_INSTRUCTIONS;
        let inlines = plain_call && !recursive && same_signature && within_growth;
        if !inlines {
            return InlineCommand::KeepCall;
        }
        self.added_hot += entry.hot_size;
        self.added_total += entry.total_size;
        let start = u32::try_from(caller.global_values.len()).expect("global values are numbered in 32 bits");
        self.inlined.push((start, index));
        InlineCommand::Inline { callee: Cow::Borrowed(&entry.body), visit_callee: true }
    }
}

/// Counts direct calls to each unit function across all functions in the unit.
fn direct_call_counts(functions: &[&Prepared]) -> BTreeMap<u32, usize> {
    let mut counts: BTreeMap<u32, usize> = BTreeMap::new();
    for function in functions {
        let body = &function.body;
        for block in body.layout.blocks() {
            for inst in body.layout.block_insts(block) {
                if let ir::InstructionData::Call { func_ref, .. } = body.dfg.insts[inst]
                    && let Some(id) = unit_callee(body, func_ref)
                {
                    *counts.entry(id).or_default() += 1;
                }
            }
        }
    }
    counts
}

/// The module function id a call names, when it names a function by the module's numbering.
fn unit_callee(caller: &ir::Function, callee: ir::FuncRef) -> Option<u32> {
    let ExternalName::User(reference) = caller.dfg.ext_funcs[callee].name else {
        return None;
    };
    let name = &caller.params.user_named_funcs()[reference];
    let function_name = name.namespace == FUNCTION_NAMESPACE;
    function_name.then_some(name.index)
}

/// A copy of the body without the blocks its entry never reaches and with its confined slots promoted, or nothing when
/// that copy fails Cranelift's verifier.
fn cleaned(body: &ir::Function, flags: &Flags) -> Option<ir::Function> {
    let mut context = Context::for_function(body.clone());
    context.compute_cfg();
    context.compute_domtree();
    context.eliminate_unreachable_code(flags).ok()?;
    promote::promote(&mut context.func);
    cranelift_codegen::verify_function(&context.func, flags).ok()?;
    Some(context.func)
}

/// Blocks that belong to at least one natural loop (determined by backedges `u -> h` where `h` dominates `u`).
fn loop_blocks(body: &ir::Function) -> BTreeSet<Block> {
    let cfg = ControlFlowGraph::with_function(body);
    let domtree = DominatorTree::with_function(body, &cfg);
    let mut in_loop: BTreeSet<Block> = BTreeSet::new();

    for block in body.layout.blocks() {
        if !domtree.is_reachable(block) {
            continue;
        }
        for succ in cfg.succ_iter(block) {
            if domtree.dominates(succ, block, &body.layout) {
                let mut loop_body: BTreeSet<Block> = BTreeSet::new();
                loop_body.insert(succ);
                let mut stack = Vec::new();
                if loop_body.insert(block) {
                    stack.push(block);
                }
                while let Some(node) = stack.pop() {
                    for pred in cfg.pred_iter(node) {
                        if domtree.is_reachable(pred.block) && loop_body.insert(pred.block) {
                            stack.push(pred.block);
                        }
                    }
                }
                in_loop.extend(loop_body);
            }
        }
    }
    in_loop
}

/// Blocks that are only reachable through a `cold` block or cannot reach any return instruction (e.g. panic / trap
/// paths).
fn cold_blocks(body: &ir::Function) -> BTreeSet<Block> {
    let Some(entry) = body.layout.entry_block() else {
        return BTreeSet::new();
    };
    let cfg = ControlFlowGraph::with_function(body);

    let mut hot_reachable: BTreeSet<Block> = BTreeSet::new();
    if !body.layout.is_cold(entry) {
        let mut stack = vec![entry];
        hot_reachable.insert(entry);
        while let Some(block) = stack.pop() {
            for succ in cfg.succ_iter(block) {
                if !body.layout.is_cold(succ) && hot_reachable.insert(succ) {
                    stack.push(succ);
                }
            }
        }
    }

    let mut can_return: BTreeSet<Block> = BTreeSet::new();
    let mut rev_stack = Vec::new();
    for block in body.layout.blocks() {
        let returns = body.layout.last_inst(block).is_some_and(|inst| body.dfg.insts[inst].opcode().is_return());
        if returns && can_return.insert(block) {
            rev_stack.push(block);
        }
    }
    while let Some(block) = rev_stack.pop() {
        for pred in cfg.pred_iter(block) {
            if can_return.insert(pred.block) {
                rev_stack.push(pred.block);
            }
        }
    }

    body.layout.blocks().filter(|block| !hot_reachable.contains(block) || !can_return.contains(block)).collect()
}

/// The instructions in the body's layout.
fn instruction_count(body: &ir::Function) -> usize {
    body.layout.blocks().map(|block| body.layout.block_insts(block).count()).sum()
}

/// Instructions in non-cold blocks, excluding `nop`s and single-instruction jump forwarders.
fn hot_instruction_count(body: &ir::Function, cold: &BTreeSet<Block>) -> usize {
    let mut count = 0;
    for block in body.layout.blocks() {
        if cold.contains(&block) {
            continue;
        }
        let mut block_non_nop = 0usize;
        let mut last_is_jump = false;
        for inst in body.layout.block_insts(block) {
            let op = body.dfg.insts[inst].opcode();
            if op == Opcode::Nop {
                continue;
            }
            block_non_nop += 1;
            last_is_jump = op == Opcode::Jump;
        }
        if block_non_nop == 1 && last_is_jump {
            continue;
        }
        count += block_non_nop;
    }
    count
}

/// Whether the body holds nothing the rules above keep out.
fn plain_body(body: &ir::Function) -> bool {
    let no_dynamic_slots = body.dynamic_stack_slots.is_empty();
    let reachable = Dfs::new().pre_order_iter(body).count();
    let every_block_reached = reachable == body.layout.blocks().count();
    let instructions = body.layout.blocks().flat_map(|block| body.layout.block_insts(block));
    let plain_instructions = instructions.map(|inst| body.dfg.insts[inst].opcode()).all(|opcode| {
        !matches!(opcode, Opcode::TryCall | Opcode::TryCallIndirect | Opcode::ReturnCall | Opcode::ReturnCallIndirect)
    });
    no_dynamic_slots && every_block_reached && plain_instructions
}

#[cfg(test)]
mod tests {
    use super::*;
    use cranelift_module::FuncId;

    /// A callee `u0:1` that adds one, and a caller `u0:0` that calls it as the text says.
    fn unit(caller_text: &str) -> (ir::Function, ir::Function) {
        let callee = "function u0:1(i32) -> i32 system_v {
            block0(v0: i32):
                v1 = iconst.i32 1
                v2 = iadd v0, v1
                return v2
            }";
        let mut functions = cranelift_reader::parse_functions(&format!("{callee}\n{caller_text}")).unwrap();
        let caller = functions.pop().unwrap();
        (functions.pop().unwrap(), caller)
    }

    fn prepared(id: u32, body: &ir::Function, overridable: bool) -> Prepared {
        Prepared { name: format!("f{id}"), id: FuncId::from_u32(id), overridable, local: true, body: body.clone() }
    }

    fn calls_left(function: &ir::Function) -> usize {
        let instructions = function.layout.blocks().flat_map(|block| function.layout.block_insts(block));
        instructions.filter(|&inst| function.dfg.insts[inst].opcode().is_call()).count()
    }

    fn inline_into(caller: ir::Function, offered: &[Prepared]) -> ir::Function {
        let inlinable = Inlinable::of(offered.iter(), &Flags::new(cranelift_codegen::settings::builder()));
        let mut context = Context::for_function(caller);
        inlinable.inline_into(0, &mut context).unwrap();
        context.func
    }

    const PLAIN_CALLER: &str = "function u0:0(i32) -> i32 system_v {
            sig0 = (i32) -> i32 system_v
            fn0 = colocated u0:1 sig0
        block0(v0: i32):
            v1 = call fn0(v0)
            return v1
        }";

    #[test]
    fn a_plain_call_to_a_small_unit_function_is_inlined() {
        let (callee, caller) = unit(PLAIN_CALLER);
        let inlined = inline_into(caller, &[prepared(1, &callee, false)]);
        assert_eq!(calls_left(&inlined), 0);
    }

    #[test]
    fn an_inlined_reference_to_a_static_names_the_same_static() {
        let mut functions = cranelift_reader::parse_functions(
            "function u0:1(i32) -> i32 system_v {
                gv0 = symbol colocated u1:5
            block0(v0: i32):
                v1 = symbol_value.i32 gv0
                v2 = iadd v0, v1
                return v2
            }
            function u0:0(i32) -> i32 system_v {
                sig0 = (i32) -> i32 system_v
                fn0 = colocated u0:1 sig0
            block0(v0: i32):
                v1 = call fn0(v0)
                return v1
            }",
        )
        .unwrap();
        let caller = functions.pop().unwrap();
        let callee = functions.pop().unwrap();
        let inlined = inline_into(caller, &[prepared(1, &callee, false)]);
        let named: Vec<ir::UserExternalName> = inlined
            .global_values
            .values()
            .filter_map(|data| match data {
                ir::GlobalValueData::Symbol { name: ExternalName::User(reference), .. } => {
                    Some(inlined.params.user_named_funcs()[*reference].clone())
                }
                _ => None,
            })
            .collect();
        assert_eq!((calls_left(&inlined), named), (0, vec![ir::UserExternalName::new(1, 5)]));
    }

    #[test]
    fn a_callee_the_link_may_replace_is_called() {
        let (callee, caller) = unit(PLAIN_CALLER);
        let kept = inline_into(caller, &[prepared(1, &callee, true)]);
        assert_eq!(calls_left(&kept), 1);
    }

    #[test]
    fn a_try_call_site_keeps_its_call() {
        let (callee, caller) = unit(
            "function u0:0(i32) -> i32 system_v {
                sig0 = (i32) -> i32 system_v
                fn0 = colocated u0:1 sig0
            block0(v0: i32):
                try_call fn0(v0), sig0, block1(ret0), [ default: block2(exn0) ]
            block1(v1: i32):
                return v1
            block2(v2: i32):
                trap user1
            }",
        );
        let kept = inline_into(caller, &[prepared(1, &callee, false)]);
        assert_eq!(calls_left(&kept), 1);
    }

    #[test]
    fn a_callee_with_a_block_its_entry_never_reaches_is_inlined_without_it() {
        let (_, caller) = unit(PLAIN_CALLER);
        let callee = cranelift_reader::parse_functions(
            "function u0:1(i32) -> i32 system_v {
            block0(v0: i32):
                return v0
            block1:
                trap user1
            }",
        )
        .unwrap()
        .pop()
        .unwrap();
        let inlined = inline_into(caller, &[prepared(1, &callee, false)]);
        assert_eq!(calls_left(&inlined), 0);
        cranelift_codegen::verify_function(&inlined, &Flags::new(cranelift_codegen::settings::builder())).unwrap();
    }

    #[test]
    fn a_call_in_a_cold_or_trap_block_is_not_inlined() {
        let (callee, caller) = unit(
            "function u0:0(i32) -> i32 system_v {
                sig0 = (i32) -> i32 system_v
                fn0 = colocated u0:1 sig0
            block0(v0: i32):
                brif v0, block1, block2
            block1:
                return v0
            block2:
                v1 = call fn0(v0)
                trap user1
            }",
        );
        let kept = inline_into(caller, &[prepared(1, &callee, false)]);
        assert_eq!(calls_left(&kept), 1);
    }

    #[test]
    fn a_noreturn_callee_is_not_inlined() {
        let (_, caller) = unit(PLAIN_CALLER);
        let callee = cranelift_reader::parse_functions(
            "function u0:1(i32) -> i32 system_v {
            block0(v0: i32):
                trap user1
            }",
        )
        .unwrap()
        .pop()
        .unwrap();
        let kept = inline_into(caller, &[prepared(1, &callee, false)]);
        assert_eq!(calls_left(&kept), 1);
    }

    #[test]
    fn loop_only_callee_inlines_inside_loop_but_not_outside() {
        let mut body = String::from("function u0:1(i32) -> i32 system_v {\nblock0(v0: i32):\n");
        let mut prev = "v0".to_owned();
        for i in 1..=60 {
            body.push_str(&format!("    v{i} = iadd {prev}, v0\n"));
            prev = format!("v{i}");
        }
        body.push_str(&format!("    return {prev}\n}}"));
        let callee = cranelift_reader::parse_functions(&body).unwrap().pop().unwrap();
        let offered = [Prepared {
            name: "f1".to_owned(),
            id: FuncId::from_u32(1),
            overridable: false,
            local: false,
            body: callee,
        }];

        let straight = cranelift_reader::parse_functions(PLAIN_CALLER).unwrap().pop().unwrap();
        assert_eq!(calls_left(&inline_into(straight, &offered)), 1);

        let looped = cranelift_reader::parse_functions(
            "function u0:0(i32) -> i32 system_v {
                sig0 = (i32) -> i32 system_v
                fn0 = colocated u0:1 sig0
            block0(v0: i32):
                jump block1(v0)
            block1(v1: i32):
                v2 = call fn0(v1)
                brif v2, block1(v2), block2
            block2:
                return v2
            }",
        )
        .unwrap()
        .pop()
        .unwrap();
        assert_eq!(calls_left(&inline_into(looped, &offered)), 0);
    }
}
