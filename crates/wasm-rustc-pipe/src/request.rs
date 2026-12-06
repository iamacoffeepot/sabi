//! Turns a command line in rustc's own vocabulary into the `Options` artifact of a crate.

use wasm_rustc_contracts::{EnvironmentVariable, LinkOutput, LintFlag, LintLevel, Options, UnstableFeatures};

fn lint_level(word: &str) -> Option<LintLevel> {
    match word {
        "allow" | "-A" | "--allow" => Some(LintLevel::Allow),
        "expect" => Some(LintLevel::Expect),
        "warn" | "-W" | "--warn" => Some(LintLevel::Warn),
        "force-warn" | "--force-warn" => Some(LintLevel::ForceWarn),
        "deny" | "-D" | "--deny" => Some(LintLevel::Deny),
        "forbid" | "-F" | "--forbid" => Some(LintLevel::Forbid),
        _ => None,
    }
}

/// Reads rustc flags into `Options`. A flag `Options` has no field for is refused, never dropped: a
/// dropped flag would compile a different crate than native rustc was asked for. `unstable_features`
/// is not a flag of rustc's (natively it is `RUSTC_BOOTSTRAP=1` in the environment), so it is given apart.
pub fn options_from_flags(flags: &[String], unstable_features: UnstableFeatures) -> Result<Options, String> {
    let mut options = Options {
        crate_name: String::new(),
        crate_types: Vec::new(),
        edition: "2015".to_string(),
        target: String::new(),
        cfgs: Vec::new(),
        check_cfgs: Vec::new(),
        lints: Vec::new(),
        cap_lints: None,
        codegen: Vec::new(),
        unstable: Vec::new(),
        unstable_features,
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
    let mut words = flags.iter();
    while let Some(flag) = words.next() {
        let (name, attached) = match flag.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_string())),
            // `-lz` is `-l z`; no other short flag is read attached.
            _ if flag.len() > 2 && flag.starts_with("-l") => ("-l", Some(flag[2..].to_string())),
            _ => (flag.as_str(), None),
        };
        let mut value =
            || attached.clone().or_else(|| words.next().cloned()).ok_or_else(|| format!("{name} needs a value"));
        match name {
            "--crate-name" => options.crate_name = value()?,
            "--crate-type" => options.crate_types.push(value()?),
            "--edition" => options.edition = value()?,
            "--target" => options.target = value()?,
            "--cfg" => options.cfgs.push(value()?),
            "--check-cfg" => options.check_cfgs.push(value()?),
            "-C" | "--codegen" => options.codegen.push(value()?),
            "-Z" => options.unstable.push(value()?),
            "-l" => options.native_libraries.push(value()?),
            "--print" => options.prints.push(value()?),
            "--explain" => options.explain = Some(value()?),
            "--version" | "-V" => options.version = true,
            "--verbose" | "-v" => options.verbose = true,
            "--help" | "-h" => options.help = true,
            "--test" => options.test = true,
            "--diagnostic-width" => {
                let word = value()?;
                let width = word.parse().map_err(|_| format!("--diagnostic-width takes a width, not `{word}`"))?;
                options.diagnostic_width = Some(width);
            }
            "--json" => options.json.extend(words_of(&value()?)),
            "--color" => options.color = value()?,
            "--error-format" => options.error_format = value()?,
            "--emit" => {
                for kind in words_of(&value()?) {
                    let names_a_host_file = kind.split_once('=').is_some_and(|(_, path)| path != "-");
                    if names_a_host_file {
                        return Err(format!(
                            "`--emit {kind}` names a host file; a program writes `<kind>` or `<kind>=-`"
                        ));
                    }
                    if let Some(refusal) = unwritten_kind(&kind) {
                        return Err(refusal);
                    }
                    options.emit.push(kind);
                }
            }
            "--remap-path-prefix" => options.remap_path_prefix.push(value()?),
            "--remap-path-scope" => options.remap_path_scope.extend(words_of(&value()?)),
            "--cap-lints" => {
                let word = value()?;
                options.cap_lints = Some(lint_level(&word).ok_or_else(|| format!("`{word}` is not a lint level"))?);
            }
            "-A" | "--allow" | "-W" | "--warn" | "--force-warn" | "-D" | "--deny" | "-F" | "--forbid" => {
                let level = lint_level(name).ok_or_else(|| format!("`{name}` is not a lint flag"))?;
                options.lints.push(LintFlag { level, name: value()? });
            }
            _ => return Err(format!("`{flag}` is a rustc flag that wasm_rustc.options.v1 has no field for")),
        }
    }
    // A flag that makes rustc print and stop needs no crate: `rustc --version` names none.
    let stops_early = options.version || options.help || options.explain.is_some() || !options.prints.is_empty();
    // No `--crate-type` is needed: analyse resolves the types as rustc does (the flag, else
    // `#![crate_type]`, else `bin`) and says them in its result, which `crate_end` reads.
    let names_a_crate = !options.crate_name.is_empty() && !options.target.is_empty();
    if !names_a_crate && !stops_early {
        return Err("--crate-name and --target are required".to_string());
    }
    Ok(options)
}

/// The refusal of an `--emit` kind no program writes: the pipeline's code generator is Cranelift, and its objects
/// are its only form of the code, so it has no assembly and no LLVM form to give. Native rustc writes a file for
/// each of these; dropping the kind would end the crate without the file it asked for and without an error.
fn unwritten_kind(kind: &str) -> Option<String> {
    let bare = kind.split_once('=').map_or(kind, |(bare, _)| bare);
    let form = match bare {
        "asm" => "assembly",
        "llvm-ir" => "LLVM IR",
        "llvm-bc" => "LLVM bitcode",
        "thin-link-bitcode" => "ThinLTO link bitcode",
        _ => return None,
    };
    Some(format!("`--emit {kind}`: the pipeline writes no {form}; its code is Cranelift's objects (`--emit obj`)"))
}

/// The words of a flag that takes a comma-separated list (`--emit`, `--json`, `--remap-path-scope`), in order.
fn words_of(value: &str) -> Vec<String> {
    value.split(',').map(str::to_string).collect()
}

/// The compile-time environment from `NAME=VALUE` pairs (`wasm-rustc-pipe --env`), in the order `Options` wants:
/// ascending by the bytes of the name, no name twice. `RUSTC_BOOTSTRAP` is not a name of the list
/// (`contracts/README.md`): unstable features are allowed by `--allow-unstable-features`.
pub fn environment_from(pairs: &[String]) -> Result<Vec<EnvironmentVariable>, String> {
    let mut variables = Vec::new();
    for pair in pairs {
        let (name, value) = pair
            .split_once('=')
            .filter(|(name, _)| !name.is_empty())
            .ok_or_else(|| format!("--env takes NAME=VALUE, not `{pair}`"))?;
        if name == "RUSTC_BOOTSTRAP" {
            return Err(
                "--env RUSTC_BOOTSTRAP: unstable features are allowed with --allow-unstable-features".to_string()
            );
        }
        if pair.contains('\0') {
            return Err(format!("--env {name}: a NUL byte cannot be in a name or a value"));
        }
        variables.push(EnvironmentVariable { name: name.to_string(), value: value.to_string() });
    }
    variables.sort_by(|left, right| left.name.as_bytes().cmp(right.name.as_bytes()));
    if let Some(pair) = variables.windows(2).find(|pair| pair[0].name == pair[1].name) {
        return Err(format!("--env {}: the name is given twice", pair[0].name));
    }
    Ok(variables)
}

/// What becomes of a crate once analyse has compiled it. Native rustc decides it from `--emit` and the crate's
/// types; the pipeline must decide the same, or a crate ends in a link error native rustc never prints, or in a
/// file native rustc never writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrateEnd {
    /// No kind `--emit` asked for is made of code (`metadata`, `dep-info`, `mir`): analyse wrote no units, and
    /// the crate ends with it.
    Analysis,
    /// A library checked: `lib` or `rlib`, `--emit` with `metadata` and no kind made of code (what `cargo check`
    /// passes for a dependency). Analyse wrote no units; the crate's metadata alone is packed for other crates to be
    /// checked against, as native rustc writes the `.rmeta` file and no `.rlib` (`LibraryCode::Metadata`).
    Metadata,
    /// `bin` (a command) or `cdylib` (a module with exports and no entry point): link runs.
    Module(LinkOutput),
    /// `lib` or `rlib` and nothing that is linked: the crate is packed for other crates, and link never
    /// runs (native rustc writes an `.rlib` and calls no linker).
    Library,
    /// Every unit is emitted and nothing follows. `--emit` asks for code and not for `link` (`obj`, beside
    /// `metadata` or not): native rustc then writes the objects and no crate file, of any type. Or the crate has
    /// no type the pipeline has a rule for (`proc-macro`, `dylib`, `staticlib`): on the guest target native rustc
    /// drops such a type with a warning and writes nothing; a macro crate becomes a macro program by team macro's
    /// build, not by this link.
    Objects,
}

/// The rule, from the `--emit` kinds (`Options.emit`) and the crate types analyse resolved
/// (`AnalyseOutcome::Compiled.crate_types`: `--crate-type` on the command line overrides every `#![crate_type]`
/// attribute, and with neither the crate is a `bin`).
///
/// `--emit` first, as native rustc reads it (`rustc_session/src/config.rs`, `OutputTypes::should_codegen` and
/// `should_link`): only `link` is linked, and an empty list is rustc's default, `link`. Code is made for `link`,
/// `obj` and the kinds `options_from_flags` refuses; `mir` is written by analyse and needs no units here,
/// though native rustc also generates code for it and drops it. Without `link` no crate type is linked or packed:
/// native rustc writes an `.rlib`, an `.a` and a module only under `should_link` (`rustc_codegen_ssa/src/back/
/// link.rs`, `link_binary`).
///
/// Then the types: a crate of several is the first of these it has: a `bin`, a `cdylib`, a library. So a crate
/// that is both `rlib` and `cdylib` is linked and not packed; no program of ours needs both yet.
///
/// A library asked for `metadata` and no code is packed with its metadata alone: native rustc writes its `.rmeta`
/// (`rustc_interface/src/passes.rs`, `encode_and_write_metadata`, under `OutputType::Metadata`), which a later crate
/// may be checked against. A library asked for `metadata` beside `obj` is not packed yet (see `CrateEnd::Objects`).
pub fn crate_end(crate_types: &[String], emit: &[String]) -> CrateEnd {
    let kinds: Vec<&str> =
        emit.iter().map(|kind| kind.split_once('=').map_or(kind.as_str(), |(bare, _)| bare)).collect();
    let made_of_code =
        |kind: &&str| matches!(*kind, "link" | "obj" | "asm" | "llvm-ir" | "llvm-bc" | "thin-link-bitcode");
    let links = kinds.is_empty() || kinds.contains(&"link");
    let codes = links || kinds.iter().any(made_of_code);
    let has = |name: &str| crate_types.iter().any(|crate_type| crate_type == name);
    let library = has("lib") || has("rlib");
    let metadata = kinds.contains(&"metadata");
    if !codes && library && metadata {
        CrateEnd::Metadata
    } else if !codes {
        CrateEnd::Analysis
    } else if !links {
        CrateEnd::Objects
    } else if has("bin") {
        CrateEnd::Module(LinkOutput::Command)
    } else if has("cdylib") {
        CrateEnd::Module(LinkOutput::Component)
    } else if library {
        CrateEnd::Library
    } else {
        CrateEnd::Objects
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::*;

    fn flags(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_string).collect()
    }

    /// Catches a flag order being lost (order matters to rustc for -C, --cfg and lints) and the
    /// `--flag=value` spelling being read differently from `--flag value`.
    #[test]
    fn flags_keep_their_order_and_both_spellings() {
        let text = "--crate-name demo --crate-type=cdylib --edition 2024 --target wasm32-unknown-unknown \
                    -C panic=abort -C opt-level=2 --check-cfg cfg(rp_break) --cfg=rp_break -D warnings -A dead_code";
        let options = options_from_flags(&flags(text), UnstableFeatures::Stable).unwrap();
        assert_eq!(options.codegen, ["panic=abort", "opt-level=2"]);
        assert_eq!(options.crate_types, ["cdylib"]);
        assert_eq!(options.cfgs, ["rp_break"]);
        assert_eq!(options.check_cfgs, ["cfg(rp_break)"]);
        assert_eq!(options.edition, "2024");
        let lints: Vec<(LintLevel, &str)> = options.lints.iter().map(|lint| (lint.level, lint.name.as_str())).collect();
        assert_eq!(lints, [(LintLevel::Deny, "warnings"), (LintLevel::Allow, "dead_code")]);
    }

    /// Catches a revision 4 flag being dropped, split wrongly at its commas, or read differently in its
    /// `--flag=value` spelling, and `--emit` letting a host path through.
    #[test]
    fn revision_four_flags_are_carried() {
        let text = "--crate-name demo --target wasm32-unknown-unknown --test --diagnostic-width=80 \
                    --json diagnostic-short,artifacts --json=future-incompat --color never --error-format=short \
                    --emit=metadata,dep-info=- --emit mir --remap-path-prefix=/src=/home --remap-path-scope diagnostics,macro";
        let options = options_from_flags(&flags(text), UnstableFeatures::Stable).unwrap();
        assert!(options.test);
        assert_eq!(options.diagnostic_width, Some(80));
        assert_eq!(options.json, ["diagnostic-short", "artifacts", "future-incompat"]);
        assert_eq!((options.color.as_str(), options.error_format.as_str()), ("never", "short"));
        assert_eq!(options.emit, ["metadata", "dep-info=-", "mir"]);
        assert_eq!(options.remap_path_prefix, ["/src=/home"]);
        assert_eq!(options.remap_path_scope, ["diagnostics", "macro"]);
        assert_eq!(crate_end(&["bin".to_string()], &options.emit), CrateEnd::Analysis);

        let host_file = "--crate-name demo --target wasm32-unknown-unknown --emit dep-info=/tmp/demo.d";
        assert!(options_from_flags(&flags(host_file), UnstableFeatures::Stable).is_err());
        let width = "--crate-name demo --target wasm32-unknown-unknown --diagnostic-width wide";
        assert!(options_from_flags(&flags(width), UnstableFeatures::Stable).is_err());
    }

    /// Catches a kind no program writes being passed on: analyse would end the crate `stopped`, with no file and
    /// no error, where native rustc writes the file. A kind the pipeline does write must still pass.
    #[test]
    fn a_kind_no_program_writes_is_refused_by_name() {
        for kind in ["asm", "llvm-ir", "llvm-bc", "thin-link-bitcode", "llvm-ir=-"] {
            let text = format!("--crate-name demo --target wasm32-unknown-unknown --emit=metadata,{kind}");
            let refusal = options_from_flags(&flags(&text), UnstableFeatures::Stable).unwrap_err();
            assert!(refusal.contains(&format!("`--emit {kind}`")), "{refusal}");
        }

        let written = "--crate-name demo --target wasm32-unknown-unknown --emit=link,obj,metadata,dep-info,mir";
        assert!(options_from_flags(&flags(written), UnstableFeatures::Stable).is_ok());
    }

    /// Catches a flag with no field in `Options` being dropped in silence, a crate with no target being
    /// accepted, and `--crate-type` being demanded again (a crate typed by `#![crate_type]` needs none).
    #[test]
    fn an_unknown_flag_is_refused() {
        let text = "--crate-name demo --crate-type lib --target wasm32-unknown-unknown --out-dir a";
        assert!(options_from_flags(&flags(text), UnstableFeatures::Stable).is_err());
        assert!(options_from_flags(&flags("--crate-name demo --crate-type lib"), UnstableFeatures::Stable).is_err());
        let typed_in_source =
            options_from_flags(&flags("--crate-name demo --target wasm32-unknown-unknown"), UnstableFeatures::Stable);
        assert!(typed_in_source.is_ok_and(|options| options.crate_types.is_empty()));
    }

    /// Catches `-lz` being refused or read as another flag, the order of the names being lost (it is
    /// link order), and a printing flag still demanding a crate (`rustc --version` names none).
    #[test]
    fn named_libraries_keep_their_order_and_printing_flags_need_no_crate() {
        let options = options_from_flags(
            &flags("--crate-name demo --crate-type cdylib --target wasm32-unknown-unknown -l static=b -la -l c"),
            UnstableFeatures::Stable,
        )
        .expect("flags Options can carry");
        assert_eq!(options.native_libraries, ["static=b", "a", "c"]);

        let stops =
            options_from_flags(&flags("--version --verbose"), UnstableFeatures::Stable).expect("no crate is needed");
        assert!(stops.version && stops.verbose && stops.crate_name.is_empty());
        assert!(options_from_flags(&flags("--verbose"), UnstableFeatures::Stable).is_err());
    }

    /// Catches the list reaching `Options` in command-line order (the kind wants it sorted, and analyse
    /// refuses another order), a value with `=` being cut, and the two names the list may not hold.
    #[test]
    fn the_environment_is_sorted_and_refuses_what_options_cannot_hold() {
        let variables = environment_from(&flags("ZED=1 ALPHA=a=b EMPTY=")).expect("three variables");
        let read: Vec<(&str, &str)> =
            variables.iter().map(|variable| (variable.name.as_str(), variable.value.as_str())).collect();
        assert_eq!(read, [("ALPHA", "a=b"), ("EMPTY", ""), ("ZED", "1")]);
        assert!(environment_from(&flags("A=1 A=2")).is_err());
        assert!(environment_from(&flags("RUSTC_BOOTSTRAP=1")).is_err());
        assert!(environment_from(&flags("=value")).is_err());
    }

    fn end_of(crate_types: &[&str], emit: &str) -> CrateEnd {
        let crate_types: Vec<String> = crate_types.iter().map(ToString::to_string).collect();
        let emit: Vec<String> = emit.split(',').filter(|kind| !kind.is_empty()).map(str::to_string).collect();
        crate_end(&crate_types, &emit)
    }

    /// The `--emit` lists that take a crate to its types' end: rustc's default (none) and every list with `link`.
    const LINKING: [&str; 5] = ["", "link", "link,metadata", "dep-info,metadata,link", "obj,link"];

    /// The lists that ask for code and not for `link`: what `cargo rustc -- --emit=obj` and a check that also
    /// wants objects pass.
    const OBJECTS: [&str; 4] = ["obj", "obj,metadata", "metadata,obj", "obj,dep-info"];

    /// The lists with no kind made of code: a check (`metadata`, what `cargo check` passes) and the front's files,
    /// each with whether native rustc writes a library's `.rmeta` for it.
    const NO_CODE: [(&str, bool); 6] = [
        ("metadata", true),
        ("metadata,dep-info", true),
        ("dep-info,metadata=-", true),
        ("dep-info", false),
        ("mir", false),
        ("dep-info,mir=-", false),
    ];

    /// The end of every crate type the guest target meets, under each list: the type's own end where `--emit` links,
    /// objects alone where it asks for code without `link`, analysis alone where it asks for no code, and a library's
    /// metadata packed alone where it asks for `metadata` and no code. Catches a checked library ending with nothing
    /// for a later crate to be checked against (`cargo check` of a crate with a dependency), and catches the
    /// decision falling back to the types alone (a `bin` under `--emit=obj,metadata` sent to link, which fails
    /// `_start` undefined where native rustc writes an object and calls no linker; a `lib` packed where native
    /// writes no `.rlib`), a library being sent to link as a final module (the link then fails with "the link asks
    /// for a `cdylib` but the crate was compiled with the crate types `rlib`"), and a type with no rule being
    /// linked as if it were a `cdylib`.
    #[test]
    fn each_crate_type_ends_as_its_emit_kinds_say() {
        let linked_ends = [
            (&["bin"][..], CrateEnd::Module(LinkOutput::Command)),
            (&["cdylib"], CrateEnd::Module(LinkOutput::Component)),
            (&["lib"], CrateEnd::Library),
            (&["rlib"], CrateEnd::Library),
            (&["lib", "rlib"], CrateEnd::Library),
            (&["rlib", "cdylib"], CrateEnd::Module(LinkOutput::Component)),
            (&["staticlib"], CrateEnd::Objects),
            (&["proc-macro"], CrateEnd::Objects),
            (&["dylib"], CrateEnd::Objects),
        ];
        for (crate_types, linked_end) in linked_ends {
            for emit in LINKING {
                assert_eq!(end_of(crate_types, emit), linked_end, "{crate_types:?} --emit={emit}");
            }
            for emit in OBJECTS {
                assert_eq!(end_of(crate_types, emit), CrateEnd::Objects, "{crate_types:?} --emit={emit}");
            }
            let library = crate_types.iter().any(|crate_type| matches!(*crate_type, "lib" | "rlib"));
            for (emit, writes_metadata) in NO_CODE {
                let no_code_end = if library && writes_metadata {
                    CrateEnd::Metadata
                } else {
                    CrateEnd::Analysis
                };
                assert_eq!(end_of(crate_types, emit), no_code_end, "{crate_types:?} --emit={emit}");
            }
        }
    }
}
