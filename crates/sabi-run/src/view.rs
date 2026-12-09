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

        let mut files = Files::new();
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
