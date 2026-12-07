//! The program side of the run contract in `contracts/README.md`: where a program finds its input and the artifacts
//! it refers to, and where it leaves its result.
//!
//! ```no_run
//! use wasm_rustc_contracts::{Object, UnitIr};
//! use wasm_rustc_program::Run;
//!
//! let run = Run::contract();
//! let unit: UnitIr = run.input()?;
//! let object = Object(unit.name.into_bytes());
//! run.finish(&object)?;
//! # Ok::<(), wasm_rustc_program::ProgramError>(())
//! ```
//!
//! A program that returns an error from `main` exits with a non-zero status, which the runner records as a fault.
//! A domain failure (a compile error, a link error) is not an error here: it is a result.

use std::error::Error;
use std::fmt;
use std::fs;
use std::io;
use std::path::PathBuf;
use wasm_rustc_contracts::{DecodeError, Kind, Ref, frame, unframe};
use wasm_rustc_digest::Digest;

/// Why a program could not read its input or write its result.
#[derive(Debug)]
pub enum ProgramError {
    /// A file the contract promises could not be read, or an output could not be written.
    Io(PathBuf, io::Error),
    /// An artifact is not of the kind asked for, or does not decode.
    Decode(PathBuf, DecodeError),
    /// A store file's bytes are not the ones its name states.
    Corrupt(PathBuf),
}

impl fmt::Display for ProgramError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(path, error) => write!(out, "{}: {error}", path.display()),
            Self::Decode(path, error) => write!(out, "{}: {error}", path.display()),
            Self::Corrupt(path) => write!(out, "{}: the bytes are not the ones the name states", path.display()),
        }
    }
}

impl Error for ProgramError {}

/// One run's view of the world: `/in`, `/store` and `/out` under a root.
#[derive(Debug, Clone)]
pub struct Run {
    root: PathBuf,
}

impl Run {
    /// The directories of the contract, at `/`. This is what a program under `wasm-rustc-run` uses.
    #[must_use]
    pub fn contract() -> Self {
        Self::under("/")
    }

    /// The same layout under another root, for running a program's logic natively against a prepared directory.
    #[must_use]
    pub fn under(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn read_file(&self, relative: &str) -> Result<(PathBuf, Vec<u8>), ProgramError> {
        let path = self.root.join(relative);
        let bytes = fs::read(&path).map_err(|error| ProgramError::Io(path.clone(), error))?;
        Ok((path, bytes))
    }

    fn write_file(&self, relative: &str, bytes: &[u8]) -> Result<(), ProgramError> {
        let path = self.root.join(relative);
        fs::write(&path, bytes).map_err(|error| ProgramError::Io(path, error))
    }

    /// The root input, as kind `K`.
    ///
    /// # Errors
    ///
    /// [`ProgramError`] when `/in/input` cannot be read or is not a `K`.
    pub fn input<K: Kind>(&self) -> Result<K, ProgramError> {
        let (path, framed) = self.read_file("in/input")?;
        unframe(&framed).map_err(|error| ProgramError::Decode(path, error))
    }

    /// The framed bytes of the task a runner gave a program that it paused part of the way through its work: what
    /// the program is to do from where it stopped, in this instance only. Its tag says which task it is.
    ///
    /// # Errors
    ///
    /// [`ProgramError`] when `/in/task` cannot be read.
    pub fn task(&self) -> Result<Vec<u8>, ProgramError> {
        self.read_file("in/task").map(|(_, framed)| framed)
    }

    /// What a runner gave a program beside its input, under `/in/<name>`, as kind `K`: none when the runner gave
    /// nothing of that name.
    ///
    /// # Errors
    ///
    /// [`ProgramError`] when the file cannot be read or is not a `K`.
    pub fn given<K: Kind>(&self, name: &str) -> Result<Option<K>, ProgramError> {
        let path = self.root.join("in").join(name);
        let framed = match fs::read(&path) {
            Ok(framed) => framed,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(ProgramError::Io(path, error)),
        };
        unframe(&framed).map(Some).map_err(|error| ProgramError::Decode(path, error))
    }

    /// Leaves `value` at `/out/<name>` for the runner to read while the program is paused. The program takes it
    /// away again before it goes on ([`Run::take_away`]): nothing but the result and what it refers to is under
    /// `/out` when a run ends.
    ///
    /// # Errors
    ///
    /// [`ProgramError`] when the value breaks a rule of its kind or the file cannot be written.
    pub fn leave<K: Kind>(&self, name: &str, value: &K) -> Result<(), ProgramError> {
        let relative = format!("out/{name}");
        let framed = frame(value).map_err(|error| ProgramError::Decode(self.root.join(&relative), error))?;
        self.write_file(&relative, &framed)
    }

    /// Takes away what [`Run::leave`] left at `/out/<name>`, if anything was.
    ///
    /// # Errors
    ///
    /// [`ProgramError`] when the file is there and cannot be removed.
    pub fn take_away(&self, name: &str) -> Result<(), ProgramError> {
        let path = self.root.join("out").join(name);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(ProgramError::Io(path, error)),
        }
    }

    /// The framed bytes of an artifact in the input's closure, checked against the digest.
    ///
    /// # Errors
    ///
    /// [`ProgramError`] when the store view does not hold it or holds other bytes.
    pub fn read_framed(&self, digest: Digest) -> Result<Vec<u8>, ProgramError> {
        let name = digest.to_string();
        let (path, framed) = self.read_file(&format!("store/{}/{name}", &name[..2]))?;
        if Digest::of(&framed) != digest {
            return Err(ProgramError::Corrupt(path));
        }
        Ok(framed)
    }

    /// The artifact a reference names.
    ///
    /// # Errors
    ///
    /// As [`Run::read_framed`], and [`ProgramError::Decode`] when it is not a `K`.
    pub fn read<K: Kind>(&self, reference: Ref<K>) -> Result<K, ProgramError> {
        let framed = self.read_framed(reference.digest())?;
        let path = self.root.join("store").join(reference.digest().to_string());
        unframe(&framed).map_err(|error| ProgramError::Decode(path, error))
    }

    /// Stages an artifact the result will refer to, and answers the reference to put in the result.
    ///
    /// # Errors
    ///
    /// [`ProgramError`] when the value breaks a rule of its kind or the file cannot be written.
    pub fn stage<K: Kind>(&self, value: &K) -> Result<Ref<K>, ProgramError> {
        let framed = frame(value).map_err(|error| ProgramError::Decode(self.root.join("out/staged"), error))?;
        let digest = Digest::of(&framed);
        self.write_file(&format!("out/staged/{digest}"), &framed)?;
        Ok(Ref::new(digest))
    }

    /// Writes the root result. Call it once, last.
    ///
    /// # Errors
    ///
    /// [`ProgramError`] when the value breaks a rule of its kind or the file cannot be written.
    pub fn finish<K: Kind>(&self, value: &K) -> Result<(), ProgramError> {
        let framed = frame(value).map_err(|error| ProgramError::Decode(self.root.join("out/result"), error))?;
        self.write_file("out/result", &framed)
    }
}
