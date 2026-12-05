//! `wasm-rustc-store`: put and get artifacts by hand.
//!
//! ```text
//! wasm-rustc-store put --kind <kind name> <payload file>     frame a payload and store it
//! wasm-rustc-store put-framed <file>                         store bytes that already begin with a tag
//! wasm-rustc-store put-tree <directory>                      store a directory as a SourceTree
//! wasm-rustc-store put-archive <file.a>                      store each member of an `ar` archive as an Object
//! wasm-rustc-store get <digest> [--payload] [-o <file>]      write an artifact's bytes (or its payload) out
//! wasm-rustc-store show <digest>                             kind, size and references
//! wasm-rustc-store diagnostics <digest>                     a Diagnostics artifact as native rustc prints it: one JSON object per line
//! wasm-rustc-store closure <digest>                          every digest reachable from an artifact
//! wasm-rustc-store kinds                                     every kind of these contracts: name, tag bytes, shape
//! wasm-rustc-store digest <file>                             the digest a file's bytes would be stored under
//! wasm-rustc-store verify                                    check every file is named by its digest and decodes, and count
//!                                                    those written under other contracts
//! ```
//!
//! Each prints one `key=value` line per fact, status first, for scripts to read.

#![allow(clippy::print_stdout, clippy::print_stderr, reason = "CLI binary prints to stdout/stderr")]

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use wasm_rustc_contracts::{Diagnostics, Ref, TAG_BYTES, Tag, kind_name, kinds, tag_of};
use wasm_rustc_digest::Digest;
use wasm_rustc_store::{Store, StoreError, put_archive, put_source_tree};

fn main() -> ExitCode {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match run(&Store::from_environment(), &words) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Problem::Usage) => {
            eprintln!(
                "usage: wasm-rustc-store put --kind <kind> <file> | put-framed <file> | put-tree <dir> | put-archive <file.a> | get <digest> [--payload] [-o <file>] | show <digest> | closure <digest> | kinds | digest <file> | verify"
            );
            ExitCode::from(2)
        }
        Err(Problem::Store(error)) => {
            eprintln!("wasm-rustc-store: {error}");
            ExitCode::FAILURE
        }
    }
}

enum Problem {
    Usage,
    Store(StoreError),
}

impl From<StoreError> for Problem {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<io::Error> for Problem {
    fn from(error: io::Error) -> Self {
        Self::Store(StoreError::Io(error))
    }
}

fn digest(text: &str) -> Result<Digest, Problem> {
    Digest::from_hex(text).ok_or(Problem::Usage)
}

fn run(store: &Store, words: &[&str]) -> Result<(), Problem> {
    match words {
        ["put", "--kind", kind, file] => {
            if kind_name(Tag::of_name(kind)).is_none() {
                let reason = format!("`{kind}` is not a kind of these contracts (`wasm-rustc-store kinds` lists them)");
                return Err(Problem::Store(StoreError::Io(io::Error::other(reason))));
            }

            let mut framed = Vec::from(Tag::of_name(kind).bytes());
            framed.extend_from_slice(&fs::read(file)?);
            println!("stored kind={kind} digest={}", store.put(&framed)?);
        }
        ["put-framed", file] => {
            let framed = fs::read(file)?;
            let kind = tag_of(&framed).map_err(|error| StoreError::Decode(Digest::of(&framed), error))?;
            println!("stored kind={kind} digest={}", store.put(&framed)?);
        }
        ["put-tree", directory] => {
            let tree = put_source_tree(store, Path::new(directory))?;
            println!("stored kind=wasm_rustc.source_tree.v1 digest={}", tree.digest());
        }
        ["put-archive", file] => {
            // One line per member, in the archive's order: the order `NativeLibrary.objects` wants.
            for (name, object) in put_archive(store, &fs::read(file)?)? {
                println!("stored kind=wasm_rustc.object.v1 member={name} digest={}", object.digest());
            }
        }
        ["get", name, rest @ ..] => {
            let framed = store.get(digest(name)?)?;
            let (bytes, output) = match rest {
                [] => (&framed[..], None),
                ["--payload"] => (&framed[TAG_BYTES..], None),
                ["-o", file] => (&framed[..], Some(*file)),
                ["--payload", "-o", file] => (&framed[TAG_BYTES..], Some(*file)),
                _ => return Err(Problem::Usage),
            };
            match output {
                Some(file) => fs::write(file, bytes)?,
                None => io::stdout().write_all(bytes)?,
            }
        }
        ["show", name] => {
            let name = digest(name)?;
            let framed = store.get(name)?;
            let tag = tag_of(&framed).map_err(|error| StoreError::Decode(name, error))?;
            let listed = if kind_name(tag).is_some() {
                "listed"
            } else {
                "unlisted"
            };
            println!("{listed} kind={tag} digest={name} payload_bytes={}", framed.len() - TAG_BYTES);
            for reference in store.citations(name)? {
                println!("cites kind={} digest={}", reference.tag, reference.digest);
            }
        }
        ["diagnostics", name] => {
            let diagnostics: Diagnostics = store.get_kind(Ref::new(digest(name)?))?;
            let mut out = io::stdout().lock();
            for item in &diagnostics.items {
                writeln!(out, "{item}")?;
            }
        }
        ["closure", name] => {
            for reached in store.closure(digest(name)?)? {
                println!("{reached}");
            }
        }
        ["digest", file] => println!("digest={}", Digest::of(&fs::read(file)?)),
        ["kinds"] => {
            // The lines of `contracts/shapes.txt`: each kind's name, the eight bytes of its tag, and its shape.
            for row in kinds() {
                let mut tag = String::with_capacity(16);
                for byte in row.tag.bytes() {
                    let _ = write!(tag, "{byte:02x}");
                }
                println!("{} {tag} {}", row.name, row.shape);
            }
        }
        ["verify"] => verify(store)?,
        _ => return Err(Problem::Usage),
    }
    Ok(())
}

/// Checks every artifact file in the store is named by the digest of its bytes.
fn verify(store: &Store) -> Result<(), Problem> {
    let mut checked = 0_u64;
    let mut corrupt = 0_u64;
    let mut other_contracts = 0_u64;
    for shard in fs::read_dir(store.root())? {
        let shard = shard?;
        let is_shard = shard.file_type()?.is_dir() && shard.file_name().len() == 2;
        if !is_shard {
            continue;
        }

        for entry in fs::read_dir(shard.path())? {
            let name = entry?.file_name();
            let Some(named) = name.to_str().and_then(Digest::from_hex) else {
                continue;
            };
            checked += 1;
            match store.citations(named) {
                Ok(_) => {}
                // Whole, and written under another revision of the contracts: nothing is wrong with the store.
                Err(error) if error.is_other_contracts() => {
                    other_contracts += 1;
                    println!("other-contracts digest={named}");
                }
                Err(error) => {
                    corrupt += 1;
                    println!("corrupt digest={named}");
                    eprintln!("wasm-rustc-store: {error}");
                }
            }
        }
    }

    println!("verified artifacts={checked} corrupt={corrupt} other_contracts={other_contracts}");
    if corrupt > 0 {
        return Err(Problem::Store(StoreError::Io(io::Error::other("the store holds corrupt artifacts"))));
    }
    Ok(())
}
