//! A SQLite database is more than one file (decision 0065). Beside NAME
//! there can be NAME-wal with committed rows, NAME-journal that a half-done
//! transaction needs, and NAME-shm, an index that running programs share.
//! The rules treat them as one set: a pattern for NAME covers them, and a hold
//! puts back all of them or none.
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs,
    io::Read,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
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

/// A file by device and inode.
pub type File = (u64, u64);

/// Which of `files` a process other than this one has open, or holds a lock
/// on. Saqta sees the open files of the processes it may inspect, its own
/// user's as a rule. For the others, `/proc/locks` shows the locks of every
/// process in this PID namespace: an idle connection in WAL mode holds one on
/// the -shm. Not seen: an idle connection of another user in rollback mode, a
/// file that is only mapped, and a program outside this PID namespace.
pub fn open_elsewhere(files: &BTreeSet<File>) -> BTreeSet<File> {
    let mut open = BTreeSet::new();
    if files.is_empty() {
        return open;
    }
    let own = std::process::id();
    if !blind_for_test() {
        for process in fs::read_dir("/proc").into_iter().flatten().flatten() {
            let pid = process.file_name().to_str().and_then(|n| n.parse().ok());
            if pid.is_none_or(|pid: u32| pid == own) {
                continue;
            }
            // A process that Saqta may not inspect has no readable folder.
            let descriptors = fs::read_dir(process.path().join("fd"));
            for descriptor in descriptors.into_iter().flatten().flatten() {
                // Through the link: the open file, also when it was deleted.
                if let Ok(file) = fs::metadata(descriptor.path())
                    && files.contains(&(file.dev(), file.ino()))
                {
                    open.insert((file.dev(), file.ino()));
                }
            }
        }
    }
    let locks = fs::read("/proc/locks").unwrap_or_default();
    open.extend(locked(&locks, own).filter_map(|lock| {
        files
            .iter()
            .find(|(dev, ino)| (libc::major(*dev), libc::minor(*dev), *ino) == lock)
            .copied()
    }));
    open
}

/// Fault injection: Saqta may inspect no other process, as when the program
/// with the database open belongs to another user.
fn blind_for_test() -> bool {
    cfg!(debug_assertions) && std::env::var_os("SAQTA_TEST_BLIND_PROC").is_some_and(|s| s == "1")
}

/// The files that `/proc/locks` lists a lock for, as major, minor and inode,
/// without the locks of process `own`. A line reads
/// `1: POSIX  ADVISORY  READ 4242 08:20:131 128 128`: device numbers in hex.
fn locked(locks: &[u8], own: u32) -> impl Iterator<Item = (u32, u32, u64)> {
    locks.split(|&b| b == b'\n').filter_map(move |line| {
        let line = std::str::from_utf8(line).ok()?;
        let mut words = line.split_ascii_whitespace();
        let file = words.by_ref().find(|word| word.matches(':').count() == 2)?;
        let holder = line.split_ascii_whitespace().rev().nth(3)?;
        if holder.parse() == Ok(own) {
            return None;
        }
        let mut parts = file.split(':');
        let major = u32::from_str_radix(parts.next()?, 16).ok()?;
        let minor = u32::from_str_radix(parts.next()?, 16).ok()?;
        Some((major, minor, parts.next()?.parse().ok()?))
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

    #[test]
    fn a_file_open_in_another_process_is_found() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/saqta-tests/database-unit");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("open-{}", std::process::id()));
        fs::write(&path, b"x").unwrap();
        let file = fs::metadata(&path).unwrap();
        let files = BTreeSet::from([(file.dev(), file.ino())]);
        // This process doesn't count, and nobody else has it open.
        let own = fs::File::open(&path).unwrap();
        assert!(open_elsewhere(&files).is_empty());
        let mut other = std::process::Command::new("sleep")
            .arg("60")
            .stdin(own)
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        let open = open_elsewhere(&files);
        println!(
            "looked at the open files of every process in {:?}",
            start.elapsed()
        );
        other.kill().unwrap();
        other.wait().unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(open, files);
    }

    #[test]
    fn locks_are_read_with_their_file_and_holder() {
        let locks = b"1: POSIX  ADVISORY  READ 4242 08:20:131 128 128\n\
            2: FLOCK  ADVISORY  WRITE 77 00:1b:9 0 EOF\n\
            2: -> FLOCK  ADVISORY  WRITE 78 00:1b:9 0 EOF\n\
            3: OFDLCK ADVISORY  READ -1 fd:01:5 0 EOF\n\
            4: POSIX  ADVISORY  WRITE 4000 08:20:132 0 EOF\n\
            garbage\n";
        let found: Vec<_> = locked(locks, 4000).collect();
        assert_eq!(
            found,
            [(8, 0x20, 131), (0, 0x1b, 9), (0, 0x1b, 9), (0xfd, 1, 5)]
        );
    }
}
