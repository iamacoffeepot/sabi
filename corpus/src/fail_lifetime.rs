//@ expect: fails
//! E0597 and E0515: a borrow that outlives its value, and a reference to a local returned.
#![no_std]

mod support;

fn longest<'a>(left: &'a [u8], right: &'a [u8]) -> &'a [u8] {
    if left.len() > right.len() { left } else { right }
}

fn make() -> &'static [u8] {
    let local = [1u8, 2, 3];
    &local
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let outer = [1u8, 2, 3, 4];
    let winner;
    {
        let inner = [9u8; 2];
        winner = longest(&outer, &inner);
    }
    winner.len() as i64 + make().len() as i64
}
