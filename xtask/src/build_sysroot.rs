//! Builds the unwinding + hashbrown-16 compiler sysroot for `analyse.wasm` (`cargo xtask build sysroot`).

use std::env;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use wasm_rustc_digest::Hasher;

use crate::build::rustc_stdout;
use crate::prepare::sorted_patches;

/// Ensures the unwinding compiler sysroot exists at `build/sysroots/wasm32-wasip1-compiler`.
pub fn ensure(root: &Path) -> Result<PathBuf, String> {
    let sysroot_dir = root.join("build/sysroots/wasm32-wasip1-compiler");
    let stamp_path = sysroot_dir.join(".prepared");

    let toolchain_sysroot = PathBuf::from(rustc_stdout(&["--print", "sysroot"])?);
    let verbose = rustc_stdout(&["-vV"])?;
    let commit = verbose
        .lines()
        .find_map(|line| line.strip_prefix("commit-hash: "))
        .ok_or_else(|| "rustc -vV output missing `commit-hash:`".to_owned())?;

    let seed_manifest = root.join("sysroot/unwind-seed/Cargo.toml");
    let hashbrown_patches = sorted_patches(&root.join("patches/hashbrown"))?;
    let wanted_stamp = compute_stamp(&verbose, &seed_manifest, &hashbrown_patches)?;

    if fs::read_to_string(&stamp_path).is_ok_and(|existing| existing.trim() == wanted_stamp)
        && sysroot_dir.join("lib/rustlib/wasm32-wasip1/lib").is_dir()
    {
        return Ok(sysroot_dir);
    }

    let source_root = toolchain_sysroot.join("lib/rustlib/src/rust");
    if !source_root.join("library/std").is_dir() {
        return Err(format!("rust-src component is missing under {}", toolchain_sysroot.display()));
    }

    let work_dir = root.join("build/sysroots/work");
    if work_dir.exists() {
        fs::remove_dir_all(&work_dir).map_err(|error| format!("cannot clean {}: {error}", work_dir.display()))?;
    }
    let cargo_home = work_dir.join("cargo-home");
    let vendor_dir = work_dir.join("vendor");
    fs::create_dir_all(&cargo_home).map_err(|error| format!("cannot create {}: {error}", cargo_home.display()))?;
    fs::create_dir_all(&vendor_dir).map_err(|error| format!("cannot create {}: {error}", vendor_dir.display()))?;

    let _ = writeln!(io::stdout(), "==> building unwinding compiler sysroot (wasm32-wasip1)");
    prepare_patched_vendor(&source_root.join("library/vendor"), &vendor_dir, &hashbrown_patches)?;

    let encoded_rustflags = format!(
        "--remap-path-prefix={}=/rustc/{commit}\x1f--remap-path-prefix={}=/rustc/{commit}/library/vendor",
        source_root.display(),
        vendor_dir.display()
    );

    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let target_dir = work_dir.join("target");
    let status = Command::new(cargo)
        .env("CARGO_HOME", &cargo_home)
        .env("RUSTC_BOOTSTRAP", "1")
        .env("CARGO_ENCODED_RUSTFLAGS", &encoded_rustflags)
        .args(["build", "--manifest-path"])
        .arg(&seed_manifest)
        .args(["--config", r#"source.crates-io.replace-with="rust-src-vendor""#])
        .arg("--config")
        .arg(format!("source.rust-src-vendor.directory=\"{}\"", vendor_dir.display()))
        .arg("--target-dir")
        .arg(&target_dir)
        .args([
            "--target",
            "wasm32-wasip1",
            "--release",
            "--offline",
            "-Zbuild-std=std,panic_unwind,panic_abort,proc_macro,test",
        ])
        .status()
        .map_err(|error| format!("failed to build unwinding sysroot: {error}"))?;

    if !status.success() {
        return Err(format!("unwinding sysroot cargo build exited with status {status}"));
    }

    let staged = root.join("build/sysroots/wasm32-wasip1-compiler.staged");
    if staged.exists() {
        fs::remove_dir_all(&staged).map_err(|error| format!("cannot clean {}: {error}", staged.display()))?;
    }
    let lib_out = staged.join("lib/rustlib/wasm32-wasip1/lib");
    fs::create_dir_all(&lib_out).map_err(|error| format!("cannot create {}: {error}", lib_out.display()))?;

    collect_built_libs(&target_dir.join("wasm32-wasip1/release"), &lib_out)?;

    let self_contained = toolchain_sysroot.join("lib/rustlib/wasm32-wasip1/lib/self-contained");
    if self_contained.is_dir() {
        copy_recursive(&self_contained, &lib_out.join("self-contained"))?;
    }

    // Link host and other rustlib directories so `--sysroot` works as a complete replacement.
    let rustlib_src = toolchain_sysroot.join("lib/rustlib");
    for entry in
        fs::read_dir(&rustlib_src).map_err(|error| format!("cannot read {}: {error}", rustlib_src.display()))?
    {
        let entry = entry.map_err(|error| format!("cannot read rustlib entry: {error}"))?;
        let name = entry.file_name();
        if name == "wasm32-wasip1" {
            continue;
        }
        symlink(entry.path(), staged.join("lib/rustlib").join(name))
            .map_err(|error| format!("cannot symlink rustlib entry: {error}"))?;
    }

    fs::write(staged.join(".prepared"), format!("{wanted_stamp}\n"))
        .map_err(|error| format!("cannot write sysroot stamp: {error}"))?;

    if sysroot_dir.exists() {
        fs::remove_dir_all(&sysroot_dir)
            .map_err(|error| format!("cannot replace {}: {error}", sysroot_dir.display()))?;
    }
    fs::rename(&staged, &sysroot_dir).map_err(|error| format!("cannot move staged sysroot into place: {error}"))?;

    let _ = writeln!(io::stdout(), "built sysroot={}", sysroot_dir.display());
    Ok(sysroot_dir)
}

fn prepare_patched_vendor(
    source_vendor: &Path,
    dest_vendor: &Path,
    hashbrown_patches: &[PathBuf],
) -> Result<(), String> {
    let mut hashbrown_dir: Option<PathBuf> = None;
    for entry in
        fs::read_dir(source_vendor).map_err(|error| format!("cannot read {}: {error}", source_vendor.display()))?
    {
        let entry = entry.map_err(|error| format!("cannot read vendor entry: {error}"))?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with("hashbrown-") {
            let copied = dest_vendor.join(&name);
            copy_recursive(&entry.path(), &copied)?;
            hashbrown_dir = Some(copied);
        } else {
            symlink(entry.path(), dest_vendor.join(&name))
                .map_err(|error| format!("cannot symlink vendor {name_str}: {error}"))?;
        }
    }

    let patched = hashbrown_dir.ok_or_else(|| "rust-src library/vendor contains no hashbrown-*".to_owned())?;
    for patch in hashbrown_patches {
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
            .arg(&patched)
            .stdin(Stdio::from(patch_file))
            .status()
            .map_err(|error| format!("failed to patch vendored hashbrown: {error}"))?;
        if !status.success() {
            return Err(format!("patch {} failed to apply to vendored hashbrown", patch.display()));
        }
    }

    // Recompute `.cargo-checksum.json` hashes so offline cargo accepts the patched vendored crate.
    let status = Command::new("python3")
        .args([
            "-c",
            "import hashlib, json, pathlib, sys; \
             pkg = pathlib.Path(sys.argv[1]); \
             cs = pkg / '.cargo-checksum.json'; \
             rec = json.loads(cs.read_text()); \
             rec['files'] = {n: hashlib.sha256((pkg / n).read_bytes()).hexdigest() for n in rec['files']}; \
             cs.write_text(json.dumps(rec, sort_keys=True))",
        ])
        .arg(&patched)
        .status()
        .map_err(|error| format!("failed to update .cargo-checksum.json: {error}"))?;
    if !status.success() {
        return Err("updating .cargo-checksum.json for patched hashbrown failed".to_owned());
    }

    Ok(())
}

fn collect_built_libs(release_dir: &Path, out_dir: &Path) -> Result<(), String> {
    let mut stack = vec![release_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).map_err(|error| format!("cannot read {}: {error}", dir.display()))? {
            let entry = entry.map_err(|error| format!("cannot read entry in {}: {error}", dir.display()))?;
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let Some(parent_name) = path.parent().and_then(|parent| parent.file_name()) else {
                continue;
            };
            if parent_name != "out" && parent_name != "deps" {
                continue;
            }
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            let is_lib = name_str.starts_with("lib")
                && !name_str.starts_with("libsysroot_seed-")
                && (name_str.ends_with(".rlib") || name_str.ends_with(".rmeta"));
            if is_lib {
                fs::copy(&path, out_dir.join(&name))
                    .map_err(|error| format!("cannot copy {}: {error}", path.display()))?;
            }
        }
    }
    Ok(())
}

fn copy_recursive(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|error| format!("cannot create {}: {error}", to.display()))?;
    for entry in fs::read_dir(from).map_err(|error| format!("cannot read {}: {error}", from.display()))? {
        let entry = entry.map_err(|error| format!("cannot read entry in {}: {error}", from.display()))?;
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if src.is_dir() {
            copy_recursive(&src, &dst)?;
        } else {
            fs::copy(&src, &dst)
                .map_err(|error| format!("cannot copy {} to {}: {error}", src.display(), dst.display()))?;
        }
    }
    Ok(())
}

fn compute_stamp(verbose: &str, seed_manifest: &Path, patches: &[PathBuf]) -> Result<String, String> {
    let mut hasher = Hasher::new();
    hasher.update(verbose.as_bytes());
    let seed = fs::read(seed_manifest).map_err(|error| format!("cannot read {}: {error}", seed_manifest.display()))?;
    hasher.update(&seed);
    for patch in patches {
        let bytes = fs::read(patch).map_err(|error| format!("cannot read {}: {error}", patch.display()))?;
        hasher.update(&bytes);
    }
    Ok(hasher.finish().to_string())
}
