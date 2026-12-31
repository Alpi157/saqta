//! S writes plain files. Only the CLI opens SQLite, which is a rebuildable index.
mod reader;
use crate::{
    finals::Touched,
    liveness::{self, Life, Place},
    paths, sys,
};
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{DirBuilderExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .min(u64::MAX as u128) as u64
}
pub fn encode(bytes: &[u8]) -> String {
    if bytes
        .iter()
        .all(|&byte| (b' '..=b'~').contains(&byte) && byte != b'%')
        && let Ok(text) = std::str::from_utf8(bytes)
    {
        return text.to_owned();
    }
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if (b' '..=b'~').contains(&b) && b != b'%' {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}
/// The longest command text, in bytes, that a journal keeps for display.
pub const COMMAND_CAP: usize = 4096;
/// Journal text for a command: at most COMMAND_CAP bytes cut on a UTF-8
/// boundary, then " ... (N bytes)", percent-encoded like every meta.command.
pub fn command_text(bytes: &[u8]) -> String {
    if bytes.len() <= COMMAND_CAP {
        return encode(bytes);
    }
    let mut cut = COMMAND_CAP;
    // A UTF-8 character is at most four bytes, so at most three continuations.
    for _ in 0..3 {
        if bytes[cut] & 0xC0 == 0x80 {
            cut -= 1;
        }
    }
    let mut text = bytes[..cut].to_vec();
    text.extend_from_slice(format!(" ... ({} bytes)", bytes.len()).as_bytes());
    encode(&text)
}
/// A stored command as a person typed it. Text that isn't valid encoding
/// is shown as stored.
pub fn display_command(stored: &str) -> String {
    decode(stored).map_or_else(
        |_| stored.to_owned(),
        |bytes| String::from_utf8_lossy(&bytes).into_owned(),
    )
}
pub fn decode(text: &str) -> io::Result<Vec<u8>> {
    let bytes = text.as_bytes();
    if !bytes.contains(&b'%') {
        return Ok(bytes.to_vec());
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes
                .get(i + 1..i + 3)
                .ok_or_else(|| io::Error::other("short percent escape"))?;
            let hex = std::str::from_utf8(hex).map_err(io::Error::other)?;
            out.push(u8::from_str_radix(hex, 16).map_err(io::Error::other)?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Ok(out)
}
pub fn path(text: &str) -> io::Result<PathBuf> {
    Ok(PathBuf::from(OsString::from_vec(decode(text)?)))
}
pub fn display(p: &Path) -> String {
    encode(p.as_os_str().as_bytes())
}
pub fn parse_json<T: DeserializeOwned>(path: &Path, bytes: &[u8]) -> io::Result<T> {
    serde_json::from_slice(bytes)
        .map_err(|error| io::Error::other(format!("{}: {error}", display(path))))
}
pub fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    let bytes = fs::read(path)
        .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", display(path))))?;
    parse_json(path, &bytes)
}
pub fn read_json_optional<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => parse_json(path, &bytes).map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io::Error::new(
            error.kind(),
            format!("{}: {error}", display(path)),
        )),
    }
}
pub fn private_dir(p: &Path) -> io::Result<()> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(p)
}
pub fn private_file(p: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(p)
}
pub fn prepare(home: &Path) -> io::Result<()> {
    let fresh = !home.join("cmd").exists();
    for name in ["cmd", "q/main", "run", "logs"] {
        private_dir(&home.join(name))?;
    }
    if fresh {
        json_write(&home.join("gc-attempt"), &now())?;
        crate::sessions::start_complete(home)?;
        // Without it, stats says that its counts start late. A count is never
        // a reason to leave a command unprotected.
        let _ = crate::stats::ledger::begin(home);
    }
    private_file(&home.join("next-id"))?;
    Ok(())
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct State {
    pub mode: u32,
    pub dev: u64,
    pub ino: u64,
    pub size: i64,
    pub mtime: i64,
    pub mtime_ns: i64,
    #[serde(default)]
    pub incarnation: sys::Incarnation,
}
impl State {
    pub fn from_stat(s: &libc::stat) -> Self {
        Self {
            mode: s.st_mode,
            dev: s.st_dev,
            ino: s.st_ino,
            size: s.st_size,
            mtime: s.st_mtime,
            mtime_ns: s.st_mtime_nsec,
            incarnation: sys::Incarnation::default(),
        }
    }
    pub fn directory(&self) -> bool {
        self.mode & libc::S_IFMT == libc::S_IFDIR
    }
    pub fn same_inode(&self, other: &Self) -> bool {
        self.dev == other.dev
            && self.ino == other.ino
            && self.incarnation.available()
            && self.incarnation == other.incarnation
    }
    pub fn at(base: i32, name: &std::ffi::CStr, s: &libc::stat) -> Self {
        let mut state = Self::from_stat(s);
        state.incarnation = sys::incarnation_at(base, name, s);
        state
    }
}
pub fn state(p: &Path) -> io::Result<Option<State>> {
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(io::Error::other)?;
    state_at(libc::AT_FDCWD, &c)
}
pub fn state_at(base: i32, name: &std::ffi::CStr) -> io::Result<Option<State>> {
    sys::stat_at(base, name).map(|s| s.as_ref().map(|s| State::at(base, name, s)))
}
pub fn capture_state_at(base: i32, name: &std::ffi::CStr) -> io::Result<Option<State>> {
    let (stat, _, birth) = sys::stat_capture_at(base, name)?;
    Ok(stat.as_ref().map(|stat| {
        let mut state = State::from_stat(stat);
        state.incarnation = sys::Incarnation::captured(base, name, stat, birth);
        state
    }))
}
pub fn capture_state(path: &Path) -> io::Result<Option<State>> {
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    capture_state_at(libc::AT_FDCWD, &name)
}
/// Open a folder without following a link. `root` is the root folder. A
/// rename can make a path longer than the kernel takes at once, so a long one
/// is opened in several steps.
pub fn open_folder(root: i32, folder: &Path) -> io::Result<OwnedFd> {
    const MOST: usize = libc::PATH_MAX as usize - 1;
    let open = |from: i32, part: &Path| {
        let part = std::ffi::CString::new(part.as_os_str().as_bytes()).map_err(io::Error::other)?;
        sys::open_restore_parent(from, &part)
    };
    let mut rest = folder.strip_prefix("/").map_err(io::Error::other)?;
    if rest.as_os_str().is_empty() {
        return open(root, Path::new("."));
    }
    let mut at: Option<OwnedFd> = None;
    while !rest.as_os_str().is_empty() {
        let part = rest
            .ancestors()
            .find(|part| part.as_os_str().len() <= MOST)
            .filter(|part| !part.as_os_str().is_empty())
            .ok_or_else(|| io::Error::from_raw_os_error(libc::ENAMETOOLONG))?;
        let next = open(at.as_ref().map_or(root, AsRawFd::as_raw_fd), part)?;
        rest = rest.strip_prefix(part).map_err(io::Error::other)?;
        at = Some(next);
    }
    at.ok_or_else(|| io::Error::other("no folder to open"))
}
fn snapshot_state(root: i32, p: &Path) -> io::Result<Option<State>> {
    // Fault injection: a post-state Saqta can't read, as when the command
    // took away the permission to search a folder above the path.
    #[cfg(debug_assertions)]
    if let Some(suffix) = std::env::var_os("SAQTA_TEST_SNAPSHOT_FAIL")
        && !suffix.is_empty()
        && p.as_os_str().as_bytes().ends_with(suffix.as_bytes())
    {
        return Err(io::Error::from_raw_os_error(libc::EACCES));
    }
    let parent = p
        .parent()
        .ok_or_else(|| io::Error::other("missing snapshot parent"))?;
    let fd = match open_folder(root, parent) {
        Ok(fd) => fd,
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP)
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    let name = std::ffi::CString::new(
        p.file_name()
            .ok_or_else(|| io::Error::other("missing snapshot name"))?
            .as_bytes(),
    )
    .map_err(io::Error::other)?;
    capture_state_at(fd.as_raw_fd(), &name)
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Meta {
    pub id: u64,
    pub command: String,
    pub cwd: String,
    pub start_ns: u64,
    pub supervisor: i32,
    pub child: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// "claude" for a Claude Code agent command, "person" for a `!` command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// The file Claude Code's invocation tail writes the final cwd to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd_file: Option<String>,
    /// With the start times: what proves that a process with a recorded pid
    /// is still the recorded one (decision 0053). Older records have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<Place>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor_start: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_start: Option<u64>,
    /// The Saqta that ran the command. Records from before 0.1.0-alpha.1
    /// have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saqta_version: Option<String>,
}
/// Who started a supervised command, and the command text to journal instead
/// of the shell's argv. The wrapper passes it to the supervisor as one argument.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Origin {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd_file: Option<String>,
}
impl Origin {
    /// A person's own command: captured and undoable, never stopped or held.
    pub fn person(&self) -> bool {
        self.origin.as_deref() == Some("person")
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Detail {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lookup_failed: bool,
    pub before: Option<State>,
    pub before2: Option<State>,
    pub kept: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub git: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub regenerable: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agent_created: bool,
    /// Capture judged that tools don't rebuild this file, whatever its name or
    /// its folder says later (decisions 0061 and 0064). Neither this nor
    /// `regenerable` means that nobody judged it: then the name decides.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ordinary: bool,
    /// Start time of the process that recorded the effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid_start: Option<u64>,
}
/// What is wrong with the kept version of one entry (decision 0067).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Fault {
    /// Nothing is in the store under the entry's name.
    Missing,
    /// The file in the store is not the one that the entry describes.
    Other,
}
impl Fault {
    /// In a few words, after the name of the path.
    pub fn words(self) -> &'static str {
        match self {
            Self::Missing => "its kept version is gone from the store",
            Self::Other => "its kept version is not the file that the command removed",
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Effect {
    pub seq: u64,
    pub time_ns: u64,
    pub pid: u32,
    pub op: String,
    pub path: String,
    pub path2: String,
    pub quarantine: String,
    pub flags: u64,
    pub note: Detail,
    /// Found when the record is read, never written: the effect log has no
    /// field for it. It concerns this entry alone (decision 0067).
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub fault: Option<Fault>,
}
impl Effect {
    /// The path whose entry the call replaces or removes, and what was there.
    /// A call with two paths replaces the second.
    pub fn replaced(&self) -> (&str, Option<&State>) {
        if self.path2.is_empty() {
            (&self.path, self.note.before.as_ref())
        } else {
            (&self.path2, self.note.before2.as_ref())
        }
    }
    pub fn line(&self) -> io::Result<String> {
        Ok(format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            self.seq,
            self.time_ns,
            self.pid,
            self.op,
            self.path,
            self.path2,
            self.quarantine,
            self.flags,
            encode(
                serde_json::to_string(&self.note)
                    .map_err(io::Error::other)?
                    .as_bytes()
            )
        ))
    }
    fn parse(line: &str, source: &Path) -> Result<Self> {
        let invalid = || format!("{}: invalid effect line", display(source));
        let f: Vec<_> = line.split('\t').collect();
        if f.len() != 9 {
            bail!("{}", invalid());
        }
        Ok(Self {
            seq: f[0].parse().with_context(invalid)?,
            time_ns: f[1].parse().with_context(invalid)?,
            pid: f[2].parse().with_context(invalid)?,
            op: f[3].into(),
            path: f[4].into(),
            path2: f[5].into(),
            quarantine: f[6].into(),
            flags: f[7].parse().with_context(invalid)?,
            note: parse_json(source, &decode(f[8]).with_context(invalid)?)?,
            fault: None,
        })
    }
}
/// A change the rules left alone because it was the agent's own: which test
/// decided it and the commands it relied on (`agent-changes.json`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentChange {
    pub path: String,
    pub test: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<u64>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Post {
    pub path: String,
    pub state: Option<State>,
    /// Why Saqta could not read the path's state after the command. When
    /// set, `state` says nothing: the path is neither present nor absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unknown: Option<String>,
}
impl Post {
    /// The post-state of `p`, read from `root`. A path Saqta can't read is
    /// recorded as unknown with its reason (decision 0050).
    fn read(root: i32, p: &Path) -> Self {
        let (state, unknown) = match snapshot_state(root, p) {
            Ok(state) => (state, None),
            Err(e) if e.raw_os_error() == Some(libc::ENOTDIR) => (None, None),
            Err(e) => (None, Some(e.to_string())),
        };
        Self {
            path: display(p),
            state,
            unknown,
        }
    }
}
/// A command's post-states: the paths Saqta read, and the paths it could
/// not read, with the reason. A path is in at most one of the two.
#[derive(Clone, Debug, Default)]
pub struct PostStates {
    pub known: BTreeMap<String, Option<State>>,
    pub unknown: BTreeMap<String, String>,
    /// Paths whose state was only read when Saqta first looked at a command
    /// that never ended. Someone else may have changed them before that.
    pub late: BTreeSet<String>,
    /// Paths of a Claude Code edit that nobody reported, with what was there
    /// when Saqta closed the call. They are in `unknown` too: a person may
    /// have changed them before that (decision 0032).
    pub unreported: BTreeMap<String, Option<State>>,
}
impl PostStates {
    /// The call closed without a report: what it left is unknown.
    fn doubt(&mut self) {
        self.unreported = std::mem::take(&mut self.known);
        let reason = "Claude Code never reported this edit";
        let names = self.unreported.keys().cloned();
        self.unknown.extend(names.map(|name| (name, reason.into())));
    }
    fn insert(&mut self, post: Post) {
        match post.unknown {
            Some(reason) => {
                self.known.remove(&post.path);
                self.unknown.insert(post.path, reason);
            }
            None => {
                self.unknown.remove(&post.path);
                self.known.insert(post.path, post.state);
            }
        }
    }
}
#[derive(Serialize, Deserialize)]
pub struct End {
    pub status: i32,
    pub end_ns: u64,
}
fn json_temp(p: &Path, value: &impl Serialize) -> io::Result<(PathBuf, File)> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    let temp = p.with_extension(format!("tmp-{}-{}", sys::pid(), now()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    file.write_all(&bytes)?;
    Ok((temp, file))
}
pub fn json_write(p: &Path, value: &impl Serialize) -> io::Result<()> {
    let (temp, _file) = json_temp(p, value)?;
    fs::rename(temp, p)
}
pub fn synced_json_write(p: &Path, value: &impl Serialize) -> io::Result<()> {
    let (temp, file) = json_temp(p, value)?;
    sys::sync_file(&file)?;
    fs::rename(temp, p)
}
pub struct Journal {
    pub home: PathBuf,
    pub folder: PathBuf,
    pub quarantine: PathBuf,
    pub meta: Meta,
    effects: File,
    outcomes: File,
    positive_outcomes: Vec<u64>,
    effect_batch: String,
    /// The names in the effects, and where these things are in the end.
    touched: Touched,
    seq: u64,
    debug_fd: i32,
    notifications: Option<File>,
    pin_markers: BTreeMap<String, State>,
}
impl Journal {
    pub fn start(home: PathBuf, args: &[OsString], cwd: &Path, debug_fd: i32) -> io::Result<Self> {
        Self::start_session(home, args, cwd, debug_fd, None)
    }
    pub fn start_session(
        home: PathBuf,
        args: &[OsString],
        cwd: &Path,
        debug_fd: i32,
        session: Option<String>,
    ) -> io::Result<Self> {
        Self::start_origin(home, args, cwd, debug_fd, session, Origin::default())
    }
    pub fn start_origin(
        home: PathBuf,
        args: &[OsString],
        cwd: &Path,
        debug_fd: i32,
        session: Option<String>,
        origin: Origin,
    ) -> io::Result<Self> {
        prepare(&home)?;
        sys::debug_timestamp(debug_fd, b"id_begin");
        let mut next = private_file(&home.join("next-id"))?;
        let deadline = sys::monotonic_ms() + 5000;
        loop {
            match sys::flock_exclusive(next.as_raw_fd(), true) {
                Ok(()) => break,
                Err(e)
                    if e.raw_os_error() == Some(libc::EWOULDBLOCK)
                        && sys::monotonic_ms() < deadline =>
                {
                    sys::poll(&mut [], 10);
                }
                Err(e) => return Err(e),
            }
        }
        let mut text = String::new();
        next.read_to_string(&mut text)?;
        let id = if text.is_empty() {
            1
        } else {
            text.trim().parse::<u64>().map_err(io::Error::other)?
        };
        let following = id
            .checked_add(1)
            .ok_or_else(|| io::Error::other("command id exhausted"))?;
        next.seek(SeekFrom::Start(0))?;
        next.write_all(format!("{following}\n").as_bytes())?;
        let length = next.stream_position()?;
        next.set_len(length)?;
        sys::unlock(next.as_raw_fd());
        sys::debug_timestamp(debug_fd, b"id_end");
        sys::debug_timestamp(debug_fd, b"folders_begin");
        let folder = home.join("cmd").join(id.to_string());
        // Never reuse an existing folder, even if next-id was damaged.
        fs::DirBuilder::new().mode(0o700).create(&folder)?;
        let quarantine = home.join("q/main").join(id.to_string());
        fs::DirBuilder::new().mode(0o700).create(&quarantine)?;
        sys::debug_timestamp(debug_fd, b"folders_end");
        sys::debug_timestamp(debug_fd, b"meta_begin");
        let meta = Meta {
            id,
            command: origin.command.unwrap_or_else(|| {
                args.iter()
                    .map(|a| encode(a.as_bytes()))
                    .collect::<Vec<_>>()
                    .join(" ")
            }),
            cwd: display(cwd),
            start_ns: now(),
            supervisor: sys::pid(),
            child: 0,
            session,
            origin: origin.origin,
            tool_use_id: origin.tool_use_id,
            agent_id: origin.agent_id,
            cwd_file: origin.cwd_file,
            place: liveness::here().cloned(),
            supervisor_start: liveness::own_start(),
            child_start: None,
            saqta_version: Some(crate::VERSION.into()),
        };
        // The session's list first: it may name a command without a meta,
        // never the other way round (docs/decisions/0042).
        if let Some(session) = &meta.session {
            crate::sessions::append(&home, session, id);
        }
        json_write(&folder.join("meta"), &meta)?;
        sys::debug_timestamp(debug_fd, b"meta_end");
        let effects = OpenOptions::new()
            .append(true)
            .create_new(true)
            .mode(0o600)
            .open(folder.join("effects.log"))?;
        let outcomes = OpenOptions::new()
            .append(true)
            .create_new(true)
            .mode(0o600)
            .open(folder.join("outcomes.log"))?;
        let notifications = (debug_fd >= 0)
            .then(|| {
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(folder.join("notifications"))
            })
            .and_then(Result::ok);
        Ok(Self {
            notifications,
            pin_markers: BTreeMap::new(),
            home,
            folder,
            quarantine,
            meta,
            effects,
            outcomes,
            positive_outcomes: Vec::new(),
            effect_batch: String::with_capacity(1024),
            touched: Touched::default(),
            seq: 0,
            debug_fd,
        })
    }
    pub fn reopen(home: PathBuf, id: u64) -> io::Result<Self> {
        let folder = home.join("cmd").join(id.to_string());
        let meta = read_json(&folder.join("meta"))?;
        let effects = read_effects(&folder).map_err(io::Error::other)?;
        let mut touched = Touched::default();
        for e in &effects {
            touched.add(e)?;
        }
        for seq in failed_outcomes(&folder).unwrap_or_default() {
            touched.failed(seq);
        }
        Ok(Self {
            pin_markers: read_json_optional(&folder.join("inode-pins.json"))?.unwrap_or_default(),
            quarantine: home.join("q/main").join(id.to_string()),
            home,
            meta,
            effects: OpenOptions::new()
                .append(true)
                .open(folder.join("effects.log"))?,
            outcomes: OpenOptions::new()
                .append(true)
                .open(folder.join("outcomes.log"))?,
            positive_outcomes: read_positive_outcomes(&folder)?,
            effect_batch: String::with_capacity(1024),
            seq: effects.len() as u64,
            folder,
            touched,
            debug_fd: -1,
            notifications: None,
        })
    }
    /// Debug-only observation data. Five LE u64s: received, answered, id, pid, monotonic ms.
    /// A failed observation must never prevent answering the tracee.
    pub fn notification_progress(&self, received: u64, answered: u64, id: u64, pid: u32) {
        use std::os::unix::fs::FileExt;
        if let Some(file) = &self.notifications {
            let fields = [
                received,
                answered,
                id,
                u64::from(pid),
                sys::monotonic_ms() as u64,
            ];
            let mut bytes = [0u8; 40];
            for (slot, value) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(fields) {
                slot.copy_from_slice(&value.to_le_bytes());
            }
            let _ = file.write_at(&bytes, 0);
        }
    }
    /// Called while `pid` is this process's unreaped child.
    pub fn child(&mut self, pid: i32) -> io::Result<()> {
        self.meta.child = pid;
        self.meta.child_start = liveness::start_time(pid).ok();
        if let Some(start) = self.meta.child_start {
            json_write(&self.folder.join(CHILD_START), &start)?;
        }
        json_write(&self.folder.join("child"), &pid)
    }
    pub fn next_seq(&self) -> u64 {
        self.seq + 1
    }
    fn prepare_effect(&mut self, e: &mut Effect) -> io::Result<()> {
        self.seq += 1;
        e.seq = self.seq;
        self.touched.add(e)
    }
    pub fn append(&mut self, mut e: Effect) -> io::Result<u64> {
        self.prepare_effect(&mut e)?;
        injected_write_failure()?;
        write_once(&self.effects, e.line()?.as_bytes())?;
        Ok(e.seq)
    }
    pub fn record_pin(&mut self, name: &str, state: State) -> io::Result<()> {
        self.pin_markers.insert(name.to_owned(), state);
        // Publish the original incarnation before replacing its last quarantine
        // hard link. Atomic replacement preserves the process-crash guarantee.
        json_write(&self.folder.join("inode-pins.json"), &self.pin_markers)
    }
    pub fn append_batch(&mut self, mut effects: Vec<Effect>) -> io::Result<Vec<u64>> {
        if effects.len() == 1 {
            // The length check proves pop succeeds; keep the ordinary one-line path.
            if let Some(e) = effects.pop() {
                return Ok(vec![self.append(e)?]);
            }
        }
        let mut seqs = Vec::with_capacity(effects.len());
        self.effect_batch.clear();
        for mut e in effects {
            self.prepare_effect(&mut e)?;
            self.effect_batch.push_str(&e.line()?);
            seqs.push(e.seq);
        }
        if !self.effect_batch.is_empty() {
            injected_write_failure()?;
            write_once(&self.effects, self.effect_batch.as_bytes())?;
        }
        Ok(seqs)
    }
    pub fn outcome(&mut self, seq: u64, applied: bool) -> io::Result<()> {
        if applied {
            // Unknown outcomes already replay as applied. Losing only a positive
            // batch on supervisor death cannot change any recovery decision.
            self.positive_outcomes.push(seq);
            return Ok(());
        }
        self.touched.failed(seq);
        write_once(
            &self.outcomes,
            format!("{seq}\t{}\n", u8::from(applied)).as_bytes(),
        )
    }
    pub fn snapshot(&self) -> io::Result<()> {
        sys::debug_timestamp(self.debug_fd, b"snapshot_begin");
        // Lost positive outcomes replay as unknown, which no recovery decision
        // reads as more than applied: a warning, not an incomplete log.
        if !self.positive_outcomes.is_empty()
            && let Err(e) = json_write(
                &self.folder.join("outcomes-positive.json"),
                &self.positive_outcomes,
            )
        {
            self.warn("positive outcomes", &e);
        }
        let file = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(self.folder.join("post.log"))?;
        let mut file = BufWriter::with_capacity(256 * 1024, file);
        let root = sys::open_at(libc::AT_FDCWD, c"/", libc::O_PATH | libc::O_DIRECTORY, 0)?;
        for p in self.touched.names() {
            // One path Saqta can't read never costs the others.
            serde_json::to_writer(&mut file, &Post::read(root.as_raw_fd(), &p))
                .map_err(io::Error::other)?;
            file.write_all(b"\n")?;
        }
        file.flush()?;
        sys::debug_timestamp(self.debug_fd, b"snapshot_end");
        Ok(())
    }
    /// Seal the post-state, then record the end. A snapshot failure is a
    /// warning: the end is still written (decision 0050).
    pub fn finish(&self, status: i32) -> io::Result<()> {
        if let Err(e) = self.snapshot() {
            self.warn("post-state", &e);
        }
        self.end(status)
    }
    pub fn end(&self, status: i32) -> io::Result<()> {
        sys::debug_timestamp(self.debug_fd, b"end_begin");
        json_write(
            &self.folder.join("end"),
            &End {
                status,
                end_ns: now(),
            },
        )?;
        sys::debug_timestamp(self.debug_fd, b"end_end");
        Ok(())
    }
    /// The effect log itself may be incomplete: an effect or outcome write
    /// failed. Undo refuses without --force (decision 0050).
    pub fn error(&self, e: &io::Error) {
        let _ = fs::write(self.folder.join("error"), e.to_string());
    }
    /// One of Saqta's own steps failed, but every recorded effect is
    /// complete: show displays it, undo doesn't refuse over it.
    pub fn warn(&self, what: &str, e: &io::Error) {
        warn_at(&self.folder, &format!("{what}: {e}"));
    }
}
/// Append a warning line to a command's `warnings` file.
pub fn warn_at(folder: &Path, text: &str) {
    let line = format!("{}\n", text.replace('\n', " "));
    if let Ok(mut file) = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(folder.join("warnings"))
    {
        let _ = file.write_all(line.as_bytes());
    }
}
fn read_warnings(folder: &Path) -> Vec<String> {
    fs::read_to_string(folder.join("warnings"))
        .map(|text| text.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}
/// Fault injection: from the n-th effect write on, every effect write fails
/// with ENOSPC, as on a full disk.
#[cfg(debug_assertions)]
fn injected_write_failure() -> io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let Some(from) = std::env::var("SAQTA_TEST_EFFECT_WRITE_FAIL")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
    else {
        return Ok(());
    };
    if WRITES.fetch_add(1, Ordering::Relaxed) + 1 >= from {
        return Err(io::Error::from_raw_os_error(libc::ENOSPC));
    }
    Ok(())
}
#[cfg(not(debug_assertions))]
fn injected_write_failure() -> io::Result<()> {
    Ok(())
}
fn read_positive_outcomes(folder: &Path) -> io::Result<Vec<u64>> {
    Ok(read_json_optional(&folder.join("outcomes-positive.json"))?.unwrap_or_default())
}
fn write_once(file: &File, bytes: &[u8]) -> io::Result<()> {
    loop {
        let n = sys::write(file.as_raw_fd(), bytes);
        if n == bytes.len() as isize {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if n < 0 && e.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return Err(if n < 0 {
            e
        } else {
            io::Error::other("short journal write")
        });
    }
}
#[derive(Clone, Serialize)]
pub struct Record {
    pub meta: Meta,
    pub status: String,
    /// For a command without `end`: whether it may still run.
    #[serde(skip)]
    pub life: Life,
    pub exit_status: Option<i32>,
    pub end_ns: Option<u64>,
    pub undone: bool,
    pub held: bool,
    pub hold_rule: Option<crate::rules::Rule>,
    /// Other names of a held file the hold put back (decision 0048).
    #[serde(skip_serializing_if = "BTreeSet::is_empty", default)]
    pub hold_also: BTreeSet<String>,
    /// What else the hold reversed to put its files back (decision 0069).
    /// Only `show` fills it in.
    #[serde(skip_serializing_if = "BTreeSet::is_empty", default)]
    pub hold_undid: BTreeSet<String>,
    /// Folders that hold the hold's files and whose permissions Saqta may
    /// not change, each with what it has and had. Only `show` fills it in.
    #[serde(skip_serializing_if = "BTreeMap::is_empty", default)]
    pub hold_permissions: BTreeMap<String, String>,
    pub released: bool,
    pub dismissed: bool,
    /// Undoing the command closed its open hold (decision 0058).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub hold_closed_by_undo: bool,
    pub rules_error: Option<String>,
    pub effects: Vec<Effect>,
    /// `cmd/N/error`: the effect log itself may be incomplete.
    pub warning: Option<String>,
    /// Saqta's own steps that failed without making the log incomplete.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Paths whose post-state Saqta could not read, with the reason.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub unknown_posts: BTreeMap<String, String>,
    /// Changes the rules could not check, with the reason.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unclassified: Vec<(String, String)>,
    /// An automatic restore stopped partway and may have changed files.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub restore_pending: bool,
    pub recovery_note: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub agent_changes: Vec<AgentChange>,
    #[serde(skip)]
    pub outcomes: BTreeMap<u64, bool>,
}
fn marker(home: &Path, m: &Meta) -> PathBuf {
    home.join("run").join(m.supervisor.to_string())
}
/// Remove the run marker of a supervisor that died. Markers are named by pid
/// alone: one whose pid is taken can belong to another command, and a pid
/// from another namespace can't be looked up, so both stay.
pub fn drop_stale_marker(home: &Path, m: &Meta) {
    let marker = marker(home, m);
    if marker.exists() && !liveness::elsewhere(m) && liveness::gone(m.supervisor, None) {
        let _ = fs::remove_file(marker);
    }
}
/// The command's supervisor is alive: its run marker is there, and the
/// process with its pid is that supervisor.
pub fn running(home: &Path, m: &Meta) -> bool {
    marker(home, m).exists() && liveness::supervisor_may_run(m)
}
/// True for a command that has no `end` and can no longer run (decision
/// 0053), so it never gets one. gc and temp rotation may collect it.
pub fn over(folder: &Path, meta: &Meta) -> bool {
    // Claude Code's open file calls have their own sweep (claude/calls.rs).
    if folder.join("end").exists() || folder.join("claude-call.json").exists() {
        return false;
    }
    // Codex applies a patch after the hook that recorded it has exited.
    if folder.join("hook-reference").exists() {
        return liveness::earlier_boot(meta);
    }
    let mut meta = meta.clone();
    if read_child(folder, &mut meta).is_err() {
        return false;
    }
    acknowledged_effects(folder).is_ok_and(|log| liveness::life(&meta, &log.effects) == Life::Over)
}
/// When a command that is `over` stopped, as far as its record shows: its
/// last effect, or its start. Settles its effect log and post-states first,
/// as log and show do.
pub fn over_at(home: &Path, folder: &Path, meta: &Meta) -> Option<u64> {
    if !over(folder, meta) {
        return None;
    }
    let record = refresh(home, meta.id).ok()?;
    Some(
        record
            .effects
            .last()
            .map_or(record.meta.start_ns, |e| e.time_ns),
    )
}
fn read_child(folder: &Path, meta: &mut Meta) -> io::Result<()> {
    if let Some(child) = read_json_optional(&folder.join("child"))? {
        meta.child = child;
    }
    meta.child_start = read_json_optional(&folder.join(CHILD_START))?;
    Ok(())
}
/// In a command folder: the start time of the process in `child`.
const CHILD_START: &str = "child-start";
pub fn process_live(pid: i32) -> bool {
    if !sys::alive(pid) {
        return false;
    }
    fs::read(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|b| {
            b.iter()
                .rposition(|&v| v == b')')
                .and_then(|i| b.get(i + 2).copied())
        })
        .is_some_and(|s| s != b'Z' && s != b'X')
}
fn read_raw_effects(folder: &Path) -> Result<Vec<Effect>> {
    let text = match fs::read_to_string(folder.join("effects.log")) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    // A crash can interrupt a regular-file write. Only a separately qualified
    // dead-command recovery marker permits reading its acknowledged prefix.
    if !text.is_empty() && !text.ends_with('\n') {
        if let Ok(bytes) = fs::read(folder.join("tail-recovery.json")) {
            let recovery: TailRecovery = parse_json(&folder.join("tail-recovery.json"), &bytes)?;
            if text.as_bytes().get(recovery.cut..) == Some(recovery.tail.as_slice())
                && let Some(prefix) = text.get(..recovery.cut)
                && (prefix.is_empty() || prefix.ends_with('\n'))
            {
                return prefix
                    .lines()
                    .map(|line| Effect::parse(line, &folder.join("effects.log")))
                    .collect();
            }
        }
        bail!("partial effects.log in {}", folder.display());
    }
    text.lines()
        .map(|line| Effect::parse(line, &folder.join("effects.log")))
        .collect()
}
fn complete_pins(folder: &Path, effects: &mut [Effect]) -> Result<()> {
    let marker_file = folder.join("inode-pins.json");
    let mut markers: BTreeMap<String, State> =
        read_json_optional(&marker_file)?.unwrap_or_default();
    let id = folder
        .file_name()
        .ok_or_else(|| io::Error::other("missing command id"))?;
    let home = folder
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| io::Error::other("missing store parent"))?;
    for effect in effects.iter_mut().filter(|effect| effect.note.pinned) {
        let name = Path::new(&effect.quarantine);
        if name.components().count() != 1 || name.file_name().is_none() {
            bail!(
                "{}: invalid quarantine pin name; kept both versions",
                display(&folder.join("effects.log"))
            );
        }
        let before = effect
            .note
            .before
            .as_mut()
            .ok_or_else(|| io::Error::other("missing pinned state"))?;
        if !markers.contains_key(&effect.quarantine) {
            let path = home.join("q/main").join(id).join(&effect.quarantine);
            // A kept version that is gone, or is not the file that the
            // entry describes, concerns this entry alone. The record stays
            // readable, and nothing is put back from that entry.
            // Its state then proves no identity: not that of a file in the
            // store, and not that a file is the agent's.
            let Some(current) = state(&path)? else {
                effect.fault = Some(Fault::Missing);
                before.incarnation.unverified = true;
                continue;
            };
            if current.dev != before.dev
                || current.ino != before.ino
                || before.incarnation.birth.is_some()
                    && before.incarnation.birth != current.incarnation.birth
            {
                effect.fault = Some(Fault::Other);
                before.incarnation.unverified = true;
                continue;
            }
            let mut original = before.clone();
            original.incarnation = current.incarnation;
            markers.insert(effect.quarantine.clone(), original);
        }
        let original = markers
            .get(&effect.quarantine)
            .ok_or_else(|| io::Error::other("missing completed pin marker"))?;
        if original.dev != before.dev
            || original.ino != before.ino
            || before.incarnation.birth.is_some()
                && before.incarnation.birth != original.incarnation.birth
        {
            bail!(
                "{}: contradictory retained inode marker; kept both versions",
                display(&marker_file)
            );
        }
        before.incarnation = original.incarnation;
    }
    Ok(())
}
pub fn persist_pins(folder: &Path, effects: &[Effect]) -> io::Result<()> {
    let file = folder.join("inode-pins.json");
    let mut markers: BTreeMap<String, State> = read_json_optional(&file)?.unwrap_or_default();
    let mut changed = false;
    // An entry with a fault gets no marker: its state is not that of the
    // file in the store, and the next reading must find the fault again.
    for effect in effects
        .iter()
        .filter(|effect| effect.note.pinned && effect.fault.is_none())
    {
        if let Some(state) = &effect.note.before
            && markers.get(&effect.quarantine) != Some(state)
        {
            markers.insert(effect.quarantine.clone(), state.clone());
            changed = true;
        }
    }
    if changed {
        synced_json_write(&file, &markers)?;
    }
    Ok(())
}
pub fn read_effects(folder: &Path) -> Result<Vec<Effect>> {
    let mut effects = read_raw_effects(folder)?;
    complete_pins(folder, &mut effects)?;
    Ok(effects)
}
/// `read_effects` for gc: a command that is `over` can have stopped in the
/// middle of its last line, which then never took effect (decision 0012).
pub fn settled_effects(folder: &Path) -> Result<Vec<Effect>> {
    if folder.join("end").exists() || folder.join("error").exists() {
        return read_effects(folder);
    }
    let mut effects = acknowledged_effects(folder)?.effects;
    complete_pins(folder, &mut effects)?;
    Ok(effects)
}
/// The complete lines of an effect log, and what follows the last one.
struct Acknowledged {
    effects: Vec<Effect>,
    cut: usize,
    tail: Vec<u8>,
}
fn acknowledged_effects(folder: &Path) -> Result<Acknowledged> {
    let log = folder.join("effects.log");
    let text = match fs::read_to_string(&log) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let cut = text.rfind('\n').map_or(0, |i| i + 1);
    let effects = text[..cut]
        .lines()
        .map(|line| Effect::parse(line, &log))
        .collect::<Result<_>>()?;
    Ok(Acknowledged {
        effects,
        cut,
        tail: text.as_bytes()[cut..].to_vec(),
    })
}
#[derive(Serialize, Deserialize)]
struct TailRecovery {
    cut: usize,
    tail: Vec<u8>,
    note: String,
}
fn recover_unacknowledged_tail(folder: &Path, meta: &Meta) -> Result<Vec<Effect>> {
    let Acknowledged { effects, cut, tail } = acknowledged_effects(folder)?;
    if tail.is_empty() {
        bail!("damaged complete effects.log in {}", folder.display());
    }
    if liveness::life(meta, &effects) == Life::MayRun {
        bail!("partial effects.log still has live command processes");
    }
    let recovery = TailRecovery {
        cut,
        tail,
        note: format!(
            "recovered complete effect prefix; unacknowledged tail retained in {}",
            display(&folder.join("effects.log"))
        ),
    };
    synced_json_write(&folder.join("tail-recovery.json"), &recovery)?;
    Ok(effects)
}
/// Effects whose system call failed. Unknown outcomes count as applied.
pub fn failed_outcomes(folder: &Path) -> Option<BTreeSet<u64>> {
    let text = match fs::read_to_string(folder.join("outcomes.log")) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(_) => return None,
    };
    let mut failed = BTreeSet::new();
    for line in text.lines() {
        let (seq, applied) = line.split_once('\t')?;
        if applied == "0" {
            failed.insert(seq.parse().ok()?);
        }
    }
    Some(failed)
}
pub fn load(home: &Path, id: u64) -> Result<Record> {
    load_with(home, id, recover_unacknowledged_tail)
}
/// `load`, with what to do about an effect log that ends inside a line.
fn load_with(
    home: &Path,
    id: u64,
    unacknowledged: impl FnOnce(&Path, &Meta) -> Result<Vec<Effect>>,
) -> Result<Record> {
    let folder = home.join("cmd").join(id.to_string());
    let mut meta: Meta = read_json(&folder.join("meta")).map_err(|e| {
        let found = e.kind() != io::ErrorKind::NotFound;
        anyhow::Error::new(e).context(if found {
            "command record damaged"
        } else {
            "command not found"
        })
    })?;
    read_child(&folder, &mut meta)?;
    let ended = folder.join("end").exists();
    let mut effects = match read_raw_effects(&folder) {
        Ok(effects) => effects,
        Err(_) if !ended && !folder.join("error").exists() && meta.child > 0 => {
            unacknowledged(&folder, &meta)?
        }
        Err(e) => return Err(e),
    };
    complete_pins(&folder, &mut effects)?;
    let expired = crate::gc::expired(&folder)?;
    let early = crate::rotation::early(&folder)?;
    for e in &mut effects {
        if expired.contains(&e.quarantine) {
            e.op = "expired".into();
            e.note.message = if early.contains(&e.quarantine) {
                "expired early (temp rotation)".into()
            } else {
                "expired (collected by gc)".into()
            };
        }
    }
    let end: Option<End> = read_json_optional(&folder.join("end"))?;
    let life = if end.is_some() {
        Life::Over
    } else {
        liveness::life(&meta, &effects)
    };
    let status = if end.is_some() {
        "finished"
    } else if running(home, &meta) {
        "running"
    } else if folder.join("claude-call.json").exists() {
        // A Claude Code file-tool call that could still write.
        "pending"
    } else {
        "incomplete"
    }
    .to_owned();
    let mut outcomes = BTreeMap::new();
    for line in fs::read_to_string(folder.join("outcomes.log"))
        .unwrap_or_default()
        .lines()
    {
        if let Some((seq, applied)) = line.split_once('\t') {
            outcomes.insert(seq.parse()?, applied == "1");
        }
    }
    for seq in read_positive_outcomes(&folder)? {
        if seq == 0
            || seq > effects.last().map_or(0, |e| e.seq)
            || outcomes.get(&seq) == Some(&false)
        {
            bail!("invalid or contradictory positive outcome {seq}");
        }
        outcomes.insert(seq, true);
    }
    let hold_rule = crate::hold::rule_for(home, id)?;
    Ok(Record {
        meta,
        status,
        life,
        end_ns: end.as_ref().map(|e| e.end_ns),
        exit_status: end.map(|e| {
            if libc::WIFEXITED(e.status) {
                libc::WEXITSTATUS(e.status)
            } else {
                128 + libc::WTERMSIG(e.status)
            }
        }),
        undone: folder.join("undone").exists(),
        held: hold_rule.is_some(),
        hold_rule,
        hold_also: crate::hold::also_restored(home, id)?,
        hold_undid: BTreeSet::new(),
        hold_permissions: BTreeMap::new(),
        released: crate::hold::directory(home, id).join("released").exists(),
        dismissed: crate::hold::directory(home, id).join("dismissed").exists(),
        hold_closed_by_undo: crate::hold::closed_by_undo(home, id),
        rules_error: fs::read_to_string(folder.join("rules-error")).ok(),
        effects,
        warning: fs::read_to_string(folder.join("error")).ok(),
        warnings: read_warnings(&folder),
        // Evidence only, like agent changes: never stops show or undo.
        unknown_posts: post_states(&folder)
            .map(|posts| posts.unknown)
            .unwrap_or_default(),
        unclassified: read_json_optional(&folder.join("rules-unknown.json"))
            .ok()
            .flatten()
            .unwrap_or_default(),
        restore_pending: crate::hold::pending(home, id),
        recovery_note: read_json_optional::<TailRecovery>(&folder.join("tail-recovery.json"))?
            .map(|r| r.note),
        // Evidence only: a damaged file never stops show or undo.
        agent_changes: read_json_optional(&folder.join("agent-changes.json"))
            .ok()
            .flatten()
            .unwrap_or_default(),
        outcomes,
    })
}
/// A command's post-states. A later record of a path replaces an earlier
/// one. Callers choose what an unknown post-state means for them: it is
/// never "absent" (decision 0050).
pub fn post_states(folder: &Path) -> Result<PostStates> {
    let mut states = PostStates::default();
    if let Some(posts) = read_json_optional::<Vec<Post>>(&folder.join("recovered-post.json"))? {
        for p in posts {
            states.late.insert(p.path.clone());
            states.insert(p);
        }
    }
    if let Ok(text) = fs::read_to_string(folder.join("post.log")) {
        for line in text.lines() {
            let post: Post = parse_json(&folder.join("post.log"), line.as_bytes())?;
            states.late.remove(&post.path);
            states.insert(post);
        }
    }
    if !states.known.is_empty() && crate::claude::calls::unreported(folder)? {
        states.doubt();
    }
    Ok(states)
}
pub fn mark_undone(folder: &Path) -> io::Result<()> {
    synced_json_write(&folder.join("undone"), &now())
}
fn database(home: &Path) -> Result<Connection> {
    private_file(&home.join("journal.db"))?;
    let db = Connection::open(home.join("journal.db"))?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA user_version=1;
        CREATE TABLE IF NOT EXISTS commands(id INTEGER PRIMARY KEY, start_ns INTEGER NOT NULL, command BLOB NOT NULL, cwd BLOB NOT NULL, status TEXT NOT NULL, exit_status INTEGER, undone INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS effects(command_id INTEGER NOT NULL, seq INTEGER NOT NULL, time_ns INTEGER NOT NULL, pid INTEGER NOT NULL, op TEXT NOT NULL, path BLOB NOT NULL, path2 BLOB NOT NULL, quarantine TEXT NOT NULL, flags INTEGER NOT NULL, note TEXT NOT NULL, PRIMARY KEY(command_id,seq));")?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS imports(id INTEGER PRIMARY KEY, stamp BLOB NOT NULL, summary BLOB NOT NULL);")?;
    Ok(db)
}
fn recover_posts(folder: &Path, r: &Record) -> Result<()> {
    if r.status != "incomplete"
        || folder.join("recovered-post.json").exists()
        || r.life == Life::MayRun
    {
        return Ok(());
    }
    let root = sys::open_at(libc::AT_FDCWD, c"/", libc::O_PATH | libc::O_DIRECTORY, 0)?;
    let recorded = post_states(folder)?;
    let mut touched = Touched::default();
    for e in r.effects.iter().filter(|e| e.op != "blocked") {
        touched.add(e)?;
        if r.outcomes.get(&e.seq) == Some(&false) {
            touched.failed(e.seq);
        }
    }
    let mut posts: Vec<Post> = touched
        .names()
        .iter()
        .filter(|p| {
            let name = display(p);
            !recorded.known.contains_key(&name) && !recorded.unknown.contains_key(&name)
        })
        .map(|p| Post::read(root.as_raw_fd(), p))
        .collect();
    posts.sort_by(|a, b| a.path.cmp(&b.path));
    synced_json_write(&folder.join("recovered-post.json"), &posts)?;
    Ok(())
}
fn summary(r: &Record) -> serde_json::Value {
    let count = |op: &str| {
        r.effects
            .iter()
            .filter(|e| {
                e.op == op && (op != "not protected" || r.outcomes.get(&e.seq) != Some(&false))
            })
            .count()
    };
    let mut value = serde_json::json!({"id":r.meta.id,"start_ns":r.meta.start_ns,"end_ns":r.end_ns,"duration_ns":r.end_ns.map(|end| end.saturating_sub(r.meta.start_ns)),"exit_status":r.exit_status,"status":r.status,"undone":r.undone,"held":r.held,"released":r.released,"dismissed":r.dismissed,"cwd":r.meta.cwd,"command":r.meta.command,"counts":{"deleted":count("delete")+count("rmdir"),"modified":count("modify")+count("size")+count("rename")+count("exchange"),"created":count("create"),"blocked":count("blocked"),"not_protected":count("not protected")}});
    // Entries whose kept version is gone or is another file (decision 0067).
    // A call that failed took nothing away: its kept version doesn't matter.
    let faults: Vec<_> = r
        .effects
        .iter()
        .filter(|e| r.outcomes.get(&e.seq) != Some(&false))
        .filter_map(|e| {
            let fault = e.fault?;
            Some(serde_json::json!({"seq": e.seq, "path": e.path, "fault": fault}))
        })
        .collect();
    if !faults.is_empty() {
        value["kept_faults"] = faults.into();
    }
    value
}
/// One line for each entry of a command whose kept version is gone or is
/// another file, from the command's summary.
fn fault_lines(v: &serde_json::Value) -> Vec<String> {
    let faults = v["kept_faults"].as_array().map_or(&[][..], Vec::as_slice);
    faults
        .iter()
        .map(|f| {
            let words = match f["fault"].as_str() {
                Some("missing") => Fault::Missing.words(),
                _ => Fault::Other.words(),
            };
            format!(
                "entry {}, {}: {words}",
                f["seq"],
                display_command(f["path"].as_str().unwrap_or(""))
            )
        })
        .collect()
}
fn source_stamp(folder: &Path, hold: &Path) -> io::Result<Vec<u8>> {
    use std::os::unix::fs::MetadataExt;
    let mut stamp = Vec::new();
    for name in [
        "meta",
        "child",
        "effects.log",
        "outcomes.log",
        "outcomes-positive.json",
        "post.log",
        "end",
        "undone",
        "error",
        "expired.json",
        "expired-early.json",
        "tail-recovery.json",
        "inode-pins.json",
        "claude-call.json",
    ]
    .into_iter()
    .map(|name| folder.join(name))
    .chain(
        ["ready", "released", "dismissed"]
            .into_iter()
            .map(|name| hold.join(name)),
    )
    // The folder of the kept versions: one that goes missing or is replaced
    // changes what the summary says (decision 0067).
    .chain(kept_folder(folder))
    {
        match fs::symlink_metadata(name) {
            Ok(m) => stamp.push(Some((m.ino(), m.len(), m.mtime(), m.mtime_nsec()))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => stamp.push(None),
            Err(e) => return Err(e),
        }
    }
    // Include a summary version so existing SQLite rows pick up new counting rules.
    serde_json::to_vec(&(5, stamp)).map_err(io::Error::other)
}
/// Where the kept versions of the command in `folder` are.
fn kept_folder(folder: &Path) -> Option<PathBuf> {
    let home = folder.parent()?.parent()?;
    Some(home.join("q/main").join(folder.file_name()?))
}
pub fn refresh(home: &Path, id: u64) -> Result<Record> {
    prepare(home)?;
    let record = load(home, id)?;
    drop_stale_marker(home, &record.meta);
    recover_posts(&home.join("cmd").join(id.to_string()), &record)?;
    Ok(record)
}
/// Every command's summary, newest first. A record that can't be read is
/// listed as `{"id", "status": "damaged", "damaged": reason}`, kept on disk
/// and left out of the index, so one damaged record never stops a
/// store-wide pass (decision 0051).
pub fn import(home: &Path) -> Result<Vec<serde_json::Value>> {
    prepare(home)?;
    let mut db = database(home)?;
    let mut tx = db.transaction()?;
    let mut values = Vec::new();
    let mut ids = BTreeSet::new();
    for entry in fs::read_dir(home.join("cmd"))? {
        let entry = entry?;
        let Some(id) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u64>().ok())
        else {
            continue;
        };
        let folder = entry.path();
        if !folder.join("meta").exists() {
            continue;
        }
        ids.insert(id);
        let savepoint = tx.savepoint()?;
        match import_one(home, &savepoint, id, &folder) {
            Ok(value) => {
                savepoint.commit()?;
                values.push(value);
            }
            Err(e) => {
                drop(savepoint);
                for table in [
                    "effects WHERE command_id",
                    "commands WHERE id",
                    "imports WHERE id",
                ] {
                    tx.execute(&format!("DELETE FROM {table}=?1"), [i64::try_from(id)?])?;
                }
                values.push(damaged_summary(id, &e));
            }
        }
    }
    // A collected folder must never remain visible in the rebuildable index.
    let cached_ids = tx
        .prepare("SELECT id FROM commands")?
        .query_map([], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in cached_ids
        .into_iter()
        .filter(|id| !ids.contains(&(*id as u64)))
    {
        tx.execute("DELETE FROM effects WHERE command_id=?1", [id])?;
        tx.execute("DELETE FROM commands WHERE id=?1", [id])?;
        tx.execute("DELETE FROM imports WHERE id=?1", [id])?;
    }
    tx.commit()?;
    values.sort_by_key(|v| std::cmp::Reverse(v["id"].as_u64()));
    Ok(values)
}

fn damaged_summary(id: u64, reason: &anyhow::Error) -> serde_json::Value {
    serde_json::json!({"id": id, "status": "damaged", "damaged": format!("{reason:#}")})
}

/// The newest `n` summaries, for log and status. Inside an agent's command
/// this reads the store and never writes to it (decision 0062).
pub fn list(home: &Path, n: usize) -> Result<Vec<serde_json::Value>> {
    if crate::exec::is_supervised() {
        return reader::list(home, n);
    }
    Ok(import(home)?.into_iter().take(n).collect())
}

/// The damaged records `import` found, as (id, reason).
pub fn damaged(values: &[serde_json::Value]) -> Vec<(u64, String)> {
    values
        .iter()
        .filter(|v| v["status"] == "damaged")
        .filter_map(|v| Some((v["id"].as_u64()?, v["damaged"].as_str()?.to_owned())))
        .collect()
}

/// Index one command, inside its own savepoint.
fn import_one(
    home: &Path,
    tx: &rusqlite::Savepoint<'_>,
    id: u64,
    folder: &Path,
) -> Result<serde_json::Value> {
    let stamp =
        source_stamp(folder, &crate::hold::directory(home, id)).with_context(|| display(folder))?;
    let cached = tx
        .query_row(
            "SELECT stamp,summary FROM imports WHERE id=?1",
            [i64::try_from(id)?],
            |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?;
    // The index is a cache: an unreadable row is rebuilt.
    if let Some((previous, bytes)) = cached
        && let Ok(value) = parse_json::<serde_json::Value>(&home.join("journal.db"), &bytes)
        && stamp == previous
        && value["status"] != "running"
    {
        return Ok(value);
    }
    let r = refresh(home, id)?;
    let value = summary(&r);
    tx.execute(
        "INSERT OR REPLACE INTO commands VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![
            i64::try_from(r.meta.id)?,
            i64::try_from(r.meta.start_ns)?,
            // One malformed record must never break the whole log.
            decode(&r.meta.command).unwrap_or_else(|_| r.meta.command.clone().into_bytes()),
            decode(&r.meta.cwd).unwrap_or_else(|_| r.meta.cwd.clone().into_bytes()),
            r.status,
            r.exit_status,
            r.undone
        ],
    )?;
    tx.execute(
        "DELETE FROM effects WHERE command_id=?1",
        [i64::try_from(r.meta.id)?],
    )?;
    for e in &r.effects {
        tx.execute(
            "INSERT INTO effects VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![
                i64::try_from(r.meta.id)?,
                i64::try_from(e.seq)?,
                i64::try_from(e.time_ns)?,
                e.pid,
                e.op,
                decode(&e.path)?,
                decode(&e.path2)?,
                e.quarantine,
                e.flags as i64,
                serde_json::to_string(&e.note)?
            ],
        )?;
    }

    tx.execute(
        "INSERT OR REPLACE INTO imports VALUES (?1,?2,?3)",
        params![i64::try_from(id)?, stamp, serde_json::to_vec(&value)?],
    )?;
    Ok(value)
}
fn count(v: &serde_json::Value, name: &str) -> String {
    v["counts"][name]
        .as_u64()
        .map_or_else(|| "-".into(), |n| n.to_string())
}
/// The one word for a command's state, from its summary: the log's STATUS
/// column and the first line of show.
fn status_word(v: &serde_json::Value) -> &str {
    if v["status"] == "damaged" {
        "damaged"
    } else if v["undone"] == true {
        "undone"
    } else if v["held"] == true && v["released"] != true && v["dismissed"] != true {
        "held"
    } else if v["dismissed"] == true {
        "dismissed"
    } else {
        v["status"].as_str().unwrap_or("")
    }
}
pub fn log(n: usize, json: bool) -> Result<i32> {
    let values = list(&paths::home_to_read()?, n)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&values)?);
    } else {
        let columns = std::env::var("COLUMNS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .or_else(sys::terminal_columns)
            .unwrap_or(120)
            .clamp(40, 240);
        let header = if columns >= 110 {
            format!(
                "{:>6}  {:19}  {:>8}  {:>4}  {:10}  {:>5} {:>5} {:>5} {:>5} {:>5}  COMMAND",
                "ID", "STARTED", "DURATION", "EXIT", "STATUS", "DEL", "MOD", "NEW", "BLOCK", "GAPS"
            )
        } else if columns >= 70 {
            format!(
                "{:>6}  {:19}  {:>8}  {:>4}  {:10}  COMMAND",
                "ID", "STARTED", "DURATION", "EXIT", "STATUS"
            )
        } else {
            format!("{:>6}  {:19}  {:>8}  COMMAND", "ID", "STARTED", "DURATION")
        };
        println!("{}", one_line(&header, columns));
        for v in values {
            let start = match v["start_ns"].as_u64() {
                Some(ns) => sys::local_time(ns)?,
                None => format!("{:19}", "-"),
            };
            let duration = v["duration_ns"]
                .as_u64()
                .map(|ns| format!("{:.1} s", ns as f64 / 1e9))
                .unwrap_or_else(|| "-".into());
            let status = status_word(&v);
            let exit = v["exit_status"]
                .as_i64()
                .map(|v| v.to_string())
                .unwrap_or_else(|| "-".into());
            let prefix = if columns >= 110 {
                format!(
                    "{:>6}  {start}  {duration:>8}  {:>4}  {status:10}  {:>5} {:>5} {:>5} {:>5} {:>5}  ",
                    v["id"].to_string(),
                    exit,
                    count(&v, "deleted"),
                    count(&v, "modified"),
                    count(&v, "created"),
                    count(&v, "blocked"),
                    count(&v, "not_protected"),
                )
            } else if columns >= 70 {
                format!(
                    "{:>6}  {start}  {duration:>8}  {exit:>4}  {status:10}  ",
                    v["id"].to_string()
                )
            } else {
                format!("{:>6}  {start}  {duration:>8}  ", v["id"].to_string())
            };
            let command = match v["damaged"].as_str() {
                Some(reason) => format!("damaged: {}", display_command(reason)),
                None => display_command(v["command"].as_str().unwrap_or("")),
            };
            println!(
                "{prefix}{}",
                one_line(&command, columns.saturating_sub(prefix.chars().count()))
            );
            for line in fault_lines(&v) {
                println!("{}", one_line(&format!("{:>6}  {line}", ""), columns));
            }
        }
    }
    Ok(0)
}
fn one_line(text: &str, width: usize) -> String {
    let mut chars = text.chars().map(|c| if c.is_control() { ' ' } else { c });
    let mut value: String = chars.by_ref().take(width).collect();
    if chars.next().is_some() && width >= 3 {
        value.truncate(
            value
                .char_indices()
                .nth(width - 3)
                .map_or(value.len(), |(i, _)| i),
        );
        value.push_str("...");
    }
    value
}
pub fn show(id: u64, json: bool) -> Result<i32> {
    let home = paths::home_to_read()?;
    let mut r = if crate::exec::is_supervised() {
        reader::record(&home, id)?
    } else {
        refresh(&home, id)?
    };
    r.hold_undid = crate::hold::undid(&home, &r)?
        .iter()
        .map(|path| display(path))
        .collect();
    r.hold_permissions = crate::hold::permissions_not_put_back(&home, id)?;
    r.effects
        .retain(|e| e.op != "not protected" || r.outcomes.get(&e.seq) != Some(&false));
    if json {
        println!("{}", serde_json::to_string_pretty(&r)?);
    } else {
        let count = |op: &str| r.effects.iter().filter(|e| e.op == op).count();
        let mut state = summary(&r);
        // The log can't index such a path, so it calls the record damaged.
        if r.effects
            .iter()
            .any(|e| decode(&e.path).is_err() || decode(&e.path2).is_err())
        {
            state["status"] = "damaged".into();
        }
        println!(
            "{id}: {} ({}) | {} effects, {} kept, {} blocked, {} not protected",
            one_line(&display_command(&r.meta.command), 60),
            status_word(&state),
            r.effects.len(),
            r.effects
                .iter()
                .filter(|e| !e.quarantine.is_empty())
                .count(),
            count("blocked"),
            count("not protected")
        );
        if let Some(version) = &r.meta.saqta_version {
            println!("ran under saqta {}", one_line(version, 60));
        }
        if let Some(rule) = r.hold_rule {
            println!("automatic restore rule {rule:?}");
            if !r.hold_also.is_empty() {
                let also: Vec<&str> = r.hold_also.iter().map(String::as_str).collect();
                println!(
                    "also put back, as other names of the same files or because the restore took their copies away: {}",
                    also.join(", ")
                );
            }
            if !r.hold_undid.is_empty() {
                let undid: Vec<&str> = r.hold_undid.iter().map(String::as_str).collect();
                println!(
                    "to put its files back, the hold also undid the command's changes to: {}",
                    undid.join(", ")
                );
            }
            if !r.hold_permissions.is_empty() {
                let folders: Vec<String> = r
                    .hold_permissions
                    .iter()
                    .map(|(name, bits)| format!("{name} ({bits})"))
                    .collect();
                println!(
                    "permissions not put back, because the folder belongs to another user: {}",
                    folders.join(", ")
                );
            }
            if r.dismissed {
                println!("hold dismissed: the files were left as they were");
            } else if r.hold_closed_by_undo {
                println!("hold closed: the command was undone");
            } else if !r.released {
                println!(
                    "open hold: run saqta release {id} to apply the held versions, or saqta dismiss {id} to keep your files and close it, in your own terminal"
                );
            }
        }
        if r.restore_pending {
            println!("{}", crate::hold::pending_message(id));
        }
        if let Some(error) = r.rules_error {
            println!("automatic restore: {error}");
        }
        if let Some(note) = r.recovery_note {
            println!("{note}");
        }
        if let Some(warning) = r.warning {
            println!(
                "journal error: the effect log may be incomplete: {warning} (undo needs --force)"
            );
        }
        for warning in &r.warnings {
            println!("warning: {warning}");
        }
        for line in fault_lines(&state) {
            println!(
                "warning: {line}. Nothing is put back from this entry. saqta undo {id} --force undoes the rest."
            );
        }
        for (path, reason) in &r.unknown_posts {
            println!("warning: post-state unknown: {path}: {reason}");
        }
        for (path, reason) in &r.unclassified {
            println!("not checked by the automatic restore rules: {path}: {reason}");
        }
        let path_width = r
            .effects
            .iter()
            .map(|e| {
                e.path.len()
                    + if e.path2.is_empty() {
                        0
                    } else {
                        e.path2.len() + 4
                    }
            })
            .max()
            .unwrap_or(4)
            .max(4);
        let q_width = r
            .effects
            .iter()
            .map(|e| e.quarantine.len())
            .max()
            .unwrap_or(7)
            .max(7);
        println!(
            "{:>6}  {:13}  {:path_width$}  {:8}  {:q_width$}  NOTE",
            "SEQ", "OPERATION", "PATH", "KEPT", "VERSION"
        );
        for e in r.effects {
            let path = if e.path2.is_empty() {
                e.path
            } else {
                format!("{} -> {}", e.path, e.path2)
            };
            println!(
                "{:>6}  {:13}  {:path_width$}  {:8}  {:q_width$}  {}",
                e.seq,
                e.op,
                path,
                if e.quarantine.is_empty() {
                    "-"
                } else {
                    &e.note.kept
                },
                if e.quarantine.is_empty() {
                    "-"
                } else {
                    &e.quarantine
                },
                one_line(
                    match e.fault {
                        Some(fault)
                            if e.note.message.is_empty()
                                && r.outcomes.get(&e.seq) != Some(&false) =>
                        {
                            fault.words()
                        }
                        _ => &e.note.message,
                    },
                    160
                )
            );
        }
    }
    Ok(0)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn incarnation_identity_requires_all_markers_and_ignores_written_metadata() {
        let legacy =
            serde_json::json!({"mode":33188,"dev":1,"ino":2,"size":3,"mtime":4,"mtime_ns":5});
        let mut first: State = serde_json::from_value(legacy.clone()).unwrap();
        assert!(!first.same_inode(&first));
        first.incarnation = sys::Incarnation {
            birth: Some((10, 20)),
            generation: Some(0),
            unverified: false,
        };
        let mut alias = first.clone();
        alias.size = 100;
        alias.mtime = 200;
        alias.mtime_ns = 300;
        assert!(first.same_inode(&alias));
        alias.incarnation.generation = Some(1);
        assert!(!first.same_inode(&alias));
        alias.incarnation.generation = Some(0);
        alias.incarnation.birth = Some((10, 21));
        assert!(!first.same_inode(&alias));
        alias.incarnation.birth = None;
        assert!(!first.same_inode(&alias));
        first.incarnation.birth = None;
        assert!(first.same_inode(&alias));
        assert!(!first.same_inode(&serde_json::from_value(legacy).unwrap()));
    }
    #[test]
    fn every_path_byte_round_trips() {
        let bytes: Vec<u8> = (1..=255).collect();
        let encoded = encode(&bytes);
        assert!(!encoded.contains(['\t', '\n']));
        assert!(encoded.is_ascii());
        assert_eq!(decode(&encoded).unwrap(), bytes);
    }
}
