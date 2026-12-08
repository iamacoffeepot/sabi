use aho_corasick::AhoCorasick;
use jiff::{SignedDuration, ToSpan as _, civil::date};
use serde::Serialize;
use unicode_segmentation::UnicodeSegmentation as _;

#[derive(Serialize)]
struct Summary {
    dates: Vec<String>,
    total_seconds: i64,
    graphemes: usize,
    words: usize,
    pattern_hits: usize,
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn main() {
    let mut cursor = date(2024, 2, 28).at(23, 15, 30, 0);
    let mut dates = Vec::new();
    let mut total_dur = SignedDuration::ZERO;
    for step in 1_i64..=12 {
        let next = cursor
            .checked_add(step.days().hours(5).minutes(17).seconds(step * 11))
            .expect("valid date arithmetic");
        let dur = cursor.duration_until(next);
        total_dur += dur;
        dates.push(next.to_string());
        cursor = next;
    }

    let sample = "Sabi 錆 compiles café naïve résumé — 👩‍👩‍👧‍👦 parallel WebAssembly workers + Crates.io!";
    let graphemes = sample.graphemes(true).count();
    let words = sample.unicode_words().count();

    let ac = AhoCorasick::new(["Sabi", "錆", "café", "WebAssembly", "Crates"]).expect("ac build");
    let pattern_hits = ac.find_iter(sample).count();

    let summary = Summary {
        dates,
        total_seconds: total_dur.as_secs(),
        graphemes,
        words,
        pattern_hits,
    };
    let json = serde_json::to_string(&summary).expect("json");
    println!("json_bytes={} json_hash={:016x}", json.len(), fnv1a(json.as_bytes()));
    println!("total_seconds={} graphemes={} words={} hits={}", summary.total_seconds, graphemes, words, pattern_hits);
}
