//! A SQLite database is more than one file (decision 0065). Beside NAME
//! there can be NAME-wal with committed rows, NAME-journal that a half-done
//! transaction needs, and NAME-shm, an index that running programs share.
//! The rules treat them as one set: a pattern for NAME covers them, and a hold
//! puts back all of them or none.
use std::{
    ffi::OsStr,
    os::unix::ffi::OsStrExt,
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
    }
}
