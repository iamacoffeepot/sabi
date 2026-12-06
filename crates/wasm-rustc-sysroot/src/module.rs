//! Runs the analyse program as the WASM module on an input the native tools packed into a run
//! directory, and leaves the result in that directory the way the native tools do, so that
//! everything after it (`unpack`, `from-run`) reads one layout whichever of the two compiled.

use crate::runner::Runner;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use wasm_rustc_contracts::{AnalyseInput, AnalyseResult, Digest, Kind, Ref, SourceTree, unframe};
use wasm_rustc_store::Store;

/// Puts everything the packed input refers to (`<run>/store`) and the input itself (`<run>/in/input`)
/// into `store`, and answers the input's digest: the runner gives a program its input's closure
/// from the store and nothing else.
pub fn admit(run: &Path, store: &Store) -> Result<Digest, String> {
    let run_store = run.join("store");
    for shard in entries(&run_store)? {
        for artifact in entries(&shard)? {
            let framed = fs::read(&artifact).map_err(|error| format!("{}: {error}", artifact.display()))?;
            store.put(&framed).map_err(|error| format!("{}: {error}", artifact.display()))?;
        }
    }

    let input = run.join("in/input");
    let framed = fs::read(&input).map_err(|error| format!("{}: {error}", input.display()))?;
    store.put(&framed).map_err(|error| format!("{}: {error}", input.display()))
}

/// Writes a result that is in `store` as `<run>/out/result` and everything it refers to as
/// `<run>/out/staged/<digest>`, and answers how many artifacts were staged.
pub fn stage(run: &Path, store: &Store, result: Digest) -> Result<usize, String> {
    let staged = run.join("out/staged");
    fs::create_dir_all(&staged).map_err(|error| format!("{}: {error}", staged.display()))?;
    let located = |error: wasm_rustc_store::StoreError| format!("the store: {error}");

    let mut count = 0;
    for digest in store.closure(result).map_err(located)? {
        let framed = store.get(digest).map_err(located)?;
        let file = if digest == result {
            run.join("out/result")
        } else {
            staged.join(digest.to_string())
        };
        fs::write(&file, framed).map_err(|error| format!("{}: {error}", file.display()))?;
        count += 1;
    }
    Ok(count - 1)
}

/// The module on the run's input, run afresh. `Ok(Err(fault))` is the program's own failure.
pub fn through(run: &Path, runner: &Runner<'_>, program: Digest) -> Result<Result<(Digest, usize), String>, String> {
    let input = admit(run, runner.store)?;
    match runner.run_fresh(program, input, AnalyseResult::NAME)? {
        Err(fault) => Ok(Err(fault)),
        Ok(result) => Ok(Ok((result, stage(run, runner.store, result)?))),
    }
}

/// The source tree a run's crate was compiled from, copied with every file it names from the
/// run's own store into `store`, so that a library packed from the run can refer to it.
pub fn carried_source(run: &Path, store: &Store) -> Result<(Ref<SourceTree>, usize), String> {
    let input = run.join("in/input");
    let framed = fs::read(&input).map_err(|error| format!("{}: {error}", input.display()))?;
    let input: AnalyseInput = unframe(&framed).map_err(|error| format!("{}: {error}", input.display()))?;

    let run_store = Store::at(run.join("store"));
    let located = |error: wasm_rustc_store::StoreError| format!("the source of {}: {error}", run.display());
    let closure = run_store.closure(input.source.digest()).map_err(located)?;
    for digest in &closure {
        if !store.has(*digest) {
            store.put(&run_store.get(*digest).map_err(located)?).map_err(located)?;
        }
    }
    Ok((input.source, closure.len() - 1))
}

fn entries(directory: &Path) -> Result<Vec<PathBuf>, String> {
    let located = |error: io::Error| format!("{}: {error}", directory.display());
    let mut found = Vec::new();
    for entry in fs::read_dir(directory).map_err(located)? {
        let path = entry.map_err(located)?.path();
        // The store keeps what it is still writing as hidden files beside the artifacts.
        let hidden = path.file_name().is_some_and(|name| name.to_string_lossy().starts_with('.'));
        if !hidden {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use wasm_rustc_contracts::{Blob, LibrarySet, Options, frame};

    /// A run directory as the native tools pack one, with its own store, and an empty shared
    /// store, both beside the test binary: the system temporary directory is on a full disk.
    fn packed_run(test: &str) -> (PathBuf, Store, Ref<SourceTree>) {
        let root = env::current_exe()
            .expect("test setup")
            .parent()
            .expect("test setup")
            .join(format!("scratch-module-{test}"));
        let _ = fs::remove_dir_all(&root);
        let run = root.join("run");
        fs::create_dir_all(run.join("in")).expect("test setup");

        let run_store = Store::at(run.join("store"));
        let mut tree = SourceTree::default();
        tree.files.insert(
            "src/lib.rs".to_owned(),
            run_store.put_kind(&Blob(b"pub fn one() {}".to_vec())).expect("test setup"),
        );
        tree.files.insert(
            "src/two.rs".to_owned(),
            run_store.put_kind(&Blob(b"pub fn two() {}".to_vec())).expect("test setup"),
        );
        let source = run_store.put_kind(&tree).expect("test setup");
        let input = AnalyseInput {
            source,
            root: "src/lib.rs".to_owned(),
            options: run_store.put_kind(&options()).expect("test setup"),
            libraries: run_store.put_kind(&LibrarySet { libraries: Vec::new() }).expect("test setup"),
        };
        fs::write(run.join("in/input"), frame(&input).expect("test setup")).expect("test setup");
        (run, Store::at(root.join("shared")), source)
    }

    fn options() -> Options {
        Options {
            crate_name: "demo".to_owned(),
            crate_types: vec!["rlib".to_owned()],
            edition: "2024".to_owned(),
            target: "wasm32-unknown-unknown".to_owned(),
            cfgs: Vec::new(),
            check_cfgs: Vec::new(),
            lints: Vec::new(),
            cap_lints: None,
            codegen: Vec::new(),
            unstable: Vec::new(),
            unstable_features: wasm_rustc_contracts::UnstableFeatures::Stable,
            environment: Vec::new(),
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
            error_format: String::new(),
            emit: Vec::new(),
            remap_path_prefix: Vec::new(),
            remap_path_scope: Vec::new(),
        }
    }

    /// Catches a library whose `source` names a tree, or files, that the store the set is in
    /// does not hold: the run's store is another directory, and a reference alone copies nothing.
    #[test]
    fn a_carried_source_is_whole_in_the_store_it_is_carried_to() {
        let (run, shared, source) = packed_run("source");
        let (carried, files) = carried_source(&run, &shared).expect("test setup");

        assert_eq!(carried.digest(), source.digest());
        assert_eq!(files, 2);
        assert_eq!(shared.closure(carried.digest()).expect("test setup").len(), 3);
    }

    /// Catches a module run that faults on a missing artifact: the runner serves the input's
    /// closure from the shared store, so the input and all it names must be there.
    #[test]
    fn an_admitted_input_has_its_whole_closure_in_the_store() {
        let (run, shared, _) = packed_run("admit");
        let input = admit(&run, &shared).expect("test setup");

        // The input, its tree and two files, its options and its library set.
        assert_eq!(shared.closure(input).expect("test setup").len(), 6);
    }

    /// Catches staging that leaves out a cited artifact or writes the result under its digest:
    /// `unpack` and `from-run` read `out/result` and then `out/staged/<digest>` for each citation.
    #[test]
    fn a_staged_result_is_out_result_and_its_citations_by_digest() {
        let (run, shared, source) = packed_run("stage");
        let input = admit(&run, &shared).expect("test setup");

        // Any artifact with citations stands in for a result here: the input cites three.
        let staged = stage(&run, &shared, input).expect("test setup");
        assert_eq!(staged, 5);
        assert_eq!(Digest::of(&fs::read(run.join("out/result")).expect("test setup")), input);
        assert!(run.join("out/staged").join(source.digest().to_string()).is_file());
        assert!(!run.join("out/staged").join(input.to_string()).exists());
    }
}
