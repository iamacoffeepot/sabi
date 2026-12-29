//! Browser-side artifact codec (`wasm32-unknown-unknown`) sharing exact wire framing and BLAKE3
//! hashing with `analyse.wasm`, `emit.wasm`, and `link.wasm`.

#![allow(unsafe_code, clippy::missing_panics_doc)]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::mem;
use std::ptr;
use std::slice;
use std::str;
use std::sync::Mutex;

use sabi_contracts::{
    AnalyseInput, AnalyseOutcome, AnalyseResult, Blob, Diagnostics, EmitOutcome, EmitResult, EnvironmentVariable, Kind,
    Library, LibraryCode, LibrarySet, LinkInput, LinkLibraries, LinkOutcome, LinkOutput, LinkResult, LintLevel,
    Options, Ref, SourceTree, TAG_BYTES, UnstableFeatures, frame, unframe,
};
use sabi_digest::Digest;

static RESULT: Mutex<Vec<u8>> = Mutex::new(Vec::new());

fn set_result(bytes: Vec<u8>) -> i32 {
    if let Ok(mut guard) = RESULT.lock() {
        *guard = bytes;
    }
    0
}

fn set_error(message: &str) -> i32 {
    if let Ok(mut guard) = RESULT.lock() {
        *guard = message.as_bytes().to_vec();
    }
    -1
}

/// Allocates a buffer of `len` bytes in linear memory for host writes.
#[unsafe(no_mangle)]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    let mut buf = Vec::<u8>::with_capacity(len);
    let ptr = buf.as_mut_ptr();
    mem::forget(buf);
    ptr
}

/// Frees a buffer previously returned by [`alloc`].
///
/// # Safety
///
/// `ptr` and `len` must match an allocation previously returned by [`alloc`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dealloc(ptr: *mut u8, len: usize) {
    if !ptr.is_null() {
        // SAFETY: caller upholds the allocation contract from `alloc`.
        drop(unsafe { Vec::from_raw_parts(ptr, 0, len) });
    }
}

/// Pointer to the latest result or error bytes.
#[unsafe(no_mangle)]
pub extern "C" fn result_ptr() -> *const u8 {
    RESULT.lock().map_or(ptr::null(), |guard| guard.as_ptr())
}

/// Byte length of the latest result or error bytes.
#[unsafe(no_mangle)]
pub extern "C" fn result_len() -> usize {
    RESULT.lock().map_or(0, |guard| guard.len())
}

/// Computes the 64-character lowercase hex BLAKE3 digest of `ptr..ptr+len`.
///
/// # Safety
///
/// `ptr` must be valid for reads of `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hash_blake3(ptr: *const u8, len: usize) -> i32 {
    // SAFETY: caller guarantees `ptr..ptr+len` is valid.
    let bytes = unsafe { slice::from_raw_parts(ptr, len) };
    set_result(Digest::of(bytes).to_string().into_bytes())
}

/// Packs source files + compiler options into framed artifacts for `analyse.wasm`.
///
/// Input binary layout:
/// - `root: str` (u32 LE len + UTF-8 bytes)
/// - `crate_name: str`
/// - `crate_type: str`
/// - `edition: str`
/// - `opt_level: str`
/// - `libraries_digest: [u8; 32]`
/// - `file_count: u32 LE`
/// - Repeated `file_count` times: `path: str`, `contents: bytes` (u32 LE len + bytes)
/// - Optional trailing `extra_codegen_count: u32 LE`, followed by `extra_codegen_count` strings
///   appended to `Options.codegen` (e.g. `strip=debuginfo`, `strip=symbols`).
/// - Optional trailing extended options (in order, each omitted if input ends):
///   - `cfg_count: u32 LE`, followed by `cfg_count` strings (`Options.cfgs`).
///   - `check_cfg_count: u32 LE`, followed by `check_cfg_count` strings (`Options.check_cfgs`).
///   - `env_count: u32 LE`, followed by `env_count` `(name: str, value: str)` pairs (`Options.environment`).
///   - `cap_lints: u32 LE` (`0` = none, `1` = allow, `2` = warn).
///
/// Output binary layout:
/// - `analyse_input_digest: [u8; 32]`
/// - `options_digest: [u8; 32]`
/// - `artifact_count: u32 LE`
/// - Repeated `artifact_count` times: `digest: [u8; 32]`, `framed_len: u32 LE`, `framed_bytes`
///
/// # Safety
///
/// `ptr` must be valid for reads of `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pack_analyse_input(ptr: *const u8, len: usize) -> i32 {
    // SAFETY: caller guarantees `ptr..ptr+len` is valid.
    let input = unsafe { slice::from_raw_parts(ptr, len) };
    match pack_analyse_inner(input) {
        Ok(bytes) => set_result(bytes),
        Err(message) => set_error(&message),
    }
}

type ExtendedOptions = (Vec<String>, Vec<String>, Vec<EnvironmentVariable>, Option<LintLevel>);

fn read_str_list(reader: &mut BinReader<'_>) -> Result<Vec<String>, String> {
    if reader.is_empty() {
        return Ok(Vec::new());
    }
    let count = reader.read_u32()? as usize;
    let mut items = Vec::with_capacity(count);
    for _ in 0..count {
        let item = reader.read_str()?;
        if !item.is_empty() {
            items.push(item);
        }
    }
    Ok(items)
}

fn read_extended_options(reader: &mut BinReader<'_>) -> Result<ExtendedOptions, String> {
    let cfgs = read_str_list(reader)?;
    let check_cfgs = read_str_list(reader)?;

    let mut env_map = BTreeMap::new();
    if !reader.is_empty() {
        let env_count = reader.read_u32()? as usize;
        for _ in 0..env_count {
            let name = reader.read_str()?;
            let value = reader.read_str()?;
            if !name.is_empty() {
                env_map.insert(name, value);
            }
        }
    }
    let environment = env_map.into_iter().map(|(name, value)| EnvironmentVariable { name, value }).collect();

    let cap_lints = if reader.is_empty() {
        None
    } else {
        match reader.read_u32()? {
            0 => None,
            1 => Some(LintLevel::Allow),
            2 => Some(LintLevel::Warn),
            other => return Err(format!("invalid cap_lints discriminant: {other}")),
        }
    };

    Ok((cfgs, check_cfgs, environment, cap_lints))
}

fn pack_analyse_inner(input: &[u8]) -> Result<Vec<u8>, String> {
    let mut reader = BinReader::new(input);
    let root = reader.read_str()?;
    let crate_name = reader.read_str()?;
    let crate_type = reader.read_str()?;
    let edition = reader.read_str()?;
    let opt_level = reader.read_str()?;
    let libraries_digest = reader.read_digest()?;
    let file_count = reader.read_u32()? as usize;

    let mut artifacts: Vec<(Digest, Vec<u8>)> = Vec::with_capacity(file_count + 3);
    let mut files: BTreeMap<String, Ref<Blob>> = BTreeMap::new();

    for _ in 0..file_count {
        let path = reader.read_str()?;
        let content = reader.read_bytes()?.to_vec();
        let (reference, framed) = frame_artifact(&Blob(content))?;
        files.insert(path, reference);
        artifacts.push((reference.digest(), framed));
    }

    let (source_ref, source_framed) = frame_artifact(&SourceTree { files })?;
    artifacts.push((source_ref.digest(), source_framed));

    let mut codegen = Vec::new();
    if !opt_level.is_empty() {
        codegen.push(format!("opt-level={opt_level}"));
    }
    if !reader.is_empty() {
        let extra_count = reader.read_u32()? as usize;
        for _ in 0..extra_count {
            let flag = reader.read_str()?;
            if !flag.is_empty() {
                codegen.push(flag);
            }
        }
    }

    let (cfgs, check_cfgs, environment, cap_lints) = read_extended_options(&mut reader)?;

    let options = Options {
        crate_name,
        crate_types: vec![crate_type],
        edition,
        target: "wasm32-unknown-unknown".to_owned(),
        cfgs,
        check_cfgs,
        lints: Vec::new(),
        cap_lints,
        codegen,
        unstable: Vec::new(),
        unstable_features: UnstableFeatures::Stable,
        environment,
        native_libraries: Vec::new(),
        prints: Vec::new(),
        explain: None,
        version: false,
        verbose: false,
        help: false,
        test: false,
        diagnostic_width: None,
        json: Vec::new(),
        color: String::new(),
        error_format: "json".to_owned(),
        emit: Vec::new(),
        remap_path_prefix: Vec::new(),
        remap_path_scope: Vec::new(),
    };
    let (options_ref, options_framed) = frame_artifact(&options)?;
    artifacts.push((options_ref.digest(), options_framed));

    let analyse_input =
        AnalyseInput { source: source_ref, root, options: options_ref, libraries: Ref::new(libraries_digest) };
    let (input_ref, input_framed) = frame_artifact(&analyse_input)?;
    artifacts.push((input_ref.digest(), input_framed));

    let mut out = Vec::new();
    out.extend_from_slice(input_ref.digest().bytes());
    out.extend_from_slice(options_ref.digest().bytes());
    write_artifacts(&mut out, &artifacts);
    Ok(out)
}

/// Extends a framed `LibrarySet` (such as the sysroot) with compiled workspace library crates.
///
/// Libraries are sorted canonically by `(crate_name, metadata_digest)` so that passing empty
/// `objects` for `.rmeta`-pipelined `analyse` produces the exact same library indices as passing
/// full `objects` for `link`.
///
/// Input binary layout:
/// - `base_library_set_framed: bytes` (u32 LE len + bytes)
/// - `added_count: u32 LE`
/// - Repeated `added_count` times:
///   - `crate_name: str`
///   - `extern_name: str` (empty string means `None`)
///   - `metadata_digest: [u8; 32]`
///   - `object_count: u32 LE` (`0` for `.rmeta`-pipelined `analyse`, `> 0` for `link`)
///   - Repeated `object_count` times: `object_digest: [u8; 32]`
///
/// Output binary layout:
/// - `library_set_digest: [u8; 32]`
/// - `artifact_count: u32 LE` (`1`)
/// - `digest: [u8; 32]`, `framed_len: u32 LE`, `framed_bytes`
///
/// # Safety
///
/// `ptr` must be valid for reads of `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pack_library_set(ptr: *const u8, len: usize) -> i32 {
    // SAFETY: caller guarantees `ptr..ptr+len` is valid.
    let input = unsafe { slice::from_raw_parts(ptr, len) };
    match pack_library_set_inner(input) {
        Ok(bytes) => set_result(bytes),
        Err(message) => set_error(&message),
    }
}

fn pack_library_set_inner(input: &[u8]) -> Result<Vec<u8>, String> {
    let mut reader = BinReader::new(input);
    let base_bytes = reader.read_bytes()?;
    let mut set: LibrarySet = unframe(base_bytes).map_err(|error| format!("unframe LibrarySet: {error}"))?;
    let added_count = reader.read_u32()? as usize;

    for _ in 0..added_count {
        let crate_name = reader.read_str()?;
        let extern_raw = reader.read_str()?;
        let extern_name = (!extern_raw.is_empty()).then_some(extern_raw);
        let metadata = Ref::new(reader.read_digest()?);
        let object_count = reader.read_u32()? as usize;
        let mut objects = Vec::with_capacity(object_count);
        for _ in 0..object_count {
            objects.push(Ref::new(reader.read_digest()?));
        }

        if let Some(existing) =
            set.libraries.iter_mut().find(|lib| lib.crate_name == crate_name && lib.metadata == metadata)
        {
            if existing.extern_name.is_none() {
                existing.extern_name = extern_name;
            }
            if !objects.is_empty() {
                existing.code = LibraryCode::Objects { objects };
            }
        } else {
            set.libraries.push(Library {
                crate_name,
                extern_name,
                metadata,
                code: LibraryCode::Objects { objects },
                source: None,
            });
        }
    }

    set.libraries.sort_by(|left, right| {
        left.crate_name.cmp(&right.crate_name).then_with(|| left.metadata.digest().cmp(&right.metadata.digest()))
    });

    let (set_ref, set_framed) = frame_artifact(&set)?;
    let artifacts = vec![(set_ref.digest(), set_framed)];
    let mut out = Vec::new();
    out.extend_from_slice(set_ref.digest().bytes());
    write_artifacts(&mut out, &artifacts);
    Ok(out)
}

/// Decodes a framed `AnalyseResult` into a UTF-8 JSON summary.
///
/// # Safety
///
/// `ptr` must be valid for reads of `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn unpack_analyse_result(ptr: *const u8, len: usize) -> i32 {
    // SAFETY: caller guarantees `ptr..ptr+len` is valid.
    let bytes = unsafe { slice::from_raw_parts(ptr, len) };
    let result: AnalyseResult = match unframe(bytes) {
        Ok(value) => value,
        Err(error) => return set_error(&format!("unframe AnalyseResult: {error}")),
    };

    let mut json = String::new();
    json.push('{');
    let _ = write!(
        json,
        "\"diagnostics\":\"{}\",\"standard_output\":\"{}\",\"standard_error\":\"{}\",",
        result.diagnostics.digest(),
        result.standard_output.digest(),
        result.standard_error.digest()
    );
    match result.outcome {
        AnalyseOutcome::Failed {} => {
            json.push_str("\"outcome\":\"failed\",\"units\":[]");
        }
        AnalyseOutcome::Stopped {} => {
            json.push_str("\"outcome\":\"stopped\",\"units\":[]");
        }
        AnalyseOutcome::Compiled { metadata, units, crate_types, .. } => {
            let _ = write!(json, "\"outcome\":\"compiled\",\"metadata\":\"{}\",\"units\":[", metadata.digest());
            for (index, unit) in units.iter().enumerate() {
                if index > 0 {
                    json.push(',');
                }
                let _ = write!(json, "\"{}\"", unit.digest());
            }
            json.push_str("],\"crate_types\":[");
            for (index, kind) in crate_types.iter().enumerate() {
                if index > 0 {
                    json.push(',');
                }
                push_json_str(&mut json, kind);
            }
            json.push(']');
        }
    }
    json.push('}');
    set_result(json.into_bytes())
}

/// Decodes a framed `EmitResult` into a UTF-8 JSON summary.
///
/// # Safety
///
/// `ptr` must be valid for reads of `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn unpack_emit_result(ptr: *const u8, len: usize) -> i32 {
    // SAFETY: caller guarantees `ptr..ptr+len` is valid.
    let bytes = unsafe { slice::from_raw_parts(ptr, len) };
    let result: EmitResult = match unframe(bytes) {
        Ok(value) => value,
        Err(error) => return set_error(&format!("unframe EmitResult: {error}")),
    };

    let mut json = String::new();
    json.push('{');
    match result.outcome {
        EmitOutcome::Emitted { object } => {
            let _ = write!(json, "\"outcome\":\"emitted\",\"object\":\"{}\"", object.digest());
        }
        EmitOutcome::Refused { refusals } => {
            json.push_str("\"outcome\":\"refused\",\"refusals\":[");
            for (index, refusal) in refusals.iter().enumerate() {
                if index > 0 {
                    json.push(',');
                }
                push_json_str(&mut json, &refusal.message);
            }
            json.push(']');
        }
    }
    json.push('}');
    set_result(json.into_bytes())
}

/// Builds framed `LinkLibraries` and `LinkInput` artifacts for `link.wasm`.
///
/// Input binary layout:
/// - `analyse_result_framed: bytes` (u32 LE len + bytes)
/// - `options_digest: [u8; 32]`
/// - `library_set_framed: bytes` (u32 LE len + bytes)
/// - `object_count: u32 LE`
/// - Repeated `object_count` times: `object_digest: [u8; 32]`
///
/// Output binary layout:
/// - `link_input_digest: [u8; 32]`
/// - `artifact_count: u32 LE`
/// - Repeated `artifact_count` times: `digest: [u8; 32]`, `framed_len: u32 LE`, `framed_bytes`
///
/// # Safety
///
/// `ptr` must be valid for reads of `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pack_link_input(ptr: *const u8, len: usize) -> i32 {
    // SAFETY: caller guarantees `ptr..ptr+len` is valid.
    let input = unsafe { slice::from_raw_parts(ptr, len) };
    match pack_link_inner(input) {
        Ok(bytes) => set_result(bytes),
        Err(message) => set_error(&message),
    }
}

fn pack_link_inner(input: &[u8]) -> Result<Vec<u8>, String> {
    let mut reader = BinReader::new(input);
    let analyse_bytes = reader.read_bytes()?;
    let options_digest = reader.read_digest()?;
    let library_set_bytes = reader.read_bytes()?;
    let object_count = reader.read_u32()? as usize;
    let mut objects = Vec::with_capacity(object_count);
    for _ in 0..object_count {
        objects.push(Ref::new(reader.read_digest()?));
    }

    let analyse: AnalyseResult = unframe(analyse_bytes).map_err(|error| format!("unframe AnalyseResult: {error}"))?;
    let AnalyseOutcome::Compiled { link, linked_libraries, symbols, .. } = analyse.outcome else {
        return Err("cannot link an uncompiled AnalyseResult".to_owned());
    };
    let library_set: LibrarySet = unframe(library_set_bytes).map_err(|error| format!("unframe LibrarySet: {error}"))?;
    let link_libraries = LinkLibraries::of(&library_set, &linked_libraries)
        .map_err(|index| format!("linked library index {index} out of bounds"))?;
    let (libs_ref, libs_framed) = frame_artifact(&link_libraries)?;
    objects.splice(0..0, symbols);

    let link_input = LinkInput {
        output: LinkOutput::Component,
        objects,
        libraries: libs_ref,
        directives: link,
        options: Ref::new(options_digest),
        native: Vec::new(),
        named_native: Vec::new(),
        missing_native: Vec::new(),
    };
    let (input_ref, input_framed) = frame_artifact(&link_input)?;

    let artifacts = vec![(libs_ref.digest(), libs_framed), (input_ref.digest(), input_framed)];
    let mut out = Vec::new();
    out.extend_from_slice(input_ref.digest().bytes());
    write_artifacts(&mut out, &artifacts);
    Ok(out)
}

/// Decodes a framed `LinkResult` into a UTF-8 JSON summary.
///
/// # Safety
///
/// `ptr` must be valid for reads of `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn unpack_link_result(ptr: *const u8, len: usize) -> i32 {
    // SAFETY: caller guarantees `ptr..ptr+len` is valid.
    let bytes = unsafe { slice::from_raw_parts(ptr, len) };
    let result: LinkResult = match unframe(bytes) {
        Ok(value) => value,
        Err(error) => return set_error(&format!("unframe LinkResult: {error}")),
    };

    let mut json = String::new();
    json.push('{');
    let _ = write!(
        json,
        "\"diagnostics\":\"{}\",\"standard_output\":\"{}\",",
        result.diagnostics.digest(),
        result.standard_output.digest()
    );
    match result.outcome {
        LinkOutcome::Failed {} => {
            json.push_str("\"outcome\":\"failed\"");
        }
        LinkOutcome::Linked { module } => {
            let _ = write!(json, "\"outcome\":\"linked\",\"module\":\"{}\"", module.digest());
        }
    }
    json.push('}');
    set_result(json.into_bytes())
}

/// Decodes a framed `Diagnostics` artifact into newline-separated JSON lines.
///
/// # Safety
///
/// `ptr` must be valid for reads of `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn unpack_diagnostics(ptr: *const u8, len: usize) -> i32 {
    // SAFETY: caller guarantees `ptr..ptr+len` is valid.
    let bytes = unsafe { slice::from_raw_parts(ptr, len) };
    let diagnostics: Diagnostics = match unframe(bytes) {
        Ok(value) => value,
        Err(error) => return set_error(&format!("unframe Diagnostics: {error}")),
    };
    let joined = diagnostics.items.join("\n");
    set_result(joined.into_bytes())
}

/// Strips the 8-byte artifact tag from a leaf artifact (`Blob`, `Module`, `Object`, `CrateMetadata`).
///
/// # Safety
///
/// `ptr` must be valid for reads of `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn unpack_leaf(ptr: *const u8, len: usize) -> i32 {
    // SAFETY: caller guarantees `ptr..ptr+len` is valid.
    let bytes = unsafe { slice::from_raw_parts(ptr, len) };
    let Some(payload) = bytes.get(TAG_BYTES..) else {
        return set_error("leaf artifact shorter than tag");
    };
    set_result(payload.to_vec())
}

fn frame_artifact<K: Kind>(value: &K) -> Result<(Ref<K>, Vec<u8>), String> {
    let bytes = frame(value).map_err(|error| format!("frame {}: {error}", K::NAME))?;
    let digest = Digest::of(&bytes);
    Ok((Ref::new(digest), bytes))
}

fn write_artifacts(out: &mut Vec<u8>, artifacts: &[(Digest, Vec<u8>)]) {
    let count = u32::try_from(artifacts.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&count.to_le_bytes());
    for (digest, framed) in artifacts {
        out.extend_from_slice(digest.bytes());
        let len = u32::try_from(framed.len()).unwrap_or(u32::MAX);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(framed);
    }
}

fn push_json_str(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

struct BinReader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> BinReader<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    const fn is_empty(&self) -> bool {
        self.offset >= self.bytes.len()
    }

    fn read_exact(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self.offset.checked_add(len).ok_or_else(|| "buffer overflow".to_owned())?;
        let slice = self.bytes.get(self.offset..end).ok_or_else(|| "unexpected EOF".to_owned())?;
        self.offset = end;
        Ok(slice)
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        let bytes = self.read_exact(4)?;
        let array: [u8; 4] = bytes.try_into().map_err(|_| "short u32".to_owned())?;
        Ok(u32::from_le_bytes(array))
    }

    fn read_bytes(&mut self) -> Result<&'a [u8], String> {
        let len = self.read_u32()? as usize;
        self.read_exact(len)
    }

    fn read_str(&mut self) -> Result<String, String> {
        let bytes = self.read_bytes()?;
        str::from_utf8(bytes).map(ToOwned::to_owned).map_err(|error| format!("invalid UTF-8: {error}"))
    }

    fn read_digest(&mut self) -> Result<Digest, String> {
        let bytes = self.read_exact(32)?;
        let array: [u8; 32] = bytes.try_into().map_err(|_| "short digest".to_owned())?;
        Ok(Digest::from_bytes(array))
    }
}

#[cfg(test)]
mod trailing_codegen_tests {
    use super::*;

    fn extract_options(packed: &[u8]) -> Options {
        let options_digest = Digest::from_bytes(packed[32..64].try_into().expect("options digest slice"));
        let mut cursor = 64;
        let count = u32::from_le_bytes(packed[cursor..cursor + 4].try_into().expect("artifact count")) as usize;
        cursor += 4;
        for _ in 0..count {
            let d = Digest::from_bytes(packed[cursor..cursor + 32].try_into().expect("artifact digest"));
            cursor += 32;
            let len = u32::from_le_bytes(packed[cursor..cursor + 4].try_into().expect("artifact len")) as usize;
            cursor += 4;
            let framed = &packed[cursor..cursor + len];
            cursor += len;
            if d == options_digest {
                return unframe::<Options>(framed).expect("unframe options");
            }
        }
        panic!("options artifact missing from packed output");
    }

    #[test]
    fn pack_analyse_appends_trailing_codegen_flags() {
        let mut buf = Vec::new();
        let push_str = |out: &mut Vec<u8>, s: &str| {
            let len = u32::try_from(s.len()).expect("string len fits u32");
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(s.as_bytes());
        };
        push_str(&mut buf, "src/lib.rs");
        push_str(&mut buf, "demo");
        push_str(&mut buf, "cdylib");
        push_str(&mut buf, "2024");
        push_str(&mut buf, "2");
        buf.extend_from_slice(&[0u8; 32]);
        buf.extend_from_slice(&0u32.to_le_bytes());

        let legacy_options = extract_options(&pack_analyse_inner(&buf).expect("legacy pack"));
        assert_eq!(legacy_options.codegen, vec!["opt-level=2".to_owned()]);

        buf.extend_from_slice(&1u32.to_le_bytes());
        push_str(&mut buf, "strip=debuginfo");

        let options = extract_options(&pack_analyse_inner(&buf).expect("pack with strip"));
        assert_eq!(options.codegen, vec!["opt-level=2".to_owned(), "strip=debuginfo".to_owned()]);

        buf.extend_from_slice(&1u32.to_le_bytes());
        push_str(&mut buf, "feature=\"std\"");
        buf.extend_from_slice(&1u32.to_le_bytes());
        push_str(&mut buf, "cfg(docsrs,test)");
        buf.extend_from_slice(&2u32.to_le_bytes());
        push_str(&mut buf, "OUT_DIR");
        push_str(&mut buf, "/out");
        push_str(&mut buf, "CARGO_PKG_NAME");
        push_str(&mut buf, "demo");
        buf.extend_from_slice(&1u32.to_le_bytes());

        let extended = extract_options(&pack_analyse_inner(&buf).expect("pack with extended options"));
        assert_eq!(extended.cfgs, vec!["feature=\"std\"".to_owned()]);
        assert_eq!(extended.check_cfgs, vec!["cfg(docsrs,test)".to_owned()]);
        assert_eq!(extended.cap_lints, Some(LintLevel::Allow));
        assert_eq!(
            extended.environment,
            vec![
                EnvironmentVariable { name: "CARGO_PKG_NAME".to_owned(), value: "demo".to_owned() },
                EnvironmentVariable { name: "OUT_DIR".to_owned(), value: "/out".to_owned() },
            ]
        );
    }

    #[test]
    fn pack_library_set_keeps_canonical_indices_between_metadata_and_link_sets() {
        let base_framed = frame(&LibrarySet::default()).expect("frame empty LibrarySet");
        let push_bytes = |out: &mut Vec<u8>, bytes: &[u8]| {
            let len = u32::try_from(bytes.len()).expect("len fits u32");
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(bytes);
        };
        let push_str = |out: &mut Vec<u8>, text: &str| push_bytes(out, text.as_bytes());

        let meta_a = [0xAAu8; 32];
        let meta_b = [0xBBu8; 32];
        let obj_a = [0x11u8; 32];
        let obj_b = [0x22u8; 32];

        // 1. Metadata-only pipelined set for analyse (empty objects, intentionally unsorted input).
        let mut analyse_buf = Vec::new();
        push_bytes(&mut analyse_buf, &base_framed);
        analyse_buf.extend_from_slice(&2u32.to_le_bytes());
        push_str(&mut analyse_buf, "sim");
        push_str(&mut analyse_buf, "sim");
        analyse_buf.extend_from_slice(&meta_b);
        analyse_buf.extend_from_slice(&0u32.to_le_bytes());
        push_str(&mut analyse_buf, "palette");
        push_str(&mut analyse_buf, "");
        analyse_buf.extend_from_slice(&meta_a);
        analyse_buf.extend_from_slice(&0u32.to_le_bytes());

        let packed_analyse = pack_library_set_inner(&analyse_buf).expect("pack pipelined set");
        let len_a = u32::from_le_bytes(packed_analyse[68..72].try_into().expect("len")) as usize;
        let set_analyse: LibrarySet = unframe(&packed_analyse[72..72 + len_a]).expect("unframe analyse set");

        // 2. Full-objects set for link.
        let mut link_buf = Vec::new();
        push_bytes(&mut link_buf, &base_framed);
        link_buf.extend_from_slice(&2u32.to_le_bytes());
        push_str(&mut link_buf, "sim");
        push_str(&mut link_buf, "sim");
        link_buf.extend_from_slice(&meta_b);
        link_buf.extend_from_slice(&1u32.to_le_bytes());
        link_buf.extend_from_slice(&obj_b);
        push_str(&mut link_buf, "palette");
        push_str(&mut link_buf, "");
        link_buf.extend_from_slice(&meta_a);
        link_buf.extend_from_slice(&1u32.to_le_bytes());
        link_buf.extend_from_slice(&obj_a);

        let packed_link = pack_library_set_inner(&link_buf).expect("pack link set");
        let len_l = u32::from_le_bytes(packed_link[68..72].try_into().expect("len")) as usize;
        let set_link: LibrarySet = unframe(&packed_link[72..72 + len_l]).expect("unframe link set");

        assert_eq!(set_analyse.libraries.len(), 2);
        assert_eq!(set_link.libraries.len(), 2);
        assert_eq!(set_analyse.libraries[0].crate_name, "palette");
        assert_eq!(set_analyse.libraries[1].crate_name, "sim");
        assert_eq!(set_link.libraries[0].crate_name, "palette");
        assert_eq!(set_link.libraries[1].crate_name, "sim");
        assert_eq!(set_analyse.libraries[0].extern_name, None);
        assert_eq!(set_analyse.libraries[1].extern_name.as_deref(), Some("sim"));
        assert!(matches!(set_analyse.libraries[0].code, LibraryCode::Objects { ref objects } if objects.is_empty()));
        assert!(matches!(set_link.libraries[0].code, LibraryCode::Objects { ref objects } if objects.len() == 1));
    }
}
