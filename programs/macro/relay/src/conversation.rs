//! One expansion, as the compiler's server sees a client: a `BridgeConfig` in, an output buffer out.

use wasm_rustc_macro_abi::mirror::{BridgeConfig, Buffer, Closure};
use wasm_rustc_macro_abi::step::{MacroStep, TokensRequest};
use wasm_rustc_macro_abi::wire;

use crate::host::{Fault, MacroProgram};
use crate::{environment, slots};

/// What the client in slot `slot` does when the compiler's server runs it.
///
/// A fault of the run is returned as the client's panic output, so the compiler reports it on the invocation as it
/// reports a macro's panic, with the fault as the message. Natively the same faults (a stack overflow or an abort
/// inside the macro) end the compiler.
pub(crate) fn run(slot: usize, config: BridgeConfig<'_>) -> Buffer {
    let BridgeConfig { input, mut dispatch, force_show_panics } = config;

    let output = match slots::registered(slot) {
        Some(registered) => {
            let request = TokensRequest {
                macro_index: registered.macro_index,
                force_show_panics,
                buffer: input.as_slice().to_vec(),
                environment: environment::of_this_process(),
            };

            converse(&*registered.program, &request, &mut dispatch)
                .unwrap_or_else(|fault| wire::panicked_output(Some(&format!("the macro program did not finish: {fault}"))))
        }
        None => wire::panicked_output(Some("this proc macro slot stands for no macro program")),
    };

    Buffer::from_vec(output)
}

/// Runs the conversation to its end and answers the client's output buffer.
fn converse(program: &dyn MacroProgram, request: &TokensRequest, dispatch: &mut Closure<'_>) -> Result<Vec<u8>, Fault> {
    let (mut session, mut step) = program.start(request)?;

    loop {
        let call = match step {
            MacroStep::Call { buffer } => buffer,
            MacroStep::Done { reply } => return Ok(reply.buffer),
            MacroStep::Panicked { message } => return Ok(wire::panicked_output(message.as_deref())),
        };

        let answer = dispatch.call(Buffer::from_vec(call));
        let server_panicked = wire::is_panic_answer(answer.as_slice());

        step = match session.answer(answer.as_slice()) {
            Ok(step) => step,
            // The client resumes a server panic with `resume_unwind`, which runs no panic hook, so a program whose
            // standard library cannot unwind traps here. Natively the unwind reaches the client's `catch_unwind`
            // and comes back as the output `Err(message)`, which is byte for byte the answer just sent.
            Err(_) if server_panicked => return Ok(answer.as_slice().to_vec()),
            Err(fault) => return Err(fault),
        };
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use wasm_rustc_macro_abi::step::TokensReply;

    use super::*;
    use crate::host::Session;

    /// A program that plays back fixed steps and records the answers it was given.
    struct Scripted {
        steps: Mutex<Vec<Result<MacroStep, Fault>>>,
        answers: Mutex<Vec<Vec<u8>>>,
    }

    impl Scripted {
        fn new(mut steps: Vec<Result<MacroStep, Fault>>) -> &'static Self {
            steps.reverse();

            Box::leak(Box::new(Scripted { steps: Mutex::new(steps), answers: Mutex::new(Vec::new()) }))
        }

        fn next(&self) -> Result<MacroStep, Fault> {
            self.steps.lock().unwrap().pop().expect("the script has a step left")
        }
    }

    impl MacroProgram for &'static Scripted {
        fn start(&self, _request: &TokensRequest) -> Result<(Box<dyn Session>, MacroStep), Fault> {
            let first = self.next()?;

            Ok((Box::new(*self), first))
        }
    }

    impl Session for &'static Scripted {
        fn answer(&mut self, buffer: &[u8]) -> Result<MacroStep, Fault> {
            self.answers.lock().unwrap().push(buffer.to_vec());

            self.next()
        }
    }

    fn request() -> TokensRequest {
        TokensRequest { macro_index: 0, force_show_panics: false, buffer: Vec::new(), environment: Vec::new() }
    }

    // Catches a relay that changes, drops or reorders the buffers it carries between the program and the server.
    #[test]
    fn calls_and_answers_cross_unchanged_and_in_order() {
        let program = Scripted::new(vec![
            Ok(MacroStep::Call { buffer: vec![1, 2] }),
            Ok(MacroStep::Call { buffer: vec![3] }),
            Ok(MacroStep::Done { reply: TokensReply { buffer: vec![0, 9] } }),
        ]);
        let mut seen = Vec::new();
        let mut serve = |call: Buffer| -> Buffer {
            seen.push(call.as_slice().to_vec());
            Buffer::from_vec(vec![0, call.as_slice()[0]])
        };

        let output = converse(&program, &request(), &mut Closure::from(&mut serve));

        assert_eq!(output.unwrap(), [0, 9]);
        assert_eq!(seen, [vec![1, 2], vec![3]]);
        assert_eq!(*program.answers.lock().unwrap(), [vec![0, 1], vec![0, 3]]);
    }

    // Catches a relay that reports a fault of the run, and loses the server's panic message, when a program that
    // cannot unwind traps on the panic the client resumes.
    #[test]
    fn a_server_panic_that_kills_the_program_is_the_output() {
        let program = Scripted::new(vec![Ok(MacroStep::Call { buffer: vec![7] }), Err(Fault::new("trapped"))]);
        let server_panic = wire::panicked_output(Some("server method panicked"));
        let mut serve = |_call: Buffer| -> Buffer { Buffer::from_vec(server_panic.clone()) };

        let output = converse(&program, &request(), &mut Closure::from(&mut serve));

        assert_eq!(output.unwrap(), server_panic);
    }

    // Catches a relay that turns a trap after an ordinary answer into a macro panic or an empty expansion.
    #[test]
    fn a_program_that_dies_after_an_ordinary_answer_is_a_fault() {
        let program = Scripted::new(vec![Ok(MacroStep::Call { buffer: vec![7] }), Err(Fault::new("trapped"))]);
        let mut serve = |_call: Buffer| -> Buffer { Buffer::from_vec(vec![0]) };

        let output = converse(&program, &request(), &mut Closure::from(&mut serve));

        assert_eq!(output.unwrap_err().reason, "trapped");
    }
}
