//@ expect: returns
//! `Drop`: the order values are dropped in at scope end, on reassignment, in a tuple, and after a move.
#![no_std]

mod support;
use support::{opaque, out_byte};

struct Noisy(u8);

impl Drop for Noisy {
    fn drop(&mut self) {
        out_byte(self.0);
    }
}

fn pass_through(value: Noisy) -> Noisy {
    out_byte(0xf0);
    value
}

fn consume(_value: Noisy) {
    out_byte(0xf1);
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    {
        let _first = Noisy(1);
        let _second = Noisy(2);
        let _ = Noisy(3);
        out_byte(0xa0);
    }
    let mut slot = Noisy(4);
    out_byte(0xb0 + slot.0);
    slot = Noisy(5);
    out_byte(0xa2);
    let kept = pass_through(Noisy(6));
    consume(Noisy(7));
    let pair = (Noisy(8), Noisy(9));
    let (moved, _) = pair;
    out_byte(0xa3);
    if opaque(true) {
        drop(moved);
    }
    let boxed = [Noisy(10), Noisy(11)];
    core::mem::forget(Noisy(12));
    out_byte(0xa4);
    (slot.0 + kept.0 + boxed.len() as u8) as i64
}
