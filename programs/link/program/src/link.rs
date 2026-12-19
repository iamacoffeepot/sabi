//! Runs the linker on in-memory inputs.

use crate::files::ArtifactFiles;
use crate::settings::Passes;
use sabi_link_arguments::OUTPUT_NAME;
use sabi_link_arguments::Target;
use std::sync::Arc;
use std::sync::Mutex;

/// What the linker said besides its output.
pub struct Linked {
    pub module: Vec<u8>,
    pub warnings: Vec<String>,
}

/// The linker refused. `message` is its own text.
pub struct Refused {
    pub message: String,
    pub warnings: Vec<String>,
}

/// Links with the arguments given, which follow the linker's name and flavour. `passes` are the link's own: the
/// passes over the linked module that it left on, and the profile that guides them.
pub fn link(files: &ArtifactFiles, target: Target, arguments: &[String], passes: &Passes) -> Result<Linked, Refused> {
    // Wild falls back to running on the calling thread when it is told there are none to start.
    let command: Vec<&str> =
        target.linker_words().iter().copied().chain(arguments.iter().map(String::as_str)).collect();

    let warnings = Arc::new(Mutex::new(Vec::new()));
    let outcome = run_linker(files, &command, &warnings);
    let warnings = std::mem::take(&mut *warnings.lock().unwrap_or_else(std::sync::PoisonError::into_inner));

    if let Err(error) = outcome {
        return Err(Refused { message: error.to_string(), warnings });
    }
    let mut outputs = files.take_finished_outputs();
    match (outputs.pop(), outputs.is_empty()) {
        // What the linker wrote, with identical functions folded and its numbers at their shortest.
        (Some(module), true) => Ok(Linked {
            module: if target.is_elf() {
                module
            } else {
                sabi_link_fold::folded_by(module, passes.switches, &passes.profile)
            },
            warnings,
        }),
        _ => Err(Refused { message: format!("the linker did not write exactly one `{OUTPUT_NAME}`"), warnings }),
    }
}

fn run_linker(files: &ArtifactFiles, command: &[&str], warnings: &Arc<Mutex<Vec<String>>>) -> libwild::error::Result {
    let mut args = libwild::Args::new(|| command.iter())?;

    let sink = Arc::clone(warnings);
    args.on_warning(Box::new(move |warning| {
        sink.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(warning.warning().to_owned());
    }));
    args.parse(|| command.iter(), files)?;

    libwild::run_with_file_system(args, files.clone())
}
