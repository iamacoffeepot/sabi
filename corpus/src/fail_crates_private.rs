//@ expect: fails
//@ dependencies: rp_vault
//! Errors about another crate's items: a private field, a private function, a wrong argument, a trait
//! that is not implemented. The notes point into the library's source and quote it, and the paths in
//! the text name the library crate.
#![no_std]

mod support;

use rp_vault::{Key, Vault, Sealed};

struct Guess;

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let vault = Vault::new(Key::from_number(7));
    let secret = vault.secret;
    let checked = rp_vault::check(&vault);
    let opened = vault.open("seven");
    let sealed = rp_vault::seal(Guess);
    secret as i64 + checked as i64 + opened as i64
}
