//! The snapshot file: its name, and a header naming the program and set it is of, the memory's size, the fuel
//! burned, the kept globals and the runs of kept pages, followed by the pages from a page boundary of the file.

use super::{Made, PAGE_BYTES};
use crate::engine::{self, Limits};
use std::fs;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use wasm_rustc_digest::Digest;

/// Written first in every snapshot file; raise the number when the format or what it keeps changes.
const MAGIC: &[u8] = b"wasm-rustc-snapshot-2\n";

/// The bytes of the two digests the header names, each as hexadecimal text.
const DIGESTS_BYTES: usize = 128;

/// The value of a kept global.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kept {
    I32(i32),
    I64(i64),
}

/// A kept state, as its file's header states it: what a fresh instance is given before its second step.
pub struct Snapshot {
    pub(super) path: PathBuf,
    pub(super) set: Digest,
    pub(super) memory_bytes: u64,
    pub(super) fuel_burned: u64,
    pub(super) globals: Vec<(String, Kept)>,
    /// Runs of pages that differ from a fresh instance's memory: first page and count.
    pub(super) runs: Vec<(u32, u32)>,
    /// Where in the file the first run's pages start.
    pub(super) data_offset: u64,
}

/// The name of the snapshot of `program` on `set`, without its extension: every input of the state it keeps. A
/// fuelled run's state differs from a plain one's only in the fuel burned, but the compiled code differs, so each
/// has its own; the engine's settings revision names the rest of the engine.
pub fn name(program: Digest, set: Digest, limits: Limits) -> String {
    let fuelled = if limits.fuel.is_some() {
        "fuel"
    } else {
        "plain"
    };
    format!("{program}-{set}-{fuelled}-r{}", engine::SETTINGS_REVISION)
}

/// Writes `made`, the state of `program` after its first step on `set`, to `path`.
pub fn write(path: &Path, program: Digest, set: Digest, made: &Made) -> io::Result<()> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for (index, _) in &made.pages {
        match runs.last_mut() {
            Some((first, count)) if *first + *count == *index => *count += 1,
            _ => runs.push((*index, 1)),
        }
    }
    let mut file = io::BufWriter::new(fs::File::create(path)?);
    file.write_all(MAGIC)?;
    file.write_all(program.to_string().as_bytes())?;
    file.write_all(set.to_string().as_bytes())?;
    file.write_all(&made.memory_bytes.to_le_bytes())?;
    file.write_all(&made.fuel_burned.to_le_bytes())?;
    file.write_all(&count(made.globals.len())?.to_le_bytes())?;
    for (name, value) in &made.globals {
        let (kind, bits) = match value {
            Kept::I32(value) => (0u8, u64::from(value.cast_unsigned())),
            Kept::I64(value) => (1u8, value.cast_unsigned()),
        };
        file.write_all(&count(name.len())?.to_le_bytes())?;
        file.write_all(name.as_bytes())?;
        file.write_all(&[kind])?;
        file.write_all(&bits.to_le_bytes())?;
    }
    file.write_all(&count(runs.len())?.to_le_bytes())?;
    for (first, count) in &runs {
        file.write_all(&first.to_le_bytes())?;
        file.write_all(&count.to_le_bytes())?;
    }
    // The pages start on a page boundary of the file, so that a run of them can be mapped from it.
    let written = file.stream_position()?;
    let padding = written.next_multiple_of(PAGE_BYTES as u64) - written;
    io::copy(&mut io::repeat(0).take(padding), &mut file)?;
    for (_, page) in &made.pages {
        file.write_all(page)?;
    }
    file.flush()?;
    file.into_inner().map_err(io::IntoInnerError::into_error)?.sync_all()
}

fn count(length: usize) -> io::Result<u32> {
    u32::try_from(length).map_err(io::Error::other)
}

impl Snapshot {
    /// The library set whose state this is.
    #[must_use]
    pub const fn set(&self) -> Digest {
        self.set
    }

    /// The header of the snapshot file at `path`, which must be of `program` and `set`; its pages are given to an
    /// instance's memory by [`Snapshot::give`].
    pub fn read(path: &Path, program: Digest, set: Digest) -> io::Result<Self> {
        let mut file = io::BufReader::new(fs::File::open(path)?);
        let mut magic = vec![0; MAGIC.len()];
        file.read_exact(&mut magic)?;
        if magic != MAGIC {
            return Err(io::Error::other("not a snapshot of this format"));
        }
        let mut digests = [0; DIGESTS_BYTES];
        file.read_exact(&mut digests)?;
        let named = [program.to_string(), set.to_string()].concat();
        if digests.as_slice() != named.as_bytes() {
            return Err(io::Error::other("the snapshot is of another program or set than its name states"));
        }
        let memory_bytes = read_u64(&mut file)?;
        let fuel_burned = read_u64(&mut file)?;
        let mut globals = Vec::new();
        for _ in 0..read_u32(&mut file)? {
            let mut name = vec![0; read_u32(&mut file)? as usize];
            file.read_exact(&mut name)?;
            let name = String::from_utf8(name).map_err(io::Error::other)?;
            let mut kind = [0];
            file.read_exact(&mut kind)?;
            let bits = read_u64(&mut file)?;
            let value = match kind[0] {
                0 => Kept::I32(u32::try_from(bits).map_err(io::Error::other)?.cast_signed()),
                1 => Kept::I64(bits.cast_signed()),
                _ => return Err(io::Error::other("a global of unknown kind")),
            };
            globals.push((name, value));
        }
        let mut runs = Vec::new();
        for _ in 0..read_u32(&mut file)? {
            runs.push((read_u32(&mut file)?, read_u32(&mut file)?));
        }
        let data_offset = file.stream_position()?.next_multiple_of(PAGE_BYTES as u64);
        let pages: u64 = runs.iter().map(|(_, count)| u64::from(*count)).sum();
        let expected = data_offset + pages * PAGE_BYTES as u64;
        if fs::metadata(path)?.len() != expected {
            return Err(io::Error::other("the snapshot's length is not the one its header states"));
        }
        Ok(Self { path: path.to_path_buf(), set, memory_bytes, fuel_burned, globals, runs, data_offset })
    }
}

fn read_u32(file: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0; 4];
    file.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_u64(file: &mut impl Read) -> io::Result<u64> {
    let mut bytes = [0; 8];
    file.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}
