//@ expect: returns
//! Trait objects: dynamic dispatch through a vtable, default methods, supertraits and `dyn` in arrays.
#![no_std]

mod support;
use support::{opaque, out_i64, out_u32};

trait Named {
    fn code(&self) -> u32;
}

trait Scorer: Named {
    fn score(&self, input: i64) -> i64;
    fn twice(&self, input: i64) -> i64 {
        self.score(self.score(input))
    }
}

struct Add(i64);
struct Scale(i64);
struct Square;

impl Named for Add {
    fn code(&self) -> u32 {
        1
    }
}
impl Named for Scale {
    fn code(&self) -> u32 {
        2
    }
}
impl Named for Square {
    fn code(&self) -> u32 {
        3
    }
}
impl Scorer for Add {
    fn score(&self, input: i64) -> i64 {
        input + self.0
    }
}
impl Scorer for Scale {
    fn score(&self, input: i64) -> i64 {
        input * self.0
    }
    fn twice(&self, input: i64) -> i64 {
        input * self.0 * self.0 + 1
    }
}
impl Scorer for Square {
    fn score(&self, input: i64) -> i64 {
        input.wrapping_mul(input)
    }
}

fn run(scorers: &[&dyn Scorer], start: i64) -> i64 {
    scorers.iter().fold(start, |value, scorer| scorer.twice(value) - scorer.code() as i64)
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let add = Add(opaque(5));
    let scale = Scale(opaque(-3));
    let scorers: [&dyn Scorer; 4] = [&add, &scale, &Square, &add];
    let picked: &dyn Scorer = scorers[opaque(1usize)];
    out_i64(picked.score(11));
    out_u32(picked.code());
    out_u32(size_of_val(picked) as u32 + size_of::<&dyn Scorer>() as u32 * 256);
    let named: &dyn Named = &Square;
    out_u32(named.code());
    let result = run(opaque(&scorers), 2);
    out_i64(result);
    result
}
