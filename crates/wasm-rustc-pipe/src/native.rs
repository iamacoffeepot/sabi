//! The analyse step as a native command, outside the runner.
//!
//! `CHARTER.md` lets shared milestone M2 run analyse as a native binary. A programs file then has an
//! `analyse-native=<command>` line in place of `analyse=<digest>`. The command is called with one
//! argument, a directory laid out as the run contract lays out `/`: `in/input`, `store/` holding the
//! input's closure, and an empty `out/staged`. It must leave `out/result` and its staged artifacts,
//! as a program under the runner does.
//!
//! Nothing here is the runner: no Wasmtime, no run log, no memory of an earlier run. What the command
//! left is held to the same rules (the result's kind, a staged file named by its digest, nothing
//! dangling, nothing staged that the result does not reach) before it goes into the store.

use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use wasm_rustc_contracts::{Tag, tag_of};
use wasm_rustc_digest::Digest;
use wasm_rustc_store::Store;

/// The command that stands in for the analyse program, and where its run directories are made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeAnalyse {
    pub command: PathBuf,
    pub scratch: PathBuf,
}

fn told(what: &str, path: &Path, error: impl fmt::Display) -> String {
    format!("{what} {}: {error}", path.display())
}

/// Lays out the run directory for `input`: the directory, which holds nothing from an earlier run.
fn lay_out(store: &Store, scratch: &Path, input: Digest) -> Result<PathBuf, String> {
    let root = scratch.join(input.to_string());
    if root.exists() {
        fs::remove_dir_all(&root).map_err(|error| told("cannot clear", &root, error))?;
    }
    for directory in ["in", "store", "out/staged"] {
        let path = root.join(directory);
        fs::create_dir_all(&path).map_err(|error| told("cannot make", &path, error))?;
    }
    fs::copy(store.path_of(input), root.join("in/input"))
        .map_err(|error| told("cannot copy the input into", &root, error))?;

    let closure = store.closure(input).map_err(|error| error.to_string())?;
    for digest in closure {
        let name = digest.to_string();
        let shard = root.join("store").join(&name[..2]);
        fs::create_dir_all(&shard).map_err(|error| told("cannot make", &shard, error))?;
        // A hard link where the store and the scratch directory share a file system, else a copy. Not a
        // symbolic link: a command that maps the directory into a sandbox could not follow one out of it.
        let artifact = store.path_of(digest);
        let placed = shard.join(&name);
        fs::hard_link(&artifact, &placed)
            .or_else(|_| fs::copy(&artifact, &placed).map(|_| ()))
            .map_err(|error| told("cannot place", &artifact, error))?;
    }
    Ok(root)
}

/// Every file under `out/staged`, by the digest of its bytes, having checked that is also its name.
fn read_staged(root: &Path) -> Result<Vec<(Digest, Vec<u8>)>, String> {
    let directory = root.join("out/staged");
    let entries = fs::read_dir(&directory).map_err(|error| told("cannot list", &directory, error))?;
    let mut staged = Vec::new();
    for entry in entries {
        let path = entry.map_err(|error| told("cannot list", &directory, error))?.path();
        let framed = fs::read(&path).map_err(|error| told("the staged entry is not a readable file", &path, error))?;
        let digest = Digest::of(&framed);
        let name = path.file_name().map_or_default(|name| name.to_string_lossy().into_owned());
        if Digest::from_hex(&name) != Some(digest) {
            return Err(format!("the staged file {name} holds the bytes of {digest}"));
        }
        staged.push((digest, framed));
    }
    staged.sort_by_key(|(digest, _)| digest.to_string());
    Ok(staged)
}

/// Checks what the command left under `root` and moves it into the store: the result's digest.
fn accept(store: &Store, root: &Path, result_kind: Tag) -> Result<Digest, String> {
    let result_path = root.join("out/result");
    let result = fs::read(&result_path)
        .map_err(|error| told("the command exited with status 0 and left no", &result_path, error))?;
    let found = tag_of(&result).map_err(|error| error.to_string())?;
    if found != result_kind {
        return Err(format!("the result is of kind {found} and analyse declares {result_kind}"));
    }

    let staged = read_staged(root)?;
    for (_, framed) in &staged {
        store.put(framed).map_err(|error| error.to_string())?;
    }
    let digest = store.put(&result).map_err(|error| error.to_string())?;

    // The closure walk fails on a reference that leads nowhere, and shows what the result never reaches.
    let reached: BTreeSet<Digest> = store
        .closure(digest)
        .map_err(|error| format!("the result reaches an artifact that is neither staged nor in the store: {error}"))?;
    let orphan = staged.iter().map(|(digest, _)| *digest).find(|digest| !reached.contains(digest));
    if let Some(orphan) = orphan {
        return Err(format!("the staged artifact {orphan} is not reached from the result"));
    }
    Ok(digest)
}

/// Runs the command once on `input`: the result's digest and the command's wall time.
///
/// On a failure the run directory stays, with the command's `stdout` and `stderr` files in it, and the
/// message names it.
pub fn run(store: &Store, native: &NativeAnalyse, input: Digest, result_kind: Tag) -> Result<(Digest, u64), String> {
    let root = lay_out(store, &native.scratch, input)?;
    let capture =
        |name: &str| File::create(root.join(name)).map_err(|error| told("cannot make", &root.join(name), error));
    let output = capture("stdout")?;
    let error = capture("stderr")?;

    let started = Instant::now();
    let status = Command::new(&native.command)
        .arg(&root)
        .stdin(Stdio::null())
        .stdout(output)
        .stderr(error)
        .status()
        .map_err(|error| told("cannot start", &native.command, error))?;
    let wall_millis = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    if !status.success() {
        let said = fs::read_to_string(root.join("stderr")).unwrap_or_default();
        let last = said.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("nothing on standard error");
        return Err(format!(
            "{} ended with {status}: {last} (run directory {})",
            native.command.display(),
            root.display()
        ));
    }
    let result =
        accept(store, &root, result_kind).map_err(|detail| format!("{detail} (run directory {})", root.display()))?;
    fs::remove_dir_all(&root).map_err(|error| told("cannot clear", &root, error))?;
    Ok((result, wall_millis))
}
