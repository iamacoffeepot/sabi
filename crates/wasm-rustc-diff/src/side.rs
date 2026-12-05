//! A side of a comparison: where an observation of a program comes from.

use std::fs;
use std::path::{Path, PathBuf};

use crate::corpus::Program;
use crate::engine::Engine;
use crate::native::Native;
use crate::observation::Observation;
use crate::pipeline::Pipeline;

/// Where the programs a side observes are: the directory of their source, the target they are compiled
/// for, and the directory of recorded references when there is one (a plain source file has none).
pub struct Sources {
    pub directory: PathBuf,
    pub target: String,
    pub references: Option<PathBuf>,
}

pub enum Side {
    /// The observations recorded from native rustc, read from the corpus's reference directory.
    Reference { directory: PathBuf },
    /// Native rustc of the version under test, compiling now.
    Native(Native),
    /// The programs, driven by `wasm-rustc-pipe`.
    Pipeline(Pipeline),
}

pub fn reference_file(directory: &Path, program: &Program) -> PathBuf {
    directory.join(format!("{}.txt", program.name))
}

impl Side {
    /// Reads a side as written on the command line: `reference`, `native` followed by extra rustc flags
    /// (`native-with-library-source` when the other side's libraries carry their source text), or
    /// `pipeline` followed by a programs file and extra rustc flags (`pipeline-twice` runs every program
    /// twice and makes a result that differs between the two runs an error of the side).
    pub fn parse(text: &str, sources: &Sources, rust_version: &str, work: &Path) -> Result<Self, String> {
        let mut words = text.split_whitespace();
        let kind = words.next().unwrap_or("");
        let flags: Vec<String> = words.map(str::to_string).collect();
        match kind {
            "reference" if flags.is_empty() => sources.references.as_ref().map_or_else(
                || Err("a plain source file has no recorded reference: use `native` or `pipeline`".to_string()),
                |directory| Ok(Self::Reference { directory: directory.clone() }),
            ),
            "native" | "native-with-library-source" => {
                let with_library_source = kind == "native-with-library-source";
                let native = Native::prepare(
                    &sources.directory,
                    &sources.target,
                    rust_version,
                    &flags,
                    with_library_source,
                    work,
                )?;
                Ok(Self::Native(native))
            }
            "pipeline" | "pipeline-twice" => match flags.split_first() {
                Some((programs_file, flags)) => {
                    let twice = kind == "pipeline-twice";
                    let pipeline = Pipeline::prepare(&sources.directory, programs_file, flags, twice, work)?;
                    Ok(Self::Pipeline(pipeline))
                }
                None => Err("the pipeline side is `pipeline <programs file> [rustc flags]`".to_string()),
            },
            _ => Err(format!(
                "unknown side `{text}`: use `reference`, `native [flags]`, `native-with-library-source [flags]` or `pipeline <programs file> [flags]`"
            )),
        }
    }

    pub fn observe(&self, program: &Program, engine: &Engine) -> Result<Observation, String> {
        match self {
            Self::Reference { directory } => {
                let path = reference_file(directory, program);
                let text = fs::read_to_string(&path)
                    .map_err(|error| format!("no reference at {}: {error}", path.display()))?;
                Observation::from_text(&text).map_err(|error| format!("{}: {error}", path.display()))
            }
            Self::Native(native) => native.observe(program, engine),
            Self::Pipeline(pipeline) => pipeline.observe(program, engine),
        }
    }
}
