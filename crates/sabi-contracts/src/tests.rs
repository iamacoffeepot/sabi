#![allow(clippy::unwrap_used, reason = "test assertions")]
#![allow(clippy::too_many_lines, reason = "byte-for-byte wire layout tripwires")]

use crate::{
    AnalyseOutcome, AnalyseResult, Blob, CrateMetadata, DebugUnit, DecodeError, Diagnostics, Digest, EmitOutcome,
    EmitResult, EnvironmentVariable, Function, FunctionEncoding, Kind, Library, LibraryCode, LibrarySet,
    LinkDirectives, LinkInput, LinkLibraries, LinkLibrary, LinkOutcome, LinkOutput, LinkResult, Linkage, LinkerLint,
    LintLevel, MacroStep, Module, NamedNativeLibrary, NativeLibrary, Object, Options, OutputFile, Ref, Refusal,
    SourceLocation, SourceTree, Symbol, SymbolKind, Tag, TokensReply, TokensRequest, UnitIr, Unlinkable,
    UnstableFeatures, WasmImport, citations, frame, from_plain, kind_name, kinds, reference, to_plain, unframe,
};
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write as _;

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn digest_of_byte(byte: u8) -> Digest {
    Digest::from_bytes([byte; 32])
}

#[test]
fn tags_are_the_bytes_the_contract_prints() {
    // Tripwire: the tag is the FNV-1a hash of the kind's name, written little-endian. `contracts/README.md` prints
    // these bytes for teams that do not use this crate; a changed hash or a renamed kind must change that page too.
    assert_eq!(hex(&Blob::TAG.bytes()), "a83023880c5f15e7");
    assert_eq!(hex(&SourceTree::TAG.bytes()), "c71ba67682f19c8b");
    assert_eq!(hex(&UnitIr::TAG.bytes()), "992004d57bd20f8e");
    assert_eq!(hex(&Module::TAG.bytes()), "f9482485d1f7ec44");
    assert_eq!(hex(&AnalyseResult::TAG.bytes()), "1c147e1962ef67db");
}

#[test]
fn an_analyse_result_has_the_bytes_the_contract_states() {
    // Tripwire: the layout written out by hand from `contracts/README.md`. A field moved, a count widened, or a
    // selector renumbered in the macros changes these bytes and breaks every team that implemented from the page.
    let result = AnalyseResult {
        diagnostics: Ref::new(digest_of_byte(0xd1)),
        outcome: AnalyseOutcome::Compiled {
            metadata: Ref::new(digest_of_byte(0xe2)),
            units: vec![Ref::new(digest_of_byte(0xf3))],
            link: LinkDirectives {
                exported_symbols: vec!["run".to_string()],
                link_args: Vec::new(),
                native_libraries: vec![NamedNativeLibrary {
                    name: "z".to_string(),
                    kind: Some("static".to_string()),
                    modifiers: vec!["-bundle".to_string()],
                }],
                linker_lints: vec![LinkerLint {
                    name: "linker_info".to_string(),
                    level: LintLevel::Deny,
                    notes: vec!["{}".to_string()],
                }],
            },
            crate_types: vec!["cdylib".to_string()],
            linked_libraries: vec![2, 0],
            symbols: Some(Ref::new(digest_of_byte(0xf4))),
        },
        standard_output: Ref::new(digest_of_byte(0x01)),
        standard_error: Ref::new(digest_of_byte(0x02)),
        outputs: vec![OutputFile { name: "demo.d".to_string(), bytes: Ref::new(digest_of_byte(0x03)) }],
    };

    let mut expected = Vec::new();
    expected.extend_from_slice(&AnalyseResult::TAG.bytes());
    expected.extend_from_slice(&Diagnostics::TAG.bytes());
    expected.extend_from_slice(&[0xd1; 32]);
    expected.extend_from_slice(&1_u32.to_le_bytes());
    expected.extend_from_slice(&CrateMetadata::TAG.bytes());
    expected.extend_from_slice(&[0xe2; 32]);
    expected.extend_from_slice(&1_u32.to_le_bytes());
    expected.extend_from_slice(&UnitIr::TAG.bytes());
    expected.extend_from_slice(&[0xf3; 32]);
    expected.extend_from_slice(&1_u32.to_le_bytes());
    expected.extend_from_slice(&3_u32.to_le_bytes());
    expected.extend_from_slice(b"run");
    expected.extend_from_slice(&0_u32.to_le_bytes());
    // The named libraries end the directives: one, with its name, a kind that is present, and one modifier.
    expected.extend_from_slice(&1_u32.to_le_bytes());
    expected.extend_from_slice(&1_u32.to_le_bytes());
    expected.extend_from_slice(b"z");
    expected.push(1);
    expected.extend_from_slice(&6_u32.to_le_bytes());
    expected.extend_from_slice(b"static");
    expected.extend_from_slice(&1_u32.to_le_bytes());
    expected.extend_from_slice(&7_u32.to_le_bytes());
    expected.extend_from_slice(b"-bundle");
    // The linker lints end the directives: one, with its name, its level as a selector, and one note.
    expected.extend_from_slice(&1_u32.to_le_bytes());
    expected.extend_from_slice(&11_u32.to_le_bytes());
    expected.extend_from_slice(b"linker_info");
    expected.extend_from_slice(&4_u32.to_le_bytes());
    expected.extend_from_slice(&1_u32.to_le_bytes());
    expected.extend_from_slice(&2_u32.to_le_bytes());
    expected.extend_from_slice(b"{}");
    // The resolved crate types and then the linked libraries.
    expected.extend_from_slice(&1_u32.to_le_bytes());
    expected.extend_from_slice(&6_u32.to_le_bytes());
    expected.extend_from_slice(b"cdylib");
    expected.extend_from_slice(&2_u32.to_le_bytes());
    expected.extend_from_slice(&2_u32.to_le_bytes());
    expected.extend_from_slice(&0_u32.to_le_bytes());
    // The object that names symbols, present, ends `Compiled`.
    expected.push(1);
    expected.extend_from_slice(&Object::TAG.bytes());
    expected.extend_from_slice(&[0xf4; 32]);
    // The two printed texts and then the output files end the result.
    expected.extend_from_slice(&Blob::TAG.bytes());
    expected.extend_from_slice(&[0x01; 32]);
    expected.extend_from_slice(&Blob::TAG.bytes());
    expected.extend_from_slice(&[0x02; 32]);
    expected.extend_from_slice(&1_u32.to_le_bytes());
    expected.extend_from_slice(&6_u32.to_le_bytes());
    expected.extend_from_slice(b"demo.d");
    expected.extend_from_slice(&Blob::TAG.bytes());
    expected.extend_from_slice(&[0x03; 32]);

    assert_eq!(frame(&result).unwrap(), expected);
    assert_eq!(unframe::<AnalyseResult>(&expected).unwrap(), result);

    // The output file is part of the closure, after the two texts.
    let cited = citations(&expected).unwrap();
    assert_eq!(cited.last(), Some(&Ref::<Blob>::new(digest_of_byte(0x03)).erase()));

    // A run that only printed is neither a failure nor a compilation: selector 2, no fields, then the two texts and
    // an empty list of output files.
    let stopped = AnalyseResult {
        diagnostics: Ref::new(digest_of_byte(0xd1)),
        outcome: AnalyseOutcome::Stopped {},
        standard_output: Ref::new(digest_of_byte(0x01)),
        standard_error: Ref::new(digest_of_byte(0x02)),
        outputs: Vec::new(),
    };
    let framed = frame(&stopped).unwrap();
    assert_eq!(framed.len(), 48 + 4 + 40 + 40 + 4);
    assert_eq!(&framed[48..52], [2, 0, 0, 0]);
    assert_eq!(&framed[52..60], Blob::TAG.bytes());
    assert_eq!(&framed[100..132], [0x02; 32]);
    assert_eq!(&framed[132..], [0, 0, 0, 0]);
    assert_eq!(unframe::<AnalyseResult>(&framed).unwrap(), stopped);

    // The two texts are part of the closure, or a later reader of the result could not reach them.
    let cited = citations(&framed).unwrap();
    assert_eq!(cited.len(), 3);
    assert_eq!(cited[1], Ref::<Blob>::new(digest_of_byte(0x01)).erase());

    // A crate type named twice would have the pipeline link or pack one crate twice: refused both ways.
    let AnalyseOutcome::Compiled { metadata, units, link, .. } = result.outcome else {
        unreachable!()
    };
    let compiled = |link: &LinkDirectives, crate_types: &[&str], linked_libraries: &[u32]| AnalyseResult {
        outcome: AnalyseOutcome::Compiled {
            metadata,
            units: units.clone(),
            link: link.clone(),
            crate_types: crate_types.iter().map(ToString::to_string).collect(),
            linked_libraries: linked_libraries.to_vec(),
            symbols: None,
        },
        ..stopped.clone()
    };
    assert!(frame(&compiled(&link, &["rlib"], &[1, 0])).is_ok());
    assert!(matches!(frame(&compiled(&link, &["rlib", "rlib"], &[])), Err(DecodeError::Invalid(_))));

    // A library linked twice is one archive named twice to the linker, and a lint with two levels has none: the
    // link program would have to pick. Both are a producer's mistake, refused both ways.
    assert!(matches!(frame(&compiled(&link, &["bin"], &[3, 1, 3])), Err(DecodeError::Invalid(_))));

    let both_levels = [LintLevel::Allow, LintLevel::Warn].map(|level| LinkerLint {
        name: "linker_messages".to_string(),
        level,
        notes: Vec::new(),
    });
    let lint_twice = LinkDirectives { linker_lints: both_levels.to_vec(), ..link };
    assert!(matches!(frame(&compiled(&lint_twice, &["bin"], &[])), Err(DecodeError::Invalid(_))));

    // One set of output files has one encoding, and a name that leaves the output directory or names a host path
    // would be written there by whoever unpacks the result.
    let output = |name: &str| OutputFile { name: name.to_string(), bytes: Ref::new(digest_of_byte(0x03)) };
    let with_outputs =
        |names: &[&str]| AnalyseResult { outputs: names.iter().map(|name| output(name)).collect(), ..stopped.clone() };
    assert!(frame(&with_outputs(&["demo.d", "mir_dump/demo.a.mir"])).is_ok());
    for names in [&["b.d", "a.d"][..], &["a.d", "a.d"], &["/out/a.d"], &["../a.d"], &[""], &["mir_dump//a.mir"]] {
        assert!(matches!(frame(&with_outputs(names)), Err(DecodeError::Invalid(_))), "{names:?}");
    }
}

#[test]
fn a_leaf_is_its_bytes_after_the_tag() {
    // Catches a count sneaking in front of a raw payload: a stored module less eight bytes must be the `.wasm` file.
    let framed = frame(&Module(b"\0asm\x01\0\0\0".to_vec())).unwrap();
    assert_eq!(&framed[8..], b"\0asm\x01\0\0\0");
}

#[test]
fn citations_reach_every_nested_reference() {
    // Catches a field left out of the citation walk, which would hide an artifact from a program's store view.
    let metadata = Ref::<CrateMetadata>::new(digest_of_byte(1));
    let object = Ref::<Object>::new(digest_of_byte(2));
    let program = Ref::<Module>::new(digest_of_byte(3));
    let sources = Ref::<SourceTree>::new(digest_of_byte(4));
    let set = LibrarySet {
        libraries: vec![
            Library {
                crate_name: "alpha".to_string(),
                extern_name: Some("alpha".to_string()),
                metadata,
                code: LibraryCode::Objects { objects: vec![object] },
                source: None,
            },
            Library {
                crate_name: "beta".to_string(),
                extern_name: None,
                metadata,
                code: LibraryCode::ProcMacro { program },
                source: Some(sources),
            },
            Library {
                crate_name: "gamma".to_string(),
                extern_name: None,
                metadata,
                code: LibraryCode::Metadata {},
                source: Some(sources),
            },
        ],
    };

    let cited = citations(&frame(&set).unwrap()).unwrap();
    let expected = vec![
        metadata.erase(),
        object.erase(),
        metadata.erase(),
        program.erase(),
        sources.erase(),
        metadata.erase(),
        sources.erase(),
    ];
    assert_eq!(cited, expected);
}

#[test]
fn a_library_with_its_metadata_alone_is_not_a_library_with_no_objects() {
    // Catches a metadata-only library written as one whose code is no objects: the set's digest would then say a
    // checked library could be linked, and two inputs that rustc treats apart (an `.rmeta` and an `.rlib` with no
    // code) would share a memoised result. The selector is the variant's number in the layout.
    let library = |code: LibraryCode| LibrarySet {
        libraries: vec![Library {
            crate_name: "shapes".to_string(),
            extern_name: None,
            metadata: Ref::new(digest_of_byte(1)),
            code,
            source: None,
        }],
    };
    let checked = frame(&library(LibraryCode::Metadata {})).unwrap();
    let built = frame(&library(LibraryCode::Objects { objects: Vec::new() })).unwrap();

    let selector_at = 8 + 4 + 4 + "shapes".len() + 1 + 40;
    assert_eq!(&checked[selector_at..], [2, 0, 0, 0, 0]);
    assert_eq!(&built[selector_at..], [0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_ne!(reference::<LibrarySet>(&checked), reference::<LibrarySet>(&built));
}

#[test]
fn an_unsorted_library_set_is_refused_both_ways() {
    // Catches two encodings of one set of libraries, which would give one input two digests and defeat memoisation.
    let library = |name: &str| Library {
        crate_name: name.to_string(),
        extern_name: None,
        metadata: Ref::new(digest_of_byte(9)),
        code: LibraryCode::Objects { objects: Vec::new() },
        source: None,
    };
    let unsorted = LibrarySet { libraries: vec![library("beta"), library("alpha")] };
    assert!(matches!(frame(&unsorted), Err(DecodeError::Invalid(_))));

    let mut bytes = Vec::from(LibrarySet::TAG.bytes());
    crate::Plain::write(&unsorted, &mut bytes);
    assert!(matches!(unframe::<LibrarySet>(&bytes), Err(DecodeError::Invalid(_))));
}

#[test]
fn a_decoder_refuses_what_the_layout_refuses() {
    // Catches a decoder that repairs or ignores bad input: leftover bytes, a reference of another kind, a map out of
    // order, and a path that climbs out of the tree.
    let file = frame(&Blob(b"fn main() {}".to_vec())).unwrap();
    let mut tree = SourceTree::default();
    tree.files.insert("src/lib.rs".to_string(), reference::<Blob>(&file));
    let good = frame(&tree).unwrap();

    let mut leftover = good.clone();
    leftover.push(0);
    assert_eq!(unframe::<SourceTree>(&leftover), Err(DecodeError::Leftover));

    let mut wrong_kind = good.clone();
    let tag_at = 8 + 4 + 4 + "src/lib.rs".len();
    wrong_kind[tag_at..tag_at + 8].copy_from_slice(&Object::TAG.bytes());
    assert!(matches!(unframe::<SourceTree>(&wrong_kind), Err(DecodeError::WrongKind { .. })));

    assert!(matches!(unframe::<Blob>(&good), Err(DecodeError::WrongKind { .. })));

    let mut climbing = SourceTree::default();
    climbing.files.insert("../secret".to_string(), reference::<Blob>(&file));
    assert!(matches!(frame(&climbing), Err(DecodeError::Invalid(_))));

    let entry = |path: &str| {
        let mut bytes = Vec::new();
        crate::Plain::write(&path.to_string(), &mut bytes);
        crate::Plain::write(&reference::<Blob>(&file), &mut bytes);
        bytes
    };
    let mut out_of_order = Vec::from(SourceTree::TAG.bytes());
    out_of_order.extend_from_slice(&2_u32.to_le_bytes());
    out_of_order.extend_from_slice(&entry("b.rs"));
    out_of_order.extend_from_slice(&entry("a.rs"));
    assert_eq!(unframe::<SourceTree>(&out_of_order), Err(DecodeError::MapOrder));
}

#[test]
fn a_link_input_has_the_bytes_the_contract_states() {
    // Tripwire: the layout written out by hand from `contracts/README.md` after the requests `link-options`,
    // `link-native-objects` and `link-library-objects`. A field out of order here breaks every link.
    let input = LinkInput {
        output: LinkOutput::Command,
        objects: vec![Ref::new(digest_of_byte(0xa1))],
        libraries: Ref::new(digest_of_byte(0xb2)),
        directives: LinkDirectives {
            exported_symbols: Vec::new(),
            link_args: vec!["-zstack-size=65536".to_string()],
            native_libraries: Vec::new(),
            linker_lints: Vec::new(),
        },
        options: Ref::new(digest_of_byte(0xc3)),
        native: vec![NativeLibrary {
            name: "c".to_string(),
            objects: vec![Ref::new(digest_of_byte(0xd4)), Ref::new(digest_of_byte(0xe5))],
            always: false,
        }],
        named_native: vec![NativeLibrary {
            name: "z".to_string(),
            objects: vec![Ref::new(digest_of_byte(0xf6))],
            always: true,
        }],
        missing_native: vec!["nope".to_string()],
    };

    let mut expected = Vec::new();
    expected.extend_from_slice(&LinkInput::TAG.bytes());
    expected.extend_from_slice(&1_u32.to_le_bytes());
    expected.extend_from_slice(&1_u32.to_le_bytes());
    expected.extend_from_slice(&Object::TAG.bytes());
    expected.extend_from_slice(&[0xa1; 32]);
    expected.extend_from_slice(&LinkLibraries::TAG.bytes());
    expected.extend_from_slice(&[0xb2; 32]);
    expected.extend_from_slice(&0_u32.to_le_bytes());
    expected.extend_from_slice(&1_u32.to_le_bytes());
    expected.extend_from_slice(&18_u32.to_le_bytes());
    expected.extend_from_slice(b"-zstack-size=65536");
    expected.extend_from_slice(&0_u32.to_le_bytes());
    expected.extend_from_slice(&0_u32.to_le_bytes());
    expected.extend_from_slice(&Options::TAG.bytes());
    expected.extend_from_slice(&[0xc3; 32]);
    expected.extend_from_slice(&1_u32.to_le_bytes());
    expected.extend_from_slice(&1_u32.to_le_bytes());
    expected.extend_from_slice(b"c");
    expected.extend_from_slice(&2_u32.to_le_bytes());
    expected.extend_from_slice(&Object::TAG.bytes());
    expected.extend_from_slice(&[0xd4; 32]);
    expected.extend_from_slice(&Object::TAG.bytes());
    expected.extend_from_slice(&[0xe5; 32]);
    expected.push(0);
    // The libraries the directives name, found and not found, end the input.
    expected.extend_from_slice(&1_u32.to_le_bytes());
    expected.extend_from_slice(&1_u32.to_le_bytes());
    expected.extend_from_slice(b"z");
    expected.extend_from_slice(&1_u32.to_le_bytes());
    expected.extend_from_slice(&Object::TAG.bytes());
    expected.extend_from_slice(&[0xf6; 32]);
    expected.push(1);
    expected.extend_from_slice(&1_u32.to_le_bytes());
    expected.extend_from_slice(&4_u32.to_le_bytes());
    expected.extend_from_slice(b"nope");

    assert_eq!(hex(&LinkInput::TAG.bytes()), "2f4595d662ec9b3c");
    assert_eq!(frame(&input).unwrap(), expected);
    assert_eq!(unframe::<LinkInput>(&expected).unwrap(), input);

    // A native library's objects are part of the closure, or the link program could not read them from `/store`;
    // that holds for a library a directive names as for the toolchain's.
    let cited = citations(&expected).unwrap();
    assert_eq!(cited.len(), 6);
    assert_eq!(cited[4], Ref::<Object>::new(digest_of_byte(0xe5)).erase());
    assert_eq!(cited[5], Ref::<Object>::new(digest_of_byte(0xf6)).erase());

    // A link's own printed text ends its result, after the outcome.
    let failed = LinkResult {
        diagnostics: Ref::new(digest_of_byte(0xd1)),
        outcome: LinkOutcome::Failed {},
        standard_output: Ref::new(digest_of_byte(0x03)),
    };
    let framed = frame(&failed).unwrap();
    assert_eq!(hex(&LinkResult::TAG.bytes()), "1cf9bde86cadd06e");
    assert_eq!(&framed[48..52], [0, 0, 0, 0]);
    assert_eq!(&framed[52..60], Blob::TAG.bytes());
    assert_eq!(&framed[60..], [0x03; 32]);
    assert_eq!(unframe::<LinkResult>(&framed).unwrap(), failed);
}

#[test]
fn the_macro_edge_has_the_bytes_the_contract_states() {
    // Tripwire: the request and the three steps written out by hand from `contracts/proc-macro-edge.md`. Team macro
    // builds the guest from that page with its own mirror of these types; a selector or a field out of place here
    // would make the relay and the guest disagree only at run time.
    let variable = |name: &str, value: &str| EnvironmentVariable { name: name.to_string(), value: value.to_string() };
    let request = TokensRequest {
        macro_index: 2,
        force_show_panics: true,
        buffer: vec![0xaa, 0xbb],
        environment: vec![variable("A", "1")],
    };
    let mut expected = Vec::from(TokensRequest::TAG.bytes());
    expected.extend_from_slice(&2_u32.to_le_bytes());
    expected.push(1);
    expected.extend_from_slice(&2_u32.to_le_bytes());
    expected.extend_from_slice(&[0xaa, 0xbb]);
    expected.extend_from_slice(&[1, 0, 0, 0, 1, 0, 0, 0, b'A', 1, 0, 0, 0, b'1']);
    assert_eq!(hex(&TokensRequest::TAG.bytes()), "eea53c6a890af845");
    assert_eq!(frame(&request).unwrap(), expected);
    assert_eq!(unframe::<TokensRequest>(&expected).unwrap(), request);

    // The macro's environment keeps the rule of the compiler's: one environment, one request.
    let unsorted = TokensRequest { environment: vec![variable("B", ""), variable("A", "")], ..request };
    assert!(matches!(frame(&unsorted), Err(DecodeError::Invalid(_))));

    let call = MacroStep::Call { buffer: vec![7] };
    assert_eq!(to_plain(&call), [0, 0, 0, 0, 1, 0, 0, 0, 7]);

    let done = MacroStep::Done { reply: TokensReply { buffer: vec![8, 9] } };
    assert_eq!(to_plain(&done), [1, 0, 0, 0, 2, 0, 0, 0, 8, 9]);

    let panicked = MacroStep::Panicked { message: Some("no".to_string()) };
    assert_eq!(to_plain(&panicked), [2, 0, 0, 0, 1, 2, 0, 0, 0, b'n', b'o']);

    let unknown = MacroStep::Panicked { message: None };
    assert_eq!(to_plain(&unknown), [2, 0, 0, 0, 0]);
    assert_eq!(from_plain::<MacroStep>(&[2, 0, 0, 0, 0]).unwrap(), unknown);
}

#[test]
fn an_emit_result_has_the_bytes_the_contract_states() {
    // Tripwire: the layout written out by hand from `contracts/README.md` after the request `emit-unit-ir`, part 1.
    // Team emit writes it and the pipeline reads it with different code.
    assert_eq!(hex(&EmitResult::TAG.bytes()), "4fce7eb2b1eb4bd9");

    let emitted = EmitResult { outcome: EmitOutcome::Emitted { object: Ref::new(digest_of_byte(0x0b)) } };
    let mut expected = Vec::from(EmitResult::TAG.bytes());
    expected.extend_from_slice(&1_u32.to_le_bytes());
    expected.extend_from_slice(&Object::TAG.bytes());
    expected.extend_from_slice(&[0x0b; 32]);
    assert_eq!(frame(&emitted).unwrap(), expected);

    let refusal = Refusal { symbol: Some(3), location: None, message: "try_call".to_string() };
    let refused = EmitResult { outcome: EmitOutcome::Refused { refusals: vec![refusal] } };
    let mut expected = Vec::from(EmitResult::TAG.bytes());
    expected.extend_from_slice(&[0, 0, 0, 0, 1, 0, 0, 0]);
    expected.extend_from_slice(&[1, 3, 0, 0, 0, 0]);
    expected.extend_from_slice(&[8, 0, 0, 0]);
    expected.extend_from_slice(b"try_call");
    assert_eq!(frame(&refused).unwrap(), expected);
    assert_eq!(unframe::<EmitResult>(&expected).unwrap(), refused);

    // A refusal that names nothing would be a failed build with no reason: refused both ways.
    let silent = EmitResult { outcome: EmitOutcome::Refused { refusals: Vec::new() } };
    assert!(matches!(frame(&silent), Err(DecodeError::Invalid(_))));
}

#[test]
fn the_fields_added_to_options_and_unit_ir_are_where_the_contract_puts_them() {
    // Tripwire: `unstable_features`, `environment`, the six fields of the third revision and then the eight of
    // `sabi.options.v1` end `Options`; in `UnitIr` a function symbol's import follows its signature, a function's location follows its symbol, and `debug` is last. Teams analyse-lower and
    // emit each wrote these from the page.
    let variable = |name: &str, value: &str| EnvironmentVariable { name: name.to_string(), value: value.to_string() };
    let options = Options {
        crate_name: "c".to_string(),
        crate_types: Vec::new(),
        edition: "2024".to_string(),
        target: "t".to_string(),
        cfgs: Vec::new(),
        check_cfgs: Vec::new(),
        lints: Vec::new(),
        cap_lints: None,
        codegen: Vec::new(),
        unstable: Vec::new(),
        unstable_features: UnstableFeatures::Allow,
        environment: vec![variable("A", "wasm32")],
        native_libraries: vec!["z".to_string()],
        prints: vec!["cfg".to_string()],
        explain: Some("E0308".to_string()),
        version: false,
        verbose: true,
        help: false,
        test: true,
        diagnostic_width: Some(80),
        json: vec!["artifacts".to_string()],
        color: "never".to_string(),
        error_format: "short".to_string(),
        emit: vec!["mir=-".to_string()],
        remap_path_prefix: vec!["src=x".to_string()],
        remap_path_scope: vec!["macro".to_string()],
    };
    let framed = frame(&options).unwrap();
    let environment_ends = framed.len() - 33 - 80;
    assert_eq!(hex(&Options::TAG.bytes()), "531b0a0edf43c064");
    assert_eq!(&framed[environment_ends - 31..environment_ends - 19], [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]);
    assert_eq!(
        &framed[environment_ends - 19..environment_ends],
        [1, 0, 0, 0, 1, 0, 0, 0, b'A', 6, 0, 0, 0, b'w', b'a', b's', b'm', b'3', b'2']
    );
    assert_eq!(
        &framed[environment_ends..],
        [
            1, 0, 0, 0, 1, 0, 0, 0, b'z', // `native_libraries`
            1, 0, 0, 0, 3, 0, 0, 0, b'c', b'f', b'g', // `prints`
            1, 5, 0, 0, 0, b'E', b'0', b'3', b'0', b'8', // `explain`, present
            0, 1, 0, // `version`, `verbose`, `help`
            1, // `test`
            1, 80, 0, 0, 0, // `diagnostic_width`, present
            1, 0, 0, 0, 9, 0, 0, 0, b'a', b'r', b't', b'i', b'f', b'a', b'c', b't', b's', // `json`
            5, 0, 0, 0, b'n', b'e', b'v', b'e', b'r', // `color`
            5, 0, 0, 0, b's', b'h', b'o', b'r', b't', // `error_format`
            1, 0, 0, 0, 5, 0, 0, 0, b'm', b'i', b'r', b'=', b'-', // `emit`
            1, 0, 0, 0, 5, 0, 0, 0, b's', b'r', b'c', b'=', b'x', // `remap_path_prefix`
            1, 0, 0, 0, 5, 0, 0, 0, b'm', b'a', b'c', b'r', b'o', // `remap_path_scope`
        ]
    );
    assert_eq!(unframe::<Options>(&framed).unwrap(), options);

    // One environment has one encoding, or one compile would have two input digests; and a pair that could not be
    // an entry of a process environment is a producer's mistake, refused both ways and never passed to `env!`.
    let with = |environment: Vec<EnvironmentVariable>| Options { environment, ..options.clone() };
    let refused = [
        with(vec![variable("B", ""), variable("A", "")]),
        with(vec![variable("A", "1"), variable("A", "2")]),
        with(vec![variable("", "1")]),
        with(vec![variable("A=B", "1")]),
        with(vec![variable("A\0", "1")]),
        with(vec![variable("A", "1\0")]),
    ];
    for options in refused {
        assert!(matches!(frame(&options), Err(DecodeError::Invalid(_))), "{:?}", options.environment);

        let mut bytes = Vec::from(Options::TAG.bytes());
        crate::Plain::write(&options, &mut bytes);
        assert!(matches!(unframe::<Options>(&bytes), Err(DecodeError::Invalid(_))), "{:?}", options.environment);
    }

    // An `--emit` kind that names a file names one of the host, which no program can write: only `-`, standard
    // output, may follow the `=`.
    let emitting = |kind: &str| Options { emit: vec![kind.to_string()], ..options.clone() };
    assert!(frame(&emitting("dep-info")).is_ok());
    assert!(frame(&emitting("dep-info=-")).is_ok());
    assert!(matches!(frame(&emitting("dep-info=/home/me/demo.d")), Err(DecodeError::Invalid(_))));
    assert!(matches!(frame(&emitting("mir=")), Err(DecodeError::Invalid(_))));

    let imported = Symbol {
        name: "fd_write".to_string(),
        linkage: Linkage::Import,
        kind: SymbolKind::Function {
            signature: "()".to_string(),
            import: Some(WasmImport { module: "m".to_string(), field: "f".to_string() }),
        },
    };
    assert_eq!(
        &to_plain(&imported)[12..],
        [0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, b'(', b')', 1, 1, 0, 0, 0, b'm', 1, 0, 0, 0, b'f']
    );

    let defined = Symbol {
        name: "run".to_string(),
        linkage: Linkage::Export,
        kind: SymbolKind::Function { signature: "()".to_string(), import: None },
    };
    let function = Function { symbol: 1, location: Some(0), encoding: FunctionEncoding::ClifText, body: vec![b'x'] };
    assert_eq!(to_plain(&function), [1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, b'x']);

    let unit = UnitIr {
        name: "u".to_string(),
        target: "t".to_string(),
        cranelift_version: "v".to_string(),
        flags: BTreeMap::new(),
        symbols: vec![imported, defined],
        functions: vec![function],
        data: Vec::new(),
        source_files: vec!["a.rs".to_string()],
        source_locations: vec![SourceLocation { file: 0, line: 1, column: 1 }],
        debug: Some(DebugUnit { producer: "p".to_string(), directory: "d".to_string() }),
    };
    let framed = frame(&unit).unwrap();
    assert_eq!(&framed[framed.len() - 11..], [1, 1, 0, 0, 0, b'p', 1, 0, 0, 0, b'd']);
    assert_eq!(unframe::<UnitIr>(&framed).unwrap(), unit);

    // An import module on a symbol this unit defines is a producer's mistake, refused and not ignored.
    let mut wrong = unit;
    wrong.symbols[1].kind = SymbolKind::Function {
        signature: "()".to_string(),
        import: Some(WasmImport { module: "m".to_string(), field: "f".to_string() }),
    };
    assert!(matches!(frame(&wrong), Err(DecodeError::Invalid(_))));
}

#[test]
fn no_kind_changed_under_its_name() {
    // Tripwire: `contracts/shapes.txt` records the layout every kind name has ever stood for, and stores and run logs
    // hold artifacts under those names for ever. A field added, removed, retyped, renamed or moved under a recorded
    // name leaves every earlier artifact of that name unreadable, as happened to `rp.options.v1` on 2026-12-05. A
    // kind's shape holds the names of the kinds it refers to, so renaming one kind fails this test for each kind that
    // refers to it until that one is renamed too.
    //
    // A kind renamed for a new layout leaves its recorded line, and a line `superseded <old name> <new name>` says
    // which kind took its place: its artifacts belong to an earlier revision of the contracts, and a run given one
    // faults (`InputKind`).
    let lines = include_str!("../shapes.txt").lines().filter(|line| !line.is_empty() && !line.starts_with('#'));
    let (superseded_lines, shape_lines): (Vec<&str>, Vec<&str>) =
        lines.partition(|line| line.starts_with("superseded "));
    let recorded: BTreeMap<&str, &str> = shape_lines
        .into_iter()
        .map(|line| line.split_once(' ').expect("a line of shapes.txt is a name, a space, then the tag and shape"))
        .collect();
    let superseded: BTreeMap<&str, &str> = superseded_lines
        .into_iter()
        .map(|line| {
            let words: Vec<&str> = line.split(' ').collect();
            let [_, old, new] = words[..] else {
                panic!("a superseded line of shapes.txt is `superseded <old name> <new name>`: {line}")
            };
            (old, new)
        })
        .collect();

    for row in kinds() {
        let now = alloc::format!("{} {}", hex(&row.tag.bytes()), row.shape);
        let Some(was) = recorded.get(row.name) else {
            panic!("`{0}` is a new kind name: add this line to contracts/shapes.txt\n{0} {now}", row.name);
        };

        assert!(
            *was == now,
            "the layout of `{0}` changed under its name. A kind never changes: give the new layout a new name \
             (the next `.vN`), leave the recorded line as it is, and add a line for the new name.\n\
             recorded: {was}\n     now: {now}",
            row.name
        );
    }

    let is_kind = |name: &str| kinds().iter().any(|row| row.name == name);
    for name in recorded.keys() {
        let listed = is_kind(name);
        let retired = superseded.contains_key(name);
        assert!(listed != retired, "`{name}` is recorded in shapes.txt: it must be a kind, or superseded, not both");
    }
    for (old, new) in &superseded {
        let old_recorded = recorded.contains_key(old);
        let new_is_kind = is_kind(new);
        assert!(old_recorded, "`{old}` is superseded in shapes.txt but has no recorded line");
        assert!(new_is_kind, "`{old}` is superseded by `{new}`, which is no kind");
    }
}

#[test]
fn what_a_link_reads_of_a_library_set_is_the_linked_crates_in_link_order_without_proc_macros() {
    // Catches the two kinds drifting apart: a link that is handed the libraries in another order links another
    // module (of two libraries that define one symbol the linker takes the first, in silence), and a proc macro's
    // program in a link's closure is carried for nothing. The bytes are the layout written out by hand from
    // `contracts/README.md` (`sabi.link.libraries.v1`).
    let library = |name: &str, code: LibraryCode| Library {
        crate_name: name.to_string(),
        extern_name: None,
        metadata: Ref::new(digest_of_byte(1)),
        code,
        source: Some(Ref::new(digest_of_byte(4))),
    };
    let objects = |bytes: &[u8]| bytes.iter().map(|byte| Ref::<Object>::new(digest_of_byte(*byte))).collect::<Vec<_>>();
    let set = LibrarySet {
        libraries: vec![
            library("alloc", LibraryCode::Objects { objects: objects(&[0x21, 0x20]) }),
            library("derive", LibraryCode::ProcMacro { program: Ref::new(digest_of_byte(3)) }),
            library("empty", LibraryCode::Objects { objects: Vec::new() }),
            library("std", LibraryCode::Objects { objects: objects(&[0x22]) }),
        ],
    };

    // rustc's order, not the set's; the proc macro it names is left out, and so is the library it does not name.
    let read = LinkLibraries::of(&set, &[2, 1, 0]).unwrap();
    let in_link_order = ["empty", "alloc"].map(ToString::to_string);
    assert_eq!(read.libraries.iter().map(|library| library.crate_name.clone()).collect::<Vec<_>>(), in_link_order);

    // An index past the set's end is an analyse result of another set: an error, never a library skipped.
    assert_eq!(LinkLibraries::of(&set, &[0, 4]), Err(Unlinkable::Missing(4)));

    // A library with its metadata alone has nothing to link: rustc refuses the crate before any link, so an index
    // that names one is an error too, never a library skipped as a proc macro is.
    let mut checked = set.clone();
    checked.libraries[2].code = LibraryCode::Metadata {};
    assert_eq!(LinkLibraries::of(&checked, &[0, 2]), Err(Unlinkable::MetadataOnly(2)));

    // An empty list is a crate linked with no Rust crate: no library, though the set has some with objects. (Until
    // the analyse program filled the list, an empty one was read as every library of the set; a reading left behind
    // would link `panic_abort` into an unwinding program.)
    assert_eq!(LinkLibraries::of(&set, &[]), Ok(LinkLibraries { libraries: Vec::new() }));

    // The bytes of the list `alloc, empty`: a library with no objects is still a library of the link.
    let read = LinkLibraries::of(&set, &[0, 2]).unwrap();
    let expected_value = LinkLibraries {
        libraries: vec![
            LinkLibrary { crate_name: "alloc".to_string(), objects: objects(&[0x21, 0x20]) },
            LinkLibrary { crate_name: "empty".to_string(), objects: Vec::new() },
        ],
    };
    assert_eq!(read, expected_value);

    let mut expected = Vec::new();
    expected.extend_from_slice(&[0x3a, 0x74, 0xc8, 0x4c, 0xa0, 0xf0, 0x44, 0x42]);
    expected.extend_from_slice(&2_u32.to_le_bytes());
    expected.extend_from_slice(&5_u32.to_le_bytes());
    expected.extend_from_slice(b"alloc");
    expected.extend_from_slice(&2_u32.to_le_bytes());
    expected.extend_from_slice(&Object::TAG.bytes());
    expected.extend_from_slice(&[0x21; 32]);
    expected.extend_from_slice(&Object::TAG.bytes());
    expected.extend_from_slice(&[0x20; 32]);
    expected.extend_from_slice(&5_u32.to_le_bytes());
    expected.extend_from_slice(b"empty");
    expected.extend_from_slice(&0_u32.to_le_bytes());
    assert_eq!(frame(&read).unwrap(), expected);

    // Only objects are in the closure: no metadata, no source tree, no program.
    let cited = citations(&expected).unwrap();
    assert_eq!(cited, objects(&[0x21, 0x20]).iter().map(Ref::erase).collect::<Vec<_>>());
}

#[test]
fn an_artifact_of_no_listed_kind_is_refused_and_not_a_leaf() {
    // The bug this catches: a closure walk that takes an artifact of another contract revision for a leaf hands a
    // program an input with files missing, and the program fails far from the cause.
    let mut framed = Vec::from(Tag::of_name("rp.options.v0").bytes());
    framed.extend_from_slice(b"anything");

    let refused = citations(&framed);
    assert!(kind_name(Tag::of_name("rp.options.v0")).is_none());
    assert!(matches!(refused, Err(DecodeError::UnknownKind(_))));
}
