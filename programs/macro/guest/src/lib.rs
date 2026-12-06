//! The part of a macro program that is ours.
//!
//! A macro program is the macro crate, the sysroot's `proc_macro` (the bridge's client), this crate, and a table of
//! clients. Its `main` calls [`run`] with the table. One run is one expansion: read the request, call the chosen
//! client, carry every bridge call to analyse and back, write the result, exit.
//!
//! The design is in `docs/proc-macro-bridge.md`, section 4.

#![allow(internal_features)]
#![cfg_attr(not(panic = "unwind"), feature(panic_can_unwind))]
#![feature(proc_macro_internals)]

extern crate proc_macro;

mod panics;
pub mod status;
mod transport;

use std::process;

use proc_macro::bridge::client::Client;
use wasm_rustc_macro_abi::mirror::{self, BridgeConfig, Buffer, Closure};
use wasm_rustc_macro_abi::step::{MacroStep, TokensReply};

/// Runs one expansion and ends the program. `declarations` is the macro crate's table, in source order.
pub fn run(declarations: &[Client]) -> ! {
    let request = transport::read_request();

    let chosen = usize::try_from(request.macro_index).ok().and_then(|index| declarations.get(index));
    let Some(client) = chosen else {
        status::fail(
            status::NO_SUCH_MACRO,
            format_args!("macro index {} is past the table's {} entries", request.macro_index, declarations.len()),
        )
    };

    let force_show_panics = panics::prepare(request.force_show_panics);

    let mut dispatch = |call: Buffer| -> Buffer {
        transport::write_step(&MacroStep::Call { buffer: call.as_slice().to_vec() });

        Buffer::from_vec(transport::read_answer())
    };

    let config =
        BridgeConfig { input: Buffer::from_vec(request.buffer), dispatch: Closure::from(&mut dispatch), force_show_panics };
    // SAFETY: `Client` is the sysroot's, built from the pinned source this crate's mirrors copy.
    let run_client = unsafe { mirror::run_of::<Client>(*client) };
    let output = run_client(config);

    transport::write_step(&MacroStep::Done { reply: TokensReply { buffer: output.as_slice().to_vec() } });
    process::exit(status::FINISHED)
}
