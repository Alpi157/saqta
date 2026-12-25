//! Which commands of a session have a notice to give, without reading every
//! command (docs/decisions/0072). Each session has a folder under
//! `$SAQTA_HOME/notices/`, with an empty file for each notice that is still
//! to come. Whoever makes a notice adds its file first. The next command of
//! the session gives the notice and removes the file. The notice itself, and
//! whether it was read, stay with the command, so a file too many costs a
//! look and never a second notice.
use crate::{
    hold,
    journal::{self, Meta},
    sessions,
};
use std::{
    fs::{self, OpenOptions},
    io,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

/// In a session's folder: every notice of its older commands is there too.
const COMPLETE: &str = ".complete";

/// Failed restores come before background holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// An automatic restore after a background job could not finish.
    Failed,
    /// An automatic restore put back what a background job discarded.
    Held,
    /// The command ran when the folder was made. Its supervisor can be of an
    /// older Saqta, which adds no files.
    Running,
}

impl Kind {
    const ALL: [Self; 3] = [Self::Failed, Self::Held, Self::Running];

    fn prefix(self) -> &'static str {
        match self {
            Self::Failed => "failed-",
            Self::Held => "held-",
            Self::Running => "running-",
        }
    }
}

fn root(home: &Path) -> PathBuf {
    home.join("notices")
}

fn folder(home: &Path, session: &str) -> PathBuf {
    root(home).join(sessions::list_name(session))
}

fn file(home: &Path, session: &str, kind: Kind, id: u64) -> PathBuf {
    folder(home, session).join(format!("{}{id}", kind.prefix()))
}

fn meta(home: &Path, id: u64) -> io::Result<Option<Meta>> {
    journal::read_json_optional(&home.join("cmd").join(id.to_string()).join("meta"))
}

/// Call this before the command gets a notice: a crash between the two leaves
/// a file too many, and not a notice that nobody gives.
pub fn expect(home: &Path, id: u64, kind: Kind) {
    if let Ok(Some(meta)) = meta(home, id)
        && let Some(session) = meta.session
    {
        add(home, &session, kind, id);
    }
}

/// On failure the folder counts as incomplete, so the next reader looks at
/// all commands of the session again.
fn add(home: &Path, session: &str, kind: Kind, id: u64) {
    let made = journal::private_dir(&folder(home, session)).and_then(|()| {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(file(home, session, kind, id))
    });
    if made.is_err() {
        let _ = fs::remove_file(folder(home, session).join(COMPLETE));
    }
}

/// The notice was given, or can't come any more.
pub fn settle(home: &Path, session: &str, kind: Kind, id: u64) {
    let _ = fs::remove_file(file(home, session, kind, id));
}

/// The notices that may be there for `session`, in the order to give them:
/// the caller looks at each command.
pub fn waiting(home: &Path, session: &str) -> io::Result<Vec<(Kind, u64)>> {
    complete(home, session)?;
    let mut found = listed(home, session)?;
    for (_, id) in found.iter().filter(|(kind, _)| *kind == Kind::Running) {
        // In this order: a supervisor that has ended makes no more notices.
        let over = !meta(home, *id)?.is_some_and(|meta| journal::running(home, &meta));
        add_existing(home, session, *id);
        if over {
            settle(home, session, Kind::Running, *id);
        }
    }
    if found.iter().any(|(kind, _)| *kind == Kind::Running) {
        found = listed(home, session)?;
    }
    found.retain(|(kind, id)| {
        *kind != Kind::Running
            && match meta(home, *id) {
                Ok(Some(meta)) => meta.session.as_deref() == Some(session),
                // gc took the command.
                Ok(None) => {
                    settle(home, session, *kind, *id);
                    false
                }
                Err(_) => false,
            }
    });
    Ok(found)
}

fn listed(home: &Path, session: &str) -> io::Result<Vec<(Kind, u64)>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder(home, session))? {
        let name = entry?.file_name();
        let Some(name) = name.to_str() else { continue };
        found.extend(Kind::ALL.into_iter().filter_map(|kind| {
            let id = name.strip_prefix(kind.prefix())?.parse().ok()?;
            Some((kind, id))
        }));
    }
    found.sort_unstable();
    Ok(found)
}

/// A session from before its folder, or a new one: look at its earlier
/// commands once. This only adds files, so a notice that comes meanwhile is
/// never lost, and a crash before the marker only repeats the look.
fn complete(home: &Path, session: &str) -> io::Result<()> {
    let marker = folder(home, session).join(COMPLETE);
    if marker.exists() {
        return Ok(());
    }
    journal::private_dir(&folder(home, session))?;
    for (id, _, meta) in sessions::commands(home, session)? {
        if journal::running(home, &meta) {
            add(home, session, Kind::Running, id);
        }
        add_existing(home, session, id);
    }
    journal::json_write(&marker, &1)
}

fn add_existing(home: &Path, session: &str, id: u64) {
    if hold::has_failed_notice(home, id) {
        add(home, session, Kind::Failed, id);
    }
    if hold::has_held_notice(home, id) {
        add(home, session, Kind::Held, id);
    }
}

/// gc: drop the folders that nothing changed for 30 days. The marker goes
/// first, so a session that is still used gets its folder again.
pub fn prune(home: &Path) -> io::Result<()> {
    const IDLE: Duration = Duration::from_secs(30 * 86_400);
    let entries = match fs::read_dir(root(home)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries.flatten() {
        let changed = entry.metadata().and_then(|m| m.modified()).ok();
        let age = changed.and_then(|time| time.elapsed().ok());
        if age.is_some_and(|age| age > IDLE) {
            let _ = fs::remove_file(entry.path().join(COMPLETE));
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}
