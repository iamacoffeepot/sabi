//! What a program sees: `/in/input`, `/store` holding the input's closure and nothing else, and an empty `/out`.
//! All of it is a tree in the runner's memory; the artifacts are read from the store's files on demand.

use crate::Fault;
use crate::wasi::{Files, Node, Stored, Wasi};
use sabi_digest::Digest;
use sabi_store::Store;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::{Read, Write};

/// The most bytes the files a program writes may hold together: as many as a 32-bit program can address, and the same
/// on every host, so that a program that meets it ends the same way on each. A write past it is answered with
/// `NOSPC`, where the runner itself would otherwise run out of memory.
const WRITTEN_LIMIT_BYTES: u64 = 4 << 30;

/// A program's standard input, output and error.
pub type Streams = (Box<dyn Read + Send>, Box<dyn Write + Send>, Box<dyn Write + Send>);

/// Where in the tree the program's output is looked for once it has stopped.
pub struct View {
    out: usize,
    staged: usize,
}

/// What a program left under `/out`.
pub struct Left {
    /// The bytes of `/out/result`: none when there is no such file.
    pub result: Option<Vec<u8>>,
    /// Each entry of `/out/staged` by name: its bytes, or none for an entry that is not a file.
    pub staged: BTreeMap<String, Option<Vec<u8>>>,
}

impl View {
    /// The world for a run on `input`, whose closure is `closure`, with the three standard streams given.
    pub fn build(
        store: &Store,
        input: Digest,
        closure: &BTreeSet<Digest>,
        streams: Streams,
    ) -> Result<(Self, Wasi), Fault> {
        let size_of =
            |digest: Digest| fs::metadata(store.path_of(digest)).map(|metadata| metadata.len()).map_err(Fault::runner);

        let mut files = Files::with_write_limit(WRITTEN_LIMIT_BYTES);
        let input_directory = files.place_directory(Files::ROOT, "in", false);
        files.place_artifact(input_directory, "input", Box::new(Stored::new(store.path_of(input), size_of(input)?)));

        let store_directory = files.place_directory(Files::ROOT, "store", false);
        let mut shards = BTreeMap::new();
        for digest in closure {
            let name = digest.to_string();
            let shard = *shards
                .entry(name[..2].to_string())
                .or_insert_with(|| files.place_directory(store_directory, &name[..2], false));
            files.place_artifact(shard, &name, Box::new(Stored::new(store.path_of(*digest), size_of(*digest)?)));
        }

        let out = files.place_directory(Files::ROOT, "out", true);
        let staged = files.place_directory(out, "staged", true);

        let mut wasi = Wasi::new(files, streams.0, streams.1, streams.2);
        if env::var_os("SABI_HOST_CLOCK").is_some_and(|value| !value.is_empty() && value != "0") {
            wasi.use_host_clock();
        }
        // One directory is handed over, the root, as a compiler expects to find: it asks about `/` itself (its
        // working directory) and names files relative to it. The root holds `in`, `store` and `out` and cannot be
        // written, so the program reaches exactly what the contract lists.
        wasi.preopen("/", Files::ROOT);
        Ok((Self { out, staged }, wasi))
    }

    /// Takes what the program left under `/out` out of its tree.
    pub fn left(&self, mut files: Files) -> Left {
        let entry = |files: &Files, directory: usize, name: &str| match files.node(directory) {
            Node::Directory(directory) => directory.entries.get(name).copied(),
            Node::File(_) | Node::Device(_) => None,
        };

        let result = entry(&files, self.out, "result").and_then(|node| files.take_written(node));

        // The program may have removed or replaced `/out/staged`; what counts is the directory of that name now.
        let staged_now = entry(&files, self.out, "staged").unwrap_or(self.staged);
        let names: Vec<(String, usize)> = match files.node(staged_now) {
            Node::Directory(directory) => directory.entries.iter().map(|(name, node)| (name.clone(), *node)).collect(),
            Node::File(_) | Node::Device(_) => Vec::new(),
        };
        let staged = names.into_iter().map(|(name, node)| (name, files.take_written(node))).collect();
        Left { result, staged }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::{Streams, View, WRITTEN_LIMIT_BYTES};
    use sabi_contracts::Blob;
    use sabi_store::Store;
    use std::collections::BTreeSet;
    use std::{env, fs, io, process};

    /// Catches a program's world without a bound on what it writes: one write far past the end of a file then takes
    /// all of the host's memory and ends the runner, and not only the program.
    #[test]
    fn a_program_cannot_write_more_than_the_limit() {
        let root = env::temp_dir().join(format!("sabi-run-view-{}", process::id()));
        let store = Store::at(&root);
        let input = store.put_kind(&Blob(Vec::new())).unwrap().digest();
        let streams: Streams = (Box::new(io::empty()), Box::new(io::sink()), Box::new(io::sink()));
        let (view, mut wasi) = View::build(&store, input, &BTreeSet::from([input]), streams).unwrap();

        let files = wasi.files_mut();
        let file = files.create_file(view.out, "result").unwrap();
        let past_the_limit = usize::try_from(WRITTEN_LIMIT_BYTES).unwrap() + 1;
        assert!(files.set_written_size(file, past_the_limit).is_err());
        assert!(files.set_written_size(file, 1).is_ok());
        let _ = fs::remove_dir_all(&root);
    }
}
