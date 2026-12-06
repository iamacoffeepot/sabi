//! A library crate of the corpus program `fail_crates_private`.
#![no_std]

pub struct Key(u32);

impl Key {
    pub fn from_number(number: u32) -> Self {
        Key(number)
    }
}

pub struct Vault {
    key: Key,
    secret: u32,
}

pub trait Sealed {
    fn seal(&self) -> u32;
}

impl Vault {
    pub fn new(key: Key) -> Self {
        Vault { secret: key.0 * 3, key }
    }

    pub fn open(&self, key: &Key) -> u32 {
        if key.0 == self.key.0 { self.secret } else { 0 }
    }
}

fn check(vault: &Vault) -> bool {
    vault.secret != 0
}

pub fn seal<T: Sealed>(value: T) -> u32 {
    value.seal()
}

pub fn checked(vault: &Vault) -> bool {
    check(vault)
}
