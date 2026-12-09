//! Each `wasi_snapshot_preview1` call, as a function of the program's memory and its world. The layouts written
//! here (`fdstat`, `filestat`, `prestat`, `dirent`, `subscription`, `event`) are those of the preview 1 witx.

#![allow(clippy::cast_possible_truncation, reason = "wasi_snapshot_preview1 ABI uses 32-bit offsets and lengths")]

use std::io;
use std::mem;

use crate::errno::{Errno, Outcome};
use crate::files::{File, Node, Reading};
use crate::fixed::STEP_NANOS;
use crate::memory::Memory;
use crate::{Descriptor, Wasi};
use io::{Read, Write};

const FILETYPE_CHARACTER_DEVICE: u8 = 2;
const FILETYPE_DIRECTORY: u8 = 3;
const FILETYPE_REGULAR_FILE: u8 = 4;

/// Every right preview 1 names. The runner decides by what a node is, not by rights, so every descriptor has all.
const ALL_RIGHTS: u64 = (1 << 30) - 1;
const RIGHT_FD_WRITE: u64 = 1 << 6;

const OPEN_CREATE: u32 = 1;
const OPEN_DIRECTORY: u32 = 2;
const OPEN_EXCLUSIVE: u32 = 4;
const OPEN_TRUNCATE: u32 = 8;

const FLAG_APPEND: u32 = 1;

pub fn args_sizes_get<I, O, E>(guest: &mut impl Memory, wasi: &mut Wasi<I, O, E>, count: u32, size: u32) -> Outcome {
    let total_bytes: usize = wasi.arguments.iter().map(|argument| argument.len() + 1).sum();
    guest.write_u32(count, wasi.arguments.len() as u32)?;
    guest.write_u32(size, total_bytes as u32)
}

pub fn args_get<I, O, E>(guest: &mut impl Memory, wasi: &mut Wasi<I, O, E>, pointers: u32, buffer: u32) -> Outcome {
    let mut at = buffer;
    for (index, argument) in wasi.arguments.iter().enumerate() {
        guest.write_u32(pointers.wrapping_add(4 * index as u32), at)?;
        guest.write(at, argument)?;
        guest.write_u8(at.wrapping_add(argument.len() as u32), 0)?;
        at = at.wrapping_add(argument.len() as u32 + 1);
    }
    Ok(())
}

pub fn environ_sizes_get<I, O, E>(guest: &mut impl Memory, wasi: &mut Wasi<I, O, E>, count: u32, size: u32) -> Outcome {
    let total_bytes: usize = wasi.environment.iter().map(|variable| variable.len() + 1).sum();
    guest.write_u32(count, wasi.environment.len() as u32)?;
    guest.write_u32(size, total_bytes as u32)
}

pub fn environ_get<I, O, E>(guest: &mut impl Memory, wasi: &mut Wasi<I, O, E>, pointers: u32, buffer: u32) -> Outcome {
    let mut at = buffer;
    for (index, variable) in wasi.environment.iter().enumerate() {
        guest.write_u32(pointers.wrapping_add(4 * index as u32), at)?;
        guest.write(at, variable)?;
        guest.write_u8(at.wrapping_add(variable.len() as u32), 0)?;
        at = at.wrapping_add(variable.len() as u32 + 1);
    }
    Ok(())
}

pub fn clock_res_get<I, O, E>(guest: &mut impl Memory, _wasi: &mut Wasi<I, O, E>, id: u32, out: u32) -> Outcome {
    if id > 3 {
        return Err(Errno::INVAL);
    }
    guest.write_u64(out, STEP_NANOS)
}

pub fn clock_time_get<I, O, E>(
    guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    id: u32,
    _precision: u64,
    out: u32,
) -> Outcome {
    let now_nanos = wasi.clock.read(id)?;
    guest.write_u64(out, now_nanos)
}

pub fn random_get<I, O, E>(guest: &mut impl Memory, wasi: &mut Wasi<I, O, E>, buffer: u32, len: u32) -> Outcome {
    wasi.random.fill(guest.bytes_mut(buffer, len)?);
    Ok(())
}

pub fn sched_yield<I, O, E>(_guest: &mut impl Memory, _wasi: &mut Wasi<I, O, E>) -> Outcome {
    Ok(())
}

pub fn proc_raise<I, O, E>(_guest: &mut impl Memory, _wasi: &mut Wasi<I, O, E>, _signal: u32) -> Outcome {
    Err(Errno::NOSYS)
}

pub fn fd_close<I, O, E>(_guest: &mut impl Memory, wasi: &mut Wasi<I, O, E>, fd: u32) -> Outcome {
    *wasi.descriptor(fd)? = Descriptor::Closed;
    Ok(())
}

pub fn fd_renumber<I, O, E>(_guest: &mut impl Memory, wasi: &mut Wasi<I, O, E>, from: u32, to: u32) -> Outcome {
    wasi.descriptor(to)?;
    let moved = mem::replace(wasi.descriptor(from)?, Descriptor::Closed);
    *wasi.descriptor(to)? = moved;
    Ok(())
}

/// A descriptor's file type and status flags.
fn status(descriptor: &Descriptor) -> (u8, u16) {
    match descriptor {
        Descriptor::Closed | Descriptor::Input | Descriptor::Output | Descriptor::Error | Descriptor::Device { .. } => {
            (FILETYPE_CHARACTER_DEVICE, 0)
        }
        Descriptor::Preopened { .. } | Descriptor::Directory { .. } => (FILETYPE_DIRECTORY, 0),
        Descriptor::Artifact { .. } => (FILETYPE_REGULAR_FILE, 0),
        Descriptor::Written { append, .. } => (FILETYPE_REGULAR_FILE, u16::from(*append)),
    }
}

pub fn fd_fdstat_get<I, O, E>(guest: &mut impl Memory, wasi: &mut Wasi<I, O, E>, fd: u32, out: u32) -> Outcome {
    let (filetype, flags) = status(wasi.descriptor(fd)?);
    guest.write(out, &[0; 24])?;
    guest.write_u8(out, filetype)?;
    guest.write_u16(out + 2, flags)?;
    guest.write_u64(out + 8, ALL_RIGHTS)?;
    guest.write_u64(out + 16, ALL_RIGHTS)
}

pub fn fd_fdstat_set_flags<I, O, E>(
    _guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    fd: u32,
    flags: u32,
) -> Outcome {
    if let Descriptor::Written { append, .. } = wasi.descriptor(fd)? {
        *append = flags & FLAG_APPEND != 0;
    }
    Ok(())
}

pub fn fd_fdstat_set_rights<I, O, E>(
    _guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    fd: u32,
    _base: u64,
    _inheriting: u64,
) -> Outcome {
    wasi.descriptor(fd).map(|_| ())
}

/// Writes a `filestat`: every time is zero, the device is zero, and the inode is the node's index.
fn write_filestat(guest: &mut impl Memory, out: u32, inode: u64, filetype: u8, size_bytes: u64) -> Outcome {
    guest.write(out, &[0; 64])?;
    guest.write_u64(out + 8, inode)?;
    guest.write_u8(out + 16, filetype)?;
    guest.write_u64(out + 24, 1)?;
    guest.write_u64(out + 32, size_bytes)
}

fn write_node_filestat<I, O, E>(guest: &mut impl Memory, wasi: &Wasi<I, O, E>, node: usize, out: u32) -> Outcome {
    let filetype = match wasi.files.node(node) {
        Node::Directory(_) => FILETYPE_DIRECTORY,
        Node::File(_) => FILETYPE_REGULAR_FILE,
        Node::Device(_) => FILETYPE_CHARACTER_DEVICE,
    };
    write_filestat(guest, out, node as u64, filetype, wasi.files.size_bytes(node))
}

/// The tree node behind a descriptor: none for the standard streams.
fn node_of(descriptor: &Descriptor) -> Result<usize, Errno> {
    match descriptor {
        Descriptor::Preopened { node, .. }
        | Descriptor::Directory { node }
        | Descriptor::Artifact { node, .. }
        | Descriptor::Written { node, .. }
        | Descriptor::Device { node, .. } => Ok(*node),
        Descriptor::Closed | Descriptor::Input | Descriptor::Output | Descriptor::Error => Err(Errno::BADF),
    }
}

pub fn fd_filestat_get<I, O, E>(guest: &mut impl Memory, wasi: &mut Wasi<I, O, E>, fd: u32, out: u32) -> Outcome {
    match node_of(wasi.descriptor(fd)?) {
        Ok(node) => write_node_filestat(guest, wasi, node, out),
        Err(_) => write_filestat(guest, out, 0, FILETYPE_CHARACTER_DEVICE, 0),
    }
}

pub fn fd_filestat_set_size<I, O, E>(
    _guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    fd: u32,
    size: u64,
) -> Outcome {
    let node = node_of(wasi.descriptor(fd)?)?;
    let size = usize::try_from(size).map_err(|_| Errno::INVAL)?;
    wasi.files.set_written_size(node, size)
}

pub fn fd_filestat_set_times<I, O, E>(
    _guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    fd: u32,
    _accessed: u64,
    _modified: u64,
    _which: u32,
) -> Outcome {
    wasi.descriptor(fd).map(|_| ())
}

pub fn fd_advise<I, O, E>(
    _guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    fd: u32,
    _offset: u64,
    _len: u64,
    _advice: u32,
) -> Outcome {
    wasi.descriptor(fd).map(|_| ())
}

pub fn fd_allocate<I, O, E>(
    _guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    fd: u32,
    offset: u64,
    len: u64,
) -> Outcome {
    let node = node_of(wasi.descriptor(fd)?)?;
    let end = usize::try_from(offset.saturating_add(len)).map_err(|_| Errno::INVAL)?;
    wasi.files.allocate_written(node, end)
}

pub fn fd_datasync<I, O, E>(_guest: &mut impl Memory, wasi: &mut Wasi<I, O, E>, fd: u32) -> Outcome {
    wasi.descriptor(fd).map(|_| ())
}

pub fn fd_sync<I, O, E>(_guest: &mut impl Memory, wasi: &mut Wasi<I, O, E>, fd: u32) -> Outcome {
    wasi.descriptor(fd).map(|_| ())
}

pub fn fd_prestat_get<I, O, E>(guest: &mut impl Memory, wasi: &mut Wasi<I, O, E>, fd: u32, out: u32) -> Outcome {
    let Descriptor::Preopened { name, .. } = wasi.descriptor(fd)? else {
        return Err(Errno::BADF);
    };
    let name_len = name.len() as u32;
    guest.write(out, &[0; 8])?;
    guest.write_u32(out + 4, name_len)
}

pub fn fd_prestat_dir_name<I, O, E>(
    guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    fd: u32,
    buffer: u32,
    len: u32,
) -> Outcome {
    let Descriptor::Preopened { name, .. } = wasi.descriptor(fd)? else {
        return Err(Errno::BADF);
    };
    if (len as usize) < name.len() {
        return Err(Errno::NAMETOOLONG);
    }
    guest.write(buffer, name.as_bytes())
}

/// Reads an artifact's bytes from `offset`, filling as much of `into` as the artifact has.
fn read_artifact(reading: &mut dyn Reading, offset: u64, into: &mut [u8]) -> Result<usize, Errno> {
    let mut filled = 0;
    while filled < into.len() {
        let read = reading.read_at(offset + filled as u64, &mut into[filled..])?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    Ok(filled)
}

/// Reads at `offset` from the file open at `fd` into each buffer in turn, stopping at the end of the file: the
/// count of bytes read.
fn read_file_at<I, O, E>(
    guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    fd: u32,
    vectors: &[(u32, u32)],
    offset: u64,
) -> Result<u64, Errno> {
    let mut total = 0_u64;
    for &(pointer, len) in vectors {
        let into = guest.bytes_mut(pointer, len)?;
        let at = offset + total;
        let read = match wasi.descriptor(fd)? {
            Descriptor::Artifact { reading, .. } => read_artifact(reading.as_mut(), at, into)?,
            Descriptor::Written { node, .. } => {
                let node = *node;
                let bytes = wasi.files.written(node)?;
                let from = usize::try_from(at).map_or(bytes.len(), |at| at.min(bytes.len()));
                let read = into.len().min(bytes.len() - from);
                into[..read].copy_from_slice(&bytes[from..from + read]);
                read
            }
            Descriptor::Preopened { .. } | Descriptor::Directory { .. } => return Err(Errno::ISDIR),
            Descriptor::Input | Descriptor::Output | Descriptor::Error | Descriptor::Device { .. } => {
                return Err(Errno::SPIPE);
            }
            Descriptor::Closed => return Err(Errno::BADF),
        };
        total += read as u64;
        if read < into.len() {
            break;
        }
    }
    Ok(total)
}

/// The position of a file descriptor, for it to move.
fn position(descriptor: &mut Descriptor) -> Result<&mut u64, Errno> {
    match descriptor {
        Descriptor::Artifact { position, .. } | Descriptor::Written { position, .. } => Ok(position),
        Descriptor::Input | Descriptor::Output | Descriptor::Error | Descriptor::Device { .. } => Err(Errno::SPIPE),
        Descriptor::Preopened { .. } | Descriptor::Directory { .. } => Err(Errno::ISDIR),
        Descriptor::Closed => Err(Errno::BADF),
    }
}

pub fn fd_read<I: Read, O, E>(
    guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    fd: u32,
    vectors: u32,
    count: u32,
    out: u32,
) -> Outcome {
    let vectors = guest.vectors(vectors, count)?;
    match wasi.descriptor(fd)? {
        Descriptor::Input => {
            // One read of standard input fills the first buffer that has room, as a pipe does: it must not wait for
            // more than is there.
            let Some(&(pointer, len)) = vectors.iter().find(|vector| vector.1 > 0) else {
                return guest.write_u32(out, 0);
            };
            let read = wasi.input.read(guest.bytes_mut(pointer, len)?).map_err(|_| Errno::IO)?;
            return guest.write_u32(out, read as u32);
        }
        Descriptor::Device { stream, .. } => {
            let Some(&(pointer, len)) = vectors.iter().find(|vector| vector.1 > 0) else {
                return guest.write_u32(out, 0);
            };
            let read = stream.read(guest.bytes_mut(pointer, len)?)?;
            return guest.write_u32(out, read as u32);
        }
        _ => {}
    }

    let from = *position(wasi.descriptor(fd)?)?;
    let read = read_file_at(guest, wasi, fd, &vectors, from)?;
    *position(wasi.descriptor(fd)?)? = from + read;
    guest.write_u32(out, read as u32)
}

pub fn fd_pread<I, O, E>(
    guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    fd: u32,
    vectors: u32,
    count: u32,
    offset: u64,
    out: u32,
) -> Outcome {
    let vectors = guest.vectors(vectors, count)?;
    let read = read_file_at(guest, wasi, fd, &vectors, offset)?;
    guest.write_u32(out, read as u32)
}

/// Writes each buffer in turn into the written file `node` at `offset`, growing it as needed.
fn write_file_at<I, O, E>(
    guest: &impl Memory,
    wasi: &mut Wasi<I, O, E>,
    node: usize,
    vectors: &[(u32, u32)],
    offset: u64,
) -> Result<u64, Errno> {
    let start = usize::try_from(offset).map_err(|_| Errno::INVAL)?;
    let mut total_len = 0_usize;
    for &(pointer, len) in vectors {
        let _ = guest.bytes(pointer, len)?;
        total_len = total_len.checked_add(len as usize).ok_or(Errno::INVAL)?;
    }
    let final_end = start.checked_add(total_len).ok_or(Errno::INVAL)?;
    wasi.files.allocate_written(node, final_end)?;
    let bytes = wasi.files.written(node)?;
    let mut at = start;
    for &(pointer, len) in vectors {
        let from = guest.bytes(pointer, len)?;
        let end = at + from.len();
        bytes[at..end].copy_from_slice(from);
        at = end;
    }
    Ok(total_len as u64)
}

pub fn fd_write<I, O: Write, E: Write>(
    guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    fd: u32,
    vectors: u32,
    count: u32,
    out: u32,
) -> Outcome {
    let vectors = guest.vectors(vectors, count)?;
    let stream: &mut dyn Write = match wasi.descriptor(fd)? {
        Descriptor::Output => &mut wasi.output,
        Descriptor::Error => &mut wasi.error,
        Descriptor::Written { node, position, append } => {
            let (node, append, from) = (*node, *append, *position);
            let from = if append {
                wasi.files.size_bytes(node)
            } else {
                from
            };
            let written = write_file_at(guest, wasi, node, &vectors, from)?;
            *self::position(wasi.descriptor(fd)?)? = from + written;
            return guest.write_u32(out, written as u32);
        }
        Descriptor::Device { stream, .. } => {
            let mut written = 0_u32;
            for &(pointer, len) in &vectors {
                let mut slice = guest.bytes(pointer, len)?;
                while !slice.is_empty() {
                    let count = stream.write(slice)?;
                    if count == 0 {
                        return Err(Errno::IO);
                    }
                    slice = &slice[count..];
                    written = written.saturating_add(count as u32);
                }
            }
            return guest.write_u32(out, written);
        }
        Descriptor::Preopened { .. } | Descriptor::Directory { .. } => return Err(Errno::ISDIR),
        Descriptor::Artifact { .. } | Descriptor::Input | Descriptor::Closed => return Err(Errno::BADF),
    };

    let mut written = 0_u32;
    for &(pointer, len) in &vectors {
        stream.write_all(guest.bytes(pointer, len)?).map_err(|_| Errno::IO)?;
        written = written.saturating_add(len);
    }
    stream.flush().map_err(|_| Errno::IO)?;
    guest.write_u32(out, written)
}

pub fn fd_pwrite<I, O, E>(
    guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    fd: u32,
    vectors: u32,
    count: u32,
    offset: u64,
    out: u32,
) -> Outcome {
    let vectors = guest.vectors(vectors, count)?;
    let Descriptor::Written { node, .. } = wasi.descriptor(fd)? else {
        return Err(Errno::BADF);
    };
    let node = *node;
    let written = write_file_at(guest, wasi, node, &vectors, offset)?;
    guest.write_u32(out, written as u32)
}

pub fn fd_seek<I, O, E>(
    guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    fd: u32,
    offset: u64,
    whence: u32,
    out: u32,
) -> Outcome {
    let descriptor = wasi.descriptor(fd)?;
    let current = *position(descriptor)?;
    let node = node_of(descriptor)?;
    let base = match whence {
        0 => 0,
        1 => current,
        2 => wasi.files.size_bytes(node),
        _ => return Err(Errno::INVAL),
    };

    // The offset is signed in the call's own signature.
    let moved = base.checked_add_signed(offset.cast_signed()).ok_or(Errno::INVAL)?;
    *position(wasi.descriptor(fd)?)? = moved;
    guest.write_u64(out, moved)
}

pub fn fd_tell<I, O, E>(guest: &mut impl Memory, wasi: &mut Wasi<I, O, E>, fd: u32, out: u32) -> Outcome {
    let current = *position(wasi.descriptor(fd)?)?;
    guest.write_u64(out, current)
}

pub fn fd_readdir<I, O, E>(
    guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    fd: u32,
    buffer: u32,
    len: u32,
    cookie: u64,
    out: u32,
) -> Outcome {
    let directory = wasi.directory(fd)?;
    let skip = usize::try_from(cookie).map_err(|_| Errno::INVAL)?;

    // Entries in name order, each a 24-byte `dirent` and then the name. The last one may be cut short by the
    // buffer; a full buffer tells the program to ask again from the last whole entry's cookie.
    let mut listing = Vec::new();
    for (index, (name, &node)) in wasi.files.directory(directory)?.entries.iter().enumerate().skip(skip) {
        if listing.len() >= len as usize {
            break;
        }
        let filetype = match wasi.files.node(node) {
            Node::Directory(_) => FILETYPE_DIRECTORY,
            Node::File(_) => FILETYPE_REGULAR_FILE,
            Node::Device(_) => FILETYPE_CHARACTER_DEVICE,
        };
        listing.extend_from_slice(&(index as u64 + 1).to_le_bytes());
        listing.extend_from_slice(&(node as u64).to_le_bytes());
        listing.extend_from_slice(&(name.len() as u32).to_le_bytes());
        listing.extend_from_slice(&[filetype, 0, 0, 0]);
        listing.extend_from_slice(name.as_bytes());
    }

    listing.truncate(len as usize);
    guest.write(buffer, &listing)?;
    guest.write_u32(out, listing.len() as u32)
}

/// The path a call names, kept for the run's trace when there is one. It borrows the program's memory only.
fn named<'guest, I, O, E>(
    guest: &'guest impl Memory,
    wasi: &mut Wasi<I, O, E>,
    pointer: u32,
    len: u32,
) -> Result<&'guest str, Errno> {
    let path = guest.text(pointer, len)?;
    wasi.names(path);
    Ok(path)
}

pub fn path_create_directory<I, O, E>(
    guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    fd: u32,
    path: u32,
    len: u32,
) -> Outcome {
    let directory = wasi.directory(fd)?;
    let path = named(guest, wasi, path, len)?;
    let (parent, name) = wasi.files.find_parent(directory, path)?;
    wasi.files.create_directory(parent, name).map(|_| ())
}

pub fn path_filestat_get<I, O, E>(
    guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    fd: u32,
    _flags: u32,
    path: u32,
    len: u32,
    out: u32,
) -> Outcome {
    let directory = wasi.directory(fd)?;
    let path = named(guest, wasi, path, len)?;
    let node = wasi.files.find(directory, path)?;
    write_node_filestat(guest, wasi, node, out)
}

#[allow(clippy::too_many_arguments, reason = "the call's own signature")]
pub fn path_filestat_set_times<I, O, E>(
    guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    fd: u32,
    _flags: u32,
    path: u32,
    len: u32,
    _accessed: u64,
    _modified: u64,
    _which: u32,
) -> Outcome {
    let directory = wasi.directory(fd)?;
    let path = named(guest, wasi, path, len)?;
    wasi.files.find(directory, path).map(|_| ())
}

#[allow(clippy::too_many_arguments, reason = "the call's own signature")]
pub fn path_link<I, O, E>(
    _guest: &mut impl Memory,
    _wasi: &mut Wasi<I, O, E>,
    _from_fd: u32,
    _flags: u32,
    _from: u32,
    _from_len: u32,
    _to_fd: u32,
    _to: u32,
    _to_len: u32,
) -> Outcome {
    Err(Errno::NOTSUP)
}

#[allow(clippy::too_many_arguments, reason = "the call's own signature")]
pub fn path_open<I, O, E>(
    guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    fd: u32,
    _lookup: u32,
    path: u32,
    len: u32,
    create: u32,
    rights: u64,
    _inheriting: u64,
    flags: u32,
    out: u32,
) -> Outcome {
    let directory = wasi.directory(fd)?;
    let path = named(guest, wasi, path, len)?;
    let wants_create = create & OPEN_CREATE != 0;
    let wants_directory = create & OPEN_DIRECTORY != 0;
    let wants_new = create & OPEN_EXCLUSIVE != 0;
    let wants_empty = create & OPEN_TRUNCATE != 0;
    let wants_write = rights & RIGHT_FD_WRITE != 0;

    let node = match wasi.files.find(directory, path) {
        Ok(_) if wants_create && wants_new => return Err(Errno::EXIST),
        Ok(node) => node,
        Err(Errno::NOENT) if wants_create => {
            let (parent, name) = wasi.files.find_parent(directory, path)?;
            wasi.files.create_file(parent, name)?
        }
        Err(errno) => return Err(errno),
    };

    let opened = match wasi.files.node(node) {
        Node::Directory(_) => Descriptor::Directory { node },
        Node::File(_) | Node::Device(_) if wants_directory => return Err(Errno::NOTDIR),
        Node::File(File::Artifact(_)) if wants_write || wants_empty => return Err(Errno::ROFS),
        Node::File(File::Artifact(content)) => Descriptor::Artifact { node, reading: content.open()?, position: 0 },
        Node::File(File::Written(_)) => {
            if wants_empty {
                wasi.files.set_written_size(node, 0)?;
            }
            Descriptor::Written { node, position: 0, append: flags & FLAG_APPEND != 0 }
        }
        Node::Device(factory) => Descriptor::Device { node, stream: factory.open()? },
    };
    let number = wasi.open(opened);
    guest.write_u32(out, number)
}

#[allow(clippy::too_many_arguments, reason = "the call's own signature")]
pub fn path_readlink<I, O, E>(
    guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    fd: u32,
    path: u32,
    len: u32,
    _buffer: u32,
    _buffer_len: u32,
    _out: u32,
) -> Outcome {
    // The tree has no symbolic links, so a path that exists is never one.
    let directory = wasi.directory(fd)?;
    let path = named(guest, wasi, path, len)?;
    wasi.files.find(directory, path)?;
    Err(Errno::INVAL)
}

pub fn path_remove_directory<I, O, E>(
    guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    fd: u32,
    path: u32,
    len: u32,
) -> Outcome {
    let directory = wasi.directory(fd)?;
    let path = named(guest, wasi, path, len)?;
    let (parent, name) = wasi.files.find_parent(directory, path)?;
    wasi.files.remove_directory(parent, name)
}

#[allow(clippy::too_many_arguments, reason = "the call's own signature")]
pub fn path_rename<I, O, E>(
    guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    from_fd: u32,
    from: u32,
    from_len: u32,
    to_fd: u32,
    to: u32,
    to_len: u32,
) -> Outcome {
    let from_directory = wasi.directory(from_fd)?;
    let to_directory = wasi.directory(to_fd)?;
    let from = named(guest, wasi, from, from_len)?;
    let from = wasi.files.find_parent(from_directory, from)?;
    let to = named(guest, wasi, to, to_len)?;
    let to = wasi.files.find_parent(to_directory, to)?;
    wasi.files.rename(from, to)
}

pub fn path_symlink<I, O, E>(
    _guest: &mut impl Memory,
    _wasi: &mut Wasi<I, O, E>,
    _target: u32,
    _target_len: u32,
    _fd: u32,
    _path: u32,
    _len: u32,
) -> Outcome {
    Err(Errno::NOTSUP)
}

pub fn path_unlink_file<I, O, E>(
    guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    fd: u32,
    path: u32,
    len: u32,
) -> Outcome {
    let directory = wasi.directory(fd)?;
    let path = named(guest, wasi, path, len)?;
    let (parent, name) = wasi.files.find_parent(directory, path)?;
    wasi.files.remove_file(parent, name)
}

pub fn poll_oneoff<I, O, E>(
    guest: &mut impl Memory,
    wasi: &mut Wasi<I, O, E>,
    subscriptions: u32,
    events: u32,
    count: u32,
    out: u32,
) -> Outcome {
    if count == 0 {
        return Err(Errno::INVAL);
    }

    // Nothing in a program's world is ever not ready, and a wait on a clock ends at once with the clocks moved on
    // by its length. Each 48-byte subscription is answered by one 32-byte event.
    for index in 0..count {
        let subscription = subscriptions.wrapping_add(index.wrapping_mul(48));
        let event = events.wrapping_add(index.wrapping_mul(32));
        let userdata = guest.read_u64(subscription)?;
        let kind = guest.read_u8(subscription.wrapping_add(8))?;
        if kind == 0 {
            wasi.clock.pass(guest.read_u64(subscription.wrapping_add(24))?);
        }

        guest.write(event, &[0; 32])?;
        guest.write_u64(event, userdata)?;
        guest.write_u8(event.wrapping_add(10), kind)?;
    }
    guest.write_u32(out, count)
}

pub fn sock_accept<I, O, E>(
    _guest: &mut impl Memory,
    _wasi: &mut Wasi<I, O, E>,
    _fd: u32,
    _flags: u32,
    _out: u32,
) -> Outcome {
    Err(Errno::NOTSUP)
}

#[allow(clippy::too_many_arguments, reason = "matches wasi_snapshot_preview1::sock_recv ABI")]
pub fn sock_recv<I, O, E>(
    _guest: &mut impl Memory,
    _wasi: &mut Wasi<I, O, E>,
    _fd: u32,
    _vectors: u32,
    _count: u32,
    _flags: u32,
    _out: u32,
    _out_flags: u32,
) -> Outcome {
    Err(Errno::NOTSUP)
}

pub fn sock_send<I, O, E>(
    _guest: &mut impl Memory,
    _wasi: &mut Wasi<I, O, E>,
    _fd: u32,
    _vectors: u32,
    _count: u32,
    _flags: u32,
    _out: u32,
) -> Outcome {
    Err(Errno::NOTSUP)
}

pub fn sock_shutdown<I, O, E>(_guest: &mut impl Memory, _wasi: &mut Wasi<I, O, E>, _fd: u32, _how: u32) -> Outcome {
    Err(Errno::NOTSUP)
}
