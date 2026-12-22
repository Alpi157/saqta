//! The first index seen in each repository supplies the pre-command Git view.
use super::{git, git_with, open_regular, repository};
use crate::{
    capture::Moves,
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

/// Repositories go by the name that their folder had when the command
/// started. `Moves` says where the folder is now.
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
        moves: &Moves,
    ) -> Option<(PathBuf, Option<&IndexEntry>)> {
        let directory = path.parent()?;
        let root = self
            .roots
            .entry(directory.to_owned())
            .or_insert_with(|| repository(path, policy, moves))
            .as_ref()?
            .clone();
        let index = self
            .indexes
            .entry(root.clone())
            .or_insert_with(|| Index::load(&moves.now(&root), folder).ok());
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
    pub fn tracks(
        &mut self,
        path: &Path,
        named: &Path,
        folder: &Path,
        policy: &Policy,
        moves: &Moves,
    ) -> bool {
        let Some(above) = named.parent() else {
            return false;
        };
        // Like `observe`: the repository of what is in the folder `above`.
        let root = self
            .roots
            .entry(above.to_owned())
            .or_insert_with(|| repository(named, policy, moves));
        let Some(root) = root.clone() else {
            return false;
        };
        let Ok(name) = path.strip_prefix(&root) else {
            return false;
        };
        let index = if let Some(index) = self.named.get(&root) {
            index
        } else {
            let first = self.first_file(&root, moves);
            match self.indexes.get(&root) {
                Some(index) if first.is_none() => index,
                _ => {
                    let index = Index::load_named(&moves.now(&root), folder, first).ok();
                    self.named.entry(root).or_insert(index)
                }
            }
        };
        let name = name.as_os_str().as_bytes();
        index.as_ref().is_some_and(|i| i.entry(name).is_some())
    }

    fn first_file(&self, root: &Path, moves: &Moves) -> Option<&PathBuf> {
        if self.replaced.is_empty() {
            return None;
        }
        self.replaced.get(&first_index(root, moves)?)
    }

    /// The command replaces the index file `index`, and Saqta kept the old
    /// one in `kept`. It matters when that is the only look at the first one.
    pub fn replace(&mut self, index: &Path, kept: PathBuf, moves: &Moves) {
        let index = first_or_same(index, moves);
        let mut seen = self.indexes.keys().chain(self.named.keys());
        if !seen.any(|root| first_index(root, moves).as_ref() == Some(&index)) {
            self.replaced.entry(index).or_insert(kept);
        }
    }

    /// The same for the command that goes on in the background: it starts
    /// with everything where `moves` left it.
    pub fn handed_over(self, moves: &Moves) -> Self {
        fn moved<T>(map: BTreeMap<PathBuf, T>, moves: &Moves) -> BTreeMap<PathBuf, T> {
            map.into_iter()
                .map(|(name, value)| (moves.now(&name).into_owned(), value))
                .collect()
        }
        if moves.is_empty() {
            return self;
        }
        Self {
            roots: HashMap::new(),
            indexes: moved(self.indexes, moves),
            named: moved(self.named, moves),
            replaced: moved(self.replaced, moves),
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

fn first_or_same(path: &Path, moves: &Moves) -> PathBuf {
    moves.first(path).unwrap_or_else(|| path.to_owned())
}

/// The index file of `root`, by its name when the command started.
fn first_index(root: &Path, moves: &Moves) -> Option<PathBuf> {
    Some(first_or_same(&index_file(&moves.now(root))?, moves))
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_background_command_finds_each_index_at_its_name_now() {
        let mut moves = Moves::default();
        moves.rename(Path::new("/p/a"), Path::new("/p/old"), false);
        moves.rename(Path::new("/p/b"), Path::new("/p/a"), false);
        let mut before = Indexes::default();
        let entries = [("/p/a", "a"), ("/p/c", "c")];
        for (root, blob) in entries {
            let mut index = Index {
                entries: BTreeMap::new(),
                state: None,
            };
            index.entries.insert(blob.into(), Vec::new());
            before.indexes.insert(root.into(), Some(index));
        }
        let after = before.handed_over(&moves);
        let has = |root: &str, name: &str| {
            let index = after.get(Path::new(root));
            index.is_some_and(|i| i.entries.contains_key(name.as_bytes()))
        };
        assert!(has("/p/old", "a") && has("/p/c", "c"));
        assert!(after.get(Path::new("/p/a")).is_none());
    }
}
