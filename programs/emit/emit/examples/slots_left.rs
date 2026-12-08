//! Prints what promotion leaves in memory in each unit named: `slots_left <promotion|mid-end> <UnitIr file>...`
//!
//! One line for each slot and reason, tab-separated: unit, function symbol, slot, bytes, accesses, the function's
//! calls and instructions, pieces, how many reasons keep the slot, the reason's class, its detail. A slot the pass would take has
//! one line of class `goes`. A slot that direct calls alone keep has one more line, of class `between`, whose detail
//! is the nine counts of `SlotLeft::between` with commas between.

use std::process::ExitCode;
use wasm_rustc_emit::object::{After, slots_left};
use wasm_rustc_emit::unit_ir;

fn main() -> ExitCode {
    let mut arguments = std::env::args().skip(1);
    let after = match arguments.next().as_deref() {
        Some("promotion") => After::Promotion,
        Some("mid-end") => After::MidEnd,
        _ => {
            eprintln!("usage: slots_left <promotion|mid-end> <UnitIr file>...");
            return ExitCode::FAILURE;
        }
    };
    for path in arguments {
        if let Err(reason) = print_unit(&path, after) {
            eprintln!("slots_left: {path}: {reason}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

fn print_unit(path: &str, after: After) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    let unit = unit_ir::decode(&bytes).map_err(|error| error.to_string())?;

    for slot in slots_left(&unit, after)? {
        let prefix = format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            unit.name,
            slot.function,
            slot.slot,
            slot.bytes,
            slot.accesses,
            slot.calls,
            slot.instructions,
            slot.pieces,
            slot.reasons.len()
        );
        if slot.reasons.is_empty() {
            println!("{prefix}\tgoes\t-");
        }
        let counted = slot.between.iter().any(|&count| count > 0);
        if counted {
            let counts: Vec<String> = slot.between.iter().map(usize::to_string).collect();
            println!("{prefix}\tbetween\t{}", counts.join(","));
        }
        for (class, detail) in &slot.reasons {
            println!("{prefix}\t{class}\t{detail}");
        }
    }
    Ok(())
}
