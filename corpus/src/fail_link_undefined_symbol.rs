//@ expect: fails
//! Analysis and emit succeed and the link fails: a function is declared, called and defined nowhere.
//! The linker's own error text is not compared (native rustc's holds the linker's command line and the
//! machine's paths); that there is one error, the warning before it and the session's last line are. The
//! last line counts both: the pipeline composes it over analyse's and link's diagnostics.
#![no_std]

mod support;
use support::opaque;

unsafe extern "C" {
    fn rp_defined_nowhere(input: u32) -> u32;
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let unused = opaque(2_u32);
    unsafe { rp_defined_nowhere(opaque(1)) as i64 }
}
