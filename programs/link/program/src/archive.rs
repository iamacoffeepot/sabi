//! Writes an `ar` archive in memory.
//!
//! A library's objects must be linked *as needed*: an object is pulled in only when it defines a
//! symbol something else refers to. Linkers give exactly that meaning to the members of an
//! archive, and native rustc relies on it by handing the linker each dependency as an `.rlib`,
//! which is an `ar` archive. The contract carries a library as a list of objects, so the program
//! wraps each list back into an archive before the linker sees it.

/// One member: a name of at most fifteen bytes, and the member's bytes.
pub struct Member<'bytes> {
    pub name: String,
    pub bytes: &'bytes [u8],
}

const GLOBAL_MAGIC: &[u8] = b"!<arch>\n";
const HEADER_END: &[u8] = b"`\n";

/// The longest name a member header holds without the long-name table, less the `/` terminator.
pub const MAX_NAME_BYTES: usize = 15;

/// The archive holding `members` in order, in the common (System V / GNU) format, with no symbol
/// index: the linker reads every member's own symbol table.
pub fn archive_of(members: &[Member<'_>]) -> Vec<u8> {
    let payload_bytes: usize = members.iter().map(|member| 60 + member.bytes.len() + member.bytes.len() % 2).sum();
    let mut archive = Vec::with_capacity(GLOBAL_MAGIC.len() + payload_bytes);
    archive.extend_from_slice(GLOBAL_MAGIC);

    for member in members {
        assert!(member.name.len() <= MAX_NAME_BYTES, "an archive member name longer than the header field");

        // name/ (16), modification time (12), owner (6), group (6), mode (8), size (10), end (2).
        // Time, owner and group are zero so that the archive is a function of its members alone.
        let header = format!("{:<16}{:<12}{:<6}{:<6}{:<8}{:<10}", format!("{}/", member.name), 0, 0, 0, 644, member.bytes.len());
        archive.extend_from_slice(header.as_bytes());
        archive.extend_from_slice(HEADER_END);
        archive.extend_from_slice(member.bytes);
        if member.bytes.len() % 2 == 1 {
            archive.push(b'\n');
        }
    }
    archive
}
