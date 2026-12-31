//! Folders that a command removed and made again (decision 0069).
//!
//! Such a folder stands when the command is over, and it can hold files of
//! the command and of other programs. A hold leaves it where it is, puts its
//! own files into it and gives it its old permissions. A later undo of the
//! command leaves it there too: the hold's files are in it.
use super::*;
use crate::journal::PostStates;

/// A folder that stands and that a hold puts something into.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Folder {
    /// Its permission bits when the command first removed it.
    pub(super) mode: u32,
    /// The command's effects on the folder itself. None of them is reversed.
    pub(super) effects: BTreeSet<u64>,
    /// The bits it has instead, when Saqta may not change them: the folder
    /// belongs to another user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) refused: Option<u32>,
}

/// The folders that the command removed, and did nothing else to than make
/// and remove them again. A folder above one that the command moved, or put
/// something else in place of, counts as something else done to it: then
/// the folder that stands at the name is not simply the command's new one.
/// Of these only the ones that `selected` effects name.
pub(super) fn removed(
    record: &Record,
    selected: &BTreeSet<u64>,
) -> Result<BTreeMap<PathBuf, Folder>> {
    // None for a path to which something else happened.
    let mut found: BTreeMap<PathBuf, Option<(Folder, bool)>> = BTreeMap::new();
    let effects = record.effects.iter().filter(|e| {
        // An effect with an unknown outcome is one that an undo reverses.
        record.outcomes.get(&e.seq) != Some(&false)
            && !matches!(e.op.as_str(), "blocked" | "expired")
            && !e.note.lookup_failed
    });
    for e in effects {
        let path = journal::path(&e.path)?;
        if !e.path2.is_empty() {
            found.insert(journal::path(&e.path2)?, None);
            found.insert(path, None);
            continue;
        }
        let before = e.note.before.as_ref().filter(|state| state.directory());
        match (found.get_mut(&path), e.op.as_str(), before) {
            (None, "rmdir", Some(before)) => {
                let folder = Folder {
                    mode: before.mode & 0o7777,
                    effects: BTreeSet::from([e.seq]),
                    refused: None,
                };
                found.insert(path, Some((folder, false)));
            }
            (Some(Some((folder, there))), "rmdir", Some(_)) if *there => {
                folder.effects.insert(e.seq);
                *there = false;
            }
            (Some(Some((folder, there))), "create", _) if !*there => {
                folder.effects.insert(e.seq);
                *there = true;
            }
            _ => {
                found.insert(path, None);
            }
        }
    }
    Ok(found
        .iter()
        .filter(|(path, _)| {
            path.ancestors()
                .skip(1)
                .all(|above| !matches!(found.get(above), Some(None)))
        })
        .filter_map(|(path, entry)| Some((path.clone(), entry.as_ref()?.0.clone())))
        .filter(|(_, folder)| !folder.effects.is_disjoint(selected))
        .collect())
}

/// Those of the `removed` folders that stand now: the command made them
/// again, or another program did after the command.
pub(super) fn standing(
    root: i32,
    removed: &BTreeMap<PathBuf, Folder>,
    observed: &PostStates,
) -> Result<BTreeMap<PathBuf, Folder>> {
    let mut standing = BTreeMap::new();
    for (path, folder) in removed {
        // The command left a folder here, or nothing.
        let left = observed.known.get(&journal::display(path));
        if left.is_some_and(|state| state.as_ref().is_none_or(State::directory))
            && restore::current_unfollowed(root, path)?.is_some_and(|now| now.directory())
        {
            standing.insert(path.clone(), folder.clone());
        }
    }
    Ok(standing)
}

/// The folders that the command removed and made again and that a hold doesn't
/// take away, whatever it takes back: they stand, or the command itself
/// removed them last.
pub(super) fn staying(
    root: i32,
    record: &Record,
    observed: &PostStates,
) -> Result<BTreeSet<PathBuf>> {
    let every = record.effects.iter().map(|e| e.seq).collect();
    let again = removed(record, &every)?;
    let standing = standing(root, &again, observed)?;
    let gone = |path: &Path| observed.known.get(&journal::display(path)) == Some(&None);
    Ok(again
        .into_keys()
        .filter(|path| standing.contains_key(path) || gone(path))
        .collect())
}

/// Whether one of `names` lies below `folder`.
pub(super) fn holds_one(folder: &Path, names: &BTreeSet<PathBuf>) -> bool {
    names
        .range::<Path, _>((
            std::ops::Bound::Excluded(folder),
            std::ops::Bound::Unbounded,
        ))
        .next()
        .is_some_and(|name| name.starts_with(folder))
}

impl Hold {
    /// The folders with the bits that the hold gives them.
    pub(super) fn permissions(&self) -> restore::folders::Folders {
        self.folders
            .iter()
            .map(|(name, folder)| (name.clone(), folder.mode))
            .collect()
    }
}

/// The folders that the command removed and that it made again last, each with
/// its state from before.
pub(super) fn made_again(record: &Record) -> BTreeMap<String, State> {
    let mut found: BTreeMap<&str, (&State, bool)> = BTreeMap::new();
    for e in &record.effects {
        if record.outcomes.get(&e.seq) == Some(&false) || e.op == "blocked" {
            continue;
        }
        if e.op == "rmdir"
            && let Some(before) = &e.note.before
        {
            found.entry(&e.path).or_insert((before, false)).1 = false;
        } else if e.op == "create"
            && let Some((_, there)) = found.get_mut(e.path.as_str())
        {
            *there = true;
        }
    }
    found
        .into_iter()
        .filter(|(_, (_, there))| *there)
        .map(|(name, (before, _))| (name.to_owned(), before.clone()))
        .collect()
}

impl Hold {
    /// A folder that the command made `again` and that the hold leaves
    /// standing stands for the one from before (decision 0074). One that
    /// another program made since does not. Without this note a later undo
    /// refuses, so a failure never stops the hold.
    pub(super) fn note_standing(&self, home: &Path, id: u64, again: &BTreeMap<String, State>) {
        let folder = home.join("cmd").join(id.to_string());
        let note = || -> Result<()> {
            let names: Vec<&String> = self
                .folders
                .keys()
                .filter(|name| again.contains_key(*name))
                .collect();
            if names.is_empty() {
                return Ok(());
            }
            let root = root()?;
            let left = journal::post_states(&folder)?.known;
            let mut log = restore::stands::Log::open(home)?;
            for name in names {
                let now = restore::current_unfollowed(root.as_raw_fd(), &journal::path(name)?)?;
                if let Some(now) = now
                    && let Some(Some(left)) = left.get(name)
                    && now.directory()
                    && restore::stands::Folder::of(&now).is(&restore::stands::Folder::of(left))
                {
                    log.add(&now, &again[name])?;
                }
            }
            Ok(())
        };
        if let Err(e) = note() {
            journal::warn_at(&folder, &format!("folder record: {e:#}"));
        }
    }
}

/// For `saqta show`: the folders whose permissions the hold of command `id`
/// could not set, because they belong to another user, each with its bits
/// after the restore and before the command.
pub fn permissions_not_put_back(home: &Path, id: u64) -> Result<BTreeMap<String, String>> {
    let folder = directory(home, id);
    if !folder.join("ready").exists() {
        return Ok(BTreeMap::new());
    }
    let refused = |(name, folder): (String, Folder)| {
        let now = folder.refused?;
        Some((
            name,
            format!("now {now:o}, before the command {:o}", folder.mode),
        ))
    };
    let plan: Hold = read(&folder.join("plan"))?;
    Ok(plan.folders.into_iter().filter_map(refused).collect())
}

/// For an undo of command `id` or of its hold's release: the folders that
/// the hold put files into and that need care, each with the bits it ends
/// with. That is a folder that its old permissions close to its owner, as
/// the hold left it or as an interrupted undo did, and a folder that is
/// gone. The others keep the permissions that they have.
pub fn closed_folders(home: &Path, id: u64) -> Result<restore::folders::Folders> {
    let folder = directory(home, id);
    if !folder.join("ready").exists() {
        return Ok(restore::folders::Folders::new());
    }
    let mut folders = read::<Hold>(&folder.join("plan"))?.permissions();
    let mut needed = restore::folders::Folders::new();
    while let Some((name, mode)) = folders.pop_first() {
        use std::os::unix::fs::PermissionsExt;
        let now = fs::symlink_metadata(journal::path(&name)?)
            .map(|now| now.permissions().mode() & 0o7777);
        if now.is_ok_and(|now| mode & 0o700 == 0o700 || (now != mode && now != mode | 0o700)) {
            continue;
        }
        needed.insert(name, mode);
    }
    Ok(needed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restore::random::name;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn a_folder_holds_what_a_loop_finds_below_it(
            names in prop::collection::btree_set(name(), 0..8),
            folder in name(),
        ) {
            let names: BTreeSet<PathBuf> = names.into_iter().map(PathBuf::from).collect();
            let folder = Path::new(&folder);
            let plain = names.iter().any(|name| name != folder && name.starts_with(folder));
            prop_assert_eq!(holds_one(folder, &names), plain);
        }
    }
}
