//! Export pinned upstream sources and apply local patches (`cargo xtask prepare`).

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::command::workspace_root;
use crate::prepare_rust;
use crate::upstreams::{self, GitUpstream, Upstream};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrepareTarget {
    Emit,
    Link,
    Rust,
    All,
}

impl PrepareTarget {
    pub fn parse(word: Option<&str>) -> Result<Self, String> {
        match word {
            None | Some("all") => Ok(Self::All),
            Some("emit") => Ok(Self::Emit),
            Some("link") => Ok(Self::Link),
            Some("rust") => Ok(Self::Rust),
            Some(other) => Err(format!("unknown prepare target `{other}` (expected emit, link, rust, or all)")),
        }
    }
}

pub fn run(target: PrepareTarget) -> Result<(), String> {
    let root = workspace_root()?;
    let pinned = upstreams::load(&root)?;
    let upstream_base = upstreams::upstream_root(&root);

    match target {
        PrepareTarget::Emit => prepare_emit(&root, &upstream_base, &pinned),
        PrepareTarget::Link => prepare_link(&root, &upstream_base, &pinned),
        PrepareTarget::Rust => prepare_rust::ensure(&root, &upstream_base, &pinned),
        PrepareTarget::All => {
            if root.join("programs/emit").is_dir() {
                prepare_emit(&root, &upstream_base, &pinned)?;
            }
            if root.join("programs/link").is_dir() {
                prepare_link(&root, &upstream_base, &pinned)?;
            }
            if root.join("factory").is_dir() {
                prepare_rust::ensure(&root, &upstream_base, &pinned)?;
            }
            Ok(())
        }
    }
}

pub fn prepare_emit(root: &Path, upstream_base: &Path, pinned: &BTreeMap<String, Upstream>) -> Result<(), String> {
    let git_upstream = git_entry(pinned, "clif-to-wasm")?;
    let vendor = root.join("programs/emit/vendor/clif-to-wasm");
    let patches = sorted_patches(&root.join("patches/clif-to-wasm"))?;

    // Sync workspace digest crate inside the emit workspace so cargo never embeds host paths.
    sync_crate(&root.join("crates/wasm-rustc-digest"), &root.join("programs/emit/vendor/wasm-rustc-digest"))?;

    if !stamp_matches(&root.join("programs/emit/vendor/clif-to-wasm.prepared"), &git_upstream.commit, &patches) {
        export_and_patch(&upstream_base.join(&git_upstream.dir), &git_upstream.commit, &vendor, &patches)?;
        let _ = fs::remove_file(vendor.join("Cargo.lock"));
        write_stamp(&root.join("programs/emit/vendor/clif-to-wasm.prepared"), &git_upstream.commit, &patches)?;
        let _ = writeln!(io::stdout(), "prepared target=emit commit={} patches={}", git_upstream.commit, patches.len());
    }
    Ok(())
}

pub fn prepare_link(root: &Path, upstream_base: &Path, pinned: &BTreeMap<String, Upstream>) -> Result<(), String> {
    let git_upstream = git_entry(pinned, "wild")?;
    let vendor = root.join("programs/link/vendor/wild");
    let patches = sorted_patches(&root.join("patches/wild"))?;

    for name in ["wasm-rustc-digest", "wasm-rustc-contracts", "wasm-rustc-program"] {
        sync_crate(&root.join("crates").join(name), &root.join("programs/link/vendor/crates").join(name))?;
    }

    if !stamp_matches(&root.join("programs/link/vendor/wild.prepared"), &git_upstream.commit, &patches) {
        export_and_patch(&upstream_base.join(&git_upstream.dir), &git_upstream.commit, &vendor, &patches)?;
        let _ = fs::remove_file(vendor.join("rust-toolchain.toml"));
        write_stamp(&root.join("programs/link/vendor/wild.prepared"), &git_upstream.commit, &patches)?;
        let _ = writeln!(io::stdout(), "prepared target=link commit={} patches={}", git_upstream.commit, patches.len());
    }
    Ok(())
}

fn git_entry<'a>(pinned: &'a BTreeMap<String, Upstream>, name: &str) -> Result<&'a GitUpstream, String> {
    match pinned.get(name) {
        Some(Upstream::Git(entry)) => Ok(entry),
        _ => Err(format!("upstreams.toml has no git entry `{name}`")),
    }
}

/// Lists every `.patch` file in `dir` in sorted order.
pub fn sorted_patches(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).map_err(|error| format!("cannot read {}: {error}", dir.display()))? {
        let path = entry.map_err(|error| format!("cannot read entry in {}: {error}", dir.display()))?.path();
        if path.extension().is_some_and(|ext| ext == "patch") {
            out.push(path);
        }
    }
    out.sort();
    Ok(out)
}

fn stamp_value(commit: &str, patches: &[PathBuf]) -> Result<String, String> {
    let mut hasher = wasm_rustc_digest::Hasher::new();
    hasher.update(commit.as_bytes());
    for patch in patches {
        let bytes = fs::read(patch).map_err(|error| format!("cannot read {}: {error}", patch.display()))?;
        hasher.update(patch.file_name().unwrap_or_default().as_encoded_bytes());
        hasher.update(&bytes);
    }
    Ok(format!("{commit} {}", hasher.finish()))
}

fn stamp_matches(stamp_path: &Path, commit: &str, patches: &[PathBuf]) -> bool {
    let Ok(existing) = fs::read_to_string(stamp_path) else {
        return false;
    };
    let Ok(expected) = stamp_value(commit, patches) else {
        return false;
    };
    existing.trim() == expected
}

fn write_stamp(stamp_path: &Path, commit: &str, patches: &[PathBuf]) -> Result<(), String> {
    let value = stamp_value(commit, patches)?;
    if let Some(parent) = stamp_path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    fs::write(stamp_path, format!("{value}\n"))
        .map_err(|error| format!("cannot write {}: {error}", stamp_path.display()))
}

fn sync_crate(source: &Path, dest: &Path) -> Result<(), String> {
    if dest.exists() {
        fs::remove_dir_all(dest).map_err(|error| format!("cannot remove {}: {error}", dest.display()))?;
    }
    copy_dir_recursive(source, dest)
}

fn copy_dir_recursive(source: &Path, dest: &Path) -> Result<(), String> {
    fs::create_dir_all(dest).map_err(|error| format!("cannot create {}: {error}", dest.display()))?;
    for entry in fs::read_dir(source).map_err(|error| format!("cannot read {}: {error}", source.display()))? {
        let entry = entry.map_err(|error| format!("cannot read entry in {}: {error}", source.display()))?;
        let name = entry.file_name();
        if name == "target" {
            continue;
        }
        let from = entry.path();
        let to = dest.join(name);
        if from.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else {
            fs::copy(&from, &to)
                .map_err(|error| format!("cannot copy {} to {}: {error}", from.display(), to.display()))?;
        }
    }
    Ok(())
}

/// Exports `commit` from `upstream_repo` into a clean `dest` directory and applies every patch with `--fuzz=0`.
pub fn export_and_patch(upstream_repo: &Path, commit: &str, dest: &Path, patches: &[PathBuf]) -> Result<(), String> {
    if !upstream_repo.join(".git").exists() {
        return Err(format!(
            "upstream checkout missing at {} (run `cargo xtask fetch` first)",
            upstream_repo.display()
        ));
    }

    if dest.exists() {
        fs::remove_dir_all(dest).map_err(|error| format!("cannot clean {}: {error}", dest.display()))?;
    }
    fs::create_dir_all(dest).map_err(|error| format!("cannot create {}: {error}", dest.display()))?;

    let mut archive = Command::new("git")
        .arg("-C")
        .arg(upstream_repo)
        .args(["archive", commit])
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| format!("failed to start git archive: {error}"))?;

    let archive_stdout = archive.stdout.take().ok_or_else(|| "git archive stdout unavailable".to_owned())?;

    let tar_status = Command::new("tar")
        .args(["-x", "-C"])
        .arg(dest)
        .stdin(Stdio::from(archive_stdout))
        .status()
        .map_err(|error| format!("failed to run tar extract: {error}"))?;

    let archive_status = archive.wait().map_err(|error| format!("failed waiting for git archive: {error}"))?;

    if !archive_status.success() || !tar_status.success() {
        return Err(format!(
            "exporting {commit} from {} failed (git={archive_status}, tar={tar_status})",
            upstream_repo.display()
        ));
    }

    for patch in patches {
        let patch_file = fs::File::open(patch).map_err(|error| format!("cannot open {}: {error}", patch.display()))?;
        let status = Command::new("patch")
            .args(["--quiet", "--fuzz=0", "-p1", "--no-backup-if-mismatch", "--reject-file=-", "-d"])
            .arg(dest)
            .stdin(Stdio::from(patch_file))
            .status()
            .map_err(|error| format!("failed to run patch on {}: {error}", patch.display()))?;
        if !status.success() {
            return Err(format!("patch {} failed to apply cleanly to {commit}", patch.display()));
        }
    }

    Ok(())
}
