//! Paths that reach procfs, resolved as the traced thread sees them
//! (docs/decisions/0036).
//!
//! The ordinary resolver runs openat2 in Saqta's own context. There `self`
//! and `thread-self` name Saqta's process, and RESOLVE_IN_ROOT refuses the
//! magic links of a process (root, cwd, exe and fd/N) with EXDEV. When a
//! lookup lands on procfs or fails that way, `resolve` walks the path again
//! one component at a time: `self` becomes the traced thread's process, and a
//! magic link is opened to reach the object the kernel would reach. Paths that
//! never touch procfs never come here, so they cost no extra system calls.
use super::{MAX_SYMLINKS, ResolutionRoot, Resolved, context::entry, cstr};
use crate::sys;
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    ffi::{CString, OsStr},
    fmt, fs, io,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Component, Path, PathBuf},
    sync::OnceLock,
};

/// Why a procfs lookup ended without an entry to capture.
#[derive(Debug)]
pub(super) enum Outcome {
    /// A pipe, socket, terminal, anonymous inode or a file with no name left:
    /// no file data can be lost through it.
    Nameless,
    /// A missing component, at this path in Saqta's view.
    Missing(PathBuf),
    /// Saqta couldn't establish the object. These are the paths the call can
    /// mean, for the deny floor.
    Unknown {
        readings: Vec<PathBuf>,
        reason: String,
    },
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Nameless => write!(f, "no file name"),
            Self::Missing(_) => write!(f, "{}", io::Error::from_raw_os_error(libc::ENOENT)),
            Self::Unknown { reason, .. } => write!(f, "procfs path: {reason}"),
        }
    }
}

impl std::error::Error for Outcome {}

impl Outcome {
    fn error(self) -> io::Error {
        let kind = match self {
            Self::Missing(_) => io::ErrorKind::NotFound,
            _ => io::ErrorKind::Other,
        };
        io::Error::new(kind, self)
    }
    pub(super) fn of(error: &io::Error) -> Option<&Self> {
        error.get_ref()?.downcast_ref()
    }
    /// The paths a call that Saqta couldn't follow can mean.
    pub(super) fn readings(&self) -> &[PathBuf] {
        match self {
            Self::Unknown { readings, .. } => readings,
            _ => &[],
        }
    }
}

/// Saqta's procfs: its device and where it is mounted.
struct Proc {
    dev: u64,
    mounts: Vec<PathBuf>,
}

fn proc() -> Option<&'static Proc> {
    static PROC: OnceLock<Option<Proc>> = OnceLock::new();
    PROC.get_or_init(|| {
        let dev = fs::metadata("/proc/self").ok()?.dev();
        let text = fs::read("/proc/self/mountinfo").ok()?;
        let mut proc = Proc {
            dev,
            mounts: Vec::new(),
        };
        for line in text.split(|&b| b == b'\n') {
            let fields: Vec<&[u8]> = line.split(|&b| b == b' ').collect();
            let Some(dash) = fields.iter().position(|f| *f == b"-") else {
                continue;
            };
            if fields.get(dash + 1) != Some(&b"proc".as_slice()) || fields.len() < 5 {
                continue;
            }
            let Some(device) = std::str::from_utf8(fields[2])
                .ok()
                .and_then(|d| d.split_once(':'))
                .and_then(|(a, b)| Some(libc::makedev(a.parse().ok()?, b.parse().ok()?)))
            else {
                continue;
            };
            if device == dev {
                proc.mounts
                    .push(PathBuf::from(OsStr::from_bytes(&unescape(fields[4]))));
            }
        }
        // The longest mount point first, so a nested one wins.
        proc.mounts
            .sort_by_key(|m| std::cmp::Reverse(m.as_os_str().len()));
        Some(proc)
    })
    .as_ref()
}

/// mountinfo escapes space, tab, newline and backslash as \ooo.
fn unescape(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        if field[i] == b'\\'
            && let Some(code) = field
                .get(i + 1..i + 4)
                .and_then(|o| std::str::from_utf8(o).ok())
                .and_then(|o| u8::from_str_radix(o, 8).ok())
        {
            out.push(code);
            i += 4;
        } else {
            out.push(field[i]);
            i += 1;
        }
    }
    out
}

/// The folder `fd` is in a procfs, Saqta's or another namespace's. Only
/// anonymous devices (major 0) can be, so a disk path never pays. The answer
/// is kept per device and mount, so each mount costs one statfs.
pub(super) fn reaches(fd: &OwnedFd, dev: u64, mount: Option<u64>) -> bool {
    thread_local! {
        static SEEN: RefCell<HashMap<(u64, Option<u64>), bool>> = RefCell::new(HashMap::new());
    }
    if libc::major(dev) != 0 {
        return false;
    }
    SEEN.with_borrow_mut(|seen| *seen.entry((dev, mount)).or_insert_with(|| is_procfs(fd)))
}

fn is_procfs(fd: &OwnedFd) -> bool {
    // An unknown type walks the careful way: the walk handles any folder.
    !matches!(sys::fs_type(fd.as_raw_fd()), Ok(t) if t != libc::PROC_SUPER_MAGIC)
}

/// The traced thread lives in another mount or PID namespace.
pub(super) fn foreign(tid: u32) -> bool {
    process(tid).is_err()
}

/// A lookup Saqta couldn't complete, with the paths it can mean. It keeps
/// the error's kind, so a missing path stays one.
pub(super) fn unknown(tid: u32, requested: &Path, error: io::Error) -> io::Error {
    let outcome = Outcome::Unknown {
        readings: text_readings(tid, &lexical(requested)),
        reason: error.to_string(),
    };
    io::Error::new(error.kind(), outcome)
}

fn fd_path(fd: &OwnedFd) -> io::Result<PathBuf> {
    fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))
}

fn link_text(dir: &OwnedFd, name: &CString) -> io::Result<Vec<u8>> {
    let link = sys::open_at(dir.as_raw_fd(), name, libc::O_PATH | libc::O_NOFOLLOW, 0)?;
    sys::read_pinned_symlink(link.as_raw_fd())
}

fn numeric(part: &[u8]) -> bool {
    !part.is_empty() && part.iter().all(u8::is_ascii_digit)
}

/// A magic link: every symlink in a process folder is one (root, cwd, exe,
/// fd/N, map_files, ns), in /proc/<pid> and in /proc/<pid>/task/<tid>.
fn magic(position: &[Vec<u8>]) -> bool {
    position.first().is_some_and(|pid| numeric(pid))
}

/// The traced thread's process, when it shares Saqta's mount and PID
/// namespaces. Elsewhere its PID numbers and mounts can mean other things.
fn process(tid: u32) -> Result<u32, String> {
    for ns in ["mnt", "pid"] {
        let theirs = fs::read_link(format!("/proc/{tid}/ns/{ns}")).map_err(|e| e.to_string())?;
        if theirs != fs::read_link(format!("/proc/self/ns/{ns}")).map_err(|e| e.to_string())? {
            return Err(format!("another {ns} namespace"));
        }
    }
    let status = fs::read_to_string(format!("/proc/{tid}/status")).map_err(|e| e.to_string())?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("Tgid:")?.trim().parse().ok())
        .ok_or_else(|| "missing Tgid".into())
}

fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::from("/");
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => out.push(name),
            _ => {}
        }
    }
    out
}

/// One walk from a starting directory, component by component.
struct Walk<'a> {
    root: &'a ResolutionRoot,
    proc: &'static Proc,
    tid: u32,
    /// The traced thread's process, looked up when the walk first needs it.
    tgid: Option<u32>,
    /// The walk passed through Saqta's procfs.
    touched: bool,
    parts: VecDeque<Vec<u8>>,
    requests: Vec<PathBuf>,
    readings: Vec<PathBuf>,
    links: usize,
}

pub(super) fn resolve(
    root: &ResolutionRoot,
    base: &Path,
    path: &OsStr,
    follow: bool,
    tid: u32,
) -> io::Result<Resolved> {
    walk(root, base, path, follow, tid).0
}

/// A lookup that failed with ENOENT in Saqta's view, as
/// `/proc/self/task/<tid>` of another process's thread does. The walk decides;
/// a path that never reaches procfs keeps its original error.
pub(super) fn resolve_missing(
    root: &ResolutionRoot,
    base: &Path,
    path: &OsStr,
    follow: bool,
    tid: u32,
    original: io::Error,
) -> io::Result<Resolved> {
    match walk(root, base, path, follow, tid) {
        (Err(_), false) => Err(original),
        (result, _) => result,
    }
}

fn walk(
    root: &ResolutionRoot,
    base: &Path,
    path: &OsStr,
    follow: bool,
    tid: u32,
) -> (io::Result<Resolved>, bool) {
    let requested = lexical(&base.join(path));
    let Some(proc) = proc() else {
        let reason = "procfs is unavailable".into();
        let readings = text_readings(tid, &requested);
        return (Err(Outcome::Unknown { readings, reason }.error()), true);
    };
    let start = if Path::new(path).is_absolute() {
        root.fd.try_clone()
    } else {
        base.strip_prefix(&root.path)
            .map_err(io::Error::other)
            .and_then(|relative| {
                let relative = if relative.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    relative
                };
                sys::open_target_parent(root.fd.as_raw_fd(), &cstr(relative.as_os_str())?)
            })
    };
    let start = match start {
        Ok(start) => start,
        Err(error) => return (Err(error), false),
    };
    let mut walk = Walk {
        root,
        proc,
        tid,
        tgid: None,
        touched: false,
        parts: path
            .as_bytes()
            .split(|&b| b == b'/')
            .filter(|p| !p.is_empty())
            .map(<[u8]>::to_vec)
            .collect(),
        requests: vec![requested.clone()],
        readings: vec![requested],
        links: 0,
    };
    let result = walk
        .run(start, follow)
        .map_err(|error| match Outcome::of(&error) {
            Some(_) => error,
            None => {
                let mut readings = std::mem::take(&mut walk.readings);
                readings.extend(text_readings(tid, &readings[0].clone()));
                Outcome::Unknown {
                    readings,
                    reason: error.to_string(),
                }
                .error()
            }
        });
    (result, walk.touched)
}

impl Walk<'_> {
    fn run(&mut self, mut dir: OwnedFd, follow: bool) -> io::Result<Resolved> {
        while let Some(part) = self.parts.pop_front() {
            let last = self.parts.is_empty();
            match part.as_slice() {
                b"." => {}
                b".." => dir = self.up(dir)?,
                _ => {
                    let name = cstr(OsStr::from_bytes(&part))?;
                    if last && !follow {
                        return self.entry(dir, name);
                    }
                    let (stat, _, _) = sys::stat_capture_at(dir.as_raw_fd(), &name)?;
                    self.touched |= stat.is_some_and(|s| s.st_dev == self.proc.dev);
                    let Some(stat) = stat else {
                        if last {
                            return self.entry(dir, name);
                        }
                        let mut missing = fd_path(&dir)?.join(OsStr::from_bytes(&part));
                        missing.extend(self.parts.iter().map(|p| OsStr::from_bytes(p)));
                        return Err(Outcome::Missing(missing).error());
                    };
                    match stat.st_mode & libc::S_IFMT {
                        libc::S_IFLNK => {
                            self.links += 1;
                            if self.links > MAX_SYMLINKS {
                                return Err(io::Error::from_raw_os_error(libc::ELOOP));
                            }
                            if let Some(object) = self.link(&dir, &part, &name)? {
                                if last {
                                    return self.object(object);
                                }
                                dir = object;
                            }
                        }
                        libc::S_IFDIR if !last => {
                            dir = sys::open_at(
                                dir.as_raw_fd(),
                                &name,
                                libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW,
                                0,
                            )?;
                        }
                        _ if !last => return Err(io::Error::from_raw_os_error(libc::ENOTDIR)),
                        _ => return self.entry(dir, name),
                    }
                    continue;
                }
            }
            if last {
                return self.object(dir);
            }
        }
        self.object(dir)
    }

    fn tgid(&mut self) -> io::Result<u32> {
        if let Some(tgid) = self.tgid {
            return Ok(tgid);
        }
        let tgid = process(self.tid).map_err(io::Error::other)?;
        self.tgid = Some(tgid);
        Ok(tgid)
    }

    /// `..`, which stays at the traced root as the kernel's does.
    fn up(&self, dir: OwnedFd) -> io::Result<OwnedFd> {
        let here = sys::stat_fd(dir.as_raw_fd())?;
        let root = sys::stat_fd(self.root.fd.as_raw_fd())?;
        if (here.st_dev, here.st_ino) == (root.st_dev, root.st_ino) {
            return Ok(dir);
        }
        sys::open_at(dir.as_raw_fd(), c"..", libc::O_PATH | libc::O_DIRECTORY, 0)
    }

    /// Where `dir` is below Saqta's procfs root, or None when it isn't there.
    fn position(&self, dir: &OwnedFd) -> io::Result<Option<Vec<Vec<u8>>>> {
        let here = sys::stat_fd(dir.as_raw_fd())?;
        if here.st_dev != self.proc.dev {
            if libc::major(here.st_dev) == 0 && is_procfs(dir) {
                return Err(io::Error::other("another procfs instance"));
            }
            return Ok(None);
        }
        let path = fd_path(dir)?;
        let below = self
            .proc
            .mounts
            .iter()
            .find_map(|m| path.strip_prefix(m).ok())
            .ok_or_else(|| io::Error::other("procfs directory outside its mount"))?;
        Ok(Some(below.iter().map(|p| p.as_bytes().to_vec()).collect()))
    }

    /// Follow one symlink. Returns the object a magic link reaches, or None
    /// after queueing an ordinary link's target.
    fn link(&mut self, dir: &OwnedFd, part: &[u8], name: &CString) -> io::Result<Option<OwnedFd>> {
        let position = self.position(dir)?;
        if let Some(position) = &position {
            self.touched = true;
            let own = position.is_empty() && matches!(part, b"self" | b"thread-self");
            if own || magic(position) {
                // PID numbers and mounts mean what Saqta sees only when the
                // thread shares its namespaces.
                let tgid = self.tgid()?;
                if part == b"self" && position.is_empty() {
                    self.parts.push_front(tgid.to_string().into_bytes());
                    return Ok(None);
                }
                if own {
                    for p in [self.tid.to_string(), "task".into(), tgid.to_string()] {
                        self.parts.push_front(p.into_bytes());
                    }
                    return Ok(None);
                }
                return self.magic(dir, name).map(Some);
            }
        }
        let target = link_text(dir, name)?;
        self.requests
            .push(fd_path(dir)?.join(OsStr::from_bytes(part)));
        for p in target.split(|&b| b == b'/').filter(|p| !p.is_empty()).rev() {
            self.parts.push_front(p.to_vec());
        }
        if target.starts_with(b"/") {
            return self.root.fd.try_clone().map(Some);
        }
        dir.try_clone().map(Some)
    }

    /// Open a magic link: the kernel hands Saqta the object it points to.
    fn magic(&mut self, dir: &OwnedFd, name: &CString) -> io::Result<OwnedFd> {
        let text = link_text(dir, name).ok();
        if let Some(text) = &text
            && text.starts_with(b"/")
        {
            let mut reading = PathBuf::from(OsStr::from_bytes(text));
            reading.extend(self.parts.iter().map(|p| OsStr::from_bytes(p)));
            self.readings.push(lexical(&reading));
        }
        match sys::open_at(dir.as_raw_fd(), name, libc::O_PATH, 0) {
            Ok(object) => Ok(object),
            // A socket can't be opened through its link. Its text says what it is.
            Err(_) if text.as_ref().is_some_and(|t| !t.starts_with(b"/")) => {
                Err(Outcome::Nameless.error())
            }
            Err(e) => Err(e),
        }
    }

    /// The entry `name` in `dir`.
    fn entry(&self, dir: OwnedFd, name: CString) -> io::Result<Resolved> {
        let mut resolved = entry(dir, name)?;
        resolved.requests = self.requests.clone();
        Ok(resolved)
    }

    /// The object a magic link reached, found again by its name in Saqta's
    /// view so capture can pin its folder. A pipe, socket, device or file with
    /// no name left has nothing to keep. A file whose opening name is gone but
    /// which has other names can't be found again: it is not protected.
    fn object(&self, object: OwnedFd) -> io::Result<Resolved> {
        let stat = sys::stat_fd(object.as_raw_fd())?;
        let kind = stat.st_mode & libc::S_IFMT;
        if !matches!(kind, libc::S_IFREG | libc::S_IFDIR | libc::S_IFLNK) {
            return Err(Outcome::Nameless.error());
        }
        let path = fd_path(&object)?;
        // A file with no name left can't lose data through its link. One
        // whose link text says " (deleted)" may still have other names: the
        // literal name must then be that file, or the call is not protected.
        if !path.is_absolute() || stat.st_nlink == 0 {
            return Err(Outcome::Nameless.error());
        }
        let removed = path.as_os_str().as_bytes().ends_with(b" (deleted)");
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            // The root folder itself: no call through it can lose file data.
            return Err(Outcome::Nameless.error());
        };
        let top = sys::open_at(libc::AT_FDCWD, c"/", libc::O_PATH | libc::O_DIRECTORY, 0)?;
        let relative = parent.strip_prefix("/").map_err(io::Error::other)?;
        let relative = if relative.as_os_str().is_empty() {
            Path::new(".")
        } else {
            relative
        };
        let dir = sys::open_restore_parent(top.as_raw_fd(), &cstr(relative.as_os_str())?)?;
        let resolved = self.entry(dir, cstr(name)?)?;
        if !resolved
            .stat
            .as_ref()
            .is_some_and(|s| (s.st_dev, s.st_ino) == (stat.st_dev, stat.st_ino))
        {
            return Err(io::Error::other(if removed {
                "the name it was opened by is gone, and the file has other names"
            } else {
                "the object changed during lookup"
            }));
        }
        Ok(resolved)
    }
}

/// What a path through a process's root, cwd or descriptor can mean, from its
/// text, when Saqta can't walk it: the deny floor checks every reading.
fn text_readings(tid: u32, requested: &Path) -> Vec<PathBuf> {
    let parts: Vec<&[u8]> = requested
        .as_os_str()
        .as_bytes()
        .split(|&b| b == b'/')
        .filter(|p| !p.is_empty())
        .collect();
    let mut readings = vec![requested.to_owned()];
    for i in 0..parts.len() {
        let Some((process, link, tail)) = link_in(tid, &parts[i..]) else {
            continue;
        };
        let rest: PathBuf = parts[i + tail..]
            .iter()
            .map(|p| OsStr::from_bytes(p))
            .collect();
        if link == "root" {
            readings.push(lexical(&Path::new("/").join(&rest)));
        }
        if let Ok(target) = fs::read_link(format!("/proc/{process}/{link}")) {
            readings.push(lexical(&target.join(&rest)));
        }
    }
    readings
}

/// A process link at the start of `parts`: the process, the link below
/// /proc/<process>, and how many parts it spans.
fn link_in(tid: u32, parts: &[&[u8]]) -> Option<(String, String, usize)> {
    let fd = |n: &[u8]| format!("fd/{}", String::from_utf8_lossy(n));
    match parts {
        [b"dev", b"fd", n, ..] if numeric(n) => Some((tid.to_string(), fd(n), 3)),
        [b"dev", b"stdin", ..] => Some((tid.to_string(), "fd/0".into(), 2)),
        [b"dev", b"stdout", ..] => Some((tid.to_string(), "fd/1".into(), 2)),
        [b"dev", b"stderr", ..] => Some((tid.to_string(), "fd/2".into(), 2)),
        [_, pid, rest @ ..] if numeric(pid) || *pid == b"self" || *pid == b"thread-self" => {
            let process = if numeric(pid) {
                String::from_utf8_lossy(pid).into_owned()
            } else {
                tid.to_string()
            };
            let (rest, skipped) = match rest {
                [b"task", t, rest @ ..] if numeric(t) => (rest, 4),
                _ => (rest, 2),
            };
            match rest {
                [link @ (b"root" | b"cwd"), ..] => Some((
                    process,
                    String::from_utf8_lossy(link).into_owned(),
                    skipped + 1,
                )),
                [b"fd", n, ..] if numeric(n) => Some((process, fd(n), skipped + 2)),
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magic_links_are_the_links_of_a_process_or_thread_folder() {
        let pos = |parts: &[&str]| -> Vec<Vec<u8>> {
            parts.iter().map(|p| p.as_bytes().to_vec()).collect()
        };
        assert!(magic(&pos(&["12"])));
        assert!(magic(&pos(&["12", "fd"])));
        assert!(magic(&pos(&["12", "task", "13"])));
        assert!(magic(&pos(&["12", "task", "13", "fd"])));
        assert!(!magic(&pos(&[])));
        assert!(!magic(&pos(&["net"])));
    }

    #[test]
    fn readings_cover_a_process_root_and_dev_fd() {
        let readings = text_readings(1, Path::new("/proc/self/root/etc/x"));
        assert!(readings.contains(&PathBuf::from("/etc/x")), "{readings:?}");
        let readings = text_readings(1, &lexical(Path::new("/proc/77/task/78/root/a/../b")));
        assert!(readings.contains(&PathBuf::from("/b")), "{readings:?}");
        let parts: Vec<&[u8]> = vec![b"proc", b"self", b"task", b"9", b"fd", b"4", b"x"];
        assert_eq!(link_in(9, &parts), Some(("9".into(), "fd/4".into(), 6)));
        assert_eq!(
            link_in(9, &[b"dev", b"stdout"]),
            Some(("9".into(), "fd/1".into(), 2))
        );
        assert_eq!(link_in(9, &[b"home", b"u", b"root"]), None);
    }

    #[test]
    fn mountinfo_escapes_decode() {
        assert_eq!(unescape(br"/a\040b"), b"/a b");
        assert_eq!(unescape(br"/a\\"), br"/a\\");
    }
}
