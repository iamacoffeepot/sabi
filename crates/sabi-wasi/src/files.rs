//! The file system a program sees: a tree held in memory, with no host directory behind it. Store artifacts appear
//! as read-only files whose bytes come from whoever placed them ([`Content`]); what the program writes stays in
//! memory until whoever runs it has checked it.

use crate::errno::{Errno, Outcome};
use std::collections::BTreeMap;
use std::fmt;
use std::mem;
use std::sync::Arc;

/// The bytes of a read-only file, wherever they are kept: a host file for the runner, memory inside a module. A
/// copy of the tree shares them with the tree it was copied from.
pub trait Content: Send + Sync + fmt::Debug {
    /// How many bytes there are.
    fn size_bytes(&self) -> u64;

    /// Opens the bytes for one descriptor.
    ///
    /// # Errors
    ///
    /// The error number the program's `path_open` answers with, such as `IO`.
    fn open(&self) -> Result<Box<dyn Reading>, Errno>;
}

/// A read-only file's bytes open at one descriptor. A kept world, which holds descriptors, is given to instances
/// on several threads at once.
pub trait Reading: Send + Sync {
    /// Fills the front of `into` with the bytes from `offset` on: the count filled, 0 at the end of the bytes.
    ///
    /// # Errors
    ///
    /// The error number the program's read answers with, such as `IO`.
    fn read_at(&mut self, offset: u64, into: &mut [u8]) -> Result<usize, Errno>;
}

impl Content for Arc<[u8]> {
    fn size_bytes(&self) -> u64 {
        self.len() as u64
    }

    fn open(&self) -> Result<Box<dyn Reading>, Errno> {
        Ok(Box::new(Self::clone(self)))
    }
}

impl Reading for Arc<[u8]> {
    fn read_at(&mut self, offset: u64, into: &mut [u8]) -> Result<usize, Errno> {
        let from = usize::try_from(offset).map_or(self.len(), |offset| offset.min(self.len()));
        let read = into.len().min(self.len() - from);
        into[..read].copy_from_slice(&self[from..from + read]);
        Ok(read)
    }
}

/// A directory: its entries by name, each an index into the tree.
#[derive(Debug, Clone)]
pub struct Directory {
    pub entries: BTreeMap<String, usize>,
    /// Whether the program may add, remove and rename entries.
    pub writable: bool,
}

/// A file.
#[derive(Debug, Clone)]
pub enum File {
    /// A store artifact: never written, read from its content when the program reads.
    Artifact(Arc<dyn Content>),
    /// Bytes the program wrote.
    Written(Vec<u8>),
}

/// One node of the tree.
#[derive(Debug, Clone)]
pub enum Node {
    Directory(Directory),
    File(File),
}

/// The whole tree. A node's index is its inode number; a removed node keeps its index and loses its name. A copy
/// has the same nodes at the same indexes and its own bytes for every file the program wrote.
#[derive(Debug, Clone)]
pub struct Files {
    nodes: Vec<Node>,
}

impl Default for Files {
    fn default() -> Self {
        Self::new()
    }
}

impl Files {
    /// The root directory, which the program cannot write.
    pub const ROOT: usize = 0;

    /// A tree holding only an empty root.
    #[must_use]
    pub fn new() -> Self {
        Self { nodes: vec![Node::Directory(Directory { entries: BTreeMap::new(), writable: false })] }
    }

    fn add(&mut self, parent: usize, name: &str, node: Node) -> usize {
        let index = self.nodes.len();
        self.nodes.push(node);
        if let Node::Directory(directory) = &mut self.nodes[parent] {
            directory.entries.insert(name.to_string(), index);
        }
        index
    }

    /// Adds a directory, as the runner lays out the view. The parent's own `writable` is not consulted.
    pub fn place_directory(&mut self, parent: usize, name: &str, writable: bool) -> usize {
        self.add(parent, name, Node::Directory(Directory { entries: BTreeMap::new(), writable }))
    }

    /// Adds a store artifact as a read-only file.
    pub fn place_artifact(&mut self, parent: usize, name: &str, content: Box<dyn Content>) -> usize {
        self.add(parent, name, Node::File(File::Artifact(Arc::from(content))))
    }

    #[must_use]
    pub fn node(&self, index: usize) -> &Node {
        &self.nodes[index]
    }

    pub fn directory(&self, index: usize) -> Result<&Directory, Errno> {
        match &self.nodes[index] {
            Node::Directory(directory) => Ok(directory),
            Node::File(_) => Err(Errno::NOTDIR),
        }
    }

    fn writable_directory(&mut self, index: usize) -> Result<&mut Directory, Errno> {
        match &mut self.nodes[index] {
            Node::Directory(directory) if directory.writable => Ok(directory),
            Node::Directory(_) => Err(Errno::ROFS),
            Node::File(_) => Err(Errno::NOTDIR),
        }
    }

    /// The bytes of a file the program wrote, for it to change.
    pub fn written(&mut self, index: usize) -> Result<&mut Vec<u8>, Errno> {
        match &mut self.nodes[index] {
            Node::File(File::Written(bytes)) => Ok(bytes),
            Node::File(File::Artifact { .. }) => Err(Errno::ROFS),
            Node::Directory(_) => Err(Errno::ISDIR),
        }
    }

    /// Walks `components` down from `start`. `..` climbs, but never above `start`: a program reaches only what is
    /// under the directory it holds.
    fn descend<'path>(&self, start: usize, components: impl Iterator<Item = &'path str>) -> Result<usize, Errno> {
        let mut trail = vec![start];
        for component in components {
            let here = trail[trail.len() - 1];
            match component {
                "" | "." => {}
                ".." if trail.len() == 1 => return Err(Errno::NOTCAPABLE),
                ".." => {
                    trail.pop();
                }
                name => trail.push(*self.directory(here)?.entries.get(name).ok_or(Errno::NOENT)?),
            }
        }
        Ok(trail[trail.len() - 1])
    }

    /// The node `path` names, relative to the directory `start`.
    pub fn find(&self, start: usize, path: &str) -> Result<usize, Errno> {
        if path.starts_with('/') {
            return Err(Errno::NOTCAPABLE);
        }
        self.descend(start, path.split('/'))
    }

    /// The directory that would hold `path`'s last component, and that component.
    pub fn find_parent<'path>(&self, start: usize, path: &'path str) -> Result<(usize, &'path str), Errno> {
        if path.starts_with('/') {
            return Err(Errno::NOTCAPABLE);
        }
        let trimmed = path.trim_end_matches('/');
        let (before, name) = trimmed.rsplit_once('/').unwrap_or(("", trimmed));
        if matches!(name, "" | "." | "..") {
            return Err(Errno::INVAL);
        }
        let parent = self.descend(start, before.split('/'))?;
        self.directory(parent)?;
        Ok((parent, name))
    }

    /// A new empty file named `name` in the directory `parent`.
    pub fn create_file(&mut self, parent: usize, name: &str) -> Result<usize, Errno> {
        if self.writable_directory(parent)?.entries.contains_key(name) {
            return Err(Errno::EXIST);
        }
        Ok(self.add(parent, name, Node::File(File::Written(Vec::new()))))
    }

    /// A new empty directory, writable as its parent is.
    pub fn create_directory(&mut self, parent: usize, name: &str) -> Result<usize, Errno> {
        if self.writable_directory(parent)?.entries.contains_key(name) {
            return Err(Errno::EXIST);
        }
        Ok(self.place_directory(parent, name, true))
    }

    /// Removes the file named `name`.
    pub fn remove_file(&mut self, parent: usize, name: &str) -> Outcome {
        let target = *self.directory(parent)?.entries.get(name).ok_or(Errno::NOENT)?;
        if matches!(self.nodes[target], Node::Directory(_)) {
            return Err(Errno::ISDIR);
        }
        self.writable_directory(parent)?.entries.remove(name);
        Ok(())
    }

    /// Removes the empty directory named `name`.
    pub fn remove_directory(&mut self, parent: usize, name: &str) -> Outcome {
        let target = *self.directory(parent)?.entries.get(name).ok_or(Errno::NOENT)?;
        if !self.directory(target)?.entries.is_empty() {
            return Err(Errno::NOTEMPTY);
        }
        self.writable_directory(parent)?.entries.remove(name);
        Ok(())
    }

    /// Moves an entry to a new directory and name, replacing a file already there.
    pub fn rename(&mut self, from: (usize, &str), to: (usize, &str)) -> Outcome {
        let moved = *self.directory(from.0)?.entries.get(from.1).ok_or(Errno::NOENT)?;
        if let Some(&replaced) = self.directory(to.0)?.entries.get(to.1) {
            let replaces_directory = matches!(self.nodes[replaced], Node::Directory(_));
            if replaces_directory {
                return Err(Errno::ISDIR);
            }
        }
        self.writable_directory(to.0)?;
        self.writable_directory(from.0)?.entries.remove(from.1);
        self.writable_directory(to.0)?.entries.insert(to.1.to_string(), moved);
        Ok(())
    }

    /// The size of a node as a program is told it: a file's length, and nothing for a directory.
    #[must_use]
    pub fn size_bytes(&self, index: usize) -> u64 {
        match &self.nodes[index] {
            Node::File(File::Artifact(content)) => content.size_bytes(),
            Node::File(File::Written(bytes)) => bytes.len() as u64,
            Node::Directory(_) => 0,
        }
    }

    /// Takes the bytes of a file the program wrote, leaving it empty: none when the node is anything else.
    pub fn take_written(&mut self, index: usize) -> Option<Vec<u8>> {
        match &mut self.nodes[index] {
            Node::File(File::Written(bytes)) => Some(mem::take(bytes)),
            _ => None,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::Files;
    use crate::errno::Errno;
    use std::sync::Arc;

    fn tree() -> (Files, usize, usize) {
        let mut files = Files::new();
        let store = files.place_directory(Files::ROOT, "store", false);
        let shard = files.place_directory(store, "ab", false);
        files.place_artifact(shard, "abcd", Box::new(Arc::<[u8]>::from(&b"four"[..])));
        let out = files.place_directory(Files::ROOT, "out", true);
        (files, store, out)
    }

    #[test]
    fn a_path_cannot_climb_out_of_the_directory_it_starts_in() {
        // Catches `/store/../out` or `/store/../../etc` reaching outside the directory the program was handed.
        let (files, store, _) = tree();
        assert!(files.find(store, "ab/abcd").is_ok());
        assert!(files.find(store, "ab/../ab/./abcd").is_ok());
        assert_eq!(files.find(store, "../out"), Err(Errno::NOTCAPABLE));
        assert_eq!(files.find(store, "ab/../../out"), Err(Errno::NOTCAPABLE));
        assert_eq!(files.find(store, "/etc/hostname"), Err(Errno::NOTCAPABLE));
        assert_eq!(files.find(store, "ab/abcd/deeper"), Err(Errno::NOTDIR));
    }

    #[test]
    fn only_a_writable_directory_takes_new_entries() {
        // Catches a program adding to, renaming within or deleting from the store view or its input.
        let (mut files, store, out) = tree();
        assert_eq!(files.create_file(store, "new"), Err(Errno::ROFS));
        assert_eq!(files.create_directory(store, "new"), Err(Errno::ROFS));
        let shard = files.find(store, "ab").unwrap();
        assert_eq!(files.remove_file(shard, "abcd"), Err(Errno::ROFS));
        assert_eq!(files.rename((shard, "abcd"), (out, "stolen")), Err(Errno::ROFS));
        assert!(files.find(store, "ab/abcd").is_ok());

        let result = files.create_file(out, "result").unwrap();
        assert_eq!(files.create_file(out, "result"), Err(Errno::EXIST));
        files.written(result).unwrap().extend_from_slice(b"bytes");
        files.rename((out, "result"), (out, "renamed")).unwrap();
        assert_eq!(files.find(out, "renamed"), Ok(result));
        assert_eq!(files.take_written(result), Some(b"bytes".to_vec()));
    }
}
