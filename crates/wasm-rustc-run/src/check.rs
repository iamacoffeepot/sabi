//! What the runner checks before a program's output becomes artifacts: the result is of the declared kind, every
//! staged file is named by its digest, nothing the result reaches is missing, and nothing staged is unreached.

use crate::view::Left;
use crate::{Fault, FaultReason};
use std::collections::{BTreeMap, BTreeSet};
use wasm_rustc_contracts::{AnalyseOutcome, AnalyseResult, Tag, citations, tag_of, unframe};
use wasm_rustc_digest::Digest;
use wasm_rustc_store::Store;

/// Whether what the program left is the result of a compilation that failed.
pub fn failed_to_compile(left: &Left) -> bool {
    let result = left.result.as_deref().and_then(|result| unframe::<AnalyseResult>(result).ok());
    result.is_some_and(|result| matches!(result.outcome, AnalyseOutcome::Failed { .. }))
}

/// Checks what the program left and, if it all holds, moves it into the store: the result's digest.
pub fn accept(store: &Store, left: Left, closure: &BTreeSet<Digest>, result_kind: Tag) -> Result<Digest, Fault> {
    let Some(result) = left.result else {
        return Err(Fault::new(
            FaultReason::ResultMissing,
            "the program exited with status 0 and wrote no /out/result",
        ));
    };

    let found = tag_of(&result).map_err(|error| Fault::new(FaultReason::ResultKind, error.to_string()))?;
    if found != result_kind {
        let detail = format!("the result is of kind {found} and the program declares {result_kind}");
        return Err(Fault::new(FaultReason::ResultKind, detail));
    }

    let staged = read_staged(left.staged)?;
    let unreached = walk(&result, &staged, closure)?;
    if let Some(orphan) = unreached.first() {
        let detail =
            format!("{} staged artifacts are not reached from the result, the first {orphan}", unreached.len());
        return Err(Fault::new(FaultReason::OrphanStaged, detail));
    }

    for framed in staged.values() {
        store.put(framed).map_err(Fault::runner)?;
    }
    store.put(&result).map_err(|error| Fault::new(FaultReason::ResultKind, error.to_string()))
}

/// Every staged file, by the digest of its bytes, having checked that is also its name.
fn read_staged(left: BTreeMap<String, Option<Vec<u8>>>) -> Result<BTreeMap<Digest, Vec<u8>>, Fault> {
    let mut staged = BTreeMap::new();
    for (name, framed) in left {
        let Some(framed) = framed else {
            return Err(Fault::new(FaultReason::StagedName, format!("the staged entry {name} is not a file")));
        };

        let digest = Digest::of(&framed);
        if Digest::from_hex(&name) != Some(digest) {
            let detail = format!("the staged file {name} holds the bytes of {digest}");
            return Err(Fault::new(FaultReason::StagedName, detail));
        }
        staged.insert(digest, framed);
    }
    Ok(staged)
}

/// Walks every reference reachable from the result through staged artifacts. A reference into the input's closure
/// ends a path; one that leads nowhere is dangling. Answers the staged artifacts the walk never reached.
fn walk(result: &[u8], staged: &BTreeMap<Digest, Vec<u8>>, closure: &BTreeSet<Digest>) -> Result<Vec<Digest>, Fault> {
    let malformed = |error: wasm_rustc_contracts::DecodeError| Fault::new(FaultReason::StagedName, error.to_string());

    let mut reached = BTreeSet::new();
    let mut waiting = citations(result).map_err(malformed)?;
    while let Some(reference) = waiting.pop() {
        let Some(framed) = staged.get(&reference.digest) else {
            if closure.contains(&reference.digest) {
                continue;
            }
            let detail = format!("the result reaches {reference}, which is neither staged nor in the input's closure");
            return Err(Fault::new(FaultReason::DanglingRef, detail));
        };

        if !reached.insert(reference.digest) {
            continue;
        }
        let found = tag_of(framed).map_err(malformed)?;
        if found != reference.tag {
            let detail = format!("the result reaches {reference}, and the staged artifact is of kind {found}");
            return Err(Fault::new(FaultReason::DanglingRef, detail));
        }
        waiting.extend(citations(framed).map_err(malformed)?);
    }

    Ok(staged.keys().filter(|digest| !reached.contains(digest)).copied().collect())
}
