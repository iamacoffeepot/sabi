//! What the runner remembers: the result each program and input last ran to, and the answer each task key was last
//! answered with, each in a small file of its own under `<store>/.remembered`.
//!
//! The run log records the same events and is not where they are looked up. A lookup there read every line the
//! store had ever logged, once for each run, so the runs of a suite slowed as the log grew and waited on one
//! another for the one file. A lookup here opens the file named by what is asked for, whatever else the store
//! has run.
//!
//! A file holds one digest as hex. It is written beside its place and renamed there, so a reader sees a whole
//! file or none, and the latest writer wins, as the latest line of the log did. Nothing is synced: a file a crash
//! cut short does not hold a whole digest, and is read as nothing remembered.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process;
use std::str;
use std::sync::atomic::{AtomicU64, Ordering};
use wasm_rustc_digest::Digest;
use wasm_rustc_store::Store;

/// Tells apart the files this process is writing beside their places.
static NEXT_PARTIAL: AtomicU64 = AtomicU64::new(0);

/// What the runner of one store remembers.
pub struct Remembered {
    root: PathBuf,
}

impl Remembered {
    /// What is remembered beside `store`'s artifacts.
    pub(crate) fn of(store: &Store) -> Self {
        Self { root: store.root().join(".remembered") }
    }

    /// The result the pair last ran to: none when it has not run to a result.
    ///
    /// # Errors
    ///
    /// When the file system refuses.
    pub(crate) fn result(&self, program: Digest, input: Digest) -> io::Result<Option<Digest>> {
        kept(&self.of_run(program, input))
    }

    /// Remembers that the pair ran to `result`.
    ///
    /// # Errors
    ///
    /// When the file system refuses.
    pub(crate) fn keep_result(&self, program: Digest, input: Digest, result: Digest) -> io::Result<()> {
        keep(&self.of_run(program, input), result)
    }

    /// The answer last remembered under each of `keys`: a key no task has been answered under is not among them.
    ///
    /// # Errors
    ///
    /// When the file system refuses.
    pub(crate) fn answers(&self, keys: &BTreeSet<Digest>) -> io::Result<BTreeMap<Digest, Digest>> {
        let mut answers = BTreeMap::new();
        for key in keys {
            if let Some(answer) = kept(&self.of_task(*key))? {
                answers.insert(*key, answer);
            }
        }
        Ok(answers)
    }

    /// Remembers that a task was answered with `answer` under `key`.
    ///
    /// # Errors
    ///
    /// When the file system refuses.
    pub(crate) fn keep_answer(&self, key: Digest, answer: Digest) -> io::Result<()> {
        keep(&self.of_task(key), answer)
    }

    /// A program's inputs share a directory, which holds as many files as the program has had inputs.
    fn of_run(&self, program: Digest, input: Digest) -> PathBuf {
        self.root.join("run").join(program.to_string()).join(input.to_string())
    }

    /// Task keys are spread over directories as the store's artifacts are, by their first byte.
    fn of_task(&self, key: Digest) -> PathBuf {
        let name = key.to_string();
        self.root.join("task").join(&name[..2]).join(name)
    }
}

/// The digest the file at `path` holds: none when there is no file, or it does not hold a whole digest.
fn kept(path: &Path) -> io::Result<Option<Digest>> {
    match fs::read(path) {
        Ok(bytes) => Ok(str::from_utf8(&bytes).ok().and_then(Digest::from_hex)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Leaves `digest` at `path`, in place of whatever the file held.
fn keep(path: &Path, digest: Digest) -> io::Result<()> {
    let Some(directory) = path.parent() else {
        return Err(io::Error::other("a remembered digest has no directory to be kept in"));
    };
    fs::create_dir_all(directory)?;

    let partial =
        directory.join(format!(".partial-{}-{}", process::id(), NEXT_PARTIAL.fetch_add(1, Ordering::Relaxed)));
    fs::write(&partial, digest.hex())?;
    fs::rename(&partial, path)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::Remembered;
    use std::collections::{BTreeMap, BTreeSet};
    use std::env;
    use std::fs;
    use std::path::PathBuf;
    use wasm_rustc_digest::Digest;

    /// What an empty directory remembers, under the build's own directory and never the system's.
    fn empty(name: &str) -> Remembered {
        let target = env::var_os("CARGO_TARGET_DIR")
            .map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"), PathBuf::from);
        let root = target.join("wasm-rustc-run-remembered-tests").join(name);
        let _ = fs::remove_dir_all(&root);
        Remembered { root }
    }

    #[test]
    fn a_result_is_remembered_under_its_pair_and_the_latest_wins() {
        // Catches a result found under half its name (another input of the program, or the pair turned round), and
        // a second result for a pair that leaves the first in place.
        let (program, input, other_input) = (Digest::of(b"program"), Digest::of(b"input"), Digest::of(b"other"));
        let (first, second) = (Digest::of(b"first"), Digest::of(b"second"));
        let remembered = empty("pair");
        remembered.keep_result(program, input, first).unwrap();
        remembered.keep_result(program, input, second).unwrap();

        assert_eq!(remembered.result(program, input).unwrap(), Some(second));
        assert_eq!(remembered.result(program, other_input).unwrap(), None);
        assert_eq!(remembered.result(input, program).unwrap(), None);
    }

    #[test]
    fn an_answer_is_remembered_under_its_key_alone() {
        // Catches a task's answer found as the result of a run, or a run's result found as an answer, when a key
        // and a program are the same digest: the two are names of different things.
        let (key, other_key, answer, result) =
            (Digest::of(b"key"), Digest::of(b"other key"), Digest::of(b"answer"), Digest::of(b"result"));
        let remembered = empty("key");
        remembered.keep_answer(key, answer).unwrap();
        remembered.keep_result(other_key, key, result).unwrap();

        let asked = BTreeSet::from([key, other_key]);
        assert_eq!(remembered.answers(&asked).unwrap(), BTreeMap::from([(key, answer)]));
        assert_eq!(remembered.result(key, key).unwrap(), None);
    }

    #[test]
    fn a_file_cut_short_remembers_nothing() {
        // Catches a file a crash left without its bytes read as an error on every later run of the pair, which
        // would stop the pair from ever running again, or read as some digest.
        let (program, input, result) = (Digest::of(b"program"), Digest::of(b"input"), Digest::of(b"result"));
        let remembered = empty("cut");
        remembered.keep_result(program, input, result).unwrap();
        let place = remembered.of_run(program, input);
        fs::write(&place, &result.hex()[..40]).unwrap();
        assert_eq!(remembered.result(program, input).unwrap(), None);

        fs::write(&place, "").unwrap();
        assert_eq!(remembered.result(program, input).unwrap(), None);

        remembered.keep_result(program, input, result).unwrap();
        assert_eq!(remembered.result(program, input).unwrap(), Some(result));
    }
}
