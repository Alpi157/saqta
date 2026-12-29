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

/// The kept versions of one command, for a look at each of them.
pub(crate) struct Versions<'a> {
    qpath: &'a Path,
    /// The effects that name each path, by the name in the record.
    effects: HashMap<&'a str, Vec<&'a Effect>>,
    /// How many names in `qpath` each file has. Counted when a version that
    /// changed first needs it. Saqta makes and removes these names, and it
    /// does neither while it looks at them.
    own: Option<HashMap<names::Inode, u64>>,
    /// Files that are git objects under another name.
    pub(super) objects: HashSet<names::Inode>,
}

impl<'a> Versions<'a> {
    /// `effects` are all the effects of the command, in order.
    pub(crate) fn new(qpath: &'a Path, effects: &'a [Effect]) -> Self {
        let mut named: HashMap<&str, Vec<&Effect>> = HashMap::new();
        for e in effects {
            named.entry(&e.path).or_default().push(e);
            if e.path2 != e.path {
                named.entry(&e.path2).or_default().push(e);
            }
        }
        Self {
            qpath,
            effects: named,
            own: None,
            objects: HashSet::new(),
        }
    }

    /// The kept version of `e`, an effect of the command, as it is now.
    pub(crate) fn now(&mut self, e: &Effect) -> io::Result<Kept> {
        let Some(saved) = stat(&self.qpath.join(&e.quarantine))? else {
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
        let same_file = || -> io::Result<bool> {
            Ok(journal::state(&self.qpath.join(&e.quarantine))?
                .is_some_and(|now| now.same_inode(expected)))
        };
        // Git sets the time of an object that it needs again, through any of
        // its names (decision 0075).
        if (saved.st_mode, saved.st_size) == (expected.mode, expected.size)
            && (self.objects.contains(&(saved.st_dev, saved.st_ino))
                || journal::path(&e.path).is_ok_and(|path| objects::is_object(&path)))
            && same_file()?
        {
            return Ok(Kept::Same);
        }
        // The file itself, not a copy: Saqta's link has kept the inode alive
        // since the command, so the number can't belong to another file.
        let the_file = e.op == "delete"
            && e.note.kept == "hard link"
            && saved.st_mode == expected.mode
            && saved.st_mode & libc::S_IFMT == libc::S_IFREG
            && same_file()?;
        if !the_file || self.named_outside(&saved)? {
            return Ok(Kept::Changed);
        }
        if saved.st_size < expected.size && self.database(e) {
            return Ok(if saved.st_size == 0 {
                Kept::Emptied
            } else {
                Kept::Shrunk
            });
        }
        if self.journal_went_too(e) {
            return Ok(Kept::Changed);
        }
        Ok(Kept::Live)
    }

    /// Whether the file has a name that is not a kept version in `qpath`.
    /// Kept versions of other commands count as outside: this one can't see
    /// who changed the file through them.
    fn named_outside(&mut self, saved: &libc::stat) -> io::Result<bool> {
        if saved.st_nlink == 1 {
            return Ok(false);
        }
        let own = match &mut self.own {
            Some(own) => own,
            none => none.insert(count_names(self.qpath)?),
        };
        Ok(own.get(&(saved.st_dev, saved.st_ino)) != Some(&saved.st_nlink))
    }

    /// The effects that name `path`, in order.
    fn naming(&self, path: &str) -> &[&'a Effect] {
        self.effects.get(path).map_or(&[], Vec::as_slice)
    }

    /// Whether `e` names a database: by its name, or because the command
    /// touched a file that SQLite keeps beside it. The kept file can't say
    /// so any more once it is empty.
    fn database(&self, e: &Effect) -> bool {
        companions(e).is_some_and(|(path, beside)| {
            crate::database::named_like_one(&path)
                || beside.iter().any(|name| !self.naming(name).is_empty())
        })
    }

    /// Whether a journal with content stood beside the database `e` names
    /// before the command, and the command took it away. A program that went
    /// on writing to the database has finished that journal's transaction
    /// since. Back at its name, the journal would make SQLite undo the
    /// transaction, and every later one with it. So such a database is no
    /// file that goes back as it is now.
    ///
    /// A journal that the command made is no reason, however it was made: it
    /// belongs to the command's new database, and it never goes back.
    fn journal_went_too(&self, e: &Effect) -> bool {
        let Some((_, [_, _, journal])) = companions(e) else {
            return true;
        };
        let mut steps = self
            .naming(&journal)
            .iter()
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
}

fn stat(path: &Path) -> io::Result<Option<libc::stat>> {
    sys::stat_at(libc::AT_FDCWD, &cstr(path.as_os_str())?)
}

/// How many names in `folder` each file there has.
fn count_names(folder: &Path) -> io::Result<HashMap<names::Inode, u64>> {
    let mut names = HashMap::new();
    for entry in fs::read_dir(folder)? {
        if let Some(file) = stat(&entry?.path())? {
            *names.entry((file.st_dev, file.st_ino)).or_default() += 1;
        }
    }
    Ok(names)
}

/// The name of each companion of the file that `e` names, as records
/// write it.
fn companions(e: &Effect) -> Option<(PathBuf, [String; 3])> {
    let path = journal::path(&e.path).ok()?;
    let [_, wal, shm, journal] = crate::database::members(&path);
    Some((path, [wal, shm, journal].map(|p| journal::display(&p))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// The plain definitions: go through every effect.
    fn plain_database(e: &Effect, effects: &[Effect]) -> bool {
        companions(e).is_some_and(|(path, beside)| {
            crate::database::named_like_one(&path)
                || effects
                    .iter()
                    .any(|other| beside.contains(&other.path) || beside.contains(&other.path2))
        })
    }
    fn plain_journal(e: &Effect, effects: &[Effect]) -> bool {
        let Some((_, [_, _, journal])) = companions(e) else {
            return true;
        };
        let steps: Vec<_> = effects
            .iter()
            .filter(|other| other.path == journal || other.path2 == journal)
            .filter(|other| !matches!(other.op.as_str(), "blocked" | "not protected"))
            .collect();
        let Some(first) = steps.first() else {
            return false;
        };
        let stood = first.op != "create"
            && first.note.kept != "created earlier"
            && if first.path == journal {
                first.note.before.as_ref().is_none_or(|s| s.size > 0)
            } else {
                first.note.before2.as_ref().is_some_and(|s| s.size > 0)
            };
        stood
            && steps.iter().any(|other| {
                ["delete", "expired", "rename", "exchange"].contains(&other.op.as_str())
            })
    }

    fn effect() -> impl Strategy<Value = Effect> {
        let op = prop::sample::select(vec![
            "create", "modify", "delete", "rename", "exchange", "blocked", "expired",
        ]);
        let name = || {
            prop::sample::select(vec![
                "/a",
                "/a",
                "/a-journal",
                "/a-journal",
                "/a-wal",
                "/b.db",
                "/b",
                "/b-shm",
                "/%Z1",
            ])
        };
        let size = || prop::option::of(0..2i64);
        (op, name(), name(), size(), size(), 0..6u8).prop_map(|(op, a, b, size, size2, kept)| {
            let state = |size: i64| State {
                size,
                ..names::tests::state(1)
            };
            let mut note = journal::Detail {
                before: size.map(state),
                before2: size2.map(state),
                ..journal::Detail::default()
            };
            if kept == 0 {
                note.kept = "created earlier".into();
            }
            let two = matches!(op, "rename" | "exchange");
            Effect {
                seq: 1,
                time_ns: 0,
                pid: 0,
                op: op.into(),
                path: a.into(),
                path2: if two { b.into() } else { String::new() },
                quarantine: String::new(),
                flags: 0,
                note,
                fault: None,
            }
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2048))]

        #[test]
        fn a_database_and_its_journal_are_found_like_in_every_effect(
            effects in proptest::collection::vec(effect(), 1..8),
        ) {
            let versions = Versions::new(Path::new("/q"), &effects);
            for e in &effects {
                prop_assert_eq!(versions.database(e), plain_database(e, &effects));
                prop_assert_eq!(versions.journal_went_too(e), plain_journal(e, &effects));
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn a_name_outside_the_store_is_found_like_by_reading_the_folder(
            links in proptest::collection::vec((0..4usize, any::<bool>()), 0..10),
        ) {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("target/saqta-tests")
                .join(format!("kept-{}-{}", sys::pid(), journal::now()));
            let (qpath, outside) = (dir.join("q"), dir.join("outside"));
            fs::create_dir_all(&qpath).unwrap();
            fs::create_dir(&outside).unwrap();
            for file in 0..4 {
                fs::write(qpath.join(file.to_string()), "x").unwrap();
            }
            for (i, (file, inside)) in links.iter().enumerate() {
                let folder = if *inside { &qpath } else { &outside };
                let link = folder.join(format!("link-{i}"));
                fs::hard_link(qpath.join(file.to_string()), link).unwrap();
            }
            let mut versions = Versions::new(&qpath, &[]);
            for file in 0..4 {
                let saved = stat(&qpath.join(file.to_string())).unwrap().unwrap();
                let expected = links.iter().any(|(link, inside)| *link == file && !inside);
                prop_assert_eq!(versions.named_outside(&saved).unwrap(), expected);
            }
            fs::remove_dir_all(&dir).unwrap();
        }
    }
}
