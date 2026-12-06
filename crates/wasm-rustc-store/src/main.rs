//! `wasm-rustc-store`: inspect and manipulate framed artifacts in the content-addressed store.
//!
//! ```text
//! wasm-rustc-store put --kind <kind name> <file>
//! wasm-rustc-store get <digest> [--payload]
//! wasm-rustc-store show <digest>
//! wasm-rustc-store kinds
//! ```

#![allow(clippy::print_stdout, clippy::print_stderr, reason = "CLI binary prints to stdout/stderr")]

use std::env;
use std::fs;
use std::io::{self, Write};
use std::process::ExitCode;

use wasm_rustc_contracts::{TAG_BYTES, Tag, citations, kind_name, kinds, tag_of};
use wasm_rustc_digest::Digest;
use wasm_rustc_store::Store;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let outcome =
        match words.as_slice() {
            ["put", "--kind", kind, file] => put(kind, file),
            ["get", hex] => get(hex, false),
            ["get", hex, "--payload"] => get(hex, true),
            ["show", hex] => show(hex),
            ["kinds"] => list_kinds(),
            _ => Err("usage: wasm-rustc-store <put --kind NAME FILE | get DIGEST [--payload] | show DIGEST | kinds>"
                .to_owned()),
        };

    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("wasm-rustc-store: {message}");
            ExitCode::FAILURE
        }
    }
}

fn put(kind: &str, file: &str) -> Result<(), String> {
    let tag = Tag::of_name(kind);
    if kind_name(tag).is_none() {
        return Err(format!("`{kind}` is not a listed artifact kind"));
    }
    let payload = fs::read(file).map_err(|error| format!("{file}: {error}"))?;
    let mut framed = Vec::with_capacity(TAG_BYTES + payload.len());
    framed.extend_from_slice(&tag.bytes());
    framed.extend_from_slice(&payload);

    let store = Store::from_environment();
    let digest = store.put(&framed).map_err(|error| format!("store put: {error}"))?;
    println!("stored kind={kind} digest={digest}");
    Ok(())
}

fn get(hex: &str, payload_only: bool) -> Result<(), String> {
    let digest = Digest::from_hex(hex).ok_or_else(|| format!("`{hex}` is not a 64-hex digest"))?;
    let store = Store::from_environment();
    let framed = store.get(digest).map_err(|error| format!("store get {digest}: {error}"))?;
    let out = if payload_only {
        framed.get(TAG_BYTES..).ok_or_else(|| format!("artifact {digest} shorter than tag"))?
    } else {
        framed.as_slice()
    };
    io::stdout().write_all(out).map_err(|error| format!("stdout write: {error}"))
}

fn show(hex: &str) -> Result<(), String> {
    let digest = Digest::from_hex(hex).ok_or_else(|| format!("`{hex}` is not a 64-hex digest"))?;
    let store = Store::from_environment();
    let framed = store.get(digest).map_err(|error| format!("store get {digest}: {error}"))?;
    let tag = tag_of(&framed).map_err(|error| format!("artifact {digest}: {error}"))?;
    let name = kind_name(tag).unwrap_or("unknown");
    let refs = citations(&framed).map_err(|error| format!("citations of {digest}: {error}"))?;
    println!("artifact digest={digest} kind={name} bytes={} citations={}", framed.len(), refs.len());
    for cited in refs {
        let cited_name = kind_name(cited.tag).unwrap_or("unknown");
        println!("cites kind={cited_name} digest={}", cited.digest);
    }
    Ok(())
}

#[allow(clippy::unnecessary_wraps)]
fn list_kinds() -> Result<(), String> {
    for row in kinds() {
        println!("{} {}", row.name, row.tag);
    }
    Ok(())
}
