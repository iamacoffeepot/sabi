//! Reads the members of an `ar` archive in the GNU format, which is what an `.rlib` is.

use core::ops::Range;
use core::str;

/// One file inside an archive.
pub struct Member<'archive> {
    /// The member's file name.
    pub name: String,
    /// The member's bytes.
    pub bytes: &'archive [u8],
}

const MAGIC: &[u8] = b"!<arch>\n";
const HEADER_BYTES: usize = 60;
const NAME_FIELD: Range<usize> = 0..16;
const SIZE_FIELD: Range<usize> = 48..58;

/// Every member in archive order, without the symbol index and the long-name table.
pub fn members(archive: &[u8]) -> Result<Vec<Member<'_>>, String> {
    let mut rest = archive.strip_prefix(MAGIC).ok_or("the file does not begin with the ar magic")?;
    let mut long_names: &[u8] = &[];
    let mut found = Vec::new();

    while !rest.is_empty() {
        let (header, after_header) = rest.split_at_checked(HEADER_BYTES).ok_or("a member header is cut short")?;
        let raw_name = text(&header[NAME_FIELD])?;
        let size_bytes: usize = text(&header[SIZE_FIELD])?.parse().map_err(|_| "a member size is not a number")?;
        let (bytes, after_bytes) = after_header.split_at_checked(size_bytes).ok_or("a member is cut short")?;

        // A member of odd length is followed by one byte of padding, absent only at the very end.
        let padding_bytes = size_bytes % 2;
        rest = after_bytes.get(padding_bytes..).unwrap_or(&[]);

        match raw_name {
            "/" | "/SYM64/" => {}
            "//" => long_names = bytes,
            _ => found.push(Member { name: name(raw_name, long_names)?, bytes }),
        }
    }
    Ok(found)
}

fn text(field: &[u8]) -> Result<&str, String> {
    let text = str::from_utf8(field).map_err(|_| "a member header is not text")?;
    Ok(text.trim_end())
}

/// A short name sits in the header and ends with `/`. A long one is `/<offset>` into the long-name
/// table, where it ends with `/` and a newline.
fn name(raw_name: &str, long_names: &[u8]) -> Result<String, String> {
    let Some(offset) = raw_name.strip_prefix('/') else {
        return Ok(raw_name.strip_suffix('/').unwrap_or(raw_name).to_owned());
    };

    let offset: usize = offset.parse().map_err(|_| "a long-name offset is not a number")?;
    let tail = long_names.get(offset..).ok_or("a long-name offset is outside the table")?;
    let end = tail.windows(2).position(|pair| pair == b"/\n").unwrap_or(tail.len());
    let name = str::from_utf8(&tail[..end]).map_err(|_| "a long name is not text")?;
    Ok(name.to_owned())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Writes a GNU archive the way rustc's writer does: an index, a long-name table when a name
    /// needs one, then the members, each padded to an even length.
    pub fn archive_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut table = Vec::new();
        let headers: Vec<String> = files
            .iter()
            .map(|(name, _)| {
                if name.len() < 16 {
                    return format!("{name}/");
                }
                let offset = table.len();
                table.extend_from_slice(format!("{name}/\n").as_bytes());
                format!("/{offset}")
            })
            .collect();

        let mut archive = MAGIC.to_vec();
        push_member(&mut archive, "/", b"\0\0\0\0");
        if !table.is_empty() {
            push_member(&mut archive, "//", &table);
        }
        for (header, (_, bytes)) in headers.iter().zip(files) {
            push_member(&mut archive, header, bytes);
        }
        archive
    }

    fn push_member(archive: &mut Vec<u8>, header_name: &str, bytes: &[u8]) {
        archive.extend_from_slice(
            format!("{header_name:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n", 0, 0, 0, 644, bytes.len()).as_bytes(),
        );
        archive.extend_from_slice(bytes);
        if bytes.len() % 2 == 1 {
            archive.push(b'\n');
        }
    }

    /// Catches: forgetting the padding byte after an odd-length member, which makes the next
    /// header start one byte early and the rest of the archive unreadable or wrong.
    #[test]
    fn a_member_after_an_odd_length_member_is_read_whole() {
        let archive = archive_of(&[("lib.rmeta", b"odd"), ("a.o", b"even"), ("b.o", b"x")]);

        let found = members(&archive).expect("valid archive");

        let listed: Vec<(&str, &[u8])> = found.iter().map(|member| (member.name.as_str(), member.bytes)).collect();
        assert_eq!(listed, [("lib.rmeta", &b"odd"[..]), ("a.o", &b"even"[..]), ("b.o", &b"x"[..])]);
    }

    /// Catches: taking `/<offset>` as the name itself, or reading the wrong entry of the table.
    /// Every object of a real library has a name longer than the 16 bytes a header holds.
    #[test]
    fn long_names_come_from_the_table_in_archive_order() {
        let first = "core-6be462b58aeca308.core.6a51abefd5362b2-cgu.0.rcgu.o";
        let second = "core-6be462b58aeca308.core.6a51abefd5362b2-cgu.1.rcgu.o";
        let archive = archive_of(&[(first, b"one"), ("lib.rmeta", b"meta"), (second, b"two")]);

        let found = members(&archive).expect("valid archive");

        let names: Vec<&str> = found.iter().map(|member| member.name.as_str()).collect();
        assert_eq!(names, [first, "lib.rmeta", second]);
        assert_eq!(found[2].bytes, b"two");
    }

    /// Catches: reading past the end, or accepting a cut file as a shorter library.
    #[test]
    fn a_cut_archive_is_an_error() {
        let archive = archive_of(&[("lib.rmeta", b"metadata bytes")]);

        let cut = &archive[..archive.len() - 3];

        assert!(members(cut).is_err());
    }
}
