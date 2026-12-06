//@ expect: returns
//! One crate in several files (`modules_nested/`): a module found through `#[path]`, then its own
//! modules found by rustc's rules for a directory (`area.rs` beside `mod.rs`, `area/units.rs`,
//! `perimeter/mod.rs`). Two of the files warn, so the diagnostics name files below the root.
#![no_std]

mod support;
#[path = "modules_nested/geometry/mod.rs"]
mod geometry;

use geometry::{Shape, SquareUnits, area, perimeter};
use support::out_u32;

fn largest(shapes: &[Shape]) -> SquareUnits {
    let mut best = area::of(shapes[0]);
    for shape in &shapes[1..] {
        let candidate = area::of(*shape);
        if candidate.get() > best.get() {
            best = candidate;
        }
    }
    best
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let shapes = [
        Shape::Rectangle { width: support::opaque(3), height: 7 },
        Shape::Square(support::opaque(5)),
        Shape::Rectangle { width: 2, height: 11 },
    ];
    for shape in shapes {
        out_u32(area::of(shape).get());
        out_u32(perimeter::of(shape));
    }
    out_u32(geometry::area::units::SquareUnits::PER_SHEET);
    largest(&shapes).get() as i64
}
