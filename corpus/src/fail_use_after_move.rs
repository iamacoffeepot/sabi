//@ expect: fails
//! E0382: a value used after it was moved into a function.
#![no_std]

mod support;

struct Token(u32);

fn spend(token: Token) -> u32 {
    token.0
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let token = Token(3);
    let first = spend(token);
    let second = spend(token);
    (first + second) as i64
}
