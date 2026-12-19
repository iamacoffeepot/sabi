use super::*;
use cranelift_module::FuncId;

// The limits of a unit that names none: every test here compiles such a unit.
const SMALL_HOT_INSTRUCTIONS: usize = Limit::InlineSmallHot.unless_named();
const LOOP_TOTAL_INSTRUCTIONS: usize = Limit::InlineLoopTotal.unless_named();
const READ_INSTRUCTIONS: usize = Limit::InlineRead.unless_named();
const GROWTH_HOT_INSTRUCTIONS: usize = Limit::InlineGrowthHot.unless_named();
const GROWTH_TOTAL_INSTRUCTIONS: usize = Limit::InlineGrowthTotal.unless_named();

/// Additions in a body too large for any site but small enough for a loop's.
const LOOP_SIZED: u32 = SMALL_HOT_INSTRUCTIONS as u32 + 12;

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

/// Plans for the body in `context`, as the function with module id 0, and carries the plan out, as the step does.
fn plan_and_carry_out(inlinable: &Inlinable, context: &mut Context) -> cranelift_codegen::CodegenResult<bool> {
    let plan = inlinable.plan(0, &context.func);
    inlinable.carry_out(plan, context)
}

fn inline_into(caller: ir::Function, offered: &[Prepared]) -> ir::Function {
    let flags = Flags::new(cranelift_codegen::settings::builder());
    let inlinable =
        Inlinable::of(offered.iter(), &BTreeSet::new(), &flags, Switches::default(), &mut Scratch::default());
    let mut context = Context::for_function(caller);
    plan_and_carry_out(&inlinable, &mut context).unwrap();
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

const CALLER_OF_TWO: &str = "function u0:0(i32) -> i32 system_v {
        sig0 = (i32) -> i32 system_v
        fn0 = colocated u0:1 sig0
    block0(v0: i32):
        v1 = call fn0(v0)
        v2 = call fn0(v1)
        return v2
    }";

/// Catches a limit the inliner does not read: the callee has three instructions and two calls, so it is taken at
/// both by a unit that names no limit, and at neither by a unit whose `inline_small_total` is two. Without the
/// first half the second would pass for a callee no unit takes.
#[test]
fn a_callee_above_the_limit_a_unit_sets_keeps_its_calls() {
    let (callee, caller) = unit(CALLER_OF_TWO);
    let flags = Flags::new(cranelift_codegen::settings::builder());
    let offered = [prepared(1, &callee, false)];
    let calls_with = |unit_flags: &[(String, String)]| {
        let switches = super::super::switches::tell(unit_flags).unwrap().switches;
        let inlinable = Inlinable::of(offered.iter(), &BTreeSet::new(), &flags, switches, &mut Scratch::default());
        let mut context = Context::for_function(caller.clone());
        plan_and_carry_out(&inlinable, &mut context).unwrap();
        calls_left(&context.func)
    };

    assert_eq!(calls_with(&[]), 0);
    assert_eq!(calls_with(&[("emit.inline_small_total".to_owned(), "2".to_owned())]), 2);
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
    for i in 1..=LOOP_SIZED {
        body.push_str(&format!("    v{i} = iadd {prev}, v0\n"));
        prev = format!("v{i}");
    }
    body.push_str(&format!("    return {prev}\n}}"));
    let callee = cranelift_reader::parse_functions(&body).unwrap().pop().unwrap();
    let offered =
        [Prepared { name: "f1".to_owned(), id: FuncId::from_u32(1), overridable: false, local: false, body: callee }];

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

/// The function `u0:0` as it is compiled when the text gives every function of the unit, each `local` or not.
fn compiled(text: &str, local: bool) -> ir::Function {
    compiled_with(text, local, Switches::default())
}

/// As [`compiled`], by a unit of the given settings.
fn compiled_with(text: &str, local: bool, switches: Switches) -> ir::Function {
    compiled_in(text, local, switches, &mut Scratch::default())
}

/// As [`compiled_with`], by a unit whose callees are cleaned in `scratch`.
fn compiled_in(text: &str, local: bool, switches: Switches, scratch: &mut Scratch) -> ir::Function {
    let functions = cranelift_reader::parse_functions(text).unwrap();
    let unit: Vec<Prepared> = functions
        .iter()
        .map(|body| {
            let ir::UserFuncName::User(name) = &body.name else {
                panic!("a test function is named u0:N")
            };
            let id = name.index;
            Prepared { name: format!("f{id}"), id: FuncId::from_u32(id), overridable: false, local, body: body.clone() }
        })
        .collect();
    let flags = Flags::new(cranelift_codegen::settings::builder());
    let inlinable = Inlinable::of(unit.iter(), &BTreeSet::new(), &flags, switches, scratch);
    let caller = unit.iter().find(|function| function.id.as_u32() == 0).unwrap();
    let mut context = Context::for_function(caller.body.clone());
    plan_and_carry_out(&inlinable, &mut context).unwrap();
    cranelift_codegen::verify_function(&context.func, &flags).unwrap();
    context.func
}

/// A function `u0:<id>(i32) -> i32` of `adds` additions, then a call of `u0:<calls>` on the sum when given.
fn adder(id: u32, adds: u32, calls: Option<u32>) -> String {
    let mut text = format!("function u0:{id}(i32) -> i32 system_v {{\n");
    if let Some(callee) = calls {
        text.push_str(&format!("    sig0 = (i32) -> i32 system_v\n    fn0 = colocated u0:{callee} sig0\n"));
    }
    text.push_str("block0(v0: i32):\n");
    for add in 1..=adds {
        text.push_str(&format!("    v{add} = iadd v{}, v0\n", add - 1));
    }
    let result = match calls {
        Some(_) => {
            text.push_str(&format!("    v{} = call fn0(v{adds})\n", adds + 1));
            adds + 1
        }
        None => adds,
    };
    text.push_str(&format!("    return v{result}\n}}\n"));
    text
}

/// Catches a caller-first order, or a walk that skips a function's own calls: with each callee taken in once and
/// its inner calls not looked at again, the call of `u0:2` would stay in `u0:0`.
#[test]
fn a_callee_is_offered_with_its_own_callees_taken_in() {
    let text = [adder(0, 1, Some(1)), adder(1, 1, Some(2)), adder(2, 1, None)].concat();
    assert_eq!(calls_left(&compiled(&text, false)), 0);
}

/// Catches a callee cleaned in what the scratch held for the callee before it, and a scratch the inliner hands on
/// to the unit's bodies with a callee or its analyses still in it: a unit is expanded after another in the same
/// scratch, and must give the caller it gives in a scratch of its own.
#[test]
fn a_unit_expanded_in_a_used_scratch_is_as_expanded_in_a_new_one() {
    let chain = [adder(0, 1, Some(1)), adder(1, 1, Some(2)), adder(2, 1, None)].concat();
    let cycle = [adder(0, 2, Some(1)), adder(1, 3, Some(2)), adder(2, 1, Some(1))].concat();
    for (first, second) in [(&chain, &cycle), (&cycle, &chain)] {
        let alone = compiled(second, false);

        let mut scratch = Scratch::default();
        compiled_in(first, false, Switches::default(), &mut scratch);
        let after = compiled_in(second, false, Switches::default(), &mut scratch);

        assert_eq!(after.display().to_string(), alone.display().to_string());
        assert!(!scratch.context.cfg.is_valid());
        assert!(!scratch.context.domtree.is_valid());
        assert_eq!(scratch.context.func.layout.blocks().count(), 0);
    }
}

/// Catches a callee measured as read: `u0:1` is three instructions until it takes in `u0:2`, small on its own, and
/// is then too large for a call outside a loop, which must stay a call.
#[test]
fn a_callee_is_measured_after_its_own_inlining() {
    let just_small = u32::try_from(SMALL_HOT_INSTRUCTIONS).unwrap() - 2;
    let text = [adder(0, 1, Some(1)), adder(1, 1, Some(2)), adder(2, just_small, None)].concat();
    assert_eq!(calls_left(&compiled(&text, false)), 1);
}

/// Catches a walk that follows a cycle of calls: it would never end, or offer a function before it is finished.
#[test]
fn a_cycle_of_calls_ends_and_leaves_a_call() {
    let text = [adder(0, 1, Some(1)), adder(1, 1, Some(2)), adder(2, 1, Some(1))].concat();
    assert!(calls_left(&compiled(&text, false)) >= 1);
}

/// A caller that calls `u0:1` `before` times in a row, then once in each turn of a loop.
fn calls_before_a_loop(before: u32) -> String {
    let mut text = String::from(
        "function u0:0(i32) -> i32 system_v {\n    sig0 = (i32) -> i32 system_v\n    fn0 = colocated u0:1 sig0\n",
    );
    text.push_str("block0(v0: i32):\n");
    for call in 1..=before {
        text.push_str(&format!("    v{call} = call fn0(v{})\n", call - 1));
    }
    text.push_str(&format!("    jump block1(v{before})\nblock1(v1000: i32):\n"));
    text.push_str("    v1001 = call fn0(v1000)\n    brif v1001, block1(v1001), block2\nblock2:\n    return v1001\n}\n");
    text
}

/// Catches growth spent in layout order: the calls before the loop would use the caller's whole budget and leave
/// the call in the loop, the one the loop passes need gone.
#[test]
fn a_call_in_a_loop_is_taken_before_the_calls_ahead_of_the_loop() {
    let fit =
        (GROWTH_HOT_INSTRUCTIONS / SMALL_HOT_INSTRUCTIONS).min(GROWTH_TOTAL_INSTRUCTIONS / SMALL_HOT_INSTRUCTIONS);
    let small = u32::try_from(SMALL_HOT_INSTRUCTIONS).unwrap() - 1;
    let text = [calls_before_a_loop(u32::try_from(fit).unwrap()), adder(1, small, None)].concat();
    let caller = compiled(&text, false);
    let in_loop = shape::loop_blocks(&caller, &ControlFlowGraph::with_function(&caller));
    let instructions = caller.layout.blocks().flat_map(|block| caller.layout.block_insts(block));
    let calls: Vec<ir::Inst> = instructions.filter(|&inst| caller.dfg.insts[inst].opcode().is_call()).collect();
    let call_blocks: Vec<bool> =
        calls.iter().map(|&inst| in_loop.contains(caller.layout.inst_block(inst).unwrap())).collect();
    assert_eq!(call_blocks, [false]);
}

/// Catches sites judged on the caller as it changes: taking in the first call splits the loop's block, and the
/// second call, now in a block the loop set does not name, would be kept as outside the loop.
#[test]
fn both_calls_in_one_loop_block_are_taken_in() {
    let caller = "function u0:0(i32) -> i32 system_v {
        sig0 = (i32) -> i32 system_v
        fn0 = colocated u0:1 sig0
    block0(v0: i32):
        jump block1(v0)
    block1(v1: i32):
        v2 = call fn0(v1)
        v3 = call fn0(v2)
        brif v3, block1(v3), block2
    block2:
        return v3
    }
    ";
    let text = [caller.to_owned(), adder(1, LOOP_SIZED, None)].concat();
    assert_eq!(calls_left(&compiled(&text, false)), 0);
}

/// A caller `u0:0(i32) -> i32` that calls each function of `callees` in turn on the value so far.
fn caller_of(callees: &[u32]) -> String {
    let mut text = String::from("function u0:0(i32) -> i32 system_v {\n    sig0 = (i32) -> i32 system_v\n");
    let mut named: Vec<u32> = callees.to_vec();
    named.sort_unstable();
    named.dedup();
    for (reference, callee) in named.iter().enumerate() {
        text.push_str(&format!("    fn{reference} = colocated u0:{callee} sig0\n"));
    }
    text.push_str("block0(v0: i32):\n");
    for (call, callee) in (1..).zip(callees) {
        let reference = named.binary_search(callee).unwrap();
        text.push_str(&format!("    v{call} = call fn{reference}(v{})\n", call - 1));
    }
    text.push_str(&format!("    return v{}\n}}\n", callees.len()));
    text
}

/// More instructions than any limit but the single call's, as read and as expanded.
const BEYOND_EVERY_LIMIT: u32 = READ_INSTRUCTIONS as u32 + LOOP_TOTAL_INSTRUCTIONS as u32;

/// Catches the other size limits applied to a function with one call: its body moves, so the call goes though the
/// body is beyond what any other rule reads or takes.
#[test]
fn a_unit_local_callee_with_one_call_is_inlined_beyond_the_other_limits() {
    let text = [caller_of(&[1]), adder(1, BEYOND_EVERY_LIMIT, None)].concat();
    assert_eq!(calls_left(&compiled(&text, true)), 0);
}

/// Catches a single-call limit the inliner does not read, in either place it decides: the callee is beyond every
/// other limit, so a unit whose `inline_single_call_total` is below its size must leave the call, and a unit that
/// sets it to 0 turns the rule off.
#[test]
fn a_callee_with_one_call_above_the_single_call_limit_is_called() {
    let text = [caller_of(&[1]), adder(1, BEYOND_EVERY_LIMIT, None)].concat();
    let calls_with = |limit: u32| {
        let unit_flags = [("emit.inline_single_call_total".to_owned(), limit.to_string())];
        let switches = super::super::switches::tell(&unit_flags).unwrap().switches;
        calls_left(&compiled_with(&text, true, switches))
    };

    assert_eq!(calls_with(BEYOND_EVERY_LIMIT), 1);
    assert_eq!(calls_with(0), 1);
    assert_eq!(calls_with(2 * BEYOND_EVERY_LIMIT), 0);
}

/// The unsound neighbours: a large callee called twice would be copied, and one another unit may call keeps its
/// standalone body, so both stay calls.
#[test]
fn a_large_callee_called_twice_or_from_other_units_is_called() {
    let twice = [caller_of(&[1, 1]), adder(1, BEYOND_EVERY_LIMIT, None)].concat();
    assert_eq!(calls_left(&compiled(&twice, true)), 2);
    let exported = [caller_of(&[1]), adder(1, BEYOND_EVERY_LIMIT, None)].concat();
    assert_eq!(calls_left(&compiled(&exported, false)), 1);
}

/// Catches a single call counted against the caller's growth: small calls spend the whole budget first, and the one
/// call of `u0:2` must still be taken.
#[test]
fn a_single_call_is_taken_after_the_growth_is_spent() {
    let fit =
        (GROWTH_HOT_INSTRUCTIONS / SMALL_HOT_INSTRUCTIONS).min(GROWTH_TOTAL_INSTRUCTIONS / SMALL_HOT_INSTRUCTIONS);
    let small = u32::try_from(SMALL_HOT_INSTRUCTIONS).unwrap() - 1;
    let mut callees = vec![1; fit];
    callees.push(2);
    let text = [caller_of(&callees), adder(1, small, None), adder(2, BEYOND_EVERY_LIMIT, None)].concat();
    assert_eq!(calls_left(&compiled(&text, true)), 0);
}

/// Catches a single call judged by its calls alone: a function whose address is also taken, in a body or in the
/// unit's data, is reached another way, so taking its one call in would copy it.
#[test]
fn a_callee_whose_address_is_taken_is_not_a_single_call() {
    let caller = "function u0:0(i32) -> i32 system_v {
        sig0 = (i32) -> i32 system_v
        fn0 = colocated u0:1 sig0
    block0(v0: i32):
        v1 = func_addr.i32 fn0
        v2 = call fn0(v0)
        v3 = iadd v1, v2
        return v3
    }
    ";
    let text = [caller.to_owned(), adder(1, BEYOND_EVERY_LIMIT, None)].concat();
    assert_eq!(calls_left(&compiled(&text, true)), 1);

    let mut functions =
        cranelift_reader::parse_functions(&[caller_of(&[1]), adder(1, BEYOND_EVERY_LIMIT, None)].concat())
            .unwrap()
            .into_iter();
    let caller = functions.next().unwrap();
    let callee = functions.next().unwrap();
    let flags = Flags::new(cranelift_codegen::settings::builder());
    let unit = [prepared(0, &caller, false), prepared(1, &callee, false)];
    let inlinable =
        Inlinable::of(unit.iter(), &BTreeSet::from([1]), &flags, Switches::default(), &mut Scratch::default());
    let mut context = Context::for_function(caller);
    plan_and_carry_out(&inlinable, &mut context).unwrap();
    assert_eq!(calls_left(&context.func), 1);
}
