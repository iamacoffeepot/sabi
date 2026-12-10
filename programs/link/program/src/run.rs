//! One run: decode the input, give the linker its files, write the result.

use crate::archive::Member;
use crate::archive::archive_of;
use crate::diagnostics;
use crate::fault::Fault;
use crate::files::ArtifactFiles;
use crate::link;
use crate::lint::LinkerMessages;
use crate::settings;
use sabi_contracts::Blob;
use sabi_contracts::Diagnostics;
use sabi_contracts::LinkInput;
use sabi_contracts::LinkLibraries;
use sabi_contracts::LinkOutcome;
use sabi_contracts::LinkResult;
use sabi_contracts::Module;
use sabi_contracts::Object;
use sabi_contracts::Ref;
use sabi_link_arguments::LinkPlan;
use sabi_link_arguments::NamedArchive;
use sabi_link_arguments::SessionOptions;
use sabi_link_arguments::Target;
use sabi_link_arguments::linker_arguments;
use sabi_link_arguments::printed_command_for;
use sabi_link_fold::Switches;
use sabi_program::ProgramError;
use sabi_program::Run;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

/// An error is a fault of the attempt: an input that does not decode, an artifact that is not there, or a linker
/// that wrote a module that is not valid. A link the linker refuses is a result.
pub fn run(run: &Run) -> Result<(), Fault> {
    let input: LinkInput = run.input()?;
    let libraries = run.read(input.libraries)?;

    let options = run.read(input.options)?;

    // `--print link-args`: native rustc prints its linker command before its linker runs, so a link that is then
    // refused has printed too. The command here is this program's own, over the names it gives its inputs.
    let prints_command = options.prints.iter().any(|print| print == "link-args");
    let mut printed = String::new();

    let asked =
        SessionOptions::of(&options, input.output).and_then(|session| Ok((session, settings::switches(&options)?)));
    let mut is_elf = false;
    let attempt = match asked {
        Err(message) => Attempt { module: Err(message), warnings: Vec::new() },
        Ok((session, switches)) => {
            is_elf = session.target.is_elf();
            let question = lay_out(run, &input, &libraries, &session)?;
            if prints_command {
                printed = printed_command_for(session.target, &question.arguments);
            }
            ask(&input, session.target, question, switches)
        }
    };

    let mut items = Vec::new();
    let outcome = match attempt.module {
        Ok(module) => {
            // Bytes an engine would refuse are never a result, whatever the linker said.
            if is_elf {
                if !module.starts_with(b"\x7fELF") {
                    return Err(Fault::InvalidModule("linked ELF output does not begin with ELF magic".to_owned()));
                }
            } else if let Some(reason) = sabi_link_module_check::why_invalid(&module) {
                return Err(Fault::InvalidModule(reason));
            }
            // The lint's level is read only when the linker printed something; then the input must state it.
            let printed_nothing = attempt.warnings.is_empty();
            let shown = match printed_nothing {
                true => None,
                false => Some(LinkerMessages::of(&input.directives.linker_lints).map_err(Fault::Input)?),
            }
            .filter(|lint| !lint.is_hidden());
            if let Some(lint) = &shown {
                let stderr = diagnostics::linker_stderr(&attempt.warnings);
                items.push(diagnostics::linker_messages(&stderr, lint.is_error(), &lint.notes));
            }
            // Native rustc keeps the linked file and fails the compilation when the lint is an error. A failed
            // compilation hands no module on.
            let fails = shown.as_ref().is_some_and(LinkerMessages::is_error);
            if fails {
                LinkOutcome::Failed {}
            } else {
                LinkOutcome::Linked { module: run.stage(&Module(module))? }
            }
        }
        Err(message) => {
            // Native rustc's note is everything the linker printed: its warnings, then why it refused.
            let mut printed = diagnostics::linker_stderr(&attempt.warnings);
            if !printed.is_empty() {
                printed.push('\n');
            }
            printed.push_str(&message);
            items.push(diagnostics::link_failed(&printed));
            LinkOutcome::Failed {}
        }
    };
    let diagnostics = run.stage(&Diagnostics { items })?;

    let standard_output = run.stage(&Blob(printed.into_bytes()))?;
    Ok(run.finish(&LinkResult { diagnostics, outcome, standard_output })?)
}

/// What the linker did: the module or its own message when it refuses, and what it warned of either way.
struct Attempt {
    module: Result<Vec<u8>, String>,
    warnings: Vec<String>,
}

/// What the linker is asked: its files, and the arguments that name them.
struct Question {
    files: BTreeMap<PathBuf, Arc<[u8]>>,
    arguments: Vec<String>,
}

/// Asks the linker, unless a name stands for no library: that fails the link before the linker is asked anything,
/// with one error for every such name, as native rustc's one failed link holds a linker line for each.
fn ask(input: &LinkInput, target: Target, question: Question, switches: Switches) -> Attempt {
    if !input.missing_native.is_empty() {
        return Attempt { module: Err(diagnostics::libraries_not_found(&input.missing_native)), warnings: Vec::new() };
    }

    match link::link(&ArtifactFiles::new(question.files), target, &question.arguments, switches) {
        Ok(linked) => Attempt { module: Ok(linked.module), warnings: linked.warnings },
        Err(refused) => Attempt { module: Err(refused.message), warnings: refused.warnings },
    }
}

/// Names every input and writes the linker's arguments over those names.
fn lay_out(
    run: &Run,
    input: &LinkInput,
    libraries: &LinkLibraries,
    session: &SessionOptions,
) -> Result<Question, ProgramError> {
    let mut files: BTreeMap<PathBuf, Arc<[u8]>> = BTreeMap::new();

    let mut object_names = Vec::with_capacity(input.objects.len());
    for (index, object) in input.objects.iter().enumerate() {
        let name = format!("unit.{index}.o");
        files.insert(PathBuf::from(&name), run.read(*object)?.0.into());
        object_names.push(name);
    }

    let mut archive_names = Vec::new();
    for (position, library) in libraries.libraries.iter().enumerate() {
        // The position tells two crates of one name apart, as the hash in an `.rlib` name does. A proc macro crate
        // is not in the list: it runs while its dependents are analysed, and none of it is linked.
        let name = format!("lib{}-{position}.rlib", library.crate_name);
        files.insert(PathBuf::from(&name), archive_of_objects(run, &library.objects)?.into());
        archive_names.push(name);
    }

    // A library the link names is one archive, linked whole or as needed, after the crate's own objects.
    let mut named_archives = Vec::with_capacity(input.named_native.len());
    for (position, library) in input.named_native.iter().enumerate() {
        let name = format!("named.{position}.lib{}.a", library.name);
        files.insert(PathBuf::from(&name), archive_of_objects(run, &library.objects)?.into());
        named_archives.push(NamedArchive { name, whole: library.always });
    }

    // One of the toolchain's native libraries is either linked whole, object by object, or offered as an archive.
    let mut start_object_names = Vec::new();
    for (position, library) in input.native.iter().enumerate() {
        if !library.always {
            let name = format!("native.{position}.lib{}.a", library.name);
            files.insert(PathBuf::from(&name), archive_of_objects(run, &library.objects)?.into());
            archive_names.push(name);
            continue;
        }
        for (index, object) in library.objects.iter().enumerate() {
            // A start object is named as rustc names it, `crt1-command.o`, and keeps that ending.
            let stem = library.name.strip_suffix(".o").unwrap_or(&library.name);
            let name = format!("native.{position}.{index}.{stem}.o");
            files.insert(PathBuf::from(&name), run.read(*object)?.0.into());
            start_object_names.push(name);
        }
    }

    let plan = LinkPlan {
        output: input.output,
        directives: &input.directives,
        start_object_names: &start_object_names,
        object_names: &object_names,
        named_archives: &named_archives,
        missing_library_names: &input.missing_native,
        archive_names: &archive_names,
        session,
    };
    let arguments = linker_arguments(&plan);
    Ok(Question { files, arguments })
}

/// An `ar` archive of the objects, so the linker takes each only when something needs it.
fn archive_of_objects(run: &Run, objects: &[Ref<Object>]) -> Result<Vec<u8>, ProgramError> {
    let payloads = objects.iter().map(|object| run.read(*object)).collect::<Result<Vec<_>, _>>()?;
    let members: Vec<Member<'_>> = payloads
        .iter()
        .enumerate()
        .map(|(index, object)| Member { name: format!("{index}.o"), bytes: &object.0 })
        .collect();
    Ok(archive_of(&members))
}
