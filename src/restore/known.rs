//! Which of the names that an undo knows hold a file now. The undo looks at
//! each name once, and again when one of its own steps changed that name or a
//! folder above it. This only finds candidates: who uses one looks at the
//! disk again, so a change by a person or a program is seen as before.
use super::names::Inode;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
};

/// The regular file at a path now.
type Look<'a> = &'a dyn Fn(&Path) -> Option<Inode>;

#[derive(Default)]
pub(super) struct Known {
    names: BTreeMap<PathBuf, Option<Inode>>,
    files: HashMap<Inode, BTreeSet<PathBuf>>,
}

impl Known {
    /// Know `name` from now on.
    pub(super) fn add(&mut self, name: &Path, look: Look<'_>) {
        if !self.names.contains_key(name) {
            self.set(name.to_owned(), look(name));
        }
    }

    /// Something happened at `path`: look at it and at the names below it.
    pub(super) fn refresh(&mut self, path: &Path, look: Look<'_>) {
        // Paths compare by component, so these names are one range.
        let names: Vec<_> = self
            .names
            .range(path.to_owned()..)
            .map(|(name, _)| name)
            .take_while(|name| name.starts_with(path))
            .cloned()
            .collect();
        for name in names {
            let file = look(&name);
            self.set(name, file);
        }
    }

    /// The names that held `file` at the last look.
    pub(super) fn at(&self, file: Inode) -> impl Iterator<Item = &PathBuf> {
        self.files.get(&file).into_iter().flatten()
    }

    fn set(&mut self, name: PathBuf, file: Option<Inode>) {
        let old = self.names.insert(name.clone(), file).flatten();
        if old == file {
            return;
        }
        if let Some(old) = old
            && let Some(names) = self.files.get_mut(&old)
        {
            names.remove(&name);
            if names.is_empty() {
                self.files.remove(&old);
            }
        }
        if let Some(file) = file {
            self.files.entry(file).or_default().insert(name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{super::under, *};
    use proptest::prelude::*;

    /// A disk: what is at each path, a folder or a file.
    type Disk = BTreeMap<PathBuf, Option<Inode>>;

    fn name() -> impl Strategy<Value = PathBuf> {
        let part = prop::sample::select(vec!["a", "a-b", "b", "c"]);
        proptest::collection::vec(part, 1..4)
            .prop_map(|parts| Path::new("/").join(parts.iter().collect::<PathBuf>()))
    }

    #[derive(Clone, Debug)]
    enum Step {
        Folder(PathBuf),
        File(PathBuf, u64),
        Remove(PathBuf),
        Move(PathBuf, PathBuf, bool),
        Learn(PathBuf),
    }
    fn step() -> impl Strategy<Value = Step> {
        prop_oneof![
            2 => name().prop_map(Step::Folder),
            4 => (name(), 0..5u64).prop_map(|(p, ino)| Step::File(p, ino)),
            1 => name().prop_map(Step::Remove),
            4 => (name(), name(), any::<bool>()).prop_map(|(a, b, x)| Step::Move(a, b, x)),
            2 => name().prop_map(Step::Learn),
        ]
    }

    fn take(disk: &mut Disk, path: &Path) -> Vec<(PathBuf, Option<Inode>)> {
        let below: Vec<_> = disk
            .iter()
            .filter(|(p, _)| p.starts_with(path))
            .map(|(p, what)| (p.strip_prefix(path).unwrap().to_owned(), *what))
            .collect();
        disk.retain(|p, _| !p.starts_with(path));
        below
    }
    fn put(disk: &mut Disk, path: &Path, entries: Vec<(PathBuf, Option<Inode>)>) {
        for (tail, what) in entries {
            disk.insert(under(path, &tail), what);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(1024))]

        #[test]
        fn a_files_names_are_found_like_by_looking_at_each_name(
            first in proptest::collection::vec(name(), 0..6),
            steps in proptest::collection::vec(step(), 0..40),
        ) {
            let mut disk = Disk::new();
            let mut known = Known::default();
            let mut names: BTreeSet<PathBuf> = BTreeSet::new();
            for name in first {
                known.add(&name, &|_| None);
                names.insert(name);
            }
            for step in steps {
                // What an undo step can do: it never moves a folder into
                // itself, and it says which paths it changed.
                let touched = match step {
                    Step::Folder(p) => {
                        take(&mut disk, &p);
                        disk.insert(p.clone(), None);
                        vec![p]
                    }
                    Step::File(p, ino) => {
                        take(&mut disk, &p);
                        disk.insert(p.clone(), Some((1, ino)));
                        vec![p]
                    }
                    Step::Remove(p) => {
                        take(&mut disk, &p);
                        vec![p]
                    }
                    Step::Move(a, b, exchange) if !a.starts_with(&b) && !b.starts_with(&a) => {
                        let (from, to) = (take(&mut disk, &a), take(&mut disk, &b));
                        put(&mut disk, &b, from);
                        if exchange {
                            put(&mut disk, &a, to);
                        }
                        vec![a, b]
                    }
                    Step::Move(..) => Vec::new(),
                    Step::Learn(p) => {
                        known.add(&p, &|p| disk.get(p).copied().flatten());
                        names.insert(p);
                        Vec::new()
                    }
                };
                for path in touched {
                    known.refresh(&path, &|p| disk.get(p).copied().flatten());
                }
                for ino in 0..5 {
                    let found: Vec<_> = known.at((1, ino)).cloned().collect();
                    let expected: Vec<_> = names
                        .iter()
                        .filter(|p| disk.get(*p) == Some(&Some((1, ino))))
                        .cloned()
                        .collect();
                    prop_assert_eq!(found, expected);
                }
            }
        }
    }
}
