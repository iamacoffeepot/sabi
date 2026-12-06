//@ expect: returns
//@ dependencies: rp_shapes rp_report
//! Three crates: the program, a library it uses, and a library that uses the first and is used by the
//! program too. Generic functions and a trait's default method are compiled where they are used; a
//! macro, a constant, a static and a re-export cross the crate boundary; the first library warns, so
//! the diagnostics of more than one compilation are in the result.
#![no_std]

mod support;

use rp_report::{Tally, each_area};
use rp_shapes::{Measured, Shape, scale_all};
use support::{opaque, out_u32, out_u64};

struct Plot {
    side: u32,
}

impl Measured for Plot {
    fn area(&self) -> u32 {
        self.side * self.side
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let mut shapes = [
        Shape::Rectangle { width: opaque(3), height: 4 },
        Shape::Square(opaque(5)),
        rp_shapes::unit_square!(),
    ];
    let mut tally = Tally::default();
    each_area(&shapes, |area| tally.add(area));
    out_u32(tally.count);
    out_u64(tally.total);

    scale_all(&mut shapes, opaque(3_u8));
    each_area(&shapes, |area| out_u32(area));

    let plot = Plot { side: opaque(6) };
    out_u32(plot.area());
    out_u32(plot.doubled());
    out_u32(rp_shapes::largest(&[plot.area(), rp_shapes::SHEET, 7]));
    out_u32(rp_report::scaled_so_far());
    rp_report::Label::<3>::of(b"abcdef").text.iter().map(|byte| *byte as i64).sum()
}
