//! The rewriting on small modules written by hand, each run in the interpreter after it is rewritten.
//!
//! Every module has the one tag (an `i32`), a global `trail` that each marked place appends a digit to
//! (`trail * 10 + digit`), and the function `run` the host calls. A `9` in a trail is a place that must never run.

mod module;

use std::borrow::Cow;

use wasmparser::{Validator, WasmFeatures};

use super::lower;
use module::op::*;
use module::{Module, body, function_type, global_i32};

/// `[] -> [i32]`: `run`, and every function that may throw.
const RETURNS: u32 = 0;
/// `[i32] -> []`: the tag's.
const TAG: u32 = 1;
/// `[] -> []`: a start function.
const NOTHING: u32 = 2;
/// `[i64] -> []`: a tag the rewriting refuses.
const TAG_I64: u32 = 3;

const NO_LOCALS: &[u8] = &[0];
const ONE_I32_LOCAL: &[u8] = &[1, 1, I32];

/// A module of `functions` with the standard parts; function 0 is exported as `run`.
fn fixture(functions: Vec<(u32, Vec<u8>)>) -> Module {
    Module {
        types: vec![function_type(&[], &[I32]), function_type(&[I32], &[]), function_type(&[], &[]), function_type(&[I64], &[])],
        functions,
        table: Vec::new(),
        tags: vec![TAG],
        globals: vec![global_i32()],
        exports: vec![("run", EXPORT_FUNCTION, 0), ("trail", EXPORT_GLOBAL, 0)],
        start: None,
    }
}

/// Appends `digit` to the trail.
fn mark(digit: u8) -> Vec<u8> {
    vec![GLOBAL_GET, 0, I32_CONST, 10, I32_MUL, I32_CONST, digit, I32_ADD, GLOBAL_SET, 0]
}

/// Appends the `i32` on top of the stack to the trail, through local 0.
fn record() -> Vec<u8> {
    vec![LOCAL_SET, 0, GLOBAL_GET, 0, I32_CONST, 10, I32_MUL, LOCAL_GET, 0, I32_ADD, GLOBAL_SET, 0]
}

/// A function that marks 3 and throws 7.
fn thrower() -> (u32, Vec<u8>) {
    (RETURNS, body(NO_LOCALS, &[&mark(3), &[I32_CONST, 7, THROW, 0]]))
}

/// What a call of an export ended with, and the trail it left.
struct Ran {
    result: Result<i32, String>,
    trail: i32,
}

/// The module validated as it is, rewritten, and started in the interpreter.
fn started(module: &Module) -> Result<(wasmi::Store<()>, wasmi::Instance), String> {
    let bytes = module.bytes();
    let features = WasmFeatures::default() | WasmFeatures::EXCEPTIONS;
    Validator::new_with_features(features).validate_all(&bytes).expect("the module written by hand is valid with exception handling");

    let lowered = lower(&bytes).expect("the rewriting takes the module");
    let engine = wasmi::Engine::default();
    let module = wasmi::Module::new(&engine, &lowered[..]).expect("the interpreter takes the rewritten module");
    let mut store = wasmi::Store::new(&engine, ());
    let instance = wasmi::Linker::<()>::new(&engine).instantiate_and_start(&mut store, &module).map_err(|error| error.to_string())?;

    Ok((store, instance))
}

fn call(module: &Module, export: &str) -> Ran {
    let (mut store, instance) = started(module).expect("the rewritten module starts");

    let function = instance.get_typed_func::<(), i32>(&store, export).expect("the export takes nothing and returns an i32");
    let result = function.call(&mut store, ()).map_err(|error| error.to_string());
    let trail = instance.get_global(&store, "trail").expect("the module exports its trail").get(&store);

    Ran { result, trail: trail.i32().expect("the trail is an i32") }
}

/// Would catch: a branch to the wrong label, or the payload lost on the way to the clause's label.
#[test]
fn a_throw_is_caught_in_its_own_function_with_its_payload() {
    let run = body(NO_LOCALS, &[
        &[BLOCK, I32],
        &[TRY_TABLE, EMPTY, 1, CATCH, 0, 0],
        &mark(1),
        &[I32_CONST, 42, THROW, 0],
        &mark(9),
        &[END],
        &mark(9),
        &[I32_CONST, 0, END],
        &mark(2),
    ]);

    let ran = call(&fixture(vec![(RETURNS, run)]), "run");

    assert_eq!(ran.result, Ok(42));
    assert_eq!(ran.trail, 12);
}

/// Would catch: a call that returns with an exception on its way taken as an ordinary return (the caller runs on),
/// or a function left without the zero its type promises.
#[test]
fn a_throw_is_caught_by_the_caller() {
    let run = body(NO_LOCALS, &[
        &[BLOCK, I32],
        &[TRY_TABLE, I32, 1, CATCH, 0, 0],
        &mark(1),
        &[CALL, 1],
        &mark(9),
        &[END],
        &mark(9),
        &[END],
        &mark(2),
    ]);

    let ran = call(&fixture(vec![(RETURNS, run), thrower()]), "run");

    assert_eq!(ran.result, Ok(7));
    assert_eq!(ran.trail, 132);
}

/// Would catch: a function with no handler that runs on after a call an exception left (here inside a loop, and
/// through a table), and the label counted wrong for a call inside a plain block inside the `try_table`.
#[test]
fn a_throw_passes_through_a_function_that_cannot_catch() {
    let run = body(NO_LOCALS, &[
        &[BLOCK, I32],
        &[TRY_TABLE, I32, 1, CATCH, 0, 0],
        &[BLOCK, I32],
        &mark(1),
        &[CALL, 1],
        &mark(9),
        &[END, END, END],
        &mark(2),
    ]);
    let middle = body(NO_LOCALS, &[
        &mark(4),
        &[BLOCK, I32, LOOP, I32],
        &[I32_CONST, 0, CALL_INDIRECT, RETURNS as u8, 0],
        &mark(9),
        &[END, END],
        &mark(9),
    ]);
    let mut module = fixture(vec![(RETURNS, run), (RETURNS, middle), thrower()]);
    module.table = vec![2];

    let ran = call(&module, "run");

    assert_eq!(ran.result, Ok(7));
    assert_eq!(ran.trail, 1432);
}

/// Would catch: the innermost `try_table` not the one that catches, a label counted from the wrong frame when
/// handlers are nested, and a second throw after a catch sent to the inner handler that is no longer around it.
#[test]
fn nested_handlers_catch_innermost_first() {
    let run = body(ONE_I32_LOCAL, &[
        &[BLOCK, EMPTY],
        &[TRY_TABLE, EMPTY, 1, CATCH_ALL, 0],
        &[BLOCK, I32],
        &[TRY_TABLE, EMPTY, 1, CATCH, 0, 0],
        &[BLOCK, EMPTY],
        &mark(1),
        &[I32_CONST, 5, THROW, 0],
        &[END],
        &mark(9),
        &[END],
        &[I32_CONST, 0, END],
        &record(),
        &[I32_CONST, 6, THROW, 0],
        &[END],
        &mark(9),
        &[END],
        &mark(3),
        &[I32_CONST, 1],
    ]);

    let ran = call(&fixture(vec![(RETURNS, run)]), "run");

    assert_eq!(ran.result, Ok(1));
    assert_eq!(ran.trail, 153);
}

/// Would catch: `throw_ref` that loses the payload `catch_all_ref` handed over, or that is caught again by the
/// handler it was caught by.
#[test]
fn a_rethrow_reaches_the_outer_handler_with_the_same_payload() {
    let run = body(NO_LOCALS, &[
        &[BLOCK, I32],
        &[TRY_TABLE, EMPTY, 1, CATCH, 0, 0],
        &[BLOCK, EXNREF],
        &[TRY_TABLE, EMPTY, 1, CATCH_ALL_REF, 0],
        &mark(1),
        &[I32_CONST, 9, THROW, 0],
        &[END, UNREACHABLE, END],
        &mark(2),
        &[THROW_REF],
        &[END, UNREACHABLE, END],
        &mark(3),
    ]);

    let ran = call(&fixture(vec![(RETURNS, run)]), "run");

    assert_eq!(ran.result, Ok(9));
    assert_eq!(ran.trail, 123);
}

/// Would catch: a clause other than the first taken. With one tag every clause catches every exception, so the
/// first one applies: here the one that hands over the payload, not the `catch_all` after it.
#[test]
fn the_first_clause_of_a_try_table_catches() {
    let run = body(ONE_I32_LOCAL, &[
        &[BLOCK, EMPTY],
        &[BLOCK, I32],
        &[TRY_TABLE, EMPTY, 2, CATCH, 0, 0, CATCH_ALL, 1],
        &mark(1),
        &[I32_CONST, 8, THROW, 0],
        &[END, UNREACHABLE, END],
        &record(),
        &[I32_CONST, 2, RETURN],
        &[END],
        &mark(9),
        &[I32_CONST, 0],
    ]);

    let ran = call(&fixture(vec![(RETURNS, run)]), "run");

    assert_eq!(ran.result, Ok(2));
    assert_eq!(ran.trail, 18);
}

/// Would catch: a landing pad that only cleans up (the shape the compiler writes for every drop on the way) not
/// run, or the exception not carried on to the caller's handler after it.
#[test]
fn a_cleanup_runs_and_the_exception_goes_on() {
    let run = body(NO_LOCALS, &[
        &[BLOCK, I32],
        &[TRY_TABLE, I32, 1, CATCH, 0, 0],
        &mark(1),
        &[CALL, 1],
        &mark(9),
        &[END, END],
        &mark(2),
    ]);
    let cleaner = body(NO_LOCALS, &[
        &[BLOCK, EXNREF],
        &[TRY_TABLE, EMPTY, 1, CATCH_ALL_REF, 0],
        &mark(4),
        &[CALL, 2, DROP],
        &[END],
        &[I32_CONST, 0, RETURN, END],
        &mark(5),
        &[THROW_REF],
    ]);

    let ran = call(&fixture(vec![(RETURNS, run), (RETURNS, cleaner), thrower()]), "run");

    assert_eq!(ran.result, Ok(7));
    assert_eq!(ran.trail, 14352);
}

/// Would catch: an exception nothing catches leaving the module by an ordinary return, so that the host takes the
/// run as finished; and the wrapper that stops it intercepting the module's own calls of an exported function.
#[test]
fn an_exception_nothing_catches_is_a_fault() {
    let run = body(NO_LOCALS, &[&mark(1), &[CALL, 1], &mark(9)]);
    let catcher = body(NO_LOCALS, &[&[BLOCK, I32], &[TRY_TABLE, I32, 1, CATCH, 0, 0], &[CALL, 1], &[END, END]]);
    let mut module = fixture(vec![(RETURNS, run), thrower(), (RETURNS, catcher)]);
    module.exports.extend([("thrower", EXPORT_FUNCTION, 1), ("catcher", EXPORT_FUNCTION, 2)]);

    let through_a_function = call(&module, "run");
    let directly = call(&module, "thrower");
    let caught_inside = call(&module, "catcher");

    assert!(through_a_function.result.is_err(), "an uncaught exception returned {:?}", through_a_function.result);
    assert_eq!(through_a_function.trail, 13);
    assert!(directly.result.is_err(), "an uncaught exception returned {:?}", directly.result);
    assert_eq!(directly.trail, 3);
    assert_eq!(caught_inside.result, Ok(7));
}

/// Would catch: the start function left out of the wrapping, so that a module whose start throws is instantiated
/// as if it had started.
#[test]
fn an_exception_out_of_the_start_function_fails_the_start() {
    let start = body(NO_LOCALS, &[&mark(1), &[I32_CONST, 7, THROW, 0]]);
    let mut module = fixture(vec![(RETURNS, body(NO_LOCALS, &[&[I32_CONST, 0]])), (NOTHING, start)]);
    module.start = Some(1);

    assert!(started(&module).is_err());
}

/// Would catch: a function body with SIMD operators or a `v128` local that the rewriting cannot read (the unwinding
/// sysroot is compiled with simd128, so every macro program links such bodies), or one whose SIMD bytes it does
/// not copy as they are.
#[test]
fn simd_operators_and_a_v128_local_are_kept_through_the_rewriting() {
    let run = body(&[1, 1, V128], &[
        &[BLOCK, I32],
        &[TRY_TABLE, EMPTY, 1, CATCH, 0, 0],
        &[I32_CONST, 5, SIMD, 0x0f, LOCAL_SET, 0],
        &[LOCAL_GET, 0, LOCAL_GET, 0, SIMD, 0x6e, SIMD, 0x15, 3],
        &[THROW, 0],
        &[END],
        &[I32_CONST, 0, END],
    ]);

    let ran = call(&fixture(vec![(RETURNS, run)]), "run");

    assert_eq!(ran.result, Ok(10));
}

/// Would catch: a module with no exception handling rewritten anyway (the cost of the rewriting paid by every
/// program built to abort, and its bytes changed).
#[test]
fn a_module_without_exception_handling_is_not_rewritten() {
    let mut module = fixture(vec![(RETURNS, body(NO_LOCALS, &[&[I32_CONST, 3]]))]);
    module.tags.clear();
    let bytes = module.bytes();

    let lowered = lower(&bytes);

    assert!(matches!(lowered, Ok(Cow::Borrowed(same)) if same == bytes.as_slice()));
}

/// Would catch: a module of a shape the rewriting was not written for rewritten into a program that behaves
/// differently, where it must be refused and the reason named.
#[test]
fn a_module_of_another_shape_is_refused_by_name() {
    let refusal = |module: Module| lower(&module.bytes()).map(|_| ()).expect_err("the module is refused");
    let plain = || fixture(vec![(RETURNS, body(NO_LOCALS, &[&[I32_CONST, 0]]))]);

    let mut two_tags = plain();
    two_tags.tags.push(TAG);
    let mut wide_tag = plain();
    wide_tag.tags = vec![TAG_I64];
    let mut exported_tag = plain();
    exported_tag.exports.push(("tag", EXPORT_TAG, 0));
    let older = fixture(vec![(RETURNS, body(NO_LOCALS, &[&[TRY, EMPTY, END, I32_CONST, 0]]))]);

    assert!(refusal(two_tags).contains("2 exception tags"));
    assert!(refusal(wide_tag).contains("does not carry exactly one i32"));
    assert!(refusal(exported_tag).contains("exports its exception tag"));
    assert!(refusal(older).contains("older exception instructions"));
}
