//! What an undo waits for on the disk, and when (decision 0071). It syncs in
//! groups, so that the wait doesn't grow with the number of files.
use super::*;
use std::{io::Read, os::unix::fs::MetadataExt, time::Duration};

/// How long a line of `recovery.log` can wait for its sync.
const GROUP: Duration = Duration::from_millis(100);
/// Up to this many files are synced one by one.
const FEW: usize = 8;

/// `recovery.log`: which path each displaced version comes from.
pub(super) struct MovedLog {
    file: File,
    /// The first line of this run is on the disk.
    begun: bool,
    /// When the oldest line that is not synced was written.
    waiting: Option<Instant>,
}

impl MovedLog {
    pub(super) fn open(folder: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(folder.join("recovery.log"))?;
        Ok(Self {
            file,
            begun: false,
            waiting: None,
        })
    }
    /// Before `path` is moved aside, or copied, to `serial`.
    pub(super) fn write(&mut self, serial: u64, path: &Path, state: &State) -> io::Result<()> {
        writeln!(
            self.file,
            "{serial}\t{}\t{}",
            journal::display(path),
            serde_json::to_string(state).map_err(io::Error::other)?
        )?;
        self.waiting.get_or_insert_with(Instant::now);
        if self.begun {
            self.sync_if_due()
        } else {
            self.begun = true;
            self.sync()
        }
    }
    pub(super) fn sync_if_due(&mut self) -> io::Result<()> {
        match self.waiting {
            Some(since) if since.elapsed() >= GROUP => self.sync(),
            _ => Ok(()),
        }
    }
    pub(super) fn sync(&mut self) -> io::Result<()> {
        if self.waiting.is_some() {
            sys::sync_data(&self.file)?;
            self.waiting = None;
        }
        Ok(())
    }
}

/// Files with new bytes that are not synced yet.
pub(super) struct Written {
    /// An open folder on the filesystem that most of them are on, and that
    /// filesystem.
    folder: File,
    device: u64,
    files: Vec<(names::Inode, File)>,
    /// One open file for each filesystem, once there are more than a few.
    filesystems: BTreeMap<u64, File>,
}

impl Written {
    pub(super) fn new(folder: &Path) -> io::Result<Self> {
        let folder = File::open(folder)?;
        Ok(Self {
            device: folder.metadata()?.dev(),
            folder,
            files: Vec::new(),
            filesystems: BTreeMap::new(),
        })
    }
    pub(super) fn add(&mut self, file: File) -> io::Result<()> {
        let state = file.metadata()?;
        let inode = (state.dev(), state.ino());
        if self.files.iter().any(|(seen, _)| *seen == inode) {
            return Ok(());
        }
        // Nobody can run a program while it is open for writing.
        let file = File::open(format!("/proc/self/fd/{}", file.as_raw_fd())).unwrap_or(file);
        self.files.push((inode, file));
        if self.files.len() > FEW || !self.filesystems.is_empty() {
            for ((device, _), file) in std::mem::take(&mut self.files) {
                if self.filesystems.contains_key(&device) {
                    continue;
                }
                if self.device == device {
                    self.filesystems.insert(device, self.folder.try_clone()?);
                } else {
                    self.filesystems.insert(device, file);
                }
            }
        }
        Ok(())
    }
    pub(super) fn sync(&mut self) -> io::Result<()> {
        for (_, file) in &self.files {
            sys::sync_file(file)?;
        }
        for file in self.filesystems.values() {
            sys::sync_filesystem(file)?;
        }
        self.files.clear();
        self.filesystems.clear();
        Ok(())
    }
}

impl Undo {
    /// Everything this undo wrote reaches the disk. The command can count as
    /// undone after this, and not before.
    pub(super) fn settle(&mut self, r: &journal::Record) -> io::Result<()> {
        if let Some(from) = self.earlier_run {
            self.check_earlier_run(r, from)?;
        }
        self.moved.sync()?;
        if let Some(notes) = &self.notes {
            sys::sync_data(notes)?;
        }
        let synced = self.written.sync();
        if synced.is_err() {
            // The system forgets bytes that it failed to write, and the next
            // sync says nothing. Written again, they wait for that one.
            for (path, (before, source)) in std::mem::take(&mut self.wrote) {
                if self.is_restored(&path, &before).unwrap_or(false)
                    && self.same_bytes(&path, &source, &before).unwrap_or(false)
                {
                    let _ = self.write_over(&path, &source, &before);
                }
            }
        }
        synced
    }
    /// The file still has the state that the undo gave it.
    fn is_restored(&self, path: &Path, before: &State) -> io::Result<bool> {
        Ok(self.state(path)?.is_some_and(|now| {
            now.mode == before.mode
                && now.size == before.size
                && (now.mtime, now.mtime_ns) == (before.mtime, before.mtime_ns)
        }))
    }
    /// An earlier run wrote files in place and stopped before it synced
    /// them. After a kill they are whole. After a power cut one can be
    /// empty or cut short, although the log says it was written: then it has
    /// the time that the undo gave it, but not the bytes. Write such a file
    /// again; what is there goes to the recovery folder. A file with another
    /// time has a newer change, and stays.
    fn check_earlier_run(&mut self, r: &journal::Record, from: u64) -> io::Result<()> {
        for (path, (before, source)) in self.written_since(r, from)? {
            let Some(now) = self.state(&path)? else {
                continue;
            };
            if now.mode != before.mode
                || (now.mtime, now.mtime_ns) != (before.mtime, before.mtime_ns)
                || self.state(&source)?.is_none()
            {
                continue;
            }
            let whole = now.size == before.size && self.same_bytes(&path, &source, &before)?;
            if !whole {
                self.keep_copy(&path, &now)?;
                self.output.line(format_args!(
                    "{}: written again: its bytes had not reached the disk",
                    journal::display(&path)
                ));
            }
            if !whole {
                self.write_over(&path, &source, &before)?;
            } else if let Ok(file) = self.open(&path, libc::O_RDONLY) {
                self.written.add(file)?;
            }
            self.wrote.insert(path, (before, source));
        }
        // Names that no effect of the command has.
        let others: Vec<_> = (self.recovery.repaired_aliases.iter())
            .chain(self.recovery.origins.iter())
            .map(|(path, _)| path.clone())
            .collect();
        for path in others {
            let regular = |s: &State| s.mode & libc::S_IFMT == libc::S_IFREG;
            if self.state(&path)?.as_ref().is_some_and(regular)
                && let Ok(file) = self.open(&path, libc::O_RDONLY)
            {
                self.written.add(file)?;
            }
        }
        Ok(())
    }
    /// Where the files are now whose old bytes the effects from `from` on
    /// put back in place: each with its state and the kept bytes.
    fn written_since(
        &self,
        r: &journal::Record,
        from: u64,
    ) -> io::Result<BTreeMap<PathBuf, (State, PathBuf)>> {
        let mut files = BTreeMap::new();
        for e in applied_effects(r).rev() {
            reverse_names(&mut files, e)?;
            let path = journal::path(&e.path)?;
            let source = match e.op.as_str() {
                "modify" if !e.quarantine.is_empty() => self.qpath.join(&e.quarantine),
                "size" => self.backup_path.join(format!("size-{}", e.seq)),
                "delete" => {
                    files.remove(&path);
                    continue;
                }
                _ => continue,
            };
            files.remove(&path);
            if let Some(before) = &e.note.before
                && e.seq >= from
                && !self.recovery.changed_preimages.contains(&e.seq)
                && !self.lost_prefixes.contains(&e.seq)
            {
                files.insert(path, (before.clone(), source));
            }
        }
        Ok(files)
    }
    fn open(&self, path: &Path, flags: i32) -> io::Result<File> {
        let at = self.parent(path)?;
        sys::open_at(
            at.fd.as_raw_fd(),
            &at.name,
            flags | libc::O_NOFOLLOW | libc::O_NONBLOCK,
            0,
        )
        .map(File::from)
    }
    fn same_bytes(&self, path: &Path, source: &Path, before: &State) -> io::Result<bool> {
        // One that can't be read can't be compared. It stays.
        let Ok(mut now) = self.open(path, libc::O_RDONLY) else {
            return Ok(true);
        };
        let mut kept = self
            .open(source, libc::O_RDONLY)?
            .take(before.size.unsigned_abs());
        let (mut a, mut b) = (vec![0; 64 * 1024], Vec::new());
        loop {
            let n = kept.read(&mut a)?;
            b.resize(n, 0);
            match now.read_exact(&mut b) {
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
                result => result?,
            }
            if a[..n] != b[..] {
                return Ok(false);
            }
            if n == 0 {
                return Ok(true);
            }
        }
    }
    /// Copy what is at `path` to the recovery folder, logged like a
    /// displaced version.
    fn keep_copy(&mut self, path: &Path, state: &State) -> io::Result<()> {
        self.recovery.serial += 1;
        let serial = self.recovery.serial;
        self.moved.write(serial, path, state)?;
        self.save_state()?;
        let from = self.parent(path)?;
        let to = self.parent(&self.backup_path.join(serial.to_string()))?;
        Self::copy_tree(from.fd.as_raw_fd(), &from.name, to.fd.as_raw_fd(), &to.name)
    }
    fn write_over(&mut self, path: &Path, source: &Path, before: &State) -> io::Result<()> {
        let mut kept = self
            .open(source, libc::O_RDONLY)?
            .take(before.size.unsigned_abs());
        let mut file = self.open(path, libc::O_WRONLY)?;
        if io::copy(&mut kept, &mut file)? != before.size.unsigned_abs() {
            return Err(io::Error::other("short recovery write; source retained"));
        }
        file.set_len(before.size.unsigned_abs())?;
        sys::metadata_fd(file.as_raw_fd(), before.mode, before.mtime, before.mtime_ns)?;
        self.written.add(file)
    }
}
