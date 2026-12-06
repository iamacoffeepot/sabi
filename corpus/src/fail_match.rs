//@ expect: fails
//! E0004 and E0023: a match that misses a variant, and a pattern with the wrong number of fields.
#![no_std]

mod support;

enum Signal {
    Red,
    Amber(u8),
    Green { seconds: u16 },
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let signal = Signal::Green { seconds: 30 };
    let waiting = match signal {
        Signal::Red => 60,
        Signal::Amber(level, extra) => level as i64,
    };
    waiting
}
