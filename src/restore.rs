//! Undo checks conflicts, plans reverse effects and keeps alias lineage.
mod below;
mod checkpoints;
mod control;
pub(crate) mod copies;
pub mod dependencies;
mod disk;
pub mod folders;
pub(crate) mod kept;
mod known;
mod names;
mod needs;
pub mod newer;
mod objects;
#[cfg(test)]
pub(crate) use names::tests as random;
mod origins;
mod others;
mod prefixes;
mod relocate;
mod removed;
pub(crate) mod stands;
mod steps;
mod units;
mod unreached;
mod versions;
use crate::{
    journal::{self, Effect, State},
    output::Progress,
    paths, sys,
};
use anyhow::{Context, Result, bail};
use folders::Folders;
use known::Known;
use names::{Inode, List, Marks, Names, Subtrees};
use origins::Touched;
use removed::Removed;
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ffi::{CString, OsStr},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
    rc::Rc,
    time::Instant,
};
pub use versions::Versions;

fn cstr(p: &OsStr) -> io::Result<CString> {
    CString::new(p.as_bytes()).map_err(io::Error::other)
}
fn data_handle_path(home: &Path, path: &Path) -> bool {
    recovery_folder(home, path).is_some()
}
/// The recovery folder that `path`, a file an undo moved aside, is in. None
/// for any other path.
fn recovery_folder(home: &Path, path: &Path) -> Option<PathBuf> {
    let tail = path.strip_prefix(home).ok()?;
    let parts: Vec<_> = tail.iter().map(OsStr::as_bytes).collect();
    let digits = |value: &[u8]| !value.is_empty() && value.iter().all(u8::is_ascii_digit);
    let (depth, slot) = match parts.as_slice() {
        [b"q", b"main", undo, slot, ..] if undo.starts_with(b"undo-") => (3, *slot),
        [b"holds", id, b"restore", slot, ..] if digits(id) => (3, *slot),
        [b"holds", id, b"release", b"recovery", slot, ..] if digits(id) => (4, *slot),
        _ => return None,
    };
    digits(slot.strip_prefix(b"inode-").unwrap_or(slot))
        .then(|| home.join(tail.iter().take(depth).collect::<PathBuf>()))
}

struct Parent {
    fd: Rc<OwnedFd>,
    name: CString,
}
#[derive(Clone, PartialEq, Serialize, Deserialize)]
enum Action {
    Move {
        from: String,
        to: String,
    },
    Copy {
        from: String,
        to: String,
    },
    Write {
        from: String,
        to: String,
        before: State,
    },
    Directory {
        path: String,
        before: State,
    },
    Exchange {
        a: String,
        b: String,
        first: State,
        second: State,
    },
}
#[derive(Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Recovery {
    /// The last line of the undo log that this state contains. None in a
    /// state that alpha.3 wrote.
    #[serde(skip_serializing_if = "Option::is_none")]
    logged: Option<u64>,
    completed_through: Option<u64>,
    origins: Names<(State, State)>,
    #[serde(skip_serializing_if = "Names::is_empty")]
    alias_parents: Names<State>,
    /// Paths an earlier command's undo moved after this command ran, and
    /// their names now (`relocate`). Kept so a resumed undo uses the same.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    places: BTreeMap<String, String>,
    /// Effects whose kept copy changed since (--force): the copy moves to
    /// the recovery folder and the path is left as it is.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    changed_preimages: BTreeSet<u64>,
    #[serde(skip_serializing_if = "Names::is_empty")]
    repaired_aliases: Names<(State, State)>,
    serial: u64,
    conflicts: Marks,
    git_indexes: Marks,
    pending: List<Action>,
    effect: u64,
    cursor: usize,
    before: Option<State>,
    steps: u64,
    data_handles: Names<State>,
    /// Paths under a folder that is gone or is now a file (--force makes it).
    #[serde(skip_serializing_if = "HashSet::is_empty")]
    orphans: HashSet<String>,
    /// The current effect's plan in units, with what planning each changed
    /// in the bookkeeping (decision 0052).
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    units: List<units::Unit>,
    /// What the plan expects at each project path it names: the state when
    /// planned, or after the last action that changed it.
    #[serde(skip_serializing_if = "Names::is_empty")]
    expected: Names<Option<State>>,
    /// Names the current modify or size effect already put back. Planning
    /// it again skips them.
    #[serde(skip_serializing_if = "HashSet::is_empty")]
    finished: Marks,
    /// The current effect's plan leaves a path as it is: the summary doesn't
    /// count the effect.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    noted: bool,
    /// Effects that the start of this undo left out, because of what was on
    /// the disk then. An older Saqta doesn't know them and reverses them.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    left_out: BTreeSet<u64>,
}
struct Undo {
    home: PathBuf,
    data_handles: BTreeMap<String, State>,
    /// The record of folders that stand for others, once there is one to add.
    stands: Option<stands::Log>,
    root: OwnedFd,
    qfd: Rc<OwnedFd>,
    backup_fd: Rc<OwnedFd>,
    checkpoints: checkpoints::Checkpoints,
    absent: HashSet<PathBuf>,
    moved: disk::MovedLog,
    /// Files with restored bytes that are not on the disk yet.
    written: disk::Written,
    /// The same files where they are now, each with its state and the kept
    /// bytes.
    wrote: BTreeMap<PathBuf, (State, PathBuf)>,
    /// The notes of an automatic restore, once there is one.
    notes: Option<File>,
    /// For a resume: the effects from this one on are those that an earlier
    /// run may have undone.
    earlier_run: Option<u64>,
    recovery: Recovery,
    backup_path: PathBuf,
    qpath: PathBuf,
    aliases: Aliases,
    /// The versions that the command had in each file.
    had: Versions,
    /// Where the files are that these names and the origins hold. Built when
    /// a modify or size effect first asks.
    known: Option<Known>,
    alias_keys: BTreeSet<(u64, u64)>,
    output: Progress<io::Stdout>,
    /// What it leaves as it is (decision 0075).
    leave: objects::Leave,
    /// The names at which the command had something that it made itself.
    made: HashSet<PathBuf>,
    /// The effects on what someone else removed already: not counted, also
    /// when the undo made a folder again to go through it.
    gone: BTreeSet<u64>,
    /// Size-only growth whose original bytes are gone: the file was replaced
    /// after the command. Only --force leaves these as they are.
    lost_prefixes: BTreeSet<u64>,
    /// --force: make a missing parent folder instead of stopping partway.
    force: bool,
    /// The command being undone, for messages.
    id: u64,
    /// This run continues an undo that stopped partway.
    resuming: bool,
    /// Set just before the first action runs: from then on, files may have
    /// changed (decision 0050).
    began: Rc<Cell<bool>>,
    /// An automatic restore (a hold): it prints nothing.
    automatic: bool,
    /// Folders that stand and get files back, with the permission bits that
    /// they end with (decision 0069).
    folders: Folders,
    /// The unit start already compared with the disk, or just planned from
    /// it (decision 0052).
    checked: Option<usize>,
    /// A resumed --force run over changed paths whose unit at the cursor
    /// never started: plan the rest of that effect again first.
    stale: Option<Vec<String>>,
}
impl Undo {
    fn parent(&self, p: &Path) -> io::Result<Parent> {
        let parent = p
            .parent()
            .ok_or_else(|| io::Error::other("path has no parent"))?;
        let pinned = if parent.as_os_str() == self.qpath.as_os_str() {
            Some(&self.qfd)
        } else if parent.as_os_str() == self.backup_path.as_os_str() {
            Some(&self.backup_fd)
        } else {
            None
        };
        if let Some(fd) = pinned {
            return Ok(Parent {
                fd: Rc::clone(fd),
                name: cstr(
                    p.file_name()
                        .ok_or_else(|| io::Error::other("cannot restore root"))?,
                )?,
            });
        }
        let parent = parent.strip_prefix("/").map_err(io::Error::other)?;
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        Ok(Parent {
            fd: Rc::new(sys::open_restore_parent(
                self.root.as_raw_fd(),
                &cstr(parent.as_os_str())?,
            )?),
            name: cstr(
                p.file_name()
                    .ok_or_else(|| io::Error::other("cannot restore root"))?,
            )?,
        })
    }
    fn state(&self, p: &Path) -> io::Result<Option<State>> {
        if p.parent().is_some_and(|parent| {
            parent.as_os_str() == self.qpath.as_os_str()
                || parent.as_os_str() == self.backup_path.as_os_str()
        }) {
            let at = self.parent(p)?;
            return journal::state_at(at.fd.as_raw_fd(), &at.name);
        }
        current_secure(self.root.as_raw_fd(), p)
    }
    fn save_state(&mut self) -> io::Result<()> {
        self.checkpoints.record(&mut self.recovery)
    }
    fn push_move(&mut self, from: &Path, to: &Path) {
        self.recovery.pending.push(Action::Move {
            from: journal::display(from),
            to: journal::display(to),
        });
    }
    fn push_copy(&mut self, from: &Path, to: &Path) {
        self.recovery.pending.push(Action::Copy {
            from: journal::display(from),
            to: journal::display(to),
        });
    }
    fn save_current(&mut self, p: &Path) -> io::Result<Option<(PathBuf, State)>> {
        self.repair_target(p)?;
        let at = match self.parent(p) {
            Ok(at) => at,
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) => {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        let Some(raw) = sys::stat_at(at.fd.as_raw_fd(), &at.name)? else {
            return Ok(None);
        };
        let shared = raw.st_nlink > 1;
        let st = State::at(at.fd.as_raw_fd(), &at.name, &raw);
        // Moving an entry aside reads the project: a unit starts here.
        self.recovery.begin_unit(None);
        self.recovery.serial += 1;
        let saved = self.backup_path.join(self.recovery.serial.to_string());
        self.moved.write(self.recovery.serial, p, &st)?;
        self.push_move(p, &saved);
        let retained = if st.directory() || (st.mode & libc::S_IFMT == libc::S_IFREG && shared) {
            // Keep an inode handle for older alias repairs, and an independent
            // numeric snapshot for the user. Later writes cannot change that snapshot.
            let held = self
                .backup_path
                .join(format!("inode-{}", self.recovery.serial));
            self.push_move(&saved, &held);
            self.push_copy(&held, &saved);
            held
        } else {
            saved.clone()
        };
        self.retain_data_handles(p, &retained)?;
        if self.recovery.take_git_index(&journal::display(p)) {
            self.output.line(format_args!(
                "kept the newer git index in {} (git rewrites it on commands like git status)",
                journal::display(&saved)
            ));
        }
        Ok(Some((retained, st)))
    }
    fn retain_data_handles(&mut self, source: &Path, retained: &Path) -> io::Result<()> {
        let Some(state) = self.state(source)? else {
            return Ok(());
        };
        if state.mode & libc::S_IFMT == libc::S_IFREG && state.incarnation.available() {
            self.recovery.set_handle(retained, state);
        } else if state.directory() {
            for entry in fs::read_dir(source)? {
                let entry = entry?;
                self.retain_data_handles(&entry.path(), &retained.join(entry.file_name()))?;
            }
        }
        Ok(())
    }
    fn verified_handle(&self, name: &str, current: &State) -> bool {
        journal::path(name).is_ok_and(|path| {
            data_handle_path(&self.home, &path)
                && self
                    .recovery
                    .data_handles
                    .get(&path)
                    .or_else(|| self.data_handles.get(name))
                    .is_some_and(|recorded| current.same_inode(recorded))
        })
    }
    /// Copy a kept file that changed since its command into the recovery
    /// folder, logged like a displaced version: the store's copy may be
    /// collected, and its other names may change it again.
    fn keep_changed_preimage(&mut self, e: &Effect) -> io::Result<()> {
        let kept = self.qpath.join(&e.quarantine);
        let Some(st) = self.state(&kept)? else {
            return Ok(());
        };
        self.recovery.serial += 1;
        self.moved.write(self.recovery.serial, &kept, &st)?;
        let copy = self.backup_path.join(self.recovery.serial.to_string());
        self.push_copy(&kept, &copy);
        Ok(())
    }
    fn repair_target(&self, path: &Path) -> io::Result<()> {
        if path.starts_with(&self.home) {
            let name = journal::display(path);
            if !self
                .state(path)?
                .is_some_and(|current| self.verified_handle(&name, &current))
            {
                return Err(io::Error::other(format!(
                    "paths changed: unverified recovery data handle {}; kept both versions",
                    path.display()
                )));
            }
        }
        Ok(())
    }
    fn keep_move_input(&mut self, p: &Path) -> io::Result<()> {
        self.recovery.begin_unit(None);
        if self.recovery.take_conflict(&journal::display(p))
            && let Some((saved, _)) = self.save_current(p)?
        {
            self.push_copy(&saved, p);
        }
        Ok(())
    }
    /// --force, and a folder above `p` is gone or is now a file: a later
    /// change moved it. Move a blocking file aside like any newer version,
    /// then make the missing folders with the mode of the nearest folder
    /// that is still there.
    fn make_parents(&mut self, p: &Path) -> io::Result<()> {
        let ancestors: Vec<PathBuf> = p
            .ancestors()
            .skip(1)
            .filter(|a| a.parent().is_some())
            .map(Path::to_path_buf)
            .collect();
        let mut mode = libc::S_IFDIR | 0o755;
        let mut making = false;
        for a in ancestors.into_iter().rev() {
            if !making {
                match self.state(&a)? {
                    Some(s) if s.directory() => {
                        mode = s.mode;
                        continue;
                    }
                    Some(_) => {
                        self.save_current(&a)?;
                    }
                    None => {}
                }
                making = true;
            }
            let path = journal::display(&a);
            let before = self.new_folder(&path, mode);
            mode = before.mode;
            self.recovery
                .pending
                .push(Action::Directory { path, before });
        }
        Ok(())
    }
    /// The state for a folder that stands for no older one. It is in a
    /// folder with this `mode`.
    fn new_folder(&self, name: &str, mode: u32) -> State {
        let now = journal::now();
        let bits = self.folders.get(name);
        State {
            mode: bits.map_or(mode, |bits| libc::S_IFDIR | folders::working(*bits)),
            dev: 0,
            ino: 0,
            size: 0,
            mtime: i64::try_from(now / 1_000_000_000).unwrap_or(0),
            mtime_ns: i64::try_from(now % 1_000_000_000).unwrap_or(0),
            incarnation: sys::Incarnation::default(),
        }
    }
    fn regular_file(&self, p: &Path) -> Option<Inode> {
        let state = self.state(p).ok().flatten()?;
        (state.mode & libc::S_IFMT == libc::S_IFREG).then(|| names::inode(&state))
    }
    fn know_names(&mut self) {
        if self.known.is_some() {
            return;
        }
        let mut known = Known::default();
        for name in self.aliases.places.keys() {
            if let Ok(path) = journal::path(name) {
                known.add(&path, &|p| self.regular_file(p));
            }
        }
        for (name, _) in self.recovery.origins.iter() {
            known.add(name, &|p| self.regular_file(p));
        }
        self.known = Some(known);
    }
    /// The undo changed `path`: names there and below it hold other files.
    fn changed(&mut self, path: &Path) {
        // A plan of an older Saqta can hold an empty name. Every path is
        // below that.
        if path.as_os_str().is_empty() {
            return;
        }
        if let Some(mut known) = self.known.take() {
            known.refresh(path, &|p| self.regular_file(p));
            self.known = Some(known);
        }
    }
    /// `path` and the names below it have other origins now.
    fn learned(&mut self, path: &Path) {
        if let Some(mut known) = self.known.take() {
            for name in self.recovery.origins.below(path) {
                known.add(name, &|p| self.regular_file(p));
            }
            self.known = Some(known);
        }
    }
    /// The names that may hold `file` or what an undo put in its place:
    /// first those of the effects, in their order, then the others. One that
    /// can't be read may hold any file.
    fn candidates(&mut self, file: Inode) -> Vec<String> {
        self.know_names();
        let origins = &self.recovery.origins;
        let there = self.known.iter().flat_map(|known| known.at(file));
        let found: BTreeSet<(usize, String)> = there
            .chain(origins.of(file).map(|(path, _)| path))
            .filter_map(|path| {
                let name = journal::display(path);
                let place = self.aliases.places.get(&name).copied();
                (place.is_some() || origins.get(path).is_some())
                    .then(|| (place.unwrap_or(usize::MAX), name))
            })
            .chain(self.aliases.unreadable.clone())
            .collect();
        found.into_iter().map(|(_, name)| name).collect()
    }
    /// `p` and the other names of its file, which had the state `before`. A
    /// name with a version that the command never had stays as it is, unless
    /// it is one file with what is at `p`: then it changes with it.
    fn alias_paths(&mut self, p: &Path, before: &State) -> io::Result<BTreeSet<PathBuf>> {
        let mut aliases = BTreeSet::from([p.to_owned()]);
        let here = self.regular_file(p);
        for name in self.candidates(names::inode(before)) {
            let candidate = journal::path(&name)?;
            if let Ok(Some(current)) = self.state(&candidate) {
                // A folder is never another name of a file, whatever an
                // older entry says.
                if current.mode & libc::S_IFMT != libc::S_IFREG {
                    continue;
                }
                if candidate.starts_with(&self.home) && !self.verified_handle(&name, &current) {
                    continue;
                }
                let restored =
                    self.recovery
                        .origins
                        .get(&candidate)
                        .is_some_and(|(origin, actual)| {
                            origin.same_inode(before) && current.same_inode(actual)
                        });
                // Same inode number, but both identities known and different:
                // a new file reused the number, not an alias. Only an
                // identity that can't be read leaves it unknown.
                let reused = current.incarnation.available()
                    && before.incarnation.available()
                    && current.incarnation != before.incarnation;
                if candidate != p
                    && !restored
                    && !reused
                    && current.dev == before.dev
                    && current.ino == before.ino
                    && !current.same_inode(before)
                {
                    return Err(io::Error::other(format!(
                        "paths changed: cannot verify alias {name}; kept both versions"
                    )));
                }
                if (current.same_inode(before) || restored)
                    && self.may_repair(here, before, &current)
                {
                    aliases.insert(candidate);
                }
            }
        }
        for (path, retained) in self.recovery.data_handles.of(names::inode(before)) {
            if retained.same_inode(before)
                && data_handle_path(&self.home, path)
                && self.state(path)?.is_some_and(|current| {
                    current.same_inode(retained) && self.may_repair(here, before, &current)
                })
            {
                aliases.insert(path.clone());
            }
        }
        Ok(aliases)
    }
    fn may_repair(&self, here: Option<Inode>, before: &State, current: &State) -> bool {
        here == Some(names::inode(current)) || self.had.has(before, current)
    }
    fn remember_origins(&mut self, e: &Effect) -> io::Result<()> {
        if matches!(e.op.as_str(), "create" | "rename" | "exchange") {
            if !self.recovery.alias_parents.is_empty() {
                reverse_names(&mut self.recovery.alias_parents, e)?;
            }
            if !self.recovery.repaired_aliases.is_empty() {
                reverse_names(&mut self.recovery.repaired_aliases, e)?;
            }
        }
        if matches!(e.op.as_str(), "rename" | "exchange") {
            let a = journal::path(&e.path)?;
            let b = journal::path(&e.path2)?;
            self.recovery.origins.move_back(&a, &b, e.op == "exchange");
            self.learned(&a);
            self.learned(&b);
        }
        for (name, before) in [
            (&e.path, e.note.before.as_ref()),
            (
                &e.path2,
                if e.op == "exchange" {
                    e.note.before2.as_ref()
                } else {
                    None
                },
            ),
        ] {
            if let Some(before) = before
                && self.alias_keys.contains(&(before.dev, before.ino))
            {
                let p = journal::path(name)?;
                if let Some(actual) = self.state(&p)? {
                    self.recovery
                        .origins
                        .insert(p.clone(), (before.clone(), actual));
                    self.learned(&p);
                }
            }
        }
        Ok(())
    }
    fn plan_repair(&mut self, e: &Effect, p: &Path, source: &Path) -> io::Result<()> {
        self.repair_target(p)?;
        self.recovery.begin_unit(Some(journal::display(p)));
        if let Some((live, st)) = self.save_current(p)?
            && st.mode & libc::S_IFMT == libc::S_IFREG
            && st.incarnation.available()
        {
            // Keep the inode even when its other alias is temporarily absent. Older
            // effects still identify it when reversing a later deletion or growth.
            let post = self
                .backup_path
                .join(format!("{}-post", self.recovery.serial));
            let before = e
                .note
                .before
                .clone()
                .ok_or_else(|| io::Error::other("missing pre-image metadata"))?;
            let name = journal::display(p);
            if name != e.path && !p.starts_with(&self.backup_path) {
                // The effect log cannot refresh lineage or directory state for
                // an alias it never named.
                self.recovery.set_repaired(p, (before.clone(), st));
                if let Some(parent) = p.parent()
                    && let Ok(Some(state)) = self.state(parent)
                {
                    self.recovery.set_parent(parent, state);
                }
            }
            self.push_copy(&live, &post);
            self.recovery.pending.push(Action::Write {
                from: journal::display(source),
                to: journal::display(&live),
                before,
            });
            self.push_move(&live, p);
            self.push_move(&post, &live);
        } else {
            self.push_copy(source, p);
        }
        Ok(())
    }
    /// Whether this undo leaves `e` out. In a resume, one that an older
    /// Saqta began can have reversed a part of what this one leaves out.
    fn leaves(&self, e: &Effect) -> bool {
        self.leave.skips(e.seq)
            && !(self.resuming && self.leave.returned(e, &|p| self.state(p).ok().flatten()))
    }
    /// Whether nothing has to be done for `e`.
    fn passes(&self, e: &Effect) -> bool {
        // An older Saqta planned this one, and it began.
        let begun = self.recovery.effect == e.seq && !self.recovery.pending.is_empty();
        !begun && self.leaves(e) && !self.recovery.conflicts.contains(objects::name_after(e))
    }
    fn plan(&mut self, e: &Effect) -> io::Result<()> {
        if self.recovery.changed_preimages.contains(&e.seq) {
            return self.keep_changed_preimage(e);
        }
        if self.leaves(e) {
            // Something newer has the name of a file that the command made
            // and that is not there any more.
            return self
                .save_current(&journal::path(objects::name_after(e))?)
                .map(|_| ());
        }
        let p = journal::path(&e.path)?;
        // An object that is there again at its name stays, whoever put it
        // there.
        let there_again = self.leave.is_free((e.seq, false))
            && self.state(&p)?.is_some_and(|now| !now.directory());
        // Decided now, after the later effects were reversed: a folder the
        // preflight expected back may have been moved aside by another undo.
        let parent_missing = |this: &Self, p: &Path| {
            p.parent()
                .is_some_and(|parent| !matches!(this.state(parent), Ok(Some(s)) if s.directory()))
        };
        // Something came through a folder that the command made and that
        // someone removed since. It goes back through it: the undo makes the
        // folder again, and takes it away when it gets to its `create`.
        let may_make = |this: &Self, p: &Path| {
            this.force || p.parent().is_some_and(|parent| this.made.contains(parent))
        };
        if e.op != "create"
            && (self.recovery.orphans.contains(&e.path)
                || (may_make(self, &p) || self.leave.is_free((e.seq, false)))
                    && parent_missing(self, &p))
        {
            self.make_parents(&p)?;
        }
        // An exchange puts something back at both names.
        if e.op == "exchange" {
            let p2 = journal::path(&e.path2)?;
            if self.recovery.orphans.contains(&e.path2)
                || (may_make(self, &p2) && parent_missing(self, &p2))
            {
                self.make_parents(&p2)?;
            }
        }
        match e.op.as_str() {
            "modify" if !e.quarantine.is_empty() => {
                let source = self.qpath.join(&e.quarantine);
                let before = e
                    .note
                    .before
                    .as_ref()
                    .ok_or_else(|| io::Error::other("missing pre-image metadata"))?;
                for p in self.alias_paths(&p, before)? {
                    if !self.recovery.finished.contains(&journal::display(&p)) {
                        self.plan_repair(e, &p, &source)?;
                    }
                }
            }
            "delete" if there_again => self.recovery.noted = true,
            "delete" if !e.quarantine.is_empty() => {
                if !self.absent.contains(&p) {
                    self.save_current(&p)?;
                }
                let source = self.qpath.join(&e.quarantine);
                self.push_move(&source, &p);
            }
            // Someone else can have removed it already.
            "create" => self.recovery.noted = self.save_current(&p)?.is_none(),
            "rmdir" => {
                self.recovery.begin_unit(None);
                if self.recovery.take_conflict(&e.path) {
                    self.save_current(&p)?;
                }
                if self.state(&p)?.is_none() || !self.recovery.pending.is_empty() {
                    self.recovery.pending.push(Action::Directory {
                        path: e.path.clone(),
                        before: e
                            .note
                            .before
                            .clone()
                            .ok_or_else(|| io::Error::other("missing directory metadata"))?,
                    });
                }
            }
            "size" if self.lost_prefixes.contains(&e.seq) => {}
            "size" => {
                let before = e
                    .note
                    .before
                    .as_ref()
                    .ok_or_else(|| io::Error::other("missing size metadata"))?;
                let aliases = self.alias_paths(&p, before)?;
                let source = self.backup_path.join(format!("size-{}", e.seq));
                for p in aliases {
                    if !self.recovery.finished.contains(&journal::display(&p)) {
                        self.plan_repair(e, &p, &source)?;
                    }
                }
            }
            "rename" if there_again || self.leave.drops(e.seq) => {
                self.recovery.noted = true;
                self.recovery.begin_unit(None);
                self.recovery.take_conflict(&e.path2);
                self.save_current(&journal::path(&e.path2)?)?;
            }
            "rename" => {
                let dest = journal::path(&e.path2)?;
                let Some(now) = self.state(&dest)? else {
                    // What the command moved is gone: nothing goes back. Its
                    // own file was not there before, so nothing is missing.
                    if self.leave.moved_own((e.seq, false)) {
                        self.recovery.noted = true;
                        return Ok(());
                    }
                    return self.note(format!(
                        "left {} as it is: {}, where command {} moved it, is gone",
                        e.path, e.path2, self.id
                    ));
                };
                if let Some(before) = e.note.before.as_ref().filter(|b| b.directory())
                    && !now.directory()
                    && self.recovery.conflicts.contains(&e.path2)
                {
                    // --force, and the folder the command moved is no longer
                    // at its new name: what is there now belongs there. Make
                    // the folder again, empty, so the paths below it can be
                    // restored.
                    if self.state(&p)?.is_some() {
                        self.save_current(&p)?;
                    }
                    self.recovery.pending.push(Action::Directory {
                        path: e.path.clone(),
                        before: before.clone(),
                    });
                    return Ok(());
                }
                if self
                    .state(&p)?
                    .zip(e.note.before.as_ref())
                    .is_some_and(|(a, b)| a.same_inode(b))
                {
                    return Ok(());
                }
                self.keep_move_input(&dest)?;
                self.save_current(&p)?;
                self.recovery.begin_unit(None);
                if self.leave.copies(e.seq) {
                    self.push_copy(&dest, &p);
                } else {
                    self.push_move(&dest, &p);
                }
            }
            "exchange" => {
                let dest = journal::path(&e.path2)?;
                let first = self.state(&p)?;
                let second = self.state(&dest)?;
                // A side that is gone can't go back: the other name, which
                // should get it, ends up empty.
                let id = self.id;
                let gone = |empty: &str, gone: &str| {
                    format!(
                        "left {empty} empty: {gone}, which command {id} exchanged with it, is gone"
                    )
                };
                let (first, second) = match (first, second) {
                    (Some(a), Some(b)) => (a, b),
                    (None, Some(_)) => {
                        self.recovery.begin_unit(None);
                        self.push_move(&dest, &p);
                        if self.leave.moved_own((e.seq, true)) {
                            return Ok(());
                        }
                        return self.note(gone(&e.path2, &e.path));
                    }
                    (Some(_), None) => {
                        self.recovery.begin_unit(None);
                        self.push_move(&p, &dest);
                        if self.leave.moved_own((e.seq, false)) {
                            return Ok(());
                        }
                        return self.note(gone(&e.path, &e.path2));
                    }
                    (None, None) => {
                        return self.note(format!(
                            "left {} and {} as they are: both are gone",
                            e.path, e.path2
                        ));
                    }
                };
                self.keep_move_input(&p)?;
                self.keep_move_input(&dest)?;
                self.recovery.begin_unit(None);
                // Input copies receive fresh identities. The executor records those just before exchanging.
                self.recovery.pending.push(Action::Exchange {
                    a: e.path.clone(),
                    b: e.path2.clone(),
                    first,
                    second,
                });
            }
            _ => {}
        }
        Ok(())
    }
    /// The folder at `p`, as it is once its last permission bits are set.
    fn closed_folder(&self, p: &Path) -> io::Result<Option<State>> {
        let mut folder = self.state(p)?.filter(State::directory);
        if let Some(st) = &mut folder
            && let Some(bits) = self.folders.get(&journal::display(p))
            && st.mode & 0o7777 == folders::working(*bits)
        {
            st.mode = libc::S_IFDIR | bits;
        }
        Ok(folder)
    }
    fn save_directory_observations(
        &self,
        home: &Path,
        r: &journal::Record,
        restored: &BTreeMap<String, State>,
        observations: BTreeMap<String, Option<State>>,
        seen: Vec<PathBuf>,
    ) -> io::Result<()> {
        let earlier: BTreeMap<PathBuf, Option<State>> = observations
            .into_iter()
            .map(|(name, state)| Ok((journal::path(&name)?, state)))
            .collect::<io::Result<_>>()?;
        let mut observations = earlier.clone();
        for e in applied_effects(r).rev() {
            reverse_names(&mut observations, e)?;
        }
        // One from before the command has the name that is right again now.
        // It stays when the folder is still exactly the one that was seen.
        for (path, state) in earlier {
            if state.is_some()
                && observations.get(&path) != Some(&state)
                && self.state(&path).is_ok_and(|now| now == state)
            {
                observations.insert(path, state);
            }
        }
        let mut observations: BTreeMap<String, Option<State>> = observations
            .into_iter()
            .map(|(name, state)| (journal::display(&name), state))
            .collect();
        let mut parents = HashSet::new();
        for e in &r.effects {
            for name in [&e.path, &e.path2].into_iter().filter(|s| !s.is_empty()) {
                newer::add_folders(journal::path(name)?.parent(), &mut parents);
            }
        }
        // The command can have changed a folder under a name that it only
        // had for a moment.
        newer::parents_after_undo(r, &mut parents);
        // Reverse exchanges can move a changed directory below an ancestor
        // whose name also moved. Observe its final name, not just effect paths.
        for (name, before) in restored {
            let p = journal::path(name)?;
            let folder = if before.directory() {
                Some(p.as_path())
            } else {
                p.parent()
            };
            newer::add_folders(folder, &mut parents);
        }
        parents.extend(seen);
        for p in parents {
            if let Ok(Some(st)) = self.closed_folder(&p) {
                observations.insert(journal::display(&p), Some(st));
            }
        }
        for (p, before) in self.recovery.alias_parents.iter() {
            if let Ok(Some(current)) = self.state(p)
                && current.directory()
                && current.same_inode(before)
            {
                observations.insert(journal::display(p), Some(current));
            }
        }
        journal::synced_json_write(&home.join("undo-posts.json"), &observations)?;
        Ok(())
    }
    fn save_alias_observations(
        &self,
        home: &Path,
        r: &journal::Record,
        restored: BTreeMap<String, State>,
        alias_posts: AliasPosts,
        mut times: AliasTimes,
    ) -> io::Result<()> {
        let now = journal::now();
        let (mut alias_posts, mut retained) = alias_posts
            .into_iter()
            .filter(|(name, _)| journal::path(name).is_ok())
            .partition::<AliasPosts, _>(|(name, _)| {
                journal::path(name).is_ok_and(|path| !path.starts_with(home))
            });
        // The files that this undo or its command had to do with.
        let mut files: HashSet<Inode> = r
            .effects
            .iter()
            .flat_map(|e| [&e.note.before, &e.note.before2])
            .flatten()
            .map(names::inode)
            .collect();
        for (path, (origin, repaired)) in self.recovery.repaired_aliases.iter() {
            if !path.starts_with(home)
                && let Some(actual) = self.state(path)?
                && actual.same_inode(repaired)
            {
                files.insert(names::inode(&actual));
                let name = journal::display(path);
                times.insert(name.clone(), now);
                alias_posts.insert(name, (origin.clone(), actual));
            }
        }
        for (name, origin) in restored {
            // Only a file can be another name of a file: --force may have
            // left a folder at a name that held one.
            if !journal::path(&name)?.starts_with(home)
                && origin.mode & libc::S_IFMT == libc::S_IFREG
                && let Some(actual) = self.state(&journal::path(&name)?)?
                && actual.mode & libc::S_IFMT == libc::S_IFREG
            {
                files.insert(names::inode(&actual));
                times.insert(name.clone(), now);
                alias_posts.insert(name, (origin, actual));
            }
        }
        let own = &self.recovery.data_handles;
        files.extend(own.iter().map(|(_, state)| names::inode(state)));
        let mut handles = self.data_handles.clone();
        handles.extend(
            own.iter()
                .map(|(path, state)| (journal::display(path), state.clone())),
        );
        let mut folders: HashMap<PathBuf, bool> = HashMap::new();
        let mut verified = BTreeMap::new();
        for (name, handle) in handles {
            let path = journal::path(&name)?;
            let Some(folder) = recovery_folder(home, &path) else {
                continue;
            };
            let known = self.recovery.origins.get(&path);
            let earlier = retained.remove(&name);
            if known.is_none() && !files.contains(&names::inode(&handle)) {
                // Another undo's file. Who uses the entry checks it then;
                // here it only has to be in a folder that is still there.
                let there = *folders.entry(folder).or_insert_with_key(|folder| {
                    let state = self.state(folder);
                    state.is_ok_and(|state| state.is_some_and(|state| state.directory()))
                });
                if there {
                    let post = earlier.unwrap_or_else(|| (handle.clone(), handle.clone()));
                    times.entry(name.clone()).or_insert(now);
                    verified.insert(name.clone(), handle);
                    alias_posts.insert(name, post);
                }
            } else if let Some(actual) = self.state(&path)?
                && actual.same_inode(&handle)
            {
                let origin = known
                    .map(|(origin, _)| origin.clone())
                    .unwrap_or_else(|| actual.clone());
                times.insert(name.clone(), now);
                verified.insert(name.clone(), actual.clone());
                alias_posts.insert(name, (origin, actual));
            }
        }
        times.retain(|name, _| alias_posts.contains_key(name));
        journal::synced_json_write(&home.join("undo-data-handles.json"), &verified)?;
        write_aliases(&home.join("undo-aliases.json"), alias_posts, &times)
    }
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let a = self.parent(from)?;
        let b = self.parent(to)?;
        sys::rename_at(
            a.fd.as_raw_fd(),
            &a.name,
            b.fd.as_raw_fd(),
            &b.name,
            libc::RENAME_NOREPLACE,
        )
    }
    /// Publish `from` at `to`, a path outside the store that must be free.
    /// Something there now is newer work, written since this undo planned
    /// the step. A resumed --force run moves it to the recovery folder,
    /// logged like any displaced version, and publishes; any other run
    /// refuses and names that command (decision 0050).
    fn publish(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        match self.rename(from, to) {
            Err(e) => {
                self.occupied(to, e)?;
                self.rename(from, to)
            }
            Ok(()) => Ok(()),
        }
    }
    /// A publication to `to` failed with `e`. Ok when the newer version
    /// there was moved aside and the caller may try again.
    fn occupied(&mut self, to: &Path, e: io::Error) -> io::Result<()> {
        match e {
            e if e.raw_os_error() == Some(libc::EEXIST) && !to.starts_with(&self.home) => {
                if !(self.force && self.resuming) {
                    let message = format!(
                        "paths changed after the automatic restore of command {} started, or after this undo planned its step: {}; kept both versions. Run `{}` to finish it; the newer version is moved to {} first, so nothing is lost",
                        self.id,
                        journal::display(to),
                        undo_command(self.id, true, true),
                        journal::display(&self.backup_path)
                    );
                    return Err(self.occupied_refusal(journal::display(to), message));
                }
                self.displace(to)
            }
            e => Err(e),
        }
    }
    fn displace(&mut self, p: &Path) -> io::Result<()> {
        let at = self.parent(p)?;
        let Some(raw) = sys::stat_at(at.fd.as_raw_fd(), &at.name)? else {
            return Ok(());
        };
        let st = State::at(at.fd.as_raw_fd(), &at.name, &raw);
        self.recovery.serial += 1;
        let saved = self.backup_path.join(self.recovery.serial.to_string());
        self.moved.write(self.recovery.serial, p, &st)?;
        // The serial is durable before the move, so a replay never reuses it.
        self.save_state()?;
        match self.rename(p, &saved) {
            Err(e) if e.raw_os_error() == Some(libc::EXDEV) && !st.directory() => {
                let to = self.parent(&saved)?;
                Self::copy_tree(at.fd.as_raw_fd(), &at.name, to.fd.as_raw_fd(), &to.name)?;
                sys::unlink_at(at.fd.as_raw_fd(), &at.name, false)
            }
            result => result,
        }
    }
}

/// A folder, and the one that it is a copy of.
pub(crate) struct Copied {
    pub(crate) new: State,
    pub(crate) old: State,
}

/// Copy what is at `path` to `name` in the folder `target`. Returns the
/// folders that it made.
pub(crate) fn snapshot_entry(
    root: i32,
    path: &Path,
    target: i32,
    name: &str,
) -> io::Result<Vec<Copied>> {
    let parent = path
        .parent()
        .and_then(|p| p.strip_prefix("/").ok())
        .ok_or_else(|| io::Error::other("invalid snapshot path"))?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let source = sys::open_restore_parent(root, &cstr(parent.as_os_str())?)?;
    let source_name = cstr(
        path.file_name()
            .ok_or_else(|| io::Error::other("missing snapshot name"))?,
    )?;
    let mut made = Vec::new();
    Undo::copy_folders(
        source.as_raw_fd(),
        &source_name,
        target,
        &CString::new(name)?,
        &mut made,
    )?;
    Ok(made)
}

/// `current_secure` for a hold's post-states: a symlink where a folder
/// above was means nothing is at this name when walking without following
/// symlinks, as when the folder is gone. The hold reverses the change that
/// put the symlink there before it restores below it.
pub(crate) fn current_unfollowed(root: i32, p: &Path) -> io::Result<Option<State>> {
    match current_secure(root, p) {
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => Ok(None),
        st => st,
    }
}

/// Whether a symlink stands where a folder above `p` was.
pub(crate) fn behind_link(root: i32, p: &Path) -> bool {
    current_secure(root, p).is_err_and(|e| e.raw_os_error() == Some(libc::ELOOP))
}

pub(crate) fn current_secure(root: i32, p: &Path) -> io::Result<Option<State>> {
    let parent = p
        .parent()
        .ok_or_else(|| io::Error::other("path has no parent"))?;
    let fd = match journal::open_folder(root, parent) {
        Ok(fd) => fd,
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) => {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    let name = p
        .file_name()
        .ok_or_else(|| io::Error::other("cannot inspect root"))?;
    journal::state_at(fd.as_raw_fd(), &cstr(name)?)
}
/// `tail` under `base`. A plain join of an empty tail adds a trailing
/// slash, and the name no longer matches the same path written without one.
fn under(base: &Path, tail: &Path) -> PathBuf {
    if tail.as_os_str().is_empty() {
        base.to_path_buf()
    } else {
        base.join(tail)
    }
}
/// Whether `p`'s parent is gone or is now a file. Undo can't make `p`
/// there, with or without --force: it would stop partway.
fn parent_missing(root: i32, p: &Path) -> bool {
    let Some(parent) = p.parent().and_then(|p| p.strip_prefix("/").ok()) else {
        return false;
    };
    if parent.as_os_str().is_empty() {
        return false;
    }
    cstr(parent.as_os_str()).is_ok_and(|parent| {
        sys::open_restore_parent(root, &parent)
            .is_err_and(|e| matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)))
    })
}
fn same_post(a: Option<&State>, b: Option<&State>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            (a.dev != b.dev || a.ino != b.ino || !a.incarnation.available() || a.same_inode(b))
                && a.mode == b.mode
                && a.size == b.size
                && a.mtime == b.mtime
                && a.mtime_ns == b.mtime_ns
        }
        _ => false,
    }
}
fn restored_origins(record: &journal::Record) -> io::Result<BTreeMap<String, State>> {
    let mut origins: BTreeMap<PathBuf, State> = BTreeMap::new();
    for e in applied_effects(record).rev() {
        let p = journal::path(&e.path)?;
        reverse_names(&mut origins, e)?;
        if e.op != "create"
            && let Some(before) = &e.note.before
        {
            origins.insert(p, before.clone());
        }
        if e.op == "exchange"
            && let Some(before) = &e.note.before2
        {
            origins.insert(journal::path(&e.path2)?, before.clone());
        }
    }
    Ok(origins
        .into_iter()
        .map(|(p, s)| (journal::display(&p), s))
        .collect())
}
/// The names in a command's effects.
struct Aliases {
    /// Each with its first place among them.
    places: HashMap<String, usize>,
    /// The first one that can't be read.
    unreadable: Option<(usize, String)>,
}
impl Aliases {
    fn new(effects: &[Effect]) -> Self {
        let mut places = HashMap::new();
        for name in effects.iter().flat_map(|e| [&e.path, &e.path2]) {
            if !name.is_empty() {
                let next = places.len();
                places.entry(name.clone()).or_insert(next);
            }
        }
        let unreadable = places
            .iter()
            .filter(|(name, _)| journal::path(name).is_err())
            .map(|(name, place)| (*place, name.clone()))
            .min();
        Self { places, unreadable }
    }
}
fn applied_effects(record: &journal::Record) -> impl DoubleEndedIterator<Item = &Effect> {
    record.effects.iter().filter(|e| {
        record.outcomes.get(&e.seq) != Some(&false)
            && !matches!(e.op.as_str(), "blocked" | "not protected" | "expired")
    })
}
/// One entry of `undo-aliases.json`: the inode an alias name had before a
/// restore, the file there after it, and when the entry was written. Entries
/// from before recording times have none.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum AliasEntry {
    Timed(State, State, u64),
    Untimed(State, State),
}
type AliasPosts = BTreeMap<String, (State, State)>;
type AliasTimes = BTreeMap<String, u64>;
fn read_aliases(path: &Path) -> io::Result<(AliasPosts, AliasTimes)> {
    let entries: BTreeMap<String, AliasEntry> =
        journal::read_json_optional(path)?.unwrap_or_default();
    let mut posts = AliasPosts::new();
    let mut times = AliasTimes::new();
    for (name, entry) in entries {
        match entry {
            AliasEntry::Timed(origin, actual, time) => {
                times.insert(name.clone(), time);
                posts.insert(name, (origin, actual));
            }
            AliasEntry::Untimed(origin, actual) => {
                posts.insert(name, (origin, actual));
            }
        }
    }
    Ok((posts, times))
}
fn write_aliases(path: &Path, posts: AliasPosts, times: &AliasTimes) -> io::Result<()> {
    let entries: BTreeMap<String, AliasEntry> = posts
        .into_iter()
        .map(|(name, (origin, actual))| {
            let entry = match times.get(&name) {
                Some(&time) => AliasEntry::Timed(origin, actual, time),
                None => AliasEntry::Untimed(origin, actual),
            };
            (name, entry)
        })
        .collect();
    journal::synced_json_write(path, &entries)
}
/// What the store knew about folders and aliases before an undo, which the
/// undo keeps in its recovery folder. A resume must start from the same.
const FOR_A_RESUME: [&str; 3] = [
    "directory-observations.json",
    "alias-observations.json",
    "alias-times.json",
];
/// The command is marked undone: no resume follows. When a file can't be
/// removed, it only takes space.
fn forget_resume(backup: &Path) {
    for name in FOR_A_RESUME {
        let _ = fs::remove_file(backup.join(name));
    }
}
/// Map alias names back to how they were before command `r` ran. Only
/// entries written after the command started use its names; an entry an
/// earlier restore wrote (a hold's, right after an earlier command) already
/// names paths as they were before `r`.
fn reverse_alias_names(
    r: &journal::Record,
    posts: AliasPosts,
    times: &AliasTimes,
) -> io::Result<(AliasPosts, AliasTimes)> {
    let mut earlier = Vec::new();
    let mut later: BTreeMap<PathBuf, ((State, State), Option<u64>)> = BTreeMap::new();
    for (name, post) in posts {
        match times.get(&name) {
            Some(&time) if time < r.meta.start_ns => earlier.push((name, post, time)),
            time => {
                later.insert(journal::path(&name)?, (post, time.copied()));
            }
        }
    }
    if !later.is_empty() {
        for effect in applied_effects(r).rev() {
            reverse_names(&mut later, effect)?;
        }
    }
    let mut posts = AliasPosts::new();
    let mut times = AliasTimes::new();
    for (path, (post, time)) in later {
        let name = journal::display(&path);
        if let Some(time) = time {
            times.insert(name.clone(), time);
        }
        posts.insert(name, post);
    }
    for (name, post, time) in earlier {
        if let std::collections::btree_map::Entry::Vacant(slot) = posts.entry(name) {
            times.insert(slot.key().clone(), time);
            slot.insert(post);
        }
    }
    Ok((posts, times))
}
fn reverse_names<T>(names: &mut impl Subtrees<T>, e: &Effect) -> io::Result<()> {
    if !matches!(e.op.as_str(), "create" | "rename" | "exchange") {
        return Ok(());
    }
    let source = journal::path(&e.path)?;
    if e.op == "create" {
        names.take_below(&source);
        return Ok(());
    }
    let dest = journal::path(&e.path2)?;
    move_names(names, &dest, &source, e.op == "exchange")
}
/// `from` was moved over `to`, or exchanged with it: so were the names below.
fn move_names<T>(
    names: &mut impl Subtrees<T>,
    from: &Path,
    to: &Path,
    exchange: bool,
) -> io::Result<()> {
    let moved = names.take_below(from);
    let replaced = names.take_below(to);
    for (name, value) in moved {
        let tail = name.strip_prefix(from).map_err(io::Error::other)?;
        names.put(under(to, tail), value);
    }
    if exchange {
        for (name, value) in replaced {
            let tail = name.strip_prefix(to).map_err(io::Error::other)?;
            names.put(under(from, tail), value);
        }
    }
    Ok(())
}
fn is_git_index(p: &Path) -> bool {
    if p.file_name() != Some(OsStr::new("index")) {
        return false;
    }
    let Some(parent) = p.parent() else {
        return false;
    };
    parent.file_name() == Some(OsStr::new(".git"))
        || parent.parent().is_some_and(|worktrees| {
            worktrees.file_name() == Some(OsStr::new("worktrees"))
                && worktrees.parent().and_then(Path::file_name) == Some(OsStr::new(".git"))
        })
}

/// An undo of the command in `folder` began and didn't finish. One that was
/// killed in its first moments left its plan in `backup` and no marker.
fn stopped_partway(folder: &Path, backup: &Path) -> bool {
    folder.join("undo-in-progress").exists() || backup.join("state.json").exists()
}

/// Why a plain undo changes nothing. `unreported` are the files of a Claude
/// Code edit that nobody reported.
fn refusal(id: u64, conflicts: &[String], unreported: &[String], backup: &Path) -> String {
    let command = undo_command(id, false, true);
    if unreported.is_empty() {
        return conflict_message_naming(id, conflicts, backup, &command);
    }
    format!(
        "Claude Code never reported this edit, so the file may hold your own change:\n{}\nRun `{command}` to put the old version back. The current file is moved to {} first.",
        unreported.join("\n"),
        journal::display(backup)
    )
}

/// The files that undo would change in a Claude Code edit that nobody
/// reported: at most a link and its target. What Saqta kept no version of
/// stays as it is, so there the state from the end of the call will do.
fn unreported_files(
    r: &journal::Record,
    states: BTreeMap<String, Option<State>>,
    posts: &mut BTreeMap<String, Option<State>>,
    unknown: &mut BTreeMap<String, String>,
) -> Vec<String> {
    let mut files = Vec::new();
    for (name, state) in states {
        let mut effects = r.effects.iter().filter(|e| e.path == name);
        if effects.all(|e| e.op == "not protected") {
            unknown.remove(&name);
            posts.insert(name, state);
        } else if state.as_ref().is_none_or(|state| !state.directory()) {
            files.push(name);
        }
    }
    files
}
/// Plain undo refuses over newer work, and `command` is the way on.
fn conflict_message_naming(id: u64, conflicts: &[String], backup: &Path, command: &str) -> String {
    let mut message = format!(
        "paths changed after command {id}; refusing to overwrite newer work:\n{}",
        conflicts
            .iter()
            .take(10)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
    if conflicts.len() > 10 {
        message.push_str(&format!("\n+{} more", conflicts.len() - 10));
    }
    message.push_str(&format!(
        "\nRun `{command}` to restore anyway. Every newer version is moved to {} first, so nothing is lost.",
        journal::display(backup)
    ));
    message
}

#[derive(Default)]
struct Summary {
    counts: [usize; 5],
    examples: Vec<String>,
}
impl Summary {
    fn record(&mut self, e: &Effect) {
        let category = match e.op.as_str() {
            "delete" => 0,
            "modify" | "size" => 1,
            "create" => 2,
            "rmdir" => 3,
            "rename" | "exchange" => 4,
            _ => return,
        };
        self.counts[category] += 1;
        for path in [&e.path, &e.path2] {
            if !path.is_empty() && !self.examples.contains(path) {
                self.examples.push(path.clone());
                self.examples.sort_by_key(|s| {
                    journal::path(s).is_ok_and(|p| crate::regenerable::named_component(&p))
                });
                self.examples.truncate(10);
            }
        }
    }

    fn print(
        &self,
        output: &mut Progress<io::Stdout>,
        dry_run: bool,
        verbose: bool,
        started: Instant,
    ) {
        let labels = if dry_run {
            [
                "would restore deleted files",
                "would restore modified files",
                "would remove created paths",
                "would recreate directories",
                "would reverse renames",
            ]
        } else {
            [
                "restored deleted files",
                "restored modified files",
                "removed created paths",
                "recreated directories",
                "reversed renames",
            ]
        };
        for (label, count) in labels.iter().zip(self.counts) {
            if count > 0 {
                output.line(format_args!("{label}: {count}"));
            }
        }
        output.line(format_args!(
            "elapsed: {:.3} s",
            started.elapsed().as_secs_f64()
        ));
        if !verbose {
            for path in &self.examples {
                output.line(format_args!("example path: {path}"));
            }
        }
    }
}

fn report_unrestored(output: &mut Progress<io::Stdout>, record: &journal::Record) {
    // Report every unprotected item before starting, even if a later restore
    // fails. These diagnostics are never limited by the example-path budget.
    for e in &record.effects {
        match e.op.as_str() {
            "not protected" if record.outcomes.get(&e.seq) != Some(&false) => {
                output.line(format_args!(
                    "could not restore {}: not protected: {}",
                    e.path, e.note.message
                ))
            }
            "expired" => output.line(format_args!("{}: {}", e.path, e.note.message)),
            "blocked" => output.line(format_args!("blocked {}: {}", e.path, e.note.message)),
            _ => {}
        }
    }
}

/// The marker of a cross-device copy for the step at `cursor` of `effect`.
fn copy_marker(backup: &Path, effect: u64, cursor: usize) -> PathBuf {
    backup.join(format!("copy-{effect}-{cursor}.json"))
}
/// How far the cross-device copy of a step got, as its marker says.
enum Copying {
    No,
    /// The staged copy may be partial: nothing was published or removed.
    Begun,
    /// The copy is complete: staged, or published at the destination.
    Staged(State),
}
fn copying(backup: &Path, recovery: &Recovery) -> io::Result<Copying> {
    let marker = copy_marker(backup, recovery.effect, recovery.cursor);
    if !marker.exists() {
        return Ok(Copying::No);
    }
    let (_, staged): (String, Option<State>) = journal::read_json(&marker)?;
    Ok(staged.map_or(Copying::Begun, Copying::Staged))
}

/// --force on a possibly incomplete log: list the kept copies no recorded
/// effect names. They stay in the store, so nothing is lost.
fn report_unreferenced(output: &mut Progress<io::Stdout>, r: &journal::Record, qpath: &Path) {
    let named: HashSet<&str> = r.effects.iter().map(|e| e.quarantine.as_str()).collect();
    let Ok(entries) = fs::read_dir(qpath) else {
        return;
    };
    let mut unnamed: Vec<_> = entries
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_none_or(|name| !named.contains(name))
        })
        .map(|entry| journal::display(&entry.path()))
        .collect();
    unnamed.sort();
    for path in unnamed {
        output.line(format_args!(
            "kept copy not named by any effect, left in place: {path}"
        ));
    }
}

/// The undo command that goes on from here, as a person types it.
fn undo_command(id: u64, resume: bool, force: bool) -> String {
    let mut command = format!("saqta undo {id}");
    if resume {
        command.push_str(" --resume");
    }
    if force {
        command.push_str(" --force");
    }
    command
}

/// Run effect `e`'s plan. A resumed --force run that finds a person's
/// change at a unit start plans the rest of the effect again there: the
/// unit never started (decision 0052).
fn execute_effect(undo: &mut Undo, e: &Effect) -> io::Result<()> {
    loop {
        let Err(error) = undo.execute() else {
            return Ok(());
        };
        let changed = units::stale_paths(&error)
            .filter(|_| undo.force && undo.resuming)
            .filter(|_| units::unit_start(&undo.recovery, undo.recovery.cursor));
        match changed {
            Some(changed) => undo.replan(e, &changed)?,
            None => return Err(error),
        }
    }
}

fn restore_effects(
    undo: &mut Undo,
    record: &journal::Record,
    verbose: bool,
    summary: &mut Summary,
) -> Result<()> {
    for e in record.effects.iter().rev() {
        if record.outcomes.get(&e.seq) == Some(&false)
            || matches!(e.op.as_str(), "blocked" | "not protected" | "expired")
        {
            continue;
        }
        if undo
            .recovery
            .completed_through
            .is_some_and(|seq| e.seq >= seq)
        {
            continue;
        }
        if undo.passes(e) {
            continue;
        }
        if undo.recovery.effect != e.seq {
            undo.recovery.pending.clear();
            undo.recovery.units.clear();
            undo.recovery.finished.clear();
            undo.recovery.cursor = 0;
            undo.recovery.before = None;
            undo.recovery.effect = e.seq;
            undo.plan_from(e)?;
        } else if let Some(changed) = undo.stale.take() {
            undo.replan(e, &changed)?;
        }
        execute_effect(undo, e)
            .map_err(|error| unstarted(undo, e, error))
            .with_context(|| {
                format!(
                    "could not undo {} {}; recovery files: {}",
                    e.op,
                    e.path,
                    journal::display(&undo.backup_path)
                )
            })?;
        undo.remember_origins(e)?;
        undo.recovery.completed_through = Some(e.seq);
        // The next plan checkpoints this completion before its first mutation.
        // If killed first, replay recognizes the last action from its identities.
        // A path left as it is (a changed kept copy, a grown file without its
        // original bytes, or a rename or exchange whose input is gone) was
        // not restored.
        if undo.recovery.changed_preimages.contains(&e.seq)
            || undo.lost_prefixes.contains(&e.seq)
            || undo.recovery.noted
            || undo.leave.skips(e.seq)
            || undo.gone.contains(&e.seq)
        {
            continue;
        }
        summary.record(e);
        if verbose {
            undo.output
                .line(format_args!("restored {} {}", e.op, e.path));
        }
    }
    // Flush the final completion too, including an empty command.
    undo.save_state()?;
    undo.checkpoints.publish(&mut undo.recovery)?;
    Ok(())
}

/// An automatic restore stopped at an effect before it changed anything
/// for it: paths of the effect are not what its plan expects. The hold can
/// leave the effect out and go on (decision 0068).
#[derive(Debug)]
pub struct Unstarted {
    pub seq: u64,
    /// The recorded names of the changed paths.
    pub names: Vec<String>,
    message: String,
}
impl std::fmt::Display for Unstarted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Unstarted {}

/// `error` as `Unstarted`, when it stopped the first step of `e`'s plan in
/// an automatic restore before that step moved or copied anything.
fn unstarted(undo: &Undo, e: &Effect, error: io::Error) -> anyhow::Error {
    let fresh = undo.automatic
        && !undo.force
        && undo.recovery.cursor == 0
        && !copy_marker(&undo.backup_path, e.seq, 0).exists();
    match units::stale_paths(&error).filter(|_| fresh) {
        Some(names) => Unstarted {
            seq: e.seq,
            names,
            message: error.to_string(),
        }
        .into(),
        None => error.into(),
    }
}

#[derive(Debug)]
struct AlreadyUndone(u64);
impl std::fmt::Display for AlreadyUndone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "command {} already undone", self.0)
    }
}
impl std::error::Error for AlreadyUndone {}

/// An automatic restore found paths that it can't put back safely, before it
/// changed anything. The hold plans again without them (decision 0066).
#[derive(Debug)]
pub struct Changed {
    /// The recorded names of the paths.
    pub names: Vec<String>,
    /// The kept version can't go back, not the path: what became of it.
    pub(crate) kept: Option<kept::Kept>,
}
impl std::fmt::Display for Changed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let visible: Vec<&str> = self.names.iter().take(10).map(String::as_str).collect();
        if let Some(kept::Kept::Emptied | kept::Kept::Shrunk) = self.kept {
            write!(
                f,
                "the program that had {} open emptied it or cut it short; nothing restored",
                visible.join(", ")
            )
        } else if let Some(kept::Kept::Other | kept::Kept::Missing) = self.kept {
            write!(
                f,
                "the kept version of {} is gone or is another file; nothing restored",
                visible.join(", ")
            )
        } else if self.kept.is_some() {
            write!(
                f,
                "pre-image changed for {}; nothing restored",
                visible.join(", ")
            )
        } else {
            write!(
                f,
                "checked post-state changed for {} path(s): {}. Retained versions kept.",
                self.names.len(),
                visible.join(", ")
            )
        }
    }
}
impl std::error::Error for Changed {}

pub fn run(id: u64, dry_run: bool, force: bool, verbose: bool, resume: bool) -> Result<i32> {
    // An undo that fails before it changes a file was refused. Stats counts
    // those, and the command's folder counts the ones that finish.
    let mut refusable = !dry_run;
    let result = undo(id, dry_run, force, verbose, resume, &mut refusable);
    if refusable
        // A repeat: there is nothing left to undo.
        && result.as_ref().is_err_and(|e| !e.is::<AlreadyUndone>())
        && let Ok(home) = paths::home_location()
    {
        crate::stats::ledger::undo_refused(&home, id);
    }
    result
}

fn undo(
    id: u64,
    dry_run: bool,
    force: bool,
    verbose: bool,
    resume: bool,
    refusable: &mut bool,
) -> Result<i32> {
    // Fault-injection handshake: stop before undo can change anything. A parent
    // can observe T in /proc without racing a fast one-file resume.
    #[cfg(debug_assertions)]
    if std::env::var_os("SAQTA_TEST_STOP_UNDO").is_some_and(|s| s == "1") {
        sys::kill(sys::pid(), libc::SIGSTOP);
    }
    let mut output = Progress::new(io::stdout());
    if std::env::var_os("SAQTA_SUPERVISED").is_some() {
        // Nothing in the store can be written from here.
        *refusable = false;
        bail!("run undo in your own terminal");
    }
    let home = paths::home()?;
    let mut r = journal::refresh(&home, id)?;
    if r.status == "pending" {
        // A call whose Claude Code process is gone is over: record it first.
        // A dry run changes nothing, so it only says so.
        if !dry_run {
            crate::claude::calls::close_gone(&home, Some(id));
            r = journal::refresh(&home, id)?;
        }
        if r.status == "pending" {
            let hint = if crate::claude::calls::is_gone(&home, id) {
                format!(
                    ". Claude Code has exited, so `saqta undo {id}` without --dry-run records it first"
                )
            } else {
                String::new()
            };
            bail!(
                "command {id} is a Claude Code file edit that is still open; Saqta records it when Claude Code reports the call finished{hint}"
            );
        }
    }
    if journal::running(&home, &r.meta)
        || (r.status == "incomplete" && r.life == crate::liveness::Life::MayRun)
    {
        bail!("command {id}'s tree is still running");
    }
    if r.undone && !resume {
        return Err(AlreadyUndone(id).into());
    }
    let folder = home.join("cmd").join(id.to_string());
    let release_from = folder.join("release-from");
    // The hold whose folders this undo works in: the command's own, or the
    // one that a release belongs to.
    let mut held = id;
    if release_from.exists() {
        held = journal::read_json(&release_from)?;
        if !crate::hold::directory(&home, held)
            .join("released")
            .exists()
        {
            bail!("release for command {held} is incomplete. Run `saqta release {held}` to resume");
        }
    }
    let backup_path = home
        .join("q/main")
        .join(format!("undo-{id}-{}", r.meta.start_ns));
    let lock = journal::private_file(&folder.join("undo.lock"))?;
    sys::flock_exclusive(lock.as_raw_fd(), true).context("another undo is in progress")?;
    if folder.join("undone").exists() {
        if resume && folder.join("undo-in-progress").exists() {
            crate::stats::ledger::note_undo(&folder, force, true);
            forget_resume(&backup_path);
            fs::remove_file(folder.join("undo-in-progress"))?;
            output.line(format_args!("finished undoing command {id}"));
            return Ok(0);
        }
        return Err(AlreadyUndone(id).into());
    }
    if !resume && stopped_partway(&folder, &backup_path) {
        bail!(
            "a previous undo stopped partway; run `saqta undo {id} --resume`; recovery files: {}",
            folder.display()
        );
    }
    if resume && crate::hold::pending(&home, id) {
        // This finishes an automatic restore. It isn't an undo.
        *refusable = false;
        crate::hold::resume(&home, r, force)?;
        if !folder.join("end").exists() {
            journal::Journal::reopen(home.clone(), id)?.end(77 << 8)?;
        }
        output.line(format_args!("finished automatic restore for command {id}"));
        let restore = crate::hold::directory(&home, id).join("restore");
        for note in units::notes(&restore) {
            output.line(format_args!("{note}"));
        }
        if fs::metadata(restore.join("recovery.log")).is_ok_and(|m| m.len() > 0) {
            output.line(format_args!(
                "displaced versions kept in {} (see recovery.log)",
                journal::display(&restore)
            ));
        }
        return Ok(0);
    }
    if crate::hold::pending(&home, id) {
        bail!("{}", crate::hold::pending_message(id));
    }
    let journal::PostStates {
        known: mut posts,
        mut unknown,
        late,
        unreported,
    } = journal::post_states(&folder)?;
    let unreported = unreported_files(&r, unreported, &mut posts, &mut unknown);
    let mut had = Versions::new(&r.effects);
    let last = newer::last_ns(&r);
    // What was only read after a kill can be a person's version.
    had.add(posts.iter().filter_map(|(name, state)| {
        let state = state.as_ref()?;
        (!late.contains(name) || !newer::changed_after(state, last)).then_some(state)
    }));
    let ended = {
        let is_held = crate::hold::directory(&home, id).join("ready").exists();
        let last = is_held.then(|| newer::last_names(&r));
        let started = || -> Result<crate::hold::Started> {
            if !backup_path.join("state.json").exists() {
                return Ok(crate::hold::Started::default());
            }
            let recovery = checkpoints::load(&backup_path)?;
            Ok(crate::hold::Started {
                conflicts: recovery.conflicts.iter().cloned().collect(),
                orphans: recovery.orphans,
            })
        };
        let restored = crate::hold::exclude_restored(&home, &mut r, &mut posts, started)?;
        had.add(restored.values().flatten());
        if let Some(last) = last {
            newer::after_hold(&r, &last, &restored, &mut posts);
        }
        // What the record of a release has at a name can be a whole folder of
        // the held command.
        let own = if held == id {
            HashSet::new()
        } else {
            newer::own_names(&journal::load(&home, held)?)
        };
        // Once a command has ended, its states are from its end.
        let late = if r.status == "incomplete" {
            late.into_iter()
                .filter(|name| !restored.contains_key(name))
                .collect()
        } else {
            BTreeSet::new()
        };
        newer::Ended {
            late,
            own,
            release: (held != id).then_some(held),
            unreported,
        }
    };
    // A path a hold put back has the state it sealed then.
    let unknown = unknown
        .into_keys()
        .filter(|name| !posts.contains_key(name))
        .collect();
    let folders = crate::hold::closed_folders(&home, held)?;
    let qpath = home.join("q/main").join(id.to_string());
    let (result, began) = apply_tracked(
        r,
        Apply {
            home: &home,
            folder: &folder,
            backup_path,
            qpath,
            posts,
            unknown,
            dry_run,
            force,
            verbose,
            resume,
            automatic: false,
            seal: None,
            folders,
            ended,
            had,
        },
    );
    *refusable &= !began;
    result
}

pub struct Apply<'a> {
    pub home: &'a Path,
    pub folder: &'a Path,
    pub backup_path: PathBuf,
    pub qpath: PathBuf,
    pub posts: BTreeMap<String, Option<State>>,
    /// Paths whose post-state Saqta could not read: a conflict, like newer
    /// work (decision 0050).
    pub unknown: BTreeSet<String>,
    pub dry_run: bool,
    pub force: bool,
    pub verbose: bool,
    pub resume: bool,
    pub automatic: bool,
    /// Where to write what it left at its names, and at which other ones.
    pub seal: Option<(&'a Path, &'a BTreeSet<String>)>,
    /// Folders that stand and get files back, with the permission bits that
    /// they end with (decision 0069).
    pub folders: Folders,
    /// What a plain undo has to know about the end of the command.
    pub ended: newer::Ended,
    /// The versions that the command had in each file, whatever part of it
    /// is undone here.
    pub had: Versions,
}

pub fn apply(r: journal::Record, options: Apply<'_>) -> Result<i32> {
    apply_tracked(r, options).0
}

/// `apply`, and whether any action began: false means no file changed.
pub fn apply_tracked(r: journal::Record, options: Apply<'_>) -> (Result<i32>, bool) {
    let began = Rc::new(Cell::new(false));
    if options.dry_run {
        return (apply_inner(r, options, began), false);
    }
    let folders = options.folders.clone();
    let opened = match folders::open(&folders) {
        Ok(opened) => opened,
        Err(e) => return (Err(e.into()), false),
    };
    let result = apply_inner(r, options, Rc::clone(&began)).and_then(|status| {
        // Again, for a resume that found everything else done.
        folders::close(&folders)?;
        Ok(status)
    });
    if result.is_err() && !began.get() {
        opened.put_back();
    }
    (result, began.get())
}

fn apply_inner(mut r: journal::Record, options: Apply<'_>, began: Rc<Cell<bool>>) -> Result<i32> {
    let Apply {
        home,
        folder,
        backup_path,
        qpath,
        mut posts,
        unknown,
        dry_run,
        force,
        verbose,
        resume,
        automatic,
        seal,
        folders,
        ended,
        had,
    } = options;
    let id = r.meta.id;
    let started = Instant::now();
    let mut output = if automatic {
        Progress::silent(io::stdout())
    } else {
        Progress::new(io::stdout())
    };
    if folder.join("undone").exists() {
        if resume {
            forget_resume(&backup_path);
            let _ = fs::remove_file(folder.join("undo-in-progress"));
            return Ok(0);
        }
        return Err(AlreadyUndone(id).into());
    }
    // Only a failed effect or outcome write makes the log incomplete.
    // Saqta's other failures are warnings and never refuse (decision 0050).
    if let Some(warning) = &r.warning
        && !force
    {
        bail!(
            "the effect log of command {id} may be incomplete: {warning}. Run `{}` to restore what was recorded; every displaced version is kept, and kept copies no effect names are listed",
            undo_command(id, resume, true)
        );
    }
    let resuming = resume && stopped_partway(folder, &backup_path);
    // Decided from the record, before its names follow earlier undos.
    let leave = if automatic {
        objects::Leave::default()
    } else {
        objects::Leave::of(&r, &posts)
    };
    let root = sys::open_at(libc::AT_FDCWD, c"/", libc::O_PATH | libc::O_DIRECTORY, 0)?;
    let mut resumed = if resuming {
        let mut recovery = checkpoints::load(&backup_path)?;
        // A crash while planning logged serials no checkpoint counts: never
        // reuse them.
        recovery.serial = recovery.serial.max(units::used_serial(&backup_path)?);
        // A hold took the effect whose plan is pending out of its plan,
        // because a path of it changed before the effect started (0068).
        if !recovery.pending.is_empty() && !r.effects.iter().any(|e| e.seq == recovery.effect) {
            if recovery.cursor != 0 {
                bail!(
                    "the pending step of this restore is not part of its plan; kept both versions"
                );
            }
            recovery.give_up_unstarted()?;
        }
        Some(recovery)
    } else {
        None
    };
    // An automatic restore compares its names itself, and a resume has its
    // plan already.
    let things = if automatic || resuming {
        Vec::new()
    } else {
        newer::things(&r)
    };
    let places = match &resumed {
        Some(recovery) => recovery.places.clone(),
        None if automatic => BTreeMap::new(),
        None => relocate::places(home, root.as_raw_fd(), &r, &posts, &unknown, &things),
    };
    let moved: BTreeSet<&String> = r
        .effects
        .iter()
        .flat_map(|e| [&e.path, &e.path2])
        .filter(|name| places.contains_key(*name))
        .collect();
    let moved: Vec<String> = moved.into_iter().cloned().collect();
    relocate::relocate(&mut r, &mut posts, &places);
    // A resume compares what the rest of its plan expects with the disk
    // (decision 0052). Over a change, a plain resume refuses before changing
    // anything; --force plans the unit it stopped at again, when that unit
    // never started, and otherwise replays it.
    let mut stale = None;
    if let Some(recovery) = &mut resumed {
        let mut check = units::resume_check(root.as_raw_fd(), home, &backup_path, recovery);
        if leave.skips(recovery.effect) && !recovery.pending.is_empty() {
            // An older Saqta stopped at something that is left now.
            if check.unstarted && recovery.cursor == 0 {
                // It is looked at again, like one that was never planned.
                recovery.give_up_unstarted()?;
                recovery.effect = 0;
                check.changed.clear();
            } else if leave.stays(recovery.effect) {
                check.changed.clear();
            }
        }
        if force {
            stale = (check.unstarted && !check.changed.is_empty()).then_some(check.changed);
        } else {
            let mut changed = check.changed;
            // An automatic restore also compares the files it hasn't
            // reached with what the command left there.
            if automatic {
                changed.extend(unreached::changed(root.as_raw_fd(), &r, &posts, recovery));
            }
            changed.sort();
            changed.dedup();
            if !changed.is_empty() {
                bail!(
                    "{}",
                    units::changed_message(id, automatic, &changed, &backup_path)
                );
            }
        }
    }
    if !moved.is_empty() && !resuming {
        output.line(format_args!(
            "following {} path(s) the undo of an earlier command moved since",
            moved.len()
        ));
        if verbose {
            for from in &moved {
                output.line(format_args!("{from}: now at {}", places[from]));
            }
        }
    }
    let observations: std::collections::BTreeMap<String, Option<State>> =
        journal::read_json_optional(&home.join("undo-posts.json"))?.unwrap_or_default();
    let stands = if automatic {
        stands::Stands::default()
    } else {
        stands::Stands::read(home)?
    };
    // What a release put in place is compared as a whole, and an automatic
    // restore compares its names itself.
    let gone = if ended.release.is_some() {
        newer::Gone::default()
    } else {
        newer::Gone::of(root.as_raw_fd(), &things, &places, &leave)
    };
    let check = newer::Check::new(
        root.as_raw_fd(),
        &r,
        &posts,
        &ended,
        newer::Store {
            home,
            observations: &observations,
            stands: &stands,
            leave: &leave,
        },
    );
    let mut compared = HashSet::new();
    let mut unrecorded = Vec::new();
    let mut conflicts = Vec::new();
    // Names whose post-state is unknown or missing. They are conflicts
    // that only --force passes, never git-index exceptions.
    let mut unverified = HashSet::new();
    let mut inaccessible = HashSet::new();
    let applied = |e: &&Effect| {
        !matches!(e.op.as_str(), "blocked" | "expired") && r.outcomes.get(&e.seq) != Some(&false)
    };
    let named: BTreeSet<PathBuf> = r
        .effects
        .iter()
        .filter(applied)
        .flat_map(|e| [&e.path, &e.path2])
        .filter(|name| !name.is_empty())
        .filter_map(|name| journal::path(name).ok())
        .collect();
    let mut orphans = Vec::new();
    for e in r.effects.iter().filter(|_| !resuming) {
        if matches!(e.op.as_str(), "blocked" | "expired")
            || e.note.lookup_failed
            || r.outcomes.get(&e.seq) == Some(&false)
        {
            continue;
        }
        for (name, second) in [(&e.path, false), (&e.path2, true)] {
            if name.is_empty() {
                continue;
            }
            let p = journal::path(name)?;
            if leave.is_free((e.seq, second)) && objects::has_repository(root.as_raw_fd(), &p) {
                continue;
            }
            compared.insert(name.clone());
            let current = current_secure(root.as_raw_fd(), &p);
            if matches!(current, Ok(None)) && gone.has(&p) {
                continue;
            }
            if let Ok(now) = &current
                && gone.is_from(&p)
                && check.same_folder(posts.get(name).and_then(Option::as_ref), now.as_ref())
            {
                continue;
            }
            if matches!(current, Ok(None))
                && e.op != "create"
                && !leave.skips(e.seq)
                && parent_missing(root.as_raw_fd(), &p)
            {
                orphans.push((name.clone(), p.clone()));
            }
            match current {
                Ok(current) => {
                    if unknown.contains(name) {
                        unverified.insert(name.clone());
                        conflicts.push(name.clone());
                    } else if let Some(expected) = posts.get(name) {
                        let matches = if automatic {
                            expected == &current
                        } else {
                            check.unchanged(name, expected.as_ref(), current.as_ref())
                        };
                        if !matches {
                            conflicts.push(name.clone());
                        }
                    } else if r.status == "incomplete" {
                        unrecorded.push((name.clone(), current));
                    } else {
                        // The post-state snapshot failed: what the command
                        // left here is unknown.
                        unverified.insert(name.clone());
                        conflicts.push(name.clone());
                    }
                }
                Err(_)
                    if posts.get(name) == Some(&None)
                        && p.ancestors().skip(1).any(|parent| {
                            posts
                                .get(&journal::display(parent))
                                .is_some_and(|expected| {
                                    expected.is_some()
                                        && current_secure(root.as_raw_fd(), parent).is_ok_and(
                                            |current| {
                                                same_post(expected.as_ref(), current.as_ref())
                                            },
                                        )
                                })
                        }) => {}
                Err(_) => {
                    inaccessible.insert(name.clone());
                    conflicts.push(name.clone());
                }
            }
        }
    }
    conflicts.extend(check.newer(&things, &places, &gone, &|name| compared.contains(name)));
    posts.extend(unrecorded);
    // A path undo must make again under a folder that is gone or is now a
    // file, unless this command brings that folder back: a conflict. --force
    // moves a blocking file aside and makes the folders (`make_parents`).
    conflicts.extend(newer::missing_folders(
        root.as_raw_fd(),
        &things,
        &places,
        &leave,
        &gone,
    ));
    let orphans: HashSet<String> = orphans
        .into_iter()
        .filter(|(_, p)| !p.ancestors().skip(1).any(|a| named.contains(a)))
        .map(|(name, _)| name)
        .collect();
    conflicts.extend(orphans.iter().cloned());
    if automatic && !resuming {
        for (name, expected) in &posts {
            if current_unfollowed(root.as_raw_fd(), &journal::path(name)?)
                .as_ref()
                .ok()
                != Some(expected)
            {
                conflicts.push(name.clone());
            }
        }
    }
    conflicts.sort();
    conflicts.dedup();
    let (git_indexes, conflicts): (Vec<_>, Vec<_>) = conflicts.into_iter().partition(|name| {
        !automatic
            && !inaccessible.contains(name)
            && !unverified.contains(name)
            && journal::path(name).is_ok_and(|p| is_git_index(&p))
    });
    if !conflicts.is_empty() && !force && !dry_run {
        if automatic {
            return Err(Changed {
                names: conflicts,
                kept: None,
            }
            .into());
        }
        bail!(
            "{}",
            refusal(id, &conflicts, &ended.unreported, &backup_path)
        );
    }
    if !inaccessible.is_empty() && !dry_run {
        bail!(
            "cannot safely open parents for changed paths; --force cannot bypass directory traversal checks; nothing restored:\n{}",
            conflicts
                .iter()
                .filter(|name| inaccessible.contains(*name))
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    let q = sys::open_at(
        libc::AT_FDCWD,
        &cstr(qpath.as_os_str())?,
        libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        0,
    )?;
    // What this undo leaves out. A resume keeps to what the start decided.
    let mut left_out = match &resumed {
        Some(recovery) => recovery.left_out.clone(),
        None => gone.left_out.clone(),
    };
    r.effects.retain(|e| !left_out.contains(&e.seq));
    let mut changed_preimages = BTreeSet::new();
    let mut versions = kept::Versions::new(&qpath, &r.effects);
    versions.objects.clone_from(leave.files());
    for e in r.effects.iter().filter(|_| !resuming) {
        if r.outcomes.get(&e.seq) == Some(&false) {
            continue;
        }
        // This file is not put back.
        let left = leave.skips(e.seq)
            || leave.is_free((e.seq, false))
                && leave.is_quiet(&e.path)
                && journal::path(&e.path)
                    .and_then(|p| current_secure(root.as_raw_fd(), &p))
                    .is_ok_and(|now| now.is_some_and(|now| !now.directory()));
        if !left && !e.quarantine.is_empty() && e.op != "expired" {
            match versions.now(e)? {
                kept::Kept::Same => {}
                // The file has no name outside the store, so only a program
                // that has it open wrote to it. It goes back as it is now
                // (decision 0066).
                kept::Kept::Live => output.line(format_args!(
                    "{}: goes back as it is now: a program that has it open wrote to it since",
                    e.path
                )),
                unfit => {
                    // A kept copy is a hard link: another name of the file, or an
                    // undo repairing it in place, can change it, and a program
                    // that has a database open can empty it. It can also be gone
                    // or be another file (decision 0067). --force keeps what is
                    // there in the recovery folder and doesn't put this path back.
                    if automatic {
                        return Err(Changed {
                            names: vec![e.path.clone()],
                            kept: Some(unfit),
                        }
                        .into());
                    }
                    if !force {
                        bail!("{}", unfit.refusal(&e.path, id));
                    }
                    output.line(format_args!("{}", unfit.left(&e.path)));
                    changed_preimages.insert(e.seq);
                }
            }
        }
    }
    // The files of git that can't come back stay as they are.
    let lost = if automatic || resuming {
        needs::Lost::default()
    } else {
        needs::Look {
            root: root.as_raw_fd(),
            home,
            folder,
            qpath: &qpath,
        }
        .lost(&r, &leave, &changed_preimages)
    };
    if !lost.files.is_empty() && !force && !dry_run {
        bail!("{}", needs::refusal(id, &lost.files, &backup_path));
    }
    left_out.extend(&lost.effects);
    r.effects.retain(|e| !left_out.contains(&e.seq));
    let objects_left = leave.count(&|p| {
        let p = places
            .get(&journal::display(p))
            .and_then(|place| journal::path(place).ok())
            .unwrap_or_else(|| p.to_owned());
        matches!(current_secure(root.as_raw_fd(), &p), Ok(Some(_)))
    });
    if dry_run {
        output.line(format_args!("would undo command {id} (dry run)"));
        if !conflicts.is_empty() {
            output.line(format_args!(
                "{}",
                refusal(id, &conflicts, &ended.unreported, &backup_path)
            ));
            output.line(format_args!(
                "with --force, would keep newer entries there before restoring"
            ));
        }
        if !inaccessible.is_empty() {
            output.line(format_args!(
                "--force cannot bypass directory traversal checks; repair the changed parents first"
            ));
        }
        if !lost.files.is_empty() {
            let line = match force {
                true => needs::left(&lost.files, true),
                false => needs::refusal(id, &lost.files, &backup_path),
            };
            output.line(format_args!("{line}"));
        }
        let still = |name: &&String| {
            r.effects
                .iter()
                .any(|e| e.path == **name || e.path2 == **name)
        };
        for name in git_indexes.iter().filter(still) {
            output.line(format_args!(
                "would keep the newer git index {name} in {} before restoring",
                journal::display(&backup_path)
            ));
        }
        report_unrestored(&mut output, &r);
        let mut summary = Summary::default();
        for e in r
            .effects
            .iter()
            .rev()
            .filter(|e| r.outcomes.get(&e.seq) != Some(&false))
            .filter(|e| !changed_preimages.contains(&e.seq) && !leave.skips(e.seq))
            .filter(|e| !gone.effects.contains(&e.seq))
        {
            summary.record(e);
            if verbose && !matches!(e.op.as_str(), "blocked" | "not protected" | "expired") {
                output.line(format_args!("would undo {} {}", e.op, e.path));
            }
        }
        if let Some(line) = objects::Leave::message(objects_left, true) {
            output.line(format_args!("{line}"));
        }
        summary.print(&mut output, true, verbose, started);
        output.line(format_args!(
            "would keep displaced versions in {} (see recovery.log after undo)",
            journal::display(&backup_path)
        ));
        return Ok(0);
    }
    output.line(format_args!("undoing command {id}"));
    if !lost.files.is_empty() {
        output.line(format_args!("{}", needs::left(&lost.files, false)));
    }
    if r.warning.is_some() {
        report_unreferenced(&mut output, &r, &qpath);
    }
    // Keep identity before reverse moves consume quarantine hard links.
    journal::persist_pins(&home.join("cmd").join(id.to_string()), &r.effects)?;
    let alias_keys: BTreeSet<_> = r
        .effects
        .iter()
        .filter(|e| matches!(e.op.as_str(), "modify" | "size"))
        .filter_map(|e| e.note.before.as_ref().map(|s| (s.dev, s.ino)))
        .collect();
    let (alias_posts, alias_times) = read_aliases(&home.join("undo-aliases.json"))?;
    let mut data_handles: BTreeMap<String, State> =
        journal::read_json_optional(&home.join("undo-data-handles.json"))?.unwrap_or_default();
    data_handles.retain(|name, state| {
        state.incarnation.available()
            && journal::path(name).is_ok_and(|path| data_handle_path(home, &path))
    });
    let mut recovery = if let Some(recovery) = resumed {
        recovery
    } else {
        let touched = Touched::new(&r.effects);
        let mut removed = None;
        for (name, (origin, actual)) in &alias_posts {
            let path = journal::path(name)?;
            if !touched.changed(origin)
                || touched.names(&path)
                || (path.starts_with(home)
                    && !data_handles
                        .get(name)
                        .is_some_and(|handle| handle.same_inode(actual)))
            {
                continue;
            }
            if let Some(current) = current_secure(root.as_raw_fd(), &path)?
                && (!origin.incarnation.available()
                    || !current.same_inode(actual)
                    || touched.unknown(origin))
            {
                // A later recorded command moved or removed the name: the
                // entry is out of date, not a change Saqta can't explain.
                if let Some(&since) = alias_times.get(name)
                    && removed
                        .get_or_insert_with(|| {
                            let first = alias_times.values().min().copied();
                            Removed::started_after(home, first.unwrap_or(since))
                        })
                        .any(&path, since.saturating_add(1)..)
                {
                    continue;
                }
                // A hold: this command never changed the name, and it holds
                // another file now, so it is no name of the held file. The
                // hold leaves it as it is and never stops over it
                // (decision 0048).
                if automatic && !current.same_inode(actual) {
                    continue;
                }
                // --force: the name no longer holds the file an earlier
                // restore put there, so it is not repaired. What is there
                // stays, and this command's own paths get their versions.
                if force && !current.same_inode(actual) {
                    output.line(format_args!(
                        "{name}: left as it is: it no longer holds the file an earlier undo restored there"
                    ));
                    continue;
                }
                bail!("paths changed: cannot verify alias {name}; kept both versions");
            }
        }
        let mut origins = Names::default();
        for (name, (origin, actual)) in &alias_posts {
            let path = journal::path(name)?;
            if (!path.starts_with(home)
                || data_handles
                    .get(name)
                    .is_some_and(|handle| handle.same_inode(actual)))
                && origin.incarnation.available()
                && actual.incarnation.available()
                && touched.changed(origin)
                && current_secure(root.as_raw_fd(), &path)
                    .ok()
                    .flatten()
                    .as_ref()
                    == Some(actual)
            {
                origins.insert(path, (origin.clone(), actual.clone()));
            }
        }
        // Nothing moves before state.json is there. A folder without it is
        // from an undo that was killed right here: start in it.
        let begun = backup_path.join("state.json").exists();
        let mut builder = fs::DirBuilder::new();
        builder
            .mode(0o700)
            .recursive((automatic && resume) || !begun);
        builder.create(&backup_path)?;
        Recovery {
            origins,
            conflicts: conflicts
                .into_iter()
                .chain(git_indexes.iter().cloned())
                .collect(),
            git_indexes: git_indexes.into_iter().collect(),
            orphans,
            places,
            changed_preimages,
            left_out,
            ..Recovery::default()
        }
    };
    let earlier_run = resuming.then(|| {
        let reached = Some(recovery.effect).filter(|&seq| seq != 0);
        reached
            .into_iter()
            .chain(recovery.completed_through)
            .min()
            .unwrap_or(u64::MAX)
    });
    let mut undo = Undo {
        home: home.to_owned(),
        data_handles,
        stands: None,
        root,
        qfd: Rc::new(q),
        backup_fd: Rc::new(sys::open_at(
            libc::AT_FDCWD,
            &cstr(backup_path.as_os_str())?,
            libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW,
            0,
        )?),
        // Over newer work the names may not be as the command left them: one
        // of them can be below a folder that goes back first.
        absent: if resuming || !recovery.conflicts.is_empty() {
            HashSet::new()
        } else {
            posts
                .iter()
                .filter(|(name, state)| state.is_none() && !recovery.conflicts.contains(*name))
                .map(|(name, _)| journal::path(name))
                .collect::<io::Result<_>>()?
        },
        checkpoints: checkpoints::Checkpoints::open(&backup_path, &mut recovery)?,
        moved: disk::MovedLog::open(&backup_path)?,
        written: disk::Written::new(&backup_path)?,
        wrote: BTreeMap::new(),
        notes: None,
        earlier_run,
        recovery,
        backup_path: backup_path.clone(),
        qpath,
        alias_keys,
        aliases: Aliases::new(&r.effects),
        had,
        known: None,
        folders,
        checked: None,
        output,
        leave,
        made: if automatic {
            HashSet::new()
        } else {
            newer::made_names(&r)
        },
        gone: gone.effects,
        lost_prefixes: BTreeSet::new(),
        force,
        id,
        resuming,
        began,
        automatic,
        stale,
    };
    // A resume decided about the unit at its cursor above: the executor
    // doesn't compare it again.
    if resuming {
        undo.checked = Some(undo.recovery.cursor);
    }
    if !automatic {
        crate::stats::ledger::note_undo(folder, force, resuming);
    }
    // Also for a resume: a kill between the first state.json and this line
    // leaves no marker, and gc must know that an undo is under way.
    let marker = folder.join("undo-in-progress");
    if !marker.exists() {
        journal::synced_json_write(&marker, &journal::display(&backup_path))?;
    }
    // Reuse the same input map after interruption, even if publishing the final
    // home observations succeeded before undo was marked complete.
    let [observed_before, alias_before, times_before] =
        FOR_A_RESUME.map(|name| backup_path.join(name));
    let observations = if observed_before.exists() {
        journal::read_json(&observed_before)?
    } else {
        journal::synced_json_write(&observed_before, &observations)?;
        observations
    };
    let alias_times = match journal::read_json_optional(&times_before)? {
        Some(times) => times,
        None => {
            journal::synced_json_write(&times_before, &alias_times)?;
            alias_times
        }
    };
    let alias_posts = if alias_before.exists() {
        journal::read_json(&alias_before)?
    } else {
        journal::synced_json_write(&alias_before, &alias_posts)?;
        alias_posts
    };
    if let Some(note) = &r.recovery_note {
        undo.output.line(format_args!("{note}"));
    }
    // Fault injection: an undo killed after it started and before it staged
    // the original prefixes of grown files.
    #[cfg(debug_assertions)]
    if !automatic && std::env::var_os("SAQTA_TEST_ABORT_BEFORE_SIZES").is_some_and(|s| s == "1") {
        sys::exit(86);
    }
    if let Err(e) = undo.prepare_sizes(&r, force) {
        // Nothing in the project changed yet and nothing was moved aside
        // (serial 0): the folder holds only bookkeeping and staged copies.
        // Leave no undo in progress, so a later undo starts fresh.
        if !resuming && undo.recovery.serial == 0 {
            fs::remove_file(folder.join("undo-in-progress"))?;
            fs::remove_dir_all(&backup_path)?;
        }
        return Err(e.into());
    }
    report_unrestored(&mut undo.output, &r);
    let mut summary = Summary::default();
    let result = restore_effects(&mut undo, &r, verbose, &mut summary).and_then(|()| {
        undo.settle(&r)?;
        let restored = restored_origins(&r)?;
        let seen = match ended.release {
            Some(held) => undo.seen_by_the_hold(held),
            None => Vec::new(),
        };
        undo.save_directory_observations(home, &r, &restored, observations, seen)?;
        let (alias_posts, alias_times) = reverse_alias_names(&r, alias_posts, &alias_times)?;
        undo.save_alias_observations(home, &r, restored, alias_posts, alias_times)?;
        if let Some((path, others)) = seal {
            crate::hold::seal_posts(undo.root.as_raw_fd(), &r.effects, others, path)?;
        }
        // Last of all, and before anything says that the restore is done.
        folders::close(&undo.folders)?;
        #[cfg(debug_assertions)]
        if !automatic
            && std::env::var_os("SAQTA_TEST_ABORT_UNDO_FINALIZE").is_some_and(|s| s == "1")
        {
            sys::exit(86);
        }
        journal::mark_undone(folder)?;
        #[cfg(debug_assertions)]
        if !automatic && std::env::var_os("SAQTA_TEST_ABORT_UNDO_MARKED").is_some_and(|s| s == "1")
        {
            sys::exit(86);
        }
        forget_resume(&backup_path);
        fs::remove_file(folder.join("undo-in-progress"))?;
        Ok(())
    });
    if result.is_err() {
        let _ = undo.moved.sync();
    } else if let Some(line) = objects::Leave::message(objects_left, false) {
        undo.output.line(format_args!("{line}"));
    }
    summary.print(&mut undo.output, false, verbose, started);
    if undo.recovery.serial > 0 {
        undo.output.line(format_args!(
            "displaced versions kept in {} (see recovery.log)",
            journal::display(&backup_path)
        ));
    }
    result?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_roles_exclude_bookkeeping_in_undo_hold_and_release_folders() {
        let home = Path::new("/private/saqta");
        for folder in [
            "q/main/undo-1-2",
            "holds/1/restore",
            "holds/1/release/recovery",
        ] {
            for data in ["1", "inode-2", "inode-3/subdir/state.log"] {
                assert!(data_handle_path(home, &home.join(folder).join(data)));
            }
            for control in [
                "state.log",
                "state.json",
                "recovery.log",
                "directory-observations.json",
                "alias-observations.json",
                "alias-times.json",
                "copy-1-1.json",
                "size-1",
                "unknown-bookkeeping",
            ] {
                assert!(!data_handle_path(home, &home.join(folder).join(control)));
            }
        }
        for source in [
            "holds/1/agent/1",
            "cmd/1/1",
            "q/main/1/1",
            "logs/1",
            "undo-data-handles.json",
        ] {
            assert!(!data_handle_path(home, &home.join(source)));
        }
    }

    #[test]
    fn summary_examples_prefer_source_paths() {
        let mut summary = Summary::default();
        let mut effect = Effect {
            fault: None,
            seq: 0,
            time_ns: 0,
            pid: 0,
            op: "delete".into(),
            path: String::new(),
            path2: String::new(),
            quarantine: String::new(),
            flags: 0,
            note: crate::journal::Detail::default(),
        };
        for i in 0..12 {
            effect.path = format!("/repo/node_modules/{i}");
            summary.record(&effect);
        }
        effect.path = "/repo/src/keep.rs".into();
        summary.record(&effect);
        assert_eq!(summary.examples.len(), 10);
        assert_eq!(summary.examples[0], "/repo/src/keep.rs");
        assert_eq!(summary.counts, [13, 0, 0, 0, 0]);
    }
    #[test]
    fn git_index_exception_has_exact_component_boundaries() {
        for path in ["/repo/.git/index", "/repo/.git/worktrees/topic/index"] {
            assert!(is_git_index(Path::new(path)), "{path}");
        }
        for path in [
            "/repo/index",
            "/repo/not.git/index",
            "/repo/.git/objects/index",
            "/repo/.git/worktrees/index",
            "/repo/.git/worktrees/topic/nested/index",
            "/repo/.git/index.lock",
            "/repo/.git/worktrees/topic/index.lock",
        ] {
            assert!(!is_git_index(Path::new(path)), "{path}");
        }
    }
}
