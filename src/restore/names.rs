//! The undo's bookkeeping: what it knows about names, found by name, by
//! folder or by file. Each collection remembers what changed since the undo
//! log's last line, so that a line holds only that (decision 0070).
use super::*;
use serde::{Deserializer, Serializer, de::DeserializeOwned};
use std::{collections::HashMap, ops::Deref};

/// A file, by device and inode.
pub(super) type Inode = (u64, u64);

pub(super) fn inode(state: &State) -> Inode {
    (state.dev, state.ino)
}

/// Which file an entry is about.
pub(super) trait About {
    fn inode(&self) -> Option<Inode>;
}
impl About for State {
    fn inode(&self) -> Option<Inode> {
        Some(inode(self))
    }
}
impl About for Option<State> {
    fn inode(&self) -> Option<Inode> {
        self.as_ref().map(inode)
    }
}
/// The file from before, and the one there now.
impl About for (State, State) {
    fn inode(&self) -> Option<Inode> {
        Some(inode(&self.0))
    }
}

/// What a line of the undo log says about a collection.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Edits<T> {
    /// Everything from before the line is gone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    clear: bool,
    #[serde(default = "BTreeMap::new", skip_serializing_if = "BTreeMap::is_empty")]
    put: BTreeMap<String, T>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    drop: BTreeSet<String>,
}

/// What a line of the undo log says about a list.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Tail<T> {
    /// How many of the first items stay as they are.
    keep: usize,
    then: Vec<T>,
}

/// A map that gives up a folder with all that is below it.
pub(super) trait Subtrees<T> {
    fn take_below(&mut self, folder: &Path) -> Vec<(PathBuf, T)>;
    fn put(&mut self, name: PathBuf, value: T);
}
// Paths compare by component, so a folder and all below it are one range.
fn below<'a, T>(
    names: &'a BTreeMap<PathBuf, T>,
    folder: &'a Path,
) -> impl Iterator<Item = &'a PathBuf> {
    names
        .range(folder.to_owned()..)
        .map(|(name, _)| name)
        .take_while(move |name| name.starts_with(folder))
}
impl<T> Subtrees<T> for BTreeMap<PathBuf, T> {
    fn take_below(&mut self, folder: &Path) -> Vec<(PathBuf, T)> {
        let names: Vec<_> = below(self, folder).cloned().collect();
        names
            .into_iter()
            .filter_map(|name| self.remove_entry(&name))
            .collect()
    }
    fn put(&mut self, name: PathBuf, value: T) {
        self.insert(name, value);
    }
}

/// Entries by name.
#[derive(Clone, Debug)]
pub(super) struct Names<T> {
    entries: BTreeMap<PathBuf, T>,
    /// The names of the entries about each file.
    files: HashMap<Inode, BTreeSet<PathBuf>>,
    /// The names set or removed since the log's last line.
    edited: BTreeSet<PathBuf>,
    cleared: bool,
}
impl<T> Default for Names<T> {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
            files: HashMap::new(),
            edited: BTreeSet::new(),
            cleared: false,
        }
    }
}
impl<T: PartialEq> PartialEq for Names<T> {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
    }
}
impl<T: About> Names<T> {
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub(super) fn get(&self, name: &Path) -> Option<&T> {
        self.entries.get(name)
    }
    /// The entry under a name as records write it.
    pub(super) fn named(&self, name: &str) -> Option<&T> {
        self.get(&journal::path(name).ok()?)
    }
    pub(super) fn iter(&self) -> impl Iterator<Item = (&PathBuf, &T)> {
        self.entries.iter()
    }
    /// The names of the entry at `folder` and of those below it.
    pub(super) fn below<'a>(&'a self, folder: &'a Path) -> impl Iterator<Item = &'a PathBuf> {
        below(&self.entries, folder)
    }
    /// The entries about `file`, by name.
    pub(super) fn of(&self, file: Inode) -> impl Iterator<Item = (&PathBuf, &T)> {
        self.files
            .get(&file)
            .into_iter()
            .flatten()
            .filter_map(|name| self.entries.get_key_value(name))
    }

    fn set(&mut self, name: PathBuf, value: T) -> Option<T> {
        let old = self.unset(&name);
        if let Some(file) = value.inode() {
            self.files.entry(file).or_default().insert(name.clone());
        }
        self.entries.insert(name, value);
        old
    }
    fn unset(&mut self, name: &Path) -> Option<T> {
        let old = self.entries.remove(name)?;
        if let Some(file) = old.inode()
            && let Some(names) = self.files.get_mut(&file)
        {
            names.remove(name);
            if names.is_empty() {
                self.files.remove(&file);
            }
        }
        Some(old)
    }

    pub(super) fn insert(&mut self, name: PathBuf, value: T) -> Option<T> {
        self.edited.insert(name.clone());
        self.set(name, value)
    }
    pub(super) fn remove(&mut self, name: &Path) -> Option<T> {
        self.edited.insert(name.to_owned());
        self.unset(name)
    }
    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.files.clear();
        self.edited.clear();
        self.cleared = true;
    }

    /// Give each entry the name it had before a rename of `from` to `to`, or
    /// before an exchange of both. An entry that stays at `from` meets one
    /// that comes back there: the one whose name sorted last before counts.
    pub(super) fn move_back(&mut self, from: &Path, to: &Path, exchange: bool) {
        let mut moved = Vec::new();
        let mut take = |this: &mut Self, now: &Path, then: &Path| {
            for (name, value) in this.take_below(now) {
                let tail = name.strip_prefix(now).unwrap_or(&name);
                moved.push((journal::display(&name), under(then, tail), value));
            }
        };
        take(self, to, from);
        if exchange {
            take(self, from, to);
        }
        moved.sort_by(|a, b| a.0.cmp(&b.0));
        let mut arrived = HashSet::new();
        for (before, name, value) in moved {
            let stays = !arrived.contains(&name)
                && self.entries.contains_key(&name)
                && journal::display(&name) > before;
            if !stays {
                arrived.insert(name.clone());
                self.insert(name, value);
            }
        }
    }

    /// What changed since the last call, for a line of the undo log.
    pub(super) fn edits(&mut self) -> Option<Edits<T>>
    where
        T: Clone,
    {
        let clear = std::mem::take(&mut self.cleared);
        let edited = std::mem::take(&mut self.edited);
        if !clear && edited.is_empty() {
            return None;
        }
        let mut edits = Edits {
            clear,
            put: BTreeMap::new(),
            drop: BTreeSet::new(),
        };
        for name in edited {
            let text = journal::display(&name);
            match self.entries.get(&name) {
                Some(value) => {
                    edits.put.insert(text, value.clone());
                }
                None if !clear => {
                    edits.drop.insert(text);
                }
                None => {}
            }
        }
        Some(edits)
    }
    /// Do what a line of the undo log says.
    pub(super) fn redo(&mut self, edits: Edits<T>) -> io::Result<()> {
        if edits.clear {
            self.entries.clear();
            self.files.clear();
        }
        for name in edits.drop {
            self.unset(&journal::path(&name)?);
        }
        for (name, value) in edits.put {
            self.set(journal::path(&name)?, value);
        }
        Ok(())
    }
}
impl<T: About> Subtrees<T> for Names<T> {
    fn take_below(&mut self, folder: &Path) -> Vec<(PathBuf, T)> {
        let names: Vec<_> = below(&self.entries, folder).cloned().collect();
        names
            .into_iter()
            .filter_map(|name| {
                let value = self.remove(&name)?;
                Some((name, value))
            })
            .collect()
    }
    fn put(&mut self, name: PathBuf, value: T) {
        self.insert(name, value);
    }
}
impl<T: Serialize> Serialize for Names<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(
            self.entries
                .iter()
                .map(|(name, value)| (journal::display(name), value)),
        )
    }
}
impl<'de, T: About + DeserializeOwned> Deserialize<'de> for Names<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut names = Self::default();
        for (name, value) in BTreeMap::<String, T>::deserialize(deserializer)? {
            names.set(
                journal::path(&name).map_err(serde::de::Error::custom)?,
                value,
            );
        }
        Ok(names)
    }
}

/// A set of names as records write them.
#[derive(Clone, Debug, Default)]
pub(super) struct Marks {
    names: HashSet<String>,
    edited: BTreeSet<String>,
    cleared: bool,
}
impl PartialEq for Marks {
    fn eq(&self, other: &Self) -> bool {
        self.names == other.names
    }
}
impl Deref for Marks {
    type Target = HashSet<String>;
    fn deref(&self) -> &HashSet<String> {
        &self.names
    }
}
impl FromIterator<String> for Marks {
    fn from_iter<I: IntoIterator<Item = String>>(names: I) -> Self {
        Self {
            names: names.into_iter().collect(),
            ..Self::default()
        }
    }
}
impl Marks {
    pub(super) fn insert(&mut self, name: String) {
        self.edited.insert(name.clone());
        self.names.insert(name);
    }
    pub(super) fn remove(&mut self, name: &str) -> bool {
        self.edited.insert(name.to_owned());
        self.names.remove(name)
    }
    pub(super) fn clear(&mut self) {
        self.names.clear();
        self.edited.clear();
        self.cleared = true;
    }
    pub(super) fn edits(&mut self) -> Option<Edits<()>> {
        let clear = std::mem::take(&mut self.cleared);
        let edited = std::mem::take(&mut self.edited);
        if !clear && edited.is_empty() {
            return None;
        }
        let (put, drop): (Vec<_>, Vec<_>) = edited
            .into_iter()
            .partition(|name| self.names.contains(name));
        Some(Edits {
            clear,
            put: put.into_iter().map(|name| (name, ())).collect(),
            drop: drop.into_iter().collect(),
        })
    }
    pub(super) fn redo(&mut self, edits: Edits<()>) {
        if edits.clear {
            self.names.clear();
        }
        for name in &edits.drop {
            self.names.remove(name);
        }
        self.names.extend(edits.put.into_keys());
    }
}
impl Serialize for Marks {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.names.serialize(serializer)
    }
}
impl<'de> Deserialize<'de> for Marks {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(HashSet::<String>::deserialize(deserializer)?
            .into_iter()
            .collect())
    }
}

/// A list that mostly grows at its end.
#[derive(Clone, Debug)]
pub(super) struct List<T> {
    items: Vec<T>,
    /// How many of the first items the log's last line left like this.
    same: usize,
    /// How many items there were then.
    logged: usize,
}
impl<T> Default for List<T> {
    fn default() -> Self {
        Vec::new().into()
    }
}
impl<T> From<Vec<T>> for List<T> {
    fn from(items: Vec<T>) -> Self {
        Self {
            same: items.len(),
            logged: items.len(),
            items,
        }
    }
}
impl<T: PartialEq> PartialEq for List<T> {
    fn eq(&self, other: &Self) -> bool {
        self.items == other.items
    }
}
impl<T> Deref for List<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.items
    }
}
impl<T: Clone> List<T> {
    pub(super) fn push(&mut self, item: T) {
        self.items.push(item);
    }
    /// The item at `at`, to change it.
    pub(super) fn change(&mut self, at: usize) -> Option<&mut T> {
        let item = self.items.get_mut(at)?;
        self.same = self.same.min(at);
        Some(item)
    }
    pub(super) fn split_off(&mut self, at: usize) -> Vec<T> {
        self.same = self.same.min(at);
        self.items.split_off(at.min(self.items.len()))
    }
    pub(super) fn clear(&mut self) {
        self.split_off(0);
    }
    pub(super) fn edits(&mut self) -> Option<Tail<T>> {
        let (keep, len) = (self.same, self.items.len());
        if keep == len && self.logged == len {
            return None;
        }
        (self.same, self.logged) = (len, len);
        Some(Tail {
            keep,
            then: self.items[keep..].to_vec(),
        })
    }
    pub(super) fn redo(&mut self, tail: Tail<T>) -> io::Result<()> {
        if tail.keep > self.items.len() {
            return Err(io::Error::other(
                "the line names more items than the undo log has",
            ));
        }
        self.items.truncate(tail.keep);
        self.items.extend(tail.then);
        (self.same, self.logged) = (self.items.len(), self.items.len());
        Ok(())
    }
}
impl<T: Serialize> Serialize for List<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.items.serialize(serializer)
    }
}
impl<'de, T: DeserializeOwned> Deserialize<'de> for List<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Vec::deserialize(deserializer)?.into())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use proptest::prelude::*;

    pub(crate) fn state(n: u64) -> State {
        State {
            mode: libc::S_IFREG | 0o644,
            dev: 1,
            ino: n,
            size: 0,
            mtime: 0,
            mtime_ns: 0,
            incarnation: sys::Incarnation::default(),
        }
    }

    // `a-b` and `a.` sort around `a/`, and `%FF` is one byte in a path but
    // three in a recorded name.
    pub(crate) fn name() -> impl Strategy<Value = String> {
        let part = prop::sample::select(vec!["a", "a-b", "a.", "b", "%FF"]);
        proptest::collection::vec(part, 1..4).prop_map(|parts| format!("/{}", parts.join("/")))
    }

    /// Also with a name that can't be read, as in a damaged record.
    pub(crate) fn effect() -> impl Strategy<Value = Effect> {
        let op = prop::sample::select(vec![
            "create", "modify", "size", "rename", "exchange", "delete", "rmdir",
        ]);
        let names = || {
            prop_oneof![
                8 => name(),
                1 => Just(String::new()),
                1 => Just("/a%Z1".to_owned()),
            ]
        };
        (op, names(), names()).prop_map(|(op, path, path2)| effect_named(op, &path, &path2))
    }

    pub(crate) fn effect_named(op: &str, path: &str, path2: &str) -> Effect {
        Effect {
            seq: 1,
            time_ns: 0,
            pid: 0,
            op: op.into(),
            path: path.into(),
            path2: path2.into(),
            quarantine: String::new(),
            flags: 0,
            note: journal::Detail::default(),
            fault: None,
        }
    }

    fn under_text(base: &Path, tail: &Path) -> String {
        journal::display(&under(base, tail))
    }

    type Pair = (State, State);

    /// The plain definition of `move_back`: insert every name again.
    fn plain_move_back(
        old: BTreeMap<String, Pair>,
        a: &Path,
        b: &Path,
        exchange: bool,
    ) -> BTreeMap<String, Pair> {
        let mut new = BTreeMap::new();
        for (name, value) in old {
            let p = journal::path(&name).unwrap();
            let name = if let Ok(tail) = p.strip_prefix(b) {
                under_text(a, tail)
            } else if exchange && let Ok(tail) = p.strip_prefix(a) {
                under_text(b, tail)
            } else {
                name
            };
            new.insert(name, value);
        }
        new
    }

    /// The plain definition of `reverse_names`: look at every name.
    fn plain_reverse(old: BTreeMap<String, Pair>, e: &Effect) -> BTreeMap<String, Pair> {
        let (a, b) = (
            journal::path(&e.path).unwrap(),
            journal::path(&e.path2).unwrap(),
        );
        let (mut new, mut to_a, mut to_b) = (BTreeMap::new(), Vec::new(), Vec::new());
        for (name, value) in old {
            let p = journal::path(&name).unwrap();
            match (p.strip_prefix(&b), p.strip_prefix(&a)) {
                (Ok(tail), _) if e.op != "create" => to_a.push((under_text(&a, tail), value)),
                (_, Ok(tail)) => to_b.push((under_text(&b, tail), value)),
                _ => {
                    new.insert(name, value);
                }
            }
        }
        new.extend(to_a);
        if e.op == "exchange" {
            new.extend(to_b);
        }
        new
    }

    fn text<T: Clone>(names: &Names<T>) -> BTreeMap<String, T> {
        let entries = names.entries.iter();
        entries
            .map(|(name, value)| (journal::display(name), value.clone()))
            .collect()
    }

    #[derive(Clone, Debug)]
    enum Step {
        Put(String, u64, u64),
        Remove(String),
        Effect(&'static str, String, String),
        MoveBack(String, String, bool),
        Clear,
    }
    fn step() -> impl Strategy<Value = Step> {
        let op = prop::sample::select(vec!["create", "rename", "exchange", "delete"]);
        prop_oneof![
            8 => (name(), 0..6u64, 0..6u64).prop_map(|(p, a, b)| Step::Put(p, a, b)),
            1 => name().prop_map(Step::Remove),
            4 => (op, name(), name()).prop_map(|(op, a, b)| Step::Effect(op, a, b)),
            4 => (name(), name(), any::<bool>()).prop_map(|(a, b, x)| Step::MoveBack(a, b, x)),
            1 => Just(Step::Clear),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(1024))]

        #[test]
        fn names_change_and_are_found_like_in_a_plain_map(
            steps in proptest::collection::vec(step(), 0..40),
        ) {
            let mut names: Names<Pair> = Names::default();
            let mut plain: BTreeMap<String, Pair> = BTreeMap::new();
            // What a reader of the undo log has after each line.
            let mut replayed: Names<Pair> = Names::default();
            for step in steps {
                match step {
                    Step::Put(p, a, b) => {
                        let value = (state(a), state(b));
                        let old = names.insert(journal::path(&p).unwrap(), value.clone());
                        prop_assert_eq!(old, plain.insert(p, value));
                    }
                    Step::Remove(p) => {
                        let old = names.remove(&journal::path(&p).unwrap());
                        prop_assert_eq!(old, plain.remove(&p));
                    }
                    Step::Effect(op, a, b) => {
                        let e = Effect {
                            seq: 1, time_ns: 0, pid: 0, op: op.into(), path: a, path2: b,
                            quarantine: String::new(), flags: 0,
                            note: journal::Detail::default(), fault: None,
                        };
                        reverse_names(&mut names, &e).unwrap();
                        if op != "delete" {
                            plain = plain_reverse(plain, &e);
                        }
                    }
                    Step::MoveBack(a, b, exchange) => {
                        let (a, b) = (journal::path(&a).unwrap(), journal::path(&b).unwrap());
                        names.move_back(&a, &b, exchange);
                        plain = plain_move_back(plain, &a, &b, exchange);
                    }
                    Step::Clear => {
                        names.clear();
                        plain.clear();
                    }
                }
                prop_assert_eq!(&text(&names), &plain);
                for ino in 0..6 {
                    let found: Vec<_> = names.of((1, ino)).map(|(p, _)| p.clone()).collect();
                    let mut expected: Vec<_> = plain
                        .iter()
                        .filter(|(_, (first, _))| first.ino == ino)
                        .map(|(p, _)| journal::path(p).unwrap())
                        .collect();
                    expected.sort();
                    prop_assert_eq!(found, expected);
                }
                if let Some(edits) = names.edits() {
                    let line = serde_json::to_vec(&edits).unwrap();
                    replayed.redo(serde_json::from_slice(&line).unwrap()).unwrap();
                }
                prop_assert_eq!(&replayed.entries, &names.entries);
                prop_assert_eq!(&replayed.files, &names.files);
                prop_assert!(names.edits().is_none());
            }
        }

        #[test]
        fn a_list_and_a_set_follow_from_their_lines(
            steps in proptest::collection::vec((0..6u8, 0..12usize), 0..60),
        ) {
            let (mut list, mut marks) = (List::default(), Marks::default());
            let (mut seen_list, mut seen_marks) = (List::default(), Marks::default());
            for (what, n) in steps {
                match what {
                    0 | 1 => {
                        list.push(n);
                        marks.insert(n.to_string());
                    }
                    2 => {
                        if let Some(item) = list.change(n) {
                            *item += 1;
                        }
                        marks.remove(&n.to_string());
                    }
                    3 => {
                        list.split_off(n);
                    }
                    4 if n == 0 => {
                        list.clear();
                        marks.clear();
                    }
                    _ => {
                        if let Some(tail) = list.edits() {
                            seen_list.redo(tail).unwrap();
                        }
                        if let Some(edits) = marks.edits() {
                            seen_marks.redo(edits);
                        }
                        prop_assert_eq!(&seen_list, &list);
                        prop_assert_eq!(&seen_marks, &marks);
                    }
                }
            }
        }
    }
}
