//! Which folder stands for which (decision 0074).
//!
//! An undo or a hold makes a removed folder again, and a hold leaves one
//! standing that its command made again (decision 0069). The new folder has
//! another identity. `undo-folders.log` says which one it stands for, by
//! identity and not by name, so later renames don't matter. Each line is one
//! folder. Written twice, a line says the same: a resumed undo may do that.
use super::*;
use std::io::{Read, Write};

const LOG: &str = "undo-folders.log";

/// One folder, whatever it is called.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct Folder {
    dev: u64,
    ino: u64,
    birth: Option<(i64, u32)>,
    generation: Option<u32>,
}

impl Folder {
    pub(crate) fn of(state: &State) -> Self {
        Self {
            dev: state.dev,
            ino: state.ino,
            birth: state.incarnation.birth,
            generation: state.incarnation.generation,
        }
    }
    /// Whether both can be one folder. A generation that could not be read
    /// says nothing: a folder without read permission has none.
    pub(crate) fn is(&self, other: &Self) -> bool {
        fn agree<T: PartialEq>(a: Option<T>, b: Option<T>) -> bool {
            a.zip(b).is_none_or(|(a, b)| a == b)
        }
        (self.dev, self.ino) == (other.dev, other.ino)
            && agree(self.birth, other.birth)
            && agree(self.generation, other.generation)
    }
    pub(super) fn number(&self) -> (u64, u64) {
        (self.dev, self.ino)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct Line {
    new: Folder,
    old: Folder,
}

/// The whole record, by the number of the new folder.
#[derive(Default)]
pub(super) struct Stands(HashMap<(u64, u64), Vec<Line>>);

impl Stands {
    pub(super) fn read(home: &Path) -> Result<Self> {
        let mut stands = Self::default();
        for line in read_lines(&home.join(LOG))? {
            stands.0.entry(line.new.number()).or_default().push(line);
        }
        Ok(stands)
    }
    fn olds(&self, new: Folder) -> impl Iterator<Item = Folder> {
        let lines = self.0.get(&new.number()).into_iter().flatten();
        lines
            .filter(move |line| line.new.is(&new))
            .map(|line| line.old)
    }
    /// Whether an undo or a hold made this folder, or left it standing.
    pub(super) fn has(&self, folder: &State) -> bool {
        self.olds(Folder::of(folder)).next().is_some()
    }
    /// `now` and every folder that it stands for, also through several steps.
    pub(super) fn all(&self, now: &State) -> impl Iterator<Item = Folder> {
        let mut open = vec![Folder::of(now)];
        let mut seen = HashSet::new();
        std::iter::from_fn(move || {
            while let Some(folder) = open.pop() {
                if seen.insert(folder) {
                    open.extend(self.olds(folder));
                    return Some(folder);
                }
            }
            None
        })
    }
    /// Whether `now` is the folder `left`, or stands for it.
    pub(super) fn leads(&self, now: &State, left: &State) -> bool {
        let left = Folder::of(left);
        self.all(now).any(|folder| folder.is(&left))
    }
    /// When the first of these folders was made, in nanoseconds.
    pub(super) fn first_made(&self, now: &State) -> Option<i128> {
        let made = self.all(now).map(|folder| folder.birth);
        let made: Option<Vec<_>> = made.collect();
        let ns = |(sec, ns): (i64, u32)| i128::from(sec) * 1_000_000_000 + i128::from(ns);
        made?.into_iter().map(ns).min()
    }
}

/// The lines of the record. A last line without its end is one that a full
/// disk or a power cut stopped: it says nothing.
fn read_lines(path: &Path) -> Result<Vec<Line>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| journal::display(path)),
    };
    bytes[..whole(&bytes)]
        .split(|&b| b == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| Ok(journal::parse_json(path, line)?))
        .collect()
}

/// Where the last whole line ends.
fn whole(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |at| at + 1)
}

/// Whether `file` is still the one at `path`.
fn in_place(file: &File, path: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let (open, there) = (file.metadata()?, fs::metadata(path));
    Ok(there.is_ok_and(|there| (open.dev(), open.ino()) == (there.dev(), there.ino())))
}

/// The record, open to add lines. While it is open, gc leaves the file alone.
pub(crate) struct Log(File);

impl Log {
    pub(crate) fn open(home: &Path) -> io::Result<Self> {
        let path = home.join(LOG);
        loop {
            let mut file = OpenOptions::new()
                .read(true)
                .append(true)
                .create(true)
                .mode(0o600)
                .open(&path)?;
            // A line that was cut off must not run into the next one. When
            // another undo has the file open, it has looked already.
            if sys::flock_exclusive(file.as_raw_fd(), true).is_ok() {
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes)?;
                if whole(&bytes) < bytes.len() {
                    file.set_len(whole(&bytes) as u64)?;
                }
            }
            // gc holds the file only while it puts a new one in its place.
            sys::flock_shared(file.as_raw_fd())?;
            if in_place(&file, &path)? {
                return Ok(Self(file));
            }
        }
    }
    /// `new` stands for `old`.
    pub(crate) fn add(&mut self, new: &State, old: &State) -> io::Result<()> {
        let (new, old) = (Folder::of(new), Folder::of(old));
        if new.is(&old) {
            return Ok(());
        }
        let mut line = serde_json::to_vec(&Line { new, old }).map_err(io::Error::other)?;
        line.push(b'\n');
        self.0.write_all(&line)
    }
}

/// For gc: keep only what the undo of a command that is still there can ask.
/// `needed` are the folders that these commands recorded. Lines that are not
/// among `seen` came since the commands were read, and stay.
fn pruned(lines: &[Line], seen: &HashSet<Line>, needed: &HashSet<Folder>) -> Vec<Line> {
    let mut olds: HashMap<Folder, Folder> = HashMap::new();
    let mut replaced = HashSet::new();
    for line in lines.iter().filter(|line| seen.contains(line)) {
        olds.insert(line.new, line.old);
        replaced.insert(line.old);
    }
    let mut kept: Vec<Line> = Vec::new();
    // Each chain starts at a folder that nothing stands for. Those behind it
    // are gone, so only the ones that a command recorded have to stay.
    let fresh = lines.iter().filter(|line| !seen.contains(line));
    let ends: HashSet<Folder> = olds
        .keys()
        .filter(|new| !replaced.contains(new))
        .copied()
        .chain(fresh.clone().map(|line| line.old))
        .collect();
    for end in ends {
        let (mut from, mut at) = (end, end);
        let mut passed = HashSet::from([end]);
        while let Some(&old) = olds.get(&at) {
            if !passed.insert(old) {
                break;
            }
            at = old;
            if needed.contains(&old) {
                kept.push(Line { new: from, old });
                from = old;
            }
        }
    }
    kept.extend(fresh);
    kept
}

/// Drop the lines that no command needs any more. When a record can't be
/// read, everything stays.
pub(crate) fn prune(home: &Path) -> Result<()> {
    let path = home.join(LOG);
    let seen: HashSet<Line> = read_lines(&path)?.into_iter().collect();
    if seen.is_empty() {
        return Ok(());
    }
    let mut needed = HashSet::new();
    for entry in fs::read_dir(home.join("cmd"))? {
        let folder = entry?.path();
        if folder.join("undone").exists() || !folder.join("meta").exists() {
            continue;
        }
        let meta: journal::Meta = journal::read_json(&folder.join("meta"))?;
        let mut need = |state: &State| {
            if state.directory() {
                needed.insert(Folder::of(state));
            }
        };
        for e in journal::read_effects(&folder)? {
            [e.note.before, e.note.before2]
                .iter()
                .flatten()
                .for_each(&mut need);
        }
        let posts = journal::post_states(&folder)?.known;
        posts.values().flatten().for_each(&mut need);
        if let Some((_, posts)) = crate::hold::restored(home, meta.id)? {
            posts.values().flatten().for_each(&mut need);
        }
    }
    let file = journal::private_file(&path)?;
    if sys::flock_exclusive(file.as_raw_fd(), true).is_err() || !in_place(&file, &path)? {
        // An undo is adding lines. The next collection is soon enough.
        return Ok(());
    }
    let lines = read_lines(&path)?;
    let kept = pruned(&lines, &seen, &needed);
    if kept.len() == lines.len() {
        return Ok(());
    }
    let mut text = Vec::new();
    for line in kept {
        serde_json::to_writer(&mut text, &line)?;
        text.push(b'\n');
    }
    let next = path.with_extension(format!("tmp-{}-{}", sys::pid(), journal::now()));
    let mut new = journal::private_file(&next)?;
    new.write_all(&text)?;
    sys::sync_file(&new)?;
    fs::rename(next, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn folder(ino: u64) -> State {
        let mut state = names::tests::state(ino);
        state.mode = libc::S_IFDIR | 0o755;
        state.incarnation.birth = Some((ino as i64, 0));
        state.incarnation.generation = Some(1);
        state
    }
    fn stands(lines: &[Line]) -> Stands {
        let mut stands = Stands::default();
        for line in lines {
            stands.0.entry(line.new.number()).or_default().push(*line);
        }
        stands
    }

    #[test]
    fn a_folder_with_a_reused_number_is_another_one() {
        let (mut reused, mut hidden) = (folder(1), folder(1));
        reused.incarnation.birth = Some((9, 9));
        assert!(!Folder::of(&reused).is(&Folder::of(&folder(1))));
        hidden.incarnation.generation = None;
        assert!(Folder::of(&hidden).is(&Folder::of(&folder(1))));
    }

    proptest! {
        /// Each new folder stands for one that was there before it.
        #[test]
        fn pruning_keeps_every_answer_that_a_command_can_ask(
            olds in proptest::collection::vec((0..100usize, any::<bool>()), 0..12),
            needed in proptest::collection::hash_set(0..14u64, 0..6),
            added in 0..4usize,
        ) {
            // Folder k + 1 stands for a folder that nothing stands for yet.
            let mut free: Vec<u64> = vec![0, 13];
            let mut lines = Vec::new();
            for (k, (at, fresh)) in olds.iter().enumerate() {
                let new = k as u64 + 1;
                if *fresh || free.is_empty() {
                    free.push(new);
                    continue;
                }
                let old = free.swap_remove(at % free.len());
                lines.push(Line { new: Folder::of(&folder(new)), old: Folder::of(&folder(old)) });
                free.push(new);
            }
            let known = lines.len().saturating_sub(added);
            let seen: HashSet<Line> = lines[..known].iter().copied().collect();
            let wanted = needed.iter().map(|&n| Folder::of(&folder(n))).collect();
            let kept = pruned(&lines, &seen, &wanted);
            prop_assert!(kept.len() <= lines.len());
            let (before, after) = (stands(&lines), stands(&kept));
            for &now in &free {
                for &old in &needed {
                    let (now, old) = (folder(now), folder(old));
                    prop_assert_eq!(after.leads(&now, &old), before.leads(&now, &old));
                }
            }
            if added == 0 && needed.is_empty() {
                prop_assert!(kept.is_empty());
            }
        }
    }
}
