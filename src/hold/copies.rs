//! The originals of the copies that a hold takes away (decision 0048).
//!
//! `cp notes w/n; rm notes` leaves the only copy of `notes` in `w`. A hold
//! that takes `w` away would take the content out of the project. So it looks
//! for a kept version with the same bytes, and puts that file back too. Only
//! files of the same size are read, each of them once for its hash. Those
//! with the same hash are compared byte by byte.
use super::*;
use std::{
    hash::{DefaultHasher, Hasher},
    io::Read,
};

/// A version of a file from before that the command deleted or changed.
struct Version<'r> {
    file: &'r State,
    from: Bytes,
}

/// Where the bytes of a version are. A file that grew has them in front.
enum Bytes {
    Store(PathBuf),
    Project(PathBuf),
}

/// The versions of one size.
#[derive(Default)]
struct Group<'r> {
    /// Those that nobody read yet.
    unread: Vec<Version<'r>>,
    by_hash: HashMap<u64, Vec<Version<'r>>>,
}

pub(super) struct Originals<'r> {
    root: i32,
    /// What the command left at its names.
    left: &'r Posts,
    /// Where the things are that the command made.
    made: HashMap<u64, PathBuf>,
    /// Where the files are now that the command wrote into.
    places: Files<PathBuf>,
    sizes: HashMap<i64, Group<'r>>,
    looked_at: BTreeSet<PathBuf>,
}

fn regular(state: &State) -> bool {
    state.mode & libc::S_IFMT == libc::S_IFREG
}

impl<'r> Originals<'r> {
    /// `effects` are those that the hold can reverse, in their order, and
    /// `older` the files from before. What `decision` could not hold itself
    /// is no original either.
    pub(super) fn new(
        root: i32,
        quarantine: &Path,
        effects: &[&'r Effect],
        decision: &Decision,
        left: &'r Posts,
        made: HashMap<u64, PathBuf>,
        older: &Files<()>,
    ) -> Result<Self> {
        let mut places = Files::default();
        for (name, state) in left {
            if let Some(state) = state.as_ref().filter(|state| regular(state)) {
                places.add(state.clone(), journal::path(name)?);
            }
        }
        let mut found = Self {
            root,
            left,
            made,
            places,
            sizes: HashMap::new(),
            looked_at: BTreeSet::new(),
        };
        // The next kept version of each file, from the last effect on.
        let mut next: HashMap<(u64, u64), (&State, PathBuf)> = HashMap::new();
        for e in effects.iter().rev() {
            let (name, replaced) = e.replaced();
            let Some(file) = replaced.filter(|file| regular(file)) else {
                continue;
            };
            let at = (file.dev, file.ino);
            let from = if !e.quarantine.is_empty() && e.op != "expired" {
                let kept = quarantine.join(&e.quarantine);
                next.insert(at, (file, kept.clone()));
                Bytes::Store(kept)
            } else if e.op == "size" {
                // Only bytes behind the old end are new.
                match next.get(&at).filter(|(later, _)| later.same_inode(file)) {
                    Some((_, kept)) => Bytes::Store(kept.clone()),
                    None => match found.places.find(file) {
                        Some(path) => Bytes::Project(path.clone()),
                        None => continue,
                    },
                }
            } else {
                continue;
            };
            // Nothing is lost with an empty file.
            if file.size > 0
                && older.find(file).is_some()
                && decision.could_hold(e, &journal::path(name)?)
            {
                let group = found.sizes.entry(file.size).or_default();
                group.unread.push(Version { file, from });
            }
        }
        Ok(found)
    }

    /// The hold reverses `e`. When that takes the content of a file away, the
    /// files from before that had the same content: each comes once.
    pub(super) fn of(&mut self, e: &Effect) -> Vec<&'r State> {
        let path = match e.op.as_str() {
            "create" => self.made.get(&e.seq),
            "modify" | "size" => e.note.before.as_ref().and_then(|f| self.places.find(f)),
            _ => None,
        };
        let Some(path) = path.filter(|path| !self.looked_at.contains(*path)).cloned() else {
            return Vec::new();
        };
        self.looked_at.insert(path.clone());
        let left = self.left.get(&journal::display(&path));
        let Some(size) = left
            .and_then(Option::as_ref)
            .filter(|state| regular(state))
            .map(|state| state.size)
        else {
            return Vec::new();
        };
        let taken = Bytes::Project(path);
        let root = self.root;
        let Some(group) = self.sizes.get_mut(&size) else {
            return Vec::new();
        };
        // What can't be read is equal to nothing. The hold's own copy of
        // such a file fails too, and then nothing is taken away.
        let Ok(hash) = taken.hash(root, size) else {
            return Vec::new();
        };
        let Some(versions) = group.read(root, size).get_mut(&hash) else {
            return Vec::new();
        };
        versions
            .extract_if(.., |version| {
                taken.equal(&version.from, root, size).unwrap_or(false)
            })
            .map(|version| version.file)
            .collect()
    }
}

impl<'r> Group<'r> {
    fn read(&mut self, root: i32, size: i64) -> &mut HashMap<u64, Vec<Version<'r>>> {
        for version in self.unread.drain(..) {
            if let Ok(hash) = version.from.hash(root, size) {
                self.by_hash.entry(hash).or_default().push(version);
            }
        }
        &mut self.by_hash
    }
}

impl Bytes {
    /// The file for its first `size` bytes. No link leads anywhere else.
    fn open(&self, root: i32, size: i64) -> io::Result<io::Take<fs::File>> {
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK;
        let text = |path: &Path| CString::new(path.as_os_str().as_bytes());
        let file = match self {
            Self::Store(path) => sys::open_at(libc::AT_FDCWD, &text(path)?, flags, 0)?,
            Self::Project(path) => {
                let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
                    return Err(io::Error::other("a file has a name"));
                };
                let folder = match folder.strip_prefix("/") {
                    Ok(folder) if folder.as_os_str().is_empty() => Path::new("."),
                    Ok(folder) => folder,
                    Err(e) => return Err(io::Error::other(e)),
                };
                let folder = sys::open_restore_parent(root, &text(folder)?)?;
                sys::open_at(folder.as_raw_fd(), &text(Path::new(name))?, flags, 0)?
            }
        };
        let file = fs::File::from(file);
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("not a regular file"));
        }
        Ok(file.take(u64::try_from(size).unwrap_or(0)))
    }

    fn hash(&self, root: i32, size: i64) -> io::Result<u64> {
        let mut file = self.open(root, size)?;
        let mut hash = DefaultHasher::new();
        let mut buffer = vec![0; BLOCK];
        loop {
            let n = fill(&mut file, &mut buffer)?;
            if n == 0 {
                break;
            }
            hash.write(&buffer[..n]);
        }
        if file.limit() > 0 {
            return Err(io::Error::other("shorter than its version"));
        }
        Ok(hash.finish())
    }

    fn equal(&self, other: &Self, root: i32, size: i64) -> io::Result<bool> {
        let (mut a, mut b) = (self.open(root, size)?, other.open(root, size)?);
        let (mut first, mut second) = (vec![0; BLOCK], vec![0; BLOCK]);
        loop {
            let n = fill(&mut a, &mut first)?;
            if n != fill(&mut b, &mut second)? || first[..n] != second[..n] {
                return Ok(false);
            }
            if n == 0 {
                return Ok(a.limit() == 0);
            }
        }
    }
}

const BLOCK: usize = 64 * 1024;

/// Read until `buffer` is full or the file ends.
fn fill(file: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buffer.len() {
        match file.read(&mut buffer[n..]) {
            Ok(0) => break,
            Ok(read) => n += read,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}
