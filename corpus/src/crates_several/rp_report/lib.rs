//! A library crate of the corpus program `crates_several`; it uses the other one, `rp_shapes`.
#![no_std]

pub use rp_shapes::Shape;
use rp_shapes::{Measured, SCALED};

#[derive(Default)]
pub struct Tally {
    pub count: u32,
    pub total: u64,
}

impl Tally {
    pub fn add(&mut self, area: u32) {
        self.count += 1;
        self.total += area as u64;
    }
}

pub fn each_area(shapes: &[Shape], mut visit: impl FnMut(u32)) {
    for shape in shapes {
        visit(shape.area());
    }
}

pub fn scaled_so_far() -> u32 {
    SCALED.load(core::sync::atomic::Ordering::Relaxed)
}

/// Generic over a constant: the program names the length.
pub struct Label<const LENGTH: usize> {
    pub text: [u8; LENGTH],
}

impl<const LENGTH: usize> Label<LENGTH> {
    pub fn of(source: &[u8]) -> Self {
        let mut text = [b' '; LENGTH];
        for (to, from) in text.iter_mut().zip(source) {
            *to = *from;
        }
        Self { text }
    }
}
