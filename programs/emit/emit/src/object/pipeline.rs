//! The steps an optimised function goes through before it is lowered, in the order they run.
//!
//! [`STEPS`] is the order, as data: each line names a switch and the function that runs the step. [`run`] takes a
//! body through every step whose switch the unit left on.
//!
//! Every step of this program's own is optional, and runs through the body's [`Guard`] (`guard.rs`): it does not
//! run on a body over the unit's budget, and a body it rewrote is checked by Cranelift's verifier before the next
//! step sees it, whatever the unit's flags say. A step that fails, or leaves a body the check refuses, is undone:
//! the body goes back to what it was before the first step, the fallback is kept with the body for the build's
//! notes, and the steps run again without that one. So a fault in a pass costs a function that pass and never the
//! build, and never gives a wrong module. A unit that turns `guard` off gets the fault as a refusal that names
//! the pass instead, which is what a bisection wants. Cranelift's own mid-end is the exception to all of it: it
//! is not optional, and it checks itself when the unit's flags ask. Edge threading and the lookup tables are each
//! checked in one run with the step after ([`Check::WithStepAfter`]), and the two are then undone together.
//!
//! The mid-end is in the order twice, and its second run takes only a body a step rewrote since the first
//! ([`MidEnd`]): run again on what it left itself, it moved no workload's instruction count and cost a ninth of
//! this program's time on the heaviest unit measured.
//!
//! To add a step: give it a switch (`switches.rs`), write its function below, and add its one line to [`STEPS`]
//! where it is to run. A step function calls the pass and says what the pass did as a [`Change`], truthfully: a
//! body it says it left alone is not checked. That line is all the guard needs. A step that can tell it has
//! nothing to do from [`Body::function`], before it asks for the body to write to, saves the body's copy for the
//! guard. A step must do the same to the same body every time, as every pass here does: undoing one runs the
//! others again. A pass that has separable parts reads their switches from [`Unit::switches`].
//!
//! Steps share the control-flow graph, the dominator tree and the loop nest through [`Body`]: a step that needs
//! them asks [`Body::flow`] or [`Body::loops`], which compute them only when no step has done so since the body's
//! blocks last changed. A step keeps them for the next by returning [`Change::Rewrote`], which it may only when
//! every block, every branch instruction and every branch destination is as it found them.
//!
//! The tables those analyses, the mid-end and the passes work in are the unit's, not the body's: a body takes the
//! unit's [`Scratch`] for its steps and its lowering and gives it back at rest ([`Body::with_scratch`],
//! `scratch.rs`), so one function's tables are cleared for the next and not freed and grown again. A body run
//! outside [`Body::with_scratch`] works in tables of its own and comes out the same.

use super::inline::{Inlinable, Plan};
use super::scratch::Scratch;
use super::switches::{Limit, Switch, Switches};
use super::{
    bounds_fold, columns, const_loads, counted_fill, diamonds, hoist, load_cse, loop_idiom, loop_opt, narrow_i128,
    promote, slp, sroa, thread, unroll, wide_compare,
};
use crate::guard::{Budget, Checked, Fallback, Guard};
use cranelift_codegen::Context;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::{self, ExternalName, LibCall, Type, UserExternalName};
use cranelift_codegen::isa::TargetIsa;
use cranelift_codegen::loop_analysis::LoopAnalysis;
use cranelift_module::FuncId;
use std::cell::RefCell;

/// The namespace `cranelift_module` gives a function's name in a body.
const FUNCTION_NAMESPACE: u32 = 0;

/// What every function of one optimised unit is rewritten with.
pub(super) struct Unit<'a> {
    /// The target under the unit's own flags: what the verifier and the mid-end are given.
    pub(super) isa: &'a dyn TargetIsa,
    /// The passes and parts the unit left on.
    pub(super) switches: Switches,
    /// The unit's functions that may be taken into their callers.
    pub(super) inlinable: Inlinable,
    pub(super) pointer_type: Type,
    /// The unit's own `memset`, when it has one that is not local: what a fill loop calls. Fixed when the unit's
    /// symbols are declared; `None` says the unit has none, and the loop calls Cranelift's library function.
    pub(super) memset_id: Option<FuncId>,
    /// The unit's own `memcmp`, when it has one that is not local: the function a wide compare replaces calls
    /// of. Fixed when the unit's symbols are declared; `None` says the unit has none, and so no such call.
    pub(super) memcmp_id: Option<FuncId>,
    /// Unit-local read-only data objects eligible for constant load folding.
    pub(super) const_data: const_loads::ReadOnlyData<'a>,
    /// The tables the unit's functions are compiled in, one function at a time (`scratch.rs`): at rest here
    /// between two bodies.
    pub(super) scratch: RefCell<Scratch>,
}

/// Whether the control-flow graph and dominator tree a body holds, or its loop nest, describe it as it now is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Analysis {
    /// Not computed since the body's blocks last changed.
    Stale,
    /// Computed, and no step has changed a block, a branch instruction or a branch destination since.
    Current,
}

/// Whether Cranelift's mid-end has run on a body as it now is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MidEnd {
    /// The mid-end has not run on the body, or a step of this program rewrote the body since it did.
    Behind,
    /// The mid-end ran on the body and no step has rewritten it since: another run would be given what the last
    /// one left.
    Seen,
}

/// One function on its way through the steps.
pub(super) struct Body {
    /// The function's id in the module.
    pub(super) id: FuncId,
    /// The function, in the tables its steps work in: its own, which hold nothing until a step fills them, or
    /// the unit's while [`Body::with_scratch`] runs.
    scratch: Scratch,
    flow: Analysis,
    loops: Analysis,
    mid_end: MidEnd,
    /// What the body goes back to when an optional step is undone, and the steps it is then to go without.
    guard: Guard,
    /// Whether an optional step is running under the guard: the body is then copied for the guard before a
    /// step is first given it to write to.
    guarding: bool,
    /// Each time the body went without steps, in the order it happened.
    fallbacks: Vec<Fallback>,
    /// The lookup tables the body reads, for the object to define (`columns/`).
    tables: Vec<columns::Table>,
}

/// A body with its control-flow graph and dominator tree.
pub(super) struct Flow<'body> {
    pub(super) func: &'body mut ir::Function,
    pub(super) cfg: &'body ControlFlowGraph,
    pub(super) domtree: &'body DominatorTree,
}

/// A body with its control-flow graph, dominator tree and loop nest.
#[expect(dead_code, reason = "the passes still compute their own analyses; each is to ask the body for them")]
pub(super) struct Loops<'body> {
    pub(super) func: &'body mut ir::Function,
    pub(super) cfg: &'body ControlFlowGraph,
    pub(super) domtree: &'body DominatorTree,
    pub(super) loops: &'body LoopAnalysis,
}

impl Body {
    pub(super) fn new(id: FuncId, function: ir::Function) -> Self {
        Self {
            id,
            scratch: Scratch::for_function(function),
            flow: Analysis::Stale,
            loops: Analysis::Stale,
            mid_end: MidEnd::Behind,
            guard: Guard::default(),
            guarding: false,
            fallbacks: Vec::new(),
            tables: Vec::new(),
        }
    }

    /// Runs `work` on the body with the unit's scratch in place of the body's own tables, and gives the scratch
    /// back at rest for the unit's next body. What `work` leaves in the body is the function alone: the body
    /// counts its analyses as not computed before and after, as they are in tables it has just been given.
    pub(super) fn with_scratch<Done>(&mut self, unit: &Unit<'_>, work: impl FnOnce(&mut Body) -> Done) -> Done {
        self.exchange_tables(unit);
        let done = work(self);
        self.exchange_tables(unit);
        done
    }

    /// Exchanges the body's tables with the ones the unit holds, and puts those the unit then holds at rest.
    fn exchange_tables(&mut self, unit: &Unit<'_>) {
        let mut kept = unit.scratch.borrow_mut();
        self.scratch.exchange_tables(&mut kept);
        kept.rest();
        self.restructured();
    }

    /// Each time the body went without steps so far, which the body then no longer holds.
    pub(super) fn take_fallbacks(&mut self) -> Vec<Fallback> {
        std::mem::take(&mut self.fallbacks)
    }

    /// The lookup tables the steps wrote, each under the name the body reads it by. The body has none after.
    pub(super) fn take_tables(&mut self) -> Vec<columns::Table> {
        std::mem::take(&mut self.tables)
    }

    /// The function as it now is, to read. A step that can tell from this that it has nothing to do costs the
    /// body no copy for the guard.
    pub(super) fn function(&self) -> &ir::Function {
        &self.scratch.context.func
    }

    /// The function alone, to rewrite, for a pass that needs no analysis or computes its own.
    pub(super) fn func(&mut self) -> &mut ir::Function {
        self.before_a_write();
        &mut self.scratch.context.func
    }

    /// The function alone, to rewrite, with the tables slot promotion works in.
    pub(super) fn func_to_promote(&mut self) -> (&mut ir::Function, &mut promote::Scratch) {
        self.before_a_write();
        (&mut self.scratch.context.func, &mut self.scratch.promote)
    }

    /// Makes `function` the body's function. Under the guard, the function it takes the place of is what the
    /// guard goes back to when it holds no copy yet: it is kept, where a write to it would have copied it first.
    pub(super) fn replace_function(&mut self, function: ir::Function) {
        let replaced = std::mem::replace(&mut self.scratch.context.func, function);
        if self.guarding {
            self.guard.keep(replaced);
        }
    }

    /// The whole compilation context, for the mid-end, the inliner and the lowering. What they leave of the
    /// analyses is not relied on: a step that hands this out returns [`Change::Restructured`] when it rewrote.
    pub(super) fn context(&mut self) -> &mut Context {
        self.before_a_write();
        &mut self.scratch.context
    }

    /// The function with its control-flow graph and dominator tree, computed now unless a step computed them and
    /// every step since kept them.
    pub(super) fn flow(&mut self) -> Flow<'_> {
        self.before_a_write();
        self.compute_flow();
        Flow {
            func: &mut self.scratch.context.func,
            cfg: &self.scratch.context.cfg,
            domtree: &self.scratch.context.domtree,
        }
    }

    /// As [`Body::flow`], with the loop nest.
    #[expect(dead_code, reason = "the passes still compute their own analyses; each is to ask the body for them")]
    pub(super) fn loops(&mut self) -> Loops<'_> {
        self.before_a_write();
        self.compute_flow();
        if self.loops == Analysis::Stale {
            self.scratch.context.compute_loop_analysis();
            self.loops = Analysis::Current;
        }
        Loops {
            func: &mut self.scratch.context.func,
            cfg: &self.scratch.context.cfg,
            domtree: &self.scratch.context.domtree,
            loops: &self.scratch.context.loop_analysis,
        }
    }

    /// For a step that has just redirected or removed branches: removes the blocks the entry no longer reaches.
    /// The control-flow graph and the dominator tree are computed anew for it and describe the body afterwards,
    /// so the step may return [`Change::Rewrote`].
    pub(super) fn remove_unreachable_blocks(&mut self, unit: &Unit<'_>) -> Result<(), String> {
        self.before_a_write();
        self.restructured();
        self.compute_flow();
        self.scratch.context.eliminate_unreachable_code(unit.isa.flags()).map_err(|error| error.to_string())
    }

    /// Every way a step gets the function to write to comes through here: under the guard, the function is
    /// copied first, unless the guard holds its copy already.
    fn before_a_write(&mut self) {
        if self.guarding {
            self.guard.snapshot(&self.scratch.context.func);
        }
    }

    fn compute_flow(&mut self) {
        if self.flow == Analysis::Stale {
            self.scratch.context.compute_cfg();
            self.scratch.context.compute_domtree();
            self.flow = Analysis::Current;
        }
    }

    fn restructured(&mut self) {
        self.flow = Analysis::Stale;
        self.loops = Analysis::Stale;
    }
}

/// What a step did to a body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Change {
    /// Nothing: the body is as the step found it, and is not checked again.
    Nothing,
    /// The body was rewritten, and every block, every branch instruction and every branch destination is as the
    /// step found them or as [`Body::remove_unreachable_blocks`] left them: the analyses the body holds stand.
    Rewrote,
    /// The body was rewritten and blocks, branch instructions or destinations changed: the analyses are stale.
    Restructured,
}

/// Who checks a body a step rewrote. A step checked here is optional: it runs through the guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Check {
    /// Cranelift's verifier, run here before the next step: every pass of this program.
    Verified,
    /// Cranelift's verifier, in one run with the step after this one when that step is checked here too: the body
    /// is not checked until the step after has run, and a refusal names whichever of the two rewrote it. For a
    /// step whose bodies the step after it nearly always rewrites as well, where a run of the verifier of its own
    /// was the larger part of what the step cost. Before a step that checks itself the body is checked at once.
    /// The two steps are undone together when the check refuses.
    WithStepAfter,
    /// The step itself: Cranelift's mid-end, which runs the verifier between its own passes when the unit's flags
    /// ask for it. Such a step is not optional: it has no budget, and its failure refuses the function.
    Own,
}

/// One step of the order.
struct Step {
    /// What turns the step off. Its name is the step's name in a refusal.
    switch: Switch,
    run: fn(&Unit<'_>, &mut Body) -> Result<Change, String>,
    check: Check,
}

/// The order.
const STEPS: &[Step] = &[
    Step { switch: Switch::Inline, run: inline, check: Check::Verified },
    Step { switch: Switch::WideCompare, run: wide_compare, check: Check::Verified },
    Step { switch: Switch::NarrowI128Memory, run: narrow_i128_memory, check: Check::WithStepAfter },
    Step { switch: Switch::Sroa, run: sroa, check: Check::WithStepAfter },
    Step { switch: Switch::Promote, run: promote, check: Check::Verified },
    Step { switch: Switch::Thread, run: thread, check: Check::WithStepAfter },
    Step { switch: Switch::ConstLoads, run: const_loads, check: Check::WithStepAfter },
    Step { switch: Switch::LoadCseEarly, run: load_cse, check: Check::WithStepAfter },
    Step { switch: Switch::BoundsFoldEarly, run: bounds_fold, check: Check::Verified },
    Step { switch: Switch::NarrowI128, run: narrow_i128, check: Check::WithStepAfter },
    Step { switch: Switch::DiamondsEarly, run: diamonds, check: Check::Verified },
    Step { switch: Switch::MidEndEarly, run: mid_end, check: Check::Own },
    Step { switch: Switch::Unroll, run: unroll, check: Check::Verified },
    Step { switch: Switch::LoadCseLate, run: load_cse, check: Check::WithStepAfter },
    Step { switch: Switch::SroaDeadStores, run: sroa_dead_stores, check: Check::WithStepAfter },
    Step { switch: Switch::Slp, run: slp, check: Check::WithStepAfter },
    Step { switch: Switch::BoundsFoldLate, run: bounds_fold, check: Check::Verified },
    Step { switch: Switch::LoopIdiom, run: loop_idiom, check: Check::Verified },
    Step { switch: Switch::CountedFill, run: counted_fill, check: Check::Verified },
    Step { switch: Switch::Columns, run: columns, check: Check::WithStepAfter },
    Step { switch: Switch::DiamondsLate, run: diamonds, check: Check::Verified },
    Step { switch: Switch::Rotate, run: rotate, check: Check::WithStepAfter },
    Step { switch: Switch::Carried, run: carried, check: Check::Verified },
    Step { switch: Switch::MidEndLate, run: mid_end, check: Check::Own },
    Step { switch: Switch::Hoist, run: hoist, check: Check::Verified },
];

/// Takes a body through every step the unit left on. The error is the reason of a refusal: the mid-end failed,
/// or the unit turned the guard off and a step failed or left a body Cranelift's verifier refuses, which the
/// reason then names with the verifier's findings.
pub(super) fn run(unit: &Unit<'_>, body: &mut Body) -> Result<(), String> {
    run_steps(STEPS, unit, body)
}

/// The first step alone, inlining: every body of the unit goes through it before any goes on, so that a function
/// it leaves uncalled is not compiled (`function.rs`, `uncalled`).
pub(super) fn take_in(unit: &Unit<'_>, body: &mut Body) -> Result<(), String> {
    run_steps(&STEPS[..1], unit, body)
}

/// Every step after the first, on a body [`take_in`] has been through.
pub(super) fn after_take_in(unit: &Unit<'_>, body: &mut Body) -> Result<(), String> {
    run_steps(&STEPS[1..], unit, body)
}

/// The largest body the unit's optional steps run on.
fn budget(switches: Switches) -> Budget {
    Budget {
        instructions: switches.limit(Limit::GuardInstructions),
        blocks: switches.limit(Limit::GuardBlocks),
        stack_slots: switches.limit(Limit::GuardStackSlots),
    }
}

/// Whether a run through the steps got to the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Attempt {
    Finished,
    /// The guard put the body back to what it was before the first step, and withholds the steps to blame.
    WentBack,
}

/// Takes the body through `steps`, and again from the first each time the guard undoes one: the guard then
/// withholds at least one step more, so the last run through is of the steps the body takes without a fault.
fn run_steps(steps: &[Step], unit: &Unit<'_>, body: &mut Body) -> Result<(), String> {
    let mid_end_before = body.mid_end;
    let tables_before = body.tables.len();
    while let Attempt::WentBack = attempt(steps, unit, body)? {
        body.restructured();
        body.mid_end = mid_end_before;
        body.tables.truncate(tables_before);
    }
    // Nothing is left to undo, and a body may wait long for its next step: it does not keep a copy meanwhile.
    let guard = std::mem::take(&mut body.guard);
    body.fallbacks.extend(guard.into_fallbacks());
    Ok(())
}

fn attempt(steps: &[Step], unit: &Unit<'_>, body: &mut Body) -> Result<Attempt, String> {
    let verifies = unit.switches.on(Switch::Verify);
    let verifies_each = verifies && unit.switches.on(Switch::VerifyEach);
    let guards = unit.switches.on(Switch::Guard);
    let budget = budget(unit.switches);

    let mut running = steps.iter().filter(|step| unit.switches.on(step.switch)).peekable();
    while let Some(step) = running.next() {
        let name = step.switch.name();
        let optional = step.check != Check::Own;
        let change = match guards && optional {
            true => match run_guarded(step, unit, body, &budget) {
                Some(change) => change,
                None => return Ok(Attempt::WentBack),
            },
            false => (step.run)(unit, body).map_err(|reason| format!("{name}: {reason}"))?,
        };

        if change == Change::Restructured {
            body.restructured();
        }
        let rewrote = change != Change::Nothing;
        if rewrote && optional {
            body.mid_end = MidEnd::Behind;
            if verifies {
                body.guard.rewrote(name);
            }
        }

        let next_is_checked = running.peek().is_some_and(|next| next.check != Check::Own);
        let waits_for_next = step.check == Check::WithStepAfter && next_is_checked;
        let verifies_now = verifies_each && !waits_for_next;
        if verifies_now && check(unit, body)? == Attempt::WentBack {
            return Ok(Attempt::WentBack);
        }
    }
    if verifies {
        return check(unit, body);
    }
    Ok(Attempt::Finished)
}

/// Runs one optional step through the guard, which leaves a step it withholds, or a step on a body over the
/// budget, having changed nothing. `None` when the step failed: the body went back.
fn run_guarded(step: &Step, unit: &Unit<'_>, body: &mut Body, budget: &Budget) -> Option<Change> {
    let name = step.switch.name();
    if !body.guard.admit(name, budget, &body.scratch.context.func) {
        return Some(Change::Nothing);
    }
    body.guarding = true;
    let ran = (step.run)(unit, body);
    body.guarding = false;
    match ran {
        Ok(change) => Some(change),
        Err(reason) => {
            body.guard.failed(name, reason, &mut body.scratch.context.func);
            None
        }
    }
}

/// Checks the body when a step rewrote it since the last check. A body the check refuses went back, unless the
/// guard held nothing to go back to, which is so in a unit that turned the guard off: the finding is then a
/// refusal that names the steps.
fn check(unit: &Unit<'_>, body: &mut Body) -> Result<Attempt, String> {
    match body.guard.check(&mut body.scratch.context.func, unit.isa) {
        Checked::Sound => Ok(Attempt::Finished),
        Checked::Undone => Ok(Attempt::WentBack),
        Checked::Refused(fallback) => Err(fallback.to_string()),
    }
}

fn inline(unit: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
    let caller = body.id.as_u32();
    let plan = unit.inlinable.plan(caller, body.function());
    if matches!(plan, Plan::Nothing) {
        return Ok(Change::Nothing);
    }
    // A body expanded with the unit takes the place of the one read, which the guard keeps without a copy.
    if let Plan::Expanded(expanded) = plan {
        body.replace_function(expanded.clone());
        return Ok(Change::Restructured);
    }
    let inlined = unit.inlinable.carry_out(plan, body.context()).map_err(|error| error.to_string())?;
    let change = if inlined {
        Change::Restructured
    } else {
        Change::Nothing
    };
    Ok(change)
}

/// Equality of a constant number of bytes, where the unit's `memcmp` was called for it. It runs once inlining has
/// brought such calls in, and before promotion and the mid-end, which work on the loads it leaves.
fn wide_compare(unit: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
    let Some(id) = unit.memcmp_id else {
        return Ok(Change::Nothing);
    };
    let memcmp = UserExternalName::new(FUNCTION_NAMESPACE, id.as_u32());
    let compared = wide_compare::rewrite(body.func(), &memcmp);
    let change = if compared.any() {
        Change::Rewrote
    } else {
        Change::Nothing
    };
    Ok(change)
}

fn promote(unit: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
    let (func, scratch) = body.func_to_promote();
    let promoted = promote::promote(func, unit.switches, scratch);
    let change = if promoted.slots > 0 {
        Change::Restructured
    } else {
        Change::Nothing
    };
    Ok(change)
}

/// What keeps a private slot from promotion, rewritten for the promotion right after it. A carried address that went
/// took a block parameter and its arguments with it, so the body counts as restructured.
fn sroa(unit: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
    let prepared = sroa::prepare(body.func(), unit.switches);
    let change = if prepared.carried > 0 {
        Change::Restructured
    } else if prepared.any() {
        Change::Rewrote
    } else {
        Change::Nothing
    };
    Ok(change)
}

/// The stores to slots that stay in memory which nothing can read, on the body's shared graph and dominator tree.
fn sroa_dead_stores(_unit: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
    if !sroa::holds_a_slot(body.function()) {
        return Ok(Change::Nothing);
    }
    let Flow { func, cfg, domtree } = body.flow();
    let removed = sroa::sweep(func, cfg, domtree);
    let change = if removed > 0 {
        Change::Rewrote
    } else {
        Change::Nothing
    };
    Ok(change)
}

/// Edge threading, which removes the blocks no edge enters any more itself, then, when the unit asks, promotion
/// again on a body it rewrote: the joins it takes apart are what kept a slot's address in a block parameter. The
/// step is checked in one run of the verifier with the bounds fold after it ([`Check::WithStepAfter`]): the fold
/// rewrites nearly every body this step does, and a run of its own was half of what the step cost.
fn thread(unit: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
    let limits = thread::Limits { copies: unit.switches.limit(Limit::ThreadCopies) };
    let threaded = thread::thread(body.func(), limits);
    if threaded.edges == 0 {
        return Ok(Change::Nothing);
    }

    let promotes_again = unit.switches.on(Switch::ThreadPromote) && unit.switches.on(Switch::Promote);
    if promotes_again {
        let (func, scratch) = body.func_to_promote();
        promote::promote(func, unit.switches, scratch);
    }
    Ok(Change::Restructured)
}

/// Redundant load elimination and store-to-load forwarding, sharing the body's graph and dominator tree with
/// the bounds fold right after it.
fn load_cse(_unit: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
    let Flow { func, cfg, domtree } = body.flow();
    let eliminated = load_cse::eliminate(func, cfg, domtree);
    let change = if eliminated.loads > 0 {
        Change::Rewrote
    } else {
        Change::Nothing
    };
    Ok(change)
}

/// Either run of the bounds fold, on the body's shared graph and dominator tree. A body with nothing the fold can
/// rewrite is left before they are computed. A fold that turned a branch into a jump can leave blocks nothing
/// reaches, which are removed here, with the analyses computed again for what is left.
fn const_loads(unit: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
    let rewritten = const_loads::fold(body.func(), &unit.const_data, unit.pointer_type);
    Ok(if rewritten.any() {
        Change::Rewrote
    } else {
        Change::Nothing
    })
}

fn narrow_i128_memory(_: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
    let rewritten = narrow_i128::split_memory(body.func());
    Ok(if rewritten.any() {
        Change::Rewrote
    } else {
        Change::Nothing
    })
}

fn narrow_i128(_: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
    if !narrow_i128::has_i128(body.function()) {
        return Ok(Change::Nothing);
    }
    let flow = body.flow();
    let rewritten = narrow_i128::rewrite(flow.func, flow.domtree);
    Ok(if rewritten.any() {
        Change::Rewrote
    } else {
        Change::Nothing
    })
}

fn bounds_fold(unit: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
    if !bounds_fold::holds_a_test(body.function()) {
        return Ok(Change::Nothing);
    }
    let parts = bounds_fold::Parts { implied: unit.switches.on(Switch::BoundsFoldImplied) };
    let flow = body.flow();
    let folded = bounds_fold::fold_flow(flow.func, flow.cfg, flow.domtree, parts);

    if folded.branches > 0 {
        body.remove_unreachable_blocks(unit).map_err(|reason| format!("removing unreachable blocks: {reason}"))?;
    }
    let change = if folded.any() {
        Change::Rewrote
    } else {
        Change::Nothing
    };
    Ok(change)
}

/// Either run of Cranelift's mid-end: legalisation, unreachable-code and constant-parameter removal, and the
/// e-graph rewrites. A body it has run on and no step has rewritten since is left as it is, unless the unit
/// turned that off.
fn mid_end(unit: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
    let skips_seen = unit.switches.on(Switch::MidEndSkipSeen);
    let seen = body.mid_end == MidEnd::Seen;
    let skipped = skips_seen && seen;
    if skipped {
        return Ok(Change::Nothing);
    }

    body.context().optimize(unit.isa, &mut ControlPlane::default()).map_err(|error| error.to_string())?;
    body.mid_end = MidEnd::Seen;
    Ok(Change::Restructured)
}

/// Loops of a small known number of turns, written out. It reads the loops as the first mid-end run leaves them
/// (the header's test straight on the counter, the arm that leaves outside the loop). A body it rewrote goes
/// through the bounds fold here, whichever of that fold's own runs the unit left on: each turn's branches on the
/// counter are decided by its constant only there, and the old loop and the arms no turn takes are removed. Then,
/// unless the unit turned that part off, the mid-end takes that body again: each turn's arithmetic on its constant
/// counter folds only there, and the second mid-end run is not on by default.
fn unroll(unit: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
    let limits =
        unroll::Limits { turns: unit.switches.limit(Limit::UnrollTurns), size: unit.switches.limit(Limit::UnrollSize) };
    let unrolled = unroll::unroll(body.func(), limits);
    if unrolled.loops == 0 {
        return Ok(Change::Nothing);
    }

    let parts = bounds_fold::Parts { implied: unit.switches.on(Switch::BoundsFoldImplied) };
    bounds_fold::fold_parts(body.func(), parts);
    body.remove_unreachable_blocks(unit).map_err(|reason| format!("removing unreachable blocks: {reason}"))?;
    if !unit.switches.on(Switch::UnrollMidEnd) {
        return Ok(Change::Rewrote);
    }

    if unit.switches.on(Switch::Verify) {
        cranelift_codegen::verify_function(body.func(), unit.isa)
            .map_err(|errors| format!("the written-out loops are an invalid function: {errors}"))?;
    }
    body.context().optimize(unit.isa, &mut ControlPlane::default()).map_err(|error| error.to_string())?;
    Ok(Change::Restructured)
}

/// The name a fill is called by in `func`: the unit's own `memset` when it has one, else Cranelift's library
/// function.
fn memset_name(unit: &Unit<'_>, func: &mut ir::Function) -> ExternalName {
    match unit.memset_id {
        Some(id) => {
            let name = UserExternalName::new(FUNCTION_NAMESPACE, id.as_u32());
            ExternalName::user(func.declare_imported_user_function(name))
        }
        None => ExternalName::LibCall(LibCall::Memset),
    }
}

fn loop_idiom(unit: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
    let func = body.func();
    let memset_name = memset_name(unit, func);
    if !loop_idiom::tests_a_parameter(func) {
        return Ok(Change::Nothing);
    }

    let flow = body.flow();
    let loops = loop_idiom::rewrite_flow(flow.func, flow.cfg, flow.domtree, unit.pointer_type, &memset_name);
    let change = if loops.any() {
        Change::Restructured
    } else {
        Change::Nothing
    };
    Ok(change)
}

/// A fill before each loop that stores one unchanging value a turn at consecutive addresses for a counted number
/// of turns: `Vec::resize` and its kin, which the loop idioms leave because the pointer is not the counter or the
/// value is not a constant. The loop stays behind the fill, so the step reads the loop only as far as one header
/// and one path of blocks back to it. A body is left before the graph is computed unless some block with
/// parameters ends in a conditional branch, as for the loop idioms.
fn counted_fill(unit: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
    if !loop_idiom::tests_a_parameter(body.function()) {
        return Ok(Change::Nothing);
    }
    let limits = counted_fill::Limits { turns: unit.switches.limit(Limit::CountedFillTurns) };
    let flow = body.flow();
    let found = counted_fill::find(flow.func, flow.cfg, unit.pointer_type, limits);
    if found.is_empty() {
        return Ok(Change::Nothing);
    }

    let func = body.func();
    let memset_name = memset_name(unit, func);
    counted_fill::write(func, &found, unit.pointer_type, &memset_name, limits);
    Ok(Change::Restructured)
}

/// Lookups in place of the switches whose arms only give constants. It runs on what the mid-end and the loop
/// steps leave, where an arm is a block of constants and a jump, and before the second run of diamond
/// flattening, which takes the two-way branches a lookup leaves alone and shares the verifier's run with it. The
/// arms nothing enters any more are removed here.
fn columns(unit: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
    let parts = columns::Parts { unreachable: unit.switches.on(Switch::LowerUnreachableEdges) };
    let limits = columns::Limits { extra: unit.switches.limit(Limit::ColumnsExtra) };
    let looked = columns::look_up(&mut body.scratch.context.func, unit.pointer_type, parts, limits, &mut body.tables);
    if looked.switches == 0 {
        return Ok(Change::Nothing);
    }
    body.remove_unreachable_blocks(unit).map_err(|reason| format!("removing unreachable blocks: {reason}"))?;
    Ok(Change::Rewrote)
}

/// Either run of diamond flattening: jumps in place of the two-way branches whose sides only pick values. The
/// run before the mid-end leaves it the picks to fold into the code after them; the run after it takes what the
/// mid-end and the loop steps laid bare, and the two-way branches the lookup tables left. The sides nothing
/// enters any more are removed here.
fn diamonds(unit: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
    let limits = diamonds::Limits { selects: unit.switches.limit(Limit::DiamondSelects) };
    let flattened = diamonds::flatten(body.func(), limits);
    if flattened.branches == 0 {
        return Ok(Change::Nothing);
    }
    body.remove_unreachable_blocks(unit).map_err(|reason| format!("removing unreachable blocks: {reason}"))?;
    Ok(Change::Rewrote)
}

/// Adjacent stores as fewer and wider ones, and adjacent loads joined into one value as one load. It runs on what
/// the late load elimination and the dead-store sweep leave, which take the stores and loads that need not be
/// there at all, and is checked in one run of the verifier with them and the bounds fold after it
/// ([`Check::WithStepAfter`]): at the end of the order, where a run of its own checked every body it rewrote, it
/// cost this program's steps 2.1% of their time over the tree in place of 1.5%, for the same stores and loads
/// left. What there is to rewrite is found on the body as it is read, so a body with nothing is not copied for
/// the guard. No block and no branch changes.
fn slp(unit: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
    let parts = slp::Parts {
        constants: unit.switches.on(Switch::SlpConstants),
        copies: unit.switches.on(Switch::SlpCopies),
        split: unit.switches.on(Switch::SlpSplit),
        joined: unit.switches.on(Switch::SlpJoined),
    };
    let found = slp::find(body.function(), parts);
    if found.is_empty() {
        return Ok(Change::Nothing);
    }
    slp::write(body.func(), &found);
    Ok(Change::Rewrote)
}

/// Loops tested at their head, rotated for the step after: `carried` moves a load only from the top of a loop's
/// header, and rotation makes the top of the body that. It runs after the loop idioms, the counted fills and the
/// unrolling, which read a loop as tested at its head, and shares the verifier's run with `carried`, which
/// rewrites what it rotated. Off unless the unit names it, as the part of `carried` it works for is
/// (`switches.rs`). A body with no branch back is left before it is copied for the guard.
fn rotate(unit: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
    if !hoist::branches_back(body.function()) {
        return Ok(Change::Nothing);
    }
    let limits = loop_opt::rotate::Limits { header: unit.switches.limit(Limit::RotateHeader) };
    let wanted = match unit.switches.on(Switch::RotateEvery) {
        true => loop_opt::rotate::Wanted::Every,
        false => loop_opt::rotate::Wanted::ForLoads,
    };
    let rotated = loop_opt::rotate::rotate(body.func(), limits, wanted);
    let change = match rotated.loops {
        0 => Change::Nothing,
        _ => Change::Restructured,
    };
    Ok(change)
}

/// Loads taken out of loops: known before the loop, moved before it, or carried from turn to turn. Only the first
/// is on unless the unit names the others: it adds no instruction, and the other two cost the tree's program more
/// than they saved it (`switches.rs`). A body with no branch back is left before it is copied for the guard.
fn carried(unit: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
    if !hoist::branches_back(body.function()) {
        return Ok(Change::Nothing);
    }
    let parts = loop_opt::carried::Parts {
        known: unit.switches.on(Switch::CarriedKnown),
        moved: unit.switches.on(Switch::CarriedMoved),
        carried: unit.switches.on(Switch::CarriedTurns),
    };
    let taken = loop_opt::carried::carry(body.func(), parts);
    let change = match (taken.any(), taken.restructured()) {
        (false, _) => Change::Nothing,
        (true, false) => Change::Rewrote,
        (true, true) => Change::Restructured,
    };
    Ok(change)
}

/// Loads of the frame's own bytes and conditional traps a loop repeats the same on every turn, moved to the block
/// before it. Two parts are left off. Operations with no effect: moved, they cost less fuel and no less time,
/// because the runner's own compiler hoists them again (0.09% less fuel on the tree and 0.11% more instructions
/// retired, measured with the part on). Loads through a pointer: the loops where one may move are mostly an
/// iterator's `next` that turns once or twice a call, where the load before the loop saves nothing and its value
/// is then held across the loop (0.14% more instructions and 0.03% more fuel on the tree, nothing on jaq or any
/// seam benchmark, measured with only that part on).
fn hoist(unit: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
    let parts = hoist::Parts {
        pure: false,
        pointer_loads: false,
        loads: unit.switches.on(Switch::HoistLoads),
        checks: unit.switches.on(Switch::HoistChecks),
        frame_loads: unit.switches.on(Switch::HoistFrameLoads),
        merge_loads: unit.switches.on(Switch::HoistMergeLoads),
    };
    let hoisted = hoist::hoist_parts(body.func(), parts);
    let change = match (hoisted.any(), hoisted.preheaders) {
        (false, _) => Change::Nothing,
        (true, 0) => Change::Rewrote,
        (true, _) => Change::Restructured,
    };
    Ok(change)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guard::{Cause, Excess, Measure};
    use clif_to_wasm::AddressType;
    use clif_to_wasm::object_module::frontend_isa;
    use cranelift_codegen::cursor::{Cursor, FuncCursor};
    use cranelift_codegen::ir::{InstBuilder, types};
    use cranelift_codegen::isa::OwnedTargetIsa;
    use cranelift_codegen::settings::{self, Configurable, Flags};

    fn isa() -> OwnedTargetIsa {
        let mut builder = settings::builder();
        builder.set("opt_level", "speed_and_size").unwrap();
        frontend_isa(Flags::new(builder), AddressType::I32).unwrap()
    }

    fn unit(isa: &dyn TargetIsa, switches: Switches) -> Unit<'_> {
        let mut scratch = Scratch::default();
        let inlinable = Inlinable::of(std::iter::empty(), &Default::default(), isa.flags(), switches, &mut scratch);
        Unit {
            isa,
            switches,
            inlinable,
            scratch: RefCell::new(scratch),
            pointer_type: types::I32,
            memset_id: None,
            memcmp_id: None,
            const_data: const_loads::ReadOnlyData::default(),
        }
    }

    fn switches(off: &[Switch]) -> Switches {
        let flags: Vec<(String, String)> =
            off.iter().map(|switch| (format!("emit.{}", switch.name()), "off".to_owned())).collect();
        super::super::switches::tell(&flags).unwrap().switches
    }

    /// The settings of a unit that names the second mid-end run on, which is off unless named.
    fn with_the_second_mid_end_run() -> Switches {
        let flags = [(format!("emit.{}", Switch::MidEndLate.name()), "on".to_owned())];
        super::super::switches::tell(&flags).unwrap().switches
    }

    /// A function whose one slot `promote.rs` makes a value.
    fn body_with_a_confined_slot() -> Body {
        let text = "function u0:0(i32) -> i32 system_v {
            ss0 = explicit_slot 4, align = 4
        block0(v0: i32):
            v1 = stack_addr.i32 ss0
            store notrap v0, v1
            v2 = stack_addr.i32 ss0
            v3 = load.i32 notrap v2
            return v3
        }";
        let function = cranelift_reader::parse_functions(text).unwrap().pop().unwrap();
        Body::new(FuncId::from_u32(0), function)
    }

    /// A function with a loop, a join and two slots, one of which is written on both sides of the join: every
    /// table of the scratch is filled for it, and for more blocks and instructions than the bodies above have.
    fn body_with_a_loop_and_a_join() -> Body {
        let text = "function u0:0(i32, i32) -> i32 system_v {
            ss0 = explicit_slot 8, align = 4
            ss1 = explicit_slot 4, align = 4
        block0(v0: i32, v1: i32):
            v2 = stack_addr.i32 ss0
            v3 = stack_addr.i32 ss1
            store notrap v0, v2
            store notrap v1, v3
            brif v0, block1, block2
        block1:
            store notrap v1, v2+4
            jump block3
        block2:
            store notrap v0, v2+4
            jump block3
        block3:
            v4 = load.i32 notrap v2+4
            v5 = load.i32 notrap v3
            v6 = iadd v4, v5
            store notrap v6, v3
            v11 = iconst.i32 100
            v7 = icmp ult v6, v11
            brif v7, block3, block4
        block4:
            v8 = load.i32 notrap v3
            v9 = load.i32 notrap v2
            v10 = iadd v8, v9
            return v10
        }";
        let function = cranelift_reader::parse_functions(text).unwrap().pop().unwrap();
        Body::new(FuncId::from_u32(0), function)
    }

    /// Catches a table of the unit's scratch that is read before it is computed anew: an analysis or a pass table
    /// left by the function before would then steer the steps of the next one, and a unit's object would depend
    /// on the order of its functions. Each body is taken through every step after a body of another shape, in
    /// the same scratch, and must come out as it does alone in a scratch of its own.
    #[test]
    fn a_body_stepped_after_another_in_the_units_scratch_is_as_stepped_alone() {
        let isa = isa();
        let makers: [fn() -> Body; 2] = [body_with_a_confined_slot, body_with_a_loop_and_a_join];
        for (first, second) in [(0, 1), (1, 0)] {
            let mut alone = makers[second]();
            run(&unit(&*isa, Switches::default()), &mut alone).unwrap();

            let shared = unit(&*isa, Switches::default());
            let mut before = makers[first]();
            before.with_scratch(&shared, |body| run(&shared, body)).unwrap();
            let mut after = makers[second]();
            after.with_scratch(&shared, |body| run(&shared, body)).unwrap();

            assert_eq!(after.function().display().to_string(), alone.function().display().to_string());
            assert_eq!(after.take_fallbacks(), alone.take_fallbacks());
        }
    }

    /// Catches a body that leaves its function or its analyses in the unit's scratch, where the next body's
    /// lowering would check them against another function, and a body that comes back without its own function.
    #[test]
    fn a_body_gives_the_units_scratch_back_at_rest_and_keeps_its_function() {
        let isa = isa();
        let unit = unit(&*isa, Switches::default());
        let mut body = body_with_a_loop_and_a_join();
        let signature = body.function().signature.clone();

        body.with_scratch(&unit, |body| {
            body.flow();
        });

        let scratch = unit.scratch.borrow();
        assert!(!scratch.context.cfg.is_valid());
        assert!(!scratch.context.domtree.is_valid());
        assert_eq!(scratch.context.func.layout.blocks().count(), 0);
        assert_eq!(body.function().signature, signature);
        assert_eq!(body.function().layout.blocks().count(), 5);
        assert_eq!(body.flow, Analysis::Stale);
    }

    /// Catches a body that replaces its function under the guard without the guard holding the one replaced: a
    /// step undone after it would then leave the function the step wrote.
    #[test]
    fn a_function_replaced_under_the_guard_comes_back_when_the_step_is_undone() {
        fn replace_and_give_up(_: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
            let replacement = body_that_returns_its_parameter().scratch.context.func;
            body.replace_function(replacement);
            Err("no room".to_owned())
        }
        let isa = isa();
        let mut body = body_with_a_confined_slot();
        let before = body.function().display().to_string();
        let steps = [Step { switch: Switch::Inline, run: replace_and_give_up, check: Check::Verified }];

        run_steps(&steps, &unit(&*isa, Switches::default()), &mut body).unwrap();

        assert_eq!(body.function().display().to_string(), before);
        assert_eq!(body.take_fallbacks().len(), 1);
    }

    /// The loads and stores left in the body.
    fn memory_accesses(body: &mut Body) -> usize {
        let func = body.func();
        let instructions = func.layout.blocks().flat_map(|block| func.layout.block_insts(block));
        let accesses = instructions.filter(|&inst| {
            let opcode = func.dfg.insts[inst].opcode();
            opcode.can_load() || opcode.can_store()
        });
        accesses.count()
    }

    /// Catches a switch the order does not honour: a step that still runs in a unit that turned it off, which
    /// would make the leave-one-out table and a bisection by switches say nothing. The mid-end is off in both
    /// runs so that what is left of the slot is the promotion's doing alone.
    #[test]
    fn a_step_runs_unless_its_switch_is_off() {
        let isa = isa();

        let mut promoted = body_with_a_confined_slot();
        let without_mid_end = switches(&[Switch::MidEndEarly, Switch::MidEndLate]);
        run(&unit(&*isa, without_mid_end), &mut promoted).unwrap();
        assert_eq!(memory_accesses(&mut promoted), 0);

        let mut kept = body_with_a_confined_slot();
        let without_promote = switches(&[
            Switch::Promote,
            Switch::LoadCseEarly,
            Switch::LoadCseLate,
            Switch::MidEndEarly,
            Switch::MidEndLate,
        ]);
        run(&unit(&*isa, without_promote), &mut kept).unwrap();
        assert_eq!(memory_accesses(&mut kept), 2);
    }

    fn body_that_returns_its_parameter() -> Body {
        let text = "function u0:0(i32) -> i32 system_v {
        block0(v0: i32):
            return v0
        }";
        let function = cranelift_reader::parse_functions(text).unwrap().pop().unwrap();
        Body::new(FuncId::from_u32(0), function)
    }

    /// A stand-in for a pass that leaves work for the mid-end: the function returns its parameter plus zero.
    fn add_zero_to_the_result(_: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
        let func = body.func();
        let entry = func.layout.entry_block().unwrap();
        let parameter = func.dfg.block_params(entry)[0];

        let mut cursor = FuncCursor::new(func).at_last_inst(entry);
        cursor.remove_inst();
        let zero = cursor.ins().iconst(types::I32, 0);
        let sum = cursor.ins().iadd(parameter, zero);
        cursor.ins().return_(&[sum]);
        Ok(Change::Rewrote)
    }

    fn additions(body: &mut Body) -> usize {
        let func = body.func();
        let instructions = func.layout.blocks().flat_map(|block| func.layout.block_insts(block));
        instructions.filter(|&inst| func.dfg.insts[inst].opcode() == ir::Opcode::Iadd).count()
    }

    /// Catches a rewriting step that does not put the body behind the mid-end again: the second run would then
    /// skip the one body it is there for, and what a step wrote after the first run would reach the lowering as
    /// written.
    #[test]
    fn the_second_mid_end_run_takes_a_body_a_step_rewrote_since_the_first() {
        let isa = isa();
        let mut body = body_that_returns_its_parameter();
        let steps = [
            Step { switch: Switch::DiamondsEarly, run: diamonds, check: Check::Verified },
            Step { switch: Switch::MidEndEarly, run: mid_end, check: Check::Own },
            Step { switch: Switch::LoopIdiom, run: add_zero_to_the_result, check: Check::Verified },
            Step { switch: Switch::MidEndLate, run: mid_end, check: Check::Own },
        ];

        run_steps(&steps, &unit(&*isa, with_the_second_mid_end_run()), &mut body).unwrap();
        assert_eq!(additions(&mut body), 0);
    }

    /// Catches the mid-end running again on what it left itself, which is the time the skip exists to save, and
    /// a skip the unit cannot turn off, which would leave the leave-one-out table without its row.
    #[test]
    fn the_mid_end_leaves_a_body_it_has_seen_unless_the_unit_turns_that_off() {
        let isa = isa();

        let skipping = unit(&*isa, Switches::default());
        let mut seen = body_that_returns_its_parameter();
        assert_eq!(mid_end(&skipping, &mut seen), Ok(Change::Restructured));
        assert_eq!(mid_end(&skipping, &mut seen), Ok(Change::Nothing));

        let repeating = unit(&*isa, switches(&[Switch::MidEndSkipSeen]));
        let mut repeated = body_that_returns_its_parameter();
        assert_eq!(mid_end(&repeating, &mut repeated), Ok(Change::Restructured));
        assert_eq!(mid_end(&repeating, &mut repeated), Ok(Change::Restructured));
    }

    /// A stand-in for a pass with a fault: it returns the first parameter from a function that returns nothing.
    fn break_the_return(_: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
        let func = body.func();
        let entry = func.layout.entry_block().unwrap();
        let parameter = func.dfg.block_params(entry)[0];

        let mut cursor = FuncCursor::new(func).at_last_inst(entry);
        cursor.remove_inst();
        cursor.ins().return_(&[parameter]);
        Ok(Change::Rewrote)
    }

    fn unreachable_step(_: &Unit<'_>, _: &mut Body) -> Result<Change, String> {
        panic!("a step ran on a body the verifier refused");
    }

    /// Catches the driver handing a body a pass broke to the next step, or on to the lowering, in a unit that
    /// turned the guard off: the fault must be a refusal that names the step, raised before anything else sees the
    /// body.
    #[test]
    fn a_step_that_leaves_an_invalid_function_is_refused_by_name_without_the_guard() {
        let isa = isa();
        let text = "function u0:0(i32) system_v {
        block0(v0: i32):
            return
        }";
        let function = cranelift_reader::parse_functions(text).unwrap().pop().unwrap();
        let mut body = Body::new(FuncId::from_u32(0), function);
        let steps = [
            Step { switch: Switch::Promote, run: break_the_return, check: Check::Verified },
            Step { switch: Switch::LoopIdiom, run: unreachable_step, check: Check::Verified },
        ];

        let refusal = run_steps(&steps, &unit(&*isa, switches(&[Switch::Guard])), &mut body).unwrap_err();
        assert!(refusal.starts_with("promote left an invalid function"), "{refusal}");
    }

    fn body_that_returns_nothing() -> Body {
        let text = "function u0:0(i32) system_v {
        block0(v0: i32):
            return
        }";
        let function = cranelift_reader::parse_functions(text).unwrap().pop().unwrap();
        Body::new(FuncId::from_u32(0), function)
    }

    /// A stand-in for a sound pass: a constant nothing uses, before the return.
    fn add_an_unused_constant(_: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
        let func = body.func();
        let entry = func.layout.entry_block().unwrap();
        FuncCursor::new(func).at_last_inst(entry).ins().iconst(types::I32, 7);
        Ok(Change::Rewrote)
    }

    fn constants(body: &mut Body) -> usize {
        let func = body.func();
        let instructions = func.layout.blocks().flat_map(|block| func.layout.block_insts(block));
        instructions.filter(|&inst| func.dfg.insts[inst].opcode() == ir::Opcode::Iconst).count()
    }

    /// Catches the three ways the order could misuse the guard: a fault that still refuses the function, a fault
    /// that costs the body what a sound step before it wrote, because the steps are not run again once the body
    /// went back, and a fault that stops the steps after it.
    #[test]
    fn a_step_that_leaves_an_invalid_function_is_undone_and_the_steps_around_it_stand() {
        let isa = isa();
        let mut body = body_that_returns_nothing();
        let steps = [
            Step { switch: Switch::WideCompare, run: add_an_unused_constant, check: Check::Verified },
            Step { switch: Switch::Promote, run: break_the_return, check: Check::Verified },
            Step { switch: Switch::LoopIdiom, run: add_an_unused_constant, check: Check::Verified },
        ];

        run_steps(&steps, &unit(&*isa, Switches::default()), &mut body).unwrap();

        cranelift_codegen::verify_function(body.function(), &*isa).unwrap();
        assert_eq!(constants(&mut body), 2);
        let fallbacks = body.take_fallbacks();
        let [fallback] = fallbacks.as_slice() else {
            panic!("{fallbacks:?}");
        };
        assert_eq!(fallback.passes, ["promote"]);
        assert!(matches!(fallback.cause, Cause::Invalid { .. }), "{fallback}");
    }

    fn give_up(unit: &Unit<'_>, body: &mut Body) -> Result<Change, String> {
        add_an_unused_constant(unit, body)?;
        Err("no room".to_owned())
    }

    /// Catches a step's own failure refusing the function under the guard, or leaving what the step had written
    /// before it gave up.
    #[test]
    fn a_step_that_fails_is_undone() {
        let isa = isa();
        let mut body = body_that_returns_nothing();
        let steps = [Step { switch: Switch::Promote, run: give_up, check: Check::Verified }];

        run_steps(&steps, &unit(&*isa, Switches::default()), &mut body).unwrap();

        assert_eq!(constants(&mut body), 0);
        let cause = Cause::Failed { reason: "no room".to_owned() };
        assert_eq!(body.take_fallbacks(), [Fallback { passes: vec!["promote"], cause }]);
    }

    /// Catches a step that shares the check of the step after it being left in the body when that check refuses:
    /// the fault may be in either, so both go, and the step after them still runs.
    #[test]
    fn steps_checked_together_are_undone_together() {
        let isa = isa();
        let mut body = body_that_returns_nothing();
        let steps = [
            Step { switch: Switch::Thread, run: add_an_unused_constant, check: Check::WithStepAfter },
            Step { switch: Switch::BoundsFoldEarly, run: break_the_return, check: Check::Verified },
            Step { switch: Switch::LoopIdiom, run: add_an_unused_constant, check: Check::Verified },
        ];

        run_steps(&steps, &unit(&*isa, Switches::default()), &mut body).unwrap();

        cranelift_codegen::verify_function(body.function(), &*isa).unwrap();
        assert_eq!(constants(&mut body), 1);
        let passes: Vec<_> = body.take_fallbacks().into_iter().map(|fallback| fallback.passes).collect();
        assert_eq!(passes, [["thread", "bounds_fold_early"]]);
    }

    /// Catches a budget the unit sets that the order does not read, or reads for the wrong count, and a budget
    /// kept on the mid-end, which is not optional: its work on the body is what shows it ran.
    #[test]
    fn a_body_over_the_units_budget_skips_the_optional_steps_and_keeps_the_mid_end() {
        let isa = isa();
        let flags = [("emit.guard_instructions".to_owned(), "1".to_owned())];
        let one_instruction = super::super::switches::tell(&flags).unwrap().switches;
        let steps = [
            Step { switch: Switch::LoopIdiom, run: unreachable_step, check: Check::Verified },
            Step { switch: Switch::MidEndEarly, run: mid_end, check: Check::Own },
        ];

        let mut body = body_that_returns_its_parameter();
        add_zero_to_the_result(&unit(&*isa, one_instruction), &mut body).unwrap();
        run_steps(&steps, &unit(&*isa, one_instruction), &mut body).unwrap();

        assert_eq!(additions(&mut body), 0);
        // The body's three instructions, and the return the stand-in replaced.
        let excess = Excess { measure: Measure::Instructions, count: 4, limit: 1 };
        assert_eq!(body.take_fallbacks(), [Fallback { passes: vec!["loop_idiom"], cause: Cause::OverBudget(excess) }]);
    }

    fn rewrite_nothing(_: &Unit<'_>, _: &mut Body) -> Result<Change, String> {
        Ok(Change::Rewrote)
    }

    /// Catches the one check going missing in a unit that turned the check after each step off: a body a pass
    /// broke would then reach the lowering under a setting that promises it is verified once. The refusal comes
    /// after the last step and names every step that rewrote.
    #[test]
    fn a_unit_that_verifies_once_refuses_an_invalid_function_after_the_last_step() {
        let isa = isa();
        let text = "function u0:0(i32) system_v {
        block0(v0: i32):
            return
        }";
        let function = cranelift_reader::parse_functions(text).unwrap().pop().unwrap();
        let mut body = Body::new(FuncId::from_u32(0), function);
        let steps = [
            Step { switch: Switch::Promote, run: break_the_return, check: Check::Verified },
            Step { switch: Switch::LoopIdiom, run: rewrite_nothing, check: Check::Verified },
        ];

        let once = unit(&*isa, switches(&[Switch::VerifyEach, Switch::Guard]));
        let refusal = run_steps(&steps, &once, &mut body).unwrap_err();
        assert!(refusal.starts_with("promote, loop_idiom left an invalid function"), "{refusal}");
    }

    /// Catches a step that shares the check of the step after it letting a broken body past: on to a third
    /// step, or into a step that checks itself, as the mid-end does, whose own check would then be of what it made
    /// of the broken body. The refusal names the steps that rewrote and comes before the third step runs; before
    /// a step that checks itself it comes at once.
    #[test]
    fn a_step_checked_with_the_one_after_it_is_refused_before_a_third_step_or_one_that_checks_itself() {
        let isa = isa();
        let text = "function u0:0(i32) system_v {
        block0(v0: i32):
            return
        }";
        let body = || Body::new(FuncId::from_u32(0), cranelift_reader::parse_functions(text).unwrap().pop().unwrap());
        let unit = unit(&*isa, switches(&[Switch::Guard]));

        let shared = [
            Step { switch: Switch::Promote, run: break_the_return, check: Check::WithStepAfter },
            Step { switch: Switch::BoundsFoldEarly, run: rewrite_nothing, check: Check::Verified },
            Step { switch: Switch::LoopIdiom, run: unreachable_step, check: Check::Verified },
        ];
        let refusal = run_steps(&shared, &unit, &mut body()).unwrap_err();
        assert!(refusal.starts_with("promote, bounds_fold_early left an invalid function"), "{refusal}");

        let before_its_own_check = [
            Step { switch: Switch::Promote, run: break_the_return, check: Check::WithStepAfter },
            Step { switch: Switch::MidEndEarly, run: unreachable_step, check: Check::Own },
        ];
        let refusal = run_steps(&before_its_own_check, &unit, &mut body()).unwrap_err();
        assert!(refusal.starts_with("promote left an invalid function"), "{refusal}");
    }
}
