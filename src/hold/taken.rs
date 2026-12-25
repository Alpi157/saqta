//! Folders that a command made and that its hold took away again, with all
//! that was in them (decision 0074).
//!
//! What the command made in such a folder went with it, so an undo has
//! nothing to do there. When something came out of the folder or into it,
//! undo needs the folder for a moment: then the folder's own creation and
//! removal are part of the undo again.
use super::*;
use crate::finals::{self, Left};
use std::collections::{HashSet, btree_map::Entry};

/// One folder that the hold took away. The command can make several, one
/// after the other, at the same name.
#[derive(Default)]
struct Taken {
    root: PathBuf,
    /// The creation and the removal of the folder and of folders in it.
    own: BTreeSet<u64>,
    /// What else the command did in it. The hold did not take that back.
    inside: BTreeSet<u64>,
    /// Names in it that the hold emptied by moving something back.
    moved_back: HashSet<PathBuf>,
    /// Something came into it or out of it, or a file changed that can have
    /// another name elsewhere.
    crossed: bool,
    /// The command left it standing.
    stood: bool,
    /// The command did something to the folder itself that this can't follow.
    unclear: bool,
}

#[derive(Default)]
struct Walk {
    found: Vec<Taken>,
    /// Those that stand at this point, none of them in another one.
    standing: BTreeMap<PathBuf, usize>,
}

impl Walk {
    fn holding(&self, path: &Path) -> Option<usize> {
        path.ancestors()
            .find_map(|folder| self.standing.get(folder).copied())
    }

    /// The folder itself is moved or replaced: stop following it.
    fn lose(&mut self, path: &Path) {
        let lost: Vec<PathBuf> = self
            .standing
            .range(path.to_owned()..)
            .map(|(folder, _)| folder)
            .take_while(|folder| folder.starts_with(path))
            .cloned()
            .collect();
        for folder in lost {
            if let Some(at) = self.standing.remove(&folder) {
                self.found[at].unclear = true;
            }
        }
    }

    /// An effect that the hold took back.
    fn taken_back(&mut self, e: &Effect, path: &Path, second: Option<&Path>) {
        let at = self.holding(path);
        match (e.op.as_str(), at) {
            ("create", None) => {
                if let Entry::Vacant(slot) = self.standing.entry(path.to_owned()) {
                    slot.insert(self.found.len());
                    self.found.push(Taken {
                        root: path.to_owned(),
                        own: BTreeSet::from([e.seq]),
                        stood: true,
                        ..Taken::default()
                    });
                }
            }
            ("create", Some(at)) => {
                self.found[at].own.insert(e.seq);
            }
            ("rmdir", Some(at)) => {
                let folder = &mut self.found[at];
                if folder.moved_back.iter().any(|name| path.starts_with(name)) {
                    return;
                }
                folder.own.insert(e.seq);
                if folder.root == path {
                    folder.stood = false;
                    self.standing.remove(path);
                }
            }
            ("rename" | "exchange", _) => {
                for name in [Some(path), second].into_iter().flatten() {
                    self.lose(name);
                    if let Some(at) = self.holding(name) {
                        self.found[at].moved_back.insert(name.to_owned());
                    }
                }
            }
            // What the hold made again at this name was a file.
            _ if self.standing.contains_key(path) => self.lose(path),
            _ => {}
        }
    }

    /// An effect that an undo still has to reverse.
    fn left(&mut self, e: &Effect, path: &Path, second: Option<&Path>) {
        if matches!(e.op.as_str(), "rename" | "exchange" | "rmdir") {
            for name in [Some(path), second].into_iter().flatten() {
                self.lose(name);
            }
        }
        let (at, to) = (self.holding(path), second.map(|path| self.holding(path)));
        let crossed = to.is_some_and(|to| to != at)
            || e.op == "size"
            || e.op == "modify" && !e.quarantine.is_empty();
        for at in [at, to.flatten()].into_iter().flatten() {
            let folder = &mut self.found[at];
            folder.inside.insert(e.seq);
            folder.crossed |= crossed
                || [Some(path), second].into_iter().flatten().any(|path| {
                    path.ancestors()
                        .any(|name| folder.moved_back.contains(name))
                });
        }
    }
}

/// What changes in a record because its hold took folders away.
#[derive(Default)]
pub(super) struct Changes {
    /// Effects that went with a folder.
    pub(super) gone: BTreeSet<u64>,
    /// Effects in a folder that an undo needs again.
    crossed: BTreeSet<u64>,
    /// Effects that the hold took back and that an undo needs again.
    pub(super) again: BTreeSet<u64>,
    /// The removal of folders that the command left and the hold took away.
    pub(super) removed: Vec<Effect>,
    /// Names of the command's own things that went with those.
    pub(super) emptied: Vec<String>,
}

impl Changes {
    pub(super) fn any(&self) -> bool {
        !self.gone.is_empty() || !self.crossed.is_empty()
    }
}

/// What an undo that stopped partway noted when it began.
#[derive(Default)]
pub struct Started {
    /// The names that had changed.
    pub conflicts: HashSet<String>,
    /// The names whose folder was missing.
    pub orphans: HashSet<String>,
}

impl Started {
    /// Whether a Saqta that did not look for such folders started it. It
    /// found their names missing. Then it is finished as it began.
    pub(super) fn by_older(&self, record: &Record, changes: &Changes) -> bool {
        let gone = names(record, &changes.gone);
        let crossed = names(record, &changes.crossed);
        gone.iter().any(|name| self.conflicts.contains(name))
            || gone.union(&crossed).any(|name| self.orphans.contains(name))
    }
}

/// Find them in `record`, which still has all effects. `held` are those that
/// the hold took back, `left` is what the command had left at their names,
/// and `restored` what the hold did. When it stays `released`, the folders
/// that the command left standing are back.
pub(super) fn find(
    record: &Record,
    held: &BTreeSet<u64>,
    left: &Posts,
    restored: &Posts,
    released: bool,
) -> Result<Changes> {
    // A call with an unknown outcome is one that an undo reverses.
    let happened = || {
        record.effects.iter().filter(|e| {
            record.outcomes.get(&e.seq) != Some(&false)
                && !matches!(e.op.as_str(), "blocked" | "not protected" | "expired")
                && !e.note.lookup_failed
        })
    };
    let mut walk = Walk::default();
    for e in happened() {
        let path = journal::path(&e.path)?;
        let second = match e.path2.as_str() {
            "" => None,
            name => Some(journal::path(name)?),
        };
        if held.contains(&e.seq) {
            walk.taken_back(e, &path, second.as_deref());
        } else {
            walk.left(e, &path, second.as_deref());
        }
    }
    let mut changes = Changes::default();
    let mut emptied = BTreeSet::new();
    let last = record.effects.iter().max_by_key(|e| e.seq);
    for folder in walk.found {
        if folder.unclear || folder.inside.is_empty() || folder.stood && released {
            continue;
        }
        if !folder.crossed {
            changes.gone.extend(folder.inside);
            continue;
        }
        let name = journal::display(&folder.root);
        // Something else is at the name again: undo works in that.
        if restored.get(&name) != Some(&None) {
            continue;
        }
        if folder.stood {
            // As if the command had removed it last.
            let (Some(Some(before)), Some(last)) = (left.get(&name), last) else {
                continue;
            };
            let mut before = before.clone();
            before.mode |= 0o700;
            changes.removed.push(Effect {
                seq: last.seq + 1 + changes.removed.len() as u64,
                op: "rmdir".into(),
                path: name,
                path2: String::new(),
                quarantine: String::new(),
                fault: None,
                note: Detail {
                    before: Some(before),
                    ..Detail::default()
                },
                ..last.clone()
            });
            emptied.insert(folder.root);
        }
        changes.again.extend(folder.own);
        changes.crossed.extend(folder.inside);
    }
    if !emptied.is_empty() {
        // Something from before the command that was in the folder is another
        // matter: it is missing now, and undo has to say so.
        let own = finals::ends(happened()).into_iter().filter(|(path, end)| {
            end.left == Left::Made && path.ancestors().any(|folder| emptied.contains(folder))
        });
        changes
            .emptied
            .extend(own.map(|(path, _)| journal::display(&path)));
    }
    Ok(changes)
}
