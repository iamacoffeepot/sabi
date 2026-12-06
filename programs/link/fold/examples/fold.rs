//! Runs the pass on module files, for measurement: `fold <in.wasm> <out.wasm>` writes the rewritten module and
//! prints what the pass removed as `key=value` words on one line.

use std::time::Instant;
use wasm_rustc_link_fold::Folded;

fn main() -> Result<(), String> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [input, output] = arguments.as_slice() else {
        return Err("usage: fold <in.wasm> <out.wasm>".to_owned());
    };
    let module = std::fs::read(input).map_err(|error| format!("{input}: {error}"))?;

    let started = Instant::now();
    let folded = wasm_rustc_link_fold::fold(&module);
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
