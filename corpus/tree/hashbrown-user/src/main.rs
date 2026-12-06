//! A small program over `hashbrown` alone: it fills maps and a set, changes them through the entry API, `retain`
//! and `remove`, and prints what it found in an order the hasher does not decide. The exit status is a number
//! computed from the map, so a wrong count shows there too.
use std::cmp::Reverse;

use hashbrown::hash_map::Entry;
use hashbrown::{HashMap, HashSet};

/// A fixed sequence of numbers (a linear congruential generator), so that both compilers see the same input.
struct Sequence(u64);

impl Sequence {
    fn next(&mut self, bound: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % bound
    }
}

fn main() {
    let mut sequence = Sequence(0x2545_f491_4f6c_dd1d);
    let mut counts: HashMap<u64, u32> = HashMap::new();
    for _ in 0..20_000 {
        *counts.entry(sequence.next(1000)).or_insert(0) += 1;
    }

    let text = "the quick brown fox jumps over the lazy dog and the dog sleeps while the fox runs past the dog";
    let mut words: HashMap<String, Vec<usize>> = HashMap::with_capacity(4);
    for (position, word) in text.split(' ').enumerate() {
        words.entry(word.to_string()).or_default().push(position);
    }
    let mut seen = HashSet::new();
    let repeats = text.split(' ').filter(|word| !seen.insert(*word)).count();

    counts.retain(|key, _| key % 3 != 0);
    let removed: u32 = (0..1000u64).step_by(7).filter_map(|key| counts.remove(&key)).sum();
    match counts.entry(1) {
        Entry::Occupied(mut occupied) => *occupied.get_mut() += 1000,
        Entry::Vacant(vacant) => {
            vacant.insert(1000);
        }
    }

    let mut pairs: Vec<(u64, u32)> = counts.iter().map(|(key, count)| (*key, *count)).collect();
    pairs.sort_unstable();
    let checksum = pairs
        .iter()
        .fold(0u64, |sum, (key, count)| sum.wrapping_mul(31).wrapping_add(key ^ u64::from(*count)));
    let (most_key, most_count) = pairs
        .iter()
        .max_by_key(|(key, count)| (*count, Reverse(*key)))
        .copied()
        .unwrap_or_default();
    let mut repeated: Vec<String> = words
        .iter()
        .filter(|(_, positions)| positions.len() > 1)
        .map(|(word, positions)| format!("{word}:{positions:?}"))
        .collect();
    repeated.sort();

    println!("keys={} removed={removed} checksum={checksum:016x} most={most_key}x{most_count}", pairs.len());
    println!("words={} repeats={repeats} repeated={}", words.len(), repeated.join(" "));
    let total: u32 = counts.values().sum();
    println!("total={total} capacity_at_least_len={}", counts.capacity() >= counts.len());
    std::process::exit((total % 97) as i32);
}
