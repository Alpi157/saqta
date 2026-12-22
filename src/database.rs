//! A SQLite database is more than one file (decision 0065). Beside NAME
//! there can be NAME-wal with committed rows, NAME-journal that a half-done
//! transaction needs, and NAME-shm, an index that running programs share.
//! The rules treat them as one set: a pattern for NAME covers them, and a hold
//! puts back all of them or none.
use std::{
    ffi::OsStr,
    fs,
    io::Read,
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
};

/// A file that SQLite keeps beside a database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Companion {
    Wal,
    Shm,
    Journal,
}

const SUFFIXES: [(&[u8], Companion); 3] = [
    (b"-wal", Companion::Wal),
    (b"-shm", Companion::Shm),
    (b"-journal", Companion::Journal),
];

/// The database that a file named like `path` would belong to, and as what.
/// The name alone decides.
pub fn base(path: &Path) -> Option<(PathBuf, Companion)> {
    let name = path.file_name()?.as_bytes();
    SUFFIXES.iter().find_map(|(suffix, kind)| {
        let stem = name.strip_suffix(*suffix).filter(|s| !s.is_empty())?;
        Some((path.with_file_name(OsStr::from_bytes(stem)), *kind))
    })
}

/// The database `base` and the names of its companions.
pub fn members(base: &Path) -> [PathBuf; 4] {
    let beside = |suffix: &[u8]| {
        let mut name = base.as_os_str().to_owned();
        name.push(OsStr::from_bytes(suffix));
        PathBuf::from(name)
    };
    [
        base.to_owned(),
        beside(SUFFIXES[0].0),
        beside(SUFFIXES[1].0),
        beside(SUFFIXES[2].0),
    ]
}

/// A change that loses nothing on its own (decision 0065). The -shm is an
/// index that SQLite rebuilds from the -wal. A companion that was empty and
/// is deleted held nothing. `database` says whether a file is at the name of
/// the database: without one, `path` is a file like any other.
pub fn no_loss(
    path: &Path,
    empty: bool,
    deleted: bool,
    database: impl FnOnce(&Path) -> bool,
) -> bool {
    base(path).is_some_and(|(base, kind)| {
        (kind == Companion::Shm || (deleted && empty)) && database(&base)
    })
}

/// A name that the default patterns take for a database: `*.db` or
/// `*.sqlite*`. A companion's name is not one.
pub fn named_like_one(path: &Path) -> bool {
    base(path).is_none()
        && path.file_name().is_some_and(|name| {
            let name = name.as_bytes();
            name.ends_with(b".db") || name.windows(7).any(|part| part == b".sqlite")
        })
}

/// Whether the regular file at `path` starts like a SQLite database. An
/// encrypted one doesn't.
pub fn starts_like_one(path: &Path) -> bool {
    let mut start = [0; 16];
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .is_ok_and(|mut file| {
            file.metadata().is_ok_and(|m| m.is_file())
                && file.read_exact(&mut start).is_ok()
                && start == *b"SQLite format 3\0"
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_companion_names_its_database() {
        let of = |name: &str| base(Path::new(name));
        assert_eq!(
            of("/p/dev.db-wal"),
            Some(("/p/dev.db".into(), Companion::Wal))
        );
        assert_eq!(of("/p/dev-shm"), Some(("/p/dev".into(), Companion::Shm)));
        assert_eq!(
            of("/p/a.sqlite3-journal"),
            Some(("/p/a.sqlite3".into(), Companion::Journal))
        );
        for other in ["/p/dev.db", "/p/-wal", "/p/dev.db-wal2", "/p/x-wal/dev.db"] {
            assert_eq!(of(other), None, "{other}");
        }
        assert_eq!(
            members(Path::new("/p/dev.db")).map(|p| p.to_string_lossy().into_owned()),
            [
                "/p/dev.db",
                "/p/dev.db-wal",
                "/p/dev.db-shm",
                "/p/dev.db-journal"
            ]
        );
    }

    #[test]
    fn only_the_index_and_empty_deleted_companions_are_no_loss() {
        let spared =
            |name: &str, empty, deleted| no_loss(Path::new(name), empty, deleted, |_| true);
        assert!(spared("dev.db-shm", false, false));
        assert!(spared("dev.db-shm", false, true));
        assert!(spared("dev.db-wal", true, true));
        assert!(spared("dev.db-journal", true, true));
        // Content, or an empty file that stays, is judged like any file.
        assert!(!spared("dev.db-wal", false, true));
        assert!(!spared("dev.db-journal", false, true));
        assert!(!spared("dev.db-wal", true, false));
        assert!(!spared("dev.db", true, true));
        // Without a database beside it, the name means nothing.
        assert!(!no_loss(Path::new("dev.db-shm"), false, true, |_| false));
    }

    #[test]
    fn default_database_names_are_recognized() {
        for name in ["dev.db", "a.sqlite", "a.sqlite3", "a.sqlite3.bak"] {
            assert!(named_like_one(Path::new(name)), "{name}");
        }
        for name in ["dev.db-wal", "a.sqlite3-shm", "db", "notes.txt", "sqlite"] {
            assert!(!named_like_one(Path::new(name)), "{name}");
        }
    }
}
