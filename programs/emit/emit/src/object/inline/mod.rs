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
//! The unit is expanded callee first ([`order`]): each function takes in its own callees before it is measured and
//! offered, so a callee's size is the size it has in its callers, and a caller takes in each callee once, already
//! expanded, without looking at the calls inside it again. A call that closes a cycle stays a call. What is offered
//! is a cleaned copy of each expanded callee: Cranelift's unreachable-code pass takes out the blocks its entry never
//! reaches (cg_clif keeps unreachable MIR blocks, and the inliner would leave them empty in the caller), and its
//! confined frame slots become SSA values (`promote.rs`), as they would in the callee's own body. Size is measured
//! on hot blocks of the cleaned copy (blocks reachable from entry without crossing a `cold` block and able to reach
//! a return), skipping `nop`s and single-instruction jump forwarders. Small callees inline at any non-cold site;
//! medium callees inline only inside natural loops of the caller. A unit-local callee with a single direct call
//! inlines at that call up to the single-call limit and outside the caller's growth bounds: its body moves rather
//! than being copied, and the linker drops the standalone copy. A copy that fails Cranelift's verifier is not offered.
//! Which calls of a caller are taken in is decided before any is ([`plan`]).
//!
//! The inlined instructions keep no source location: line tables lose those runs, as they lose the bodies rustc's MIR
//! inliner moved. Only units whose flags ask for optimisation are inlined into, so `-C opt-level=0` is unchanged.

mod order;
mod plan;
mod shape;
mod uncalled;

use super::function::Prepared;
use super::promote;
use super::scratch::Scratch;
use super::switches::{Limit, Switch, Switches};
use cranelift_codegen::CodegenResult;
use cranelift_codegen::Context;
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::inline::{Inline, InlineCommand};
use cranelift_codegen::ir::{self, ExternalName, Opcode};
use cranelift_codegen::settings::Flags;
pub(super) use uncalled::uncalled;
use shape::{cold_blocks, hot_instruction_count, instruction_count, plain_body, single_calls};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

/// The namespace `cranelift_module` gives functions in a body's names (as in `function.rs`).
const FUNCTION_NAMESPACE: u32 = 0;

// The limits are the unit's (`switches.rs`, the `inline_*` limits), on a callee as expanded, before the mid-end.
// Their values in a unit that names none were chosen on jaq by measure: four times what served when callees were
// measured as read, which gives the least fuel of the settings tried while the module stays smaller than with this
// step off.
//
// - `inline_small_hot`, `inline_small_total`: a small callee, inlined at any non-cold call site.
// - `inline_loop_hot`, `inline_loop_total`: a medium callee, inlined only at call sites inside a natural loop of the
//   caller.
// - `inline_read`: a body of more instructions than this, as read, is not cleaned, expanded or measured unless it is
//   a unit-local function with a single direct call: it is never offered, and its own calls are decided when it is
//   compiled.
// - `inline_single_call_total`: a unit-local function with a single direct call is one for the rules here when it
//   has at most this many instructions, as read and as expanded; a larger one is judged as any other function.
// - `inline_growth_hot`, `inline_growth_total`: a caller takes in at most this many hot / total instructions in all.

/// Where a cleaned callee is allowed to inline.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tier {
    /// Inline at any non-cold call site (small helper).
    AnyHotSite,
    /// Inline at its one call when that call is not cold, outside the caller's growth bounds (a unit-local
    /// function with a single direct call: the body moves and no copy is left).
    OnlyCall,
    /// Inline only at call sites inside a natural loop of the caller.
    LoopOnly,
}

/// One cleaned, expanded callee offered to callers in the same unit.
struct Callee {
    /// Shared with [`Inlinable::expanded`] when the callee took in callees of its own: one copy serves both.
    body: Rc<ir::Function>,
    hot_size: usize,
    total_size: usize,
    tier: Tier,
}

/// What inlining is to do to one caller, decided from its body without writing to it ([`Inlinable::plan`]).
pub(super) enum Plan<'a> {
    /// Nothing: no call of the body is taken in.
    Nothing,
    /// The caller took callees in while the unit was expanded: this is the body it is compiled from.
    Expanded(&'a ir::Function),
    /// Each call to take in, by the caller's instruction, and the module id of its callee.
    Sites(BTreeMap<ir::Inst, u32>),
}

/// The bodies that may be inlined, by module function id, expanded and cleaned as above (not yet optimised).
pub(super) struct Inlinable {
    bodies: BTreeMap<u32, Callee>,
    /// Each function that took in a callee while the unit was expanded, by module id: the body it is compiled
    /// from. A function missing here is expanded when it is compiled.
    expanded: BTreeMap<u32, Rc<ir::Function>>,
    /// The unit's settings, for the limits a caller's growth keeps to.
    switches: Switches,
}

impl Inlinable {
    /// The unit's functions that pass the rules above, each expanded and cleaned; `addressed` are the module ids of
    /// the functions whose address the unit's data holds, `flags` are the unit's, for the verifier, and `switches`
    /// the unit's, for the passes the cleaning runs. Every body is cleaned in `scratch`, which is left at rest.
    pub(super) fn of<'a>(
        functions: impl Iterator<Item = &'a Prepared>,
        addressed: &BTreeSet<u32>,
        flags: &Flags,
        switches: Switches,
        scratch: &mut Scratch,
    ) -> Self {
        let functions: Vec<&'a Prepared> = functions.collect();
        let single = single_calls(&functions, addressed);
        let single_local_call = |function: &Prepared| single.contains(&function.id.as_u32());
        let readable: BTreeMap<u32, &Prepared> = functions
            .into_iter()
            .filter(|function| {
                let size = instruction_count(&function.body);
                let small = size <= switches.limit(Limit::InlineRead);
                let single_sized = size <= switches.limit(Limit::InlineSingleCallTotal);
                let single_read = single_local_call(function) && single_sized;
                let read = small || single_read;
                !function.overridable && read
            })
            .map(|function| (function.id.as_u32(), function))
            .collect();

        let mut inlinable = Self { bodies: BTreeMap::new(), expanded: BTreeMap::new(), switches };
        for id in order::callees_first(&readable) {
            let function = readable[&id];
            let Some(body) = inlinable.expand(id, &function.body, flags, switches, scratch) else {
                continue;
            };
            if let Some(callee) = offered(body, single_local_call(function), switches) {
                inlinable.bodies.insert(id, callee);
            }
        }
        scratch.rest();
        inlinable
    }

    /// What the rules above allow taking into `func`, the body of the function with module id `caller`. The body
    /// is only read: a caller with nothing to take in is known before anything is written to it.
    pub(super) fn plan(&self, caller: u32, func: &ir::Function) -> Plan<'_> {
        if let Some(expanded) = self.expanded.get(&caller) {
            return Plan::Expanded(expanded);
        }
        let sites = plan::sites(&self.bodies, caller, func, self.switches);
        match sites.is_empty() {
            true => Plan::Nothing,
            false => Plan::Sites(sites),
        }
    }

    /// Does to the body in `context` what `plan`, made for that body, says. Returns whether anything was inlined.
    pub(super) fn carry_out(&self, plan: Plan<'_>, context: &mut Context) -> CodegenResult<bool> {
        match plan {
            Plan::Nothing => Ok(false),
            Plan::Expanded(expanded) => {
                context.func.clone_from(expanded);
                Ok(true)
            }
            Plan::Sites(sites) => self.take_sites(sites, context),
        }
    }

    /// The body cleaned, with the callees offered so far taken in and cleaned again, or nothing when the result fails
    /// the verifier. A body that took a callee in is kept for its own compilation. The first cleaning is checked
    /// only when nothing was taken in: otherwise the verifier sees the expanded body, cleaned again, and a fault of
    /// the first cleaning is caught there.
    ///
    /// The body is copied once, into `scratch`, and cleaned, expanded and cleaned again there: what comes out is
    /// the function alone, and the scratch keeps its tables for the next body.
    fn expand(
        &mut self,
        id: u32,
        body: &ir::Function,
        flags: &Flags,
        switches: Switches,
        scratch: &mut Scratch,
    ) -> Option<Rc<ir::Function>> {
        scratch.context.func.clone_from(body);
        clean(scratch, flags, switches)?;
        let took_any = self.take_in(id, &mut scratch.context).ok()?;
        if took_any {
            clean(scratch, flags, switches)?;
        }
        let cleaned = std::mem::replace(&mut scratch.context.func, ir::Function::new());
        let expanded = Rc::new(verified(cleaned, flags, switches)?);
        if took_any {
            self.expanded.insert(id, Rc::clone(&expanded));
        }
        Some(expanded)
    }

    /// Takes the callees on offer into the body of `caller` at the sites [`plan::sites`] chooses, each once: the
    /// calls inside an inlined body are not looked at again.
    fn take_in(&self, caller: u32, context: &mut Context) -> CodegenResult<bool> {
        let planned = plan::sites(&self.bodies, caller, &context.func, self.switches);
        if planned.is_empty() {
            return Ok(false);
        }
        self.take_sites(planned, context)
    }

    /// Takes the callees on offer into the body at the sites `planned`, which is not empty.
    fn take_sites(&self, planned: BTreeMap<ir::Inst, u32>, context: &mut Context) -> CodegenResult<bool> {
        let mut inliner = UnitInliner { bodies: &self.bodies, planned, inlined: Vec::new() };
        let inlined = context.inline(&mut inliner)?;
        inliner.rename_symbols(&mut context.func);
        Ok(inlined)
    }
}

/// What a cleaned, expanded body is offered as, or nothing when it is too large by the unit's limits or holds what
/// the rules keep out.
fn offered(body: Rc<ir::Function>, single_local_call: bool, switches: Switches) -> Option<Callee> {
    let entry = body.layout.entry_block()?;
    let cold = cold_blocks(&body, &ControlFlowGraph::with_function(&body));
    if cold.contains(entry) {
        return None;
    }
    let total_size = instruction_count(&body);
    let hot_size = hot_instruction_count(&body, &cold);

    let small_hot = hot_size <= switches.limit(Limit::InlineSmallHot);
    let small_total = total_size <= switches.limit(Limit::InlineSmallTotal);
    let small = small_hot && small_total;
    let looped_hot = hot_size <= switches.limit(Limit::InlineLoopHot);
    let looped_total = total_size <= switches.limit(Limit::InlineLoopTotal);
    let looped = looped_hot && looped_total;
    let single = single_local_call && total_size <= switches.limit(Limit::InlineSingleCallTotal);
    let tier = match (single, small, looped) {
        (true, _, _) => Tier::OnlyCall,
        (false, true, _) => Tier::AnyHotSite,
        (false, false, true) => Tier::LoopOnly,
        (false, false, false) => return None,
    };
    plain_body(&body).then_some(Callee { body, hot_size, total_size, tier })
}

/// Takes in the planned calls of one caller.
struct UnitInliner<'a> {
    bodies: &'a BTreeMap<u32, Callee>,
    /// Each call to take in, by the caller's instruction, and the module id of its callee.
    planned: BTreeMap<ir::Inst, u32>,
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
        _opcode: Opcode,
        _callee: ir::FuncRef,
        _arguments: &[ir::Value],
    ) -> InlineCommand<'_> {
        let Some(&index) = self.planned.get(&call) else {
            return InlineCommand::KeepCall;
        };
        let start = u32::try_from(caller.global_values.len()).expect("global values are numbered in 32 bits");
        self.inlined.push((start, index));
        InlineCommand::Inline { callee: Cow::Borrowed(&*self.bodies[&index].body), visit_callee: false }
    }
}

/// Cleans the body in `scratch` where it is: takes out the blocks its entry never reaches and promotes its confined
/// slots (unless the unit turned the promotion off, which turns it off here too). The body is not yet checked.
/// Nothing when the unreachable code cannot be removed.
fn clean(scratch: &mut Scratch, flags: &Flags, switches: Switches) -> Option<()> {
    let context = &mut scratch.context;
    context.compute_cfg();
    context.compute_domtree();
    context.eliminate_unreachable_code(flags).ok()?;
    if switches.on(Switch::Promote) {
        promote::promote(&mut context.func, switches, &mut scratch.promote);
    }
    Some(())
}

/// The body, when Cranelift's verifier accepts it; a unit that turned the verifier off does not ask.
fn verified(body: ir::Function, flags: &Flags, switches: Switches) -> Option<ir::Function> {
    if switches.on(Switch::Verify) {
        cranelift_codegen::verify_function(&body, flags).ok()?;
    }
    Some(body)
}

#[cfg(test)]
mod tests;
