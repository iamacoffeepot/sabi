use super::*;
use crate::Limit;
use crate::Switches;
use crate::body::Reference;
use crate::leb;
use crate::sections;
use crate::tests::counted;
use crate::tests::export;
use crate::tests::names;
use crate::tests::sized;
use std::collections::BTreeMap;

/// A profile's word from each function's name and heat digit.
fn word(functions: &[(&str, char)]) -> String {
    let records = functions.iter().map(|(name, heat)| format!("{:016x}{heat}", Profile::key(name.as_bytes())));
    format!("{PREFIX}{}", records.collect::<String>())
}

fn profile(functions: &[(&str, char)]) -> Profile {
    Profile::read(&word(functions)).unwrap()
}

// Catches a key that is not the one `sabi-run profile --link-profile` writes (`link_profile.rs` there holds the
// same vector): every function would then be unlisted and the profile would quietly do nothing.
#[test]
fn a_name_has_the_key_the_profiler_writes() {
    assert_eq!(Profile::key(b""), 0xcbf2_9ce4_8422_2325);
    assert_eq!(Profile::key(b"dlmalloc"), 0x2525_89f2_8514_28d5);
}

// Catches heats read against the wrong bound: with the most entered at 12 bits and a span of 4, hot starts at 8
// bits; and a function that never ran is not hot however wide the span.
#[test]
fn a_function_is_hot_within_the_span_of_the_most_entered() {
    let profile = profile(&[("most", 'c'), ("near", '8'), ("far", '7'), ("never", '0')]);

    let heats = ["most", "near", "far", "never", "new"].map(|name| profile.heat(name.as_bytes(), 4));
    assert_eq!(heats, [Heat::Hot, Heat::Hot, Heat::Ran, Heat::Cold, Heat::Unlisted]);
    assert_eq!(profile.heat(b"far", 64), Heat::Hot);
    assert_eq!(profile.heat(b"never", 64), Heat::Cold);
}

// Catches a word that is not a profile read as an empty or a partial one: a link that was given a damaged profile
// would then run as if it had asked for none.
#[test]
fn a_word_that_is_not_a_profile_is_refused() {
    let good = word(&[("f", '3')]);

    assert!(Profile::read(&good).is_ok());
    assert_eq!(Profile::read(PREFIX), Ok(Profile::none()));
    assert!(Profile::read(&good[PREFIX.len()..]).is_err());
    assert!(Profile::read(&good[..good.len() - 1]).is_err());
    assert!(Profile::read(&format!("{PREFIX}abcdefabcdefabcd3")).is_ok());
    assert!(Profile::read(&format!("{PREFIX}ABCDEFABCDEFABCD3")).is_err());
    assert!(Profile::read(&format!("{PREFIX}abcdefabcdefabcd-")).is_err());
}

/// Five functions of type `(i32) -> i32`. `spare` and `twin` are the same and nothing calls them, so the fold takes
/// one and every function after them is renumbered. `often` and `never` are exported and each calls `callee` twice,
/// outside any loop. `callee` adds one to its argument `additions` times: 3 code bytes each, and 3 more.
fn two_callers(additions: usize) -> Vec<u8> {
    let caller = |constant: u8| sized(&[0x00, 0x20, 0x00, 0x10, 0x04, 0x10, 0x04, 0x41, constant, 0x6a, 0x0b]);
    let unused = sized(&[0x00, 0x20, 0x00, 0x0b]);
    let callee = [vec![0x00, 0x20, 0x00], [0x41, 0x01, 0x6a].repeat(additions), vec![0x0b]].concat();
    let module = sections::write_module(&[
        (1, vec![0x01, 0x60, 0x01, 0x7f, 0x01, 0x7f]),
        (3, vec![0x05, 0x00, 0x00, 0x00, 0x00, 0x00]),
        (7, counted(&[export("often", 2), export("never", 3)])),
        (10, counted(&[unused.clone(), unused, caller(1), caller(2), sized(&callee)])),
        (0, names(&[(0, "spare"), (1, "twin"), (2, "often"), (3, "never"), (4, "callee")])),
    ]);
    assert!(wasmparser::Validator::new().validate_all(&module).is_ok());
    module
}

/// The module as a link with `settings` and `profile` leaves it, which must be valid.
fn linked(module: &[u8], settings: &[(Limit, &str)], profile: &Profile) -> Vec<u8> {
    let switches = Switches::read(settings.iter().map(|(limit, value)| (limit.name(), *value))).unwrap();
    let linked = crate::folded_by(module.to_vec(), switches, profile);
    assert!(wasmparser::Validator::new().validate_all(&linked).is_ok());
    linked
}

/// How many direct calls each named function of a linked module still makes.
fn calls_left(linked: &[u8]) -> BTreeMap<String, usize> {
    let read = crate::read(linked).unwrap();
    let custom = read.sections.iter().find(|section| section.id == sections::CUSTOM).unwrap();
    let (_, contents) = sections::custom(custom.payload).unwrap();
    let mut left = BTreeMap::new();
    for subsection in sections::names(contents).unwrap() {
        let sections::Names::Functions(entries) = subsection else {
            continue;
        };
        for (function, sized_name) in entries {
            let mut at = 0;
            leb::read_index(sized_name, &mut at).unwrap();
            let cuts = &read.templates[function as usize - read.imported].cuts;
            let calls = cuts.iter().filter(|cut| cut.reference == Reference::Call).count();
            left.insert(String::from_utf8_lossy(&sized_name[at..]).into_owned(), calls);
        }
    }
    left
}

fn left(calls: &[(&str, usize)]) -> BTreeMap<String, usize> {
    calls.iter().map(|(name, calls)| ((*name).to_owned(), *calls)).collect()
}

// Catches a profile that does not reach the inliner, or reaches the wrong function once the fold has renumbered
// them: `callee` (39 code bytes, four calls, none in a loop) is taken nowhere without a profile. Listed hot, it is
// taken at both calls of the hot caller and at neither call of the caller that never ran. A callee that never ran
// is taken nowhere, however hot its caller.
#[test]
fn a_hot_callee_is_taken_at_its_hot_calls_and_left_at_its_cold_ones() {
    let module = two_callers(12);
    let untaken = left(&[("spare", 0), ("often", 2), ("never", 2), ("callee", 0)]);

    assert_eq!(calls_left(&linked(&module, &[], &Profile::none())), untaken);

    let hot = profile(&[("often", 'c'), ("never", '0'), ("callee", 'c'), ("spare", '0')]);
    assert_eq!(calls_left(&linked(&module, &[], &hot)), left(&[("often", 0), ("never", 2), ("callee", 0)]));

    let cold_callee = profile(&[("often", 'c'), ("never", '0'), ("callee", '0')]);
    assert_eq!(calls_left(&linked(&module, &[], &cold_callee)), untaken);
}

// Catches the hot sizes not being read: `callee` has 402 code bytes, past what any call takes without a profile
// (`inline_loop_bytes`, 320). A hot call takes it within `inline_hot_bytes`, and within what the caller may take in
// at hot calls in
// one round: 804 bytes for both calls, 803 for one.
#[test]
fn a_hot_call_has_a_larger_size_and_budget_than_any_other() {
    let module = two_callers(133);
    let hot = profile(&[("often", 'c'), ("never", '1'), ("callee", 'c')]);
    let often = |settings: &[(Limit, &str)]| calls_left(&linked(&module, settings, &hot))["often"];

    assert_eq!(calls_left(&linked(&module, &[], &Profile::none()))["often"], 2);
    assert_eq!(often(&[]), 0);
    assert_eq!(calls_left(&linked(&module, &[], &hot))["never"], 2);
    assert_eq!(often(&[(Limit::InlineHotBytes, "401")]), 2);
    assert_eq!(often(&[(Limit::InlineHotBytes, "402")]), 0);
    let budget = |bytes| [(Limit::InlineHotCallerAddedBytes, bytes), (Limit::InlineCallerAddedBytes, "0")];
    assert_eq!(often(&[&budget("804")[..], &[(Limit::InlineRounds, "1")]].concat()), 0);
    assert_eq!(often(&[&budget("803")[..], &[(Limit::InlineRounds, "1")]].concat()), 1);
    assert_eq!(often(&[(Limit::InlineHotSpanBits, "0")]), 0);
}

// Catches cold code still taking copies in: a tiny callee (9 code bytes) is taken at every call without a profile,
// and its body goes. A caller that never ran keeps its calls, unless the link sets `inline_cold_bytes` to take
// callees of that size there too.
#[test]
fn a_caller_that_never_ran_takes_no_copy_of_a_callee_with_other_calls() {
    let module = two_callers(2);
    let cold = profile(&[("often", '5'), ("never", '0'), ("callee", '5')]);

    assert_eq!(calls_left(&linked(&module, &[], &Profile::none())), left(&[("often", 0), ("never", 0)]));
    assert_eq!(calls_left(&linked(&module, &[], &cold)), left(&[("often", 0), ("never", 2), ("callee", 0)]));
    let taken = linked(&module, &[(Limit::InlineColdBytes, "9")], &cold);
    assert_eq!(calls_left(&taken), left(&[("often", 0), ("never", 0)]));
}

// Catches a profile of another program, or of this one before it changed, doing anything at all: a function the
// profile does not list is decided as with no profile, so a profile that lists none of the module's functions
// gives the bytes of a link with none; and one that lists only the callee gives them too, since a hot callee is
// taken only by a caller known to run.
#[test]
fn a_stale_profile_leaves_the_link_as_it_is_without_one() {
    for additions in [2, 12, 133] {
        let module = two_callers(additions);
        let unguided = linked(&module, &[], &Profile::none());

        let other_program = profile(&[("gone", 'c'), ("renamed", '0'), ("main", '7')]);
        assert_eq!(linked(&module, &[], &other_program), unguided);
        let partial = profile(&[("callee", 'c'), ("gone", '0')]);
        assert_eq!(linked(&module, &[], &partial), unguided);
    }
}

// Catches a choice that depends on anything but the module, the settings and the profile (an address, an order of
// iteration): two links of one module with one profile must give the same bytes, and those are not the bytes of a
// link without it, so the profile was read both times.
#[test]
fn the_same_profile_gives_the_same_bytes() {
    let module = two_callers(12);
    let hot = word(&[("often", 'c'), ("never", '0'), ("callee", 'c')]);

    let first = linked(&module, &[], &Profile::read(&hot).unwrap());
    let second = linked(&module, &[], &Profile::read(&hot).unwrap());

    assert_eq!(first, second);
    assert_ne!(first, linked(&module, &[], &Profile::none()));
}
