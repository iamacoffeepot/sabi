//! Built and linked against the checked library, using no code of it: native rustc compiles the crate and refuses
//! to link it, as the library has no `.rlib`.
use rp_checked::Shape;

fn main() {
    let shape = Shape { sides: 3 };
    std::process::exit(shape.sides as i32);
}
