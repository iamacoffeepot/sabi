//! Zero-dependency WebAssembly binary inspector for `cargo xtask verify browser-surface`.
//!
//! Checks every built compiler `.wasm` module (`analyse`, `emit`, `link`) for:
//! - raw byte size (plus brotli/gzip compressed sizes when available on `PATH`),
//! - exact imported `(module, field)` surface (failing on any import outside `wasi_snapshot_preview1`),
//! - presence of a WebAssembly exception-handling tag section (`id = 13`),
//! - the WebAssembly features the linker recorded in the `target_features` custom section (the features the module's
//!   code was compiled to use, each with its prefix: `+` used, `-` disallowed, `=` required),
//! - exported function/memory names.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::str;
use std::thread;

use wasm_rustc_digest::Digest;

const WASM_MAGIC: &[u8; 8] = b"\0asm\x01\x00\x00\x00";
const SECTION_CUSTOM: u8 = 0;
const SECTION_IMPORT: u8 = 2;
const SECTION_EXPORT: u8 = 7;
const SECTION_TAG: u8 = 13;

/// Summary of one inspected `.wasm` module.
#[derive(Debug)]
pub struct ModuleSurface {
    pub bytes: usize,
    pub digest: Digest,
    pub imports: BTreeMap<String, Vec<String>>,
    pub exports: Vec<String>,
    pub has_tag_section: bool,
    /// The `target_features` section's entries, each as its prefix and name (`+simd128`), in the section's order.
    pub features: Vec<String>,
}

/// Inspects `build/programs/{analyse,emit,link}.wasm`, printing sizes and verifying the WASI-only import surface.
pub fn check_all(root: &Path) -> Result<(), String> {
    let programs_dir = root.join("build/programs");
    let mut violations = Vec::new();
    let mut total_bytes = 0usize;
    let mut total_brotli = 0usize;
    let mut have_all_brotli = true;

    for name in ["analyse", "emit", "link"] {
        let path = programs_dir.join(format!("{name}.wasm"));
        if !path.is_file() {
            return Err(format!("missing {} (run `cargo xtask build {name}` first)", path.display()));
        }
        let bytes = fs::read(&path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let surface = inspect(&bytes).map_err(|error| format!("{}: {error}", path.display()))?;
        total_bytes += surface.bytes;

        let brotli_bytes = compressed_size("brotli", &["-6", "-c"], &bytes);
        let gzip_bytes = compressed_size("gzip", &["-6", "-c"], &bytes);
        if let Some(br) = brotli_bytes {
            total_brotli += br;
        } else {
            have_all_brotli = false;
        }

        let import_count: usize = surface.imports.values().map(Vec::len).sum();
        let wasi_only = surface.imports.keys().all(|module| module == "wasi_snapshot_preview1");
        if !wasi_only {
            for (module, fields) in &surface.imports {
                if module != "wasi_snapshot_preview1" {
                    violations
                        .push(format!("{name}.wasm imports non-WASI module `{module}` ({} fields)", fields.len()));
                }
            }
        }

        let br_note = brotli_bytes.map_or_else(|| "n/a".to_owned(), |n| n.to_string());
        let gz_note = gzip_bytes.map_or_else(|| "n/a".to_owned(), |n| n.to_string());
        let _ = writeln!(
            io::stdout(),
            "browser-surface program={name} bytes={} brotli_bytes={br_note} gzip_bytes={gz_note} \
             imports={import_count} wasi_only={wasi_only} exceptions={} features={} exports={} digest={}",
            surface.bytes,
            surface.has_tag_section,
            surface.features.join(","),
            surface.exports.join(","),
            surface.digest
        );
        for (module, fields) in &surface.imports {
            let _ = writeln!(io::stdout(), "  import {module}: {}", fields.join(", "));
        }
    }

    let total_br = if have_all_brotli {
        total_brotli.to_string()
    } else {
        "n/a".to_owned()
    };
    let _ = writeln!(
        io::stdout(),
        "browser-surface total_bytes={total_bytes} total_brotli_bytes={total_br} status={}",
        if violations.is_empty() {
            "ok"
        } else {
            "fail"
        }
    );

    if violations.is_empty() {
        Ok(())
    } else {
        Err(format!("non-WASI imports detected:\n  {}", violations.join("\n  ")))
    }
}

/// Parses sections of a binary WebAssembly module to extract imports, exports, and tag-section presence.
pub fn inspect(bytes: &[u8]) -> Result<ModuleSurface, String> {
    if bytes.len() < WASM_MAGIC.len() || &bytes[..WASM_MAGIC.len()] != WASM_MAGIC {
        return Err("file does not start with WebAssembly v1 header".to_owned());
    }

    let mut cursor = Cursor::new(&bytes[WASM_MAGIC.len()..]);
    let mut imports: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut exports = Vec::new();
    let mut has_tag_section = false;
    let mut features = Vec::new();

    while !cursor.is_empty() {
        let section_id = cursor.read_byte()?;
        let section_len = cursor.read_u32_leb()? as usize;
        let payload = cursor.read_slice(section_len)?;
        match section_id {
            SECTION_IMPORT => parse_imports(payload, &mut imports)?,
            SECTION_EXPORT => parse_exports(payload, &mut exports)?,
            SECTION_TAG => has_tag_section = true,
            SECTION_CUSTOM => parse_custom(payload, &mut features)?,
            _ => {}
        }
    }

    for fields in imports.values_mut() {
        fields.sort();
    }
    exports.sort();

    Ok(ModuleSurface { bytes: bytes.len(), digest: Digest::of(bytes), imports, exports, has_tag_section, features })
}

fn parse_imports(payload: &[u8], out: &mut BTreeMap<String, Vec<String>>) -> Result<(), String> {
    let mut cursor = Cursor::new(payload);
    let count = cursor.read_u32_leb()?;
    for _ in 0..count {
        let module = cursor.read_name()?;
        let field = cursor.read_name()?;
        let kind = cursor.read_byte()?;
        match kind {
            0x00 => {
                // Function type index.
                let _ = cursor.read_u32_leb()?;
            }
            0x01 => {
                // Table: elemtype + limits.
                let _ = cursor.read_byte()?;
                skip_limits(&mut cursor)?;
            }
            0x02 => {
                // Memory: limits.
                skip_limits(&mut cursor)?;
            }
            0x03 => {
                // Global: valtype + mutability.
                let _ = cursor.read_byte()?;
                let _ = cursor.read_byte()?;
            }
            0x04 => {
                // Tag: attribute + type index.
                let _ = cursor.read_byte()?;
                let _ = cursor.read_u32_leb()?;
            }
            other => return Err(format!("unsupported WASM import descriptor 0x{other:02x}")),
        }
        out.entry(module).or_default().push(field);
    }
    Ok(())
}

fn parse_exports(payload: &[u8], out: &mut Vec<String>) -> Result<(), String> {
    let mut cursor = Cursor::new(payload);
    let count = cursor.read_u32_leb()?;
    for _ in 0..count {
        let name = cursor.read_name()?;
        let _kind = cursor.read_byte()?;
        let _index = cursor.read_u32_leb()?;
        out.push(name);
    }
    Ok(())
}

/// A custom section's entries when it is `target_features`: a count, then for each a prefix byte and a name.
fn parse_custom(payload: &[u8], out: &mut Vec<String>) -> Result<(), String> {
    let mut cursor = Cursor::new(payload);
    if cursor.read_name()? != "target_features" {
        return Ok(());
    }
    let count = cursor.read_u32_leb()?;
    for _ in 0..count {
        let prefix = char::from(cursor.read_byte()?);
        let name = cursor.read_name()?;
        out.push(format!("{prefix}{name}"));
    }
    Ok(())
}

fn skip_limits(cursor: &mut Cursor<'_>) -> Result<(), String> {
    let flags = cursor.read_byte()?;
    let _min = cursor.read_u64_leb()?;
    if (flags & 0x01) != 0 {
        let _max = cursor.read_u64_leb()?;
    }
    Ok(())
}

fn compressed_size(tool: &str, args: &[&str], bytes: &[u8]) -> Option<usize> {
    let mut child = Command::new(tool)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let writer = thread::spawn({
        let data = bytes.to_vec();
        move || {
            let _ = stdin.write_all(&data);
        }
    });
    let output = child.wait_with_output().ok()?;
    let _ = writer.join();
    output.status.success().then_some(output.stdout.len())
}

struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    const fn is_empty(&self) -> bool {
        self.offset >= self.bytes.len()
    }

    fn read_byte(&mut self) -> Result<u8, String> {
        let byte = *self.bytes.get(self.offset).ok_or_else(|| "unexpected EOF in WASM module".to_owned())?;
        self.offset += 1;
        Ok(byte)
    }

    fn read_slice(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self.offset.checked_add(len).ok_or_else(|| "WASM section length overflow".to_owned())?;
        let slice = self.bytes.get(self.offset..end).ok_or_else(|| "truncated WASM section".to_owned())?;
        self.offset = end;
        Ok(slice)
    }

    fn read_u32_leb(&mut self) -> Result<u32, String> {
        let value = self.read_u64_leb()?;
        u32::try_from(value).map_err(|_| "WASM u32 LEB128 overflow".to_owned())
    }

    fn read_u64_leb(&mut self) -> Result<u64, String> {
        let mut result = 0u64;
        let mut shift = 0u32;
        for _ in 0..10 {
            let byte = self.read_byte()?;
            result |= u64::from(byte & 0x7f) << shift;
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
            shift += 7;
        }
        Err("unterminated WASM LEB128 integer".to_owned())
    }

    fn read_name(&mut self) -> Result<String, String> {
        let len = self.read_u32_leb()? as usize;
        let slice = self.read_slice(len)?;
        str::from_utf8(slice)
            .map(ToOwned::to_owned)
            .map_err(|error| format!("invalid UTF-8 name in WASM module: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::inspect;

    #[test]
    fn parses_imports_exports_tag_section_and_target_features() {
        // Minimal module with 1 WASI import, 1 export `_start`, and 1 tag section.
        let mut module = Vec::new();
        module.extend_from_slice(b"\0asm\x01\x00\x00\x00");
        // Type section (id=1): 1 func type () -> ()
        module.extend_from_slice(&[1, 4, 1, 0x60, 0, 0]);
        // Import section (id=2): "wasi_snapshot_preview1"."proc_exit" func type 0
        let mut imp = Vec::new();
        imp.push(1);
        imp.push(22);
        imp.extend_from_slice(b"wasi_snapshot_preview1");
        imp.push(9);
        imp.extend_from_slice(b"proc_exit");
        imp.extend_from_slice(&[0x00, 0x00]);
        module.push(2);
        module.push(u8::try_from(imp.len()).expect("short section"));
        module.extend_from_slice(&imp);
        // Tag section (id=13): 1 tag, attr 0, type 0
        module.extend_from_slice(&[13, 3, 1, 0, 0]);
        // Export section (id=7): "_start" func 0
        module.extend_from_slice(&[7, 10, 1, 6]);
        module.extend_from_slice(b"_start");
        module.extend_from_slice(&[0x00, 0x00]);
        // Custom section (id=0) "target_features": `+simd128`, `+bulk-memory`.
        let mut features = vec![15];
        features.extend_from_slice(b"target_features");
        features.extend_from_slice(&[2, b'+', 7]);
        features.extend_from_slice(b"simd128");
        features.extend_from_slice(&[b'+', 11]);
        features.extend_from_slice(b"bulk-memory");
        module.push(0);
        module.push(u8::try_from(features.len()).expect("short section"));
        module.extend_from_slice(&features);

        let surface = inspect(&module).expect("valid module");
        assert!(surface.has_tag_section);
        assert_eq!(surface.features, vec!["+simd128", "+bulk-memory"]);
        assert_eq!(surface.exports, vec!["_start"]);
        assert_eq!(
            surface.imports.get("wasi_snapshot_preview1").map(Vec::as_slice),
            Some(&["proc_exit".to_owned()][..])
        );
    }
}
