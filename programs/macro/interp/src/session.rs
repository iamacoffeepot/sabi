//! The relay's two traits over an interpreted instance.
//!
//! The rules of a conversation (a frame out, a step back, nothing after the last step, a clean stop) are team
//! harness's `rp_macro_host::Conversation`, written for a pair of byte streams. Here the stream to the program is
//! the queue its standard input reads, and the stream from the program is a reader that runs the instance whenever
//! it is asked for bytes the program has not written yet.

use std::cell::RefCell;
use std::io::{self, Read, Write};
use std::rc::Rc;
use std::sync::Arc;

use wasm_rustc_macro_abi::step::{MacroStep, TokensRequest, frame};
use crate::framing::{Conversation, MacroFault};
use wasm_rustc_macro_relay::host::{Fault, MacroProgram, Session};
use wasm_rustc_wasi::{Files, Wasi};
use wasmi::{Linker, Module};

use crate::instance::{self, EXPANSION_FUEL, Ran, Running, Stopped};
use crate::lowered;
use crate::pipes::Pipe;
use crate::preview1::{self, World};

/// Receives what the macro printed on standard output outside frames.
pub type PrintedSink = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// One macro program, checked and ready to be instantiated any number of times.
pub struct InterpretedProgram {
    module: Module,
    linker: Linker<World>,
    printed: PrintedSink,
    expansion_fuel: u64,
}

impl InterpretedProgram {
    /// The macro program whose module is `bytes`.
    ///
    /// # Errors
    ///
    /// The interpreter's reason when the module is not valid or uses something the interpreter does not have, or
    /// why a module built to unwind could not be rewritten without exception handling ([`lowered`]).
    pub fn new(bytes: &[u8]) -> Result<Self, String> {
        let engine = instance::engine();
        let lowered = lowered::lower(bytes).map_err(|reason| format!("the module's exception handling cannot be rewritten for the interpreter: {reason}"))?;
        let module = Module::new(&engine, &lowered).map_err(|error| format!("the interpreter refuses the module: {error}"))?;
        let linker = preview1::linker(&engine).map_err(|error| error.to_string())?;

        Ok(InterpretedProgram { module, linker, printed: Arc::new(print), expansion_fuel: EXPANSION_FUEL })
    }

    /// The same program with another bound on what one expansion may spend ([`EXPANSION_FUEL`] otherwise).
    pub fn stopping_an_expansion_after(self, expansion_fuel: u64) -> Self {
        InterpretedProgram { expansion_fuel, ..self }
    }

    pub fn printing_to(self, printed: PrintedSink) -> Self {
        InterpretedProgram { printed, ..self }
    }
}

/// Where a macro's own printing goes when nobody asked for it: standard output, as native rustc has it. In the
/// analyse module that is the result's standard output (team analyse-lower's driver holds descriptors 1 and 2 for
/// the result), in order with the compiler's own text.
fn print(text: &[u8]) {
    let _ = io::stdout().write_all(text);
}

impl MacroProgram for InterpretedProgram {
    fn start(&self, request: &TokensRequest) -> Result<(Box<dyn Session>, MacroStep), Fault> {
        let framed = frame(request).map_err(|error| Fault::new(format!("the request was refused: {error}")))?;

        let input = Pipe::default();
        let output = Pipe::default();
        let mut wasi = Wasi::new(Files::new(), Box::new(input.clone()), Box::new(output.clone()), Box::new(io::stderr()));
        // Natively a macro shares the compiler's process; the request carries that process's environment at the
        // call, and the program is started with it, as under the runner.
        for variable in &request.environment {
            wasi.variable(&variable.name, &variable.value);
        }
        let world = World { wasi, input: input.clone() };

        let running = Running::new(&self.linker, &self.module, world, self.expansion_fuel).map_err(Fault::new)?;
        let running = Rc::new(RefCell::new(running));

        let from_program = FromProgram { running: Rc::clone(&running), output };
        let mut session =
            InterpretedSession { running, conversation: Conversation::new(input, from_program), printed: Arc::clone(&self.printed) };

        let first = session.exchange(&framed)?;
        Ok((Box::new(session), first))
    }
}

/// The program's standard output as a stream: what it has written, and when that is used up, what it writes when
/// it is run further.
struct FromProgram {
    running: Rc<RefCell<Running>>,
    output: Pipe,
}

impl Read for FromProgram {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        loop {
            let count = self.output.drain_into(into);
            if count > 0 || into.is_empty() {
                return Ok(count);
            }

            match self.running.borrow_mut().run() {
                Ran::UntilItWaits => {}
                // What it wrote before it stopped is read first; after that the stream has ended.
                Ran::UntilItStopped if self.output.is_empty() => return Ok(0),
                Ran::UntilItStopped => {}
                Ran::NotAtAll => {
                    return Err(io::Error::other("the macro program reads its standard input where the conversation has it write a step"));
                }
            }
        }
    }
}

struct InterpretedSession {
    running: Rc<RefCell<Running>>,
    conversation: Conversation<Pipe, FromProgram>,
    printed: PrintedSink,
}

impl InterpretedSession {
    fn exchange(&mut self, payload: &[u8]) -> Result<MacroStep, Fault> {
        let running = &self.running;
        let mut stopped = || match running.borrow().stopped() {
            Some(Stopped::Exited(0)) => Ok(()),
            Some(Stopped::Exited(status)) => Err(MacroFault::Ended(format!("it exited with status {status}"))),
            Some(Stopped::Trapped(reason)) => Err(MacroFault::Ended(reason.clone())),
            Some(Stopped::OutOfFuel(fuel)) => Err(MacroFault::Ended(format!(
                "the macro did not end within {fuel} units of the interpreter's fuel and was stopped (native rustc sets no limit)"
            ))),
            None => Err(MacroFault::Ended("it has not stopped".to_string())),
        };

        let step = self.conversation.exchange(payload, &mut stopped);

        let printed = self.conversation.take_printed();
        if !printed.is_empty() {
            (self.printed)(&printed);
        }

        if self.running.borrow().stopped().is_some() {
            report_fuel(self.running.borrow().fuel_spent());
        }

        step.map_err(|fault| Fault::new(format!("the macro program's run failed: {fault}")))
    }
}

/// The variable that names the file a native analyse appends each expansion's spent fuel to, one
/// `fuel-spent units=<n>` line when the program stops. A development setting, like `RP_MACRO_MEASURED`.
#[cfg(not(target_arch = "wasm32"))]
pub const FUEL_REPORT_VARIABLE: &str = "WASM_RUSTC_MACRO_FUEL_MEASURED";

#[cfg(not(target_arch = "wasm32"))]
fn report_fuel(units: u64) {
    let Some(report) = std::env::var_os(FUEL_REPORT_VARIABLE) else { return };

    if let Ok(mut report) = std::fs::OpenOptions::new().create(true).append(true).open(report) {
        let _ = writeln!(report, "fuel-spent units={units}");
    }
}

/// An analyse that is a program reads no environment and measures nothing.
#[cfg(target_arch = "wasm32")]
fn report_fuel(_units: u64) {}

impl Session for InterpretedSession {
    fn answer(&mut self, buffer: &[u8]) -> Result<MacroStep, Fault> {
        self.exchange(buffer)
    }
}
