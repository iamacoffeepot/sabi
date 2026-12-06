#![allow(clippy::unwrap_used, reason = "test assertions")]

use super::file::{self, Kept, Snapshot};
use super::globals::declared_mutable_globals;
use super::restore::Restore;
use super::{Made, PAGE_BYTES, bound, instantiate, memory, take};
use crate::engine::{self, Limits};
use crate::wasi::{Files, Wasi};
use crate::{Fault, FaultReason};
use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;
use wasm_rustc_contracts::TAG_BYTES;
use wasm_rustc_digest::Digest;
use wasmtime::{Module, Val};

/// The 4 KiB page of the test module's memory its data segment writes.
const DATA_PAGE: usize = 5;

/// An empty directory for one test's files, under the build's own directory and never the system's.
fn scratch(name: &str) -> PathBuf {
    let target = env::var_os("CARGO_TARGET_DIR")
        .map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"), PathBuf::from);
    let directory = target.join("wasm-rustc-run-snapshot-tests").join(name);
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).unwrap();
    directory
}

fn unsigned(mut value: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    loop {
        let low = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            bytes.push(low);
            return bytes;
        }
        bytes.push(low | 0x80);
    }
}

fn signed(mut value: i64) -> Vec<u8> {
    let mut bytes = Vec::new();
    loop {
        let low = u8::try_from(value & 0x7f).unwrap();
        value >>= 7;
        let done = (value == 0 && low & 0x40 == 0) || (value == -1 && low & 0x40 != 0);
        if done {
            bytes.push(low);
            return bytes;
        }
        bytes.push(low | 0x80);
    }
}

fn name(text: &str) -> Vec<u8> {
    [unsigned(text.len() as u64), text.as_bytes().to_vec()].concat()
}

fn section(id: u8, body: &[u8]) -> Vec<u8> {
    [vec![id], unsigned(body.len() as u64), body.to_vec()].concat()
}

fn module(sections: &[Vec<u8>]) -> Vec<u8> {
    [b"\0asm\x01\0\0\0".to_vec(), sections.concat()].concat()
}

/// One memory of one wasm page, exported; one mutable `i32` global `g`, exported; and a data segment of three
/// bytes on [`DATA_PAGE`], so a fresh instance's memory is not all zeros.
fn state_module() -> Vec<u8> {
    let memories = [vec![1, 0x00], unsigned(1)].concat();
    let globals = vec![1, 0x7f, 0x01, 0x41, 0x00, 0x0b];
    let exports = [vec![2], name("memory"), vec![2, 0], name("g"), vec![3, 0]].concat();
    let offset = i64::try_from(DATA_PAGE * PAGE_BYTES).unwrap();
    let data = [vec![1, 0x00, 0x41], signed(offset), vec![0x0b], name("xyz")].concat();
    module(&[section(5, &memories), section(6, &globals), section(7, &exports), section(11, &data)])
}

fn quiet_world() -> Wasi {
    Wasi::new(Files::new(), Box::new(io::empty()), Box::new(io::sink()), Box::new(io::sink()))
}

#[test]
fn a_kept_state_is_given_back_page_for_page_whether_mapped_or_read() {
    // Catches: a page left out of the kept state or kept at the wrong index (a page put back to zeros over the
    // module's own data is still a difference); a run of pages placed at the wrong offset of the memory or read
    // from the wrong offset of the file (run coalescing, the file's padding to a page boundary); the memory not
    // grown to the kept size; a global not set; and a mapping that writes through to the file, so the next run
    // would start from another state.
    let limits = Limits { fuel: None, memory_limit_bytes: None };
    let engine = engine::engine(limits).unwrap();
    let module = Module::new(&engine, state_module()).unwrap();

    let (mut first, instance) = instantiate(&engine, &module, quiet_world(), limits).unwrap();
    let first_memory = memory(&mut first, &instance).unwrap();
    first_memory.grow(&mut first, 1).unwrap();
    for page in [0_u8, 1, 3, 20] {
        let start = usize::from(page) * PAGE_BYTES;
        first_memory.data_mut(&mut first)[start..start + PAGE_BYTES].fill(page + 1);
    }
    first_memory.data_mut(&mut first)[DATA_PAGE * PAGE_BYTES..][..3].fill(0);
    instance.get_global(&mut first, "g").unwrap().set(&mut first, Val::I32(-7)).unwrap();

    let made = take(&engine, &module, &mut first, &instance, limits).unwrap();
    let indexes: Vec<u32> = made.pages.iter().map(|(index, _)| *index).collect();
    assert_eq!(indexes, [0, 1, 3, 5, 20]);
    assert_eq!(made.globals, [("g".to_owned(), Kept::I32(-7))]);
    let kept = first_memory.data(&first).to_vec();

    let (program, set) = (Digest::of(b"program"), Digest::of(b"set"));
    let path = scratch("given").join("state.snapshot");
    file::write(&path, program, set, &made).unwrap();
    let snapshot = Snapshot::read(&path, program, set).unwrap();

    for restore in [Restore::of_host(), Restore::Read, Restore::of_host()] {
        let (mut store, fresh) = instantiate(&engine, &module, quiet_world(), limits).unwrap();
        snapshot.give(&mut store, &fresh, limits, restore).unwrap();
        let given = memory(&mut store, &fresh).unwrap();
        assert!(given.data(&store) == kept.as_slice(), "{restore:?}: the memory given is not the memory kept");
        let value = fresh.get_global(&mut store, "g").unwrap().get(&mut store).i32();
        assert_eq!(value, Some(-7), "{restore:?}");

        // The next restore must not see this run's writes.
        given.data_mut(&mut store).fill(0xee);
    }
}

#[test]
fn a_snapshot_is_refused_under_another_name_or_cut_short() {
    // Catches: the header check dropped or loosened, so a file of another program or set (renamed, or written
    // under a stale name) gives a crate another set's metadata; a file cut short by a full disk taken as a state
    // with pages missing; and a fuelled run starting from a plain run's state, whose fuel burned is not counted.
    let made =
        Made { memory_bytes: 65_536, fuel_burned: 0, globals: Vec::new(), pages: vec![(2, vec![9; PAGE_BYTES])] };
    let (program, set, other) = (Digest::of(b"program"), Digest::of(b"set"), Digest::of(b"other"));
    let directory = scratch("named");
    let path = directory.join("state.snapshot");
    file::write(&path, program, set, &made).unwrap();

    assert!(Snapshot::read(&path, program, set).is_ok());
    assert!(Snapshot::read(&path, other, set).is_err());
    assert!(Snapshot::read(&path, program, other).is_err());

    let bytes = fs::read(&path).unwrap();
    let cut = directory.join("cut.snapshot");
    fs::write(&cut, &bytes[..bytes.len() - 1]).unwrap();
    assert!(Snapshot::read(&cut, program, set).is_err());

    let plain = Limits { fuel: None, memory_limit_bytes: None };
    let fuelled = Limits { fuel: Some(1), memory_limit_bytes: None };
    assert_ne!(file::name(program, set, plain), file::name(program, set, fuelled));
}

#[test]
fn every_mutable_global_is_counted_past_a_tag_import() {
    // Catches: a mutable global the module neither exports nor shows the runner (imported, or declared and
    // unexported) left out of the count, so a snapshot that cannot keep it is made; and the import reader losing
    // its place at a tag import, which an exception-handling module has, miscounting every import after it.
    let types = [1, 0x60, 0, 0];
    let imports = [
        vec![4],
        name("e"),
        name("f"),
        vec![0, 0],
        name("e"),
        name("t"),
        vec![4, 0, 0],
        name("e"),
        name("m"),
        vec![3, 0x7f, 0x01],
        name("e"),
        name("c"),
        vec![3, 0x7e, 0x00],
    ]
    .concat();
    let globals = [3, 0x7f, 0x01, 0x41, 0x00, 0x0b, 0x7e, 0x00, 0x42, 0x00, 0x0b, 0x7e, 0x01, 0x42, 0x00, 0x0b];
    let module = module(&[section(1, &types), section(2, &imports), section(6, &globals)]);
    let path = scratch("globals").join("module");
    fs::write(&path, [vec![0; TAG_BYTES], module].concat()).unwrap();

    assert_eq!(declared_mutable_globals(&path).unwrap(), 3);
}

#[test]
fn only_a_bound_of_fuel_or_memory_is_run_again_fresh() {
    // Catches: a fault of the program's own run again fresh, which would hide what a run from a snapshot found (a
    // trap with no refused growth, a non-zero exit, a result left wrong) or a fault of the runner; and a refused
    // growth the runner does not see, so a run from a snapshot that traps at the memory's maximum, a pooling
    // allocator's slot or the runner's own bound ends there where the fresh run of the crate fits.
    let module = module(&[section(5, &[1, 0x01, 1, 2]), section(7, &[vec![1], name("memory"), vec![2, 0]].concat())]);
    for (limit_bytes, grow_pages) in [(None, 2), (Some(65_536), 1)] {
        let limits = Limits { fuel: None, memory_limit_bytes: limit_bytes };
        let engine = engine::engine(limits).unwrap();
        let module = Module::new(&engine, &module).unwrap();
        let (mut store, instance) = instantiate(&engine, &module, quiet_world(), limits).unwrap();
        assert!(!store.data().memory_refused);
        assert!(memory(&mut store, &instance).unwrap().grow(&mut store, grow_pages).is_err());
        assert!(store.data().memory_refused, "{limit_bytes:?}: a refused growth not seen");
    }

    let fault = |reason| Fault::new(reason, "");
    assert!(bound(&fault(FaultReason::Trapped), true));
    assert!(!bound(&fault(FaultReason::Trapped), false));
    for reason in [FaultReason::OutOfFuel, FaultReason::OutOfMemory] {
        assert!(bound(&fault(reason), false), "{reason}");
    }
    let own = [FaultReason::Failed, FaultReason::ResultMissing, FaultReason::ResultKind, FaultReason::Runner];
    for reason in own {
        assert!(!bound(&fault(reason), true), "{reason}");
    }
}

#[cfg(all(feature = "pooling", target_os = "linux"))]
#[test]
fn a_pooled_slot_holds_none_of_an_image_for_its_next_instance() {
    // Catches: a pooling engine given a snapshot by mapping its file. The allocator keeps the memory's slot for the
    // next instance and gives back its pages with `madvise`, which under a private file mapping brings back the
    // file's pages: the next instance in the slot would start with the image where it expects its own memory.
    let mut pool = wasmtime::PoolingAllocationConfig::new();
    pool.total_core_instances(1).total_memories(1).total_tables(1).total_gc_heaps(1).max_memory_size(4 << 20);
    let mut config = wasmtime::Config::new();
    config.memory_reservation(4 << 20).allocation_strategy(wasmtime::InstanceAllocationStrategy::Pooling(pool));
    let engine = wasmtime::Engine::new(&config).unwrap();
    let module = Module::new(&engine, state_module()).unwrap();
    let limits = Limits { fuel: None, memory_limit_bytes: None };

    let (mut store, fresh) = instantiate(&engine, &module, quiet_world(), limits).unwrap();
    let own = memory(&mut store, &fresh).unwrap().data(&store).to_vec();
    drop(store);

    let pages = (0..16).map(|index| (index, vec![0xa5; PAGE_BYTES])).collect();
    let made = Made { memory_bytes: 65_536, fuel_burned: 0, globals: Vec::new(), pages };
    let (program, set) = (Digest::of(b"program"), Digest::of(b"set"));
    let path = scratch("pooled").join("state.snapshot");
    file::write(&path, program, set, &made).unwrap();
    let snapshot = Snapshot::read(&path, program, set).unwrap();

    let (mut store, first) = instantiate(&engine, &module, quiet_world(), limits).unwrap();
    snapshot.give(&mut store, &first, limits, Restore::for_engine(&engine)).unwrap();
    let given = memory(&mut store, &first).unwrap().data(&store).iter().all(|byte| *byte == 0xa5);
    assert!(given, "the image was not given");
    drop(store);

    let (mut store, next) = instantiate(&engine, &module, quiet_world(), limits).unwrap();
    let seen = memory(&mut store, &next).unwrap().data(&store).to_vec();
    assert!(seen == own, "the next instance in the slot starts with the image given to the one before it");
}
