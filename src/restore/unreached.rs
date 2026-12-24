//! What changed at the paths that a stopped automatic restore had not
//! reached yet.
use super::*;

/// The names of the effects after the one that is looked at.
#[derive(Default)]
struct Later {
    paths: BTreeSet<PathBuf>,
    /// There are names. One of them may be unreadable: it may be any name.
    any: bool,
    unreadable: bool,
}

impl Later {
    fn add(&mut self, name: &str) {
        self.any = true;
        match journal::path(name) {
            Ok(path) => {
                self.paths.insert(path);
            }
            Err(_) => self.unreadable = true,
        }
    }
    /// Whether one of them is at, above or below `name`.
    fn touch(&self, name: &str) -> bool {
        let Ok(path) = journal::path(name) else {
            return self.any;
        };
        // Paths compare by component: what is below a path comes right after
        // it.
        self.unreadable
            || path.ancestors().any(|above| self.paths.contains(above))
            || self
                .paths
                .range(path.clone()..)
                .next()
                .is_some_and(|next| next.starts_with(&path))
    }
}

/// For a resumed automatic restore: the names of effects not started yet
/// whose state no longer is what the command left. Only names that no later
/// effect touches, at, above or below them, are checked: reversing a later
/// effect may change the others legitimately, and the actions themselves
/// refuse to replace what they don't expect (`Undo::occupied`).
pub(super) fn changed(
    root: i32,
    r: &journal::Record,
    posts: &BTreeMap<String, Option<State>>,
    recovery: &Recovery,
) -> Vec<String> {
    let in_progress = (recovery.effect != 0 && recovery.completed_through != Some(recovery.effect))
        .then_some(recovery.effect);
    let mut applied: Vec<&Effect> = applied_effects(r).collect();
    applied.sort_by_key(|e| e.seq);
    let mut changed = BTreeSet::new();
    for (e, name) in untouched(&applied) {
        if recovery.completed_through.is_some_and(|done| e.seq >= done)
            || Some(e.seq) == in_progress
        {
            continue;
        }
        let Some(expected) = posts.get(name) else {
            continue;
        };
        let now = journal::path(name)
            .ok()
            .and_then(|p| current_unfollowed(root, &p).ok());
        if now.as_ref() != Some(expected) {
            changed.insert(name.clone());
        }
    }
    changed.into_iter().collect()
}

/// The names of `effects`, which are in order, that no later one touches.
/// The last come first.
fn untouched<'a>(effects: &[&'a Effect]) -> Vec<(&'a Effect, &'a String)> {
    let mut later = Later::default();
    let mut found = Vec::new();
    for &e in effects.iter().rev() {
        let names = || [&e.path, &e.path2].into_iter().filter(|n| !n.is_empty());
        found.extend(
            names()
                .filter(|name| !later.touch(name))
                .map(|name| (e, name)),
        );
        names().for_each(|name| later.add(name));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// The plain definition: each effect against each later one.
    fn plain(effects: &[&Effect]) -> BTreeSet<(u64, String)> {
        let related = |a: &str, b: &str| {
            let (Ok(a), Ok(b)) = (journal::path(a), journal::path(b)) else {
                return true;
            };
            a.starts_with(&b) || b.starts_with(&a)
        };
        let mut found = BTreeSet::new();
        for e in effects {
            for name in [&e.path, &e.path2].into_iter().filter(|n| !n.is_empty()) {
                let touched_later = effects.iter().any(|later| {
                    later.seq > e.seq
                        && [&later.path, &later.path2]
                            .into_iter()
                            .any(|other| !other.is_empty() && related(name, other))
                });
                if !touched_later {
                    found.insert((e.seq, name.clone()));
                }
            }
        }
        found
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2048))]

        #[test]
        fn untouched_names_are_found_like_by_comparing_all_effects(
            mut effects in proptest::collection::vec(names::tests::effect(), 0..12),
        ) {
            for (i, e) in effects.iter_mut().enumerate() {
                e.seq = i as u64 + 1;
            }
            let effects: Vec<_> = effects.iter().collect();
            let found: BTreeSet<_> = untouched(&effects)
                .into_iter()
                .map(|(e, name)| (e.seq, name.clone()))
                .collect();
            prop_assert_eq!(found, plain(&effects));
        }
    }
}
