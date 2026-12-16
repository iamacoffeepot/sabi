//! Kept closures: the members of a large closure, written down after a walk that read and checked every one, so
//! that a later walk asks the file system whether each member still stands and reads none of them.
//!
//! Why: an input compiled against the standard library's set reaches 4,048 artifacts and 176.6 MB, almost all of it
//! the library set, which is the same artifact in every input. Reading and hashing it took 1.0 to 1.2 s on every
//! run, more than the compiler then took on a small crate, and a test suite makes thousands of such runs.
//!
//! What still holds: a member is trusted without being read only while its inode, size and change time are the ones
//! it had when a walk last hashed it. Changing a file's bytes, replacing it, or touching its mode moves the change
//! time, which no program can set; the member is then read and checked again. `sabi-store verify` reads everything,
//! always.

use crate::{Standing, Store, StoreError};
use sabi_digest::Digest;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::process;
use std::time::{SystemTime, UNIX_EPOCH};

/// A closure with fewer members than this is walked every time: reading it costs about what the kept list would.
const KEPT_FROM_MEMBERS: usize = 256;

impl Store {
    /// The closure of one artifact: from its kept list when every member stands as it did when the list was
    /// written, else by a walk that reads and checks every member, after which a large closure is kept.
    pub(crate) fn closure_below(&self, digest: Digest) -> Result<BTreeSet<Digest>, StoreError> {
        if let Some(members) = self.kept_closure(digest) {
            return Ok(members);
        }

        let started_secs = now_secs();
        let members = self.walk(digest, started_secs)?;
        if members.len() >= KEPT_FROM_MEMBERS {
            // Keeping is only a saving: a store that cannot be written to is still read.
            let _ = self.keep_closure(digest, &members, started_secs);
        }
        Ok(members)
    }

    fn kept_path(&self, digest: Digest) -> PathBuf {
        self.root().join(".closures").join(digest.to_string())
    }

    /// The kept members, when the list is whole and every member stands as recorded: none otherwise, and the
    /// caller walks.
    fn kept_closure(&self, digest: Digest) -> Option<BTreeSet<Digest>> {
        let text = fs::read_to_string(self.kept_path(digest)).ok()?;

        let mut members = BTreeSet::new();
        for line in text.lines() {
            let (member, recorded) = line.split_once(' ')?;
            let member = Digest::from_hex(member)?;
            let stands = self.standing(member).is_some_and(|now| now.text == recorded);
            if !stands {
                return None;
            }
            members.insert(member);
        }

        let whole = members.contains(&digest);
        whole.then_some(members)
    }

    /// Writes the list, unless a member changed after the walk began: such a member may have been read before it
    /// changed, so its present standing is not that of the bytes the walk checked.
    fn keep_closure(&self, digest: Digest, members: &BTreeSet<Digest>, walk_started_secs: i64) -> Option<()> {
        let mut text = String::new();
        for member in members {
            let standing = self.standing(*member)?;
            let settled = standing.changed_secs < walk_started_secs;
            if !settled {
                return None;
            }
            let _ = writeln!(text, "{member} {}", standing.text);
        }

        let path = self.kept_path(digest);
        fs::create_dir_all(path.parent()?).ok()?;
        let partial = path.with_extension(format!("partial-{}", process::id()));
        fs::write(&partial, text).ok()?;
        fs::rename(&partial, &path).ok()
    }

    fn checked_path(&self, digest: Digest) -> PathBuf {
        self.root().join(".checked").join(digest.to_string())
    }

    /// The digests one member cites. From its checked record when the member stands as it did when it was last
    /// hashed (`recorded_citations`). Otherwise the member is read, hashed and decoded, and a record is written when
    /// its change time is settled before the walk began.
    ///
    /// Why: a closure's kept list is keyed by its root, and a driver that packs one more library into the set for
    /// every crate cites a new set each time, so every crate's first run walked, read and hashed the whole standard
    /// library set again (176.6 MB) though only the newest library was new to the store.
    pub(crate) fn checked_citations(&self, digest: Digest, walk_started_secs: i64) -> Result<Vec<Digest>, StoreError> {
        let standing = self.standing(digest);
        if let Some(standing) = &standing
            && let Some(cited) = self.recorded_citations(digest, standing)
        {
            return Ok(cited);
        }

        let cited: Vec<Digest> = self.citations(digest)?.into_iter().map(|reference| reference.digest).collect();
        let settled = standing.as_ref().is_some_and(|standing| standing.changed_secs < walk_started_secs);
        if let Some(standing) = standing
            && settled
        {
            // Keeping is only a saving: a store that cannot be written to is still read.
            let _ = self.keep_checked(digest, &standing, &cited);
        }
        Ok(cited)
    }

    /// The citations a member's checked record holds, when the record was written for the member's present standing:
    /// none when there is no record, it is for another standing, or it does not parse. Every line of a record ends in
    /// a newline: the first is the standing, each further one a cited digest, so a member that cites nothing (most of
    /// a library set: its source files) has a record of one line.
    fn recorded_citations(&self, digest: Digest, standing: &Standing) -> Option<Vec<Digest>> {
        let text = fs::read_to_string(self.checked_path(digest)).ok()?;
        let (recorded, cited) = text.split_once('\n')?;
        if recorded != standing.text {
            return None;
        }
        cited.lines().map(Digest::from_hex).collect()
    }

    fn keep_checked(&self, digest: Digest, standing: &Standing, cited: &[Digest]) -> Option<()> {
        let mut text = format!("{}\n", standing.text);
        for reference in cited {
            let _ = writeln!(text, "{reference}");
        }
        let path = self.checked_path(digest);
        fs::create_dir_all(path.parent()?).ok()?;
        let partial = path.with_extension(format!("partial-{}", process::id()));
        fs::write(&partial, text).ok()?;
        fs::rename(&partial, &path).ok()
    }

    /// What the file system says of a stored artifact without reading it: none when it is not there.
    fn standing(&self, digest: Digest) -> Option<Standing> {
        Standing::of(&self.path_of(digest))
    }

    /// Whether the store holds the artifact and everything it cites itself, with the bytes their digests name. An
    /// artifact that stands as when it was last checked is not read again.
    #[must_use]
    pub fn holds_whole(&self, digest: Digest) -> bool {
        let started_secs = now_secs();
        self.checked_citations(digest, started_secs)
            .is_ok_and(|cited| cited.into_iter().all(|cited| self.checked_citations(cited, started_secs).is_ok()))
    }
}

fn now_secs() -> i64 {
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs());
    i64::try_from(since_epoch).unwrap_or(i64::MAX)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::KEPT_FROM_MEMBERS;
    use crate::{Store, StoreError};
    use sabi_contracts::{AnalyseInput, Blob, LibrarySet, Options, Ref, SourceTree, UnstableFeatures};
    use std::env;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::process;
    use std::thread;
    use std::time::Duration;

    fn scratch_store(name: &str) -> Store {
        let target = env::var_os("CARGO_TARGET_DIR")
            .map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"), PathBuf::from);
        let root = target.join("sabi-store-tests").join(format!("{name}-{}", process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Store::at(root)
    }

    fn options() -> Options {
        Options {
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
            unstable_features: UnstableFeatures::Stable,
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

    #[test]
    fn a_kept_closure_is_the_walked_one_and_is_dropped_when_a_member_changes() {
        // The bugs this catches: a kept list that names other members than a walk finds (a program would be handed
        // another view), and a kept list still trusted after a member's bytes were changed behind the store's back
        // (a run would read bytes its input's digest does not name, and nothing would say so).
        let store = scratch_store("kept");
        let mut tree = SourceTree::default();
        let mut one_file = None;
        for index in 0..KEPT_FROM_MEMBERS {
            let file = store.put_kind(&Blob(format!("file {index}").into_bytes())).unwrap();
            tree.files.insert(format!("src/{index}.rs"), file);
            one_file = Some(file);
        }
        let source = store.put_kind(&tree).unwrap();
        let input = AnalyseInput {
            source,
            root: "src/0.rs".to_string(),
            options: store.put_kind(&options()).unwrap(),
            libraries: store.put_kind(&LibrarySet::default()).unwrap(),
        };
        let root: Ref<AnalyseInput> = store.put_kind(&input).unwrap();

        // A walk in the second the files were written keeps nothing, because their change times are not yet settled.
        let walked = store.closure(root.digest()).unwrap();
        assert_eq!(walked.len(), KEPT_FROM_MEMBERS + 4);
        thread::sleep(Duration::from_millis(1100));

        assert_eq!(store.closure(root.digest()).unwrap(), walked);
        let kept = store.kept_closure(source.digest()).expect("a closure of this size is kept after a settled walk");
        assert_eq!(kept.len(), KEPT_FROM_MEMBERS + 1);
        assert!(store.kept_closure(input.options.digest()).is_none(), "a small closure is walked every time");
        assert_eq!(store.closure(root.digest()).unwrap(), walked);

        // Same size, other bytes: only the change time and the hash can tell.
        let changed = store.path_of(one_file.unwrap().digest());
        let length = fs::metadata(&changed).unwrap().len();
        fs::set_permissions(&changed, fs::Permissions::from_mode(0o644)).unwrap();
        fs::write(&changed, vec![b'x'; usize::try_from(length).unwrap()]).unwrap();

        assert!(store.kept_closure(source.digest()).is_none());
        assert!(matches!(store.closure(root.digest()), Err(StoreError::Corrupt(_))));
        let _ = fs::remove_dir_all(store.root());
    }

    #[test]
    fn a_settled_walk_records_every_member_and_a_changed_one_is_read_again() {
        // The bugs this catches: a member that cites nothing (a source file) whose record never answers, so every
        // walk reads, hashes and rewrites it (a library set's walk cost more with records than without), and a record
        // still trusted after the member's bytes changed.
        let store = scratch_store("checked");
        let file = store.put_kind(&Blob(b"fn main() {}".to_vec())).unwrap();
        let mut tree = SourceTree::default();
        tree.files.insert("src/main.rs".to_string(), file);
        let source = store.put_kind(&tree).unwrap();

        // Every change time is settled before a walk said to start at the end of time.
        let walked = store.walk(source.digest(), i64::MAX).unwrap();
        assert_eq!(walked.len(), 2);
        let leaf = store.standing(file.digest()).unwrap();
        assert_eq!(store.recorded_citations(file.digest(), &leaf), Some(Vec::new()));
        let parent = store.standing(source.digest()).unwrap();
        assert_eq!(store.recorded_citations(source.digest(), &parent), Some(vec![file.digest()]));

        let changed = store.path_of(file.digest());
        let length = fs::metadata(&changed).unwrap().len();
        fs::set_permissions(&changed, fs::Permissions::from_mode(0o644)).unwrap();
        fs::write(&changed, vec![b'x'; usize::try_from(length).unwrap()]).unwrap();

        let moved = store.standing(file.digest()).unwrap();
        assert!(store.recorded_citations(file.digest(), &moved).is_none());
        assert!(matches!(store.walk(source.digest(), i64::MAX), Err(StoreError::Corrupt(_))));
        let _ = fs::remove_dir_all(store.root());
    }
}
