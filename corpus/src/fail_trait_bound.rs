//@ expect: fails
//! E0277 and E0599: a missing trait impl at a generic call, and a method that does not exist.
#![no_std]

mod support;

trait Weigh {
    fn weight(&self) -> i64;
}

struct Crate;
struct Feather;

impl Weigh for Crate {
    fn weight(&self) -> i64 {
        50
    }
}

fn total_weight<T: Weigh>(items: &[T]) -> i64 {
    items.iter().map(Weigh::weight).sum()
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    total_weight(&[Crate, Crate]) + total_weight(&[Feather]) + Feather.mass()
}
