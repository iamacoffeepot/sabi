//! Emits every unit of a pack, one after another in one process: `emit_units [--objects] < pack`
//!
//! The pack is each `UnitIr` artifact's framed bytes behind their count as eight little-endian bytes, as many as
//! there are. It is what a measurement of this program over many real units needs: one process, so that one run
//! of `perf`, or of the runner's `fuel`, `time` or `profile` on this example built for `wasm32-wasip1`, is of
//! them all, with standard input the only thing read.
//!
//! One line is printed for the pack: the units, the bytes of their objects, and the digest of every result and
//! object in order. Two builds of this program that print the same line emitted the same bytes for every unit.
//! `--objects` prints a line for each unit before it, with the digest of what that unit gave.

use sabi_digest::Digest;
use std::io::Read;
use std::process::ExitCode;

#[cfg(target_arch = "wasm32")]
#[global_allocator]
static ALLOCATOR: sabi_emit::alloc::WasmSlabAlloc = sabi_emit::alloc::WasmSlabAlloc::new();

/// The bytes of a unit's length in the pack.
const LENGTH_BYTES: usize = 8;

fn main() -> ExitCode {
    let each = match std::env::args().nth(1).as_deref() {
        None => false,
        Some("--objects") => true,
        Some(_) => {
            eprintln!("usage: emit_units [--objects] < pack");
            return ExitCode::FAILURE;
        }
    };
    match emit(each) {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            eprintln!("emit_units: {reason}");
            ExitCode::FAILURE
        }
    }
}

fn emit(each: bool) -> Result<(), String> {
    let mut pack = Vec::new();
    std::io::stdin().read_to_end(&mut pack).map_err(|error| error.to_string())?;

    let mut rest = pack.as_slice();
    let mut all = Vec::new();
    let mut units = 0usize;
    let mut object_bytes = 0usize;
    while !rest.is_empty() {
        let (length, after) = rest.split_first_chunk::<LENGTH_BYTES>().ok_or("a length is cut short")?;
        let length = usize::try_from(u64::from_le_bytes(*length)).map_err(|error| error.to_string())?;
        let (unit, after) = after.split_at_checked(length).ok_or("a unit is cut short")?;
        rest = after;

        let output = sabi_emit::run(unit).map_err(|error| format!("unit {units}: {error}"))?;
        let mut given = output.result;
        for staged in &output.staged {
            object_bytes += staged.framed.len();
            given.extend_from_slice(&staged.framed);
        }
        let digest = Digest::of(&given);
        if each {
            println!("unit index={units} digest={digest}");
        }
        all.extend_from_slice(digest.bytes());
        units += 1;
    }
    println!("emitted units={units} object_bytes={object_bytes} digest={}", Digest::of(&all));
    Ok(())
}
