//! Read-only verification suites (`cargo xtask verify ...`) and explicit reference recording (`cargo xtask record ...`).

use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use sabi_contracts::Module;
use sabi_store::Store;

use crate::build::rustc_stdout;
use crate::command::workspace_root;
use crate::ui::{self, UiRun};
use crate::upstreams;
use crate::verify_repro::verify_repro;
use crate::wasm_inspect;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyTarget {
    BrowserSurface,
    Corpus,
    Tree,
    /// The simd128 proc macro case (`corpus/macro-simd`).
    MacroSimd,
    /// The checked-library case (`corpus/metadata-library`): crates compiled against a library checked with
    /// `--emit=metadata`.
    MetadataLibrary,
    Speed,
    Repro,
    ReproFull,
    /// Every result digest this root's last `verify corpus` and `verify tree` wrote, against another root's.
    DigestIdentity {
        old: PathBuf,
    },
    /// `fuzz --first-seed N --count N`: random programs against native rustc (`tools/fuzz.py`).
    Fuzz {
        first_seed: u64,
        count: u64,
    },
    /// `ui [front-end|run-pass] [--count N | --all | --list FILE] [--jobs N] [--programs FILE]`: rustc's `tests/ui` (`ui.rs`).
    Ui(UiRun),
    All,
}

impl VerifyTarget {
    pub fn parse(args: &[String]) -> Result<Self, String> {
        match args {
            [] => Ok(Self::All),
            [arg] if arg == "all" => Ok(Self::All),
            [arg] if arg == "browser-surface" => Ok(Self::BrowserSurface),
            [arg] if arg == "corpus" => Ok(Self::Corpus),
            [arg] if arg == "tree" => Ok(Self::Tree),
            [arg] if arg == "macro-simd" => Ok(Self::MacroSimd),
            [arg] if arg == "metadata-library" => Ok(Self::MetadataLibrary),
            [arg] if arg == "speed" => Ok(Self::Speed),
            [arg] if arg == "repro" => Ok(Self::Repro),
            [arg, flag] if arg == "repro" && flag == "--full" => Ok(Self::ReproFull),
            [arg, rest @ ..] if arg == "ui" => Ok(Self::Ui(UiRun::parse(rest, false)?)),
            [arg, first_flag, first_seed, count_flag, count]
                if arg == "fuzz" && first_flag == "--first-seed" && count_flag == "--count" =>
            {
                let number = |word: &String| word.parse().map_err(|_| format!("`{word}` is not a number"));
                Ok(Self::Fuzz { first_seed: number(first_seed)?, count: number(count)? })
            }
            [arg, flag, old] if arg == "digest-identity" && flag == "--old" => {
                Ok(Self::DigestIdentity { old: PathBuf::from(old) })
            }
            _ => Err(format!(
                "unknown verify target `{}` (expected browser-surface, corpus, tree, macro-simd, metadata-library, speed, \
                 repro [--full], digest-identity --old ROOT, fuzz --first-seed N --count N, ui, or all)",
                args.join(" ")
            )),
        }
    }
}

pub fn run(target: VerifyTarget) -> Result<(), String> {
    let root = workspace_root()?;
    match target {
        VerifyTarget::BrowserSurface => wasm_inspect::check_all(&root),
        VerifyTarget::Corpus => verify_corpus(&root),
        VerifyTarget::Tree => verify_tree(&root),
        VerifyTarget::MacroSimd => verify_macro_simd(&root),
        VerifyTarget::MetadataLibrary => verify_metadata_library(&root),
        VerifyTarget::Speed => verify_speed(&root),
        VerifyTarget::Repro => verify_repro(&root, false),
        VerifyTarget::ReproFull => verify_repro(&root, true),
        VerifyTarget::DigestIdentity { old } => verify_digest_identity(&root, &old),
        VerifyTarget::Fuzz { first_seed, count } => verify_fuzz(&root, first_seed, count),
        VerifyTarget::Ui(run) => ui::verify(&run),
        VerifyTarget::All => {
            wasm_inspect::check_all(&root)?;
            verify_corpus(&root)?;
            verify_tree(&root)?;
            verify_macro_simd(&root)?;
            verify_metadata_library(&root)?;
            Ok(())
        }
    }
}

/// Explicitly regenerates `corpus/reference/<rust-version>/` from native `rustc`.
/// Never invoked by `cargo xtask verify`.
pub fn record_corpus() -> Result<(), String> {
    let root = workspace_root()?;
    build_host_tools(&root)?;
    let diff = root.join("target/release/sabi-diff");
    let work = root.join("build/verify/record");
    fs::create_dir_all(&work).map_err(|error| format!("cannot create {}: {error}", work.display()))?;

    let _ = writeln!(io::stdout(), "==> recording corpus reference observations");
    run_checked(
        Command::new(&diff).current_dir(&root).args(["record", "--corpus", "corpus", "--work"]).arg(&work),
        "sabi-diff record",
    )
}

fn verify_corpus(root: &Path) -> Result<(), String> {
    build_host_tools(root)?;

    let store_dir = root.join("build/store");
    let verify_dir = root.join("build/verify");
    fs::create_dir_all(&store_dir).map_err(|error| format!("cannot create {}: {error}", store_dir.display()))?;
    fs::create_dir_all(&verify_dir).map_err(|error| format!("cannot create {}: {error}", verify_dir.display()))?;

    let programs_file = prepare_programs_file(root, &store_dir, &verify_dir, "wasm32-unknown-unknown")?;
    let diff = root.join("target/release/sabi-diff");
    let diff_work = verify_dir.join("corpus-diff");
    fs::create_dir_all(&diff_work).map_err(|error| format!("cannot create {}: {error}", diff_work.display()))?;

    let _ = writeln!(io::stdout(), "==> verifying committed corpus references against native rustc (read-only)");
    run_checked(
        Command::new(&diff)
            .current_dir(root)
            .env("SABI_STORE", &store_dir)
            .args(["check", "--corpus", "corpus", "--work"])
            .arg(&diff_work)
            .args(["--left", "reference", "--right", "native"]),
        "sabi-diff reference vs native",
    )?;

    // Every program run is made twice and compared (`sabi-pipe --twice`), so this comparison is also the
    // purity check, and no result remembered in the store from an earlier run stands in for a run of this one.
    let _ =
        writeln!(io::stdout(), "==> verifying corpus through analyse.wasm -> emit.wasm -> link.wasm, each run twice");
    let right_side = format!("pipeline-twice {}", programs_file.display());
    run_checked(
        Command::new(&diff)
            .current_dir(root)
            .env("SABI_STORE", &store_dir)
            .args(["check", "--corpus", "corpus", "--work"])
            .arg(&diff_work)
            .args(["--left", "native-with-library-source", "--right", &right_side]),
        "sabi-diff native vs pipeline",
    )?;

    // The comparison must be able to fail: with the pipeline side broken on purpose, exactly the canaries
    // differ, each in the channel it was written to break, and the control program does not.
    let _ =
        writeln!(io::stdout(), "==> verifying the comparison catches a pipeline broken on purpose (--cfg rp_break)");
    let broken_side = format!("pipeline {} --cfg rp_break", programs_file.display());
    let break_work = verify_dir.join("corpus-break");
    fs::create_dir_all(&break_work).map_err(|error| format!("cannot create {}: {error}", break_work.display()))?;
    run_checked(
        Command::new(&diff)
            .current_dir(root)
            .env("SABI_STORE", &store_dir)
            .args(["check", "--corpus", "corpus", "--work"])
            .arg(&break_work)
            .args(["--left", "native-with-library-source", "--right", &broken_side])
            .args(["--expect", "canary_return=return", "--expect", "canary_buffer=buffer"])
            .args(["--expect", "canary_trap=outcome", "--expect", "canary_compile=outcome,diagnostics"])
            .args(["--expect", "canary_warning=diagnostics"])
            .args([
                "canary_return",
                "canary_buffer",
                "canary_trap",
                "canary_compile",
                "canary_warning",
                "int_wrapping",
            ]),
        "sabi-diff break is caught",
    )
}

fn verify_tree(root: &Path) -> Result<(), String> {
    build_host_tools(root)?;
    let store_dir = root.join("build/store");
    let verify_dir = root.join("build/verify");
    fs::create_dir_all(&store_dir).map_err(|error| format!("cannot create {}: {error}", store_dir.display()))?;
    fs::create_dir_all(&verify_dir).map_err(|error| format!("cannot create {}: {error}", verify_dir.display()))?;

    let programs_file = prepare_programs_file(root, &store_dir, &verify_dir, "wasm32-wasip1")?;
    let tree_work = verify_dir.join("tree");
    let script = root.join("tools/tree-verify.py");
    if !script.is_file() {
        return Err(format!("missing {}", script.display()));
    }

    let _ = writeln!(io::stdout(), "==> verifying 17-crate real dependency tree (corpus/tree)");
    run_checked(
        Command::new("python3")
            .current_dir(root)
            .env("SABI_STORE", &store_dir)
            .env("SABI_UPSTREAM", upstreams::upstream_root(root))
            .arg(&script)
            .args(["--work"])
            .arg(&tree_work)
            .args(["--programs"])
            .arg(&programs_file)
            .args(["--times", "rp-tree-large", "rp-tree-serde-user", "rp-tree-hashbrown-user"]),
        "tools/tree-verify.py",
    )
}

/// A proc macro whose expansion is computed with simd128 lanes, built as a macro program by the pipeline and run in
/// the in-guest interpreter, against the same macro loaded by native rustc (`tools/macro-simd-verify.sh`). Its store
/// is its own, so `verify digest-identity` compares the corpus and the tree alone.
fn verify_macro_simd(root: &Path) -> Result<(), String> {
    build_host_tools(root)?;
    let verify_dir = root.join("build/verify");
    let work = verify_dir.join("macro-simd");
    let store_dir = verify_dir.join("macro-simd-store");
    let programs_dir = verify_dir.join("macro-simd-programs");
    for dir in [&store_dir, &programs_dir] {
        fs::create_dir_all(dir).map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    }

    let programs_file = prepare_programs_file(root, &store_dir, &programs_dir, "wasm32-wasip1")?;
    let _ = writeln!(io::stdout(), "==> verifying a simd128 proc macro against native (corpus/macro-simd)");
    run_checked(
        Command::new(root.join("tools/macro-simd-verify.sh"))
            .current_dir(root)
            .env("SABI_STORE", &store_dir)
            .arg(&programs_file)
            .arg(&work),
        "tools/macro-simd-verify.sh",
    )
}

/// A library checked with `--emit=metadata`, then crates checked and built against it, through the pipeline and
/// native rustc (`tools/metadata-library-verify.sh`): each must end the same way with the same diagnostics. Its store
/// is its own, so `verify digest-identity` compares the corpus and the tree alone.
fn verify_metadata_library(root: &Path) -> Result<(), String> {
    build_host_tools(root)?;
    let verify_dir = root.join("build/verify");
    let work = verify_dir.join("metadata-library");
    let store_dir = verify_dir.join("metadata-library-store");
    let programs_dir = verify_dir.join("metadata-library-programs");
    for dir in [&store_dir, &programs_dir] {
        fs::create_dir_all(dir).map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    }

    let programs_file = prepare_programs_file(root, &store_dir, &programs_dir, "wasm32-wasip1")?;
    let _ = writeln!(io::stdout(), "==> verifying crates against a checked library (corpus/metadata-library)");
    run_checked(
        Command::new(root.join("tools/metadata-library-verify.sh"))
            .current_dir(root)
            .env("SABI_STORE", &store_dir)
            .arg(&programs_file)
            .arg(&work),
        "tools/metadata-library-verify.sh",
    )
}

/// `count` random programs through the pipeline and through native rustc: each must print the same and end the same
/// way (`tools/fuzz.py`). Its store is its own, so `verify digest-identity` compares the corpus and the tree alone.
fn verify_fuzz(root: &Path, first_seed: u64, count: u64) -> Result<(), String> {
    build_host_tools(root)?;
    let verify_dir = root.join("build/verify");
    let store_dir = verify_dir.join("fuzz-store");
    let programs_dir = verify_dir.join("fuzz-programs");
    for dir in [&store_dir, &programs_dir] {
        fs::create_dir_all(dir).map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    }

    let programs_file = prepare_programs_file(root, &store_dir, &programs_dir, "wasm32-wasip1")?;
    let _ = writeln!(io::stdout(), "==> verifying {count} random programs from seed {first_seed} against native");
    run_checked(
        Command::new("python3")
            .current_dir(root)
            .env("SABI_STORE", &store_dir)
            .arg(root.join("tools/fuzz.py"))
            .arg("--programs")
            .arg(&programs_file)
            .arg("--work")
            .arg(verify_dir.join("fuzz"))
            .args(["--first-seed", &first_seed.to_string(), "--count", &count.to_string()]),
        "tools/fuzz.py",
    )
}

/// Compares every run this root's store recorded with the runs of the same inputs in `old`'s store, program by
/// program (`tools/digest-identity.py`). Both roots must have run the same verify steps from an empty
/// `build/store`; the old root is usually a checkout of the commit a change is measured against.
fn verify_digest_identity(root: &Path, old: &Path) -> Result<(), String> {
    let programs_files = |side: &Path| -> Result<Vec<PathBuf>, String> {
        let verify_dir = side.join("build/verify");
        let files: Vec<PathBuf> = ["wasm32-unknown-unknown", "wasm32-wasip1"]
            .iter()
            .map(|target| verify_dir.join(format!("programs-{target}.txt")))
            .filter(|path| path.is_file())
            .collect();
        if files.is_empty() {
            return Err(format!(
                "{} holds no programs file (run `cargo xtask verify corpus` there)",
                verify_dir.display()
            ));
        }
        Ok(files)
    };

    let script = root.join("tools/digest-identity.py");
    let mut command = Command::new("python3");
    command.current_dir(root).arg(&script).arg("--old-store").arg(old.join("build/store"));
    for file in programs_files(old)? {
        command.arg("--old-programs").arg(file);
    }
    command.arg("--new-store").arg(root.join("build/store"));
    for file in programs_files(root)? {
        command.arg("--new-programs").arg(file);
    }

    let _ = writeln!(io::stdout(), "==> comparing every result digest against {}", old.display());
    run_checked(&mut command, "tools/digest-identity.py")
}

fn verify_speed(root: &Path) -> Result<(), String> {
    build_host_tools(root)?;
    let tree_work = root.join("build/verify/tree");
    let native_wasm = tree_work.join("native/rp_tree_large/rp_tree_large.wasm");
    let pipeline_wasm = tree_work.join("pipeline/rp_tree_large.wasm");
    if !native_wasm.is_file() || !pipeline_wasm.is_file() {
        verify_tree(root)?;
    }

    let script = root.join("tools/tree-speed.py");
    let _ = writeln!(io::stdout(), "==> benchmarking compiled rp_tree_large.wasm (native vs pipeline)");
    run_checked(
        Command::new("python3").current_dir(root).arg(&script).args(["--work"]).arg(&tree_work),
        "tools/tree-speed.py",
    )
}

/// Admits built `.wasm` programs into `store_dir`, packs the target sysroot `LibrarySet`, and writes a programs file.
pub fn prepare_programs_file(
    root: &Path,
    store_dir: &Path,
    verify_dir: &Path,
    target: &str,
) -> Result<PathBuf, String> {
    let store = Store::at(store_dir);
    let mut digests = Vec::new();
    for name in ["analyse", "emit", "link"] {
        let path = root.join("build/programs").join(format!("{name}.wasm"));
        if !path.is_file() {
            return Err(format!("missing {} (run `cargo xtask build {name}` first)", path.display()));
        }
        let bytes = fs::read(&path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let reference = store.put_kind(&Module(bytes)).map_err(|error| format!("cannot store {name}.wasm: {error}"))?;
        digests.push((name, reference.digest()));
    }

    let sysroot_root = PathBuf::from(rustc_stdout(&["--print", "sysroot"])?);
    let verbose = rustc_stdout(&["-vV"])?;
    let commit = verbose
        .lines()
        .find_map(|line| line.strip_prefix("commit-hash: "))
        .ok_or_else(|| "rustc -vV output missing `commit-hash:`".to_owned())?;

    let target_libs = sysroot_root.join("lib/rustlib").join(target).join("lib");
    let source_dir = sysroot_root.join("lib/rustlib/src/rust/library");
    let virtual_prefix = format!("rustc/{commit}/library");

    let sysroot_tool = root.join("target/release/sabi-sysroot");
    let output = Command::new(&sysroot_tool)
        .env("SABI_STORE", store_dir)
        .arg(&target_libs)
        .args(["--source"])
        .arg(&source_dir)
        .arg(&virtual_prefix)
        .output()
        .map_err(|error| format!("cannot run {}: {error}", sysroot_tool.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("sabi-sysroot failed for {target}: {stderr}"));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let library_set = stdout
        .split_whitespace()
        .find_map(|word| word.strip_prefix("library_set="))
        .ok_or_else(|| format!("sabi-sysroot output missing library_set=: {stdout}"))?;

    fs::create_dir_all(verify_dir).map_err(|error| format!("cannot create {}: {error}", verify_dir.display()))?;
    let programs_file = verify_dir.join(format!("programs-{target}.txt"));
    let mut content = String::new();
    for (name, digest) in digests {
        content.push_str(name);
        content.push('=');
        content.push_str(&digest.to_string());
        content.push('\n');
    }
    content.push_str("libraries=");
    content.push_str(library_set);
    content.push('\n');

    fs::write(&programs_file, content).map_err(|error| format!("cannot write {}: {error}", programs_file.display()))?;
    Ok(programs_file)
}

pub fn build_host_tools(root: &Path) -> Result<(), String> {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let _ = writeln!(io::stdout(), "==> building release host tools");
    run_checked(
        Command::new(cargo).current_dir(root).args([
            "build",
            "--release",
            "-p",
            "sabi-store",
            "-p",
            "sabi-run",
            "-p",
            "sabi-pipe",
            "-p",
            "sabi-sysroot",
            "-p",
            "sabi-diff",
        ]),
        "cargo build --release host tools",
    )
}

pub fn run_checked(cmd: &mut Command, label: &str) -> Result<(), String> {
    let status = cmd.status().map_err(|error| format!("{label}: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{label} exited with status {status}"))
    }
}
