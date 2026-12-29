//! The analyse program's root input and root result.

use super::{ascends, require};
use crate::artifact::plain_kind;
use crate::kinds::leaf::{Blob, CrateMetadata, Object};
use crate::kinds::library::LibrarySet;
use crate::kinds::options::{LintLevel, Options};
use crate::kinds::source::{Diagnostics, SourceTree, is_tree_path};
use crate::kinds::unit::UnitIr;
use crate::plain::{DecodeError, plain_enum, plain_struct};
use crate::reference::Ref;
use alloc::string::String;
use alloc::vec::Vec;

plain_struct! {
    /// One crate to compile.
    pub struct AnalyseInput {
        /// The crate's sources.
        pub source: Ref<SourceTree>,
        /// The path, in `source`, of the crate's root file.
        pub root: String,
        /// The options.
        pub options: Ref<Options>,
        /// The libraries it may name.
        pub libraries: Ref<LibrarySet>,
    }
}

plain_kind!(AnalyseInput, "sabi.analyse.input.v2");

plain_struct! {
    /// A native library named with `#[link]` or `-l`, in rustc's own words. It is a name and no more: the pipeline
    /// finds the objects it stands for.
    pub struct NamedNativeLibrary {
        /// The library's name, as after `name =` or as the name part of `-l`.
        pub name: String,
        /// As after `kind =`, or before `=` in `-l`: `static`, `dylib`. None when no kind was given.
        pub kind: Option<String>,
        /// Each modifier with its sign (`+whole-archive`, `-bundle`), in the fixed order `bundle`, `whole-archive`,
        /// `export-symbols`, `as-needed`, `verbatim`: rustc does not keep the order they were written in.
        pub modifiers: Vec<String>,
    }
}

plain_struct! {
    /// The level of one lint rustc reports a linker's output under, worked out by analyse so that the link program
    /// keeps no level rule of its own.
    pub struct LinkerLint {
        /// The lint's name as rustc writes it in a diagnostic's `code`: `linker_messages`, `linker_info`.
        pub name: String,
        /// The level at the crate root after `--cap-lints` and the `warnings` group were applied. `Expect` hides the
        /// linker's output as `Allow` does.
        pub level: LintLevel,
        /// The children rustc gives a diagnostic of this lint to say where the level came from, each one JSON object
        /// as rustc writes a child, in order.
        pub notes: Vec<String>,
    }
}

plain_struct! {
    /// What analyse tells the linker.
    #[derive(Default)]
    pub struct LinkDirectives {
        /// The symbols the finished module must export: sorted by bytes, none twice.
        pub exported_symbols: Vec<String>,
        /// Each as after `-C link-arg=`, in order.
        pub link_args: Vec<String>,
        /// The native libraries native rustc would name to the linker for this crate, in its order: the crate's own
        /// whose `cfg` holds, merged with `-l` as rustc merges them, then those of the libraries it is linked with.
        pub native_libraries: Vec<NamedNativeLibrary>,
        /// One entry for every lint rustc reports a linker's output under, in rustc's order, no name twice. Empty
        /// means the producer has not filled it, and the link program then works the levels out from the options'
        /// flags; that meaning exists only so that the field could land empty and ends when analyse fills the list.
        pub linker_lints: Vec<LinkerLint>,
    }
}

impl LinkDirectives {
    /// The directives' own rules: exported symbols ascend, and no linker lint is named twice.
    pub(crate) fn check(&self) -> Result<(), DecodeError> {
        let sorted = ascends(&self.exported_symbols, |first, second| first.as_bytes() < second.as_bytes());
        require(sorted, "exported symbols ascend by bytes, none twice")?;

        let lints = &self.linker_lints;
        let named_before =
            |position: usize| lints[..position].iter().any(|earlier| earlier.name == lints[position].name);
        require(!(0..lints.len()).any(named_before), "no linker lint is named twice")
    }
}

plain_enum! {
    /// How a compilation ended.
    #[allow(clippy::large_enum_variant, reason = "one value a run, and nearly always the large one")]
    pub enum AnalyseOutcome {
        /// An error stopped it. The diagnostics say which.
        Failed = 0 {},
        /// It compiled.
        Compiled = 1 {
            /// The crate's metadata.
            metadata: Ref<CrateMetadata>,
            /// One per codegen unit.
            units: Vec<Ref<UnitIr>>,
            /// What the linker must know.
            link: LinkDirectives,
            /// The crate types rustc resolved for the session, each as after `--crate-type`, in rustc's order, none
            /// twice. Empty when the target supports none of the types asked for: nothing is linked or packed.
            crate_types: Vec<String>,
            /// For a crate that is linked, the Rust crates rustc hands the linker for it, in the order it hands them
            /// (the panic runtime, the allocator and `compiler_builtins` among them; a proc macro and a crate rustc
            /// does not link are not): each an index into `libraries` of the `LibrarySet` the crate was analysed
            /// against, none twice. Empty for a crate that is not linked.
            linked_libraries: Vec<u32>,
            /// For a crate that is linked, an object with no code that names the symbols the link must take from the
            /// libraries though nothing calls them, a `#[used]` start-up hook among them. It is linked before the
            /// crate's own objects. None when there is nothing to name, or the target's linker is told another way.
            symbols: Option<Ref<Object>>,
        },
        /// The compiler ended without an error and without producing a crate, because an option asked it to stop
        /// before then (`--version`, `--help`, `--explain`, most of `--print`, `-Z unpretty`, `-Z no-analysis`): the
        /// diagnostics and the two texts are the whole result, and nothing is emitted, linked or packed.
        Stopped = 2 {},
    }
}

plain_struct! {
    /// The result of compiling one crate. A compile error is a result too.
    pub struct AnalyseResult {
        /// Always present; warnings appear here when the crate compiled.
        pub diagnostics: Ref<Diagnostics>,
        /// How it ended.
        pub outcome: AnalyseOutcome,
        /// Every byte the compiler wrote to standard output during the run, in the order written: the answers to
        /// `--print`, `--explain`, `--version` and `--help`, and what `-Z unpretty` prints. Always present; the empty
        /// blob when nothing was written.
        pub standard_output: Ref<Blob>,
        /// Every byte the compiler wrote to standard error that is not an item of `diagnostics`, in the order written
        /// (`-Z macro-stats` and the like). Always present; the empty blob when nothing was written.
        pub standard_error: Ref<Blob>,
        /// Every file the compiler left in its output directory (`--emit dep-info`, `--emit mir`, what `-Z dump-mir`
        /// writes), under any outcome: sorted by the bytes of the name, no name twice. The crate's metadata is not
        /// among them: `Compiled.metadata` is its one copy.
        pub outputs: Vec<OutputFile>,
    }
}

plain_struct! {
    /// One file the compiler wrote into its output directory.
    pub struct OutputFile {
        /// The file's path below the output directory, as native rustc names it when it is given no output
        /// directory: relative, `/` between parts, with no empty, `.` or `..` part (`demo.d`,
        /// `mir_dump/demo.a.built.after.mir`).
        pub name: String,
        /// The file's bytes.
        pub bytes: Ref<Blob>,
    }
}

impl AnalyseResult {
    /// The result's own rules: the output files', and those of a crate that compiled.
    fn check(&self) -> Result<(), DecodeError> {
        let named_as_paths = self.outputs.iter().all(|output| is_tree_path(&output.name));
        require(named_as_paths, "an output file's name is relative, with no empty, `.` or `..` part")?;

        let sorted = ascends(&self.outputs, |first, second| first.name.as_bytes() < second.name.as_bytes());
        require(sorted, "output files ascend by the bytes of the name, none twice")?;

        let AnalyseOutcome::Compiled { link, crate_types, linked_libraries, .. } = &self.outcome else {
            return Ok(());
        };
        link.check()?;

        let type_repeated =
            (0..crate_types.len()).any(|position| crate_types[..position].contains(&crate_types[position]));
        require(!type_repeated, "no resolved crate type appears twice")?;

        let library_repeated = (0..linked_libraries.len())
            .any(|position| linked_libraries[..position].contains(&linked_libraries[position]));
        require(!library_repeated, "no linked library appears twice")
    }
}

plain_kind!(AnalyseResult, "sabi.analyse.result.v2", AnalyseResult::check);
