//! The conversation over standard input and output.
//!
//! Frames go out on standard output through the same handle `println!` uses, so a frame never lands in the middle
//! of text the macro printed. This is the one module to replace when the conversation moves to host imports.

use std::io;

use wasm_rustc_macro_abi::frame;
use wasm_rustc_macro_abi::step::{self, MacroStep, TokensRequest};

use crate::status;

pub fn read_request() -> TokensRequest {
    let framed = match frame::read_frame(&mut io::stdin().lock()) {
        Ok(framed) => framed,
        Err(error) => status::fail(status::BAD_REQUEST, format_args!("no request frame: {error}")),
    };

    match step::unframe::<TokensRequest>(&framed) {
        Ok(request) => request,
        Err(error) => status::fail(status::BAD_REQUEST, format_args!("the request does not decode: {error}")),
    }
}

pub fn write_step(written: &MacroStep) {
    if let Err(error) = frame::write_frame(&mut io::stdout().lock(), &step::to_plain(written)) {
        status::fail(status::BROKEN_CONVERSATION, format_args!("a step could not be written: {error}"));
    }
}

/// The answer to the `Call` step just written: the server's buffer, unchanged.
pub fn read_answer() -> Vec<u8> {
    match frame::read_frame(&mut io::stdin().lock()) {
        Ok(answer) => answer,
        Err(error) => status::fail(status::BROKEN_CONVERSATION, format_args!("no answer frame: {error}")),
    }
}
