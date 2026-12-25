//! Database sets in an assessment (decision 0065): which of the changed
//! files belong to a database, which changes are no loss on their own, and
//! which databases a hold couldn't put back whole.
use super::{Change, Ends};
use crate::{
    database,
    journal::{self, PostStates, Record},
    lookup::ByName,
};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

/// A database that a rule named and that stays as the command left it.
pub struct Left {
    pub base: PathBuf,
    /// The files of it that a rule named.
    pub names: BTreeSet<PathBuf>,
    pub why: Why,
}

pub enum Why {
    /// Another program has the database open.
    Open,
    /// Saqta can't put back every file of it. The reason, for `saqta show`.
    Incomplete(String),
}

/// Why an automatic restore leaves a path as it is (decision 0066).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Skip {
    /// Something else changed the path after the command.
    Changed,
    /// The kept version changed since, through a name outside the store.
    Kept,
    /// Saqta could not read what the command left at the path.
    Unknown,
    /// A database that the program that had it open emptied since.
    Emptied,
    /// A database that the program that had it open cut short since.
    Shrunk,
    /// The kept version is gone from the store, or is not the file that
    /// the record describes (decision 0067).
    Lost,
}

impl Skip {
    /// The reason in a few words, after the names of the paths.
    pub fn words(self) -> &'static str {
        match self {
            Self::Changed => "changed after the command",
            Self::Kept => "the kept version changed since the command",
            Self::Unknown => "the state after the command is unknown",
            Self::Emptied => "the program that had it open emptied it",
            Self::Shrunk => "the program that had it open cut it short",
            Self::Lost => "the kept version is gone or is another file",
        }
    }

    /// Whether Saqta's kept version itself is no use any more. Then no
    /// command puts the old version back at the path.
    pub fn nothing_to_put_back(self) -> bool {
        matches!(self, Self::Emptied | Self::Shrunk | Self::Lost)
    }
}

/// A path that an automatic restore left as it is (decision 0066).
#[derive(Clone, Copy, Debug)]
pub struct Skipped {
    pub why: Skip,
    /// A rule named the path.
    pub named: bool,
    /// The reason is another path's, which this one belongs to.
    pub tied: bool,
}

/// A file was at `path` before the command, as one of the `changed` paths,
/// or one is there now.
fn file(path: &Path, changed: &HashSet<&Path>, ends: &Ends<'_>) -> bool {
    changed.contains(path)
        || ends
            .state(path)
            .is_ok_and(|s| s.is_some_and(|s| s.mode & libc::S_IFMT == libc::S_IFREG))
}

/// Drop the changes that lose nothing on their own: a database's -shm, and
/// an empty companion that was deleted. No rule and no notice counts them.
pub(super) fn drop_no_loss(changes: &mut Vec<Change<'_>>, ends: &Ends<'_>) {
    let changed: HashSet<&Path> = changes.iter().map(|c| c.path.as_path()).collect();
    let spared: Vec<bool> = changes
        .iter()
        .map(|c| {
            let empty = c.effect.replaced().1.is_some_and(|before| before.size == 0);
            database::no_loss(&c.path, empty, c.removed, |base| file(base, &changed, ends))
        })
        .collect();
    let mut spared = spared.into_iter();
    changes.retain(|_| spared.next() != Some(true));
}

/// The databases that `names` belong to. A companion's name counts beside a
/// file of the database's name. A file is a database when it has a
/// companion, starts like one or is named like one.
pub(super) fn named(
    names: &BTreeSet<PathBuf>,
    changes: &[Change<'_>],
    ends: &Ends<'_>,
    effects: &ByName<'_>,
) -> BTreeSet<PathBuf> {
    let changed: HashSet<&Path> = changes.iter().map(|c| c.path.as_path()).collect();
    let mut kept: HashMap<&Path, Vec<&Path>> = HashMap::new();
    for c in changes.iter().filter(|c| c.kept) {
        let versions = kept.entry(&c.path).or_default();
        versions.push(&c.retained);
    }
    let touched = |path: &Path| {
        let name = journal::display(path);
        effects.any_of(&[name]).next().is_some()
    };
    let database = |path: &Path| {
        database::named_like_one(path)
            || database::members(path)[1..]
                .iter()
                .any(|beside| touched(beside) || ends.state(beside).is_ok_and(|s| s.is_some()))
            || database::starts_like_one(path)
            || kept
                .get(path)
                .is_some_and(|versions| versions.iter().any(|kept| database::starts_like_one(kept)))
    };
    names
        .iter()
        .filter_map(|name| match database::base(name) {
            Some((base, _)) if file(&base, &changed, ends) => Some(base),
            _ => database(name).then(|| name.clone()),
        })
        .collect()
}

/// Why a hold can't return every file of the database `base` to its state
/// before the command, if it can't. `since` is the last effect that an
/// earlier assessment covered.
pub(super) fn incomplete(
    base: &Path,
    record: &Record,
    effects: &ByName<'_>,
    posts: &PostStates,
    quarantine: &Path,
    since: u64,
) -> Option<String> {
    let names = database::members(base).map(|p| journal::display(&p));
    if let Some((name, reason)) = names
        .iter()
        .find_map(|name| Some((name, posts.unknown.get(name)?)))
    {
        return Some(format!(
            "what the command left at {name} is unknown ({reason})"
        ));
    }
    for e in effects.any_of(&names).filter(|e| e.seq > since) {
        let outcome = record.outcomes.get(&e.seq);
        if matches!(e.op.as_str(), "blocked" | "expired") || outcome == Some(&false) {
            continue;
        }
        if e.op == "not protected" {
            return Some(format!("Saqta has no kept version of {}", e.replaced().0));
        }
        if outcome.is_none() {
            return Some(format!(
                "Saqta can't tell whether a change to {} happened",
                e.path
            ));
        }
        if !e.quarantine.is_empty() && fs::symlink_metadata(quarantine.join(&e.quarantine)).is_err()
        {
            return Some(format!("the kept version of {} is gone", e.path));
        }
        if e.fault.is_some() {
            return Some(format!(
                "the kept version of {} is not the file that the command removed",
                e.path
            ));
        }
    }
    None
}
