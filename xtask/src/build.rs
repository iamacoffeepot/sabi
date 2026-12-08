//! Deterministic builds for the WebAssembly compiler programs (`cargo xtask build`).

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use wasm_rustc_digest::Digest;

use crate::build_analyse;
use crate::build_sysroot;
use crate::build_web;
use crate::build_web_corpus;
use crate::command::workspace_root;
use crate::prepare;
use crate::upstreams::{self, Upstream};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildTarget {
    Sysroot,
    Emit,
    Link,
    Analyse,
    Web,
    WebCorpus,
    All,
}

impl BuildTarget {
    pub fn parse(word: Option<&str>) -> Result<Self, String> {
        match word {
            None | Some("all") => Ok(Self::All),
            Some("sysroot") => Ok(Self::Sysroot),
            Some("emit") => Ok(Self::Emit),
            Some("link") => Ok(Self::Link),
            Some("analyse") => Ok(Self::Analyse),
            Some("web") => Ok(Self::Web),
            Some("web-corpus") => Ok(Self::WebCorpus),
            Some(other) => Err(format!(
                "unknown build target `{other}` (expected sysroot, emit, link, analyse, web, web-corpus, or all)"
            )),
        }
    }
}

pub fn run(target: BuildTarget) -> Result<(), String> {
    let root = workspace_root()?;
    let pinned = upstreams::load(&root)?;
    let upstream_base = upstreams::upstream_root(&root);

    match target {
        BuildTarget::Sysroot => {
            build_sysroot::ensure(&root)?;
            Ok(())
        }
        BuildTarget::Emit => build_emit(&root, &upstream_base, &pinned),
        BuildTarget::Link => build_link(&root, &upstream_base, &pinned),
        BuildTarget::Analyse => build_analyse::build(&root, &upstream_base, &pinned),
        BuildTarget::Web => build_web::build(&root),
        BuildTarget::WebCorpus => {
            build_web_corpus::build(&root)?;
            Ok(())
        }
        BuildTarget::All => {
            build_sysroot::ensure(&root)?;
            build_emit(&root, &upstream_base, &pinned)?;
            build_link(&root, &upstream_base, &pinned)?;
            build_analyse::build(&root, &upstream_base, &pinned)
        }
    }
}

/// The WebAssembly features every program is compiled with beyond the target's defaults: simd128, so that the
/// compiler may vectorize (and hashbrown may probe a group of 16 tags with one vector compare). Integer lanes are
/// exact; float lanes are under the runner's NaN canonicalization. The unwinding sysroot analyse links
/// (`sysroot/unwind-seed/Cargo.toml`) states the same flag.
pub const PROGRAM_TARGET_FEATURES: &str = "-Ctarget-feature=+simd128";

fn build_emit(root: &Path, upstream_base: &Path, pinned: &BTreeMap<String, Upstream>) -> Result<(), String> {
    prepare::prepare_emit(root, upstream_base, pinned)?;
    let emit_dir = root.join("programs/emit");
    let target_dir = emit_dir.join("target");
    let rustflags = format!("{} {PROGRAM_TARGET_FEATURES}", deterministic_rustflags(root, &emit_dir, &target_dir)?);

    run_wasm_cargo(
        &emit_dir,
        &rustflags,
        &["build", "--release", "--target", "wasm32-wasip1", "-p", "wasm-rustc-emit"],
    )?;

    let built = target_dir.join("wasm32-wasip1/release/emit.wasm");
    stage_program(root, "emit", &built)
}

fn build_link(root: &Path, upstream_base: &Path, pinned: &BTreeMap<String, Upstream>) -> Result<(), String> {
    prepare::prepare_link(root, upstream_base, pinned)?;
    let link_dir = root.join("programs/link");
    let target_dir = link_dir.join("target");
    let rustflags = format!("{} {PROGRAM_TARGET_FEATURES}", deterministic_rustflags(root, &link_dir, &target_dir)?);

    run_wasm_cargo(
        &link_dir,
        &rustflags,
        &["build", "--release", "--target", "wasm32-wasip1", "-p", "wasm-rustc-link"],
    )?;

    let built = target_dir.join("wasm32-wasip1/release/link.wasm");
    stage_program(root, "link", &built)
}

pub fn stage_program(root: &Path, name: &str, built: &Path) -> Result<(), String> {
    let bytes = fs::read(built).map_err(|error| format!("cannot read {}: {error}", built.display()))?;
    let digest = Digest::of(&bytes);
    let out_dir = root.join("build/programs");
    fs::create_dir_all(&out_dir).map_err(|error| format!("cannot create {}: {error}", out_dir.display()))?;
    let dest = out_dir.join(format!("{name}.wasm"));
    fs::write(&dest, &bytes).map_err(|error| format!("cannot write {}: {error}", dest.display()))?;
    let _ =
        writeln!(io::stdout(), "built program={name} bytes={} digest={digest} path={}", bytes.len(), dest.display());
    Ok(())
}

fn run_wasm_cargo(cwd: &Path, rustflags: &str, args: &[&str]) -> Result<(), String> {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .current_dir(cwd)
        .env("CARGO_TARGET_WASM32_WASIP1_RUSTFLAGS", rustflags)
        .env("GIT_CEILING_DIRECTORIES", registry_git_ceiling()?)
        .args(args)
        .status()
        .map_err(|error| format!("failed to run cargo {}: {error}", args.join(" ")))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("cargo {} exited with status {status}", args.join(" ")))
    }
}

/// Computes `--remap-path-prefix` flags so compiled `.wasm` modules contain zero checkout or host paths.
pub fn deterministic_rustflags(root: &Path, workspace: &Path, target_dir: &Path) -> Result<String, String> {
    let sysroot = rustc_stdout(&["--print", "sysroot"])?;
    let verbose = rustc_stdout(&["-vV"])?;
    let commit = verbose
        .lines()
        .find_map(|line| line.strip_prefix("commit-hash: "))
        .ok_or_else(|| "rustc -vV output missing `commit-hash:` line".to_owned())?;

    let mut flags = vec![
        format!("--remap-path-prefix={}=/wasm-rustc", root.display()),
        format!("--remap-path-prefix={}=/wasm-rustc-build", target_dir.display()),
        format!("--remap-path-prefix={sysroot}/lib/rustlib/src/rust=/rustc/{commit}"),
    ];
    for dir in registry_source_dirs(workspace, &[])? {
        flags.push(format!("--remap-path-prefix={}=/registry", dir.display()));
    }

    Ok(flags.join(" "))
}

/// Unpacks every registry package `workspace` builds, then lists the registry source directories to remap.
///
/// The directories must be listed after cargo has unpacked the packages: on a fresh `CARGO_HOME` they do not
/// exist yet, no remap flag would name them, and the registry paths would reach the program's bytes.
pub fn registry_source_dirs(workspace: &Path, fetch_args: &[&str]) -> Result<Vec<PathBuf>, String> {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .current_dir(workspace)
        .arg("fetch")
        .args(fetch_args)
        .status()
        .map_err(|error| format!("failed to run cargo fetch in {}: {error}", workspace.display()))?;
    if !status.success() {
        return Err(format!("cargo fetch in {} exited with status {status}", workspace.display()));
    }

    let Some(cargo_home) = cargo_home_dir() else {
        return Ok(Vec::new());
    };
    let Ok(entries) = fs::read_dir(cargo_home.join("registry/src")) else {
        return Ok(Vec::new());
    };
    let mut dirs: Vec<PathBuf> =
        entries.filter_map(Result::ok).map(|entry| entry.path()).filter(|path| path.is_dir()).collect();
    dirs.sort();
    Ok(dirs)
}

/// The `GIT_CEILING_DIRECTORIES` a program build runs under: the registry sources, so a build script that asks git for
/// its commit (cranelift-codegen's does) never reads a repository that happens to enclose `CARGO_HOME`.
pub fn registry_git_ceiling() -> Result<PathBuf, String> {
    let home = cargo_home_dir().ok_or_else(|| "neither CARGO_HOME nor HOME is set".to_owned())?;
    Ok(home.join("registry/src"))
}

pub fn rustc_stdout(args: &[&str]) -> Result<String, String> {
    let rustc = env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let output = Command::new(rustc)
        .args(args)
        .output()
        .map_err(|error| format!("failed to run rustc {}: {error}", args.join(" ")))?;
    if !output.status.success() {
        return Err(format!("rustc {} failed with {}", args.join(" "), output.status));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

pub fn cargo_home_dir() -> Option<PathBuf> {
    if let Some(home) = env::var_os("CARGO_HOME") {
        return Some(PathBuf::from(home));
    }
    env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo"))
}
