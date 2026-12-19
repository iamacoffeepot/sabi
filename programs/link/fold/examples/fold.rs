//! Runs the pass on module files, for measurement.
//!
//! `fold <in.wasm> <out.wasm>` writes the module with its identical functions folded and prints what the fold
//! removed as `key=value` words on one line.
//!
//! `fold --link [--profile <file>] [--set <name>=<value>]... <in.wasm> <out.wasm>` writes the module as a link
//! leaves it: every pass over the linked module, under the settings given (`link.<name>=<value>` of a build) and
//! the profile in the file (the word `sabi-run profile --link-profile` writes). The input is a module linked with
//! the passes off (`link.fold=off link.inline=off link.direct_calls=off link.unwrap_blocks=off`).

use sabi_link_fold::Folded;
use sabi_link_fold::Profile;
use sabi_link_fold::Switches;
use std::time::Instant;

const USAGE: &str = "usage: fold [--link [--profile <file>] [--set <name>=<value>]...] <in.wasm> <out.wasm>";

fn main() -> Result<(), String> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.split_first() {
        Some((flag, rest)) if flag == "--link" => link(rest),
        _ => fold(&arguments),
    }
}

fn fold(arguments: &[String]) -> Result<(), String> {
    let [input, output] = arguments else {
        return Err(USAGE.to_owned());
    };
    let module = std::fs::read(input).map_err(|error| format!("{input}: {error}"))?;

    let started = Instant::now();
    let folded = sabi_link_fold::fold(&module);
    let micros = started.elapsed().as_micros();

    match folded {
        Folded::Rewritten { module: rewritten, report } => {
            std::fs::write(output, &rewritten).map_err(|error| format!("{output}: {error}"))?;
            println!(
                "rewritten bytes_before={} bytes_after={} functions={} functions_removed={} classes_folded={} \
                 removed_code_bytes={} compacted_code_bytes={} rounds={} pass_micros={micros}",
                module.len(),
                rewritten.len(),
                report.functions,
                report.functions_removed,
                report.classes_folded,
                report.removed_code_bytes,
                report.compacted_code_bytes,
                report.rounds,
            );
        }
        Folded::Kept(refusal) => {
            std::fs::write(output, &module).map_err(|error| format!("{output}: {error}"))?;
            println!("kept bytes={} reason={refusal:?} pass_micros={micros}", module.len());
        }
    }
    Ok(())
}

fn link(arguments: &[String]) -> Result<(), String> {
    let mut profile = Profile::none();
    let mut settings = Vec::new();
    let mut rest = arguments;
    while let [flag, value, after @ ..] = rest
        && flag.starts_with("--")
    {
        match flag.as_str() {
            "--profile" => {
                let word = std::fs::read_to_string(value).map_err(|error| format!("{value}: {error}"))?;
                profile = Profile::read(word.trim_end())?;
            }
            "--set" => settings.push(value.split_once('=').ok_or(USAGE)?),
            _ => return Err(USAGE.to_owned()),
        }
        rest = after;
    }
    let [input, output] = rest else {
        return Err(USAGE.to_owned());
    };
    let switches = Switches::read(settings)?;
    let module = std::fs::read(input).map_err(|error| format!("{input}: {error}"))?;
    let bytes_before = module.len();

    let started = Instant::now();
    let linked = sabi_link_fold::folded_by(module, switches, &profile);
    let micros = started.elapsed().as_micros();

    std::fs::write(output, &linked).map_err(|error| format!("{output}: {error}"))?;
    println!("linked bytes_before={bytes_before} bytes_after={} pass_micros={micros}", linked.len());
    Ok(())
}
