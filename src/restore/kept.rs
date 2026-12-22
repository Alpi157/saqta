//! What became of a kept version since its command (decisions 0047 and 0066).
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
}

/// The kept version of `e` in `qpath`, or None when it is gone. `effects`
/// are the other effects of its command.
pub(crate) fn now(qpath: &Path, e: &Effect, effects: &[Effect]) -> io::Result<Option<Kept>> {
    let Some(saved) = stat(&qpath.join(&e.quarantine))? else {
        return Ok(None);
    };
    let Some(expected) = &e.note.before else {
        return Ok(Some(Kept::Same));
    };
    if saved.st_mode == expected.mode
        && saved.st_size == expected.size
        && saved.st_mtime == expected.mtime
        && saved.st_mtime_nsec == expected.mtime_ns
    {
        return Ok(Some(Kept::Same));
    }
    // The file itself, not a copy: Saqta's link has kept the inode alive
    // since the command, so the number can't belong to another file.
    let the_file = e.op == "delete"
        && e.note.kept == "hard link"
        && saved.st_mode == expected.mode
        && saved.st_mode & libc::S_IFMT == libc::S_IFREG
        && journal::state(&qpath.join(&e.quarantine))?.is_some_and(|now| now.same_inode(expected));
    if !the_file || journal_went_too(e, effects) || named_outside(qpath, &saved)? {
        return Ok(Some(Kept::Changed));
    }
    Ok(Some(Kept::Live))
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

/// Whether the command also deleted a journal with content beside the
/// database `e` names. A program that went on writing to the database has
/// finished that journal's transaction since. Back at its name, the journal
/// would make SQLite undo the transaction, and every later one with it. So
/// such a database is no file that goes back as it is now.
fn journal_went_too(e: &Effect, effects: &[Effect]) -> bool {
    let Ok(path) = journal::path(&e.path) else {
        return true;
    };
    let journal = journal::display(&crate::database::members(&path)[3]);
    effects.iter().any(|other| {
        other.op == "delete"
            && other.path == journal
            && other.note.before.as_ref().is_none_or(|b| b.size > 0)
    })
}
