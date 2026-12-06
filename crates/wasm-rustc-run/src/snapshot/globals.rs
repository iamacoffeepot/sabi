//! How many mutable globals a module declares or imports, read from its sections: a snapshot keeps only the
//! exported ones, so a module with any other cannot be snapshotted.

use std::fs;
use std::io::{self, Read};
use std::path::Path;
use wasm_rustc_contracts::TAG_BYTES;

/// The bytes of a module's header, its magic number and version.
const HEADER_BYTES: usize = 8;

/// How many mutable globals the module at `path` (a framed `Module` artifact) declares or imports: read from its
/// global and import sections, which come before its code.
pub fn declared_mutable_globals(path: &Path) -> io::Result<usize> {
    let mut file = io::BufReader::new(fs::File::open(path)?);
    let mut skipped = vec![0; TAG_BYTES + HEADER_BYTES];
    file.read_exact(&mut skipped)?;
    let mut count = 0;
    loop {
        let mut id = [0];
        if file.read(&mut id)? == 0 {
            return Ok(count);
        }
        let size = usize::try_from(leb(&mut file)?).map_err(io::Error::other)?;
        let mut section = vec![0; size];
        file.read_exact(&mut section)?;
        let mut bytes = section.as_slice();
        match id[0] {
            2 => {
                for _ in 0..leb(&mut bytes)? {
                    count += usize::from(import(&mut bytes)?);
                }
            }
            6 => {
                for _ in 0..leb(&mut bytes)? {
                    value_type(&mut bytes)?;
                    count += usize::from(byte(&mut bytes)? == 1);
                    constant(&mut bytes)?;
                }
            }
            // The code section: no global is declared after it.
            10 => return Ok(count),
            _ => {}
        }
    }
}

/// Reads one import; true when it is a mutable global.
fn import(bytes: &mut &[u8]) -> io::Result<bool> {
    for _ in 0..2 {
        let length = usize::try_from(leb(bytes)?).map_err(io::Error::other)?;
        *bytes = bytes.get(length..).ok_or_else(|| io::Error::other("a short import"))?;
    }
    match byte(bytes)? {
        0 => drop(leb(bytes)?),
        1 => {
            byte(bytes)?;
            limits(bytes)?;
        }
        2 => limits(bytes)?,
        3 => {
            value_type(bytes)?;
            return Ok(byte(bytes)? == 1);
        }
        // A tag: its attribute, then its type.
        4 => {
            byte(bytes)?;
            leb(bytes)?;
        }
        kind => return Err(io::Error::other(format!("an import of kind {kind}"))),
    }
    Ok(false)
}

fn byte(bytes: &mut &[u8]) -> io::Result<u8> {
    let (first, rest) = bytes.split_first().ok_or_else(|| io::Error::other("a short section"))?;
    *bytes = rest;
    Ok(*first)
}

fn leb(bytes: &mut impl Read) -> io::Result<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let mut next = [0];
        bytes.read_exact(&mut next)?;
        value |= u64::from(next[0] & 0x7f) << shift;
        if next[0] < 0x80 {
            return Ok(value);
        }
    }
    Err(io::Error::other("a LEB128 number too long"))
}

fn limits(bytes: &mut &[u8]) -> io::Result<()> {
    let flags = byte(bytes)?;
    leb(bytes)?;
    if flags & 1 == 1 {
        leb(bytes)?;
    }
    Ok(())
}

/// A numeric or vector value type; a global of a reference type is refused, as a snapshot cannot keep it.
fn value_type(bytes: &mut &[u8]) -> io::Result<()> {
    match byte(bytes)? {
        0x7b..=0x7f => Ok(()),
        other => Err(io::Error::other(format!("a global of value type {other:#x}"))),
    }
}

/// A constant expression, to its `end`.
fn constant(bytes: &mut &[u8]) -> io::Result<()> {
    loop {
        match byte(bytes)? {
            0x0b => return Ok(()),
            0x41 | 0x42 | 0x23 | 0xd2 => drop(leb(bytes)?),
            0x43 => *bytes = bytes.get(4..).ok_or_else(|| io::Error::other("a short constant"))?,
            0x44 => *bytes = bytes.get(8..).ok_or_else(|| io::Error::other("a short constant"))?,
            0x6a | 0x6b | 0x6c | 0x7c | 0x7d | 0x7e => {}
            other => return Err(io::Error::other(format!("a constant instruction {other:#x}"))),
        }
    }
}
