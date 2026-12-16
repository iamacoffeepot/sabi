//! What the file system says of a file without reading it, to tell whether it is still the file once read.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// A file's inode, size and change time. Changing a file's bytes, replacing it, or touching its mode moves the change
/// time, which no program can set, so a file whose standing is the one it had when its bytes were checked still holds
/// those bytes.
pub struct Standing {
    /// The standing as one line of a kept record writes it.
    pub text: String,
    /// When the file last changed, in seconds since 1970.
    pub changed_secs: i64,
}

impl Standing {
    /// The standing of the file at `path`: none when there is no such file.
    #[must_use]
    pub fn of(path: &Path) -> Option<Self> {
        let found = fs::metadata(path).ok()?;
        let text = format!("{} {} {} {}", found.ino(), found.size(), found.ctime(), found.ctime_nsec());
        Some(Self { text, changed_secs: found.ctime() })
    }
}
