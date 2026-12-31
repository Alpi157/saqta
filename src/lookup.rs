//! Lookups in place of a loop over all effects for each file: by name, and
//! by the file itself. Each gives what the loop gave, in the same order.
use crate::journal::{Effect, State};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
};

/// The effects by each path that they name.
pub struct ByName<'r>(HashMap<&'r str, Vec<(usize, &'r Effect)>>);

impl<'r> ByName<'r> {
    pub fn new(effects: impl IntoIterator<Item = &'r Effect>) -> Self {
        let mut names: HashMap<_, Vec<_>> = HashMap::new();
        for (at, e) in effects.into_iter().enumerate() {
            names.entry(e.path.as_str()).or_default().push((at, e));
            if !e.path2.is_empty() && e.path2 != e.path {
                names.entry(e.path2.as_str()).or_default().push((at, e));
            }
        }
        Self(names)
    }
    /// The effects that name one of `names`, in their order, each once.
    pub fn any_of(&self, names: &[String]) -> impl Iterator<Item = &'r Effect> + use<'r> {
        let found: BTreeMap<usize, &'r Effect> = names
            .iter()
            .filter_map(|name| self.0.get(name.as_str()))
            .flatten()
            .copied()
            .collect();
        found.into_values()
    }
}

/// Files by their identity, each with a value.
pub struct Files<T>(HashMap<(u64, u64), Vec<(State, T)>>);

impl<T> Default for Files<T> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<T> Files<T> {
    pub fn add(&mut self, file: State, value: T) {
        let found = self.0.entry((file.dev, file.ino)).or_default();
        found.push((file, value));
    }
    /// The inode numbers alone, for a first look at a folder's entries.
    pub fn numbers(&self) -> HashSet<u64> {
        self.0.keys().map(|(_, ino)| *ino).collect()
    }
    /// The value of the first one added that is the same file as `state`.
    pub fn find(&self, state: &State) -> Option<&T> {
        self.0
            .get(&(state.dev, state.ino))?
            .iter()
            .find(|(file, _)| file.same_inode(state))
            .map(|(_, value)| value)
    }
}

/// Names that follow the renames, each with how often it is there. Paths
/// compare by component, so a folder and all below it are one range.
pub struct Moving(BTreeMap<PathBuf, usize>);

impl Moving {
    pub fn new(names: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut moving = Self(BTreeMap::new());
        for name in names {
            moving.add(name, 1);
        }
        moving
    }
    fn add(&mut self, name: PathBuf, times: usize) {
        *self.0.entry(name).or_default() += times;
    }
    /// Take `name` out once. False when it isn't there.
    pub fn take(&mut self, name: &Path) -> bool {
        match self.0.get_mut(name) {
            Some(1) => self.0.remove(name).is_some(),
            Some(times) => {
                *times -= 1;
                true
            }
            None => false,
        }
    }
    /// `from` is renamed to `to`, or exchanged with it.
    pub fn rename(&mut self, from: &Path, to: &Path, exchange: bool) {
        let moved = self.take_below(from);
        let back = if exchange {
            self.take_below(to)
        } else {
            Vec::new()
        };
        for (names, old, new) in [(moved, from, to), (back, to, from)] {
            for (name, times) in names {
                if let Ok(tail) = name.strip_prefix(old) {
                    self.add(new.join(tail), times);
                }
            }
        }
    }
    fn take_below(&mut self, folder: &Path) -> Vec<(PathBuf, usize)> {
        let names: Vec<PathBuf> = self
            .0
            .range(folder.to_owned()..)
            .map(|(name, _)| name)
            .take_while(|name| name.starts_with(folder))
            .cloned()
            .collect();
        names
            .into_iter()
            .filter_map(|name| self.0.remove_entry(&name))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restore::random::{effect, name, state};
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn effects_by_name_are_those_that_a_loop_finds(
            mut effects in prop::collection::vec(effect(), 0..20),
            asked in prop::collection::vec(name(), 0..5),
        ) {
            for (seq, e) in effects.iter_mut().enumerate() {
                e.seq = seq as u64;
            }
            let plain: Vec<u64> = effects
                .iter()
                .filter(|e| asked.contains(&e.path) || asked.contains(&e.path2))
                .map(|e| e.seq)
                .collect();
            let found: Vec<u64> = ByName::new(&effects).any_of(&asked).map(|e| e.seq).collect();
            prop_assert_eq!(found, plain);
        }

        #[test]
        fn a_file_is_the_first_that_a_loop_finds(
            added in prop::collection::vec((0..6u64, 0..3u32), 0..20),
            asked in (0..6u64, 0..3u32),
        ) {
            // The number of an inode can be used again, for another file.
            let file = |(ino, generation): (u64, u32)| {
                let mut state = state(ino);
                state.incarnation.birth = (generation > 0).then_some((1, generation));
                state
            };
            let mut files = Files::default();
            for (i, id) in added.iter().enumerate() {
                files.add(file(*id), i);
            }
            let asked = file(asked);
            let plain = added.iter().position(|id| file(*id).same_inode(&asked));
            prop_assert_eq!(files.find(&asked).copied(), plain);
        }

        #[test]
        fn names_move_as_in_a_loop(
            start in prop::collection::btree_set(name(), 0..8),
            steps in prop::collection::vec((0..3u8, name(), name()), 0..12),
        ) {
            let mut moving = Moving::new(start.iter().map(PathBuf::from));
            let mut plain: Vec<PathBuf> = start.iter().map(PathBuf::from).collect();
            for (op, a, b) in steps {
                let (a, b) = (Path::new(&a), Path::new(&b));
                if op == 0 {
                    let at = plain.iter().position(|name| name == a);
                    if let Some(at) = at {
                        plain.swap_remove(at);
                    }
                    prop_assert_eq!(moving.take(a), at.is_some());
                } else if !a.starts_with(b) && !b.starts_with(a) {
                    let exchange = op == 1;
                    moving.rename(a, b, exchange);
                    for name in &mut plain {
                        if let Ok(tail) = name.strip_prefix(a) {
                            *name = b.join(tail);
                        } else if exchange && let Ok(tail) = name.strip_prefix(b) {
                            *name = a.join(tail);
                        }
                    }
                }
            }
            plain.sort();
            let found: Vec<PathBuf> = moving
                .0
                .into_iter()
                .flat_map(|(name, times)| std::iter::repeat_n(name, times))
                .collect();
            prop_assert_eq!(found, plain);
        }
    }
}
