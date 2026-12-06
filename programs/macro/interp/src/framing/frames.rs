//! Reads frames out of a macro program's standard output, in which the macro's own prints may be mixed.

use wasm_rustc_contracts::MACRO_FRAME_MARKER;
use std::io::{self, Read};

const MARKER_BYTES: usize = MACRO_FRAME_MARKER.len();
const HEADER_BYTES: usize = MARKER_BYTES + 4;

/// The frames of one program's output, and what it printed outside them.
#[derive(Debug)]
pub struct Frames<R> {
    from: R,
    /// Bytes read and not yet known to be print or frame.
    pending: Vec<u8>,
    printed: Vec<u8>,
}

impl<R: Read> Frames<R> {
    pub fn new(from: R) -> Self {
        Self { from, pending: Vec::new(), printed: Vec::new() }
    }

    pub fn printed(&self) -> &[u8] {
        &self.printed
    }

    pub fn take_printed(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.printed)
    }

    /// Reads more of the output: false at its end.
    fn fill(&mut self) -> io::Result<bool> {
        let mut chunk = [0_u8; 8192];
        let read = self.from.read(&mut chunk)?;
        self.pending.extend_from_slice(&chunk[..read]);
        Ok(read > 0)
    }

    /// The payload of the next frame: none when the output ends with no further frame. Bytes before the frame's
    /// marker are the macro's own prints.
    pub fn next(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            let marker_at = self.pending.windows(MARKER_BYTES).position(|window| window == MACRO_FRAME_MARKER);
            let Some(marker_at) = marker_at else {
                // All but the last few bytes cannot be the start of a marker still arriving.
                let keep_from = self.pending.len().saturating_sub(MARKER_BYTES - 1);
                self.printed.extend(self.pending.drain(..keep_from));
                if !self.fill()? {
                    self.printed.append(&mut self.pending);
                    return Ok(None);
                }
                continue;
            };

            self.printed.extend(self.pending.drain(..marker_at));
            while self.pending.len() < HEADER_BYTES {
                if !self.fill()? {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the output ends inside a frame's header"));
                }
            }
            let mut len_bytes = [0_u8; 4];
            len_bytes.copy_from_slice(&self.pending[MARKER_BYTES..HEADER_BYTES]);
            let end = HEADER_BYTES + u32::from_le_bytes(len_bytes) as usize;
            while self.pending.len() < end {
                if !self.fill()? {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the output ends inside a frame"));
                }
            }

            let payload = self.pending[HEADER_BYTES..end].to_vec();
            self.pending.drain(..end);
            return Ok(Some(payload));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Frames;
    use wasm_rustc_contracts::macro_frame;
    use std::io::Read;

    /// Hands out its bytes a few at a time, as a pipe may.
    struct Trickle(Vec<u8>, usize);

    impl Read for Trickle {
        fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
            let count = self.1.min(self.0.len()).min(into.len());
            into[..count].copy_from_slice(&self.0[..count]);
            self.0.drain(..count);
            Ok(count)
        }
    }

    #[test]
    fn prints_between_frames_are_kept_apart_however_the_bytes_arrive() {
        // Catches a macro's `println!` being taken for a frame's length, and a marker split across two reads being
        // missed: the same output must give the same frames whether it arrives whole or three bytes at a time.
        let mut output = b"hello from a macro\n".to_vec();
        output.extend(macro_frame(b"first"));
        output.extend(b"\x1b[0m more");
        output.extend(macro_frame(b""));
        output.extend(b"bye");

        for chunk in [1, 3, 7, 4096] {
            let mut frames = Frames::new(Trickle(output.clone(), chunk));
            assert_eq!(frames.next().unwrap().as_deref(), Some(&b"first"[..]));
            assert_eq!(frames.next().unwrap().as_deref(), Some(&b""[..]));
            assert_eq!(frames.next().unwrap(), None);
            assert_eq!(frames.printed(), b"hello from a macro\n\x1b[0m morebye");
        }
    }

    #[test]
    fn an_output_that_ends_inside_a_frame_is_an_error() {
        // Catches a cut-off frame being handed on as a short step, which would decode as some other step.
        let mut output = macro_frame(b"whole payload");
        output.truncate(output.len() - 3);
        let mut frames = Frames::new(Trickle(output, 5));
        assert!(frames.next().is_err());
    }
}
