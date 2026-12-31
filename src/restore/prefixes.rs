//! The original first bytes of files that only grew: where a copy of them
//! is, and how it gets into the recovery folder (decision 0043). What other
//! commands and undos wrote down is read once, and found by file.
use super::{names::Inode, *};
use crate::classify::Renames;
use std::cell::OnceCell;

/// Where a grown file's original prefix is.
#[derive(Debug, PartialEq)]
enum Prefix {
    Copy(PathBuf),
    /// A later command changed the file; undo it first.
    Later(u64),
    /// Replaced outside Saqta: no copy has it.
    Gone,
}

/// The same version, by all but its identity.
fn same_version(a: &State, b: &State) -> bool {
    a.mode == b.mode && a.size == b.size && a.mtime == b.mtime && a.mtime_ns == b.mtime_ns
}

/// The files that a command only appended to.
type Grown = HashSet<Inode>;

/// A kept version that an effect of the command names.
struct KeptVersion {
    seq: u64,
    state: State,
    quarantine: String,
}

/// The kept versions of the command's own effects, by file.
struct OwnVersions(HashMap<Inode, Vec<KeptVersion>>);

impl OwnVersions {
    fn new(effects: &[Effect]) -> Self {
        let mut versions = Self(HashMap::new());
        for e in effects.iter().filter(|e| !e.quarantine.is_empty()) {
            if let Some(state) = &e.note.before {
                let of_file = versions.0.entry(names::inode(state)).or_default();
                of_file.push(KeptVersion {
                    seq: e.seq,
                    state: state.clone(),
                    quarantine: e.quarantine.clone(),
                });
            }
        }
        versions
    }
    /// The first version of the file `before` that effect `seq` or a later
    /// one kept.
    fn from(&self, seq: u64, before: &State) -> Option<&str> {
        self.0
            .get(&names::inode(before))?
            .iter()
            .find(|kept| kept.seq >= seq && kept.state.same_inode(before))
            .map(|kept| kept.quarantine.as_str())
    }
}

/// A version of a grown file that another undo moved aside.
struct Logged {
    state: State,
    /// Where it is. None when its line can't name it.
    copy: Option<PathBuf>,
    /// The undo wrote back bytes from before the command, after it ran.
    rewrote: bool,
}

/// What the `recovery.log` of other undos say about the grown files.
#[derive(Default)]
struct LoggedVersions(HashMap<Inode, Vec<Logged>>);

impl LoggedVersions {
    fn read(home: &Path, own: &Path, id: u64, since: u64, grown: &Grown) -> Self {
        let mut versions = Self::default();
        let mut folders: Vec<PathBuf> = fs::read_dir(home.join("q/main"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_name().as_bytes().starts_with(b"undo-"))
            .map(|entry| entry.path())
            .filter(|folder| folder != own)
            .collect();
        folders.sort();
        for folder in folders {
            if let Ok(log) = fs::read(folder.join("recovery.log")) {
                let rewrote = rewrites(home, &folder, id, since);
                versions.add(&folder, &log, rewrote, grown);
            }
        }
        versions
    }
    fn add(&mut self, folder: &Path, log: &[u8], rewrote: bool, grown: &Grown) {
        for line in log.split(|&b| b == b'\n') {
            let mut fields = line.splitn(3, |&b| b == b'\t');
            let (Some(serial), Some(_), Some(state)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            if let Ok(state) = serde_json::from_slice::<State>(state)
                && grown.contains(&names::inode(&state))
            {
                let of_file = self.0.entry(names::inode(&state)).or_default();
                of_file.push(Logged {
                    state,
                    copy: std::str::from_utf8(serial).ok().map(|s| folder.join(s)),
                    rewrote,
                });
            }
        }
    }
    fn of<'a>(&'a self, before: &'a State) -> impl Iterator<Item = &'a Logged> {
        self.0
            .get(&names::inode(before))
            .into_iter()
            .flatten()
            .filter(|logged| logged.state.same_inode(before))
    }
    /// Whether an undo logged this file and wrote back bytes from before the
    /// command: the file no longer starts with what the command left.
    fn rewrote(&self, before: &State) -> bool {
        self.of(before).any(|logged| logged.rewrote)
    }
}

/// Whether the undo in `folder` is of a command before `id` and ran after
/// `since`. An undo logs a file it repairs in place, and such an undo writes
/// back bytes from before command `id`. (An undo of a later command writes
/// back that command's pre-image, which `id` left.) An undo counts unless
/// its command's `undone` time says it ran before `since`; an unfinished one
/// counts.
fn rewrites(home: &Path, folder: &Path, id: u64, since: u64) -> bool {
    folder
        .file_name()
        .and_then(OsStr::to_str)
        .and_then(|name| name.strip_prefix("undo-"))
        .and_then(|rest| rest.split('-').next())
        .and_then(|earlier| earlier.parse::<u64>().ok())
        .filter(|&earlier| earlier < id)
        .is_some_and(|earlier| {
            let undone = home.join("cmd").join(earlier.to_string()).join("undone");
            !journal::read_json_optional::<u64>(&undone)
                .ok()
                .flatten()
                .is_some_and(|at| at <= since)
        })
}

/// A later command that changed a grown file.
struct Later {
    id: u64,
    /// An undone command's changes were reversed, and so were those that a
    /// hold took back: they decide nothing, but a kept copy that is still
    /// there can serve.
    undone: bool,
    /// Its effects on the grown files.
    effects: HashMap<Inode, Vec<Effect>>,
    /// What it left, by file. Read when first asked for.
    posts: OnceCell<HashMap<Inode, Vec<State>>>,
}

/// The commands after the one that is undone, in order.
#[derive(Default)]
struct LaterCommands {
    commands: Vec<Later>,
    by_file: HashMap<Inode, Vec<usize>>,
    /// The renames of those not undone.
    renames: Renames,
    /// The first one, not undone, whose effects can't be read. It may have
    /// changed any file, so nothing after it counts.
    unreadable: Option<u64>,
}

/// Where the later commands say the prefix is, or `None` with the states of
/// the file known to start with it.
type Decided = Result<Prefix, Vec<State>>;

impl LaterCommands {
    /// None when the commands can't be listed.
    fn read(home: &Path, id: u64, grown: &Grown) -> Option<Self> {
        let mut ids: Vec<u64> = fs::read_dir(home.join("cmd"))
            .ok()?
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
            .filter(|&later| later > id)
            .collect();
        ids.sort_unstable();
        let mut later = Self::default();
        for id in ids {
            let folder = home.join("cmd").join(id.to_string());
            let undone = folder.join("undone").exists();
            let (applied, taken_back) = match others::read(home, id) {
                Ok(other) => (Some(other.applied), other.taken_back),
                Err(_) => (None, Vec::new()),
            };
            later.add(id, true, Some(taken_back), grown);
            if !later.add(id, undone, applied, grown) {
                break;
            }
        }
        Some(later)
    }
    /// Add the next command, or the part of it that its hold took back as an
    /// undone one. False when no later one counts any more.
    fn add(&mut self, id: u64, undone: bool, effects: Option<Vec<Effect>>, grown: &Grown) -> bool {
        let Some(effects) = effects else {
            if !undone {
                self.unreadable = Some(id);
            }
            return undone;
        };
        if !undone {
            self.renames.extend(effects.iter());
        }
        let mut of_files: HashMap<Inode, Vec<Effect>> = HashMap::new();
        for e in effects {
            if let Some(file) = e.note.before.as_ref().map(names::inode)
                && grown.contains(&file)
            {
                of_files.entry(file).or_default().push(e);
            }
        }
        if !of_files.is_empty() {
            for file in of_files.keys() {
                let at = self.commands.len();
                self.by_file.entry(*file).or_default().push(at);
            }
            self.commands.push(Later {
                id,
                undone,
                effects: of_files,
                posts: OnceCell::new(),
            });
        }
        true
    }
    /// The first later command that recorded the same file decides, unless
    /// it only changed its size and never below the prefix. `grown` is the
    /// state the undone command left. `posts` reads what a command left, and
    /// `whole` says whether a kept version is still as recorded.
    fn decide(
        &self,
        before: &State,
        grown: Option<State>,
        posts: &dyn Fn(u64) -> Vec<State>,
        whole: &dyn Fn(u64, &str, &State) -> bool,
    ) -> Decided {
        let file = names::inode(before);
        let mut grown: Vec<State> = grown.into_iter().collect();
        for &at in self.by_file.get(&file).into_iter().flatten() {
            let later = &self.commands[at];
            // The command's changes to the file, in order, each with the
            // state it found.
            let all = || {
                later.effects[&file].iter().filter_map(|e| {
                    let found = e.note.before.as_ref().filter(|b| b.same_inode(before))?;
                    Some((e, found))
                })
            };
            let same: Vec<_> = all().filter(|(e, _)| e.fault.is_none()).collect();
            let Some(&(mut e, first)) = same.first() else {
                continue;
            };
            let carries = grown.iter().any(|g| same_version(g, first));
            // A growth that stays at or above the prefix keeps it: the state
            // the command's next change found still starts with it, so a copy
            // that change kept serves.
            let mut kept = first;
            if carries {
                for pair in same.windows(2) {
                    let ((x, _), (next, next_before)) = (pair[0], pair[1]);
                    if x.op != "size" || next_before.size < before.size {
                        break;
                    }
                    (e, kept) = (next, next_before);
                }
            }
            let only_sizes = all().all(|(x, found)| x.op == "size" && found.size >= before.size);
            if only_sizes && carries {
                let left = later.posts.get_or_init(|| by_file(posts(later.id)));
                grown.extend(
                    left.get(&file)
                        .into_iter()
                        .flatten()
                        .filter(|s| s.same_inode(before) && s.size >= before.size)
                        .cloned(),
                );
                continue;
            }
            if carries
                && !e.quarantine.is_empty()
                && kept.size >= before.size
                && whole(later.id, &e.quarantine, kept)
            {
                return Ok(Prefix::Copy(
                    Path::new("q/main")
                        .join(later.id.to_string())
                        .join(&e.quarantine),
                ));
            }
            if !later.undone {
                return Ok(Prefix::Later(later.id));
            }
        }
        match self.unreadable {
            Some(id) => Ok(Prefix::Later(id)),
            None => Err(grown),
        }
    }
}

fn by_file(states: Vec<State>) -> HashMap<Inode, Vec<State>> {
    let mut files: HashMap<Inode, Vec<State>> = HashMap::new();
    for state in states {
        files.entry(names::inode(&state)).or_default().push(state);
    }
    files
}

/// What the search for the prefixes of one command reads. Each part is read
/// once, when a file first needs it.
struct Sources<'a> {
    home: &'a Path,
    /// The recovery folder of this undo.
    own: &'a Path,
    id: u64,
    start_ns: u64,
    grown: Grown,
    versions: OwnVersions,
    /// The command's own renames.
    renames: Renames,
    /// What the command left: names and states, by file.
    posts: OnceCell<HashMap<Inode, Vec<(String, State)>>>,
    /// The time of its last effect.
    last_ns: u64,
    end_ns: OnceCell<Option<u64>>,
    later: OnceCell<Option<LaterCommands>>,
    logged: OnceCell<LoggedVersions>,
    /// The names in the store's data handles, by the file they recorded.
    handles: OnceCell<HashMap<Inode, Vec<String>>>,
}

impl<'a> Sources<'a> {
    fn new(home: &'a Path, own: &'a Path, record: &journal::Record) -> Self {
        let applied = |e: &&Effect| record.outcomes.get(&e.seq) != Some(&false);
        Self {
            home,
            own,
            id: record.meta.id,
            start_ns: record.meta.start_ns,
            grown: record
                .effects
                .iter()
                .filter(|e| e.op == "size")
                .filter_map(|e| e.note.before.as_ref().map(names::inode))
                .collect(),
            versions: OwnVersions::new(&record.effects),
            renames: Renames::new(record.effects.iter().filter(applied)),
            posts: OnceCell::new(),
            last_ns: newer::last_ns(record),
            end_ns: OnceCell::new(),
            later: OnceCell::new(),
            logged: OnceCell::new(),
            handles: OnceCell::new(),
        }
    }
    fn command(&self) -> PathBuf {
        self.home.join("cmd").join(self.id.to_string())
    }
    /// The first name at which the command left the file `before`. A state
    /// that was read late and shows a later change is not the command's
    /// (decision 0074).
    fn left(&self, before: &State) -> Option<&(String, State)> {
        let posts = self.posts.get_or_init(|| {
            let mut files: HashMap<Inode, Vec<(String, State)>> = HashMap::new();
            let states = journal::post_states(&self.command()).unwrap_or_default();
            let ended = self.end_ns().is_some();
            for (name, state) in states.known {
                let theirs = |state: &State| {
                    ended
                        || !states.late.contains(&name)
                        || !newer::changed_after(state, self.last_ns)
                };
                if let Some(state) = state.filter(theirs) {
                    let of_file = files.entry(names::inode(&state)).or_default();
                    of_file.push((name, state));
                }
            }
            files
        });
        let mut found = posts.get(&names::inode(before))?.iter();
        found.find(|(_, state)| state.same_inode(before))
    }
    fn end_ns(&self) -> Option<u64> {
        *self.end_ns.get_or_init(|| {
            journal::read_json_optional::<journal::End>(&self.command().join("end"))
                .ok()
                .flatten()
                .map(|end| end.end_ns)
        })
    }
    fn later(&self) -> Option<&LaterCommands> {
        self.later
            .get_or_init(|| LaterCommands::read(self.home, self.id, &self.grown))
            .as_ref()
    }
    fn logged(&self) -> &LoggedVersions {
        self.logged.get_or_init(|| {
            LoggedVersions::read(self.home, self.own, self.id, self.start_ns, &self.grown)
        })
    }
    /// Whether `state` is the file as the command left it. `grown` are the
    /// states known to start with the prefix. Without one (the command moved
    /// the file's folder), its last change must fall inside the command's
    /// run.
    fn as_grown(&self, before: &State, grown: &[State], state: &State) -> bool {
        if !grown.is_empty() {
            return grown.iter().any(|g| same_version(g, state));
        }
        self.end_ns().is_some_and(|end| {
            let changed = u64::try_from(state.mtime)
                .unwrap_or(0)
                .saturating_mul(1_000_000_000)
                .saturating_add(u64::try_from(state.mtime_ns).unwrap_or(0));
            let slack = u64::try_from(crate::rotation::BIRTH_SLACK_NS).unwrap_or(0);
            state.mode & libc::S_IFMT == libc::S_IFREG
                && state.size >= before.size
                && (self.start_ns.saturating_sub(slack)..=end).contains(&changed)
        })
    }
}

/// The name of a prefix until it is on the disk.
fn staging(target: &Path) -> PathBuf {
    let mut name = target.as_os_str().to_owned();
    name.push("-staging");
    name.into()
}

impl Undo {
    /// Copy the original prefix of each file that only grew. The source is
    /// a kept copy of the same file in this command, the live file, or a
    /// later command's kept copy of it (see `later_prefix`). The live file
    /// counts only when it passed the conflict check: unchanged since the
    /// command, or put back by an undo of a later command. A file changed
    /// since, even in place, may not start with the original bytes. With
    /// `force` a prefix found nowhere is reported and that effect left as it
    /// is; without, the undo stops before any change.
    pub(super) fn prepare_sizes(
        &mut self,
        record: &journal::Record,
        force: bool,
    ) -> io::Result<()> {
        let (home, own) = (self.home.clone(), self.backup_path.clone());
        let sources = Sources::new(&home, &own, record);
        let mut staged = disk::Written::new(&own)?;
        let mut names = Vec::new();
        for e in record
            .effects
            .iter()
            .filter(|e| e.op == "size" && record.outcomes.get(&e.seq) != Some(&false))
        {
            if self.leave.skips(e.seq) {
                continue;
            }
            let target = self.backup_path.join(format!("size-{}", e.seq));
            if target.exists() {
                continue;
            }
            let before = e
                .note
                .before
                .as_ref()
                .ok_or_else(|| io::Error::other("missing size metadata"))?;
            let source = match self.prefix(&sources, e, before) {
                Prefix::Copy(source) => source,
                Prefix::Later(later) => {
                    return Err(io::Error::other(format!(
                        "{} grew in command {} and command {later} changed it since; undo command {later} first; nothing restored",
                        e.path, record.meta.id
                    )));
                }
                // Replaced outside Saqta where no conflict check saw it (a
                // folder above moved): the conflict refusal, as for any
                // replaced path (decision 0043).
                // A resume names --resume --force: plain --force refuses
                // while an undo is unfinished.
                Prefix::Gone if !force => {
                    return Err(io::Error::other(format!(
                        "missing original prefix for grown file; {}",
                        conflict_message_naming(
                            record.meta.id,
                            std::slice::from_ref(&e.path),
                            &self.backup_path,
                            &undo_command(record.meta.id, self.resuming, true),
                        )
                    )));
                }
                Prefix::Gone => {
                    self.output.line(format_args!(
                        "{}: left as it is: the file grew in command {} and was replaced since; no kept copy has its original bytes",
                        e.path, record.meta.id
                    ));
                    self.lost_prefixes.insert(e.seq);
                    continue;
                }
            };
            staged.add(self.stage_prefix(e.seq, before, &source)?)?;
            names.push(target);
        }
        // Together, and before the undo changes anything in the project. A
        // prefix gets its name only when it is on the disk.
        staged.sync()?;
        for target in names {
            self.rename(&staging(&target), &target)?;
        }
        Ok(())
    }
    fn stage_prefix(&self, seq: u64, before: &State, source: &Path) -> io::Result<File> {
        let at = self.parent(source)?;
        let mut source = File::from(sys::open_at(
            at.fd.as_raw_fd(),
            &at.name,
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
            0,
        )?);
        let staging = staging(&self.backup_path.join(format!("size-{seq}")));
        if staging.exists() {
            let partial = format!("size-{seq}-partial-{}", journal::now());
            self.rename(&staging, &self.backup_path.join(partial))?;
        }
        let at = self.parent(&staging)?;
        let mut dst = File::from(sys::open_at(
            at.fd.as_raw_fd(),
            &at.name,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW,
            0o600,
        )?);
        use std::io::Read;
        if io::copy(&mut (&mut source).take(before.size as u64), &mut dst)? != before.size as u64 {
            return Err(io::Error::other("short original prefix; originals kept"));
        }
        sys::metadata_fd(dst.as_raw_fd(), before.mode, before.mtime, before.mtime_ns)?;
        Ok(dst)
    }
    fn prefix(&mut self, sources: &Sources<'_>, e: &Effect, before: &State) -> Prefix {
        if let Some(kept) = sources.versions.from(e.seq, before) {
            return Prefix::Copy(self.qpath.join(kept));
        }
        // Where the command left the grown file: its name followed through
        // the command's own later renames.
        let left = journal::path(&e.path)
            .ok()
            .map(|p| sources.renames.after(e.seq, p));
        if let Some(p) = &left
            && self.state(p).ok().flatten().is_some_and(|s| {
                s.mode & libc::S_IFMT == libc::S_IFREG
                    && s.size >= before.size
                    && !self.recovery.conflicts.contains(&journal::display(p))
            })
            && !sources.logged().rewrote(before)
        {
            return Prefix::Copy(p.clone());
        }
        self.later_prefix(sources, before, left)
    }
    /// Where the original prefix of a grown file is, when the file at its
    /// name no longer has it. The first later command not undone that
    /// recorded the same file decides (an undone one only lends its kept
    /// copy): if it kept a copy of the file exactly as the command left it,
    /// that copy's first bytes are the original. If it changed the file some
    /// other way, undo that command first. `left` is where the command left
    /// the file, for when no post-state names it (a folder above it moved).
    fn later_prefix(
        &mut self,
        sources: &Sources<'_>,
        before: &State,
        left: Option<PathBuf>,
    ) -> Prefix {
        let found = sources.left(before);
        // Where the grown file is now, followed through later renames and
        // exchanges of it or of a folder above it.
        let name = found.map_or(left, |(name, _)| journal::path(name).ok());
        let Some(later) = sources.later() else {
            return Prefix::Gone;
        };
        let posts = |id: u64| {
            let folder = self.home.join("cmd").join(id.to_string());
            let known = journal::post_states(&folder).map(|posts| posts.known);
            known.unwrap_or_default().into_values().flatten().collect()
        };
        let whole = |id: u64, quarantine: &str, kept: &State| {
            let folder = self.home.join("q/main").join(id.to_string());
            self.state(&folder.join(quarantine))
                .ok()
                .flatten()
                .is_some_and(|s| same_version(&s, kept))
        };
        let state = found.map(|(_, state)| state.clone());
        let grown = match later.decide(before, state, &posts, &whole) {
            Ok(Prefix::Copy(copy)) => return Prefix::Copy(self.home.join(copy)),
            Ok(decided) => return decided,
            Err(grown) => grown,
        };
        // An undo --force of an earlier command may have moved the grown file
        // aside, unchanged, into its recovery folder.
        let as_grown = |s: &State| s.same_inode(before) && sources.as_grown(before, &grown, s);
        // Without a post-state, the file must also not have been rewritten
        // in place by an earlier command's undo since.
        if let Some(p) = name.map(|p| later.renames.all(p))
            && self.state(&p).ok().flatten().is_some_and(|s| as_grown(&s))
            && (!grown.is_empty() || !sources.logged().rewrote(before))
        {
            return Prefix::Copy(p);
        }
        self.recorded_name(sources, before, &as_grown)
            .or_else(|| self.displaced_copy(sources, before, &as_grown))
            .map_or(Prefix::Gone, Prefix::Copy)
    }
    /// The first name in the command's effects, or else in the store's data
    /// handles, that has the file as it grew.
    fn recorded_name(
        &mut self,
        sources: &Sources<'_>,
        before: &State,
        as_grown: &dyn Fn(&State) -> bool,
    ) -> Option<PathBuf> {
        let file = names::inode(before);
        let mut names = self.candidates(file);
        names.retain(|name| self.aliases.places.contains_key(name));
        let handles = sources.handles.get_or_init(|| {
            let mut files: HashMap<Inode, Vec<String>> = HashMap::new();
            for (name, state) in &self.data_handles {
                let of_file = files.entry(names::inode(state)).or_default();
                of_file.push(name.clone());
            }
            files
        });
        names.extend(handles.get(&file).into_iter().flatten().cloned());
        names
            .into_iter()
            .filter_map(|name| journal::path(&name).ok().map(|p| (name, p)))
            .find(|(name, p)| {
                self.state(p).ok().flatten().is_some_and(|s| {
                    as_grown(&s) && (!p.starts_with(&self.home) || self.verified_handle(name, &s))
                })
            })
            .map(|(_, p)| p)
    }
    /// A copy that an earlier undo --force moved aside: its recovery.log
    /// records the state the file had then. Saqta's own recovery folders
    /// are not changed after the undo, so a copy of the logged size still
    /// has the logged bytes.
    fn displaced_copy(
        &self,
        sources: &Sources<'_>,
        before: &State,
        as_grown: &dyn Fn(&State) -> bool,
    ) -> Option<PathBuf> {
        sources
            .logged()
            .of(before)
            .filter(|logged| as_grown(&logged.state))
            .find_map(|logged| {
                let copy = logged.copy.clone()?;
                self.state(&copy)
                    .ok()
                    .flatten()
                    .filter(|s| {
                        s.mode & libc::S_IFMT == libc::S_IFREG && s.size == logged.state.size
                    })
                    .map(|_| copy)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// A version of one of three files. A number can be used again.
    fn version() -> impl Strategy<Value = State> {
        (0..3u64, 1..3u32, 0..5i64).prop_map(|(ino, generation, size)| {
            let mut state = names::tests::state(ino);
            state.incarnation.generation = Some(generation);
            state.size = size;
            state
        })
    }
    fn change() -> impl Strategy<Value = Effect> {
        let kept = prop::option::weighted(0.7, version());
        (names::tests::effect(), kept, 0..9u8).prop_map(|(mut e, before, other)| {
            // Most changes of a file that grew are growth again.
            if other < 6 {
                e.op = "size".into();
            }
            if other % 2 == 0 {
                e.quarantine = format!("kept-{other}");
            }
            if other == 7 {
                e.fault = Some(journal::Fault::Other);
            }
            e.note.before = before;
            e
        })
    }
    fn numbered(effects: Vec<Effect>) -> Vec<Effect> {
        let number = |(i, mut e): (usize, Effect)| {
            e.seq = i as u64 + 1;
            e
        };
        effects.into_iter().enumerate().map(number).collect()
    }
    fn all_files() -> Grown {
        (0..3).map(|ino| (1, ino)).collect()
    }

    /// A later command, as it is in the store.
    #[derive(Clone, Debug)]
    struct Stored {
        undone: bool,
        effects: Option<Vec<Effect>>,
        posts: Vec<State>,
    }
    fn stored() -> impl Strategy<Value = Stored> {
        (
            any::<bool>(),
            prop::option::weighted(0.9, proptest::collection::vec(change(), 0..5)),
            proptest::collection::vec(version(), 0..3),
        )
            .prop_map(|(undone, effects, posts)| Stored {
                undone,
                effects: effects.map(numbered),
                posts,
            })
    }

    /// The plain definition: read every later command again for each file.
    fn plain_decide(
        commands: &[Stored],
        before: &State,
        grown: Option<State>,
        whole: &dyn Fn(u64, &str, &State) -> bool,
    ) -> Decided {
        let mut grown: Vec<State> = grown.into_iter().collect();
        for (at, command) in commands.iter().enumerate() {
            let later = at as u64 + 1;
            let Some(effects) = &command.effects else {
                if command.undone {
                    continue;
                }
                return Ok(Prefix::Later(later));
            };
            let same: Vec<(&Effect, &State)> = effects
                .iter()
                .filter(|e| e.fault.is_none())
                .filter_map(|e| Some((e, e.note.before.as_ref()?)))
                .filter(|(_, b)| b.same_inode(before))
                .collect();
            let Some(&(mut e, first)) = same.first() else {
                continue;
            };
            let carries = grown.iter().any(|g| same_version(g, first));
            let mut kept = first;
            if carries {
                for pair in same.windows(2) {
                    let ((x, _), (next, next_before)) = (pair[0], pair[1]);
                    if x.op != "size" || next_before.size < before.size {
                        break;
                    }
                    (e, kept) = (next, next_before);
                }
            }
            let only_sizes = effects
                .iter()
                .filter_map(|x| Some((x, x.note.before.as_ref()?)))
                .filter(|(_, b)| b.same_inode(before))
                .all(|(x, b)| x.op == "size" && b.size >= before.size);
            if only_sizes && carries {
                let posts = command.posts.iter();
                grown.extend(
                    posts
                        .filter(|s| s.same_inode(before) && s.size >= before.size)
                        .cloned(),
                );
                continue;
            }
            if carries
                && !e.quarantine.is_empty()
                && kept.size >= before.size
                && whole(later, &e.quarantine, kept)
            {
                return Ok(Prefix::Copy(
                    Path::new("q/main")
                        .join(later.to_string())
                        .join(&e.quarantine),
                ));
            }
            if command.undone {
                continue;
            }
            return Ok(Prefix::Later(later));
        }
        Err(grown)
    }

    fn sorted(decided: Decided) -> Decided {
        decided.map_err(|mut states| {
            states.sort_by_key(|s| (s.ino, s.incarnation.generation, s.size));
            states
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2048))]

        #[test]
        fn later_commands_decide_like_when_each_is_read_for_each_file(
            commands in proptest::collection::vec(stored(), 0..6),
            before in version(),
            left in prop::option::weighted(0.8, version()),
            path in names::tests::name(),
            odd in any::<bool>(),
        ) {
            // The command left the file `before`, so `left` is that file.
            let left = left.map(|left| State {
                ino: before.ino,
                incarnation: before.incarnation,
                ..left
            });
            let mut later = LaterCommands::default();
            for (at, command) in commands.iter().enumerate() {
                let effects = command.effects.clone();
                if !later.add(at as u64 + 1, command.undone, effects, &all_files()) {
                    break;
                }
            }
            let whole = |id: u64, _: &str, _: &State| id.is_multiple_of(2) || odd;
            let posts = |id: u64| commands[id as usize - 1].posts.clone();
            let found = later.decide(&before, left.clone(), &posts, &whole);
            let expected = plain_decide(&commands, &before, left, &whole);
            let undecided = expected.is_err();
            prop_assert_eq!(sorted(found), sorted(expected));
            if undecided {
                let start = journal::path(&path).unwrap();
                let mut one_by_one = start.clone();
                for command in commands.iter().filter(|c| !c.undone) {
                    let effects = command.effects.iter().flatten();
                    one_by_one = Renames::new(effects).all(one_by_one);
                }
                prop_assert_eq!(later.renames.all(start), one_by_one);
            }
        }

        #[test]
        fn a_kept_version_is_found_like_in_every_effect(
            effects in proptest::collection::vec(change(), 0..10),
            before in version(),
        ) {
            let effects = numbered(effects);
            let versions = OwnVersions::new(&effects);
            for seq in 0..11 {
                let expected = effects
                    .iter()
                    .filter(|other| other.seq >= seq && !other.quarantine.is_empty())
                    .find(|other| {
                        let state = other.note.before.as_ref();
                        state.is_some_and(|s| s.same_inode(&before))
                    })
                    .map(|other| other.quarantine.as_str());
                prop_assert_eq!(versions.from(seq, &before), expected);
            }
        }

        #[test]
        fn logged_versions_are_found_like_in_every_line(
            logs in proptest::collection::vec(
                (any::<bool>(), proptest::collection::vec((version(), 0..6u8), 0..6)),
                0..4,
            ),
            before in version(),
        ) {
            let mut versions = LoggedVersions::default();
            let mut expected = Vec::new();
            for (at, (rewrote, lines)) in logs.iter().enumerate() {
                let folder = PathBuf::from(format!("/undo-{at}"));
                let mut log = Vec::new();
                for (serial, (state, damage)) in lines.iter().enumerate() {
                    let text = serde_json::to_string(state).unwrap();
                    // A cut line, one with a bad serial, or a whole one.
                    let (line, copy) = match damage {
                        0 => (format!("{serial}\t/a").into_bytes(), None),
                        1 => ([b"\xff\t/a\t", text.as_bytes()].concat(), Some(None)),
                        _ => {
                            let copy = folder.join(serial.to_string());
                            (format!("{serial}\t/a\t{text}").into_bytes(), Some(Some(copy)))
                        }
                    };
                    log.extend(line);
                    log.push(b'\n');
                    if let Some(copy) = copy
                        && state.same_inode(&before)
                    {
                        expected.push((state.clone(), copy, *rewrote));
                    }
                }
                versions.add(&folder, &log, *rewrote, &all_files());
            }
            let found: Vec<_> = versions
                .of(&before)
                .map(|logged| (logged.state.clone(), logged.copy.clone(), logged.rewrote))
                .collect();
            prop_assert_eq!(versions.rewrote(&before), expected.iter().any(|(_, _, r)| *r));
            prop_assert_eq!(found, expected);
        }
    }
}
