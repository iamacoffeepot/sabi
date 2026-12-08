use wasmtime::{Engine, Instance, Module, Store};

use super::{CALLS_PREFIX, FUEL_PREFIX, SITES_PREFIX, instrument};

/// Three functions of type `() -> ()`, named `target`, `other` and `caller` in the name section; `caller` (exported)
/// calls `target`, `other`, then `target` again.
const MODULE: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // header
    0x01, 0x04, 0x01, 0x60, 0x00, 0x00, // type: () -> ()
    0x03, 0x04, 0x03, 0x00, 0x00, 0x00, // three functions of type 0
    0x07, 0x0a, 0x01, 0x06, b'c', b'a', b'l', b'l', b'e', b'r', 0x00, 0x02, // export "caller" = function 2
    0x0a, 0x10, 0x03, // code: three bodies
    0x02, 0x00, 0x0b, // target: end
    0x02, 0x00, 0x0b, // other: end
    0x08, 0x00, 0x10, 0x00, 0x10, 0x01, 0x10, 0x00, 0x0b, // caller: call 0, call 1, call 0, end
    0x00, 0x1f, 0x04, b'n', b'a', b'm', b'e', 0x01, 0x18, 0x03, // name section, function names
    0x00, 0x06, b't', b'a', b'r', b'g', b'e', b't', //
    0x01, 0x05, b'o', b't', b'h', b'e', b'r', //
    0x02, 0x06, b'c', b'a', b'l', b'l', b'e', b'r',
];

/// Runs `caller` once in the module rewritten to watch `watched`; each function's counters by index.
fn counters(watched: &[&str]) -> Vec<[u64; 3]> {
    let watched: Vec<String> = watched.iter().map(|name| (*name).to_owned()).collect();
    let instrumented = instrument(MODULE, &watched).unwrap();
    let engine = Engine::default();
    let module = Module::new(&engine, &instrumented.bytes).unwrap();
    let mut store = Store::new(&engine, ());
    let instance = Instance::new(&mut store, &module, &[]).unwrap();
    instance.get_typed_func::<(), ()>(&mut store, "caller").unwrap().call(&mut store, ()).unwrap();

    let mut read = |prefix: &str, index: u32| {
        let global = instance.get_global(&mut store, &format!("{prefix}{index}")).unwrap();
        global.get(&mut store).i64().unwrap().cast_unsigned()
    };
    (0..3).map(|index| [FUEL_PREFIX, CALLS_PREFIX, SITES_PREFIX].map(|prefix| read(prefix, index))).collect()
}

/// Catches a watched call counted in the wrong function, a call of another callee counted, or the sites counter
/// landing on another function's fuel or entry counter: the callers table would blame the wrong code.
#[test]
fn a_watched_callee_is_counted_in_its_caller_alone() {
    let counted = counters(&["target"]);
    let sites: Vec<u64> = counted.iter().map(|[_, _, sites]| *sites).collect();
    let entries: Vec<u64> = counted.iter().map(|[_, entries, _]| *entries).collect();

    assert_eq!(sites, [0, 0, 2]);
    assert_eq!(entries, [2, 1, 1]);
}

/// Catches watching that changes what the profile counts besides the sites: fuel and entries with and without a
/// watched function must be the same.
#[test]
fn watching_leaves_fuel_and_entries_as_they_were() {
    let plain: Vec<[u64; 2]> = counters(&[]).iter().map(|[fuel, entries, _]| [*fuel, *entries]).collect();
    let watching: Vec<[u64; 2]> = counters(&["target"]).iter().map(|[fuel, entries, _]| [*fuel, *entries]).collect();

    assert_eq!(plain, watching);
}

/// Catches a misspelt watched name read as "never called": the table would show no callers instead of an error.
#[test]
fn a_watched_name_no_function_has_is_refused() {
    let refused = instrument(MODULE, &["targte".to_owned()]);

    assert!(refused.is_err());
}
