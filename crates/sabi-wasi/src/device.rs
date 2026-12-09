//! Host-provided virtual stream devices mounted in [`crate::Files`].
//!
//! A device appears as a character device node opened via normal `wasi_snapshot_preview1::path_open` and accessed
//! through `fd_write`, `fd_read`, and `fd_close`, keeping guests 100% pure WASI (`wasi_only = true`).

use crate::errno::Errno;
use std::fmt;

/// Virtual entry name placed under [`crate::Files::ROOT`] when a host provides native proc-macro execution.
pub const MACRO_HOST_PATH: &str = "macro-host";

/// Factory for a host-backed virtual stream device. Each `path_open` opens an independent [`HostStream`] so
/// concurrent or nested guest sessions never interfere.
pub trait StreamFactory: Send + Sync + fmt::Debug {
    /// Opens one fresh stream for a newly opened file descriptor.
    fn open(&self) -> Result<Box<dyn HostStream>, Errno>;
}

/// One open host-backed bidirectional byte stream behind a WASI file descriptor.
pub trait HostStream: Send + Sync {
    /// Writes bytes from the guest to the host stream, returning the number of bytes accepted.
    fn write(&mut self, bytes: &[u8]) -> Result<usize, Errno>;

    /// Reads bytes from the host stream into `into`, returning 0 at end-of-stream.
    fn read(&mut self, into: &mut [u8]) -> Result<usize, Errno>;
}
