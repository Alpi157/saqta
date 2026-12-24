//! Which commands belong to a session, without reading every command's meta
//! (docs/decisions/0042). Each session has an append-only list of command ids
//! under `$SAQTA_HOME/sessions/`. A command appends its id before it writes
//! its meta, so the list never misses a command whose meta exists. Readers
//! still check each meta's session, skip ids whose folder is gone, and drop
//! duplicates. A store from before the lists gets them once, by one scan of
//! cmd/, after which `sessions/.complete` marks them complete.
use crate::journal::{self, Meta};
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Path, PathBuf},
};

const COMPLETE: &str = ".complete";

fn folder(home: &Path) -> PathBuf {
    home.join("sessions")
}

/// The list's file name: the session id when it is short and plain, else a
/// hash of it. A hash collision only adds ids that readers then skip.
fn file(home: &Path, session: &str) -> PathBuf {
    folder(home).join(list_name(session))
}

pub fn list_name(session: &str) -> String {
    let plain = !session.is_empty()
        && session.len() <= 100
        && session
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    if plain {
        format!("s-{session}")
    } else {
        // FNV-1a, 64 bit.
        let hash = session.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        });
        format!("h-{hash:016x}")
    }
}

/// Mark a new store's lists complete: it has no commands yet.
pub fn start_complete(home: &Path) -> io::Result<()> {
    journal::private_dir(&folder(home))?;
    journal::synced_json_write(&folder(home).join(COMPLETE), &1)
}

/// Add a command to its session's list, in one append. On failure the lists
/// are marked incomplete, so the next reader rebuilds them.
pub fn append(home: &Path, session: &str, id: u64) {
    let result = journal::private_dir(&folder(home)).and_then(|()| {
        OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(file(home, session))?
            .write_all(format!("{id}\n").as_bytes())
    });
    if result.is_err() {
        let _ = fs::remove_file(folder(home).join(COMPLETE));
    }
}

/// The session's command ids, ascending. May include ids of other sessions
/// or of collected commands: callers check each meta.
pub fn ids(home: &Path, session: &str) -> io::Result<Vec<u64>> {
    ensure_complete(home)?;
    let text = match fs::read_to_string(file(home, session)) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let ids: BTreeSet<u64> = text.lines().filter_map(|l| l.parse().ok()).collect();
    Ok(ids.into_iter().collect())
}

/// The commands of a session, with their metas, ascending.
pub fn commands(home: &Path, session: &str) -> io::Result<Vec<(u64, PathBuf, Meta)>> {
    let mut found = Vec::new();
    for id in ids(home, session)? {
        let folder = home.join("cmd").join(id.to_string());
        if let Ok(meta) = journal::read_json::<Meta>(&folder.join("meta"))
            && meta.id == id
            && meta.session.as_deref() == Some(session)
        {
            found.push((id, folder, meta));
        }
    }
    Ok(found)
}

/// Build the lists of a store that predates them: one scan of cmd/, appends
/// only, so commands starting meanwhile lose nothing. A crash before the
/// marker repeats the scan; duplicates are harmless.
fn ensure_complete(home: &Path) -> io::Result<()> {
    let marker = folder(home).join(COMPLETE);
    if marker.exists() {
        return Ok(());
    }
    journal::private_dir(&folder(home))?;
    let lock = journal::private_file(&home.join("sessions.lock"))?;
    crate::sys::flock_exclusive(lock.as_raw_fd(), false)?;
    if marker.exists() {
        return Ok(());
    }
    let entries = match fs::read_dir(home.join("cmd")) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return start_complete(home),
        Err(e) => return Err(e),
    };
    let mut lists = std::collections::BTreeMap::<PathBuf, String>::new();
    for entry in entries.flatten() {
        let Some(id) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u64>().ok())
        else {
            continue;
        };
        if let Ok(meta) = journal::read_json::<Meta>(&entry.path().join("meta"))
            && let Some(session) = meta.session.as_deref()
        {
            lists
                .entry(file(home, session))
                .or_default()
                .push_str(&format!("{id}\n"));
        }
    }
    for (path, text) in lists {
        let mut f = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(&path)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    journal::synced_json_write(&marker, &1)
}

/// gc: drop lists idle for 30 days whose commands are all gone. A list in
/// use is appended to, which keeps it young; a lost entry would only make an
/// ownership test fail toward the person.
pub fn prune(home: &Path) -> io::Result<()> {
    const IDLE: std::time::Duration = std::time::Duration::from_secs(30 * 86_400);
    let entries = match fs::read_dir(folder(home)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let idle = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > IDLE);
        if name.as_encoded_bytes().starts_with(b".") || !idle {
            continue;
        }
        let text = fs::read_to_string(entry.path()).unwrap_or_default();
        let live = text
            .lines()
            .filter_map(|l| l.parse::<u64>().ok())
            .any(|id| home.join("cmd").join(id.to_string()).exists());
        if !live {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(id: u64, session: &str) -> Meta {
        Meta {
            id,
            command: "true".into(),
            cwd: "/".into(),
            start_ns: id,
            supervisor: 0,
            child: 0,
            session: Some(session.into()),
            origin: None,
            tool_use_id: None,
            agent_id: None,
            cwd_file: None,
            place: None,
            supervisor_start: None,
            child_start: None,
            saqta_version: None,
        }
    }

    /// A list may name a command whose meta was never written (a crash
    /// between append and meta), a command of another session (a hash
    /// collision) and the same id twice. Readers keep only real ones.
    #[test]
    fn readers_skip_missing_foreign_and_repeated_ids() {
        let home = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/saqta-tests")
            .join(format!("unit-sessions-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        for (id, session) in [(1, "a"), (2, "b"), (4, "a")] {
            let folder = home.join("cmd").join(id.to_string());
            fs::create_dir_all(&folder).unwrap();
            journal::json_write(&folder.join("meta"), &meta(id, session)).unwrap();
        }
        start_complete(&home).unwrap();
        for id in [1, 1, 2, 3, 4] {
            append(&home, "a", id);
        }
        let found: Vec<u64> = commands(&home, "a")
            .unwrap()
            .into_iter()
            .map(|(id, _, _)| id)
            .collect();
        assert_eq!(found, [1, 4]);
        // A store from before the lists: the first reader rebuilds them.
        fs::remove_dir_all(home.join("sessions")).unwrap();
        assert_eq!(ids(&home, "b").unwrap(), [2]);
        assert!(home.join("sessions").join(COMPLETE).exists());
        fs::remove_dir_all(&home).unwrap();
    }
}
