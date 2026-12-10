//! What to ask the linker for.
//!
//! Native rustc turns a session into a linker command line: target-specific arguments first, then
//! the start objects, the crate's objects, every dependency as an archive, then options that depend
//! on the crate type and the `-C` flags, then the user's own `-C link-arg` values. This module is
//! that logic for the `wasm-ld` flavour, in the same order, so that the linker is asked the same
//! question native rustc of the pinned version asks `rust-lld`. See `provenance.toml` for the upstream lines.

use sabi_contracts::LinkDirectives;
use sabi_contracts::LinkOutput;
use sabi_contracts::Options;

/// The name the linker writes its output under, inside the in-memory file system.
pub const OUTPUT_NAME: &str = "module.wasm";

/// The words every linker command begins with: the program name and flavour select Wild's `wasm-ld` argument
/// parser, and a program has one thread to give.
pub const LINKER_WORDS: [&str; 4] = ["wild", "-flavor", "wasm", "--no-threads"];

pub const ELF_LINKER_WORDS: [&str; 4] = ["wild", "-flavor", "gnu", "--no-threads"];

/// The targets whose linker arguments this module knows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// `wasm32-unknown-unknown`: no system interface, never an entry point.
    Bare,
    /// `wasm32-wasip1`: the start object and the C library arrive as native libraries.
    WasiPreview1,
    /// `x86_64-unknown-linux-musl`: static ELF executable on Linux.
    X86_64LinuxMusl,
}

impl Target {
    pub fn is_elf(self) -> bool {
        matches!(self, Self::X86_64LinuxMusl)
    }

    pub fn linker_words(self) -> &'static [&'static str] {
        if self.is_elf() {
            &ELF_LINKER_WORDS
        } else {
            &LINKER_WORDS
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Strip {
    None,
    DebugInformation,
    Symbols,
}

/// The parts of a session that change the linker command.
pub struct SessionOptions {
    pub target: Target,
    /// `-C opt-level`, as the `-O` argument rustc derives from it.
    pub optimisation_argument: &'static str,
    /// `-C strip`.
    pub strip: Strip,
    /// `-C link-dead-code`: keep code nothing reaches.
    pub link_dead_code: bool,
    /// `-Z wasi-exec-model=reactor`: an executable whose entry point is `_initialize`.
    pub reactor: bool,
}

impl SessionOptions {
    /// Reads the options the way rustc reads its flags: a later `-C` flag replaces an earlier one, and a flag that
    /// is not given has rustc's default. The error is the text of a diagnostic.
    pub fn of(options: &Options, output: LinkOutput) -> Result<Self, String> {
        let target = match options.target.as_str() {
            "wasm32-unknown-unknown" => Target::Bare,
            "wasm32-wasip1" => Target::WasiPreview1,
            "x86_64-unknown-linux-musl" => Target::X86_64LinuxMusl,
            other => return Err(format!("the link program does not know how to link for the target `{other}`")),
        };

        // rustc builds an executable when no crate type is named.
        let wanted = match output {
            LinkOutput::Component => "cdylib",
            LinkOutput::Command => "bin",
        };
        let builds_wanted = options.crate_types.iter().any(|crate_type| crate_type == wanted);
        let defaults_to_wanted = options.crate_types.is_empty() && wanted == "bin";
        if !builds_wanted && !defaults_to_wanted {
            return Err(format!(
                "the link asks for a `{wanted}` but the crate was compiled with the crate types `{}`",
                options.crate_types.join(", ")
            ));
        }

        let mut session =
            Self { target, optimisation_argument: "-O0", strip: Strip::None, link_dead_code: false, reactor: false };
        for flag in &options.codegen {
            let (name, value) = flag.split_once('=').map_or((flag.as_str(), None), |(name, value)| (name, Some(value)));
            match (name, value) {
                // `WasmLd::optimize`: the linker has no size levels, so they are passed as `-O2`.
                ("opt-level", Some("0")) => session.optimisation_argument = "-O0",
                ("opt-level", Some("1")) => session.optimisation_argument = "-O1",
                ("opt-level", Some("2" | "s" | "z")) => session.optimisation_argument = "-O2",
                ("opt-level", Some("3")) => session.optimisation_argument = "-O3",
                ("strip", Some("none")) => session.strip = Strip::None,
                ("strip", Some("debuginfo")) => session.strip = Strip::DebugInformation,
                ("strip", Some("symbols")) => session.strip = Strip::Symbols,
                ("link-dead-code", None | Some("y" | "yes" | "on" | "true")) => session.link_dead_code = true,
                ("link-dead-code", Some("n" | "no" | "off" | "false")) => session.link_dead_code = false,
                ("opt-level" | "strip" | "link-dead-code", _) => {
                    return Err(format!("the codegen option `{flag}` has a value rustc does not accept"));
                }
                _ => {}
            }
        }
        session.reactor = options.unstable.iter().any(|flag| flag == "wasi-exec-model=reactor");
        Ok(session)
    }
}

/// A native library the link names, as the archive of its objects.
pub struct NamedArchive {
    pub name: String,
    /// `+whole-archive`: every object is linked, needed or not.
    pub whole: bool,
}

/// What one link is made from, by the names the in-memory file system gives each input.
pub struct LinkPlan<'input> {
    pub output: LinkOutput,
    pub directives: &'input LinkDirectives,
    /// Native objects that are always linked, such as the C runtime's start object, in link order.
    pub start_object_names: &'input [String],
    /// The crate's own objects, in unit order.
    pub object_names: &'input [String],
    /// One archive per native library the link names with `#[link]` or `-l`, in the directives' order.
    pub named_archives: &'input [NamedArchive],
    /// The names of native libraries that were not found. A link with any is refused before the linker is asked;
    /// they are in the plan because the command is still printed, as rustc prints its own before its linker runs.
    pub missing_library_names: &'input [String],
    /// One archive per library with objects, in the library set's order, then one per native library whose objects
    /// are taken as needed.
    pub archive_names: &'input [String],
    pub session: &'input SessionOptions,
}

/// The arguments after the linker's name and flavour.
pub fn linker_arguments(plan: &LinkPlan<'_>) -> Vec<String> {
    if plan.session.target.is_elf() {
        return elf_linker_arguments(plan);
    }
    let mut arguments = Vec::new();
    let mut push = |argument: &str| arguments.push(argument.to_owned());

    // `Linker::export_symbols` for `WasmLd`.
    for symbol in &plan.directives.exported_symbols {
        push("--export");
        push(symbol);
    }

    // `add_pre_link_args`: the target's own arguments. The WASM targets share a base, and the bare
    // target never has an entry point whatever the crate type.
    for argument in ["-z", "stack-size=1048576", "--stack-first", "--no-demangle"] {
        push(argument);
    }
    if plan.session.target == Target::Bare {
        push("--no-entry");
    }

    // `add_pre_link_objects`: the start objects of a self-contained link.
    for name in plan.start_object_names {
        push(name);
    }

    // `add_local_crate_regular_objects` and `add_local_crate_allocator_objects`: the allocator shim
    // is one of the crate's units here.
    for name in plan.object_names {
        push(name);
    }

    // `add_local_native_libraries`: each library the crate names, as `WasmLd::link_staticlib_by_name` writes it
    // with the archive in the place of `-l <name>`. A library that a dependency names stands here too, where
    // rustc names it after that dependency: the contract gives a link one list (`LinkInput.named_native`).
    for archive in plan.named_archives {
        if archive.whole {
            push("--whole-archive");
        }
        push(&archive.name);
        if archive.whole {
            push("--no-whole-archive");
        }
    }

    // A library that was not found has no archive to stand for it, so it is written as rustc writes every
    // named library, `-l <name>`.
    for name in plan.missing_library_names {
        push("-l");
        push(name);
    }

    // `add_upstream_rust_crates` and `add_upstream_native_libraries`: each dependency as an
    // archive, so its objects are taken as needed.
    for name in plan.archive_names {
        push(name);
    }

    // `add_order_independent_options`.
    push("-o");
    push(OUTPUT_NAME);
    if !plan.session.link_dead_code {
        push("--gc-sections");
    }
    // `set_output_kind`: a `cdylib` is a dynamic library without an entry point, an executable keeps
    // the linker's default entry `_start`, and a reactor is entered through `_initialize`.
    match plan.output {
        LinkOutput::Component => push("--no-entry"),
        LinkOutput::Command if plan.session.reactor => {
            push("--entry");
            push("_initialize");
        }
        LinkOutput::Command => {}
    }
    push(plan.session.optimisation_argument);
    match plan.session.strip {
        Strip::None => {}
        Strip::DebugInformation => push("--strip-debug"),
        Strip::Symbols => push("--strip-all"),
    }

    // `add_user_defined_link_args`.
    for argument in &plan.directives.link_args {
        push(argument);
    }

    arguments
}

/// Linker arguments for a static `x86_64-unknown-linux-musl` ELF executable.
fn elf_linker_arguments(plan: &LinkPlan<'_>) -> Vec<String> {
    let mut arguments = Vec::new();
    let mut push = |argument: &str| arguments.push(argument.to_owned());

    push("-m");
    push("elf_x86_64");
    push("-static");
    push("--eh-frame-hdr");
    push("-z");
    push("noexecstack");

    let mut end_objects = Vec::new();
    for name in plan.start_object_names {
        if name.contains("crtend") || name.contains("crtn") {
            end_objects.push(name);
        } else {
            push(name);
        }
    }

    for name in plan.object_names {
        push(name);
    }

    push("--start-group");
    for archive in plan.named_archives {
        if archive.whole {
            push("--whole-archive");
        }
        push(&archive.name);
        if archive.whole {
            push("--no-whole-archive");
        }
    }
    for name in plan.archive_names {
        push(name);
    }
    push("--end-group");

    for name in plan.missing_library_names {
        push("-l");
        push(name);
    }

    for name in end_objects {
        push(name);
    }

    push("-o");
    push(OUTPUT_NAME);
    if !plan.session.link_dead_code {
        push("--gc-sections");
    }
    match plan.session.strip {
        Strip::None => {}
        Strip::DebugInformation => push("--strip-debug"),
        Strip::Symbols => push("--strip-all"),
    }
    for argument in &plan.directives.link_args {
        push(argument);
    }
    arguments
}

/// The whole command as native rustc prints its own for `--print link-args`: every word in double quotes with
/// Rust's debug escapes, one space between words, and a line break.
pub fn printed_command(arguments: &[String]) -> String {
    printed_command_for(Target::WasiPreview1, arguments)
}

pub fn printed_command_for(target: Target, arguments: &[String]) -> String {
    let words = target.linker_words().iter().copied().chain(arguments.iter().map(String::as_str));
    let quoted: Vec<String> = words.map(|word| format!("{word:?}")).collect();
    format!("{}\n", quoted.join(" "))
}

#[cfg(test)]
mod x86_tests {
    use super::*;

    #[test]
    fn x86_64_linux_musl_linker_arguments_order_crt_and_group_archives() {
        let options = Options {
            crate_name: "demo".to_owned(),
            crate_types: vec!["bin".to_owned()],
            edition: "2024".to_owned(),
            target: "x86_64-unknown-linux-musl".to_owned(),
            cfgs: Vec::new(),
            check_cfgs: Vec::new(),
            lints: Vec::new(),
            cap_lints: None,
            codegen: Vec::new(),
            unstable: Vec::new(),
            unstable_features: sabi_contracts::UnstableFeatures::Stable,
            environment: Vec::new(),
            native_libraries: Vec::new(),
            prints: Vec::new(),
            explain: None,
            version: false,
            verbose: false,
            help: false,
            test: false,
            diagnostic_width: None,
            json: Vec::new(),
            color: String::new(),
            error_format: String::new(),
            emit: Vec::new(),
            remap_path_prefix: Vec::new(),
            remap_path_scope: Vec::new(),
        };
        let session = SessionOptions::of(&options, LinkOutput::Command).expect("musl target accepted");
        assert!(session.target.is_elf());
        assert_eq!(session.target.linker_words(), &ELF_LINKER_WORDS);

        let directives = LinkDirectives {
            exported_symbols: Vec::new(),
            link_args: Vec::new(),
            native_libraries: Vec::new(),
            linker_lints: Vec::new(),
        };
        let start = vec![
            "native.0.0.crt1.o".to_owned(),
            "native.1.0.crti.o".to_owned(),
            "native.2.0.crtbegin.o".to_owned(),
            "native.3.0.crtend.o".to_owned(),
            "native.4.0.crtn.o".to_owned(),
        ];
        let objects = vec!["unit.0.o".to_owned()];
        let named = vec![NamedArchive { name: "named.0.libc.a".to_owned(), whole: false }];
        let archives = vec!["libstd-0.rlib".to_owned()];
        let plan = LinkPlan {
            output: LinkOutput::Command,
            directives: &directives,
            start_object_names: &start,
            object_names: &objects,
            named_archives: &named,
            missing_library_names: &[],
            archive_names: &archives,
            session: &session,
        };
        let args = linker_arguments(&plan);
        assert!(args.starts_with(&[
            "-m".to_owned(),
            "elf_x86_64".to_owned(),
            "-static".to_owned(),
            "--eh-frame-hdr".to_owned(),
            "-z".to_owned(),
            "noexecstack".to_owned(),
            "native.0.0.crt1.o".to_owned(),
            "native.1.0.crti.o".to_owned(),
            "native.2.0.crtbegin.o".to_owned(),
            "unit.0.o".to_owned(),
            "--start-group".to_owned(),
            "named.0.libc.a".to_owned(),
            "libstd-0.rlib".to_owned(),
            "--end-group".to_owned(),
            "native.3.0.crtend.o".to_owned(),
            "native.4.0.crtn.o".to_owned(),
        ]));
    }
}
