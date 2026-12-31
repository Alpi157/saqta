//! Which folders stand for which when a release copies them (decision 0074).
//!
//! A release keeps a copy of each folder that it takes away, and its undo puts
//! that copy there. The copy stands for the folder that it was made from, so
//! an earlier command finds its folder again. What a person had put into the
//! folder is in the copy too. An earlier command only knows the folder, not
//! what is in it, so such a copy stands for none: plain undo then refuses.
use super::{below::entries, stands::*, *};

/// What earlier commands left.
#[derive(Default)]
struct Earlier {
    /// Folders by number, each with the end of its command.
    folders: HashMap<(u64, u64), Vec<(Folder, u64)>>,
    /// Versions of files. A copy keeps them, and no name decides.
    files: HashSet<Version>,
}

/// Mode, size and time.
type Version = (u32, i64, i64, i64);

fn version(state: &State) -> Version {
    (state.mode, state.size, state.mtime, state.mtime_ns)
}

impl Earlier {
    fn read(home: &Path, held: u64) -> Result<Self> {
        let mut earlier = Self::default();
        for entry in fs::read_dir(home.join("cmd"))? {
            let entry = entry?;
            let id = entry.file_name().to_str().and_then(|n| n.parse().ok());
            let folder = entry.path();
            let undone = folder.join("undone").exists();
            let Some(id) = id.filter(|id: &u64| *id < held && !undone) else {
                continue;
            };
            // A command that never ended counts from its start.
            let ended = match journal::read_json_optional::<journal::End>(&folder.join("end"))? {
                Some(end) => end.end_ns,
                None => journal::read_json::<journal::Meta>(&folder.join("meta"))?.start_ns,
            };
            let left = journal::post_states(&folder)?.known;
            // What its own hold left, too.
            let restored = crate::hold::restored(home, id)?.map(|(_, posts)| posts);
            for state in left
                .into_values()
                .chain(restored.into_iter().flatten().map(|(_, s)| s))
            {
                earlier.add(state, ended);
            }
        }
        Ok(earlier)
    }

    fn add(&mut self, state: Option<State>, ended: u64) {
        let Some(state) = state else {
            return;
        };
        if state.directory() {
            let folder = Folder::of(&state);
            let same = self.folders.entry(folder.number()).or_default();
            same.push((folder, ended));
        } else {
            self.files.insert(version(&state));
        }
    }

    /// The ends of the commands that left one of these folders.
    fn ends(&self, folders: impl Iterator<Item = Folder>) -> impl Iterator<Item = u64> {
        folders.flat_map(|folder| {
            let same = self.folders.get(&folder.number()).into_iter().flatten();
            same.filter(move |(other, _)| other.is(&folder))
                .map(|(_, ended)| *ended)
        })
    }
}

/// The copies of one release.
struct Copies<'a> {
    root: i32,
    stands: Stands,
    earlier: Earlier,
    /// By the number of the copy.
    made: HashMap<(u64, u64), &'a Copied>,
    /// Those that stand for the folder that they are a copy of.
    found: Vec<&'a Copied>,
}

impl Copies<'_> {
    /// Look at the copy at `path` and below it. Returns when the newest thing
    /// there that no command left came, in nanoseconds.
    fn look(&mut self, path: &Path, now: &State) -> io::Result<i128> {
        let mut newest = i128::MIN;
        for entry in entries(self.root, path)? {
            let came = if entry.now.directory() {
                self.look(&entry.path, &entry.now)?
            } else if self.earlier.files.contains(&version(&entry.now)) {
                i128::MIN
            } else {
                i128::from(entry.now.mtime) * 1_000_000_000 + i128::from(entry.now.mtime_ns)
            };
            newest = newest.max(came);
        }
        let Some(&copied) = self.made.get(&(now.dev, now.ino)) else {
            // Not from this copy: nothing says what it is.
            return Ok(i128::MAX);
        };
        let first = self.earlier.ends(self.stands.all(&copied.old)).min();
        if first.is_none_or(|end| newest <= i128::from(end) + crate::rotation::BIRTH_SLACK_NS) {
            self.found.push(copied);
        }
        // A folder that no command left can be a person's. It came when the
        // first one that it stands for was made.
        if first.is_none() {
            let made = self.stands.first_made(&copied.old);
            newest = newest.max(made.unwrap_or(i128::MAX));
        }
        Ok(newest)
    }
}

/// Note which of the folders in `made`, the copies at `tops` that the release
/// of command `held` keeps, stand for the ones that they were made from.
pub(crate) fn note(home: &Path, held: u64, tops: &[PathBuf], made: &[Copied]) -> Result<()> {
    if made.is_empty() {
        return Ok(());
    }
    let root = sys::open_at(libc::AT_FDCWD, c"/", libc::O_PATH | libc::O_DIRECTORY, 0)?;
    let mut copies = Copies {
        root: root.as_raw_fd(),
        stands: Stands::read(home)?,
        earlier: Earlier::read(home, held)?,
        made: made
            .iter()
            .map(|copy| ((copy.new.dev, copy.new.ino), copy))
            .collect(),
        found: Vec::new(),
    };
    for top in tops {
        if let Some(now) = journal::state(top)?.filter(State::directory) {
            copies.look(top, &now)?;
        }
    }
    let mut log = Log::open(home)?;
    for copy in copies.found {
        log.add(&copy.new, &copy.old)?;
    }
    Ok(())
}
