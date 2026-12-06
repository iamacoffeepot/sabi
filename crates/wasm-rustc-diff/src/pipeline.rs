//! The pipeline side: the programs (analyse, emit per unit, link) compile a corpus program through
//! `wasm-rustc-pipe`, and the module they link runs in the same engine as the native side's.

use io::Write;
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::corpus::{self, Layout, Program};
use crate::engine::Engine;
use crate::observation::{LINK_ERROR, Observation, Outcome, Said, is_error_level};

/// The file every corpus program shares; it goes into each program's source tree.
const SUPPORT_FILE: &str = "support.rs";

pub struct Pipeline {
    wasm_rustc_pipe: PathBuf,
    programs_file: PathBuf,
    extra_flags: Vec<String>,
    /// Whether every program run is made twice and its two results compared (`wasm-rustc-pipe --twice`).
    twice: bool,
    /// Whether unstable features are allowed (`wasm-rustc-pipe --allow-unstable-features`): set when this process
    /// runs with `RUSTC_BOOTSTRAP=1`, which native rustc on the other side reads from the same environment.
    unstable_features: bool,
    source_directory: PathBuf,
    work: PathBuf,
}

fn io_error(path: &Path, error: &io::Error) -> String {
    format!("{}: {error}", path.display())
}

/// Copies a directory and everything below it. Directories still to copy wait in a list, so the depth of
/// the tree is not the depth of the call stack.
fn copy_directory(from: &Path, to: &Path) -> Result<(), String> {
    let mut waiting = vec![(from.to_path_buf(), to.to_path_buf())];
    while let Some((source, target)) = waiting.pop() {
        fs::create_dir_all(&target).map_err(|error| io_error(&target, &error))?;
        for entry in fs::read_dir(&source).map_err(|error| io_error(&source, &error))? {
            let entry = entry.map_err(|error| io_error(&source, &error))?;
            let (path, copy) = (entry.path(), target.join(entry.file_name()));
            if path.is_dir() {
                waiting.push((path, copy));
            } else {
                fs::copy(&path, &copy).map_err(|error| io_error(&path, &error))?;
            }
        }
    }
    Ok(())
}

impl Pipeline {
    /// `programs_file` is what `wasm-rustc-pipe --programs` reads: the digests of the program modules, and of the
    /// target's libraries. `wasm-rustc-pipe` is the binary built beside this one.
    pub fn prepare(
        source_directory: &Path,
        programs_file: &str,
        extra_flags: &[String],
        twice: bool,
        work: &Path,
    ) -> Result<Self, String> {
        let this_binary = env::current_exe().map_err(|error| format!("cannot find this binary: {error}"))?;
        let wasm_rustc_pipe = this_binary.with_file_name("wasm-rustc-pipe");
        if !wasm_rustc_pipe.is_file() {
            return Err(format!(
                "{} does not exist; build wasm-rustc-pipe into the same target directory",
                wasm_rustc_pipe.display()
            ));
        }
        let programs_file = PathBuf::from(programs_file);
        if !programs_file.is_file() {
            return Err(format!("the pipeline side needs a programs file; {} does not exist", programs_file.display()));
        }
        for directory in [
            "trees",
            "modules",
            "diagnostics",
            "link-diagnostics",
            "standard-output",
            "standard-error",
            "pipe",
            "native-runs",
        ] {
            let path = work.join(directory);
            fs::create_dir_all(&path).map_err(|error| io_error(&path, &error))?;
        }
        Ok(Self {
            wasm_rustc_pipe,
            programs_file,
            extra_flags: extra_flags.to_vec(),
            twice,
            unstable_features: env::var_os("RUSTC_BOOTSTRAP").is_some_and(|value| value == "1"),
            source_directory: source_directory.to_path_buf(),
            work: work.to_path_buf(),
        })
    }

    /// A source tree of the program's own file, the support file, and the program's directory of further
    /// files when it has one (`src/<name>/`): the tree's digest then changes only when one of those does,
    /// so a program is compiled again only when it changed.
    fn source_tree(&self, program: &Program) -> Result<PathBuf, String> {
        let tree = self.work.join("trees").join(&program.name);
        let _ = fs::remove_dir_all(&tree);
        fs::create_dir_all(&tree).map_err(|error| io_error(&tree, &error))?;
        for file_name in [program.file_name(), SUPPORT_FILE.to_string()] {
            let from = self.source_directory.join(&file_name);
            fs::copy(&from, tree.join(&file_name)).map_err(|error| io_error(&from, &error))?;
        }
        let further_files = self.source_directory.join(&program.name);
        if further_files.is_dir() {
            copy_directory(&further_files, &tree.join(&program.name))?;
        }
        Ok(tree)
    }

    /// A plain source file's tree: the file alone, or its whole directory when the caller said the file
    /// needs its siblings.
    fn plain_tree(&self, program: &Program, root: &str, whole_directory: bool) -> Result<PathBuf, String> {
        let tree = self.work.join("trees").join(&program.name);
        let _ = fs::remove_dir_all(&tree);
        if whole_directory {
            copy_directory(&self.source_directory, &tree)?;
        } else {
            fs::create_dir_all(&tree).map_err(|error| io_error(&tree, &error))?;
            let from = self.source_directory.join(root);
            fs::copy(&from, tree.join(root)).map_err(|error| io_error(&from, &error))?;
        }
        Ok(tree)
    }

    /// A plain source file: one crate through `wasm-rustc-pipe` with the file's own flags. Whatever the crate's
    /// types make of it (linked, packed, or ended after emit), it compiled; nothing is run.
    fn observe_plain(&self, program: &Program, root: &str, whole_directory: bool) -> Result<Observation, String> {
        let tree = self.plain_tree(program, root, whole_directory)?;
        let kept = self.work.join("pipe").join(format!("{}.out", program.name));
        let _ = fs::remove_file(&kept);
        let mut flags = self.extra_flags.clone();
        flags.extend(program.flags.iter().cloned());
        let crate_run = CrateRun {
            tree: &tree,
            root: root.to_string(),
            label: program.name.clone(),
            libraries: None,
            direct_dependencies: &[],
            module: None,
            link_inputs: wasip1_command_inputs(&flags)?,
            flags,
        };
        let mut said = Said::default();
        let last_line = self.run_crate(&crate_run, &kept, &mut said)?;
        let outcome = match status_of(&last_line) {
            // `analysed`: a crate under `--emit` with no kind that needs code ends after analyse.
            "linked" | "packed" | "emitted" | "stopped" | "analysed" => Outcome::Compiled,
            "analyse-failed" | "pack-failed" | "link-failed" => Outcome::CompileFailed,
            _ => return Err(not_compared(&last_line, &kept)),
        };
        Ok(said.ends(outcome))
    }

    /// The flags of one crate of a corpus program: the corpus's base flags, its name, the side's flags
    /// and the program's own.
    fn corpus_flags(&self, program: &Program, crate_type: &str, crate_name: &str) -> Vec<String> {
        let mut flags = corpus::flags_for(crate_type);
        flags.extend(["--crate-name".to_string(), crate_name.to_string()]);
        flags.extend(self.extra_flags.iter().cloned());
        flags.extend(program.flags.iter().cloned());
        flags
    }

    pub fn observe(&self, program: &Program, engine: &Engine) -> Result<Observation, String> {
        if let Layout::Plain { root, whole_directory } = &program.layout {
            return self.observe_plain(program, root, *whole_directory);
        }
        let tree = self.source_tree(program)?;
        let module = self.work.join("modules").join(format!("{}.wasm", program.name));
        // Kept for whoever has to report a fault or a refusal to the team that owns the program: what
        // `wasm-rustc-pipe` printed for every crate of the program, in order.
        let kept = self.work.join("pipe").join(format!("{}.out", program.name));
        let _ = fs::remove_file(&kept);

        // The program's dependencies first: each is packed into the libraries the crates after it see.
        let mut libraries: Option<String> = None;
        let mut said = Said::default();
        for (position, dependency) in program.dependencies.iter().enumerate() {
            let crate_run = CrateRun {
                tree: &tree,
                root: program.dependency_root(dependency),
                flags: self.corpus_flags(program, "rlib", dependency),
                // A dependency's files carry the program's name too: two programs may name a dependency alike.
                label: format!("{}.{dependency}", program.name),
                libraries: libraries.as_deref(),
                direct_dependencies: &program.dependencies[..position],
                module: None,
                link_inputs: Vec::new(),
            };
            let last_line = self.run_crate(&crate_run, &kept, &mut said)?;
            match status_of(&last_line) {
                "packed" => {
                    let digest = last_line
                        .split_whitespace()
                        .find_map(|word| word.strip_prefix("library-set="))
                        .ok_or_else(|| {
                            format!("wasm-rustc-pipe packed `{dependency}` without naming the libraries: {last_line}")
                        })?;
                    libraries = Some(digest.to_string());
                }
                // A dependency that does not compile, or names a `static` library the build does not
                // have, ends the program as native rustc's build of it ends: with that crate's errors.
                "analyse-failed" | "pack-failed" => return Ok(said.ends(Outcome::CompileFailed)),
                _ => return Err(not_compared(&last_line, &kept)),
            }
        }

        let crate_run = CrateRun {
            tree: &tree,
            root: program.file_name(),
            flags: self.corpus_flags(program, "cdylib", &program.name),
            label: program.name.clone(),
            libraries: libraries.as_deref(),
            direct_dependencies: &program.dependencies,
            module: Some(&module),
            link_inputs: Vec::new(),
        };
        let last_line = self.run_crate(&crate_run, &kept, &mut said)?;
        let outcome = match status_of(&last_line) {
            "linked" => engine.run(&module)?,
            "analyse-failed" | "link-failed" => Outcome::CompileFailed,
            _ => return Err(not_compared(&last_line, &kept)),
        };
        Ok(said.ends(outcome))
    }

    /// One crate of the program through `wasm-rustc-pipe`. Its diagnostics join `said`, with the link program's
    /// own errors replaced as on the native side, and so does what analyse printed beside them; the last
    /// line `wasm-rustc-pipe` printed is returned.
    fn run_crate(&self, crate_run: &CrateRun<'_>, kept: &Path, said: &mut Said) -> Result<String, String> {
        let file_name = format!("{}.jsonl", crate_run.label);
        let diagnostics_file = self.work.join("diagnostics").join(&file_name);
        let link_diagnostics_file = self.work.join("link-diagnostics").join(&file_name);
        let standard_output_file = self.work.join("standard-output").join(&crate_run.label);
        let standard_error_file = self.work.join("standard-error").join(&crate_run.label);
        let mut command = Command::new(&self.wasm_rustc_pipe);
        command.arg("compile");
        if self.twice {
            command.arg("--twice");
        }
        if self.unstable_features {
            command.arg("--allow-unstable-features");
        }
        command.arg("--programs").arg(&self.programs_file);
        command.arg("--source").arg(crate_run.tree);
        command.args(["--root", &crate_run.root]);
        if let Some(libraries) = crate_run.libraries {
            command.args(["--libraries", libraries]);
        }
        for dependency in crate_run.direct_dependencies {
            command.args(["--extern", dependency]);
        }
        if let Some(module) = crate_run.module {
            let _ = fs::remove_file(module);
            command.arg("--out-module").arg(module);
        }
        command.args(&crate_run.link_inputs);
        command.arg("--out-diagnostics").arg(&diagnostics_file);
        command.arg("--out-link-diagnostics").arg(&link_diagnostics_file);
        command.arg("--out-standard-output").arg(&standard_output_file);
        command.arg("--out-standard-error").arg(&standard_error_file);
        // Used only when the programs file runs analyse as a native command outside the runner.
        command.arg("--scratch").arg(self.work.join("native-runs"));
        let output = command
            .arg("--")
            .args(&crate_run.flags)
            .output()
            .map_err(|error| format!("cannot start {}: {error}", self.wasm_rustc_pipe.display()))?;

        let printed = String::from_utf8_lossy(&output.stdout);
        let mut log =
            fs::OpenOptions::new().create(true).append(true).open(kept).map_err(|error| io_error(kept, &error))?;
        log.write_all(format!("{printed}{}", String::from_utf8_lossy(&output.stderr)).as_bytes())
            .map_err(|error| io_error(kept, &error))?;
        let last_line = printed.lines().last().unwrap_or("").to_string();
        if !output.status.success() {
            let complaint = String::from_utf8_lossy(&output.stderr);
            return Err(format!("wasm-rustc-pipe did not finish: {last_line} ({})", complaint.trim()));
        }

        let text = fs::read_to_string(&diagnostics_file).map_err(|error| io_error(&diagnostics_file, &error))?;
        // The link program's own errors, which stand in the crate's list as it wrote them.
        let from_link =
            fs::read_to_string(&link_diagnostics_file).map_err(|error| io_error(&link_diagnostics_file, &error))?;
        let link_errors: Vec<&str> = from_link.lines().filter(|line| is_error_level(line)).collect();
        said.diagnostics.extend(text.lines().map(|line| {
            let text = if link_errors.contains(&line) {
                LINK_ERROR
            } else {
                line
            };
            text.to_string()
        }));
        let standard_output =
            fs::read(&standard_output_file).map_err(|error| io_error(&standard_output_file, &error))?;
        let standard_error = fs::read(&standard_error_file).map_err(|error| io_error(&standard_error_file, &error))?;
        said.printed.standard_output.extend(standard_output);
        said.printed.standard_error.extend(standard_error);
        Ok(last_line)
    }
}

/// One crate of a program, as `wasm-rustc-pipe` is asked for it.
struct CrateRun<'a> {
    tree: &'a Path,
    root: String,
    /// Every rustc flag of the crate.
    flags: Vec<String>,
    /// What the crate's kept files are named by: the program, and the dependency when it is one.
    label: String,
    /// The digest of the libraries to compile against, when it is not the programs file's own.
    libraries: Option<&'a str>,
    direct_dependencies: &'a [String],
    /// Where the linked module goes, for the crate that is linked.
    module: Option<&'a Path>,
    /// Objects and libraries the link takes besides the crates: a `wasm32-wasip1` program's C start file and libc.
    link_inputs: Vec<String>,
}

/// A plain file compiled as a `wasm32-wasip1` program (`--crate-type bin`, or no crate type) links the C start
/// file and libc of the native toolchain's self-contained directory, which native rustc links on its own;
/// `tools/tree-verify.py` gives the pipeline the same two. Any other crate takes nothing more.
fn wasip1_command_inputs(flags: &[String]) -> Result<Vec<String>, String> {
    let target = flags.windows(2).find(|pair| pair[0] == "--target").map(|pair| pair[1].as_str());
    let crate_types: Vec<&str> =
        flags.windows(2).filter(|pair| pair[0] == "--crate-type").map(|pair| pair[1].as_str()).collect();
    let for_wasip1 = target == Some("wasm32-wasip1");
    let program = crate_types.is_empty() || crate_types.contains(&"bin");
    if !(for_wasip1 && program) {
        return Ok(Vec::new());
    }
    let output = Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .map_err(|error| format!("cannot start rustc: {error}"))?;
    let sysroot = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let directory = Path::new(&sysroot).join("lib/rustlib/wasm32-wasip1/lib/self-contained");
    Ok(vec![
        "--start-object".to_string(),
        directory.join("crt1-command.o").display().to_string(),
        "--native-library".to_string(),
        format!("c={}", directory.join("libc.a").display()),
    ])
}

/// The first word of the line `wasm-rustc-pipe` ends with.
fn status_of(last_line: &str) -> &str {
    last_line.split_whitespace().next().unwrap_or("")
}

/// Why a crate that `wasm-rustc-pipe` finished cannot be compared with native rustc. Native rustc has no outcome
/// "emit refused": such a program was not compared, which must not read as agreement.
fn not_compared(last_line: &str, kept: &Path) -> String {
    if status_of(last_line) != "emit-refused" {
        return format!("wasm-rustc-pipe ended with a line this side does not know: {last_line}");
    }
    let printed = fs::read_to_string(kept).unwrap_or_default();
    let refusals: Vec<&str> = printed.lines().filter(|line| line.starts_with("refused ")).collect();
    format!("emit refused the program: {}", refusals.join("; "))
}
