//! A library crate of the corpus program `crates_several`.
#![no_std]

use core::sync::atomic::{AtomicU32, Ordering};

pub const SHEET: u32 = 144;

/// How many shapes `scale_all` has scaled; the crates that use this one read it through a function.
pub static SCALED: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy)]
pub enum Shape {
    Rectangle { width: u32, height: u32 },
    Square(u32),
}

pub trait Measured {
    fn area(&self) -> u32;

    /// Compiled in the crate that calls it, for that crate's type.
    fn doubled(&self) -> u32 {
        self.area() * 2
    }
}

impl Measured for Shape {
    fn area(&self) -> u32 {
        match self {
            Shape::Rectangle { width, height } => width * height,
            Shape::Square(side) => side * side,
        }
    }
}

/// Generic over the factor: compiled where it is called.
pub fn scale_all<F: Into<u32> + Copy>(shapes: &mut [Shape], factor: F) {
    let unused_total = shapes.len();
    for shape in shapes.iter_mut() {
        *shape = match *shape {
            Shape::Rectangle { width, height } => Shape::Rectangle {
                width: width * factor.into(),
                height,
            },
            Shape::Square(side) => Shape::Square(side * factor.into()),
        };
        SCALED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Not generic and not `#[inline]`: compiled here, called from the other crates.
pub fn largest(values: &[u32]) -> u32 {
    let mut best = 0;
    for value in values {
        if *value > best {
            best = *value;
        }
    }
    best
}

#[macro_export]
macro_rules! unit_square {
    () => {
        $crate::Shape::Square(1)
    };
}
