//! The corpus on disk: which programs there are, what each says it expects, and how each is compiled.

use std::fs;
use std::path::{Path, PathBuf};

/// The target every corpus program is compiled for.
pub const TARGET: &str = "wasm32-unknown-unknown";

/// The file every program shares; it is not a program.
const SUPPORT_FILE: &str = "support.rs";

/// What a program's first line (`//@ expect: ...`) says native rustc must observe.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Expectation {
    Returns,
    Traps,
    Fails,
}

impl Expectation {
    pub fn word(self) -> &'static str {
        match self {
            Self::Returns => "returns",
            Self::Traps => "traps",
            Self::Fails => "fails",
        }
    }
}

/// What a program is made of, and so how it is compiled and what is observed of it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Layout {
    /// A program of the corpus: `<name>.rs` beside `support.rs`, a `cdylib` compiled with the corpus's
    /// base flags and run in the engine through `rp_main`.
    Corpus,
    /// One plain source file (`wasm-rustc-diff file`), compiled with exactly the flags given and never run:
    /// whether it compiles, and what the compiler says.
    Plain {
        /// The file's name inside its directory, which is the directory rustc runs in.
        root: String,
        /// Whether the pipeline's source tree is the file's whole directory (a file with `mod` items in
        /// sibling files needs them) or the file alone.
        whole_directory: bool,
    },
}

pub struct Program {
    pub name: String,
    pub layout: Layout,
    pub expectation: Expectation,
    /// The rustc flags of the program's own `//@ flags:` line, empty when it has none. They follow the
    /// base flags and a side's extra flags, so a program that is about a flag keeps it on every side.
    pub flags: Vec<String>,
    /// The library crates of the program's `//@ dependencies:` line, in the order they are compiled:
    /// each is `src/<program>/<crate>/lib.rs`, may use the ones before it, and is a direct dependency
    /// of every crate after it and of the program.
    pub dependencies: Vec<String>,
}

/// Whether `flags` hold `name`, as a word of its own or as `name=value`.
fn has_flag(flags: &[String], name: &str) -> bool {
    flags.iter().any(|flag| flag == name || flag.strip_prefix(name).is_some_and(|rest| rest.starts_with('=')))
}

impl Program {
    pub fn file_name(&self) -> String {
        match &self.layout {
            Layout::Corpus => format!("{}.rs", self.name),
            Layout::Plain { root, .. } => root.clone(),
        }
    }

    /// A plain source file with its flags, as native rustc would be given them. Nothing is added to
    /// them but a crate name when they hold none: native rustc takes it from the file name, and the
    /// pipeline must be told. The target must be among them, because without it native rustc takes the
    /// host. The crate type need not be: both sides read a `#![crate_type]` attribute, or make a `bin`
    /// (the pipeline from the types analyse resolved, `wasm-rustc-pipe`'s `crate_end`).
    pub fn plain(file: &Path, mut flags: Vec<String>, whole_directory: bool) -> Result<Self, String> {
        let root = file
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .ok_or_else(|| format!("{} names no file", file.display()))?;
        let name = root.strip_suffix(".rs").unwrap_or(&root).to_string();
        if !has_flag(&flags, "--target") {
            return Err("a plain source file needs `--target` among its flags".to_string());
        }
        if !has_flag(&flags, "--crate-name") {
            flags.extend(["--crate-name".to_string(), name.replace('-', "_")]);
        }
        Ok(Self {
            name,
            layout: Layout::Plain { root, whole_directory },
            // Never read: only `record` reads an expectation, and it takes programs of the corpus.
            expectation: Expectation::Returns,
            flags,
            dependencies: Vec::new(),
        })
    }

    /// The target the flags name, for a plain source file.
    pub fn target(&self) -> Option<&str> {
        let mut words = self.flags.iter();
        while let Some(word) = words.next() {
            if word == "--target" {
                return words.next().map(String::as_str);
            }
            if let Some(target) = word.strip_prefix("--target=") {
                return Some(target);
            }
        }
        None
    }

    /// A dependency's root file, as a path inside the corpus's source directory.
    pub fn dependency_root(&self, dependency: &str) -> String {
        format!("{}/{dependency}/lib.rs", self.name)
    }
}

pub struct Corpus {
    root: PathBuf,
}

impl Corpus {
    pub fn new(root: &Path) -> Self {
        Self { root: root.to_path_buf() }
    }

    /// The directory rustc runs in, so the paths in its diagnostics are the program's file name alone.
    pub fn source_directory(&self) -> PathBuf {
        self.root.join("src")
    }

    /// References belong to one Rust version, so they live in a directory named by it.
    pub fn reference_directory(&self, rust_version: &str) -> PathBuf {
        self.root.join("reference").join(rust_version)
    }

    /// Every program in name order, or only the named ones.
    pub fn programs(&self, only: &[String]) -> Result<Vec<Program>, String> {
        let directory = self.source_directory();
        let entries =
            fs::read_dir(&directory).map_err(|error| format!("cannot list {}: {error}", directory.display()))?;
        let mut names = Vec::new();
        for entry in entries {
            let file_name = entry.map_err(|error| error.to_string())?.file_name().to_string_lossy().into_owned();
            let is_program = Path::new(&file_name).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("rs"))
                && file_name != SUPPORT_FILE;
            if is_program {
                names.push(file_name.trim_end_matches(".rs").to_string());
            }
        }
        names.sort();

        for wanted in only {
            if !names.contains(wanted) {
                return Err(format!("no corpus program named `{wanted}` in {}", directory.display()));
            }
        }
        names.retain(|name| only.is_empty() || only.contains(name));
        names.into_iter().map(|name| self.program(name)).collect()
    }

    fn program(&self, name: String) -> Result<Program, String> {
        let path = self.source_directory().join(format!("{name}.rs"));
        let text = fs::read_to_string(&path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let first_line = text.lines().next().unwrap_or("");
        let expectation = match first_line.strip_prefix("//@ expect: ") {
            Some("returns") => Expectation::Returns,
            Some("traps") => Expectation::Traps,
            Some("fails") => Expectation::Fails,
            _ => {
                return Err(format!(
                    "{}: the first line must be `//@ expect: returns`, `traps` or `fails`",
                    path.display()
                ));
            }
        };
        // The lines after the first that begin `//@ `, in any order, each at most once in effect.
        let directive = |key: &str| -> Vec<String> {
            text.lines()
                .skip(1)
                .take_while(|line| line.starts_with("//@ "))
                .filter_map(|line| line.strip_prefix("//@ ")?.strip_prefix(key)?.strip_prefix(": "))
                .flat_map(|words| words.split_whitespace().map(str::to_string))
                .collect()
        };
        let flags = directive("flags");
        let dependencies = directive("dependencies");
        Ok(Program { name, layout: Layout::Corpus, expectation, flags, dependencies })
    }
}

/// The options every crate of a program is compiled with, as rustc flags; a side may add flags after
/// these. The program itself is a `cdylib`, a dependency of it an `rlib`.
pub fn flags_for(crate_type: &str) -> Vec<String> {
    let flags = [
        "--edition",
        "2024",
        "--crate-type",
        crate_type,
        "--target",
        TARGET,
        "-C",
        "panic=abort",
        "-C",
        "opt-level=2",
        "--check-cfg",
        "cfg(rp_break)",
    ];
    flags.iter().map(ToString::to_string).collect()
}
