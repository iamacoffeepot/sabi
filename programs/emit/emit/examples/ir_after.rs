//! Prints functions of a unit as the steps leave them: `ir_after <UnitIr file> <part of a symbol name> [setting]...`
//!
//! Each setting is `emit.<name>=<value>`, as a build writes it, and is added to the unit's own flags: turn off the
//! steps after the one whose output is wanted. One function follows another, each under a line with its name.

use std::process::ExitCode;
use wasm_rustc_emit::object::bodies;
use wasm_rustc_emit::unit_ir;

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [path, name, settings @ ..] = arguments.as_slice() else {
        eprintln!("usage: ir_after <UnitIr file> <part of a symbol name> [emit.<name>=<value>]...");
        return ExitCode::FAILURE;
    };
    match print(path, name, settings) {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            eprintln!("ir_after: {path}: {reason}");
            ExitCode::FAILURE
        }
    }
}

fn print(path: &str, name: &str, settings: &[String]) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    let unit = unit_ir::decode(&bytes).map_err(|error| error.to_string())?;
    let pairs = settings.iter().map(|setting| setting.split_once('=').ok_or(format!("`{setting}` has no `=`")));
    let settings: Vec<(&str, &str)> = pairs.collect::<Result<_, _>>()?;
    let settings: Vec<(String, String)> = settings.into_iter().map(|(key, value)| (key.into(), value.into())).collect();

    for (function, text) in bodies(&unit, &settings, name)? {
        println!(";; {function}\n{text}");
    }
    Ok(())
}
