//@ expect: returns
//! Statics, `const fn` evaluated at compile time, tables in read-only data, and an atomic counter.
#![no_std]

mod support;
use core::sync::atomic::{AtomicU32, Ordering};
use support::{opaque, out_bytes, out_u32, out_u64};

const fn fibonacci(index: usize) -> u64 {
    let mut pair = (0u64, 1u64);
    let mut step = 0;
    while step < index {
        pair = (pair.1, pair.0 + pair.1);
        step += 1;
    }
    pair.0
}

const fn table() -> [u64; 16] {
    let mut values = [0; 16];
    let mut index = 0;
    while index < 16 {
        values[index] = fibonacci(index * 5);
        index += 1;
    }
    values
}

static TABLE: [u64; 16] = table();
static NAMES: [&str; 3] = ["alpha", "beta", "gamma"];
static COUNTER: AtomicU32 = AtomicU32::new(40);
static POINTS_TO_TABLE: &[u64] = &TABLE;
const LARGEST: u64 = fibonacci(90);

fn next_ticket() -> u32 {
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    out_u64(TABLE[opaque(15usize)]);
    out_u64(POINTS_TO_TABLE.iter().sum());
    out_u64(LARGEST);
    out_u64(fibonacci(opaque(60)));
    for name in opaque(NAMES) {
        out_bytes(name.as_bytes());
    }
    let first = next_ticket();
    let second = next_ticket();
    out_u32(first * 100 + second);
    out_u32(COUNTER.load(Ordering::Relaxed));
    out_u32(COUNTER.compare_exchange(42, 7, Ordering::SeqCst, Ordering::SeqCst).is_ok() as u32);
    (TABLE[opaque(7usize)] + COUNTER.swap(0, Ordering::Relaxed) as u64) as i64
}
