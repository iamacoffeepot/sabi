//! Builds the pure-browser static playground bundle (`cargo xtask build web`).
//!
//! Output directory: `build/web/`
//! - `index.html`, `style.css`, `app.js`, `worker.js`, `wasi.js`, `examples.js`
//! - `assets/codec.wasm` (`wasm-rustc-web` artifact codec + BLAKE3)
//! - `assets/{analyse,emit,link}.wasm.gz` (gzipped compiler modules)
//! - `assets/sysroot.bundle.gz` (gzipped `wasm32-unknown-unknown` stdlib artifact bundle)
//! - `assets/manifest.json` (digests, sizes, and active Rust version)

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

use wasm_rustc_digest::Digest;
use wasm_rustc_store::Store;

use crate::build::rustc_stdout;
use crate::build_web_corpus;

const BUNDLE_MAGIC: &[u8; 4] = b"WRB1";

/// Builds the complete static browser playground under `build/web/`.
pub fn build(root: &Path) -> Result<(), String> {
    let out_dir = root.join("build/web");
    let assets_dir = out_dir.join("assets");
    fs::create_dir_all(&assets_dir).map_err(|error| format!("cannot create {}: {error}", assets_dir.display()))?;

    let verbose = rustc_stdout(&["-vV"])?;
    let release = field(&verbose, "release")?;
    let commit = field(&verbose, "commit-hash")?;

    // 1. Build `crates/wasm-rustc-web` for `wasm32-unknown-unknown`.
    let _ = writeln!(io::stdout(), "==> building browser codec (wasm-rustc-web)");
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    run_checked(
        Command::new(&cargo).current_dir(root).args([
            "build",
            "--release",
            "--target",
            "wasm32-unknown-unknown",
            "-p",
            "wasm-rustc-web",
        ]),
        "cargo build wasm-rustc-web",
    )?;
    let codec_src = root.join("target/wasm32-unknown-unknown/release/wasm_rustc_web.wasm");
    let codec_dst = assets_dir.join("codec.wasm");
    fs::copy(&codec_src, &codec_dst)
        .map_err(|error| format!("cannot copy {} to {}: {error}", codec_src.display(), codec_dst.display()))?;
    let codec_bytes = fs::metadata(&codec_dst).map_or(0, |meta| meta.len());

    // 2. Gzip `build/programs/{analyse,emit,link}.wasm`.
    let mut program_meta = Vec::new();
    for name in ["analyse", "emit", "link"] {
        let src = root.join("build/programs").join(format!("{name}.wasm"));
        if !src.is_file() {
            return Err(format!("missing {} (run `cargo xtask build {name}` first)", src.display()));
        }
        let raw_bytes = fs::read(&src).map_err(|error| format!("cannot read {}: {error}", src.display()))?;
        let digest = Digest::of(&raw_bytes);
        let dst = assets_dir.join(format!("{name}.wasm.gz"));
        let stamp = assets_dir.join(format!("{name}.wasm.gz.stamp"));
        let digest_hex = digest.to_string();
        if !dst.is_file() || fs::read_to_string(&stamp).ok().as_deref().map(str::trim) != Some(digest_hex.as_str()) {
            let _ = writeln!(io::stdout(), "==> compressing {name}.wasm ({} bytes)", raw_bytes.len());
            let gz = gzip_bytes(&raw_bytes)?;
            fs::write(&dst, &gz).map_err(|error| format!("cannot write {}: {error}", dst.display()))?;
            fs::write(&stamp, format!("{digest_hex}\n"))
                .map_err(|error| format!("cannot write {}: {error}", stamp.display()))?;
        }
        let gz_bytes = fs::metadata(&dst).map_or(0, |meta| meta.len());
        program_meta.push((name, digest_hex, raw_bytes.len() as u64, gz_bytes));
    }

    // 3. Pack `wasm32-unknown-unknown` stdlib closure into `assets/sysroot.bundle.gz`.
    let (library_set_hex, sysroot_raw_bytes, sysroot_gz_bytes, sysroot_count) =
        build_sysroot_bundle(root, &assets_dir, commit)?;

    // 4. Write `assets/manifest.json`.
    let mut manifest = String::new();
    let _ = writeln!(manifest, "{{");
    let _ = writeln!(manifest, "  \"rust_version\": \"{release}\",");
    let _ = writeln!(manifest, "  \"rust_commit\": \"{commit}\",");
    let _ = writeln!(manifest, "  \"library_set\": \"{library_set_hex}\",");
    let _ = writeln!(manifest, "  \"sysroot_artifacts\": {sysroot_count},");
    let _ = writeln!(manifest, "  \"assets\": {{");
    let _ = writeln!(
        manifest,
        "    \"codec\": {{ \"path\": \"assets/codec.wasm\", \"raw_bytes\": {codec_bytes}, \"gzip_bytes\": {codec_bytes} }},"
    );
    for (name, digest, raw, gz) in &program_meta {
        let _ = writeln!(
            manifest,
            "    \"{name}\": {{ \"path\": \"assets/{name}.wasm.gz\", \"digest\": \"{digest}\", \"raw_bytes\": {raw}, \"gzip_bytes\": {gz} }},"
        );
    }
    let _ = writeln!(
        manifest,
        "    \"sysroot\": {{ \"path\": \"assets/sysroot.bundle.gz\", \"digest\": \"{library_set_hex}\", \"raw_bytes\": {sysroot_raw_bytes}, \"gzip_bytes\": {sysroot_gz_bytes} }}"
    );
    let _ = writeln!(manifest, "  }}\n}}");
    fs::write(assets_dir.join("manifest.json"), manifest)
        .map_err(|error| format!("cannot write manifest.json: {error}"))?;

    // 4b. Pack the real crates.io corpus tree for the lazy-loaded browser preset.
    build_web_corpus::build(root)?;

    // 5. Copy static frontend files from `web/` into `build/web/`.
    let web_src = root.join("web");
    if !web_src.is_dir() {
        return Err(format!("missing frontend directory {}", web_src.display()));
    }
    copy_dir_files(&web_src, &out_dir)?;

    let total_gz: u64 = codec_bytes + sysroot_gz_bytes + program_meta.iter().map(|(_, _, _, gz)| *gz).sum::<u64>();
    let _ = writeln!(
        io::stdout(),
        "built web={} total_gzip_bytes={total_gz} library_set={library_set_hex}",
        out_dir.display()
    );
    Ok(())
}

fn build_sysroot_bundle(root: &Path, assets_dir: &Path, commit: &str) -> Result<(String, u64, u64, usize), String> {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    run_checked(
        Command::new(&cargo).current_dir(root).args(["build", "--release", "-p", "wasm-rustc-sysroot"]),
        "cargo build wasm-rustc-sysroot",
    )?;

    let sysroot_root = PathBuf::from(rustc_stdout(&["--print", "sysroot"])?);
    let target_libs = sysroot_root.join("lib/rustlib/wasm32-unknown-unknown/lib");
    let store_dir = root.join("build/web-sysroot-store");
    fs::create_dir_all(&store_dir).map_err(|error| format!("cannot create {}: {error}", store_dir.display()))?;

    let packer = root.join("target/release/wasm-rustc-sysroot");
    let output = Command::new(&packer)
        .env("WASM_RUSTC_STORE", &store_dir)
        .arg(&target_libs)
        .output()
        .map_err(|error| format!("cannot run {}: {error}", packer.display()))?;
    if !output.status.success() {
        return Err(format!("wasm-rustc-sysroot failed: {}", String::from_utf8_lossy(&output.stderr)));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let library_set_hex = stdout
        .split_whitespace()
        .find_map(|word| word.strip_prefix("library_set="))
        .ok_or_else(|| format!("wasm-rustc-sysroot missing library_set=: {stdout}"))?
        .to_owned();
    let library_set_digest =
        Digest::from_hex(&library_set_hex).ok_or_else(|| format!("invalid digest: {library_set_hex}"))?;

    let store = Store::at(&store_dir);
    let closure = store.closure(library_set_digest).map_err(|error| format!("reading sysroot closure: {error}"))?;

    let bundle_dst = assets_dir.join("sysroot.bundle.gz");
    let stamp = assets_dir.join("sysroot.bundle.gz.stamp");
    let expected_stamp = format!("{commit} {library_set_hex} {}", closure.len());

    let mut raw_bytes = 0u64;
    if !bundle_dst.is_file()
        || fs::read_to_string(&stamp).ok().as_deref().map(str::trim) != Some(expected_stamp.as_str())
    {
        let _ = writeln!(io::stdout(), "==> bundling wasm32-unknown-unknown sysroot ({} artifacts)", closure.len());
        let mut bundle = Vec::new();
        bundle.extend_from_slice(BUNDLE_MAGIC);
        bundle.extend_from_slice(library_set_digest.bytes());
        let count_u32 = u32::try_from(closure.len()).map_err(|_| "sysroot closure too large".to_owned())?;
        bundle.extend_from_slice(&count_u32.to_le_bytes());

        for digest in &closure {
            let framed = store.get(*digest).map_err(|error| format!("reading sysroot artifact {digest}: {error}"))?;
            let len_u32 = u32::try_from(framed.len()).map_err(|_| format!("artifact {digest} too large"))?;
            bundle.extend_from_slice(digest.bytes());
            bundle.extend_from_slice(&len_u32.to_le_bytes());
            bundle.extend_from_slice(&framed);
        }
        raw_bytes = bundle.len() as u64;
        let gz = gzip_bytes(&bundle)?;
        fs::write(&bundle_dst, &gz).map_err(|error| format!("cannot write {}: {error}", bundle_dst.display()))?;
        fs::write(&stamp, format!("{expected_stamp}\n"))
            .map_err(|error| format!("cannot write {}: {error}", stamp.display()))?;
    } else {
        for digest in &closure {
            if let Ok(meta) = fs::metadata(store.path_of(*digest)) {
                raw_bytes += meta.len();
            }
        }
    }

    let gz_bytes = fs::metadata(&bundle_dst).map_or(0, |meta| meta.len());
    Ok((library_set_hex, raw_bytes, gz_bytes, closure.len()))
}

pub fn gzip_bytes(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut child = Command::new("gzip")
        .args(["-6", "-c"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("failed to run gzip: {error}"))?;
    let mut stdin = child.stdin.take().ok_or_else(|| "gzip stdin unavailable".to_owned())?;
    let owned = data.to_vec();
    let writer = thread::spawn(move || stdin.write_all(&owned));
    let output = child.wait_with_output().map_err(|error| format!("gzip wait failed: {error}"))?;
    let _ = writer.join();
    if !output.status.success() {
        return Err(format!("gzip failed: {}", String::from_utf8_lossy(&output.stderr)));
    }
    Ok(output.stdout)
}

fn copy_dir_files(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|error| format!("cannot create {}: {error}", to.display()))?;
    for entry in fs::read_dir(from).map_err(|error| format!("cannot read {}: {error}", from.display()))? {
        let entry = entry.map_err(|error| format!("cannot read entry in {}: {error}", from.display()))?;
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if src.is_dir() {
            copy_dir_files(&src, &dst)?;
        } else {
            fs::copy(&src, &dst)
                .map_err(|error| format!("cannot copy {} to {}: {error}", src.display(), dst.display()))?;
        }
    }
    Ok(())
}

fn field<'a>(verbose: &'a str, key: &str) -> Result<&'a str, String> {
    let prefix = format!("{key}: ");
    verbose
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .ok_or_else(|| format!("rustc -vV missing `{key}:` line"))
}

fn run_checked(cmd: &mut Command, label: &str) -> Result<(), String> {
    let status = cmd.status().map_err(|error| format!("{label}: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{label} exited with status {status}"))
    }
}
