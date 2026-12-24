//! What the capture remembers about files, found by name or by file. A change
//! to one file costs the same however many others the command changed.
use super::relocated;
use crate::journal::State;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ffi::OsString,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

/// A file: its device and inode.
pub(super) type File = (u64, u64);

/// The names that the command made, by their names now.
#[derive(Default)]
pub(crate) struct Made(BTreeSet<OsString>);

impl Made {
    pub(crate) fn contains(&self, path: &Path) -> bool {
        self.0.contains(path.as_os_str())
    }

    pub(super) fn insert(&mut self, path: PathBuf) {
        self.0.insert(path.into_os_string());
    }

    pub(super) fn paths(&self) -> impl Iterator<Item = &Path> {
        self.0.iter().map(Path::new)
    }

    /// Remove `path` and what is below it.
    pub(super) fn remove(&mut self, path: &Path) {
        self.take(path);
    }

    /// What was at `from` is at `to` now, and the other way round for an
    /// exchange. A rename drops what was at `to`.
    pub(super) fn relocate(&mut self, from: &Path, to: &Path, exchange: bool) {
        let moved = self.take(from);
        let replaced = self.take(to);
        self.put(moved, from, to);
        if exchange {
            self.put(replaced, to, from);
        }
    }

    // `a-b` sorts between `a` and `a/x`, so the name and what is below it are
    // two lookups.
    fn take(&mut self, path: &Path) -> Vec<PathBuf> {
        let mut taken: Vec<_> = self.0.take(path.as_os_str()).into_iter().collect();
        let mut below = path.as_os_str().to_owned();
        below.push("/");
        let names: Vec<_> = self
            .0
            .range(below.clone()..)
            .take_while(|name| name.as_bytes().starts_with(below.as_bytes()))
            .cloned()
            .collect();
        for name in &names {
            self.0.remove(name);
        }
        taken.extend(names);
        taken.into_iter().map(PathBuf::from).collect()
    }

    fn put(&mut self, names: Vec<PathBuf>, from: &Path, to: &Path) {
        for name in names {
            if let Ok(tail) = name.strip_prefix(from) {
                self.insert(relocated(to, tail));
            }
        }
    }
}

/// The name now of each file whose first version the command saw.
#[derive(Default)]
pub(super) struct Originals {
    names: HashMap<File, PathBuf>,
    /// Paths compare by component, so a folder and all below it are one range.
    files: BTreeMap<PathBuf, BTreeSet<File>>,
}

impl Originals {
    pub(super) fn get(&self, file: &File) -> Option<&PathBuf> {
        self.names.get(file)
    }

    pub(super) fn contains(&self, file: &File) -> bool {
        self.names.contains_key(file)
    }

    pub(super) fn insert(&mut self, file: File, name: PathBuf) {
        if let Some(old) = self.names.insert(file, name.clone())
            && let Some(files) = self.files.get_mut(&old)
        {
            files.remove(&file);
            if files.is_empty() {
                self.files.remove(&old);
            }
        }
        self.files.entry(name).or_default().insert(file);
    }

    /// Forget the files at `path` and below it.
    pub(super) fn remove(&mut self, path: &Path) {
        self.take(path);
    }

    /// See `Made::relocate`.
    pub(super) fn relocate(&mut self, from: &Path, to: &Path, exchange: bool) {
        let moved = self.take(from);
        let replaced = self.take(to);
        self.put(moved, from, to);
        if exchange {
            self.put(replaced, to, from);
        }
    }

    fn take(&mut self, path: &Path) -> Vec<(PathBuf, BTreeSet<File>)> {
        let names: Vec<_> = self
            .files
            .range(path.to_owned()..)
            .take_while(|(name, _)| name.starts_with(path))
            .map(|(name, _)| name.clone())
            .collect();
        names
            .into_iter()
            .filter_map(|name| {
                let (name, files) = self.files.remove_entry(&name)?;
                for file in &files {
                    self.names.remove(file);
                }
                Some((name, files))
            })
            .collect()
    }

    fn put(&mut self, entries: Vec<(PathBuf, BTreeSet<File>)>, from: &Path, to: &Path) {
        for (name, files) in entries {
            if let Ok(tail) = name.strip_prefix(from) {
                let name = relocated(to, tail);
                for file in files {
                    self.insert(file, name.clone());
                }
            }
        }
    }
}

/// The kept hard links that still share the file they keep, by that file.
#[derive(Default)]
pub(super) struct Linked(HashMap<File, BTreeMap<String, State>>);

impl Linked {
    pub(super) fn insert(&mut self, kept: String, state: State) {
        self.0
            .entry((state.dev, state.ino))
            .or_default()
            .insert(kept, state);
    }

    /// The kept links of `file`, by name.
    pub(super) fn of(&self, file: &File) -> Vec<(String, State)> {
        self.0
            .get(file)
            .map(|kept| kept.iter().map(|(q, st)| (q.clone(), st.clone())).collect())
            .unwrap_or_default()
    }

    pub(super) fn remove(&mut self, file: &File, kept: &str) {
        if let Some(links) = self.0.get_mut(file) {
            links.remove(kept);
            if links.is_empty() {
                self.0.remove(file);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{File, Linked, Made, Originals, relocated};
    use crate::journal::State;
    use proptest::prelude::*;
    use std::{
        collections::{BTreeMap, BTreeSet, HashMap, btree_map::Entry},
        ffi::OsString,
        path::{Path, PathBuf},
    };

    /// The plain definition of what a rename or an exchange does to one name.
    fn moved(old: &Path, from: &Path, to: &Path, exchange: bool) -> Option<PathBuf> {
        if let Ok(tail) = old.strip_prefix(from) {
            Some(relocated(to, tail))
        } else if let Ok(tail) = old.strip_prefix(to) {
            exchange.then(|| relocated(from, tail))
        } else {
            Some(old.to_owned())
        }
    }

    #[derive(Clone, Debug)]
    enum Step {
        Create(PathBuf, File),
        Remove(PathBuf),
        Move(PathBuf, PathBuf, bool),
    }

    fn state(dev: u64, ino: u64) -> State {
        State {
            mode: 0o100644,
            dev,
            ino,
            size: 0,
            mtime: 0,
            mtime_ns: 0,
            incarnation: Default::default(),
        }
    }

    // `a-b`, `a.` and `a0` sort around `a/`, before and after it.
    fn name() -> impl Strategy<Value = PathBuf> {
        let part = prop::sample::select(vec!["a", "a-b", "a.", "a0", "b"]);
        proptest::collection::vec(part, 1..4)
            .prop_map(|parts| Path::new("/").join(parts.iter().collect::<PathBuf>()))
    }

    fn step() -> impl Strategy<Value = Step> {
        prop_oneof![
            4 => (name(), (0..2u64, 0..6u64)).prop_map(|(p, file)| Step::Create(p, file)),
            1 => name().prop_map(Step::Remove),
            4 => (name(), name(), any::<bool>()).prop_map(|(a, b, x)| Step::Move(a, b, x)),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        #[test]
        fn names_follow_every_move_like_a_plain_list(
            steps in proptest::collection::vec(step(), 0..40),
        ) {
            let (mut made, mut originals) = (Made::default(), Originals::default());
            let mut plain_made: BTreeSet<OsString> = BTreeSet::new();
            let mut plain_originals: HashMap<File, PathBuf> = HashMap::new();
            for step in steps {
                match step {
                    Step::Create(p, file) => {
                        made.insert(p.clone());
                        originals.insert(file, p.clone());
                        plain_made.insert(p.clone().into_os_string());
                        plain_originals.insert(file, p);
                    }
                    Step::Remove(p) => {
                        made.remove(&p);
                        originals.remove(&p);
                        plain_made.retain(|old| !Path::new(old).starts_with(&p));
                        plain_originals.retain(|_, old| !old.starts_with(&p));
                    }
                    Step::Move(a, b, exchange) => {
                        made.relocate(&a, &b, exchange);
                        originals.relocate(&a, &b, exchange);
                        plain_made = plain_made
                            .iter()
                            .filter_map(|old| moved(Path::new(old), &a, &b, exchange))
                            .map(PathBuf::into_os_string)
                            .collect();
                        plain_originals = plain_originals
                            .into_iter()
                            .filter_map(|(file, old)| Some((file, moved(&old, &a, &b, exchange)?)))
                            .collect();
                    }
                }
                prop_assert_eq!(&made.0, &plain_made);
                prop_assert_eq!(&originals.names, &plain_originals);
                let mut files: BTreeMap<PathBuf, BTreeSet<File>> = BTreeMap::new();
                for (file, name) in &plain_originals {
                    files.entry(name.clone()).or_default().insert(*file);
                }
                prop_assert_eq!(&originals.files, &files);
            }
        }

        #[test]
        fn kept_links_are_found_like_in_a_plain_list(
            steps in proptest::collection::vec((0..12u32, 0..2u64, 0..4u64, any::<bool>()), 0..40),
        ) {
            let mut linked = Linked::default();
            let mut plain: BTreeMap<String, State> = BTreeMap::new();
            for (seq, dev, ino, remove) in steps {
                let kept = seq.to_string();
                if remove {
                    linked.remove(&(dev, ino), &kept);
                    if plain.get(&kept).is_some_and(|s| (s.dev, s.ino) == (dev, ino)) {
                        plain.remove(&kept);
                    }
                } else if let Entry::Vacant(entry) = plain.entry(kept.clone()) {
                    // Each kept link has a name of its own.
                    linked.insert(kept, state(dev, ino));
                    entry.insert(state(dev, ino));
                }
                for file in (0..2).flat_map(|dev| (0..4).map(move |ino| (dev, ino))) {
                    let found: Vec<_> = linked.of(&file).into_iter().map(|(q, _)| q).collect();
                    let expected: Vec<_> = plain
                        .iter()
                        .filter(|(_, s)| (s.dev, s.ino) == file)
                        .map(|(q, _)| q.clone())
                        .collect();
                    prop_assert_eq!(found, expected);
                }
            }
        }
    }
}
