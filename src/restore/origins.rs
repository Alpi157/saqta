//! What a command's effects say about files and names that earlier undos
//! remember: found by file and by name.
use super::{names::Inode, *};

/// The versions of one file that effects recorded.
#[derive(Default)]
struct Recorded {
    /// The distinct identities. A file has one, unless its number was used
    /// again during the command.
    known: Vec<sys::Incarnation>,
    /// One was recorded without an identity.
    unknown: bool,
}

pub(super) struct Touched {
    /// The files changed in place.
    changed: HashMap<Inode, Recorded>,
    /// The files that some effect recorded without an identity.
    unknown: HashSet<Inode>,
    names: HashSet<PathBuf>,
}

impl Touched {
    pub(super) fn new(effects: &[Effect]) -> Self {
        let mut touched = Self {
            changed: HashMap::new(),
            unknown: HashSet::new(),
            names: effects
                .iter()
                .flat_map(|e| [&e.path, &e.path2])
                .filter(|name| !name.is_empty())
                .filter_map(|name| journal::path(name).ok())
                .collect(),
        };
        for e in effects {
            let Some(before) = &e.note.before else {
                continue;
            };
            let file = names::inode(before);
            let known = before.incarnation.available();
            if !known {
                touched.unknown.insert(file);
            }
            if matches!(e.op.as_str(), "modify" | "size") {
                let recorded = touched.changed.entry(file).or_default();
                recorded.unknown |= !known;
                if known && !recorded.known.contains(&before.incarnation) {
                    recorded.known.push(before.incarnation);
                }
            }
        }
        touched
    }
    /// Whether the command changed this file in place, or may have: an
    /// identity that is missing rules nothing out.
    pub(super) fn changed(&self, file: &State) -> bool {
        self.changed.get(&names::inode(file)).is_some_and(|seen| {
            seen.unknown || !file.incarnation.available() || seen.known.contains(&file.incarnation)
        })
    }
    /// Whether an effect recorded a file with this number but no identity.
    pub(super) fn unknown(&self, file: &State) -> bool {
        self.unknown.contains(&names::inode(file))
    }
    /// Whether an effect names `path` or a folder above it.
    pub(super) fn names(&self, path: &Path) -> bool {
        path.ancestors().any(|name| self.names.contains(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn file() -> impl Strategy<Value = State> {
        (0..4u64, prop::option::of(0..3u32), any::<bool>()).prop_map(|(ino, generation, bad)| {
            let mut state = names::tests::state(ino);
            state.incarnation.generation = generation;
            state.incarnation.unverified = bad && generation == Some(2);
            state
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(1024))]

        #[test]
        fn a_file_and_a_name_are_found_like_in_every_effect(
            effects in proptest::collection::vec(
                (names::tests::effect(), prop::option::of(file())),
                0..8,
            ),
            file in file(),
            path in names::tests::name(),
        ) {
            let effects: Vec<Effect> = effects
                .into_iter()
                .map(|(mut e, before)| {
                    e.note.before = before;
                    e
                })
                .collect();
            let touched = Touched::new(&effects);
            let path = journal::path(&path).unwrap();
            // The plain definitions: go through every effect.
            let same = |a: &State| a.dev == file.dev && a.ino == file.ino;
            let changed = effects
                .iter()
                .filter(|e| matches!(e.op.as_str(), "modify" | "size"))
                .filter_map(|e| e.note.before.as_ref())
                .any(|before| {
                    same(before)
                        && (!before.incarnation.available()
                            || !file.incarnation.available()
                            || before.same_inode(&file))
                });
            let unknown = effects
                .iter()
                .filter_map(|e| e.note.before.as_ref())
                .any(|before| same(before) && !before.incarnation.available());
            let named = effects
                .iter()
                .flat_map(|e| [&e.path, &e.path2])
                .filter(|name| !name.is_empty())
                .any(|name| journal::path(name).is_ok_and(|named| path.starts_with(named)));
            prop_assert_eq!(touched.changed(&file), changed);
            prop_assert_eq!(touched.unknown(&file), unknown);
            prop_assert_eq!(touched.names(&path), named);
        }
    }
}
