//! The large tree's program. It writes 400 lines of a made-up service log (a fixed sequence, no clock), then:
//! splits the text into lines with `memchr`; parses each line with a `regex` of named groups into a derived
//! `Entry`; counts five patterns at once with a `RegexSet` (one Unicode class among them); counts the verbs with
//! an `aho-corasick` automaton; redacts addresses with `replace_all`; counts a byte sequence with
//! `regex::bytes`; keeps totals in `hashbrown` maps; writes the entries and three findings (an internally tagged
//! enum) as JSON with `serde_json`, reads both back into the derived types and into `serde_json::Value`, and
//! walks that. Everything it prints, and its exit status, depends on all of it. An argument repeats the work over
//! that many logs (`main`).
use std::collections::BTreeMap;

use aho_corasick::AhoCorasick;
use hashbrown::{HashMap, HashSet};
use regex::{Regex, RegexSet};
use serde::{Deserialize, Serialize};

const MODULES: [&str; 6] = ["net::tcp", "net::udp", "store::disk", "store::cache", "app::http", "app::auth"];
const LEVELS: [&str; 4] = ["DEBUG", "INFO", "WARN", "ERROR"];
const VERBS: [&str; 8] = ["sent", "received", "dropped", "opened", "closed", "rejected", "accepted", "retried"];
const TAGS: [&str; 5] = ["hot", "cold", "retry", "slow", "bulk"];

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
struct Entry {
    line: usize,
    at: String,
    level: Level,
    module: String,
    verb: String,
    bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    peer: Option<String>,
    millis: f64,
    tags: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Finding {
    Busiest { module: String, bytes: u64 },
    Slowest { line: usize, millis: f64 },
    Levels { counts: BTreeMap<String, usize> },
}

/// A fixed sequence of numbers (a linear congruential generator), so that both compilers see the same input.
struct Sequence(u64);

impl Sequence {
    fn next(&mut self, bound: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % bound
    }
}

fn log_text(lines: usize, seed: u64) -> String {
    let mut sequence = Sequence(seed);
    let mut text = String::new();
    for line in 0..lines {
        let level = LEVELS[sequence.next(4) as usize];
        let module = MODULES[sequence.next(6) as usize];
        let verb = VERBS[sequence.next(8) as usize];
        let bytes = sequence.next(100_000);
        let millis = sequence.next(50_000) as f64 / 7.0;
        let (hours, minutes, seconds) = (line / 3600 % 24, line / 60 % 60, line % 60);
        let peer = match sequence.next(3) {
            0 => String::new(),
            _ => format!(" peer=10.{}.{}.{}", sequence.next(3), sequence.next(256), sequence.next(256)),
        };
        let tags: Vec<String> = (0..sequence.next(4)).map(|_| format!("#{}", TAGS[sequence.next(5) as usize])).collect();
        text.push_str(&format!(
            "2026-12-05T{hours:02}:{minutes:02}:{seconds:02}Z {level:5} {module}: {verb} {bytes} bytes in {millis:.3}ms{peer} {}\n",
            tags.join(" ")
        ));
        if sequence.next(10) == 0 {
            text.push_str("   continuation: ünïcödé payload λ → ∞ \u{1F600} error-free\n");
        }
    }
    text
}

fn level_of(word: &str) -> Level {
    match word {
        "DEBUG" => Level::Debug,
        "INFO" => Level::Info,
        "WARN" => Level::Warn,
        _ => Level::Error,
    }
}

/// FNV-1a over the bytes: a checksum both sides compute the same way.
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3))
}

/// The program's work over one log made from `seed`: the lines it prints, and the checksum of the entries' JSON
/// that decides the exit status.
fn round(seed: u64) -> (String, u64) {
    let text = log_text(400, seed);
    let line_pattern = Regex::new(concat!(
        r"^(?P<at>\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z) (?P<level>[A-Z]+)\s+(?P<module>[a-z]+::[a-z]+): ",
        r"(?P<verb>\w+) (?P<bytes>\d+) bytes in (?P<millis>\d+\.\d+)ms",
        r"(?: peer=(?P<peer>(?:\d{1,3}\.){3}\d{1,3}))?(?P<tags>(?:\s+#\w+)*)\s*$"
    ))
    .expect("the line pattern");
    let tag_pattern = Regex::new(r"#(\w+)").expect("the tag pattern");
    let set = RegexSet::new([r"(?i)\berror\b", r"\bpeer=10\.0\.", r"#retry\b", r"\p{Greek}", r"^\s+continuation"])
        .expect("the set");

    let mut entries = Vec::new();
    let mut unparsed = 0;
    let mut set_counts = [0usize; 5];
    let mut start = 0;
    for end in memchr::memchr_iter(b'\n', text.as_bytes()) {
        let line = &text[start..end];
        start = end + 1;
        for matched in set.matches(line).iter() {
            set_counts[matched] += 1;
        }
        let Some(found) = line_pattern.captures(line) else {
            unparsed += 1;
            continue;
        };
        entries.push(Entry {
            line: entries.len() + unparsed,
            at: found["at"].to_string(),
            level: level_of(&found["level"]),
            module: found["module"].to_string(),
            verb: found["verb"].to_string(),
            bytes: found["bytes"].parse().expect("digits"),
            peer: found.name("peer").map(|peer| peer.as_str().to_string()),
            millis: found["millis"].parse().expect("a decimal"),
            tags: tag_pattern.captures_iter(&found["tags"]).map(|tag| tag[1].to_string()).collect(),
        });
    }

    let verbs = AhoCorasick::new(VERBS).expect("the verb automaton");
    let mut verb_counts = [0usize; VERBS.len()];
    for found in verbs.find_iter(&text) {
        verb_counts[found.pattern().as_usize()] += 1;
    }
    let address = Regex::new(r"\b(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})\b").expect("the address pattern");
    let redacted = address.replace_all(&text, "$1.x.x.$4");
    let lambda = regex::bytes::Regex::new(r"(?-u)\xce\xbb").expect("the byte pattern");
    let lambdas = lambda.find_iter(text.as_bytes()).count();
    let tokens = Regex::new(r"[\s:=]+").expect("the separator").split(&text).filter(|token| !token.is_empty()).count();

    let mut bytes_by_module: HashMap<String, u64> = HashMap::new();
    let mut tags_seen: HashMap<&str, usize> = HashMap::new();
    let mut peers = HashSet::new();
    for entry in &entries {
        *bytes_by_module.entry(entry.module.clone()).or_default() += entry.bytes;
        for tag in &entry.tags {
            *tags_seen.entry(tag.as_str()).or_default() += 1;
        }
        if let Some(peer) = &entry.peer {
            peers.insert(peer.clone());
        }
    }
    let busiest = bytes_by_module
        .iter()
        .max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)))
        .map(|(module, bytes)| (module.clone(), *bytes))
        .unwrap_or_default();
    let slowest = entries.iter().max_by(|a, b| a.millis.total_cmp(&b.millis)).expect("an entry");
    let mut levels = BTreeMap::new();
    for entry in &entries {
        *levels.entry(format!("{:?}", entry.level).to_lowercase()).or_insert(0) += 1;
    }
    let findings = vec![
        Finding::Busiest { module: busiest.0, bytes: busiest.1 },
        Finding::Slowest { line: slowest.line, millis: slowest.millis },
        Finding::Levels { counts: levels },
    ];

    let json = serde_json::to_string(&entries).expect("entries as JSON");
    let back: Vec<Entry> = serde_json::from_str(&json).expect("entries from JSON");
    let same_entries = back.iter().zip(&entries).filter(|(a, b)| a == b).count();
    let value: serde_json::Value = serde_json::from_str(&json).expect("a JSON value");
    let bytes_in_value: u64 = value
        .as_array()
        .expect("an array")
        .iter()
        .map(|entry| entry["bytes"].as_u64().expect("bytes"))
        .sum();
    let first_module = value.pointer("/0/module").and_then(|module| module.as_str()).unwrap_or("");
    let findings_json = serde_json::to_string(&findings).expect("findings as JSON");
    let findings_back: Vec<Finding> = serde_json::from_str(&findings_json).expect("findings from JSON");
    let pretty = serde_json::to_string_pretty(&serde_json::json!({
        "peers": peers.len(),
        "tags": tags_seen.len(),
        "first": first_module,
        "ratio": bytes_in_value as f64 / entries.len() as f64,
    }))
    .expect("pretty JSON");

    let mut tag_list: Vec<_> = tags_seen.into_iter().collect();
    tag_list.sort();
    let printed = [
        format!("lines={} entries={} unparsed={unparsed} tokens={tokens} lambdas={lambdas}", entries.len() + unparsed, entries.len()),
        format!("set={set_counts:?} verbs={verb_counts:?}"),
        format!("redacted_fnv={:016x} redacted_bytes={}", fnv(redacted.as_bytes()), redacted.len()),
        format!("json_bytes={} json_fnv={:016x} same_entries={same_entries}", json.len(), fnv(json.as_bytes())),
        format!("bytes_in_value={bytes_in_value} tags={tag_list:?}"),
        format!("findings={findings_json} back_equal={}", findings_back == findings),
        pretty,
    ];
    (printed.join("\n") + "\n", fnv(json.as_bytes()))
}

/// One round with no argument: the run the tree's comparison makes. `rp-tree-large <rounds>` repeats the work over
/// that many logs, each from a seed of its own, for a timing of the module (`corpus/bin/tree-speed`); it then prints
/// the last round's lines and a checksum folded over every round.
fn main() {
    let rounds: u64 = std::env::args().nth(1).map_or(1, |word| word.parse().expect("rounds: a whole number"));
    let mut fold = 0u64;
    let mut last = (String::new(), 0);
    for index in 0..rounds {
        last = round(0x5eed + index);
        fold = fold.rotate_left(7) ^ last.1;
    }
    let (printed, checksum) = last;
    print!("{printed}");
    if rounds > 1 {
        println!("rounds={rounds} fold={fold:016x}");
    }
    std::process::exit((checksum % 61) as i32 + 3);
}
