//! The artifact store of contracts v1: `<root>/<first two hex digits>/<64 hex digits>` holds an artifact's framed
//! bytes, written once and never changed.

mod archive;
mod kept;
mod standing;
mod tree;

pub use archive::{Member, members, put_archive};
pub use standing::Standing;
pub use tree::put_source_tree;

use sabi_contracts::{DecodeError, ErasedRef, Kind, Ref, citations, frame, unframe};
use sabi_digest::Digest;
use std::collections::BTreeSet;
use std::env;
use std::error::Error;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

/// Where the experiment's shared store lives when nothing says otherwise.
const DEFAULT_ROOT: &str = "store";

static NEXT_PARTIAL: AtomicU64 = AtomicU64::new(0);

/// Why the store could not answer.
#[derive(Debug)]
pub enum StoreError {
    /// The store holds no artifact of this digest.
    Missing(Digest),
    /// The file named by this digest holds other bytes: the store was changed behind its back.
    Corrupt(Digest),
    /// The artifact's bytes are not a valid artifact of the kind its tag names, or of the kind asked for.
    Decode(Digest, DecodeError),
    /// The file system refused.
    Io(io::Error),
}

impl fmt::Display for StoreError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(digest) => write!(out, "the store holds no artifact {digest}"),
            Self::Corrupt(digest) => {
                write!(
                    out,
                    "the file named {digest} holds other bytes: it is damaged until that artifact is stored again"
                )
            }
            Self::Decode(digest, error) => write!(out, "artifact {digest} does not decode: {error}"),
            Self::Io(error) => write!(out, "store I/O: {error}"),
        }
    }
}

impl Error for StoreError {}

impl From<io::Error> for StoreError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl StoreError {
    /// Whether the artifact is there and is not one this runner's contracts can read: written under a name these
    /// contracts replaced or never listed.
    #[must_use]
    pub fn is_other_contracts(&self) -> bool {
        match self {
            Self::Decode(_, error) => matches!(error, DecodeError::UnknownKind(_)),
            _ => false,
        }
    }
}

/// An artifact store rooted at a directory.
#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    /// The store rooted at `root`.
    #[must_use]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The store named by `SABI_STORE`, defaulting to `./store`.
    #[must_use]
    pub fn from_environment() -> Self {
        let root = env::var_os("SABI_STORE").map_or_else(|| PathBuf::from(DEFAULT_ROOT), PathBuf::from);
        Self::at(root)
    }

    /// The store's root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The file that holds, or would hold, the artifact of this digest.
    #[must_use]
    pub fn path_of(&self, digest: Digest) -> PathBuf {
        let name = digest.to_string();
        self.root.join(&name[..2]).join(name)
    }

    /// Whether the store holds the artifact.
    #[must_use]
    pub fn has(&self, digest: Digest) -> bool {
        self.path_of(digest).is_file()
    }

    /// Stores framed bytes and answers their digest. Storing bytes the store already holds changes nothing, and a
    /// file of that name with other bytes is replaced.
    ///
    /// # Errors
    ///
    /// [`StoreError::Decode`] when the bytes are not a valid artifact of the kind their tag names, and
    /// [`StoreError::Io`] when the file system refuses.
    pub fn put(&self, framed: &[u8]) -> Result<Digest, StoreError> {
        let digest = Digest::of(framed);
        citations(framed).map_err(|error| StoreError::Decode(digest, error))?;

        let path = self.path_of(digest);
        if holds(&path, framed) {
            return Ok(digest);
        }

        // Written to a sibling and renamed, so a reader never sees part of an artifact.
        let directory = path.parent().unwrap_or(&self.root);
        fs::create_dir_all(directory)?;
        let partial =
            directory.join(format!(".partial-{}-{}", process::id(), NEXT_PARTIAL.fetch_add(1, Ordering::Relaxed)));
        let mut file = fs::File::create(&partial)?;
        file.write_all(framed)?;
        file.sync_all()?;
        fs::set_permissions(&partial, fs::Permissions::from_mode(0o444))?;
        fs::rename(&partial, &path)?;
        Ok(digest)
    }

    /// Stores a value of kind `K` and answers a reference to it.
    ///
    /// # Errors
    ///
    /// [`StoreError::Decode`] when the value breaks a rule of its kind, and [`StoreError::Io`] as [`Store::put`].
    pub fn put_kind<K: Kind>(&self, value: &K) -> Result<Ref<K>, StoreError> {
        let framed = frame(value).map_err(|error| StoreError::Decode(Digest::of(&[]), error))?;
        Ok(Ref::new(self.put(&framed)?))
    }

    /// The framed bytes of the artifact, checked against its digest.
    ///
    /// # Errors
    ///
    /// [`StoreError::Missing`] when the store does not hold it, and [`StoreError::Corrupt`] when the file's bytes
    /// are not the ones the digest names.
    pub fn get(&self, digest: Digest) -> Result<Vec<u8>, StoreError> {
        let framed = match fs::read(self.path_of(digest)) {
            Ok(framed) => framed,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(StoreError::Missing(digest)),
            Err(error) => return Err(StoreError::Io(error)),
        };

        if Digest::of(&framed) != digest {
            return Err(StoreError::Corrupt(digest));
        }
        Ok(framed)
    }

    /// The value a reference names.
    ///
    /// # Errors
    ///
    /// As [`Store::get`], and [`StoreError::Decode`] when the artifact is not of kind `K`.
    pub fn get_kind<K: Kind>(&self, reference: Ref<K>) -> Result<K, StoreError> {
        let digest = reference.digest();
        let framed = self.get(digest)?;
        unframe(&framed).map_err(|error| StoreError::Decode(digest, error))
    }

    /// The references in the artifact's payload.
    ///
    /// # Errors
    ///
    /// As [`Store::get`], and [`StoreError::Decode`] when the artifact does not decode as its kind.
    pub fn citations(&self, digest: Digest) -> Result<Vec<ErasedRef>, StoreError> {
        let framed = self.get(digest)?;
        citations(&framed).map_err(|error| StoreError::Decode(digest, error))
    }

    /// The closure of the artifact: itself, and everything reachable through references. The root is read and
    /// checked; the closure of each artifact it cites comes from a kept list when the store has one whose members
    /// all stand unchanged (`kept.rs`), and from a walk that reads and checks every member otherwise.
    ///
    /// # Errors
    ///
    /// As [`Store::citations`] for any artifact read.
    pub fn closure(&self, root: Digest) -> Result<BTreeSet<Digest>, StoreError> {
        let mut reached = BTreeSet::from([root]);
        for reference in self.citations(root)? {
            if !reached.contains(&reference.digest) {
                reached.extend(self.closure_below(reference.digest)?);
            }
        }
        Ok(reached)
    }

    /// The closure by checking every member: a member whose checked record still stands (`kept.rs`) is not read,
    /// and every other member is read, hashed and decoded, and its record written.
    pub(crate) fn walk(&self, root: Digest, walk_started_secs: i64) -> Result<BTreeSet<Digest>, StoreError> {
        let mut reached = BTreeSet::new();
        let mut waiting = vec![root];
        while let Some(digest) = waiting.pop() {
            if !reached.insert(digest) {
                continue;
            }
            waiting.extend(self.checked_citations(digest, walk_started_secs)?);
        }
        Ok(reached)
    }
}

/// Whether the file at `path` holds these bytes. One of another size is not read.
fn holds(path: &Path, bytes: &[u8]) -> bool {
    let same_size = fs::metadata(path).is_ok_and(|found| found.len() == bytes.len() as u64);
    same_size && fs::read(path).is_ok_and(|found| found == bytes)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::{Store, StoreError};
    use sabi_contracts::{Blob, SourceTree};
    use std::path::Path;
    use std::{env, fs, process};

    fn scratch_store(name: &str) -> Store {
        let root = env::temp_dir().join(format!("sabi-store-{name}-{}", process::id()));
        let _ = fs::remove_dir_all(&root);
        Store::at(root)
    }

    /// Puts `bytes` at `path` in place of the read-only file there, as damage to a disk would.
    fn damage(path: &Path, bytes: &[u8]) {
        fs::remove_file(path).unwrap();
        fs::write(path, bytes).unwrap();
    }

    /// Catches a damaged artifact staying in the store for good: every build that reaches it fails, and making it
    /// again changes nothing, because a file of that name is there.
    #[test]
    fn storing_an_artifact_again_replaces_a_damaged_file() {
        let store = scratch_store("damaged");
        let blob = Blob(b"fn main() {}".to_vec());
        let digest = store.put_kind(&blob).unwrap().digest();
        let path = store.path_of(digest);
        let whole = fs::read(&path).unwrap();

        for damaged in [whole[..whole.len() / 2].to_vec(), vec![0; whole.len()]] {
            damage(&path, &damaged);
            assert!(matches!(store.get(digest), Err(StoreError::Corrupt(_))));

            store.put_kind(&blob).unwrap();
            assert_eq!(store.get(digest).unwrap(), whole);
        }
        let _ = fs::remove_dir_all(store.root());
    }

    /// Catches a remembered result being answered when the artifact it names, or one that artifact cites, is gone or
    /// damaged: the run that would make it again is then never made.
    #[test]
    fn an_artifact_is_whole_only_with_everything_it_cites() {
        let store = scratch_store("whole");
        let file = store.put_kind(&Blob(b"fn main() {}".to_vec())).unwrap();
        let mut tree = SourceTree::default();
        tree.files.insert("src/main.rs".to_owned(), file);
        let source = store.put_kind(&tree).unwrap().digest();
        assert!(store.holds_whole(source));

        let path = store.path_of(file.digest());
        let bytes = fs::read(&path).unwrap();
        damage(&path, &vec![0; bytes.len()]);
        assert!(!store.holds_whole(source));

        fs::remove_file(&path).unwrap();
        assert!(!store.holds_whole(source));
        let _ = fs::remove_dir_all(store.root());
    }
}
