//! Task identity, memory and filesystem context. Every context call starts a new epoch.
use super::{procfs, *};
use std::os::unix::fs::{FileExt, MetadataExt};

pub(super) struct ResolutionRoot {
    pub(super) fd: Rc<OwnedFd>,
    pub(super) path: PathBuf,
}
impl ResolutionRoot {
    pub(super) fn new(pid: u32) -> io::Result<Self> {
        let fd = sys::open_at(
            libc::AT_FDCWD,
            &cstr(OsStr::new(&format!("/proc/{pid}/root")))?,
            libc::O_PATH | libc::O_DIRECTORY,
            0,
        )?;
        let path = fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))?;
        Ok(Self {
            fd: Rc::new(fd),
            path,
        })
    }
    pub(super) fn resolve(
        &self,
        pid: u32,
        dirfd: i32,
        path: &OsStr,
        follow: bool,
    ) -> io::Result<Resolved> {
        let base_path = if path.as_bytes().starts_with(b"/") {
            self.path.clone()
        } else {
            let base = if dirfd == libc::AT_FDCWD {
                format!("/proc/{pid}/cwd")
            } else {
                format!("/proc/{pid}/fd/{dirfd}")
            };
            let base = sys::open_at(
                libc::AT_FDCWD,
                &cstr(OsStr::new(&base))?,
                libc::O_PATH | libc::O_DIRECTORY,
                0,
            )?;
            fs::read_link(format!("/proc/self/fd/{}", base.as_raw_fd()))?
        };
        resolve_from(self, &base_path, path, follow, 0, pid)
    }
}
pub(super) struct Base {
    pub(super) dir: i32,
    pub(super) fd: Rc<OwnedFd>,
    pub(super) path: PathBuf,
    pub(super) stat: libc::stat,
    pub(super) mount: Option<u64>,
}
pub(super) struct TaskContext {
    pub(super) pid: u32,
    stat: File,
    pub(super) pidfd: Option<OwnedFd>,
    pub(super) start: u64,
    pub(super) mem: Option<File>,
    pub(super) root: Option<ResolutionRoot>,
    pub(super) cwd: Option<Base>,
}
impl TaskContext {
    pub(super) fn new(pid: u32) -> io::Result<Self> {
        let stat = File::open(format!("/proc/{pid}/stat"))?;
        let start = Self::start(&stat)?;
        let pidfd = sys::pidfd_open(pid).ok();
        #[cfg(debug_assertions)]
        let pidfd = if std::env::var_os("SAQTA_TEST_NO_PIDFD").is_some_and(|s| s == "1") {
            None
        } else {
            pidfd
        };
        Ok(Self {
            pid,
            pidfd,
            stat,
            start,
            mem: None,
            root: None,
            cwd: None,
        })
    }
    fn start(stat: &File) -> io::Result<u64> {
        let mut bytes = [0u8; 4096];
        let n = stat.read_at(&mut bytes, 0)?;
        let end = bytes[..n]
            .iter()
            .rposition(|&b| b == b')')
            .ok_or_else(|| io::Error::other("task exited during identity check"))?;
        bytes[end + 1..n]
            .split(|b| b.is_ascii_whitespace())
            .filter(|s| !s.is_empty())
            .nth(19)
            .ok_or_else(|| io::Error::other("short task identity"))
            .and_then(|bytes| std::str::from_utf8(bytes).map_err(io::Error::other))
            .and_then(|text| text.parse().map_err(io::Error::other))
    }
    fn live(&self, pid: u32) -> bool {
        if self.pid != pid {
            return false;
        }
        if let Some(fd) = &self.pidfd {
            let mut watch = [libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            }];
            return sys::poll(&mut watch, 0) == 0;
        }
        Self::start(&self.stat).is_ok_and(|start| start == self.start)
    }
}
pub(super) struct TaskCache {
    pub(super) eligible: Option<u32>,
    pub(super) task: Option<TaskContext>,
}
impl TaskCache {
    pub(super) fn invalidate(&mut self, pid: u32) {
        self.task = None;
        self.eligible = Some(pid);
    }
    pub(super) fn take(&mut self, pid: u32) -> io::Result<TaskContext> {
        if let Some(task) = self.task.take()
            && task.live(pid)
        {
            return Ok(task);
        }
        TaskContext::new(pid)
    }
    pub(super) fn prune(&mut self) {
        if self.task.as_ref().is_some_and(|task| !task.live(task.pid)) {
            self.task = None;
        }
    }
    pub(super) fn put(&mut self, task: TaskContext) {
        if self.eligible == Some(task.pid) {
            self.task = Some(task);
        }
    }
}
pub(super) struct NotificationResolver {
    pub(super) pid: u32,
    pub(super) root: Option<ResolutionRoot>,
    pub(super) root_display: Option<PathBuf>,
    pub(super) base: Option<Base>,
}
pub(super) fn requested_path(pid: u32, dir: i32, path: &OsStr) -> PathBuf {
    if path.is_empty() {
        return PathBuf::from("<empty pathname>");
    }
    let anchor = if Path::new(path).is_absolute() {
        format!("/proc/{pid}/root")
    } else if dir == libc::AT_FDCWD {
        format!("/proc/{pid}/cwd")
    } else {
        format!("/proc/{pid}/fd/{dir}")
    };
    let Ok(base) = fs::read_link(anchor) else {
        return PathBuf::from(path);
    };
    let bytes = path.as_bytes();
    let start = bytes
        .iter()
        .position(|&byte| byte != b'/')
        .unwrap_or(bytes.len());
    base.join(OsStr::from_bytes(&bytes[start..]))
}
impl NotificationResolver {
    pub(super) fn new(pid: u32) -> Self {
        Self {
            pid,
            root: None,
            root_display: None,
            base: None,
        }
    }
    pub(super) fn resolve(&mut self, dir: i32, path: &OsStr, follow: bool) -> io::Result<Resolved> {
        let mut bytes = path.as_bytes();
        while let Some(rest) = bytes.strip_prefix(b"./") {
            bytes = rest;
        }
        if !bytes.is_empty() && bytes != b"." && bytes != b".." && !bytes.contains(&b'/') {
            if self.base.as_ref().is_none_or(|base| base.dir != dir) {
                let proc = if dir == libc::AT_FDCWD {
                    format!("/proc/{}/cwd", self.pid)
                } else {
                    format!("/proc/{}/fd/{dir}", self.pid)
                };
                let fd = sys::open_at(
                    libc::AT_FDCWD,
                    &cstr(OsStr::new(&proc))?,
                    libc::O_PATH | libc::O_DIRECTORY,
                    0,
                )?;
                let name = fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))?;
                let (stat, mount) = sys::stat_mount_fd(fd.as_raw_fd())?;
                self.base = Some(Base {
                    dir,
                    fd: Rc::new(fd),
                    path: name,
                    stat,
                    mount,
                });
            }
            if self.root_display.is_none() {
                self.root_display = Some(fs::read_link(format!("/proc/{}/root", self.pid))?);
            }
            // A folder in procfs takes the slow path: names there depend on who looks.
            if let (Some(base), Some(root)) = (&self.base, &self.root_display)
                && !procfs::reaches(&base.fd, base.stat.st_dev, base.mount)
            {
                base.path.strip_prefix(root).map_err(io::Error::other)?;
                let fd = &base.fd;
                let parent = &base.stat;
                let name = cstr(OsStr::from_bytes(bytes))?;
                let (stat, mount, birth) = sys::stat_capture_at(fd.as_raw_fd(), &name)?;
                if !follow
                    || !stat
                        .as_ref()
                        .is_some_and(|s| s.st_mode & libc::S_IFMT == libc::S_IFLNK)
                {
                    let mut canonical = base.path.clone();
                    if parent.st_nlink == 0
                        && let Some(b) =
                            canonical.as_os_str().as_bytes().strip_suffix(b" (deleted)")
                    {
                        canonical = PathBuf::from(OsString::from_vec(b.to_vec()));
                    }
                    return Ok(Resolved {
                        parent: Rc::clone(fd),
                        name,
                        path: canonical.join(OsStr::from_bytes(bytes)),
                        mount: if stat.is_some() { mount } else { base.mount },
                        stat,
                        requests: if parent.st_nlink == 0 {
                            vec![base.path.join(path)]
                        } else {
                            Vec::new()
                        },
                        parent_dev: parent.st_dev,
                        birth,
                        incarnation: std::cell::Cell::new(None),
                    });
                }
            }
        }
        if self.root.is_none() {
            self.root = Some(ResolutionRoot::new(self.pid)?);
        }
        self.root
            .as_ref()
            .ok_or_else(|| io::Error::other("missing pinned root"))?
            .resolve(self.pid, dir, path, follow)
    }
}
pub fn resolve(pid: u32, dirfd: i32, path: &OsStr, follow: bool) -> io::Result<Resolved> {
    NotificationResolver::new(pid).resolve(dirfd, path, follow)
}
/// The entry `name` in the pinned folder `parent`, named in Saqta's view.
pub(super) fn entry(parent: OwnedFd, name: CString) -> io::Result<Resolved> {
    let (stat, mount, birth) = sys::stat_capture_at(parent.as_raw_fd(), &name)?;
    let (parent_stat, parent_mount) = sys::stat_mount_fd(parent.as_raw_fd())?;
    entry_in(
        parent,
        parent_stat,
        parent_mount,
        name,
        (stat, mount, birth),
    )
}
fn entry_in(
    parent: OwnedFd,
    parent_stat: libc::stat,
    parent_mount: Option<u64>,
    name: CString,
    (stat, mount, birth): sys::CaptureStat,
) -> io::Result<Resolved> {
    let mut canonical = fs::read_link(format!("/proc/self/fd/{}", parent.as_raw_fd()))?;
    if parent_stat.st_nlink == 0 {
        let bytes = canonical.as_os_str().as_bytes();
        if let Some(b) = bytes.strip_suffix(b" (deleted)") {
            canonical = PathBuf::from(OsString::from_vec(b.to_vec()));
        }
    }
    Ok(Resolved {
        parent: Rc::new(parent),
        path: canonical.join(OsStr::from_bytes(name.as_bytes())),
        name,
        mount: if stat.is_some() { mount } else { parent_mount },
        stat,
        requests: Vec::new(),
        parent_dev: parent_stat.st_dev,
        birth,
        incarnation: std::cell::Cell::new(None),
    })
}
fn resolve_from(
    root: &ResolutionRoot,
    base_path: &Path,
    path: &OsStr,
    follow: bool,
    depth: usize,
    tid: u32,
) -> io::Result<Resolved> {
    if depth > MAX_SYMLINKS {
        return Err(io::Error::from_raw_os_error(libc::ELOOP));
    }
    let bytes = path.as_bytes();
    if bytes.is_empty() {
        return Err(io::Error::from_raw_os_error(libc::ENOENT));
    }
    let raw = path.as_bytes();
    let raw = &raw[raw.iter().position(|&b| b != b'/').unwrap_or(raw.len())..];
    let raw = if raw.is_empty() { b".".as_slice() } else { raw };
    let end = raw.iter().rposition(|&b| b != b'/').map_or(0, |n| n + 1);
    let raw = if end == 0 {
        b".".as_slice()
    } else {
        &raw[..end]
    };
    let (parent, last) = match raw.iter().rposition(|&b| b == b'/') {
        Some(i) => (&raw[..i], &raw[i + 1..]),
        None => (b".".as_slice(), raw),
    };
    let base_relative = base_path
        .strip_prefix(&root.path)
        .map_err(io::Error::other)?;
    let parent_path = base_relative.join(OsStr::from_bytes(parent));
    // RESOLVE_IN_ROOT refuses a process's magic links with EXDEV, and in
    // procfs `self` names Saqta: both walk again as the traced thread would.
    let parent = match sys::open_target_parent(root.fd.as_raw_fd(), &cstr(parent_path.as_os_str())?)
    {
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
            return procfs::resolve(root, base_path, path, follow, tid);
        }
        // In another namespace `self` and PID numbers mean other things in
        // Saqta's view, so a failed lookup carries what the path can mean.
        Err(e) if procfs::foreign(tid) => {
            return Err(procfs::unknown(tid, &base_path.join(path), e));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return procfs::resolve_missing(root, base_path, path, follow, tid, e);
        }
        parent => parent?,
    };
    let (parent_stat, parent_mount) = sys::stat_mount_fd(parent.as_raw_fd())?;
    if procfs::reaches(&parent, parent_stat.st_dev, parent_mount) {
        return procfs::resolve(root, base_path, path, follow, tid);
    }
    let requested = base_path.join(OsStr::from_bytes(raw));
    let name = cstr(OsStr::from_bytes(last))?;
    let found = sys::stat_capture_at(parent.as_raw_fd(), &name)?;
    let mut result = entry_in(parent, parent_stat, parent_mount, name, found)?;
    result.requests = vec![requested];
    if follow
        && result
            .stat
            .as_ref()
            .is_some_and(|s| s.st_mode & libc::S_IFMT == libc::S_IFLNK)
    {
        let target = fs::read_link(result.proc_path())?;
        let mut followed = if target.is_absolute() {
            resolve_from(root, &root.path, target.as_os_str(), true, depth + 1, tid)?
        } else {
            let base = result
                .path
                .parent()
                .ok_or_else(|| io::Error::other("missing symlink parent"))?;
            resolve_from(root, base, target.as_os_str(), true, depth + 1, tid)?
        };
        followed.requests.extend(result.requests);
        followed.requests.push(result.path);
        return Ok(followed);
    }
    Ok(result)
}

/// Proof that a lookup failed: a component of the path was missing, and no
/// folder on the way gained the name the path needs next while the call ran
/// (docs/decisions/0037). A folder deleted or moved away stays off the path
/// unless a name appears in a watched ancestor, so only that defeats it.
pub(super) struct MissingParent {
    watch: OwnedFd,
    missing: PathBuf,
    names: Vec<(i32, Vec<u8>)>,
}
impl MissingParent {
    pub(super) fn watch(pid: u32, requested: &Path) -> Option<Self> {
        Self::watch_from(pid, requested.parent()?)
    }

    /// The entry itself vanished after Saqta found it in the pinned folder
    /// `parent`, as when two processes remove one tree. The call that follows
    /// fails unless the name comes back.
    pub(super) fn watch_entry(pid: u32, path: &Path, parent: &OwnedFd) -> Option<Self> {
        let pinned = sys::stat_fd(parent.as_raw_fd()).ok()?;
        let named = fs::symlink_metadata(path.parent()?).ok()?;
        if (pinned.st_dev, pinned.st_ino) != (named.dev(), named.ino()) {
            return None;
        }
        Self::watch_from(pid, path)
    }

    fn watch_from(pid: u32, first: &Path) -> Option<Self> {
        // Seccomp CONTINUE does not return the syscall result. A watched missing
        // component can establish ENOENT even for an unlink, which leaves no
        // target entry to observe. Leave ambiguous lookups as possible loss.
        if !first.is_absolute()
            || fs::read_link(format!("/proc/{pid}/ns/mnt")).ok()?
                != fs::read_link("/proc/self/ns/mnt").ok()?
        {
            return None;
        }
        let mut missing = first;
        let (parent, original) = loop {
            if !Self::absent(missing) {
                return None;
            }
            let parent = missing.parent()?;
            match fs::symlink_metadata(parent) {
                Ok(meta) if meta.is_dir() => break (parent, meta),
                Err(e) if e.kind() == io::ErrorKind::NotFound => missing = parent,
                _ => return None,
            }
        };
        if fs::canonicalize(parent).ok()? != parent {
            return None;
        }
        let watch = sys::inotify().ok()?;
        let mut names = Vec::new();
        let mut child = missing;
        for ancestor in parent.ancestors() {
            let wd = sys::watch_directory(
                watch.as_raw_fd(),
                &cstr(ancestor.as_os_str()).ok()?,
                libc::IN_CREATE | libc::IN_MOVED_TO,
            )
            .ok()?;
            names.push((wd, child.file_name()?.as_bytes().to_vec()));
            child = ancestor;
        }
        // Close the window between discovering the missing component and
        // registering the watches, before answering the notification.
        let current = fs::symlink_metadata(parent).ok()?;
        if !Self::absent(missing)
            || fs::canonicalize(parent).ok()? != parent
            || original.dev() != current.dev()
            || original.ino() != current.ino()
        {
            return None;
        }
        Some(Self {
            watch,
            missing: missing.to_owned(),
            names,
        })
    }

    fn absent(path: &Path) -> bool {
        fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    }

    pub(super) fn failed(&self) -> bool {
        Self::absent(&self.missing)
            && sys::entry_stayed_missing(self.watch.as_raw_fd(), &self.names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_parent_observation_keeps_a_transient_race_visible() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/saqta-tests");
        fs::create_dir_all(&fixtures).unwrap();
        let fixture = fixtures.join(format!(
            "missing-race-{}-{}",
            std::process::id(),
            journal::now()
        ));
        fs::create_dir(&fixture).unwrap();
        let missing = fixture.join("missing");
        let target = missing.join("file");

        let observed = MissingParent::watch(std::process::id(), &target).unwrap();
        fs::write(fixture.join("unrelated"), "unrelated").unwrap();
        assert!(observed.failed());

        let observed = MissingParent::watch(std::process::id(), &target).unwrap();
        fs::create_dir(&missing).unwrap();
        fs::write(&target, "raced in").unwrap();
        fs::remove_file(&target).unwrap();
        fs::remove_dir(&missing).unwrap();
        assert!(!observed.failed());
        fs::remove_file(fixture.join("unrelated")).unwrap();
        fs::remove_dir(fixture).unwrap();
    }

    // The proof survives a watched folder being deleted or moved away; only
    // the path's next name appearing in a watched folder defeats it.
    #[test]
    fn missing_parent_proof_survives_deleted_and_moved_folders() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/saqta-tests");
        fs::create_dir_all(&fixtures).unwrap();
        let fixture = fixtures.join(format!(
            "missing-moved-{}-{}",
            std::process::id(),
            journal::now()
        ));
        let tree = fixture.join("tree");
        let target = tree.join("sub/missing/file");
        let reset = || {
            let _ = fs::remove_dir_all(&fixture);
            fs::create_dir_all(tree.join("sub")).unwrap();
        };

        reset();
        let observed = MissingParent::watch(std::process::id(), &target).unwrap();
        fs::remove_dir(tree.join("sub")).unwrap();
        fs::remove_dir(&tree).unwrap();
        assert!(observed.failed(), "deleted folders keep the proof");

        reset();
        let observed = MissingParent::watch(std::process::id(), &target).unwrap();
        fs::rename(&tree, fixture.join("elsewhere")).unwrap();
        assert!(observed.failed(), "a folder moved away keeps the proof");

        reset();
        let observed = MissingParent::watch(std::process::id(), &target).unwrap();
        fs::remove_dir(tree.join("sub")).unwrap();
        fs::create_dir(tree.join("sub")).unwrap();
        assert!(!observed.failed(), "the next name appearing defeats it");

        reset();
        fs::create_dir_all(fixture.join("other/sub/missing")).unwrap();
        let observed = MissingParent::watch(std::process::id(), &target).unwrap();
        fs::remove_dir_all(&tree).unwrap();
        fs::rename(fixture.join("other"), &tree).unwrap();
        assert!(
            !observed.failed(),
            "a folder moved into the path defeats it"
        );
        fs::remove_dir_all(&fixture).unwrap();
    }
}
