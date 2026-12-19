//! Optional passes that cannot cost a function its code: each runs under a budget and a check, and is undone when
//! either says no.
//!
//! A pass that only makes code better is one the function can do without. Run through a [`Guard`], such a pass
//!
//! - does not run on a function larger than its [`Budget`], so that a pass whose work grows faster than the function
//!   never meets the one generated body that would take it minutes;
//! - is followed, when it says it rewrote, by a check: the signature and the entry block are as they were, and
//!   Cranelift's verifier takes the function;
//! - is undone when it fails or the check refuses, and compilation goes on without it.
//!
//! Each of the three leaves a [`Fallback`] that names the passes and the cause, for the build's notes. Nothing is
//! refused and nothing invalid reaches the next pass.
//!
//! Undoing is going back and running again. The guard holds one copy of the function, from before the first pass
//! wrote to it. When a pass is to be undone, the function becomes that copy again, the guard withholds the pass
//! from then on ([`Guard::admit`] says no), and the caller runs its passes again from the first: the passes are
//! functions of what they are given, so the function comes out as if the withheld pass had never been in the
//! sequence, with everything the sound passes do. A fault is rare, so running again costs nothing that matters,
//! and it is what keeps the guard cheap on every function that has none:
//!
//! - One copy a function, however many passes rewrite it and however many checks it passes. A copy after each
//!   check, to go back only that far, was three and a half copies a function and 2% of this program's time over
//!   the units of the tree; one copy is 1%.
//! - The copy is taken by [`Guard::snapshot`], which a caller may put off until an admitted pass first asks to
//!   write: a function no pass has anything to do on is never copied. A pass that replaces the function whole
//!   hands the one it replaced to [`Guard::keep`], which is then that copy without copying.
//! - A pass that says it changed nothing is not checked.
//! - Passes that usually rewrite the same functions can share one check: note each with [`Guard::rewrote`] and
//!   call [`Guard::check`] once. They are then withheld together.
//!
//! To guard one pass alone, call [`run_optional_pass`]. To guard a sequence, hold one [`Guard`] for the function:
//! call [`Guard::admit`] before each pass, [`Guard::snapshot`] before the pass writes, [`Guard::rewrote`] or
//! [`Guard::failed`] after it, and [`Guard::check`] where the function is to be checked; when either of the last
//! two says the function went back, start the sequence again. `object/pipeline.rs` does so for every step of its
//! order, and takes the snapshot where a step asks its body for the function to write to.
//!
//! The shape follows the optional stages of Rattle's optimizer (Apache-2.0), which save a function, run a stage and
//! go back when a step of it stopped, and its notes of what each function lost and why. No code or constant is
//! taken from it.

use cranelift_codegen::ir::Function;
use cranelift_codegen::isa::TargetIsa;
use std::fmt;

/// The largest function an optional pass is run on.
///
/// The counts are the function's tables, which are read in constant time: an instruction or a block a pass removed
/// from the layout is still counted. A function is over the budget when any count is above its limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    pub instructions: usize,
    pub blocks: usize,
    pub stack_slots: usize,
}

impl Budget {
    /// A budget no function is over.
    pub const UNLIMITED: Budget = Budget { instructions: usize::MAX, blocks: usize::MAX, stack_slots: usize::MAX };

    /// The first count of `func` that is above its limit.
    pub fn excess(&self, func: &Function) -> Option<Excess> {
        let counts = [
            (Measure::Instructions, func.dfg.num_insts(), self.instructions),
            (Measure::Blocks, func.dfg.num_blocks(), self.blocks),
            (Measure::StackSlots, func.sized_stack_slots.len(), self.stack_slots),
        ];
        let over = counts.into_iter().find(|&(_, count, limit)| count > limit);
        over.map(|(measure, count, limit)| Excess { measure, count, limit })
    }
}

/// What a budget counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Measure {
    Instructions,
    Blocks,
    StackSlots,
}

impl fmt::Display for Measure {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Measure::Instructions => "instructions",
            Measure::Blocks => "blocks",
            Measure::StackSlots => "stack slots",
        })
    }
}

/// A count of a function that is above its limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Excess {
    pub measure: Measure,
    pub count: usize,
    pub limit: usize,
}

/// Why a function is without what a pass would have done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cause {
    /// The function is over the budget: the pass did not run.
    OverBudget(Excess),
    /// The pass gave up, with this reason, and was undone.
    Failed { reason: String },
    /// The passes left the function with another signature, and were undone.
    SignatureChanged,
    /// The passes left the function with another entry block, or none, and were undone.
    EntryChanged,
    /// Cranelift's verifier refused the function the passes left, with these findings on one line.
    Invalid { findings: String },
}

impl fmt::Display for Cause {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Cause::OverBudget(Excess { measure, count, limit }) => {
                write!(out, "did not run on a function of {count} {measure}, over the budget of {limit}")
            }
            Cause::Failed { reason } => write!(out, "failed: {reason}"),
            Cause::SignatureChanged => out.write_str("changed the function's signature"),
            Cause::EntryChanged => out.write_str("changed the function's entry block"),
            Cause::Invalid { findings } => write!(out, "left an invalid function: {findings}"),
        }
    }
}

/// One time a function went without optional passes: which, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fallback {
    /// The passes the function is without, in the order they ran or were turned away. More than one when passes
    /// shared a check, or were turned away for the same count.
    pub passes: Vec<&'static str>,
    pub cause: Cause,
}

impl fmt::Display for Fallback {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} {}", self.passes.join(", "), self.cause)
    }
}

/// A fallback, with the symbol name of the function it happened to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionFallback {
    pub function: String,
    pub fallback: Fallback,
}

impl fmt::Display for FunctionFallback {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "`{}`: {}", self.function, self.fallback)
    }
}

/// What [`Guard::check`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum Checked {
    /// Nothing to check, or the function passed: go on.
    Sound,
    /// The check refused, and the function has gone back to the snapshot. The passes that were checked are
    /// withheld and the fallback is kept: run the sequence again.
    Undone,
    /// The check refused and no snapshot was held, because the caller took none: the function is as the passes
    /// left it, and is the caller's to refuse.
    Refused(Fallback),
}

/// One function's way through a sequence of optional passes: the copy to go back to, the passes not yet checked,
/// the passes it is to go without, and why.
#[derive(Default)]
pub struct Guard {
    /// The function as it was when [`Guard::snapshot`] was first called: before any pass wrote to it.
    snapshot: Option<Function>,
    /// The passes that rewrote the function since the last check.
    unchecked: Vec<&'static str>,
    /// The passes that do not run on this function any more: each was over the budget, failed, or was among the
    /// passes a check refused.
    withheld: Vec<&'static str>,
    fallbacks: Vec<Fallback>,
}

impl Guard {
    /// Call before running `pass` on `func`: whether it may run. A pass does not run when the function is over
    /// the budget, which is then a fallback kept here, or when the pass has been withheld before. A pass that may
    /// run may write once [`Guard::snapshot`] has been called.
    pub fn admit(&mut self, pass: &'static str, budget: &Budget, func: &Function) -> bool {
        if self.withheld.contains(&pass) {
            return false;
        }
        let Some(excess) = budget.excess(func) else {
            return true;
        };
        self.withheld.push(pass);
        let cause = Cause::OverBudget(excess);
        // Passes turned away one after another for the same count are one fallback, and one line of the notes.
        match self.fallbacks.last_mut().filter(|last| last.cause == cause) {
            Some(last) => last.passes.push(pass),
            None => self.fallbacks.push(Fallback { passes: vec![pass], cause }),
        }
        false
    }

    /// Call before an admitted pass first writes to `func`, and as often again as is convenient: the function is
    /// copied only when no copy is held. What a pass writes with no snapshot held cannot be undone.
    pub fn snapshot(&mut self, func: &Function) {
        if self.snapshot.is_none() {
            self.snapshot = Some(func.clone());
        }
    }

    /// As [`Guard::snapshot`], of a function the caller no longer needs: `func` as it was before an admitted pass
    /// replaced it whole. It is kept when no copy is held, and nothing is copied.
    pub fn keep(&mut self, func: Function) {
        if self.snapshot.is_none() {
            self.snapshot = Some(func);
        }
    }

    /// Call when an admitted pass says it rewrote the function: the next [`Guard::check`] is of its work. A pass
    /// that says it changed nothing needs no call, and costs no check.
    pub fn rewrote(&mut self, pass: &'static str) {
        self.unchecked.push(pass);
    }

    /// Call when an admitted pass gave up with `reason`. `func` goes back to the snapshot, the pass is withheld
    /// and the fallback kept: run the sequence again.
    pub fn failed(&mut self, pass: &'static str, reason: String, func: &mut Function) {
        self.go_back(func, Fallback { passes: vec![pass], cause: Cause::Failed { reason } });
    }

    /// Checks `func` when a pass rewrote it since the last check: against the snapshot, when one is held, for its
    /// signature and entry block, and then by Cranelift's verifier.
    pub fn check(&mut self, func: &mut Function, isa: &dyn TargetIsa) -> Checked {
        if self.unchecked.is_empty() {
            return Checked::Sound;
        }
        let Some(cause) = self.finding(func, isa) else {
            self.unchecked.clear();
            return Checked::Sound;
        };
        let fallback = Fallback { passes: std::mem::take(&mut self.unchecked), cause };
        if self.snapshot.is_none() {
            return Checked::Refused(fallback);
        }
        self.go_back(func, fallback);
        Checked::Undone
    }

    /// Ends the sequence: each time the function went without passes, in the order it happened.
    pub fn into_fallbacks(self) -> Vec<Fallback> {
        self.fallbacks
    }

    /// What is wrong with the function the unchecked passes left, cheapest test first.
    fn finding(&self, func: &Function, isa: &dyn TargetIsa) -> Option<Cause> {
        if let Some(before) = &self.snapshot {
            if func.signature != before.signature {
                return Some(Cause::SignatureChanged);
            }
            let entry = func.layout.entry_block();
            if entry.is_none() || entry != before.layout.entry_block() {
                return Some(Cause::EntryChanged);
            }
        }
        let errors = cranelift_codegen::verify_function(func, isa).err()?;
        let findings = errors.to_string().split_whitespace().collect::<Vec<_>>().join(" ");
        Some(Cause::Invalid { findings })
    }

    /// Puts `func` back to the snapshot and withholds the passes of `fallback`. With no snapshot held nothing has
    /// written to the function, which is then already what it was. The snapshot is given up for the function: the
    /// sequence that runs again takes it anew, of the same function.
    fn go_back(&mut self, func: &mut Function, fallback: Fallback) {
        if let Some(snapshot) = self.snapshot.take() {
            *func = snapshot;
        }
        self.unchecked.clear();
        self.withheld.extend(&fallback.passes);
        self.fallbacks.push(fallback);
    }
}

/// Runs one optional pass on `func` under `budget`, alone.
///
/// The pass says whether it rewrote the function, or why it gave up. `Ok` is what the pass said, with the function
/// checked when that was `true`. An error is the record of a fallback: `func` is then exactly as it was given, and
/// the caller goes on with it.
pub fn run_optional_pass(
    func: &mut Function,
    isa: &dyn TargetIsa,
    name: &'static str,
    budget: &Budget,
    pass: impl FnOnce(&mut Function) -> Result<bool, String>,
) -> Result<bool, Fallback> {
    let mut guard = Guard::default();
    let rewrote = guard.admit(name, budget, func) && {
        guard.snapshot(func);
        match pass(func) {
            Ok(false) => false,
            Ok(true) => {
                guard.rewrote(name);
                matches!(guard.check(func, isa), Checked::Sound)
            }
            Err(reason) => {
                guard.failed(name, reason, func);
                false
            }
        }
    };
    match guard.into_fallbacks().pop() {
        Some(fallback) => Err(fallback),
        None => Ok(rewrote),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clif_to_wasm::AddressType;
    use clif_to_wasm::object_module::frontend_isa;
    use cranelift_codegen::cursor::{Cursor, FuncCursor};
    use cranelift_codegen::ir::{AbiParam, InstBuilder, types};
    use cranelift_codegen::isa::OwnedTargetIsa;
    use cranelift_codegen::settings::{self, Flags};

    fn isa() -> OwnedTargetIsa {
        frontend_isa(Flags::new(settings::builder()), AddressType::I32).unwrap()
    }

    /// Two blocks, one slot, seven instructions.
    fn function() -> Function {
        let text = "function u0:0(i32) -> i32 system_v {
            ss0 = explicit_slot 4, align = 4
        block0(v0: i32):
            v1 = stack_addr.i32 ss0
            store notrap v0, v1
            v2 = iconst.i32 1
            jump block1(v2)
        block1(v3: i32):
            v4 = load.i32 notrap v1
            v5 = iadd v4, v3
            return v5
        }";
        cranelift_reader::parse_functions(text).unwrap().pop().unwrap()
    }

    /// Catches a function handed over to keep taking the place of the copy the guard already holds, which is of
    /// the function before the first pass and is what an undone pass must give back; and one handed over when no
    /// copy is held being dropped, so that an undone pass would leave what it wrote.
    #[test]
    fn a_function_kept_is_gone_back_to_unless_a_copy_was_held() {
        let original = function();
        let mut replaced = function();
        replaced.signature.params.clear();

        let mut guard = Guard::default();
        guard.keep(original.clone());
        let mut func = replaced.clone();
        guard.failed("promote", "no room".to_owned(), &mut func);
        assert_eq!(func.display().to_string(), original.display().to_string());

        let mut guard = Guard::default();
        guard.snapshot(&original);
        guard.keep(replaced.clone());
        let mut func = replaced;
        guard.failed("promote", "no room".to_owned(), &mut func);
        assert_eq!(func.display().to_string(), original.display().to_string());
    }

    fn text(func: &Function) -> String {
        func.display().to_string()
    }

    /// A stand-in for a sound pass: the result is doubled before it is returned.
    fn double_the_result(func: &mut Function) -> Result<bool, String> {
        let last = func.layout.last_block().unwrap();
        let mut cursor = FuncCursor::new(func).at_last_inst(last);
        let returned = cursor.func.dfg.inst_args(cursor.current_inst().unwrap())[0];
        cursor.remove_inst();
        let doubled = cursor.ins().iadd(returned, returned);
        cursor.ins().return_(&[doubled]);
        Ok(true)
    }

    /// A stand-in for a pass with a fault: the function returns a 64-bit value where it declares 32 bits.
    fn return_the_wrong_type(func: &mut Function) -> Result<bool, String> {
        let last = func.layout.last_block().unwrap();
        let mut cursor = FuncCursor::new(func).at_last_inst(last);
        cursor.remove_inst();
        let wide = cursor.ins().iconst(types::I64, 0);
        cursor.ins().return_(&[wide]);
        Ok(true)
    }

    fn never_run(_: &mut Function) -> Result<bool, String> {
        panic!("a pass ran on a function it was not admitted to");
    }

    /// Catches a guard that lets a broken function through, or goes back to something other than what the pass
    /// was given: either would hand the lowering IR no one wrote.
    #[test]
    fn a_pass_that_leaves_an_invalid_function_is_undone() {
        let isa = isa();
        let mut func = function();
        let before = text(&func);

        let fallback =
            run_optional_pass(&mut func, &*isa, "widen", &Budget::UNLIMITED, return_the_wrong_type).unwrap_err();

        assert_eq!(fallback.passes, ["widen"]);
        assert!(matches!(fallback.cause, Cause::Invalid { .. }), "{fallback}");
        assert_eq!(text(&func), before);
        cranelift_codegen::verify_function(&func, &*isa).unwrap();
    }

    /// Catches a budget that is not asked, or asked of the wrong table: the pass the budget is there to keep off
    /// a huge function would run on it. The function has 7 instructions, 2 blocks and 1 slot, and each budget is
    /// one short in one of them.
    #[test]
    fn a_function_over_any_part_of_the_budget_is_left_as_it_is() {
        let isa = isa();
        let over = [
            (
                Budget { instructions: 6, ..Budget::UNLIMITED },
                Excess { measure: Measure::Instructions, count: 7, limit: 6 },
            ),
            (Budget { blocks: 1, ..Budget::UNLIMITED }, Excess { measure: Measure::Blocks, count: 2, limit: 1 }),
            (
                Budget { stack_slots: 0, ..Budget::UNLIMITED },
                Excess { measure: Measure::StackSlots, count: 1, limit: 0 },
            ),
        ];
        for (budget, excess) in over {
            let mut func = function();
            let before = text(&func);

            let fallback = run_optional_pass(&mut func, &*isa, "unroll", &budget, never_run).unwrap_err();

            assert_eq!(fallback, Fallback { passes: vec!["unroll"], cause: Cause::OverBudget(excess) });
            assert_eq!(text(&func), before);
        }
    }

    /// Catches a guard that changes what a sound pass leaves, and a budget that turns a function away at its
    /// limit instead of above it.
    #[test]
    fn a_function_within_the_budget_gets_exactly_what_the_pass_wrote() {
        let isa = isa();
        let mut unguarded = function();
        double_the_result(&mut unguarded).unwrap();

        let mut func = function();
        let exact = Budget { instructions: 7, blocks: 2, stack_slots: 1 };
        let rewrote = run_optional_pass(&mut func, &*isa, "double", &exact, double_the_result);

        assert_eq!(rewrote, Ok(true));
        assert_eq!(text(&func), text(&unguarded));
    }

    /// Catches a verifier run for a pass that said it changed nothing, which is most passes on most functions
    /// and would be most of what the guard costs. The pass here breaks the function and says it did nothing: the
    /// only way the guard can answer `Ok` is by not looking.
    #[test]
    fn a_pass_that_says_it_changed_nothing_is_not_checked() {
        let isa = isa();
        let mut func = function();
        let quietly = |func: &mut Function| return_the_wrong_type(func).map(|_| false);

        assert_eq!(run_optional_pass(&mut func, &*isa, "quiet", &Budget::UNLIMITED, quietly), Ok(false));
    }

    /// Catches a pass's own error being raised as a failure of the compilation, or leaving the half-rewritten
    /// function behind.
    #[test]
    fn a_pass_that_gives_up_half_way_is_undone() {
        let isa = isa();
        let mut func = function();
        let before = text(&func);
        let gives_up = |func: &mut Function| {
            double_the_result(func)?;
            Err("no room".to_owned())
        };

        let fallback = run_optional_pass(&mut func, &*isa, "grow", &Budget::UNLIMITED, gives_up).unwrap_err();

        assert_eq!(fallback, Fallback { passes: vec!["grow"], cause: Cause::Failed { reason: "no room".to_owned() } });
        assert_eq!(text(&func), before);
    }

    /// Catches the two faults the verifier takes for a sound function: a pass that gave the function another
    /// signature, which the module's declaration and every caller no longer match, and one that put a block
    /// before the entry. Both functions here verify.
    #[test]
    fn a_valid_function_with_another_signature_or_entry_is_undone() {
        let isa = isa();
        let takes_another_parameter = |func: &mut Function| {
            func.signature.params.push(AbiParam::new(types::I32));
            let entry = func.layout.entry_block().unwrap();
            func.dfg.append_block_param(entry, types::I32);
            Ok(true)
        };
        let enters_elsewhere = |func: &mut Function| {
            let old_entry = func.layout.entry_block().unwrap();
            let new_entry = func.dfg.make_block();
            let parameter = func.dfg.append_block_param(new_entry, types::I32);
            func.layout.insert_block(new_entry, old_entry);
            FuncCursor::new(func).at_bottom(new_entry).ins().jump(old_entry, &[parameter.into()]);
            Ok(true)
        };

        let mut func = function();
        let before = text(&func);
        let fallback =
            run_optional_pass(&mut func, &*isa, "widen", &Budget::UNLIMITED, takes_another_parameter).unwrap_err();
        assert_eq!(fallback.cause, Cause::SignatureChanged);
        assert_eq!(text(&func), before);

        let fallback = run_optional_pass(&mut func, &*isa, "peel", &Budget::UNLIMITED, enters_elsewhere).unwrap_err();
        assert_eq!(fallback.cause, Cause::EntryChanged);
        assert_eq!(text(&func), before);
    }

    /// Catches passes that share a check being undone only in part: the fault may be in either, so the function
    /// goes back to before the first, and neither is admitted when the sequence runs again.
    #[test]
    fn passes_that_share_a_check_are_withheld_together() {
        let isa = isa();
        let mut func = function();
        let before = text(&func);
        let mut guard = Guard::default();

        guard.snapshot(&func);
        double_the_result(&mut func).unwrap();
        guard.rewrote("double");
        return_the_wrong_type(&mut func).unwrap();
        guard.rewrote("widen");

        assert_eq!(guard.check(&mut func, &*isa), Checked::Undone);
        assert_eq!(text(&func), before);
        assert!(!guard.admit("double", &Budget::UNLIMITED, &func));
        assert!(!guard.admit("widen", &Budget::UNLIMITED, &func));
        let passes: Vec<_> = guard.into_fallbacks().into_iter().map(|fallback| fallback.passes).collect();
        assert_eq!(passes, [["double", "widen"]]);
    }

    /// Catches a fault costing the function the sound passes around it: a pass that was checked before the fault
    /// is admitted when the sequence runs again, and its work is then in the function, while the faulty pass is
    /// not admitted again. Also catches a second copy taken after a check, which is the cost the guard is built
    /// to avoid: the function goes back to before `double`, so the copy held is still the first.
    #[test]
    fn a_sequence_run_again_keeps_the_sound_passes_and_withholds_the_faulty_one() {
        let isa = isa();
        let mut func = function();
        let before = text(&func);
        let mut guard = Guard::default();

        guard.snapshot(&func);
        double_the_result(&mut func).unwrap();
        guard.rewrote("double");
        assert_eq!(guard.check(&mut func, &*isa), Checked::Sound);
        let doubled = text(&func);

        guard.snapshot(&func);
        return_the_wrong_type(&mut func).unwrap();
        guard.rewrote("widen");
        assert_eq!(guard.check(&mut func, &*isa), Checked::Undone);
        assert_eq!(text(&func), before);

        assert!(guard.admit("double", &Budget::UNLIMITED, &func));
        guard.snapshot(&func);
        double_the_result(&mut func).unwrap();
        guard.rewrote("double");
        assert_eq!(guard.check(&mut func, &*isa), Checked::Sound);
        assert!(!guard.admit("widen", &Budget::UNLIMITED, &func));
        assert_eq!(text(&func), doubled);
    }

    /// Catches a line of the notes for every pass a huge function goes without, where one says it all, and a pass
    /// turned away once being measured again, which the sequence run again would note twice.
    #[test]
    fn passes_turned_away_for_the_same_count_are_one_fallback() {
        let func = function();
        let no_slots = Budget { stack_slots: 0, ..Budget::UNLIMITED };
        let mut guard = Guard::default();

        assert!(!guard.admit("promote", &no_slots, &func));
        assert!(!guard.admit("thread", &no_slots, &func));
        assert!(!guard.admit("promote", &no_slots, &func));

        let excess = Excess { measure: Measure::StackSlots, count: 1, limit: 0 };
        let both = Fallback { passes: vec!["promote", "thread"], cause: Cause::OverBudget(excess) };
        assert_eq!(guard.into_fallbacks(), [both]);
    }

    /// Catches a caller that takes no snapshot being told its function went back: it has not, and the caller
    /// must refuse it.
    #[test]
    fn a_check_with_no_snapshot_leaves_the_function_to_the_caller() {
        let isa = isa();
        let mut func = function();
        let mut guard = Guard::default();

        return_the_wrong_type(&mut func).unwrap();
        guard.rewrote("widen");
        let broken = text(&func);

        let Checked::Refused(fallback) = guard.check(&mut func, &*isa) else {
            panic!("a function with no snapshot was not refused");
        };
        assert_eq!(fallback.passes, ["widen"]);
        assert_eq!(text(&func), broken);
    }
}
