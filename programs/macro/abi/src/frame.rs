//! One message on a byte stream: a marker, a length, the bytes.
//!
//! The marker lets a reader tell a frame from text the macro itself printed on the same stream.

use std::io::{self, Read, Write};

/// Starts every frame. Its first byte occurs nowhere else in it, which the scanner relies on.
pub const MARKER: [u8; 8] = [0x1b, b'r', b'p', b'm', b'f', 0x00, 0x01, 0x0a];

pub fn write_frame(output: &mut impl Write, payload: &[u8]) -> io::Result<()> {
    let length = u32::try_from(payload.len()).map_err(|_| io::Error::other("a frame holds at most u32::MAX bytes"))?;

    output.write_all(&MARKER)?;
    output.write_all(&length.to_le_bytes())?;
    output.write_all(payload)?;
    output.flush()
}

/// Reads a frame from a stream that carries nothing but frames.
pub fn read_frame(input: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut marker = [0; MARKER.len()];
    input.read_exact(&mut marker)?;
    if marker != MARKER {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "expected a frame marker"));
    }

    read_payload(input)
}

/// Reads the next frame from a stream that may also carry other bytes, which are appended to `outside`.
/// Answers `None` when the stream ends with no further frame.
pub fn read_frame_among_text(input: &mut impl Read, outside: &mut Vec<u8>) -> io::Result<Option<Vec<u8>>> {
    let mut matched = 0;
    let mut byte = [0];

    while matched < MARKER.len() {
        if input.read(&mut byte)? == 0 {
            outside.extend_from_slice(&MARKER[..matched]);
            return Ok(None);
        }

        if byte[0] == MARKER[matched] {
            matched += 1;
            continue;
        }

        outside.extend_from_slice(&MARKER[..matched]);
        matched = 0;
        if byte[0] == MARKER[0] {
            matched = 1;
        } else {
            outside.push(byte[0]);
        }
    }

    read_payload(input).map(Some)
}

fn read_payload(input: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut length = [0; 4];
    input.read_exact(&mut length)?;

    let mut payload = vec![0; u32::from_le_bytes(length) as usize];
    input.read_exact(&mut payload)?;
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Catches a scanner that loses or invents bytes when printed text ends in a partial marker.
    #[test]
    fn text_around_frames_is_kept_apart_from_them() {
        let mut stream = Vec::new();
        stream.extend_from_slice(b"hello\x1brp");
        write_frame(&mut stream, b"one").unwrap();
        stream.extend_from_slice(b"\x1b\x1brpmf\x00world");
        write_frame(&mut stream, b"").unwrap();
        stream.extend_from_slice(b"tail\x1b");

        let mut input = &stream[..];
        let mut outside = Vec::new();
        assert_eq!(read_frame_among_text(&mut input, &mut outside).unwrap().as_deref(), Some(&b"one"[..]));
        assert_eq!(read_frame_among_text(&mut input, &mut outside).unwrap().as_deref(), Some(&b""[..]));
        assert_eq!(read_frame_among_text(&mut input, &mut outside).unwrap(), None);

        assert_eq!(outside, b"hello\x1brp\x1b\x1brpmf\x00worldtail\x1b");
    }
}
