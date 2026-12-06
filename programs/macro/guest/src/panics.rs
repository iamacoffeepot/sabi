//! What the guest does about a macro's panic, which depends on the standard library it is linked with.
//!
//! **A library that unwinds** (team sysroot's `wasm32-wasip1` build): nothing. The `catch_unwind` in the bridge's
//! client catches the panic and the client's output buffer carries it, exactly as natively. The request's
//! `force_show_panics` goes to the client unchanged.
//!
//! **A library that aborts** (the official `wasm32-wasip1` build): `catch_unwind` never catches and a panic would
//! end in a trap, so a hook installed here writes the `Panicked` step and exits. It is installed before the client
//! runs, so the client's own hook (installed once, on top) is the one a panic reaches, and that hook runs this one
//! only when `force_show_panics` is on, so the guest turns it on for the client. Whether the default report is
//! printed is then decided here, by upstream's own test (`library/proc_macro/src/bridge/client.rs:225-241`) with
//! the request's value. Two things stay different from native in such a build: a macro that catches its own panic
//! cannot, and a server panic the client resumes traps (the relay recovers that one from the answer it sent).

/// Gets ready for the macro to panic, and answers the `force_show_panics` to start the client with.
#[cfg(panic = "unwind")]
pub fn prepare(force_show_panics: bool) -> bool {
    force_show_panics
}

/// Gets ready for the macro to panic, and answers the `force_show_panics` to start the client with.
#[cfg(not(panic = "unwind"))]
pub fn prepare(force_show_panics: bool) -> bool {
    use std::panic;
    use std::process;

    use wasm_rustc_macro_abi::step::MacroStep;

    use crate::status;
    use crate::transport;

    let print_default_report = panic::take_hook();

    panic::set_hook(Box::new(move |info| {
        let shown = force_show_panics || !proc_macro::is_available() || !info.can_unwind();
        if shown {
            print_default_report(info);
        }

        let message = info.payload_as_str().map(str::to_owned);
        transport::write_step(&MacroStep::Panicked { message });
        process::exit(status::FINISHED)
    }));

    true
}
