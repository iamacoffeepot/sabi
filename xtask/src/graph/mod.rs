//! `cargo xtask graph`: translates a Cargo workspace into a pure, Cargo-free `sabi.build_graph.v1`
//! JSON file and optionally builds it in parallel through `sabi-pipe graph`.
//!
//! Core `sabi` crates (`contracts`, `store`, `run`, `pipe`, and the `.wasm` compiler programs)
//! stay Cargo-agnostic. This `xtask` subcommand queries `cargo build --unit-graph` and `cargo metadata`
//! without compiling target crates through Cargo, runs host `build.rs` scripts, builds reachable WASI
//! proc-macro programs, stages `OUT_DIR` files, and writes a self-contained build graph.

mod build_script;
mod cargo;
mod emit;
pub mod json;
mod proc_macro;
mod profile;

use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{self, Path, PathBuf};
use std::process::Command;
use std::str::FromStr;
use std::time::Instant;

use sabi_store::Store;

use crate::command::workspace_root;
use crate::toml_lite;
use crate::verify;
use cargo::{CargoGraph, GraphMode};
use profile::ProfileOverrides;

const DEFAULT_TARGET: &str = "wasm32-wasip1";

#[derive(Debug, PartialEq, Eq)]
pub struct GraphArgs {
    pub run_build: bool,
    pub mode: GraphMode,
    pub manifest_path: PathBuf,
    pub work_dir: PathBuf,
    pub programs: Option<PathBuf>,
    pub store: Option<PathBuf>,
    pub out_file: Option<PathBuf>,
    pub out_dir: Option<PathBuf>,
    pub log_dir: Option<PathBuf>,
    pub pipe_bin: Option<PathBuf>,
    pub rustc: Option<PathBuf>,
    pub toolchain: Option<String>,
    pub target: String,
    /// The optimization level, panic strategy and number of codegen units for every crate, in place of those of its
    /// Cargo profile.
    pub opt_level: Option<String>,
    pub panic: Option<String>,
    pub codegen_units: Option<u32>,
    /// `-C` and `-Z` flags given to every crate of the graph after the graph's own, each as its two words.
    pub crate_flags: Vec<String>,
    pub jobs: Option<usize>,
    pub fresh: bool,
    pub twice: bool,
    pub cargo_args: Vec<String>,
}

fn parse_positive<T: FromStr + PartialOrd + Default>(flag: &str, raw: &str) -> Result<T, String> {
    raw.parse::<T>()
        .ok()
        .filter(|value| *value > T::default())
        .ok_or_else(|| format!("{flag} takes a positive integer, not `{raw}`"))
}

impl GraphArgs {
    pub fn parse(words: &[String]) -> Result<Self, String> {
        let mut run_build = false;
        let mut mode = GraphMode::Build;
        let mut manifest_path = None;
        let mut work_dir = None;
        let mut programs = None;
        let mut store = None;
        let mut out_file = None;
        let mut out_dir = None;
        let mut log_dir = None;
        let mut pipe_bin = None;
        let mut rustc = None;
        let mut toolchain = None;
        let mut target = DEFAULT_TARGET.to_owned();
        let mut opt_level = None;
        let mut panic = None;
        let mut codegen_units = None;
        let mut crate_flags = Vec::new();
        let mut jobs = None;
        let mut fresh = false;
        let mut twice = false;
        let mut cargo_args = Vec::new();

        let mut iter = words.iter();
        while let Some(word) = iter.next() {
            let mut value = |flag: &str| iter.next().cloned().ok_or_else(|| format!("{flag} needs a value"));
            match word.as_str() {
                "--build" => run_build = true,
                "--manifest-path" => manifest_path = Some(PathBuf::from(value("--manifest-path")?)),
                "--work" => work_dir = Some(PathBuf::from(value("--work")?)),
                "--programs" => programs = Some(PathBuf::from(value("--programs")?)),
                "--store" => store = Some(PathBuf::from(value("--store")?)),
                "--out" => out_file = Some(PathBuf::from(value("--out")?)),
                "--out-dir" => out_dir = Some(PathBuf::from(value("--out-dir")?)),
                "--log-dir" => log_dir = Some(PathBuf::from(value("--log-dir")?)),
                "--pipe" => pipe_bin = Some(PathBuf::from(value("--pipe")?)),
                "--rustc" => rustc = Some(PathBuf::from(value("--rustc")?)),
                "--toolchain" => toolchain = Some(value("--toolchain")?),
                "--target" => target = value("--target")?,
                "--opt-level" => opt_level = Some(value("--opt-level")?),
                "--panic" => panic = Some(value("--panic")?),
                "--codegen-units" => {
                    codegen_units = Some(parse_positive("--codegen-units", &value("--codegen-units")?)?);
                }
                "-C" | "-Z" => crate_flags.extend([word.clone(), value(word)?]),
                "--jobs" | "-j" => jobs = Some(parse_positive("--jobs", &value(word)?)?),
                "--fresh" => fresh = true,
                "--twice" => twice = true,
                "--tests" => {
                    mode = GraphMode::Test;
                    cargo_args.push(word.clone());
                }
                "--test" => {
                    mode = GraphMode::Test;
                    cargo_args.push(word.clone());
                    cargo_args.push(value("--test")?);
                }
                "--no-default-features"
                | "--all-features"
                | "--locked"
                | "--offline"
                | "--frozen"
                | "--lib"
                | "--bins" => {
                    cargo_args.push(word.clone());
                }
                "-p" | "--package" | "--features" | "--bin" => {
                    cargo_args.push(word.clone());
                    cargo_args.push(value(word)?);
                }
                "--" => {
                    cargo_args.extend(iter.cloned());
                    break;
                }
                other => return Err(format!("unknown `graph` argument `{other}`")),
            }
        }

        Ok(Self {
            run_build,
            mode,
            manifest_path: manifest_path.ok_or("`graph` requires `--manifest-path FILE`")?,
            work_dir: work_dir.ok_or("`graph` requires `--work DIR`")?,
            programs,
            store,
            out_file,
            out_dir,
            log_dir,
            pipe_bin,
            rustc,
            toolchain,
            target,
            opt_level,
            panic,
            codegen_units,
            crate_flags,
            jobs,
            fresh,
            twice,
            cargo_args,
        })
    }
}

fn parse_libraries_from_programs(path: &Path) -> Result<Option<String>, String> {
    let text = fs::read_to_string(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    for line in text.lines() {
        if let Some(digest) = line.trim().strip_prefix("libraries=") {
            return Ok(Some(digest.to_owned()));
        }
    }
    Ok(None)
}

fn read_toolchain_channel(repo_root: &Path) -> Option<String> {
    let text = fs::read_to_string(repo_root.join("rust-toolchain.toml")).ok()?;
    let doc = toml_lite::parse(&text).ok()?;
    doc.get("toolchain")
        .and_then(|section| section.get("channel"))
        .and_then(toml_lite::Value::as_str)
        .map(ToOwned::to_owned)
}

fn find_pipe_binary(repo_root: &Path, explicit: Option<&Path>) -> PathBuf {
    if let Some(path) = explicit {
        return path.to_path_buf();
    }
    if let Some(env_path) = env::var_os("SABI_PIPE") {
        return PathBuf::from(env_path);
    }
    for profile in ["release", "fast", "debug"] {
        let candidate = repo_root.join("target").join(profile).join("sabi-pipe");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("sabi-pipe")
}

fn resolve_programs_path(repo_root: &Path, store_path: &Path, arguments: &GraphArgs) -> Result<PathBuf, String> {
    let candidate = if let Some(path) = &arguments.programs {
        path.clone()
    } else {
        let default_path = repo_root.join("build/verify").join(format!("programs-{}.txt", arguments.target));
        if default_path.is_file() {
            default_path
        } else {
            fs::create_dir_all(store_path)
                .map_err(|error| format!("cannot create {}: {error}", store_path.display()))?;
            verify::build_host_tools(repo_root)?;
            verify::prepare_programs_file(repo_root, store_path, &repo_root.join("build/verify"), &arguments.target)?
        }
    };
    fs::canonicalize(&candidate).map_err(|error| format!("cannot access {}: {error}", candidate.display()))
}

/// Says once that the profile's `lto` is not used: the Cranelift backend refuses `-C lto`, and the program it builds
/// does the same without it.
fn report_ignored_lto(graph: &CargoGraph, target: &str) {
    let asking = graph.units.iter().find(|unit| unit.is_built_for(target) && unit.profile.asks_for_lto());
    if let Some(unit) = asking {
        let _ = writeln!(io::stdout(), "ignored profile-setting=lto value={}", unit.profile.lto);
    }
}

pub fn run(arguments: &GraphArgs) -> Result<(), String> {
    let repo_root = workspace_root()?;
    fs::create_dir_all(&arguments.work_dir)
        .map_err(|error| format!("cannot create {}: {error}", arguments.work_dir.display()))?;
    let work_dir = fs::canonicalize(&arguments.work_dir).unwrap_or_else(|_| arguments.work_dir.clone());
    let manifest_path = fs::canonicalize(&arguments.manifest_path)
        .map_err(|error| format!("cannot access {}: {error}", arguments.manifest_path.display()))?;

    let store_path = arguments
        .store
        .clone()
        .or_else(|| env::var_os("SABI_STORE").map(PathBuf::from))
        .unwrap_or_else(|| repo_root.join("build/store"));
    let programs_path = resolve_programs_path(&repo_root, &store_path, arguments)?;
    let store = Store::at(&store_path);
    let sysroot_libraries = parse_libraries_from_programs(&programs_path)?;
    let toolchain = arguments.toolchain.clone().or_else(|| read_toolchain_channel(&repo_root));

    let started = Instant::now();
    let host = cargo::inspect_host_rustc(arguments.rustc.as_deref(), &arguments.target)?;
    let cargo_graph =
        cargo::load_cargo_graph(&host, &manifest_path, &arguments.target, arguments.mode, &arguments.cargo_args)?;
    let graph_millis = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let _ = writeln!(io::stdout(), "cargo-graph units={} wall_millis={graph_millis}", cargo_graph.units.len());

    let bs_results = build_script::run_needed_build_scripts(
        &cargo_graph,
        &host,
        &arguments.target,
        arguments.opt_level.as_deref(),
        &work_dir,
    )?;

    let pm_results = proc_macro::build_proc_macros(
        &cargo_graph,
        &work_dir,
        &repo_root,
        &programs_path,
        &store,
        toolchain.as_deref(),
    )?;

    // The graph names each output file, and `sabi-pipe` reads a relative name from the graph's own folder.
    let out_dir = arguments.out_dir.clone().unwrap_or_else(|| work_dir.join("out"));
    let out_dir = path::absolute(&out_dir).map_err(|error| format!("cannot resolve {}: {error}", out_dir.display()))?;
    report_ignored_lto(&cargo_graph, &arguments.target);
    let emit_opts = emit::EmitOptions {
        target: &arguments.target,
        profile: ProfileOverrides {
            opt_level: arguments.opt_level.as_deref(),
            panic: arguments.panic.as_deref(),
            codegen_units: arguments.codegen_units,
        },
        crate_flags: &arguments.crate_flags,
        sysroot_libraries: sysroot_libraries.as_deref(),
        work_dir: &work_dir,
        out_dir: Some(&out_dir),
    };
    let (graph_json, crate_count) = emit::build_graph_json(&cargo_graph, &host, &bs_results, &pm_results, &emit_opts)?;

    let graph_file = arguments.out_file.clone().unwrap_or_else(|| work_dir.join("build-graph.json"));
    if let Some(parent) = graph_file.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    fs::write(&graph_file, graph_json.to_pretty_string())
        .map_err(|error| format!("cannot write {}: {error}", graph_file.display()))?;
    let _ = writeln!(
        io::stdout(),
        "wrote-graph path={} crates={crate_count} proc_macros={}",
        graph_file.display(),
        pm_results.len()
    );

    if !arguments.run_build {
        return Ok(());
    }

    let pipe_bin = find_pipe_binary(&repo_root, arguments.pipe_bin.as_deref());
    let mut cmd = Command::new(&pipe_bin);
    cmd.arg("graph")
        .arg("--graph")
        .arg(&graph_file)
        .arg("--programs")
        .arg(&programs_path)
        .arg("--store")
        .arg(store.root())
        .arg("--out-dir")
        .arg(&out_dir);
    if let Some(jobs) = arguments.jobs {
        cmd.args(["--jobs", &jobs.to_string()]);
    }
    if arguments.fresh {
        cmd.arg("--fresh");
    }
    if arguments.twice {
        cmd.arg("--twice");
    }
    if let Some(log_dir) = &arguments.log_dir {
        cmd.arg("--log-dir").arg(log_dir);
    }

    let status = cmd.status().map_err(|error| format!("failed to run {}: {error}", pipe_bin.display()))?;
    if !status.success() {
        return Err(format!("sabi-pipe graph exited with {status}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{GraphArgs, GraphMode};

    /// Catches a `-C` or `-Z` flag for the crates being dropped, reordered or handed to cargo: a build that asked
    /// for a pass off would then compile every crate with it on.
    #[test]
    fn crate_flags_are_kept_in_order_as_two_words_each() {
        let words = [
            "--manifest-path",
            "Cargo.toml",
            "-C",
            "llvm-args=emit.inline=off",
            "--work",
            "out",
            "-Z",
            "inline-mir=no",
        ];
        let arguments = GraphArgs::parse(&words.map(str::to_owned)).expect("a graph command line");

        assert_eq!(arguments.crate_flags, ["-C", "llvm-args=emit.inline=off", "-Z", "inline-mir=no"]);
        assert_eq!(arguments.cargo_args, Vec::<String>::new());
        assert_eq!(arguments.mode, GraphMode::Build);
    }

    #[test]
    fn tests_and_single_test_flags_enable_test_mode() {
        let all = GraphArgs::parse(
            &["--manifest-path", "Cargo.toml", "--work", "out", "--tests", "--lib", "-p", "demo"].map(str::to_owned),
        )
        .expect("parse --tests");
        assert_eq!(all.mode, GraphMode::Test);
        assert_eq!(all.cargo_args, ["--tests", "--lib", "-p", "demo"]);

        let one = GraphArgs::parse(
            &["--manifest-path", "Cargo.toml", "--work", "out", "--test", "integration"].map(str::to_owned),
        )
        .expect("parse --test NAME");
        assert_eq!(one.mode, GraphMode::Test);
        assert_eq!(one.cargo_args, ["--test", "integration"]);
    }
}
