//! Build script of `wasm-rustc-macro-abi` and `rp-macro-prototype`: says whether the bridge's `with_api!` list
//! (`library/proc_macro/src/bridge/mod.rs`) of the compiling toolchain has `injected_env_var`. It is there
//! before Rust 1.100.0 and gone from 1.100.0: where it is, the `server::Server` trait has one more method and
//! every method after it in the list has a tag one higher.

use std::process::Command;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(rp_bridge_injected_env_var)");
    let rustc = std::env::var_os("RUSTC").expect("cargo names the compiler in RUSTC");
    let output = Command::new(&rustc).arg("--version").output().expect("the compiler answers --version");
    let text = String::from_utf8(output.stdout).expect("the compiler's version is UTF-8");
    let release = text.split_whitespace().nth(1).expect("`rustc <release> ...`");
    let mut numbers = release.split(['.', '-']).map(|part| part.parse::<u32>());
    let major = numbers.next().and_then(Result::ok).expect("a major version");
    let minor = numbers.next().and_then(Result::ok).expect("a minor version");
    let before_removal = (major, minor) < (1, 100);
    if before_removal {
        println!("cargo::rustc-cfg=rp_bridge_injected_env_var");
    }
}
