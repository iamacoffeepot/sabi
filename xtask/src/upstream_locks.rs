//! The recorded dependency closure of every pinned crates.io crate (`upstream-locks/<name>.lock`).
//!
//! A pinned crate's `.crate` archive is fetched through a throwaway cargo project, `wasm-rustc-fetch`, whose only
//! dependency is that crate at its exact version. Its `Cargo.lock` is recorded here, as cargo writes it: the pinned
//! crate and every package it depends on, each at an exact version with its checksum. The fetch copies the recorded
//! lock into the project and runs `cargo fetch --locked`, so cargo has nothing to add and downloads nothing that is
//! not pinned.
//!
//! `cargo xtask record upstream-locks` resolves each pin afresh and rewrites its lock; run it whenever a crate pin in
//! `upstreams.toml` changes. `cargo xtask check locks` fails when a recorded lock no longer matches its pin.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::command;
use crate::upstreams::{self, CrateUpstream, Upstream};

/// The directory beside `upstreams.toml` that holds one recorded lock per crate pin.
const LOCKS_DIR: &str = "upstream-locks";

/// The recorded lock of the crate pin named `name` in `upstreams.toml`.
pub fn lock_path(root: &Path, name: &str) -> PathBuf {
    root.join(LOCKS_DIR).join(format!("{name}.lock"))
}

/// Writes the throwaway fetcher project for `entry` into `dir`, with the recorded `lock` as its `Cargo.lock`.
pub fn write_fetcher(dir: &Path, entry: &CrateUpstream, lock: &Path) -> Result<(), String> {
    write_manifest(dir, entry)?;
    let dest = dir.join("Cargo.lock");
    fs::copy(lock, &dest)
        .map(|_| ())
        .map_err(|error| format!("cannot copy {} to {}: {error}", lock.display(), dest.display()))
}

/// Writes the fetcher project's manifest: one dependency, the pinned crate at its exact version.
fn write_manifest(dir: &Path, entry: &CrateUpstream) -> Result<(), String> {
    fs::create_dir_all(dir.join("src")).map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    fs::write(dir.join("src/lib.rs"), "").map_err(|error| format!("cannot write fetcher lib.rs: {error}"))?;
    fs::write(
        dir.join("Cargo.toml"),
        format!(
            "[package]\nname = \"wasm-rustc-fetch\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n\
             [workspace]\n\n[dependencies]\n{} = \"={}\"\n",
            entry.package, entry.version
        ),
    )
    .map_err(|error| format!("cannot write fetcher Cargo.toml: {error}"))
}

/// Resolves every crate pin afresh and records its lock (`cargo xtask record upstream-locks`).
pub fn record(root: &Path) -> Result<(), String> {
    let pins = crate_pins(root)?;
    let locks_dir = root.join(LOCKS_DIR);
    fs::create_dir_all(&locks_dir).map_err(|error| format!("cannot create {}: {error}", locks_dir.display()))?;

    for entry in &pins {
        let project = root.join("build/upstream-locks/record").join(&entry.name);
        write_manifest(&project, entry)?;
        // `generate-lockfile` resolves afresh, ignoring any lock a previous run left in the project.
        command::run_cargo(&project, &["generate-lockfile"])?;
        let recorded = lock_path(root, &entry.name);
        fs::copy(project.join("Cargo.lock"), &recorded)
            .map_err(|error| format!("cannot write {}: {error}", recorded.display()))?;
        let packages = parse_packages(&fs::read_to_string(&recorded).map_err(|error| error.to_string())?).len();
        let _ = writeln!(io::stdout(), "recorded {} packages={packages}", display_relative(root, &recorded));
    }

    remove_orphans(root, &pins)
}

/// Fails when a recorded lock no longer matches its pin (`cargo xtask check locks`).
///
/// For each crate pin, the recorded lock must exist, must give the pinned package the checksum `upstreams.toml`
/// records, and must be a lock cargo leaves exactly as it is: cargo resolves the fetcher project from it with
/// `cargo update --workspace`, which keeps every recorded package, adds any the pin needs that are missing, and drops
/// any it does not. A lock file with no pin fails as well.
pub fn check(root: &Path) -> Result<(), String> {
    let pins = crate_pins(root)?;
    let mut failures = Vec::new();

    for entry in &pins {
        let recorded = lock_path(root, &entry.name);
        let Ok(recorded_text) = fs::read_to_string(&recorded) else {
            failures.push(format!(
                "{}: missing; run `cargo xtask record upstream-locks`",
                display_relative(root, &recorded)
            ));
            continue;
        };

        let packages = parse_packages(&recorded_text);
        let pinned = packages.iter().find(|package| package.is_pin(entry));
        match pinned {
            Some(package) if package.checksum == entry.checksum => {}
            Some(package) => failures.push(format!(
                "{}: {} {} has checksum {}, upstreams.toml [{}] pins {}",
                display_relative(root, &recorded),
                entry.package,
                entry.version,
                package.checksum,
                entry.name,
                entry.checksum
            )),
            None => failures.push(format!(
                "{}: has no {} {}, the version upstreams.toml [{}] pins",
                display_relative(root, &recorded),
                entry.package,
                entry.version,
                entry.name
            )),
        }

        let project = root.join("build/upstream-locks/check").join(&entry.name);
        write_fetcher(&project, entry, &recorded)?;
        if let Err(error) = command::run_cargo(&project, &["update", "--workspace"]) {
            failures
                .push(format!("{}: cargo cannot resolve the pin from it: {error}", display_relative(root, &recorded)));
            continue;
        }

        let resolved_text = fs::read_to_string(project.join("Cargo.lock"))
            .map_err(|error| format!("cannot read the resolved lock of [{}]: {error}", entry.name))?;
        if resolved_text != recorded_text {
            let resolved = parse_packages(&resolved_text);
            let mut changes: Vec<String> = Vec::new();
            for package in resolved.difference(&packages) {
                changes.push(format!("cargo adds {} {}", package.name, package.version));
            }
            for package in packages.difference(&resolved) {
                changes.push(format!("cargo drops {} {}", package.name, package.version));
            }
            if changes.is_empty() {
                changes.push("cargo rewrites it".to_owned());
            }
            failures.push(format!(
                "{}: stale for upstreams.toml [{}]: {}; run `cargo xtask record upstream-locks`",
                display_relative(root, &recorded),
                entry.name,
                changes.join(", ")
            ));
        }
    }

    for orphan in orphan_locks(root, &pins)? {
        failures.push(format!("{}: no crate pin in upstreams.toml names it", display_relative(root, &orphan)));
    }

    if !failures.is_empty() {
        for failure in &failures {
            let _ = writeln!(io::stderr(), "FAIL locks: {failure}");
        }
        return Err(format!("upstream lock check failed with {} error(s)", failures.len()));
    }

    let _ = writeln!(io::stdout(), "locks ok pins={}", pins.len());
    Ok(())
}

fn crate_pins(root: &Path) -> Result<Vec<CrateUpstream>, String> {
    Ok(upstreams::load(root)?
        .into_values()
        .filter_map(|upstream| match upstream {
            Upstream::Crate(entry) => Some(entry),
            Upstream::Git(_) => None,
        })
        .collect())
}

fn orphan_locks(root: &Path, pins: &[CrateUpstream]) -> Result<Vec<PathBuf>, String> {
    let locks_dir = root.join(LOCKS_DIR);
    if !locks_dir.is_dir() {
        return Ok(Vec::new());
    }
    let expected: BTreeSet<PathBuf> = pins.iter().map(|entry| lock_path(root, &entry.name)).collect();
    let mut orphans: Vec<PathBuf> = fs::read_dir(&locks_dir)
        .map_err(|error| format!("cannot read {}: {error}", locks_dir.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| !expected.contains(path))
        .collect();
    orphans.sort();
    Ok(orphans)
}

fn remove_orphans(root: &Path, pins: &[CrateUpstream]) -> Result<(), String> {
    for orphan in orphan_locks(root, pins)? {
        fs::remove_file(&orphan).map_err(|error| format!("cannot remove {}: {error}", orphan.display()))?;
        let _ = writeln!(io::stdout(), "removed {}", display_relative(root, &orphan));
    }
    Ok(())
}

fn display_relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root).unwrap_or(path).display().to_string()
}

/// One `[[package]]` of a `Cargo.lock`, as far as the check reads it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct LockedPackage {
    name: String,
    version: String,
    checksum: String,
}

impl LockedPackage {
    fn is_pin(&self, entry: &CrateUpstream) -> bool {
        let same_package = self.name == entry.package;
        let same_version = self.version == entry.version;
        same_package && same_version
    }
}

/// Reads the `name`, `version` and `checksum` of every `[[package]]` in a `Cargo.lock`.
fn parse_packages(lock: &str) -> BTreeSet<LockedPackage> {
    let mut packages = BTreeSet::new();
    for block in lock.split("[[package]]").skip(1) {
        let field = |key: &str| {
            block
                .lines()
                .filter_map(|line| line.trim().strip_prefix(key))
                .filter_map(|rest| rest.trim_start().strip_prefix('='))
                .map(|value| value.trim().trim_matches('"').to_owned())
                .next()
                .unwrap_or_default()
        };
        packages.insert(LockedPackage { name: field("name"), version: field("version"), checksum: field("checksum") });
    }
    packages
}
