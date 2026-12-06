//! The target description the lowering works against.
//!
//! Cranelift has no WebAssembly target, and a `TargetIsa` cannot be implemented outside
//! Cranelift. Lowering to IR only asks the target for pointer width, endianness, the default
//! calling convention and the shared flags, so the Pulley description of matching pointer width
//! stands in. Nothing is ever compiled for Pulley: the IR leaves this program as text.

use std::sync::Arc;

use cranelift_codegen::isa::{self, TargetIsa};
use cranelift_codegen::settings::{self, Configurable};
use rustc_session::Session;
use rustc_session::config::OptLevel;

/// Builds the frontend's target description for the session's target.
pub fn frontend_isa(sess: &Session) -> Arc<dyn TargetIsa> {
    let mut flags_builder = settings::builder();
    flags_builder.set("is_pic", "false").unwrap();
    let enable_verifier = if enable_verifier(sess) { "true" } else { "false" };
    flags_builder.set("enable_verifier", enable_verifier).unwrap();
    flags_builder.set("tls_model", "none").unwrap();
    flags_builder.set("enable_llvm_abi_extensions", "true").unwrap();
    flags_builder.set("enable_probestack", "false").unwrap();

    match sess.opts.optimize {
        OptLevel::No => {
            flags_builder.set("opt_level", "none").unwrap();
        }
        OptLevel::Less
        | OptLevel::More
        | OptLevel::Size
        | OptLevel::SizeMin
        | OptLevel::Aggressive => {
            flags_builder.set("opt_level", "speed_and_size").unwrap();
        }
    }

    let flags = settings::Flags::new(flags_builder);

    let name = match sess.target.pointer_width {
        32 => "pulley32",
        64 => "pulley64",
        width => sess.dcx().fatal(format!("no frontend target description for {width}-bit pointers")),
    };
    let builder = isa::lookup_by_name(name).unwrap_or_else(|err| {
        sess.dcx().fatal(format!("the frontend target description `{name}` is unavailable: {err}"))
    });
    match builder.finish(flags) {
        Ok(target_isa) => target_isa,
        Err(err) => sess.dcx().fatal(format!("failed to build the frontend target description: {err}")),
    }
}

/// Whether the unit asks for the IR verifier.
///
/// The answer is written into every unit's flags, so it must come from the input's options and from nothing
/// else. Upstream's `build_isa` (`rustc_codegen_cranelift/src/lib.rs`) also turns it on for a build with debug
/// assertions and for the `CG_CLIF_ENABLE_VERIFIER` environment variable; here neither the build profile of this
/// program nor an environment reaches a result. The compiler's own lint asks for `Session::verify_llvm_ir` in
/// place of the field; that accessor also answers yes when a variable was set while the compiler crates were
/// built, which is the kind of input this must not have.
#[allow(rustc::bad_opt_access)]
fn enable_verifier(sess: &Session) -> bool {
    sess.opts.unstable_opts.verify_llvm_ir
}
