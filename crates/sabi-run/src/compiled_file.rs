//! The file of a program's compiled form, and whether it is still the one the runner wrote.
//!
//! Wasmtime takes a compiled module on trust: it checks the header and runs the machine code after it. A file whose
//! bytes were lost or changed on disk was therefore run as it was, and the runner crashed. So each file has a record
//! beside it with the digest of what was written, and the file's standing then. A file that stands as recorded is
//! opened without being read, as it has to be: the analyse module's is over 200 MB. Any other is read and hashed
//! first, such as one that was copied with its store.

use sabi_digest::Digest;
use sabi_store::Standing;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_PARTIAL: AtomicU64 = AtomicU64::new(0);

fn record_of(path: &Path) -> PathBuf {
    path.with_extension("written")
}

/// Writes `bytes` at `path`, in place of whatever is there, and its record. The bytes are on the disk before the file
/// has its name, so a crash leaves the whole file or none.
pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let partial =
        path.with_extension(format!("{}-{}.partial", process::id(), NEXT_PARTIAL.fetch_add(1, Ordering::Relaxed)));
    let mut file = fs::File::create(&partial)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&partial, path)?;
    record(path, Digest::of(bytes))
}

/// Whether the file at `path` holds what [`write`] put there.
pub fn is_whole(path: &Path) -> bool {
    let Some(standing) = Standing::of(path) else {
        return false;
    };
    let Ok(record_text) = fs::read_to_string(record_of(path)) else {
        return false;
    };
    let Some((digest, recorded)) = record_text.split_once(' ') else {
        return false;
    };
    if recorded == standing.text {
        return true;
    }

    let written = Digest::from_hex(digest);
    let found = fs::read(path).ok().map(|bytes| Digest::of(&bytes));
    let whole = written.is_some() && written == found;
    if let Some(digest) = written
        && whole
    {
        // The record only saves the next reading: a store that cannot be written to is still read.
        let _ = record(path, digest);
    }
    whole
}

/// Removes the file and its record.
pub fn remove(path: &Path) -> io::Result<()> {
    for file in [path.to_path_buf(), record_of(path)] {
        match fs::remove_file(file) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

fn record(path: &Path, digest: Digest) -> io::Result<()> {
    let standing = Standing::of(path).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
    let partial = path.with_extension(format!(
        "{}-{}.written-partial",
        process::id(),
        NEXT_PARTIAL.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&partial, format!("{digest} {}", standing.text))?;
    fs::rename(&partial, record_of(path))
}
