//! The compiler's options, in rustc's own vocabulary.

use super::{ascends, require};
use crate::artifact::plain_kind;
use crate::plain::{DecodeError, plain_choice, plain_struct};
use alloc::string::String;
use alloc::vec::Vec;

plain_choice! {
    /// A lint level, as rustc's flags name them.
    pub enum LintLevel {
        /// `-A`
        Allow = 0,
        /// `--expect`
        Expect = 1,
        /// `-W`
        Warn = 2,
        /// `--force-warn`
        ForceWarn = 3,
        /// `-D`
        Deny = 4,
        /// `-F`
        Forbid = 5,
    }
}

plain_struct! {
    /// One lint level flag.
    pub struct LintFlag {
        /// The level set.
        pub level: LintLevel,
        /// The lint or lint group.
        pub name: String,
    }
}

plain_choice! {
    /// Whether the compiler allows unstable features, which a stable release decides from `RUSTC_BOOTSTRAP`.
    pub enum UnstableFeatures {
        /// As with the variable unset: `#![feature]` is an error and `-Z` flags are refused.
        Stable = 0,
        /// As with `RUSTC_BOOTSTRAP=1`.
        Allow = 1,
    }
}

plain_struct! {
    /// One variable of the compile-time environment.
    pub struct EnvironmentVariable {
        /// The variable's name: not empty, without `=` and without NUL.
        pub name: String,
        /// Its value: without NUL. A value that is a path is a path of the program's own view.
        pub value: String,
    }
}

impl EnvironmentVariable {
    /// Whether the pair could be one entry of a process environment.
    fn well_formed(&self) -> bool {
        let named = !self.name.is_empty();
        let name_is_plain = !self.name.contains(['=', '\0']);
        let value_is_plain = !self.value.contains('\0');
        named && name_is_plain && value_is_plain
    }
}

plain_struct! {
    /// The options of one crate's compilation. Paths, `--extern` and `-L` are not here: they come from the input.
    pub struct Options {
        /// As after `--crate-name`.
        pub crate_name: String,
        /// Each as after `--crate-type`.
        pub crate_types: Vec<String>,
        /// As after `--edition`.
        pub edition: String,
        /// The target triple.
        pub target: String,
        /// Each as after `--cfg`, in command-line order.
        pub cfgs: Vec<String>,
        /// Each as after `--check-cfg`, in command-line order.
        pub check_cfgs: Vec<String>,
        /// Lint level flags in command-line order.
        pub lints: Vec<LintFlag>,
        /// As `--cap-lints`.
        pub cap_lints: Option<LintLevel>,
        /// Each as after `-C`, in order.
        pub codegen: Vec<String>,
        /// Each as after `-Z`, in order.
        pub unstable: Vec<String>,
        /// Whether unstable features are allowed.
        pub unstable_features: UnstableFeatures,
        /// Exactly the variables `env!` and `option_env!` see during the compile, whatever environment the program's
        /// process has: sorted by the bytes of the name, no name twice.
        pub environment: Vec<EnvironmentVariable>,
        /// Each as after `-l`, in command-line order.
        pub native_libraries: Vec<String>,
        /// Each as after `--print`, in command-line order. What they print is the result's `standard_output`.
        pub prints: Vec<String>,
        /// As after `--explain`: `E0308` or `0308`. None when the flag was not given.
        pub explain: Option<String>,
        /// `-V` or `--version`.
        pub version: bool,
        /// `-v` or `--verbose`. It changes what `--version` and `--help` print and nothing else.
        pub verbose: bool,
        /// `-h` or `--help`.
        pub help: bool,
        /// `--test`: the crate is compiled as its test harness. The crate type that implies is analyse's to resolve.
        pub test: bool,
        /// As after `--diagnostic-width`. None when the flag was not given.
        pub diagnostic_width: Option<u32>,
        /// Each word after `--json`, split at commas, in command-line order.
        pub json: Vec<String>,
        /// As after `--color`. Empty when the flag was not given.
        pub color: String,
        /// As after `--error-format`. Empty when the flag was not given. It chooses how each diagnostic's `rendered`
        /// text is made and nothing else: `Diagnostics` holds one JSON item for each diagnostic under every format.
        pub error_format: String,
        /// Each kind after `--emit`, split at commas, in command-line order; empty is rustc's default, `link`. A kind
        /// is a bare word (`metadata`, `dep-info`) or `<kind>=-`, which writes a text kind to standard output. Any
        /// other `<kind>=<path>` names a file of the host and is no value of this field.
        pub emit: Vec<String>,
        /// Each `FROM=TO` as after `--remap-path-prefix`, in command-line order. `FROM` is a path of the program's
        /// own view.
        pub remap_path_prefix: Vec<String>,
        /// Each word after `--remap-path-scope`, split at commas, in command-line order.
        pub remap_path_scope: Vec<String>,
    }
}

impl Options {
    /// The options' own rules: the environment's, and that no `--emit` kind names a file of the host.
    fn check(&self) -> Result<(), DecodeError> {
        environment_rule(&self.environment)?;

        let names_no_file = |kind: &String| kind.split_once('=').is_none_or(|(_, path)| path == "-");
        require(self.emit.iter().all(names_no_file), "an `--emit` kind is a bare word or `<kind>=-`, never a path")
    }
}

/// The rule of an environment list, which `Options` and `TokensRequest` share: every pair could be an entry of a
/// process environment, and the names ascend, so that one environment has one encoding.
pub fn environment_rule(environment: &[EnvironmentVariable]) -> Result<(), DecodeError> {
    let well_formed = environment.iter().all(EnvironmentVariable::well_formed);
    require(well_formed, "an environment name is not empty and has no `=` or NUL; a value has no NUL")?;

    let sorted = ascends(environment, |first, second| first.name.as_bytes() < second.name.as_bytes());
    require(sorted, "environment variables ascend by the bytes of the name, none twice")
}

plain_kind!(Options, "wasm_rustc.options.v1", Options::check);
