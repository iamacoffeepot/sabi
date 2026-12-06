//! Prepares the patched `rustc` source tree behind `factory/rust` (`cargo xtask prepare rust`).

use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use wasm_rustc_digest::Hasher;

use crate::prepare::sorted_patches;
use crate::upstreams::{CrateUpstream, GitUpstream, Upstream};

/// Ensures `build/rust-source/live` and the `factory/rust` symlink are prepared and patched.
pub fn ensure(root: &Path, upstream_base: &Path, pinned: &BTreeMap<String, Upstream>) -> Result<(), String> {
    let Some(Upstream::Git(rust_git)) = pinned.get("rust") else {
        return Err("upstreams.toml has no `[rust]` git entry".to_owned());
    };

    let upstream_rust = upstream_base.join(&rust_git.dir);
    if !upstream_rust.join("compiler").is_dir() {
        return Err(format!(
            "upstream rust tree missing at {} (run `cargo xtask fetch rust` first)",
            upstream_rust.display()
        ));
    }

    let rust_patches = sorted_patches(&root.join("patches/rust"))?;
    let stamp_path = root.join("build/rust-source/live.prepared");
    let live = root.join("build/rust-source/live");
    let wanted_stamp = compute_stamp(root, rust_git, &rust_patches, pinned)?;

    if stamp_matches(&stamp_path, &wanted_stamp) && live.join("compiler").is_dir() {
        ensure_factory_symlink(root, &live)?;
        return Ok(());
    }

    let staging = root.join("build/rust-source/staging");
    fs::create_dir_all(&staging).map_err(|error| format!("cannot create {}: {error}", staging.display()))?;
    fs::create_dir_all(&live).map_err(|error| format!("cannot create {}: {error}", live.display()))?;

    let _ = writeln!(io::stdout(), "==> preparing patched rustc source in {}", live.display());
    rsync_dir(&upstream_rust.join("compiler"), &staging.join("compiler"))?;
    fs::create_dir_all(staging.join("library")).map_err(|error| format!("cannot create staging/library: {error}"))?;
    rsync_dir(&upstream_rust.join("library/proc_macro"), &staging.join("library/proc_macro"))?;
    let doc_examples = upstream_rust.join("tests/ui/attributes/doc_examples");
    if doc_examples.is_dir() {
        fs::create_dir_all(staging.join("tests/ui/attributes"))
            .map_err(|error| format!("cannot create staging/tests/ui/attributes: {error}"))?;
        rsync_dir(&doc_examples, &staging.join("tests/ui/attributes/doc_examples"))?;
    }
    fs::copy(upstream_rust.join("Cargo.lock"), staging.join("Cargo.lock"))
        .map_err(|error| format!("cannot copy rust Cargo.lock: {error}"))?;

    install_fills(root, &staging)?;
    apply_patches(&staging, &rust_patches)?;
    install_patched_crates(root, &staging, pinned)?;
    wire_rustc_private_crates(root, &staging)?;

    // Sync by checksum so unchanged files keep their mtimes and cargo stays incremental.
    run_checked(
        Command::new("rsync")
            .args(["--recursive", "--links", "--perms", "--checksum", "--delete"])
            .arg(format!("{}/", staging.display()))
            .arg(format!("{}/", live.display())),
        "rsync staging -> live rust source",
    )?;

    ensure_factory_symlink(root, &live)?;
    fs::write(&stamp_path, format!("{wanted_stamp}\n"))
        .map_err(|error| format!("cannot write {}: {error}", stamp_path.display()))?;

    let _ = writeln!(io::stdout(), "prepared target=rust commit={} patches={}", rust_git.commit, rust_patches.len());
    Ok(())
}

fn ensure_factory_symlink(root: &Path, live: &Path) -> Result<(), String> {
    let link_path = root.join("factory/rust");
    if link_path.symlink_metadata().is_ok() {
        let _ = fs::remove_file(&link_path);
    }
    let rel = Path::new("../build/rust-source/live");
    symlink(rel, &link_path).map_err(|error| {
        format!("cannot symlink {} -> {} ({}): {error}", link_path.display(), rel.display(), live.display())
    })
}

fn install_fills(root: &Path, staging: &Path) -> Result<(), String> {
    let fills_root = root.join("programs/analyse/fills");
    let mut entries: Vec<PathBuf> = fs::read_dir(&fills_root)
        .map_err(|error| format!("cannot read {}: {error}", fills_root.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    entries.sort();

    for crate_dir in entries {
        let Some(name) = crate_dir.file_name() else {
            continue;
        };
        let compiler_src = staging.join("compiler").join(name).join("src");
        let library_src = staging.join("library").join(name).join("src");
        let target_src = if compiler_src.is_dir() {
            compiler_src
        } else if library_src.is_dir() {
            library_src
        } else {
            return Err(format!("no upstream crate `{}` in staging tree for fill", name.to_string_lossy()));
        };
        let dest = target_src.join("rp_fills");
        rsync_dir(&crate_dir, &dest)?;
    }
    Ok(())
}

fn apply_patches(dir: &Path, patches: &[PathBuf]) -> Result<(), String> {
    for patch in patches {
        let patch_file = fs::File::open(patch).map_err(|error| format!("cannot open {}: {error}", patch.display()))?;
        let status = Command::new("patch")
            .args([
                "--quiet",
                "--no-backup-if-mismatch",
                "--reject-file=-",
                "--strip",
                "1",
                "--fuzz",
                "0",
                "--directory",
            ])
            .arg(dir)
            .stdin(Stdio::from(patch_file))
            .status()
            .map_err(|error| format!("failed to run patch on {}: {error}", patch.display()))?;
        if !status.success() {
            return Err(format!("patch {} failed to apply cleanly", patch.display()));
        }
    }
    Ok(())
}

fn install_patched_crates(root: &Path, staging: &Path, pinned: &BTreeMap<String, Upstream>) -> Result<(), String> {
    let target_dir = staging.join("patched-crates");
    if target_dir.exists() {
        fs::remove_dir_all(&target_dir).map_err(|error| format!("cannot clean {}: {error}", target_dir.display()))?;
    }
    fs::create_dir_all(&target_dir).map_err(|error| format!("cannot create {}: {error}", target_dir.display()))?;

    let fetch_scratch = root.join("build/rust-source/crate-fetch");

    for key in ["rustc-hash", "hashbrown", "hashbrown-0-16"] {
        let Some(Upstream::Crate(entry)) = pinned.get(key) else {
            return Err(format!("upstreams.toml missing crate entry `[{key}]`"));
        };
        let crate_archive = fetch_crate_archive(entry, &fetch_scratch)?;
        let crate_dest = target_dir.join(key);
        fs::create_dir_all(&crate_dest).map_err(|error| format!("cannot create {}: {error}", crate_dest.display()))?;

        run_checked(
            Command::new("tar")
                .args(["--extract", "--gzip", "--strip-components", "1", "--file"])
                .arg(&crate_archive)
                .arg("--directory")
                .arg(&crate_dest),
            &format!("extract {} {}", entry.package, entry.version),
        )?;

        let patches = sorted_patches(&root.join("patches").join(key))?;
        apply_patches(&crate_dest, &patches)?;
    }

    Ok(())
}

fn fetch_crate_archive(entry: &CrateUpstream, scratch: &Path) -> Result<PathBuf, String> {
    let cargo_home = cargo_home_dir()?;
    let file_name = format!("{}-{}.crate", entry.package, entry.version);

    if let Some(found) = find_cached_crate(&cargo_home, &file_name, &entry.checksum)? {
        return Ok(found);
    }

    let fetcher = scratch.join(format!("{}-{}", entry.package, entry.version));
    fs::create_dir_all(fetcher.join("src")).map_err(|error| format!("cannot create {}: {error}", fetcher.display()))?;
    fs::write(fetcher.join("src/lib.rs"), "").map_err(|error| format!("cannot write fetcher lib.rs: {error}"))?;
    fs::write(
        fetcher.join("Cargo.toml"),
        format!(
            "[package]\nname = \"wasm-rustc-fetch\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n\
             [workspace]\n\n[dependencies]\n{} = \"={}\"\n",
            entry.package, entry.version
        ),
    )
    .map_err(|error| format!("cannot write fetcher Cargo.toml: {error}"))?;
    fs::write(
        fetcher.join("Cargo.lock"),
        format!(
            "version = 4\n\n[[package]]\nname = \"wasm-rustc-fetch\"\nversion = \"0.0.0\"\n\
             dependencies = [\n \"{}\",\n]\n\n[[package]]\nname = \"{}\"\nversion = \"{}\"\n\
             source = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"{}\"\n",
            entry.package, entry.package, entry.version, entry.checksum
        ),
    )
    .map_err(|error| format!("cannot write fetcher Cargo.lock: {error}"))?;

    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    run_checked(
        Command::new(cargo).args(["fetch", "--locked", "--manifest-path"]).arg(fetcher.join("Cargo.toml")),
        &format!("cargo fetch {} {}", entry.package, entry.version),
    )?;

    find_cached_crate(&cargo_home, &file_name, &entry.checksum)?.ok_or_else(|| {
        format!(
            "{file_name} with sha256 {} not found under {}/registry/cache after cargo fetch",
            entry.checksum,
            cargo_home.display()
        )
    })
}

fn find_cached_crate(cargo_home: &Path, file_name: &str, expected_sha256: &str) -> Result<Option<PathBuf>, String> {
    let cache_root = cargo_home.join("registry/cache");
    if !cache_root.is_dir() {
        return Ok(None);
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(&cache_root)
        .map_err(|error| format!("cannot read {}: {error}", cache_root.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path().join(file_name))
        .filter(|path| path.is_file())
        .collect();
    entries.sort();

    for candidate in entries {
        let actual = sha256_file(&candidate)?;
        if actual == expected_sha256 {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

fn wire_rustc_private_crates(root: &Path, staging: &Path) -> Result<(), String> {
    let stand_in_dest = staging.join("compiler/rustc_driver_stand_in");
    rsync_dir(&root.join("programs/analyse/rustc-driver-stand-in"), &stand_in_dest)?;

    let cranelift_lib = staging.join("compiler/rustc_codegen_cranelift/src/lib.rs");
    let lib_text = fs::read_to_string(&cranelift_lib)
        .map_err(|error| format!("cannot read {}: {error}", cranelift_lib.display()))?;

    let mut externs = Vec::new();
    let mut gated = false;
    for line in lib_text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("#[cfg") {
            gated = true;
            continue;
        }
        if !gated
            && let Some(rest) = trimmed.strip_prefix("extern crate ")
            && let Some(name) = rest.strip_suffix(';')
            && name.starts_with("rustc_")
        {
            externs.push(name.to_owned());
        }
        gated = false;
    }

    if externs.is_empty() {
        return Err("no `extern crate rustc_*;` lines found in rustc_codegen_cranelift/src/lib.rs".to_owned());
    }

    let manifest_path = staging.join("compiler/rustc_codegen_cranelift/Cargo.toml");
    let mut manifest = fs::read_to_string(&manifest_path)
        .map_err(|error| format!("cannot read {}: {error}", manifest_path.display()))?;
    manifest.push_str("\n# Added by xtask prepare rust: path dependencies for `extern crate rustc_*`.\n");
    for name in externs {
        let dir = if name == "rustc_driver" {
            "rustc_driver_stand_in"
        } else {
            name.as_str()
        };
        if !staging.join("compiler").join(dir).is_dir() {
            return Err(format!("rustc_codegen_cranelift names `{name}` missing from staging/compiler"));
        }
        let _ = writeln!(manifest, "[dependencies.{name}]\npath = \"../{dir}\"");
    }
    fs::write(&manifest_path, manifest).map_err(|error| format!("cannot write {}: {error}", manifest_path.display()))
}

fn compute_stamp(
    root: &Path,
    rust_git: &GitUpstream,
    rust_patches: &[PathBuf],
    pinned: &BTreeMap<String, Upstream>,
) -> Result<String, String> {
    let mut hasher = Hasher::new();
    hasher.update(rust_git.commit.as_bytes());
    for patch in rust_patches {
        hash_file(&mut hasher, patch)?;
    }
    for key in ["rustc-hash", "hashbrown", "hashbrown-0-16"] {
        if let Some(Upstream::Crate(entry)) = pinned.get(key) {
            hasher.update(entry.checksum.as_bytes());
        }
        for patch in sorted_patches(&root.join("patches").join(key))? {
            hash_file(&mut hasher, &patch)?;
        }
    }
    hash_dir_recursive(&mut hasher, &root.join("programs/analyse/fills"))?;
    hash_dir_recursive(&mut hasher, &root.join("programs/analyse/rustc-driver-stand-in"))?;
    Ok(format!("{} {}", rust_git.commit, hasher.finish()))
}

fn hash_file(hasher: &mut Hasher, path: &Path) -> Result<(), String> {
    let bytes = fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    hasher.update(path.file_name().unwrap_or_default().as_encoded_bytes());
    hasher.update(&bytes);
    Ok(())
}

fn hash_dir_recursive(hasher: &mut Hasher, dir: &Path) -> Result<(), String> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|error| format!("cannot read {}: {error}", dir.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            hash_dir_recursive(hasher, &path)?;
        } else {
            hash_file(hasher, &path)?;
        }
    }
    Ok(())
}

fn stamp_matches(path: &Path, expected: &str) -> bool {
    fs::read_to_string(path).is_ok_and(|existing| existing.trim() == expected)
}

fn rsync_dir(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|error| format!("cannot create {}: {error}", to.display()))?;
    run_checked(
        Command::new("rsync")
            .args(["-a", "--delete"])
            .arg(format!("{}/", from.display()))
            .arg(format!("{}/", to.display())),
        &format!("rsync {} -> {}", from.display(), to.display()),
    )
}

fn run_checked(cmd: &mut Command, label: &str) -> Result<(), String> {
    let status = cmd.status().map_err(|error| format!("{label}: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{label} exited with status {status}"))
    }
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let output = Command::new("sha256sum")
        .arg(path)
        .output()
        .map_err(|error| format!("failed to run sha256sum on {}: {error}", path.display()))?;
    if !output.status.success() {
        return Err(format!("sha256sum {} failed with {}", path.display(), output.status));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.split_whitespace()
        .next()
        .map(ToOwned::to_owned)
        .ok_or_else(|| format!("empty sha256sum output for {}", path.display()))
}

fn cargo_home_dir() -> Result<PathBuf, String> {
    if let Some(home) = env::var_os("CARGO_HOME") {
        return Ok(PathBuf::from(home));
    }
    env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".cargo"))
        .ok_or_else(|| "neither CARGO_HOME nor HOME is set".to_owned())
}
