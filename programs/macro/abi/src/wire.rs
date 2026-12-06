//! The few values of the bridge's own buffer encoding that this edge writes itself.
//!
//! Everything else in a bridge buffer passes through as opaque bytes. See `docs/proc-macro-bridge.md`, section 1.3.

/// The client's output buffer for a macro that panicked: `Result::<_, PanicMessage>::Err(message)`.
///
/// `Result` is an enum with `Ok = 0` and `Err = 1`; `PanicMessage` is written as `Option<String>` with `Some = 0`
/// and `None = 1`; a string is a `usize` length, always eight bytes little-endian, then its bytes.
pub fn panicked_output(message: Option<&str>) -> Vec<u8> {
    let mut out = vec![1];
    match message {
        Some(message) => {
            out.push(0);
            out.extend_from_slice(&(message.len() as u64).to_le_bytes());
            out.extend_from_slice(message.as_bytes());
        }
        None => out.push(1),
    }
    out
}

/// Whether a buffer the server answered a call with is `Result::Err(PanicMessage)`: a server method panicked, and
/// the client will resume that panic inside the macro (`library/proc_macro/src/bridge/client.rs:113-138`).
///
/// The bytes of such an answer are also exactly the client's output buffer for a macro that panicked with the same
/// message, because both are `Err(PanicMessage)` of a `Result`.
pub fn is_panic_answer(answer: &[u8]) -> bool {
    answer.first() == Some(&1)
}
