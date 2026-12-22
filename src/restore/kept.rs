//! What became of a kept version since its command (decisions 0047, 0066
//! and 0067).
use super::*;

/// A kept version, compared with what its command recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kept {
    /// As the command left it.
    Same,
    /// A hard link to a file that has no name outside the store any more.
    /// Only a program that has the file open can have changed it, so it is
    /// what would stand at its name if the command had not touched it. It
    /// goes back as it is now.
    Live,
    /// Changed through a name outside the store, or in a way Saqta can't
    /// explain (decision 0047).
    Changed,
    /// A database that had content and is empty now: the program that has
    /// it open emptied it. SQLite does that when it finds the journal of the
    /// command's new database at the name of the old one's and rolls it
    /// back into the file it has open. What stands in the store is then not
    /// what would stand at its name without the command, so it never goes
    /// back as if it were whole.
    Emptied,
    /// The same, with a file that is shorter now but not empty: SQLite cut
    /// it to the size the new database had and wrote that one's pages.
    Shrunk,
    /// The file in the store is not the one that the record describes
    /// (decision 0067).
    Other,
    /// Nothing is in the store under the entry's name.
    Missing,
}

impl Kept {
    /// What plain undo says when it refuses over this kept version of
    /// `path`, and what `--force` does about it.
    pub(crate) fn refusal(self, path: &str, id: u64) -> String {
        let (what, kept) = match self {
            Self::Emptied => (
                "the program that had it open emptied it since the command",
                "the emptied file",
            ),
            Self::Shrunk => (
                "the program that had it open cut it short since the command",
                "the shortened file",
            ),
            Self::Other => (
                "its kept version is not the file that the command removed",
                "the kept file",
            ),
            Self::Missing => {
                return format!(
                    "pre-image missing for {path}: its kept version is gone from the store; nothing restored. Run `saqta undo {id} --force` to undo the rest"
                );
            }
            _ => (
                "its kept copy changed since the command",
                "the changed copy",
            ),
        };
        format!(
            "pre-image changed for {path}: {what}; kept both versions. Run `saqta undo {id} --force` to undo the rest; {kept} goes to the recovery folder"
        )
    }

    /// What `undo --force` says when it leaves `path` as it is.
    pub(crate) fn left(self, path: &str) -> String {
        match self {
            Self::Emptied => format!(
                "{path}: not put back: the program that had it open emptied its kept file; a copy of it goes to the recovery folder"
            ),
            Self::Shrunk => format!(
                "{path}: not put back: the program that had it open cut its kept file short; a copy of it goes to the recovery folder"
            ),
            Self::Other => format!(
                "{path}: not put back: its kept version is not the file that the command removed; a copy of it goes to the recovery folder"
            ),
            Self::Missing => {
                format!("{path}: not put back: its kept version is gone from the store")
            }
            _ => format!(
                "{path}: left as it is: its kept copy changed since; a copy of it goes to the recovery folder"
            ),
        }
    }
}

/// The kept version of `e` in `qpath`. `effects` are the effects of its
/// command.
pub(crate) fn now(qpath: &Path, e: &Effect, effects: &[Effect]) -> io::Result<Kept> {
    let Some(saved) = stat(&qpath.join(&e.quarantine))? else {
        return Ok(Kept::Missing);
    };
    if e.fault.is_some() {
        return Ok(Kept::Other);
    }
    let Some(expected) = &e.note.before else {
        return Ok(Kept::Same);
    };
    if saved.st_mode == expected.mode
        && saved.st_size == expected.size
        && saved.st_mtime == expected.mtime
        && saved.st_mtime_nsec == expected.mtime_ns
    {
        return Ok(Kept::Same);
    }
    // The file itself, not a copy: Saqta's link has kept the inode alive
    // since the command, so the number can't belong to another file.
    let the_file = e.op == "delete"
        && e.note.kept == "hard link"
        && saved.st_mode == expected.mode
        && saved.st_mode & libc::S_IFMT == libc::S_IFREG
        && journal::state(&qpath.join(&e.quarantine))?.is_some_and(|now| now.same_inode(expected));
    if !the_file || named_outside(qpath, &saved)? {
        return Ok(Kept::Changed);
    }
    if saved.st_size < expected.size && database(e, effects) {
        return Ok(if saved.st_size == 0 {
            Kept::Emptied
        } else {
            Kept::Shrunk
        });
    }
    if journal_went_too(e, effects) {
        return Ok(Kept::Changed);
    }
    Ok(Kept::Live)
}

fn stat(path: &Path) -> io::Result<Option<libc::stat>> {
    sys::stat_at(libc::AT_FDCWD, &cstr(path.as_os_str())?)
}

/// Whether the file has a name that is not a kept version in `qpath`. Kept
/// versions of other commands count as outside: this one can't see who
/// changed the file through them.
fn named_outside(qpath: &Path, saved: &libc::stat) -> io::Result<bool> {
    if saved.st_nlink == 1 {
        return Ok(false);
    }
    let mut own = 0;
    for entry in fs::read_dir(qpath)? {
        if stat(&entry?.path())?
            .is_some_and(|other| other.st_dev == saved.st_dev && other.st_ino == saved.st_ino)
        {
            own += 1;
        }
    }
    Ok(saved.st_nlink != own)
}

/// The name of each companion of the file that `e` names, as records
/// write it.
fn companions(e: &Effect) -> Option<(PathBuf, [String; 3])> {
    let path = journal::path(&e.path).ok()?;
    let [_, wal, shm, journal] = crate::database::members(&path);
    Some((path, [wal, shm, journal].map(|p| journal::display(&p))))
}

/// Whether `e` names a database: by its name, or because the command
/// touched a file that SQLite keeps beside it. The kept file can't say so
/// any more once it is empty.
fn database(e: &Effect, effects: &[Effect]) -> bool {
    companions(e).is_some_and(|(path, beside)| {
        crate::database::named_like_one(&path)
            || effects
                .iter()
                .any(|other| beside.contains(&other.path) || beside.contains(&other.path2))
    })
}

/// Whether a journal with content stood beside the database `e` names
/// before the command, and the command took it away. A program that went on
/// writing to the database has finished that journal's transaction since.
/// Back at its name, the journal would make SQLite undo the transaction,
/// and every later one with it. So such a database is no file that goes
/// back as it is now.
///
/// A journal that the command made is no reason, however it was made: it
/// belongs to the command's new database, and it never goes back.
fn journal_went_too(e: &Effect, effects: &[Effect]) -> bool {
    let Some((_, [_, _, journal])) = companions(e) else {
        return true;
    };
    let mut steps = effects
        .iter()
        .filter(|other| other.path == journal || other.path2 == journal)
        .filter(|other| !matches!(other.op.as_str(), "blocked" | "not protected"));
    // What the command's first step at that name found there.
    let Some(first) = steps.clone().next() else {
        return false;
    };
    let content = |state: Option<&State>| state.is_none_or(|state| state.size > 0);
    let stood = if first.op == "create" || first.note.kept == "created earlier" {
        false
    } else if first.path == journal {
        content(first.note.before.as_ref())
    } else {
        first
            .note
            .before2
            .as_ref()
            .is_some_and(|state| state.size > 0)
    };
    stood
        && steps.any(|other| {
            matches!(
                other.op.as_str(),
                "delete" | "expired" | "rename" | "exchange"
            )
        })
}
