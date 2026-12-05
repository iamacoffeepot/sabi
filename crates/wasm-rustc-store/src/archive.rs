//! Putting the members of an `ar` archive into the store as `Object` artifacts, for a library that is not a Rust
//! crate (`libc.a` of the `wasm32-wasip1` toolchain). The reader knows the System V / GNU form that LLVM's `ar`
//! writes: the symbol table members `/` and `/SYM64/` are left out, and a name `/<offset>` is looked up in the `//`
//! member.

use crate::{Store, StoreError};
use std::io;
use std::ops::Range;
use std::str;
use wasm_rustc_contracts::{Object, Ref};

const MAGIC: &[u8] = b"!<arch>\n";
const HEADER_BYTES: usize = 60;

/// One member of an archive: its name and its bytes.
#[derive(Debug, PartialEq, Eq)]
pub struct Member<'archive> {
    pub name: String,
    pub bytes: &'archive [u8],
}

fn malformed(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("not an archive this reader knows: {why}"))
}

/// A name in the long-name table, which ends each name with `/` and a line feed.
fn long_name(table: &[u8], offset: &str) -> io::Result<String> {
    let offset: usize = offset.parse().map_err(|_| malformed("a long name's offset is not a number"))?;
    let rest = table.get(offset..).ok_or_else(|| malformed("a long name's offset is outside the name table"))?;
    let end = rest.iter().position(|&byte| byte == b'\n').unwrap_or(rest.len());
    let name = rest[..end].strip_suffix(b"/").unwrap_or(&rest[..end]);
    String::from_utf8(name.to_vec()).map_err(|_| malformed("a long name is not UTF-8"))
}

/// The members of an archive in the archive's order, without its symbol and name tables.
///
/// # Errors
///
/// When the bytes are not a System V or GNU `ar` archive.
pub fn members(archive: &[u8]) -> io::Result<Vec<Member<'_>>> {
    let mut rest = archive.strip_prefix(MAGIC).ok_or_else(|| malformed("it does not begin with !<arch>"))?;
    let mut names: &[u8] = &[];
    let mut members = Vec::new();

    while !rest.is_empty() {
        let header = rest.get(..HEADER_BYTES).ok_or_else(|| malformed("it ends inside a member header"))?;
        if &header[58..] != b"`\n" {
            return Err(malformed("a member header does not end with its magic"));
        }

        let field = |range: Range<usize>| {
            str::from_utf8(&header[range]).map(str::trim_end).map_err(|_| malformed("a header field is not text"))
        };
        let size_bytes: usize = field(48..58)?.parse().map_err(|_| malformed("a member's size is not a number"))?;
        let bytes =
            rest.get(HEADER_BYTES..HEADER_BYTES + size_bytes).ok_or_else(|| malformed("it ends inside a member"))?;

        match field(0..16)? {
            "/" | "/SYM64/" => {}
            "//" => names = bytes,
            name if name.starts_with('/') => members.push(Member { name: long_name(names, &name[1..])?, bytes }),
            name => members.push(Member { name: name.strip_suffix('/').unwrap_or(name).to_string(), bytes }),
        }

        // Members are padded to an even length.
        let next = HEADER_BYTES + size_bytes + size_bytes % 2;
        rest = rest.get(next..).unwrap_or(&[]);
    }
    Ok(members)
}

/// Stores every member of `archive` as an `Object`: each member's name and its reference, in the archive's order.
///
/// # Errors
///
/// [`StoreError::Io`] when the bytes are not an archive, and as [`Store::put`].
pub fn put_archive(store: &Store, archive: &[u8]) -> Result<Vec<(String, Ref<Object>)>, StoreError> {
    let mut stored = Vec::new();
    for member in members(archive)? {
        stored.push((member.name, store.put_kind(&Object(member.bytes.to_vec()))?));
    }
    Ok(stored)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::{Member, members};

    fn header(name: &str, size_bytes: usize) -> Vec<u8> {
        format!("{name:<16}{:<12}{:<6}{:<6}{:<8}{size_bytes:<10}`\n", 0, 0, 0, 644).into_bytes()
    }

    #[test]
    fn members_come_out_in_order_with_their_real_names() {
        // Catches the three ways a member is lost or misnamed: the symbol table taken for an object, a long name
        // left as `/0`, and the padding byte after an odd-sized member read as the next header.
        let long = "a_member_name_longer_than_sixteen.o";
        let mut archive = b"!<arch>\n".to_vec();
        archive.extend(header("/", 4));
        archive.extend(b"syms");
        archive.extend(header("//", long.len() + 2));
        archive.extend(format!("{long}/\n").bytes());
        archive.extend(b"\n");
        archive.extend(header("odd.o/", 3));
        archive.extend(b"abc\n");
        archive.extend(header("/0", 2));
        archive.extend(b"xy");

        let found = members(&archive).unwrap();
        assert_eq!(
            found,
            vec![Member { name: "odd.o".to_string(), bytes: b"abc" }, Member { name: long.to_string(), bytes: b"xy" }]
        );
    }

    #[test]
    fn a_cut_off_archive_is_refused() {
        // Catches a truncated download stored as a library with its last members silently missing.
        let mut archive = b"!<arch>\n".to_vec();
        archive.extend(header("whole.o/", 10));
        archive.extend(b"only five");
        assert!(members(&archive).is_err());
        assert!(members(b"not an archive").is_err());
    }
}
