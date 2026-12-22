//! The paths an automatic restore leaves as they are, so that one of them
//! never costs the others (decision 0066), and the files of a database that
//! a restore would have to change (decision 0065).
use super::*;
use crate::{journal::PostStates, restore::kept};

/// What a restore can't put back safely among the effects it selected.
#[derive(Default)]
pub(super) struct Found {
    /// The paths, each with the reason.
    pub(super) roots: BTreeMap<String, Skip>,
    /// The command removed a folder, and one is there again. Nothing needs
    /// to be done for it, and it is no reason to leave out what was in it.
    pub(super) made_again: BTreeSet<u64>,
}

/// Compare what the selected `effects` need with the disk: the state the
/// command left at each name, and each kept version.
pub(super) fn troubles(
    record: &Record,
    quarantine: &Path,
    effects: &BTreeSet<u64>,
    posts: &Posts,
    observed: &PostStates,
) -> Result<Found> {
    let mut found = Found::default();
    let selected = || record.effects.iter().filter(|e| effects.contains(&e.seq));
    for (name, state) in posts {
        if observed.unknown.contains_key(name) {
            // What the command left here is unknown, so the hold can't tell
            // the command's result from a later change (decision 0050).
            found.roots.insert(name.clone(), Skip::Unknown);
        } else if let Some(left) = observed.known.get(name)
            && left != state
        {
            let naming: Vec<&Effect> = selected()
                .filter(|e| e.path == *name || e.path2 == *name)
                .collect();
            let again = left.is_none()
                && state.as_ref().is_some_and(State::directory)
                && naming.iter().all(|e| e.op == "rmdir");
            if again {
                found.made_again.extend(naming.iter().map(|e| e.seq));
            } else {
                found.roots.insert(name.clone(), Skip::Changed);
            }
        }
    }
    for e in selected().filter(|e| !e.quarantine.is_empty() && e.op != "expired") {
        match kept::now(quarantine, e, &record.effects)? {
            kept::Kept::Same | kept::Kept::Live => {}
            other => {
                found.roots.entry(e.path.clone()).or_insert(unfit(other));
            }
        }
    }
    Ok(found)
}

/// Why a restore leaves out a path whose kept version can't go back.
pub(super) fn unfit(kept: kept::Kept) -> Skip {
    match kept {
        kept::Kept::Emptied => Skip::Emptied,
        kept::Kept::Shrunk => Skip::Shrunk,
        kept::Kept::Other | kept::Kept::Missing => Skip::Lost,
        _ => Skip::Kept,
    }
}

/// Why nothing is left to put back: the first of the `roots`, in the words
/// that a restore that could not start has always used.
pub(super) fn reason(roots: &BTreeMap<String, Skip>, observed: &PostStates) -> String {
    let Some((name, why)) = roots.iter().next() else {
        return String::new();
    };
    match why {
        Skip::Changed => format!("changed after command: {name}"),
        Skip::Kept => format!("pre-image changed for {name}; nothing restored"),
        Skip::Emptied => format!("the program that had {name} open emptied it; nothing restored"),
        Skip::Shrunk => {
            format!("the program that had {name} open cut it short; nothing restored")
        }
        Skip::Lost => {
            format!("the kept version of {name} is gone or is another file; nothing restored")
        }
        Skip::Unknown => format!(
            "post-state unknown for {name}: {}",
            observed.unknown.get(name).map_or("", String::as_str)
        ),
    }
}

/// The effects that stay unreversed, and every path that stays as it is.
pub(super) struct Tied {
    pub(super) effects: BTreeSet<u64>,
    pub(super) names: BTreeMap<PathBuf, Skip>,
    /// The paths among `names` that have the reason themselves.
    pub(super) roots: BTreeSet<PathBuf>,
}

/// What belongs to the `roots` among the `selected` effects: the effects
/// that name the same path, the other names of the same file (decision
/// 0048), the paths that the command's renames and exchanges tie to them,
/// the other files of the same database, and everything below a folder that
/// can't be restored. An effect whose reversal would move or remove a folder
/// with such a path in it stays too: newer content is never moved. `ruled`
/// are the names of the rules: a file that the command moved is named by
/// its first name (decision 0064), which no effect may name.
pub(super) fn tied(
    record: &Record,
    selected: &BTreeSet<u64>,
    roots: &BTreeMap<String, Skip>,
    sets: &BTreeSet<PathBuf>,
    ruled: &BTreeSet<PathBuf>,
) -> Result<Tied> {
    let mut names = BTreeMap::new();
    for (name, why) in roots {
        names.insert(journal::path(name)?, *why);
    }
    let mut out = BTreeSet::new();
    let roots: BTreeSet<PathBuf> = names.keys().cloned().collect();
    if names.is_empty() {
        return Ok(Tied {
            effects: out,
            names,
            roots,
        });
    }
    let effects = record
        .effects
        .iter()
        .filter(|e| selected.contains(&e.seq))
        .map(|e| {
            Ok((
                e,
                journal::path(&e.path)?,
                (!e.path2.is_empty())
                    .then(|| journal::path(&e.path2))
                    .transpose()?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    // Folders that don't go back: nothing below them can.
    let mut folders: BTreeSet<PathBuf> = BTreeSet::new();
    // The files that stay as they are, by identity.
    let mut files: Vec<(State, Skip)> = Vec::new();
    loop {
        let size = (out.len(), names.len());
        for base in sets {
            let members = database::members(base);
            if let Some(why) = members.iter().find_map(|m| names.get(m).copied()) {
                for member in members {
                    names.entry(member).or_insert(why);
                }
            }
        }
        for name in ruled {
            let folder = name.ancestors().skip(1).find(|a| folders.contains(*a));
            if let Some(why) = folder.and_then(|a| names.get(a).copied()) {
                names.entry(name.clone()).or_insert(why);
            }
        }
        for (e, first, second) in &effects {
            if out.contains(&e.seq) {
                continue;
            }
            let own = || [Some(first), second.as_ref()].into_iter().flatten();
            let by_name = own().find_map(|p| {
                let below = || {
                    p.ancestors()
                        .skip(1)
                        .find(|a| folders.contains(*a))
                        .and_then(|a| names.get(a).copied())
                };
                let inside = || {
                    names
                        .range::<PathBuf, _>(p..)
                        .find(|(name, _)| *name != p)
                        .filter(|(name, _)| e.op != "rmdir" && name.starts_with(p))
                        .map(|(_, why)| *why)
                };
                names.get(p).copied().or_else(below).or_else(inside)
            });
            let by_file = || {
                [e.note.before.as_ref(), e.note.before2.as_ref()]
                    .into_iter()
                    .flatten()
                    .find_map(|state| {
                        files
                            .iter()
                            .find(|(file, _)| file.same_inode(state))
                            .map(|(_, why)| *why)
                    })
            };
            let Some(why) = by_name.or_else(by_file) else {
                continue;
            };
            out.insert(e.seq);
            let folder = [e.note.before.as_ref(), e.note.before2.as_ref()]
                .into_iter()
                .flatten()
                .any(State::directory);
            for p in own() {
                names.entry(p.clone()).or_insert(why);
                if e.op == "rmdir" || (folder && matches!(e.op.as_str(), "rename" | "exchange")) {
                    folders.insert(p.clone());
                }
            }
            for (p, state) in [
                (Some(first), e.note.before.as_ref()),
                (second.as_ref(), e.note.before2.as_ref()),
            ] {
                match (p, state) {
                    (Some(p), Some(state)) if state.directory() => {
                        folders.insert(p.clone());
                    }
                    (_, Some(state)) => files.push((state.clone(), why)),
                    _ => {}
                }
            }
        }
        if size == (out.len(), names.len()) {
            break;
        }
    }
    Ok(Tied {
        effects: out,
        names,
        roots,
    })
}

/// The folders that the command removed, that are there again, and that
/// have a path in them which stays as it is. Nothing needs to be done for
/// such a folder, so its effect is no part of the hold. The hold then
/// neither copies the folder as the agent's version nor looks at what else
/// is in it.
pub(super) fn folders_in_place(
    record: &Record,
    effects: &BTreeSet<u64>,
    posts: &Posts,
    left: &BTreeMap<PathBuf, Skip>,
) -> Result<BTreeSet<u64>> {
    let selected = || record.effects.iter().filter(|e| effects.contains(&e.seq));
    let mut in_place = BTreeSet::new();
    for e in selected().filter(|e| e.op == "rmdir") {
        let there = posts
            .get(&e.path)
            .is_some_and(|state| state.as_ref().is_some_and(State::directory));
        let folder = journal::path(&e.path)?;
        let holds_one = left
            .range::<PathBuf, _>(&folder..)
            .find(|(name, _)| **name != folder)
            .is_some_and(|(name, _)| name.starts_with(&folder));
        let only_removed = selected()
            .filter(|other| other.path == e.path || other.path2 == e.path)
            .all(|other| other.op == "rmdir");
        if there && holds_one && only_removed {
            in_place.insert(e.seq);
        }
    }
    Ok(in_place)
}

/// The files that putting back the database `base` would write into,
/// replace or remove (decision 0065): what stands now at a name that the
/// command changed, and a kept file that the command also wrote into, whose
/// old content would go back in place. A kept file that only gets its name
/// back is none: linking it writes into no file.
pub(super) fn touched(j: &Journal, record: &Record, base: &Path) -> BTreeSet<database::File> {
    let members = database::members(base);
    let names = members.each_ref().map(|member| journal::display(member));
    let effects: Vec<&Effect> = record
        .effects
        .iter()
        .filter(|e| names.contains(&e.path) || names.contains(&e.path2))
        .filter(|e| record.outcomes.get(&e.seq) != Some(&false) && e.op != "blocked")
        .collect();
    let file = |path: &Path| {
        fs::symlink_metadata(path)
            .ok()
            .filter(|file| file.is_file())
            .map(|file| (file.dev(), file.ino()))
    };
    let named = |name: &String| effects.iter().any(|e| e.path == *name || e.path2 == *name);
    let mut files: BTreeSet<database::File> = members
        .iter()
        .zip(&names)
        .filter(|(_, name)| named(name))
        .filter_map(|(member, _)| file(member))
        .collect();
    let written: BTreeSet<database::File> = effects
        .iter()
        .filter(|e| matches!(e.op.as_str(), "modify" | "size"))
        .filter_map(|e| e.note.before.as_ref().map(|state| (state.dev, state.ino)))
        .collect();
    files.extend(
        effects
            .iter()
            .filter(|e| !e.quarantine.is_empty())
            .filter_map(|e| file(&j.quarantine.join(&e.quarantine)))
            .filter(|kept| written.contains(kept)),
    );
    files
}

/// For a release: whether the change at `name` since the restore is one
/// that a running program makes to a file the hold put back, and not newer
/// work at the name (decision 0066). `sealed` is what the restore left at
/// each name, and `now` reads what is there.
///
/// A file counts when the hold put it back by its own hard link, it is
/// still that file, and it is a database or was already changing when it
/// went back. Only identity can say so: its size and time move all the
/// time. A database's -wal, -shm and -journal count with their database:
/// SQLite makes and removes them as it likes.
pub(super) fn moved_on(
    record: &Record,
    effects: &BTreeSet<u64>,
    sealed: &Posts,
    name: &str,
    now: &dyn Fn(&str) -> io::Result<Option<State>>,
) -> Result<bool> {
    let path = journal::path(name)?;
    if let Some((base, _)) = database::base(&path) {
        let base = journal::display(&base);
        if let Some(state) = sealed.get(&base) {
            return Ok(now(&base)? == *state || same_file(record, effects, sealed, &base, now)?);
        }
    }
    same_file(record, effects, sealed, name, now)
}

fn same_file(
    record: &Record,
    effects: &BTreeSet<u64>,
    sealed: &Posts,
    name: &str,
    now: &dyn Fn(&str) -> io::Result<Option<State>>,
) -> Result<bool> {
    let (Some(Some(left)), Some(current)) = (sealed.get(name), now(name)?) else {
        return Ok(false);
    };
    let regular = |state: &State| state.mode & libc::S_IFMT == libc::S_IFREG;
    if !regular(left) || current.mode != left.mode || !current.same_inode(left) {
        return Ok(false);
    }
    // The state that the command recorded when it deleted the file, when
    // the hold put that very file back.
    let before = record
        .effects
        .iter()
        .filter(|e| effects.contains(&e.seq) && e.path == name)
        .filter(|e| e.op == "delete" && e.note.kept == "hard link")
        .filter_map(|e| e.note.before.as_ref())
        .find(|before| before.same_inode(left));
    let Some(before) = before else {
        return Ok(false);
    };
    let path = journal::path(name)?;
    let database = database::named_like_one(&path)
        || database::starts_like_one(&path)
        || database::members(&path)[1..]
            .iter()
            .any(|member| sealed.contains_key(&journal::display(member)));
    Ok(database || before != left)
}
