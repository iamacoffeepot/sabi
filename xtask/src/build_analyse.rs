//! Builds `analyse.wasm` inside `factory/` with deterministic paths and unwinding sysroot.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::build::{rustc_stdout, stage_program};
use crate::build_sysroot;
use crate::prepare_rust;
use crate::upstreams::Upstream;

/// Linear-memory stack given to `analyse.wasm` (64 MiB).
const COMPILER_STACK_BYTES: usize = 64 * 1024 * 1024;

/// Codegen workaround for LLVM WebAssembly loop-after-catch miscompilation.
const MODULE_CODEGEN_FLAG: &str = "-Cllvm-args=-phi-elim-split-all-critical-edges";

/// Fixed codegen unit count so builds and codegen checks compile identical units.
const MODULE_CODEGEN_UNITS: u32 = 16;

pub fn build(root: &Path, upstream_base: &Path, pinned: &BTreeMap<String, Upstream>) -> Result<(), String> {
    let unwind_sysroot = build_sysroot::ensure(root)?;
    prepare_rust::ensure(root, upstream_base, pinned)?;

    let verbose = rustc_stdout(&["-vV"])?;
    let release = field(&verbose, "release")?;
    let commit = field(&verbose, "commit-hash")?;
    let date = field(&verbose, "commit-date")?;
    let version_line = rustc_stdout(&["-V"])?;
    let cfg_version = version_line.strip_prefix("rustc ").unwrap_or(&version_line);
    let channel = if release.ends_with("-nightly") {
        "nightly"
    } else if release.ends_with("-dev") {
        "dev"
    } else if release.contains("-beta") {
        "beta"
    } else {
        "stable"
    };

    let factory_dir = root.join("factory");
    let target_dir = factory_dir.join("target");
    let mut rustflags = vec![
        format!("--sysroot={}", unwind_sysroot.display()),
        "-Cpanic=unwind".to_owned(),
        format!("-Clink-arg=-zstack-size={COMPILER_STACK_BYTES}"),
        MODULE_CODEGEN_FLAG.to_owned(),
        format!("-Ccodegen-units={MODULE_CODEGEN_UNITS}"),
        "-Cmetadata=wasm-rustc-1".to_owned(),
        format!("--remap-path-prefix=rust/=/rustc-dev/{commit}/"),
        format!("--remap-path-prefix={}=/wasm-rustc", root.display()),
        format!("--remap-path-prefix={}=/wasm-rustc-build", target_dir.display()),
        format!("--remap-path-prefix={}/lib/rustlib/src/rust=/rustc/{commit}", unwind_sysroot.display()),
    ];

    if let Some(cargo_home) = cargo_home_dir() {
        let registry_src = cargo_home.join("registry/src");
        if let Ok(entries) = fs::read_dir(&registry_src) {
            let mut dirs: Vec<PathBuf> =
                entries.filter_map(Result::ok).map(|entry| entry.path()).filter(|path| path.is_dir()).collect();
            dirs.sort();
            for dir in dirs {
                rustflags.push(format!("--remap-path-prefix={}/=", dir.display()));
            }
        }
    }

    // Remap patched crates back to `<name>-<version>` after `rust/` so they match crates.io paths.
    for key in ["rustc-hash", "hashbrown", "hashbrown-0-16"] {
        if let Some(Upstream::Crate(entry)) = pinned.get(key) {
            rustflags
                .push(format!("--remap-path-prefix=rust/patched-crates/{key}={}-{}", entry.package, entry.version));
        }
    }

    let _ = writeln!(io::stdout(), "==> building analyse.wasm (rustc {release}, wasm32-wasip1)");
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .current_dir(&factory_dir)
        .env("RUSTC_BOOTSTRAP", "1")
        .env("CFG_RELEASE", release)
        .env("CFG_RELEASE_CHANNEL", channel)
        .env("CFG_VERSION", cfg_version)
        .env("CFG_VER_HASH", commit)
        .env("CFG_VER_DATE", date)
        .env("CFG_VIRTUAL_RUST_SOURCE_BASE_DIR", format!("/rustc/{commit}"))
        .env("CFG_VIRTUAL_RUSTC_DEV_SOURCE_BASE_DIR", format!("/rustc-dev/{commit}"))
        .env("CFG_COMPILER_HOST_TRIPLE", "wasm32-wasip1")
        .env("CARGO_TARGET_DIR", &target_dir)
        .env("CARGO_TARGET_WASM32_WASIP1_RUSTFLAGS", rustflags.join(" "))
        .env("RUSTC_WRAPPER", factory_dir.join("rustc-any-directory"))
        .env("RP_FACTORY_REPOSITORY", root)
        .args([
            "build",
            "--locked",
            "--release",
            "--target",
            "wasm32-wasip1",
            "-p",
            "wasm-rustc-analyse-driver",
            "--bin",
            "analyse",
        ])
        .status()
        .map_err(|error| format!("failed to run factory cargo build: {error}"))?;

    if !status.success() {
        return Err(format!("factory cargo build exited with status {status}"));
    }

    let built = target_dir.join("wasm32-wasip1/release/analyse.wasm");
    stage_program(root, "analyse", &built)
}

fn field<'a>(verbose: &'a str, key: &str) -> Result<&'a str, String> {
    let prefix = format!("{key}: ");
    verbose
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .ok_or_else(|| format!("rustc -vV missing `{key}:` line"))
}

fn cargo_home_dir() -> Option<PathBuf> {
    if let Some(home) = env::var_os("CARGO_HOME") {
        return Some(PathBuf::from(home));
    }
    env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo"))
}
