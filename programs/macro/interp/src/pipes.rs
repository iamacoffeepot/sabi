//! The macro program's standard input and output: byte queues in this process, in place of the pipes of a process.
//!
//! A read of an empty queue is not the end of the stream: the program is waiting for a frame analyse has not
//! written yet. The queue notes that it was read while empty, and the call that read it pauses the program there
//! (`preview1`).

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[derive(Default)]
struct Queue {
    bytes: VecDeque<u8>,
    /// A read found the queue empty since [`Pipe::take_starved`] last asked.
    starved: bool,
}

/// One direction of the conversation. Clones are the same queue: one end is handed to the program's world, the
/// other stays with the session.
#[derive(Clone, Default)]
pub struct Pipe(Arc<Mutex<Queue>>);

impl Pipe {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_empty(&self) -> bool {
        self.queue().bytes.is_empty()
    }

    /// Whether a read found the queue empty since the last call.
    pub fn take_starved(&self) -> bool {
        std::mem::take(&mut self.queue().starved)
    }

    /// Moves what is queued into `into`, as far as it fits, without noting an empty queue.
    pub fn drain_into(&self, into: &mut [u8]) -> usize {
        let mut queue = self.queue();
        let count = into.len().min(queue.bytes.len());
        for (slot, byte) in into.iter_mut().zip(queue.bytes.drain(..count)) {
            *slot = byte;
        }
        count
    }
}

impl Read for Pipe {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        let count = self.drain_into(into);
        if count == 0 && !into.is_empty() {
            self.queue().starved = true;
        }
        Ok(count)
    }
}

impl Write for Pipe {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.queue().bytes.extend(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Catches a queue that reports the end of the stream, or forgets it was read empty, when the program reads
    // before analyse has written: the program would see a broken conversation instead of waiting.
    #[test]
    fn an_empty_read_is_noted_once_and_a_later_read_gets_the_bytes() {
        let mut pipe = Pipe::default();
        let mut into = [0; 4];

        assert_eq!(pipe.read(&mut into).unwrap(), 0);
        assert!(pipe.take_starved());
        assert!(!pipe.take_starved());

        pipe.clone().write_all(b"abcdef").unwrap();
        assert_eq!(pipe.read(&mut into).unwrap(), 4);
        assert_eq!(&into, b"abcd");
        assert!(!pipe.take_starved());
        assert_eq!(pipe.drain_into(&mut into), 2);
        assert_eq!(&into[..2], b"ef");
    }
}
