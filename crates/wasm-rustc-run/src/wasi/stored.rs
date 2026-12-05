//! A store artifact as a file the program reads: its bytes stay in the store's host file and are read on demand.

use std::fs;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use wasm_rustc_wasi::{Content, Errno, Reading};

/// One artifact of the store, by the host file that holds its framed bytes.
#[derive(Debug)]
pub struct Stored {
    path: PathBuf,
    size_bytes: u64,
}

impl Stored {
    /// The artifact whose framed bytes are the `size_bytes` bytes of the file at `path`.
    pub fn new(path: PathBuf, size_bytes: u64) -> Self {
        Self { path, size_bytes }
    }
}

impl Content for Stored {
    fn size_bytes(&self) -> u64 {
        self.size_bytes
    }

    // The host file is open for as long as the program's descriptor is, so a link over a thousand objects holds
    // only as many host files as the program holds open at once.
    fn open(&self) -> Result<Box<dyn Reading>, Errno> {
        let file = fs::File::open(&self.path).map_err(|_| Errno::IO)?;
        Ok(Box::new(Open(file)))
    }
}

/// The host file of an artifact, open at one of the program's descriptors.
struct Open(fs::File);

impl Reading for Open {
    fn read_at(&mut self, offset: u64, into: &mut [u8]) -> Result<usize, Errno> {
        self.0.read_at(into, offset).map_err(|_| Errno::IO)
    }
}
