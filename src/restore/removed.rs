//! The names that commands renamed, exchanged or removed, found by name.
use super::*;
use std::ops::RangeBounds;

/// For each name, the commands that took something away from it. The caller
/// chooses how a command is marked: by its number, or by when it started.
#[derive(Default)]
pub(super) struct Removed(HashMap<PathBuf, BTreeSet<u64>>);

impl Removed {
    pub(super) fn add(&mut self, mark: u64, effects: &[Effect]) {
        for name in effects
            .iter()
            .filter(|e| matches!(e.op.as_str(), "rename" | "exchange" | "delete" | "rmdir"))
            .flat_map(|e| [&e.path, &e.path2])
            .filter(|name| !name.is_empty())
        {
            if let Ok(path) = journal::path(name) {
                self.0.entry(path).or_default().insert(mark);
            }
        }
    }
    /// Whether a command with a mark in `marks` took away `path` or a folder
    /// above it.
    pub(super) fn any(&self, path: &Path, marks: impl RangeBounds<u64> + Clone) -> bool {
        path.ancestors().any(|name| {
            self.0
                .get(name)
                .is_some_and(|found| found.range(marks.clone()).next().is_some())
        })
    }
    /// What the commands took away that started after `since`, each marked
    /// by when it started. What can't be read says nothing.
    pub(super) fn started_after(home: &Path, since: u64) -> Self {
        let mut removed = Self::default();
        let Ok(entries) = fs::read_dir(home.join("cmd")) else {
            return removed;
        };
        for folder in entries.flatten().map(|entry| entry.path()) {
            let started = journal::read_json_optional::<journal::Meta>(&folder.join("meta"))
                .ok()
                .flatten()
                .map(|meta| meta.start_ns);
            if let Some(started) = started.filter(|&at| at > since)
                && let Ok(effects) = journal::read_effects(&folder)
            {
                removed.add(started, &effects);
            }
        }
        removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// The plain definition: look at every effect of every command.
    fn plain(commands: &[Vec<Effect>], p: &Path, marks: std::ops::Range<u64>) -> bool {
        marks.into_iter().any(|id| {
            commands.get(id as usize).is_some_and(|effects| {
                effects.iter().any(|e| {
                    matches!(e.op.as_str(), "rename" | "exchange" | "delete" | "rmdir")
                        && [&e.path, &e.path2].into_iter().any(|name| {
                            !name.is_empty()
                                && journal::path(name).is_ok_and(|named| p.starts_with(named))
                        })
                })
            })
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(1024))]

        #[test]
        fn a_removed_name_is_found_like_in_every_effect(
            commands in proptest::collection::vec(
                proptest::collection::vec(names::tests::effect(), 0..4),
                0..5,
            ),
            path in names::tests::name(),
            from in 0..5u64,
            to in 0..6u64,
        ) {
            let mut removed = Removed::default();
            for (id, effects) in commands.iter().enumerate() {
                removed.add(id as u64, effects);
            }
            let path = journal::path(&path).unwrap();
            prop_assert_eq!(removed.any(&path, from..to.max(from)), plain(&commands, &path, from..to));
        }
    }
}
