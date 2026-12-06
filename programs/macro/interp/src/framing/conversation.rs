//! One expansion's conversation over any pair of byte streams: frames out, steps back. The process-based session of
//! this crate and the runner's in-process sessions share it, so the rules of the edge are written once.

use super::MacroFault;
use super::frames::Frames;
use wasm_rustc_contracts::{MacroStep, from_plain, macro_frame};
use std::io::{Read, Write};

/// Where a conversation stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// The program has asked something, or has not yet said anything.
    Waiting,
    /// The program reached `Done` or `Panicked` and stopped cleanly.
    Finished,
    /// The conversation broke.
    Broken,
}

/// A conversation with a macro program reached through `to_program` and `from_program`.
#[derive(Debug)]
pub struct Conversation<W, R> {
    to_program: W,
    frames: Frames<R>,
    state: State,
}

impl<W: Write, R: Read> Conversation<W, R> {
    /// A conversation in which nothing has been said yet.
    pub fn new(to_program: W, from_program: R) -> Self {
        Self { to_program, frames: Frames::new(from_program), state: State::Waiting }
    }

    /// Whether the program reached `Done` or `Panicked` and stopped cleanly.
    pub fn finished(&self) -> bool {
        self.state == State::Finished
    }

    /// What the macro printed on its standard output outside frames, so far.
    pub fn printed(&self) -> &[u8] {
        self.frames.printed()
    }

    /// Takes what the macro printed outside frames since the last call.
    pub fn take_printed(&mut self) -> Vec<u8> {
        self.frames.take_printed()
    }

    /// Sends one frame (the request, or the answer to a `Call`) and reads the step that answers it. `stopped` waits
    /// for the program to stop and says whether it stopped cleanly; it is called only when the program must have
    /// stopped: after its last step, or when its output ended.
    ///
    /// # Errors
    ///
    /// [`MacroFault`] when the conversation had ended, the program stops outside it, or it writes something that is
    /// not a step.
    pub fn exchange(&mut self, payload: &[u8], stopped: &mut dyn FnMut() -> Result<(), MacroFault>) -> Result<MacroStep, MacroFault> {
        if self.state != State::Waiting {
            return Err(MacroFault::Finished);
        }

        let step = self.step(payload, stopped);
        self.state = match &step {
            Ok(MacroStep::Call { .. }) => State::Waiting,
            Ok(MacroStep::Done { .. } | MacroStep::Panicked { .. }) => State::Finished,
            Err(_) => State::Broken,
        };
        step
    }

    fn step(&mut self, payload: &[u8], stopped: &mut dyn FnMut() -> Result<(), MacroFault>) -> Result<MacroStep, MacroFault> {
        // A program that has already stopped breaks the pipe; what it said, or how it stopped, tells more than the
        // broken pipe does, so a failed write is not the error reported.
        let sent = self.to_program.write_all(&macro_frame(payload)).and_then(|()| self.to_program.flush());

        let Some(payload) = self.frames.next()? else {
            stopped()?;
            return Err(MacroFault::Ended("it exited with status 0 before its last step".to_string()));
        };
        sent?;

        let step: MacroStep = from_plain(&payload).map_err(|error| MacroFault::Malformed(error.to_string()))?;
        if matches!(step, MacroStep::Call { .. }) {
            return Ok(step);
        }

        // After its last step the program must stop cleanly and say nothing more in frames.
        if self.frames.next()?.is_some() {
            return Err(MacroFault::Malformed("a frame after the last step".to_string()));
        }
        stopped()?;
        Ok(step)
    }
}
