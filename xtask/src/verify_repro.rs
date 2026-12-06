//! The reproducibility gate (`cargo xtask verify repro [--full]`).
//!
//! The programs are content-addressed, so their bytes must not depend on where or in what state they were built.
//! The gate exports `HEAD` into two checkouts whose directory names differ in length and spelling, builds every
//! program in each, and fails when any program differs from the root's build or carries a host path. The second
//! checkout builds with a fresh `CARGO_HOME` whose registry sources are not unpacked yet, the state of a first
//! build on a new machine; it reads the caller's registry cache and index offline.

use std::env;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use wasm_rustc_digest::Digest;

use crate::build::cargo_home_dir;
use crate::upstreams;

/// The `CARGO_HOME` one checkout builds with.
enum Home {
    /// The caller's own, its registry sources already unpacked by the root's build.
    Inherited,
    /// A new home at this path: empty registry sources over the caller's cache and index, offline.
    Fresh(PathBuf),
}

struct Side {
    checkout: PathBuf,
    home: Home,
}

pub fn verify_repro(root: &Path, include_analyse: bool) -> Result<(), String> {
    let programs: &[&str] = if include_analyse {
        &["emit", "link", "analyse"]
    } else {
        &["emit", "link"]
    };
    let caller_home = cargo_home_dir().ok_or_else(|| "neither CARGO_HOME nor HOME is set".to_owned())?;

    let work = root.join("build/verify/repro");
    if work.exists() {
        fs::remove_dir_all(&work).map_err(|error| format!("cannot clean {}: {error}", work.display()))?;
    }
    let sides = [
        Side { checkout: work.join("one/wasm-rustc"), home: Home::Inherited },
        Side { checkout: work.join("two/a-second-checkout-named-longer"), home: Home::Fresh(work.join("cargo-home")) },
    ];
    let mut host_paths = vec![root.display().to_string(), caller_home.display().to_string()];
    for side in &sides {
        host_paths.push(side.checkout.display().to_string());
        if let Home::Fresh(home) = &side.home {
            host_paths.push(home.display().to_string());
        }
    }

    let mut baseline = Vec::new();
    for name in programs {
        let path = root.join("build/programs").join(format!("{name}.wasm"));
        if !path.is_file() {
            return Err(format!("missing {} (run `cargo xtask build {name}` first)", path.display()));
        }
        let bytes = read(&path)?;
        refuse_host_paths(&path, &bytes, &host_paths)?;
        baseline.push((*name, Digest::of(&bytes)));
    }

    for side in &sides {
        export_head(root, &side.checkout)?;
        if let Home::Fresh(home) = &side.home {
            fresh_home(&caller_home, home)?;
        }
        for (name, expected) in &baseline {
            let _ = writeln!(io::stdout(), "==> rebuilding {name}.wasm in {}", side.checkout.display());
            build_program(root, side, name)?;

            let rebuilt_path = side.checkout.join("build/programs").join(format!("{name}.wasm"));
            let rebuilt_bytes = read(&rebuilt_path)?;
            refuse_host_paths(&rebuilt_path, &rebuilt_bytes, &host_paths)?;
            let actual = Digest::of(&rebuilt_bytes);
            let matches = actual == *expected;
            let checkout = side.checkout.display();
            let _ = writeln!(
                io::stdout(),
                "repro program={name} matches={matches} expected={expected} actual={actual} checkout={checkout}"
            );
            if !matches {
                return Err(format!(
                    "reproducibility failed for {name}.wasm in {checkout}: expected {expected}, got {actual}"
                ));
            }
        }
    }

    let _ = fs::remove_dir_all(&work);
    Ok(())
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))
}

/// Fails when a program's bytes contain any of the host paths a build could leak.
fn refuse_host_paths(path: &Path, bytes: &[u8], host_paths: &[String]) -> Result<(), String> {
    let leaked = host_paths.iter().find(|host_path| contains(bytes, host_path.as_bytes()));
    leaked.map_or(Ok(()), |host_path| Err(format!("{} contains the host path {host_path}", path.display())))
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

fn export_head(root: &Path, dest: &Path) -> Result<(), String> {
    fs::create_dir_all(dest).map_err(|error| format!("cannot create {}: {error}", dest.display()))?;
    let _ = writeln!(io::stdout(), "==> exporting a clean checkout to {}", dest.display());
    let archive_out = Command::new("git")
        .current_dir(root)
        .args(["archive", "HEAD"])
        .output()
        .map_err(|error| format!("git archive HEAD failed: {error}"))?;
    if !archive_out.status.success() {
        return Err(format!("git archive HEAD exited with {}", archive_out.status));
    }

    let mut tar = Command::new("tar")
        .args(["-x", "-C"])
        .arg(dest)
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|error| format!("tar extract failed: {error}"))?;
    if let Some(mut stdin) = tar.stdin.take() {
        stdin.write_all(&archive_out.stdout).map_err(|error| format!("writing archive to tar failed: {error}"))?;
    }
    let tar_status = tar.wait().map_err(|error| format!("waiting for tar failed: {error}"))?;
    if !tar_status.success() {
        return Err(format!("tar extract exited with {tar_status}"));
    }
    Ok(())
}

/// Makes a `CARGO_HOME` with no unpacked registry sources whose registry cache and index are the caller's.
fn fresh_home(caller_home: &Path, home: &Path) -> Result<(), String> {
    let registry = home.join("registry");
    fs::create_dir_all(&registry).map_err(|error| format!("cannot create {}: {error}", registry.display()))?;
    for part in ["cache", "index"] {
        let target = caller_home.join("registry").join(part);
        symlink(&target, registry.join(part))
            .map_err(|error| format!("cannot link {} into {}: {error}", target.display(), registry.display()))?;
    }
    Ok(())
}

fn build_program(root: &Path, side: &Side, name: &str) -> Result<(), String> {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command
        .current_dir(&side.checkout)
        .env("WASM_RUSTC_UPSTREAM", upstreams::upstream_root(root))
        .args(["xtask", "build", name]);
    if let Home::Fresh(home) = &side.home {
        // Offline so nothing is written to the caller's cache or index through the links, and never cleaned
        // by this home's empty cache tracker.
        command
            .env("CARGO_HOME", home)
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_CACHE_AUTO_CLEAN_FREQUENCY", "never");
    }
    let status = command.status().map_err(|error| format!("build {name} in {}: {error}", side.checkout.display()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("build {name} in {} exited with status {status}", side.checkout.display()))
    }
}
