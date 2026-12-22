//! The first index seen in each repository supplies the pre-command Git view.
use super::{git, git_with, open_regular, repository};
use crate::{
    journal::{self, State},
    regenerable,
    rules::Policy,
};
use anyhow::{Result, bail};
use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsStr,
    fs,
    io::Read,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

#[derive(Default)]
pub struct Indexes {
    roots: HashMap<PathBuf, Option<PathBuf>>,
    indexes: BTreeMap<PathBuf, Option<Index>>,
    /// Only what git tracks in folders named like those that tools rebuild.
    named: BTreeMap<PathBuf, Option<Index>>,
    /// The first version of each index file that the command replaced before
    /// Saqta had read it, where Saqta kept it.
    replaced: BTreeMap<PathBuf, PathBuf>,
}

impl Indexes {
    pub fn get(&self, root: &Path) -> Option<&Index> {
        self.indexes.get(root)?.as_ref()
    }

    pub fn observe(
        &mut self,
        path: &Path,
        folder: &Path,
        policy: &Policy,
    ) -> Option<(PathBuf, Option<&IndexEntry>)> {
        let directory = path.parent()?;
        let root = self
            .roots
            .entry(directory.to_owned())
            .or_insert_with(|| repository(path, policy))
            .as_ref()?
            .clone();
        let index = self
            .indexes
            .entry(root.clone())
            .or_insert_with(|| Index::load(&root, folder).ok());
        let name = path.strip_prefix(&root).ok()?.as_os_str().as_bytes();
        let entry = index.as_ref()?.entry(name);
        Some((root, entry))
    }

    /// The first look at a repository's index: all of it, or only the named
    /// folders.
    pub fn first(&self, root: &Path) -> Option<&Index> {
        self.get(root).or_else(|| self.named.get(root)?.as_ref())
    }

    /// Whether git tracked `path` before the command changed git's index.
    /// `named` is the folder on its way whose name says that tools rebuild it.
    /// Only a repository that contains that folder counts, not one inside it.
    /// Costs at most one query for each repository, however many folders, and
    /// none after `observe`. False when git can't say.
    pub fn tracks(&mut self, path: &Path, named: &Path, folder: &Path, policy: &Policy) -> bool {
        let Some(above) = named.parent() else {
            return false;
        };
        // Like `observe`: the repository of what is in the folder `above`.
        let root = self
            .roots
            .entry(above.to_owned())
            .or_insert_with(|| repository(named, policy));
        let Some(root) = root.clone() else {
            return false;
        };
        let Ok(name) = path.strip_prefix(&root) else {
            return false;
        };
        let index = if let Some(index) = self.named.get(&root) {
            index
        } else {
            let first = self.first_file(&root);
            match self.indexes.get(&root) {
                Some(index) if first.is_none() => index,
                _ => {
                    let index = Index::load_named(&root, folder, first).ok();
                    self.named.entry(root).or_insert(index)
                }
            }
        };
        let name = name.as_os_str().as_bytes();
        index.as_ref().is_some_and(|i| i.entry(name).is_some())
    }

    fn first_file(&self, root: &Path) -> Option<&PathBuf> {
        if self.replaced.is_empty() {
            return None;
        }
        self.replaced.get(&index_file(root)?)
    }

    /// The command replaces the index file `index`, and Saqta kept the old
    /// one in `kept`. It matters when that is the only look at the first one.
    pub fn replace(&mut self, index: &Path, kept: PathBuf) {
        let mut seen = self.indexes.keys().chain(self.named.keys());
        if !seen.any(|root| index_file(root).as_deref() == Some(index)) {
            self.replaced.entry(index.to_owned()).or_insert(kept);
        }
    }

    pub fn is_known(&self, path: &Path) -> bool {
        path.parent().is_some_and(|p| {
            self.roots.get(p).is_some_and(|r| {
                r.is_none()
                    || r.as_ref()
                        .is_some_and(|p| self.indexes.get(p).is_some_and(Option::is_some))
            })
        })
    }
}

pub struct Index {
    entries: BTreeMap<Vec<u8>, Vec<IndexEntry>>,
    state: Option<State>,
}

pub struct IndexEntry {
    pub hash: Vec<u8>,
    stage: u8,
    mtime: i64,
    mtime_ns: i64,
    size: i64,
}

impl IndexEntry {
    pub fn stat_matches(&self, state: &State) -> bool {
        self.stage == b'0'
            && (self.size, self.mtime, self.mtime_ns) == (state.size, state.mtime, state.mtime_ns)
    }
}

impl Index {
    fn load(root: &Path, folder: &Path) -> Result<Self> {
        let before = index_state(root);
        let (status, output) = git(root, folder, &LISTING, b"")?;
        let state = before.filter(|st| index_state(root).as_ref() == Some(st));
        if status != 0 {
            bail!("cannot read Git index for the circuit breaker");
        }
        Self::parse(&output, state)
    }

    /// Only the entries in folders named like those that tools rebuild, from
    /// the index `file` when the repository's own is a later one.
    fn load_named(root: &Path, folder: &Path, file: Option<&PathBuf>) -> Result<Self> {
        let names = regenerable::pathspecs();
        let args: Vec<&str> = LISTING
            .into_iter()
            .chain(["--"])
            .chain(names.iter().map(String::as_str))
            .collect();
        let (status, output) = git_with(root, folder, file.map(PathBuf::as_path), &args, b"")?;
        if status != 0 {
            bail!("cannot read Git index for the named folders");
        }
        // Not the whole index, so it never stands in for a later query.
        Self::parse(&output, None)
    }

    fn parse(output: &[u8], state: Option<State>) -> Result<Self> {
        let mut entries: BTreeMap<Vec<u8>, Vec<IndexEntry>> = BTreeMap::new();
        let mut pending = output;
        while !pending.is_empty() {
            let (header, rest) = split(pending, b'\0')?;
            let (fields, name) = split(header, b'\t')?;
            let words: Vec<_> = fields.split(|&b| b == b' ').collect();
            let [_, hash, [stage]] = words.as_slice() else {
                bail!("invalid Git index header")
            };
            let mut stat = [b"".as_slice(); 5];
            pending = rest;
            for line in &mut stat {
                (*line, pending) = split(pending, b'\n')?;
            }
            let (_, timestamp) = split(stat[1], b':')?;
            let (mtime, mtime_ns) = split(timestamp, b':')?;
            let (_, size) = split(stat[4], b':')?;
            let (size, _) = split(size, b'\t')?;
            let number = |s: &[u8]| -> Result<i64> { Ok(std::str::from_utf8(s)?.trim().parse()?) };
            entries.entry(name.to_vec()).or_default().push(IndexEntry {
                hash: hash.to_vec(),
                stage: *stage,
                mtime: number(mtime)?,
                mtime_ns: number(mtime_ns)?,
                size: number(size)?,
            });
        }
        Ok(Self { entries, state })
    }

    pub fn current_hashes<'a>(&'a self, root: &Path) -> Option<BTreeMap<&'a [u8], Vec<&'a [u8]>>> {
        // Reuse the initial query while the same index file is still in place.
        // A changed index, or a worktree with no local .git/index, needs a
        // separate final view for deciding whether the current bytes are a revert.
        if self.state.is_none() || index_state(root) != self.state {
            return None;
        }
        Some(
            self.entries
                .iter()
                .map(|(name, entries)| {
                    (
                        name.as_slice(),
                        entries.iter().map(|e| e.hash.as_slice()).collect(),
                    )
                })
                .collect(),
        )
    }

    /// Every blob the index names, at any path.
    pub fn blobs(&self) -> impl Iterator<Item = &[u8]> {
        self.entries.values().flatten().map(|e| e.hash.as_slice())
    }

    pub fn entry(&self, name: &[u8]) -> Option<&IndexEntry> {
        self.entries.get(name).and_then(|entries| entries.first())
    }

    pub fn has_at(&self, name: &[u8], hash: &[u8]) -> bool {
        self.entries
            .get(name)
            .is_some_and(|entries| entries.iter().any(|e| e.hash == hash))
    }
}

const LISTING: [&str; 3] = ["ls-files", "-sz", "--debug"];

/// The index of the repository, linked worktree or submodule at `root`.
fn index_file(root: &Path) -> Option<PathBuf> {
    let entry = root.join(".git");
    if fs::symlink_metadata(&entry).is_ok_and(|m| m.is_dir()) {
        return Some(entry.join("index"));
    }
    let mut text = Vec::new();
    open_regular(&entry)
        .ok()?
        .take(8192)
        .read_to_end(&mut text)
        .ok()?;
    let folder = text.strip_prefix(b"gitdir: ")?.trim_ascii_end();
    let folder = fs::canonicalize(root.join(OsStr::from_bytes(folder))).ok()?;
    Some(folder.join("index"))
}

fn index_state(root: &Path) -> Option<State> {
    journal::state(&root.join(".git/index"))
        .ok()
        .flatten()
        .filter(|state| state.mode & libc::S_IFMT == libc::S_IFREG)
}

fn split(bytes: &[u8], separator: u8) -> Result<(&[u8], &[u8])> {
    let at = bytes
        .iter()
        .position(|&b| b == separator)
        .ok_or_else(|| anyhow::anyhow!("incomplete Git index record"))?;
    Ok((&bytes[..at], &bytes[at + 1..]))
}
