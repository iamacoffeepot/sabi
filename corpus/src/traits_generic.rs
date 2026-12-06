//@ expect: returns
//! Generics: trait bounds, associated types and constants, const generics and blanket impls.
#![no_std]

mod support;
use core::ops::{Add, Mul};
use support::{opaque, out_i64, out_u32, out_u64};

trait Zero {
    const ZERO: Self;
}
impl Zero for i64 {
    const ZERO: Self = 0;
}
impl Zero for u8 {
    const ZERO: Self = 0;
}

fn dot<T: Copy + Zero + Add<Output = T> + Mul<Output = T>, const N: usize>(left: [T; N], right: [T; N]) -> T {
    let mut total = T::ZERO;
    for index in 0..N {
        total = total + left[index] * right[index];
    }
    total
}

trait Container {
    type Item;
    fn first(&self) -> Option<Self::Item>;
}
impl<T: Copy, const N: usize> Container for [T; N] {
    type Item = T;
    fn first(&self) -> Option<T> {
        self.iter().copied().next()
    }
}

trait Describe {
    fn describe(&self) -> u32;
}
impl<T: Container> Describe for T
where
    T::Item: Into<u64>,
{
    fn describe(&self) -> u32 {
        self.first().map_or(0, |item| (item.into() % 1000) as u32)
    }
}

struct Wrapper<T>(T);
impl<T: Add<Output = T> + Copy> Wrapper<T> {
    fn doubled(&self) -> T {
        self.0 + self.0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let wide = dot(opaque([3i64, -4, 5]), opaque([10, 100, 1000]));
    out_i64(wide);
    let narrow = dot(opaque([3u8, 4]), opaque([5, 6]));
    out_u32(narrow as u32);
    out_u32(opaque([70_123u32, 9]).describe());
    out_u32(opaque([7u8; 0]).describe());
    out_u64(Wrapper(opaque(1u64 << 40)).doubled());
    out_i64(Wrapper(opaque(-2.5f64)).doubled() as i64);
    wide + narrow as i64
}
