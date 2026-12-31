//! Where the things that a command touched are when it ends (decision 0074).
//!
//! The effect log names each thing as it was called at that moment. When the
//! command renames a folder above it later, the thing has another name in the
//! end, and so has a name that the command left empty. This follows them all.
//!
//! The names are a tree of path components. A rename moves one branch, so it
//! costs the same for a folder with many names below it as for one with none.
use crate::journal::{self, Effect, State};
use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    ffi::OsString,
    io, mem,
    path::{Path, PathBuf},
    sync::Arc,
};

/// What the tree keeps at a name.
pub trait Mark: Default {
    /// A branch landed on names that are there already. `moved` came with it.
    fn land(there: Self, moved: Self) -> Self;
}

struct Node<M> {
    below: HashMap<OsString, usize>,
    mark: Option<M>,
}

impl<M> Default for Node<M> {
    fn default() -> Self {
        Self {
            below: HashMap::new(),
            mark: None,
        }
    }
}

pub struct Tree<M> {
    /// The first one is the root. A branch that was joined into another one
    /// leaves empty nodes.
    nodes: Vec<Node<M>>,
}

impl<M> Default for Tree<M> {
    fn default() -> Self {
        Self {
            nodes: vec![Node::default()],
        }
    }
}

impl<M: Mark> Tree<M> {
    fn grow(&mut self) -> usize {
        self.nodes.push(Node::default());
        self.nodes.len() - 1
    }

    fn node(&mut self, path: &Path) -> usize {
        let mut at = 0;
        for part in path.components().map(|part| part.as_os_str()) {
            at = match self.nodes[at].below.get(part) {
                Some(&next) => next,
                None => {
                    let next = self.grow();
                    self.nodes[at].below.insert(part.to_owned(), next);
                    next
                }
            };
        }
        at
    }

    /// The mark at `path`.
    pub fn at(&mut self, path: &Path) -> &mut M {
        let node = self.node(path);
        self.nodes[node].mark.get_or_insert_with(M::default)
    }

    /// Take the branch at `path` out of the tree.
    fn take(&mut self, path: &Path) -> Option<usize> {
        let (parent, name) = (path.parent()?, path.file_name()?);
        let parent = self.node(parent);
        self.nodes[parent].below.remove(name)
    }

    /// Put a branch at `path`, and join it with what is there.
    fn put(&mut self, path: &Path, branch: usize) {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return;
        };
        let parent = self.node(parent);
        let there = self.nodes[parent].below.remove(name);
        let joined = there.map_or(branch, |there| self.land(there, branch));
        self.nodes[parent].below.insert(name.to_owned(), joined);
    }

    /// Join the branch `moved` with the one that is `there`, and return the
    /// result. Only names that both have cost anything, and of two folders
    /// only the one with fewer names is gone through.
    fn land(&mut self, there: usize, moved: usize) -> usize {
        let mut open = vec![(there, moved)];
        while let Some((there, moved)) = open.pop() {
            let mut landed = mem::take(&mut self.nodes[moved]);
            let into = &mut self.nodes[there];
            into.mark = match (into.mark.take(), landed.mark) {
                (Some(old), new) => Some(M::land(old, new.unwrap_or_default())),
                (None, new) => new,
            };
            // Go through the smaller one, whichever it is.
            let swapped = landed.below.len() > into.below.len();
            if swapped {
                mem::swap(&mut landed.below, &mut into.below);
            }
            for (name, node) in landed.below {
                match self.nodes[there].below.entry(name) {
                    Entry::Vacant(slot) => {
                        slot.insert(node);
                    }
                    Entry::Occupied(mut slot) if swapped => {
                        // The joined branch is always the one that was there.
                        let moved = slot.insert(node);
                        open.push((node, moved));
                    }
                    Entry::Occupied(slot) => open.push((*slot.get(), node)),
                }
            }
        }
        there
    }

    /// `from` was renamed to `to`, or exchanged with it.
    pub fn moved(&mut self, from: &Path, to: &Path, exchange: bool) {
        // The kernel refuses this one. Its outcome can still be unknown.
        if from.starts_with(to) || to.starts_with(from) {
            return;
        }
        let branch = self.take(from);
        if exchange && let Some(other) = self.take(to) {
            self.put(from, other);
        }
        if let Some(branch) = branch {
            self.put(to, branch);
        }
    }

    /// The marks of the folders above `path`, the nearest one first.
    pub fn above(&self, path: &Path) -> impl Iterator<Item = &M> {
        let mut found = Vec::new();
        let mut at = 0;
        let above = path.parent().unwrap_or(Path::new(""));
        for part in above.components().map(|part| part.as_os_str()) {
            let Some(&next) = self.nodes[at].below.get(part) else {
                break;
            };
            at = next;
            found.extend(self.nodes[at].mark.as_ref());
        }
        found.into_iter().rev()
    }

    /// The nearest mark that fits, at `path` or above it, and the way down
    /// from there.
    pub fn nearest(&self, path: &Path, fits: impl Fn(&M) -> bool) -> Option<(PathBuf, &M)> {
        let mut found = None;
        let mut at = 0;
        let mut parts = path.components();
        loop {
            if let Some(mark) = self.nodes[at].mark.as_ref().filter(|mark| fits(mark)) {
                found = Some((parts.as_path().to_owned(), mark));
            }
            let next = parts.next();
            let Some(&next) = next.and_then(|part| self.nodes[at].below.get(part.as_os_str()))
            else {
                return found;
            };
            at = next;
        }
    }

    /// Every marked name, with its mark.
    pub fn into_marks(mut self) -> Vec<(PathBuf, M)> {
        let mut found = Vec::new();
        let mut open = vec![(PathBuf::new(), 0)];
        while let Some((path, at)) = open.pop() {
            let node = mem::take(&mut self.nodes[at]);
            for (name, next) in node.below {
                open.push((path.join(name), next));
            }
            if let Some(mark) = node.mark {
                found.push((path, mark));
            }
        }
        found
    }
}

impl Mark for () {
    fn land((): (), (): ()) {}
}

/// The names that a running command touched, for its end. The journal adds
/// each effect as it writes it, so the end of the command reads no log.
#[derive(Default)]
pub struct Touched {
    steps: Vec<Step>,
    /// The names since the last rename: a name that comes again is one step.
    recent: HashSet<Arc<Path>>,
    /// The calls that failed. A rename among them moved nothing.
    failed: HashSet<u64>,
    renamed: bool,
}

enum Step {
    Name(Arc<Path>),
    Moved {
        seq: u64,
        from: Arc<Path>,
        to: Arc<Path>,
        exchange: bool,
    },
}

impl Touched {
    /// Add an effect that got its number.
    pub fn add(&mut self, e: &Effect) -> io::Result<()> {
        if e.note.lookup_failed {
            // Its names could not be read.
            return Ok(());
        }
        let mut names = Vec::with_capacity(2);
        for name in [&e.path, &e.path2] {
            if !name.is_empty() {
                names.push(Arc::<Path>::from(journal::path(name)?));
            }
        }
        if let ("rename" | "exchange", [from, to]) = (e.op.as_str(), names.as_slice()) {
            self.steps.push(Step::Moved {
                seq: e.seq,
                from: Arc::clone(from),
                to: Arc::clone(to),
                exchange: e.op == "exchange",
            });
            self.renamed = true;
            // Moved away, a name can come again and mean something else.
            self.recent.clear();
        }
        for name in names {
            if self.recent.insert(Arc::clone(&name)) {
                self.steps.push(Step::Name(name));
            }
        }
        Ok(())
    }

    pub fn failed(&mut self, seq: u64) {
        self.failed.insert(seq);
    }

    /// Every name that the command touched, and the names that these things
    /// have now, each once.
    pub fn names(&self) -> HashSet<PathBuf> {
        let mut names: HashSet<PathBuf> = self
            .steps
            .iter()
            .filter_map(|step| match step {
                Step::Name(name) => Some(name.to_path_buf()),
                Step::Moved { .. } => None,
            })
            .collect();
        if !self.renamed {
            return names;
        }
        let mut tree = Tree::<()>::default();
        for step in &self.steps {
            match step {
                Step::Name(name) => {
                    tree.at(name);
                }
                Step::Moved {
                    seq,
                    from,
                    to,
                    exchange,
                } => {
                    if !self.failed.contains(seq) {
                        tree.moved(from, to, *exchange);
                    }
                }
            }
        }
        names.extend(tree.into_marks().into_iter().map(|(name, ())| name));
        names
    }
}

/// One of the two names of an effect.
pub type Side = (u64, bool);

/// What a command left at a name, as far as its effects say.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Left<'r> {
    /// They don't say it: the thing was there and stayed.
    #[default]
    Unknown,
    /// Something that the command made.
    Made,
    /// What it moved there, with the state from before.
    Moved(Option<&'r State>),
    /// Nothing: it removed or moved away what had this state.
    Empty(Option<&'r State>),
}

/// What is known about one name at the end of a command.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct End<'r> {
    /// The last effect that named this thing, and which of its names it is.
    pub last: Side,
    pub left: Left<'r>,
    /// Whether something from before the command had this name. The undo puts
    /// it back there. None as long as no effect says it.
    pub older: Option<bool>,
}

impl Mark for End<'_> {
    /// What came with a folder is there now. The command had removed what was
    /// there before: a folder only lands on an empty one.
    fn land(there: Self, moved: Self) -> Self {
        Self {
            last: if moved == Self::default() {
                there.last
            } else {
                moved.last
            },
            left: moved.left,
            older: either(there.older, moved.older),
        }
    }
}

fn either(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    a.zip(b).map(|(a, b)| a || b).or(a).or(b)
}

/// The names that `effects`, a command's successful ones in order, have when
/// it is over.
pub fn ends<'r>(effects: impl IntoIterator<Item = &'r Effect>) -> Vec<(PathBuf, End<'r>)> {
    let mut tree = Tree::<End<'r>>::default();
    for e in effects {
        let (Ok(path), Ok(path2)) = (journal::path(&e.path), journal::path(&e.path2)) else {
            continue;
        };
        let before = e.note.before.as_ref();
        let (first, second) = ((e.seq, false), (e.seq, true));
        let mut set = |path: &Path, last: Side, left: Option<Left<'r>>| {
            let end = tree.at(path);
            end.last = last;
            // The first effect on a name says what was there.
            end.older.get_or_insert(left != Some(Left::Made));
            if let Some(left) = left {
                end.left = left;
            }
        };
        match e.op.as_str() {
            "create" => set(&path, first, Some(Left::Made)),
            "delete" | "rmdir" => set(&path, first, Some(Left::Empty(before))),
            "rename" | "exchange" => {
                // Something that the command made is still that.
                let made = |tree: &mut Tree<End<'r>>, path: &Path| tree.at(path).left == Left::Made;
                let as_moved = |made: bool, before| match made {
                    true => Left::Made,
                    false => Left::Moved(before),
                };
                let exchange = e.op == "exchange";
                let (this, other) = (made(&mut tree, &path), made(&mut tree, &path2));
                let from = *tree.at(&path).older.get_or_insert(true);
                // A rename that replaces something has a deletion before it.
                let to = *tree.at(&path2).older.get_or_insert(exchange);
                tree.moved(&path, &path2, exchange);
                *tree.at(&path2) = End {
                    last: second,
                    left: as_moved(this, before),
                    older: Some(to),
                };
                *tree.at(&path) = End {
                    last: first,
                    left: if exchange {
                        as_moved(other, e.note.before2.as_ref())
                    } else {
                        Left::Empty(before)
                    },
                    older: Some(from),
                };
            }
            // Its content changed, or Saqta could not say what happened.
            _ => {
                for (path, last) in [(&path, first), (&path2, second)] {
                    if !path.as_os_str().is_empty() {
                        set(path, last, None);
                    }
                }
            }
        }
    }
    tree.into_marks()
}

/// The names that `effects`, a command's successful ones in order, had before
/// it ran, also those where nothing was yet: the folder around such a name
/// changes too. A name below a folder that the command made stays as it is.
pub fn before<'r>(effects: impl DoubleEndedIterator<Item = &'r Effect>) -> Vec<PathBuf> {
    let mut tree = Tree::<()>::default();
    for e in effects.rev() {
        let names = [&e.path, &e.path2].map(|name| journal::path(name).ok());
        let [Some(path), Some(path2)] = names else {
            continue;
        };
        if matches!(e.op.as_str(), "rename" | "exchange") {
            tree.moved(&path2, &path, e.op == "exchange");
        }
        for path in [&path, &path2] {
            if !path.as_os_str().is_empty() {
                tree.at(path);
            }
        }
    }
    tree.into_marks()
        .into_iter()
        .map(|(name, ())| name)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restore::random;
    use proptest::prelude::*;
    use std::collections::BTreeMap;

    fn numbered(effects: Vec<Effect>) -> Vec<Effect> {
        let mut effects = effects;
        // Only effects that a command can have: with names that can be read,
        // and two of them where a call takes two.
        effects.retain(|e| {
            let two = matches!(e.op.as_str(), "rename" | "exchange");
            let named = |name: &String| !name.is_empty() && journal::path(name).is_ok();
            named(&e.path) && (named(&e.path2) || !two)
        });
        for (at, e) in effects.iter_mut().enumerate() {
            if !matches!(e.op.as_str(), "rename" | "exchange") {
                e.path2.clear();
            }
            e.seq = at as u64 + 1;
            e.note.before = Some(random::state(at as u64));
            e.note.before2 = Some(random::state(at as u64 + 100));
        }
        effects
    }

    /// The plain definition of a rename: look at every name.
    fn plain_moved<T>(
        names: BTreeMap<PathBuf, T>,
        from: &Path,
        to: &Path,
        exchange: bool,
        land: impl Fn(Option<T>, Option<T>) -> T,
    ) -> BTreeMap<PathBuf, T> {
        if from.starts_with(to) || to.starts_with(from) {
            return names;
        }
        let under = |base: &Path, tail: &Path| base.components().chain(tail.components()).collect();
        let (mut stay, mut moved) = (BTreeMap::new(), BTreeMap::<PathBuf, T>::new());
        for (name, value) in names {
            if let Ok(tail) = name.strip_prefix(from) {
                moved.insert(under(to, tail), value);
            } else if exchange && let Ok(tail) = name.strip_prefix(to) {
                moved.insert(under(from, tail), value);
            } else {
                stay.insert(name, value);
            }
        }
        // A folder that came along without a mark of its own is there too.
        let folders: HashSet<PathBuf> = moved
            .keys()
            .flat_map(|name| name.ancestors().skip(1))
            .filter(|above| above.starts_with(to) || exchange && above.starts_with(from))
            .map(Path::to_path_buf)
            .collect();
        for folder in folders {
            if !moved.contains_key(&folder)
                && let Some(there) = stay.remove(&folder)
            {
                stay.insert(folder, land(Some(there), None));
            }
        }
        for (name, value) in moved {
            let there = stay.remove(&name);
            stay.insert(name, land(there, Some(value)));
        }
        stay
    }

    fn plain_ends(effects: &[Effect]) -> BTreeMap<PathBuf, End<'_>> {
        let mut names: BTreeMap<PathBuf, End<'_>> = BTreeMap::new();
        for e in effects {
            let path = journal::path(&e.path).unwrap();
            let before = e.note.before.as_ref();
            let known = names.get(&path).and_then(|end| end.older);
            let older = known.or(Some(e.op != "create"));
            let left = match e.op.as_str() {
                "create" => Left::Made,
                "delete" | "rmdir" => Left::Empty(before),
                "rename" | "exchange" => {
                    let path2 = journal::path(&e.path2).unwrap();
                    let exchange = e.op == "exchange";
                    let a = names.get(&path).map(|end| end.left);
                    let b = names.get(&path2).map(|end| end.left);
                    let known = names.get(&path2).and_then(|end| end.older);
                    let older = known.or(Some(exchange));
                    names = plain_moved(names, &path, &path2, exchange, |there, moved| {
                        match (there, moved) {
                            (Some(there), None) => End {
                                last: there.last,
                                left: Left::Unknown,
                                older: there.older,
                            },
                            (Some(there), Some(moved)) => End {
                                older: match (there.older, moved.older) {
                                    (Some(a), Some(b)) => Some(a || b),
                                    (a, b) => a.or(b),
                                },
                                ..moved
                            },
                            (None, Some(moved)) => moved,
                            (None, None) => unreachable!(),
                        }
                    });
                    let came = |left, before| match left {
                        Some(Left::Made) => Left::Made,
                        _ => Left::Moved(before),
                    };
                    names.insert(
                        path2,
                        End {
                            last: (e.seq, true),
                            left: came(a, before),
                            older,
                        },
                    );
                    if exchange {
                        came(b, e.note.before2.as_ref())
                    } else {
                        Left::Empty(before)
                    }
                }
                _ => names.get(&path).map_or(Left::Unknown, |end| end.left),
            };
            names.insert(
                path,
                End {
                    last: (e.seq, false),
                    left,
                    older,
                },
            );
        }
        names
    }

    fn plain_before(effects: &[Effect]) -> HashSet<PathBuf> {
        let mut names: BTreeMap<PathBuf, ()> = BTreeMap::new();
        for e in effects.iter().rev() {
            if matches!(e.op.as_str(), "rename" | "exchange") {
                let (to, from) = (
                    journal::path(&e.path).unwrap(),
                    journal::path(&e.path2).unwrap(),
                );
                names = plain_moved(names, &from, &to, e.op == "exchange", |_, _| ());
            }
            for name in [&e.path, &e.path2]
                .into_iter()
                .filter(|name| !name.is_empty())
            {
                names.insert(journal::path(name).unwrap(), ());
            }
        }
        names.into_keys().collect()
    }

    /// One step for each name and rename would be 400 million here.
    #[test]
    fn many_renames_of_many_names() {
        const MANY: u64 = 20_000;
        let root = random::effect_named("create", "/p/t", "");
        let mut effects = vec![root];
        for i in 0..MANY {
            effects.push(random::effect_named(
                "create",
                &format!("/p/t/d{}/f{i}", i / 100),
                "",
            ));
        }
        for i in 0..MANY {
            let names = ["/p/t", "/p/u"];
            let (from, to) = (names[i as usize % 2], names[(i as usize + 1) % 2]);
            effects.push(random::effect_named("rename", from, to));
        }
        effects.push(random::effect_named("rename", "/p/t", "/p/v"));
        for (at, e) in effects.iter_mut().enumerate() {
            e.seq = at as u64 + 1;
        }
        let started = std::time::Instant::now();
        let mut touched = Touched::default();
        for e in &effects {
            touched.add(e).unwrap();
        }
        assert!(touched.names().contains(Path::new("/p/v/d0/f0")));
        let ends: BTreeMap<_, _> = ends(&effects).into_iter().collect();
        assert_eq!(ends[Path::new("/p/v/d0/f0")].left, Left::Made);
        assert!(before(effects.iter()).len() > MANY as usize);
        assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(4096))]

        #[test]
        fn names_are_followed_like_by_looking_at_each(
            effects in proptest::collection::vec(random::effect(), 0..14),
            failed in proptest::collection::hash_set(1..15u64, 0..4),
        ) {
            let effects = numbered(effects);
            let applied: Vec<Effect> = effects
                .iter()
                .filter(|e| !failed.contains(&e.seq))
                .cloned()
                .collect();
            let ends: BTreeMap<_, _> = ends(&applied).into_iter().collect();
            prop_assert_eq!(&ends, &plain_ends(&applied));
            let found: HashSet<_> = before(applied.iter()).into_iter().collect();
            prop_assert_eq!(found, plain_before(&applied));

            // The journal follows the names too, before it knows all outcomes.
            // It may know more names, never fewer.
            let mut touched = Touched::default();
            for e in &effects {
                touched.add(e).unwrap();
                if failed.contains(&e.seq) {
                    touched.failed(e.seq);
                }
            }
            let names = touched.names();
            for name in ends.keys() {
                prop_assert!(names.contains(name), "{}", name.display());
            }
            for e in &effects {
                prop_assert!(names.contains(&journal::path(&e.path).unwrap()));
            }
        }
    }
}
