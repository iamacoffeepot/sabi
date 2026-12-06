//@ expect: fails
//! Errors whose text prints type paths: two types of one name in two modules (the paths must be told
//! apart), library types (printed by their short names), two library types of one name, and a trait
//! bound on a library type. How a path is shortened is a setting of rustc's own driver, so a driver
//! that replaces it can print every one of these differently.
#![no_std]

mod support;

mod metric {
    pub struct Length(pub u32);

    pub trait Describe {
        fn describe(&self) -> u32;
    }
}

mod imperial {
    pub struct Length(pub u32);
}

fn total(lengths: &[metric::Length]) -> u32 {
    lengths.iter().map(|length| length.0).sum()
}

fn described<T: metric::Describe>(value: T) -> u32 {
    value.describe()
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let feet = imperial::Length(3);
    let mixed: metric::Length = feet;
    let count: Option<core::num::NonZero<u32>> = Some(5_u32);
    let pinned: core::pin::Pin<&mut u32> = &mut 1_u32;
    let order: core::cmp::Ordering = core::sync::atomic::Ordering::SeqCst;
    let cell = described(core::cell::Cell::new(1_u8));
    let range: core::ops::Range<usize> = 0..=4;
    total(&[mixed]) as i64
}
