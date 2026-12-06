//! Built against the checked library, calling its generic function: native rustc refuses it while collecting
//! what to compile, as a check writes no MIR to compile the function from.
use rp_checked::{Shape, total_sides};

fn main() {
    let shapes = [Shape { sides: 3 }, Shape { sides: 4 }];
    std::process::exit(total_sides(&shapes) as i32);
}
