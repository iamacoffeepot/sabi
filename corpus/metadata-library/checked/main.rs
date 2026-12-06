//! Checked against the checked library: it compiles, with a warning of its own.
use rp_checked::{Shape, total_sides};

fn main() {
    let unused = 3;
    let shapes = [Shape { sides: 3 }, Shape { sides: 4 }];
    assert_eq!(total_sides(&shapes), 7);
}
