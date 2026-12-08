//! The native side: rustc of the version under test compiles a program for WebAssembly.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::corpus::{self, Layout, Program};
use crate::engine::Engine;
use crate::observation::{LINK_ERROR, Observation, Outcome, Said, is_native_link_error};

pub struct Native {
    extra_flags: Vec<String>,
    source_directory: PathBuf,
    output_directory: PathBuf,
    /// The sysroot rustc is given: a view with the target's libraries and no library source, or the
    /// toolchain's own, which has the source.
    sysroot: PathBuf,
    /// With library source: the host prefix rustc prints for a library file, and the virtual prefix the
    /// library's metadata records, which stands in its place in every diagnostic.
    library_source: Option<(String, String)>,
}

impl Native {
    /// `work` is this side's own scratch directory; `extra_flags` follow the corpus's base flags.
    /// `source_directory` is where rustc runs, and `target` the target whose libraries it is given.
    ///
    /// Library source: a diagnostic that points into `core` quotes the library's text when rustc can read
    /// it, and then prints the machine's path to it. Without (`with_library_source` false) rustc gets a
    /// sysroot that holds no source and prints the path the metadata records. With, it gets the
    /// toolchain's sysroot (the `rust-src` component), and the machine's prefix is mapped back to the
    /// recorded one, so the text is what any machine prints. Which one a pipeline is compared with
    /// follows its libraries: whether they carry their source.
    pub fn prepare(
        source_directory: &Path,
        target: &str,
        rust_version: &str,
        extra_flags: &[String],
        with_library_source: bool,
        work: &Path,
    ) -> Result<Self, String> {
        let toolchain = format!("+{rust_version}");
        let reported = capture(Command::new("rustc").arg(&toolchain).arg("--version"))?;
        let is_the_version = reported.split_whitespace().nth(1) == Some(rust_version);
        if !is_the_version {
            return Err(format!("`rustc {toolchain} --version` says `{}`, not {rust_version}", reported.trim()));
        }

        let sysroot = capture(Command::new("rustc").arg(&toolchain).args(["--print", "sysroot"]))?;
        let sysroot_view = work.join("sysroot");
        let view_libraries = sysroot_view.join("lib").join("rustlib");
        let _ = fs::remove_dir_all(&sysroot_view);
        fs::create_dir_all(&view_libraries)
            .map_err(|error| format!("cannot create {}: {error}", view_libraries.display()))?;
        let target_libraries = Path::new(sysroot.trim()).join("lib").join("rustlib").join(target);
        symlink(&target_libraries, view_libraries.join(target))
            .map_err(|error| format!("cannot link {}: {error}", target_libraries.display()))?;

        let output_directory = work.join("modules");
        fs::create_dir_all(&output_directory)
            .map_err(|error| format!("cannot create {}: {error}", output_directory.display()))?;
        let library_source = if with_library_source {
            let host_prefix = format!("{}/lib/rustlib/src/rust/", sysroot.trim());
            if !Path::new(&host_prefix).join("library/core/src/lib.rs").is_file() {
                return Err(format!("{host_prefix} holds no library source: install the `rust-src` component"));
            }
            let described = capture(Command::new("rustc").arg(&toolchain).arg("-vV"))?;
            let commit = described
                .lines()
                .find_map(|line| line.strip_prefix("commit-hash: "))
                .ok_or("`rustc -vV` names no commit-hash")?;
            Some((host_prefix, format!("/rustc/{commit}/")))
        } else {
            None
        };
        let sysroot = if with_library_source {
            PathBuf::from(sysroot.trim())
        } else {
            sysroot_view
        };
        Ok(Self {
            extra_flags: extra_flags.to_vec(),
            source_directory: source_directory.to_path_buf(),
            output_directory,
            sysroot,
            library_source,
        })
    }

    /// Compiles the program, then runs it in the engine if it compiled.
    ///
    /// rustc runs inside the corpus's source directory, so a diagnostic names `<program>.rs` and no host
    /// path. The sysroot it is given holds the target's libraries and no library source: with the source
    /// present rustc prints the host's path to it, and the reference would depend on the machine.
    pub fn observe(&self, program: &Program, engine: &Engine) -> Result<Observation, String> {
        if program.layout != Layout::Corpus {
            return self.observe_plain(program);
        }
        let module = self.output_directory.join(format!("{}.wasm", program.name));
        let _ = fs::remove_file(&module);
        // The program's dependencies first, each a library file the crates after it are given.
        let libraries = self.output_directory.join(format!("{}.libraries", program.name));
        let _ = fs::remove_dir_all(&libraries);
        let mut externs: Vec<String> = Vec::new();
        let mut said = Said::default();
        for dependency in &program.dependencies {
            fs::create_dir_all(&libraries)
                .map_err(|error| format!("cannot create {}: {error}", libraries.display()))?;
            let library = libraries.join(format!("lib{dependency}.rlib"));
            let root = program.dependency_root(dependency);
            let flags = self.corpus_flags(program, "rlib", dependency, &library, &externs);
            let compiled = self.compile(&flags, &root, &mut said)?;
            if !compiled {
                return Ok(said.ends(Outcome::CompileFailed));
            }
            externs.extend(["--extern".to_string(), format!("{dependency}={}", library.display())]);
        }
        if !externs.is_empty() {
            externs.extend(["-L".to_string(), format!("dependency={}", libraries.display())]);
        }

        let root = program.file_name();
        let flags = self.corpus_flags(program, "cdylib", &program.name, &module, &externs);
        let compiled = self.compile(&flags, &root, &mut said)?;
        let outcome = if compiled {
            engine.run(&module)?
        } else {
            Outcome::CompileFailed
        };
        Ok(said.ends(outcome))
    }

    /// A plain source file: one rustc session with the file's own flags, whose output goes to a directory
    /// of its own and is never run. The side's extra flags come first, so the file's flags have the last word.
    fn observe_plain(&self, program: &Program) -> Result<Observation, String> {
        let output_directory = self.output_directory.join(format!("{}.out", program.name));
        let _ = fs::remove_dir_all(&output_directory);
        fs::create_dir_all(&output_directory)
            .map_err(|error| format!("cannot create {}: {error}", output_directory.display()))?;
        let mut flags = self.extra_flags.clone();
        flags.extend(program.flags.iter().cloned());
        flags.extend(["--out-dir".to_string(), output_directory.display().to_string()]);

        let mut said = Said::default();
        let compiled = self.compile(&flags, &program.file_name(), &mut said)?;
        let outcome = if compiled {
            Outcome::Compiled
        } else {
            Outcome::CompileFailed
        };
        Ok(said.ends(outcome))
    }

    /// The flags of one crate of a corpus program: the corpus's base flags, the side's, the program's own,
    /// the libraries it may use, its name and where its output goes.
    fn corpus_flags(
        &self,
        program: &Program,
        crate_type: &str,
        crate_name: &str,
        output_file: &Path,
        externs: &[String],
    ) -> Vec<String> {
        let mut flags = corpus::flags_for(crate_type);
        flags.extend(self.extra_flags.iter().cloned());
        flags.extend(program.flags.iter().cloned());
        flags.extend(externs.iter().cloned());
        flags.extend(["--crate-name".to_string(), crate_name.to_string()]);
        flags.extend(["-o".to_string(), output_file.display().to_string()]);
        flags
    }

    /// One rustc session: one crate, with `flags` and the three flags every session of this side has (the
    /// diagnostics' form, the sysroot, the root file). What it said joins `said`: each JSON line of standard
    /// error is a diagnostic, any other line and all of standard output are printed text. Whether it
    /// compiled is returned.
    fn compile(&self, flags: &[String], root: &str, said: &mut Said) -> Result<bool, String> {
        let output = Command::new("rustc")
            .current_dir(&self.source_directory)
            .args(flags)
            .arg("--error-format=json")
            .arg("--sysroot")
            .arg(&self.sysroot)
            .arg(root)
            .output()
            .map_err(|error| format!("cannot start rustc: {error}"))?;

        let printed = String::from_utf8_lossy(&output.stderr);
        for line in printed.lines() {
            if !line.starts_with('{') {
                said.printed.standard_error.extend_from_slice(line.as_bytes());
                said.printed.standard_error.push(b'\n');
                continue;
            }
            let text = if is_native_link_error(line) {
                LINK_ERROR
            } else {
                line
            };
            let diagnostic = match &self.library_source {
                Some((host_prefix, recorded_prefix)) => text.replace(host_prefix, recorded_prefix),
                None => text.to_string(),
            };
            said.diagnostics.push(diagnostic);
        }
        said.printed.standard_output.extend_from_slice(&output.stdout);
        Ok(output.status.success())
    }
}

fn capture(command: &mut Command) -> Result<String, String> {
    let output = command.output().map_err(|error| format!("cannot start {command:?}: {error}"))?;
    if !output.status.success() {
        return Err(format!("{command:?} failed: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
