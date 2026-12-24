//! Undo checks conflicts, plans reverse effects and keeps alias lineage.
mod checkpoints;
pub mod dependencies;
pub mod folders;
pub(crate) mod kept;
mod known;
mod names;
mod relocate;
mod steps;
mod units;
use crate::{
    journal::{self, Effect, State},
    output::Progress,
    paths, sys,
};
use anyhow::{Context, Result, bail};
use folders::Folders;
use known::Known;
use names::{Inode, List, Marks, Names, Subtrees};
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

fn cstr(p: &OsStr) -> io::Result<CString> {
    CString::new(p.as_bytes()).map_err(io::Error::other)
}
fn data_handle_path(home: &Path, path: &Path) -> bool {
    let Ok(tail) = path.strip_prefix(home) else {
        return false;
    };
    let parts: Vec<_> = tail.iter().map(OsStr::as_bytes).collect();
    let digits = |value: &[u8]| !value.is_empty() && value.iter().all(u8::is_ascii_digit);
    let slot = match parts.as_slice() {
        [b"q", b"main", undo, slot, ..] if undo.starts_with(b"undo-") => *slot,
        [b"holds", id, b"restore", slot, ..] if digits(id) => *slot,
        [b"holds", id, b"release", b"recovery", slot, ..] if digits(id) => *slot,
        _ => return false,
    };
    digits(slot.strip_prefix(b"inode-").unwrap_or(slot))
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
}
struct Undo {
    home: PathBuf,
    data_handles: BTreeMap<String, State>,
    root: OwnedFd,
    qfd: Rc<OwnedFd>,
    backup_fd: Rc<OwnedFd>,
    checkpoints: checkpoints::Checkpoints,
    absent: HashSet<PathBuf>,
    log: File,
    recovery: Recovery,
    backup_path: PathBuf,
    qpath: PathBuf,
    /// Every name in the command's effects, with its first place among them.
    aliases: HashMap<String, usize>,
    /// Where the files are that these names and the origins hold. Built when
    /// a modify or size effect first asks.
    known: Option<Known>,
    alias_keys: BTreeSet<(u64, u64)>,
    output: Progress<io::Stdout>,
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
        writeln!(
            self.log,
            "{}\t{}\t{}",
            self.recovery.serial,
            journal::display(p),
            serde_json::to_string(&st).map_err(io::Error::other)?
        )?;
        self.log.sync_data()?;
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
        writeln!(
            self.log,
            "{}\t{}\t{}",
            self.recovery.serial,
            journal::display(&kept),
            serde_json::to_string(&st).map_err(io::Error::other)?
        )?;
        self.log.sync_data()?;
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
    /// Copy the original prefix of each file that only grew. The source is
    /// a kept copy of the same file in this command, the live file, or a
    /// later command's kept copy of it (see `later_prefix`). The live file
    /// counts only when it passed the conflict check: unchanged since the
    /// command, or put back by an undo of a later command. A file changed
    /// since, even in place, may not start with the original bytes. With
    /// `force` a prefix found nowhere is reported and that effect left as it
    /// is; without, the undo stops before any change.
    fn prepare_sizes(&mut self, record: &journal::Record, force: bool) -> io::Result<()> {
        for e in record
            .effects
            .iter()
            .filter(|e| e.op == "size" && record.outcomes.get(&e.seq) != Some(&false))
        {
            let target = self.backup_path.join(format!("size-{}", e.seq));
            if target.exists() {
                continue;
            }
            let before = e
                .note
                .before
                .as_ref()
                .ok_or_else(|| io::Error::other("missing size metadata"))?;
            // Where the command left the grown file: its name followed
            // through the command's own later renames. `moved_name`, not a
            // join: an empty tail would add a trailing slash, and the name
            // would no longer match its conflict entry.
            let left = journal::path(&e.path).ok().map(|mut p| {
                for later in record
                    .effects
                    .iter()
                    .filter(|v| v.seq > e.seq && record.outcomes.get(&v.seq) != Some(&false))
                {
                    if matches!(later.op.as_str(), "rename" | "exchange") {
                        p = moved_name(&p, later);
                    }
                }
                p
            });
            let source = record
                .effects
                .iter()
                .filter(|other| other.seq >= e.seq && !other.quarantine.is_empty())
                .find(|other| {
                    other
                        .note
                        .before
                        .as_ref()
                        .is_some_and(|s| s.same_inode(before))
                })
                .map(|other| self.qpath.join(&other.quarantine))
                .or_else(|| {
                    let p = left.clone()?;
                    self.state(&p)
                        .ok()
                        .flatten()
                        .filter(|s| {
                            s.mode & libc::S_IFMT == libc::S_IFREG
                                && s.size >= before.size
                                && !self.recovery.conflicts.contains(&journal::display(&p))
                        })
                        .filter(|_| {
                            !self.rewritten_since(before, record.meta.id, record.meta.start_ns)
                        })
                        .map(|_| p)
                });
            let source = match source.map_or_else(
                || self.later_prefix(record.meta.id, record.meta.start_ns, before, left),
                Prefix::Copy,
            ) {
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
            let at = self.parent(&source)?;
            let mut source = File::from(sys::open_at(
                at.fd.as_raw_fd(),
                &at.name,
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
                0,
            )?);
            let staging = self.backup_path.join(format!("size-{}-staging", e.seq));
            if staging.exists() {
                self.rename(
                    &staging,
                    &self
                        .backup_path
                        .join(format!("size-{}-partial-{}", e.seq, journal::now())),
                )?;
            }
            let at = self.parent(&staging)?;
            let mut dst = File::from(sys::open_at(
                at.fd.as_raw_fd(),
                &at.name,
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW,
                0o600,
            )?);
            use std::io::Read;
            if io::copy(&mut (&mut source).take(before.size as u64), &mut dst)?
                != before.size as u64
            {
                return Err(io::Error::other("short original prefix; originals kept"));
            }
            sys::metadata_fd(dst.as_raw_fd(), before.mode, before.mtime, before.mtime_ns)?;
            dst.sync_all()?;
            self.rename(&staging, &target)?;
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
            let now = journal::now();
            let name = journal::display(&a);
            if let Some(bits) = self.folders.get(&name) {
                mode = libc::S_IFDIR | folders::working(*bits);
            }
            self.recovery.pending.push(Action::Directory {
                path: name,
                before: State {
                    mode,
                    dev: 0,
                    ino: 0,
                    size: 0,
                    mtime: i64::try_from(now / 1_000_000_000).unwrap_or(0),
                    mtime_ns: i64::try_from(now % 1_000_000_000).unwrap_or(0),
                    incarnation: sys::Incarnation::default(),
                },
            });
        }
        Ok(())
    }
    /// Where the original prefix of a file that grew in command `id` is,
    /// when the file at its name no longer has it. The first later command
    /// not undone that recorded the same file decides (an undone one only
    /// lends its kept copy): if it kept a copy of the file
    /// exactly as `id` left it, that copy's first bytes are the original.
    /// If it changed the file some other way, undo that command first.
    /// `left` is where the command left the file, for when no post-state
    /// names it (a folder above it moved).
    fn later_prefix(
        &self,
        id: u64,
        start_ns: u64,
        before: &State,
        left: Option<PathBuf>,
    ) -> Prefix {
        let unchanged = |a: &State, b: &State| {
            a.mode == b.mode && a.size == b.size && a.mtime == b.mtime && a.mtime_ns == b.mtime_ns
        };
        let found = journal::post_states(&self.home.join("cmd").join(id.to_string()))
            .ok()
            .and_then(|posts| {
                posts.known.into_iter().find_map(|(name, s)| {
                    s.filter(|s| s.same_inode(before))
                        .map(|s| (journal::path(&name).ok(), s))
                })
            });
        // Where the grown file is now, followed through later renames and
        // exchanges of it or of a folder above it.
        let (mut name, grown) = found.map_or((left, None), |(name, s)| (name, Some(s)));
        // States of the file known to start with the original prefix: the
        // command's own post-state, then those of later commands that only
        // changed its size, never below the prefix.
        let mut grown: Vec<State> = grown.into_iter().collect();
        let Ok(entries) = fs::read_dir(self.home.join("cmd")) else {
            return Prefix::Gone;
        };
        let mut ids: Vec<u64> = entries
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
            .filter(|&later| later > id)
            .collect();
        ids.sort_unstable();
        for later in ids {
            let folder = self.home.join("cmd").join(later.to_string());
            // An undone command's changes were reversed: it decides nothing,
            // but a kept copy it still has can serve.
            let undone = folder.join("undone").exists();
            let Ok(effects) = journal::read_effects(&folder) else {
                if undone {
                    continue;
                }
                return Prefix::Later(later);
            };
            if !undone {
                for e in effects
                    .iter()
                    .filter(|e| matches!(e.op.as_str(), "rename" | "exchange"))
                {
                    name = name.map(|p| moved_name(&p, e));
                }
            }
            // The command's changes to the file, in order, each with the
            // state it found.
            let same: Vec<(&journal::Effect, &State)> = effects
                .iter()
                .filter(|e| e.fault.is_none())
                .filter_map(|e| {
                    e.note
                        .before
                        .as_ref()
                        .filter(|b| b.same_inode(before))
                        .map(|b| (e, b))
                })
                .collect();
            let Some(&(mut e, first)) = same.first() else {
                continue;
            };
            let carries = grown.iter().any(|g| unchanged(g, first));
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
            let only_sizes = effects
                .iter()
                .filter(|x| x.note.before.as_ref().is_some_and(|b| b.same_inode(before)))
                .all(|x| {
                    x.op == "size"
                        && x.note
                            .before
                            .as_ref()
                            .is_some_and(|b| b.size >= before.size)
                });
            if only_sizes && carries {
                grown.extend(
                    journal::post_states(&folder)
                        .ok()
                        .into_iter()
                        .flat_map(|posts| posts.known.into_values())
                        .flatten()
                        .filter(|s| s.same_inode(before) && s.size >= before.size),
                );
                continue;
            }
            if carries && !e.quarantine.is_empty() && kept.size >= before.size {
                let copy = self
                    .home
                    .join("q/main")
                    .join(later.to_string())
                    .join(&e.quarantine);
                if self
                    .state(&copy)
                    .ok()
                    .flatten()
                    .is_some_and(|s| unchanged(&s, kept))
                {
                    return Prefix::Copy(copy);
                }
            }
            if undone {
                continue;
            }
            return Prefix::Later(later);
        }
        // An undo --force of an earlier command may have moved the grown file
        // aside, unchanged, into its recovery folder. Without a recorded
        // post-state (the command moved its folder), its last change must
        // fall inside the command's run.
        let end_ns = journal::read_json_optional::<journal::End>(
            &self.home.join("cmd").join(id.to_string()).join("end"),
        )
        .ok()
        .flatten()
        .map(|end| end.end_ns);
        let kept_as_grown = |s: &State| {
            if !grown.is_empty() {
                return grown.iter().any(|g| unchanged(g, s));
            }
            end_ns.is_some_and(|end| {
                let changed = u64::try_from(s.mtime)
                    .unwrap_or(0)
                    .saturating_mul(1_000_000_000)
                    .saturating_add(u64::try_from(s.mtime_ns).unwrap_or(0));
                s.mode & libc::S_IFMT == libc::S_IFREG
                    && s.size >= before.size
                    && (start_ns
                        .saturating_sub(u64::try_from(crate::rotation::BIRTH_SLACK_NS).unwrap_or(0))
                        ..=end)
                        .contains(&changed)
            })
        };
        // Without a post-state, the file must also not have been rewritten
        // in place by an earlier command's undo since.
        if let Some(p) = &name
            && self.state(p).ok().flatten().is_some_and(|s| {
                s.same_inode(before)
                    && kept_as_grown(&s)
                    && (!grown.is_empty() || !self.rewritten_since(before, id, start_ns))
            })
        {
            return Prefix::Copy(p.clone());
        }
        let mut recorded: Vec<_> = self.aliases.iter().collect();
        recorded.sort_unstable_by_key(|(_, place)| **place);
        recorded
            .into_iter()
            .map(|(name, _)| name)
            .chain(self.data_handles.keys())
            .filter_map(|name| journal::path(name).ok().map(|p| (name, p)))
            .find(|(name, p)| {
                self.state(p).ok().flatten().is_some_and(|s| {
                    s.same_inode(before)
                        && kept_as_grown(&s)
                        && (!p.starts_with(&self.home) || self.verified_handle(name, &s))
                })
            })
            .map(|(_, p)| p)
            .or_else(|| self.displaced_copy(before, &kept_as_grown))
            .map_or(Prefix::Gone, Prefix::Copy)
    }
    /// Whether the undo of a command before `id`, run after `since`, logged
    /// this file in its recovery.log. An undo logs a file it repairs in
    /// place, and such an undo writes back bytes from before command `id`:
    /// the file no longer starts with what `id` left. (An undo of a later
    /// command writes back that command's pre-image, which `id` left.) An
    /// undo counts unless its command's `undone` time says it ran before
    /// `since`; an unfinished one counts.
    fn rewritten_since(&self, before: &State, id: u64, since: u64) -> bool {
        let Ok(entries) = fs::read_dir(self.home.join("q/main")) else {
            return false;
        };
        entries
            .flatten()
            .filter(|entry| {
                let name = entry.file_name();
                let Some(earlier) = name
                    .to_str()
                    .and_then(|name| name.strip_prefix("undo-"))
                    .and_then(|rest| rest.split('-').next())
                    .and_then(|earlier| earlier.parse::<u64>().ok())
                    .filter(|&earlier| earlier < id)
                else {
                    return false;
                };
                let undone = self
                    .home
                    .join("cmd")
                    .join(earlier.to_string())
                    .join("undone");
                !journal::read_json_optional::<u64>(&undone)
                    .ok()
                    .flatten()
                    .is_some_and(|at| at <= since)
            })
            .map(|entry| entry.path())
            .filter(|folder| folder != &self.backup_path)
            .any(|folder| {
                fs::read(folder.join("recovery.log")).is_ok_and(|log| {
                    log.split(|&b| b == b'\n').any(|line| {
                        line.splitn(3, |&b| b == b'\t')
                            .nth(2)
                            .and_then(|state| serde_json::from_slice::<State>(state).ok())
                            .is_some_and(|logged| logged.same_inode(before))
                    })
                })
            })
    }
    /// A copy that an earlier undo --force moved aside: its recovery.log
    /// records the state the file had then. Saqta's own recovery folders
    /// are not changed after the undo, so a copy of the logged size still
    /// has the logged bytes.
    fn displaced_copy(&self, before: &State, wanted: &dyn Fn(&State) -> bool) -> Option<PathBuf> {
        let q = self.home.join("q/main");
        let mut folders: Vec<PathBuf> = fs::read_dir(&q)
            .ok()?
            .flatten()
            .filter(|entry| entry.file_name().as_bytes().starts_with(b"undo-"))
            .map(|entry| entry.path())
            .filter(|folder| folder != &self.backup_path)
            .collect();
        folders.sort();
        folders.into_iter().find_map(|folder| {
            let log = fs::read(folder.join("recovery.log")).ok()?;
            log.split(|&b| b == b'\n').find_map(|line| {
                let mut fields = line.splitn(3, |&b| b == b'\t');
                let serial = std::str::from_utf8(fields.next()?).ok()?;
                let _path = fields.next()?;
                let logged: State = serde_json::from_slice(fields.next()?).ok()?;
                if !logged.same_inode(before) || !wanted(&logged) {
                    return None;
                }
                let copy = folder.join(serial);
                self.state(&copy)
                    .ok()
                    .flatten()
                    .filter(|s| s.mode & libc::S_IFMT == libc::S_IFREG && s.size == logged.size)
                    .map(|_| copy)
            })
        })
    }
    fn regular_file(&self, p: &Path) -> Option<Inode> {
        let state = self.state(p).ok().flatten()?;
        (state.mode & libc::S_IFMT == libc::S_IFREG).then(|| names::inode(&state))
    }
    fn know_names(&mut self) -> io::Result<()> {
        if self.known.is_some() {
            return Ok(());
        }
        let mut known = Known::default();
        let mut recorded: Vec<_> = self.aliases.iter().collect();
        recorded.sort_unstable_by_key(|(_, place)| **place);
        for (name, _) in recorded {
            known.add(&journal::path(name)?, &|p| self.regular_file(p));
        }
        for (name, _) in self.recovery.origins.iter() {
            known.add(name, &|p| self.regular_file(p));
        }
        self.known = Some(known);
        Ok(())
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
    /// The names that may hold the file `before` or what an undo put in its
    /// place: first those of the effects, in their order, then the others.
    fn candidates(&mut self, before: &State) -> io::Result<Vec<(String, PathBuf)>> {
        self.know_names()?;
        let file = names::inode(before);
        let origins = &self.recovery.origins;
        let now = self.known.iter().flat_map(|known| known.at(file));
        let mut found: Vec<_> = now
            .chain(origins.of(file).map(|(path, _)| path))
            .filter_map(|path| {
                let name = journal::display(path);
                let place = self.aliases.get(&name).copied();
                (place.is_some() || origins.get(path).is_some())
                    .then(|| (place.unwrap_or(usize::MAX), name, path.clone()))
            })
            .collect();
        found.sort_unstable();
        found.dedup();
        Ok(found
            .into_iter()
            .map(|(_, name, path)| (name, path))
            .collect())
    }
    fn alias_paths(&mut self, p: &Path, before: &State) -> io::Result<BTreeSet<PathBuf>> {
        let mut aliases = BTreeSet::from([p.to_owned()]);
        for (name, candidate) in self.candidates(before)? {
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
                if current.same_inode(before) || restored {
                    aliases.insert(candidate);
                }
            }
        }
        for (path, retained) in self.recovery.data_handles.of(names::inode(before)) {
            if retained.same_inode(before)
                && data_handle_path(&self.home, path)
                && self
                    .state(path)?
                    .is_some_and(|current| current.same_inode(retained))
            {
                aliases.insert(path.clone());
            }
        }
        Ok(aliases)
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
    fn plan(&mut self, e: &Effect) -> io::Result<()> {
        if self.recovery.changed_preimages.contains(&e.seq) {
            return self.keep_changed_preimage(e);
        }
        let p = journal::path(&e.path)?;
        // Decided now, after the later effects were reversed: a folder the
        // preflight expected back may have been moved aside by another undo.
        let parent_missing = |this: &Self, p: &Path| {
            p.parent()
                .is_some_and(|parent| !matches!(this.state(parent), Ok(Some(s)) if s.directory()))
        };
        if e.op != "create"
            && (self.recovery.orphans.contains(&e.path) || (self.force && parent_missing(self, &p)))
        {
            self.make_parents(&p)?;
        }
        // An exchange puts something back at both names.
        if e.op == "exchange" {
            let p2 = journal::path(&e.path2)?;
            if self.recovery.orphans.contains(&e.path2) || (self.force && parent_missing(self, &p2))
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
            "delete" if !e.quarantine.is_empty() => {
                if !self.absent.contains(&p) {
                    self.save_current(&p)?;
                }
                let source = self.qpath.join(&e.quarantine);
                self.push_move(&source, &p);
            }
            "create" => {
                self.save_current(&p)?;
            }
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
            "rename" => {
                let dest = journal::path(&e.path2)?;
                let Some(now) = self.state(&dest)? else {
                    // What the command moved is gone: nothing goes back.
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
                self.push_move(&dest, &p);
            }
            "exchange" => {
                let dest = journal::path(&e.path2)?;
                let first = self.state(&p)?;
                let second = self.state(&dest)?;
                // A side that is gone can't go back: the other name, which
                // should get it, ends up empty.
                let gone = |empty: &str, gone: &str| {
                    format!(
                        "left {empty} empty: {gone}, which command {} exchanged with it, is gone",
                        self.id
                    )
                };
                let (first, second) = match (first, second) {
                    (Some(a), Some(b)) => (a, b),
                    (None, Some(_)) => {
                        let note = gone(&e.path2, &e.path);
                        self.recovery.begin_unit(None);
                        self.push_move(&dest, &p);
                        return self.note(note);
                    }
                    (Some(_), None) => {
                        let note = gone(&e.path, &e.path2);
                        self.recovery.begin_unit(None);
                        self.push_move(&p, &dest);
                        return self.note(note);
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
    fn save_directory_observations(
        &self,
        home: &Path,
        r: &journal::Record,
        restored: &BTreeMap<String, State>,
        observations: BTreeMap<String, Option<State>>,
    ) -> io::Result<()> {
        let mut observations: BTreeMap<PathBuf, Option<State>> = observations
            .into_iter()
            .map(|(name, state)| Ok((journal::path(&name)?, state)))
            .collect::<io::Result<_>>()?;
        for e in applied_effects(r).rev() {
            reverse_names(&mut observations, e)?;
        }
        let mut observations: BTreeMap<String, Option<State>> = observations
            .into_iter()
            .map(|(name, state)| (journal::display(&name), state))
            .collect();
        let mut parents = HashSet::new();
        for e in &r.effects {
            for name in [&e.path, &e.path2].into_iter().filter(|s| !s.is_empty()) {
                let p = journal::path(name)?;
                parents.extend(p.ancestors().skip(1).map(Path::to_owned));
            }
        }
        // Reverse exchanges can move a changed directory below an ancestor
        // whose name also moved. Observe its final name, not just effect paths.
        for (name, before) in restored {
            let p = journal::path(name)?;
            parents.extend(
                p.ancestors()
                    .skip(usize::from(!before.directory()))
                    .map(Path::to_owned),
            );
        }
        for p in parents {
            if let Ok(Some(mut st)) = self.state(&p)
                && st.directory()
            {
                let name = journal::display(&p);
                // As it is once its last permission bits are set.
                if let Some(bits) = self.folders.get(&name)
                    && st.mode & 0o7777 == folders::working(*bits)
                {
                    st.mode = libc::S_IFDIR | bits;
                }
                observations.insert(name, Some(st));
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
        restored: BTreeMap<String, State>,
        mut alias_posts: AliasPosts,
        mut times: AliasTimes,
    ) -> io::Result<()> {
        let now = journal::now();
        alias_posts
            .retain(|name, _| journal::path(name).is_ok_and(|path| !path.starts_with(&self.home)));
        for (path, (origin, repaired)) in self.recovery.repaired_aliases.iter() {
            if !path.starts_with(home)
                && let Some(actual) = self.state(path)?
                && actual.same_inode(repaired)
            {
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
                times.insert(name.clone(), now);
                alias_posts.insert(name, (origin, actual));
            }
        }
        let mut handles = self.data_handles.clone();
        handles.extend(
            self.recovery
                .data_handles
                .iter()
                .map(|(path, state)| (journal::display(path), state.clone())),
        );
        let mut verified = BTreeMap::new();
        for (name, retained) in handles {
            let path = journal::path(&name)?;
            if data_handle_path(home, &path)
                && let Some(actual) = self.state(&path)?
                && actual.same_inode(&retained)
            {
                verified.insert(name.clone(), actual.clone());
                let origin = self
                    .recovery
                    .origins
                    .get(&path)
                    .or_else(|| alias_posts.get(&name))
                    .map_or_else(|| actual.clone(), |(origin, _)| origin.clone());
                times.insert(name.clone(), now);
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
        writeln!(
            self.log,
            "{}\t{}\t{}",
            self.recovery.serial,
            journal::display(p),
            serde_json::to_string(&st).map_err(io::Error::other)?
        )?;
        self.log.sync_data()?;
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

pub fn snapshot_entry(root: i32, path: &Path, target: i32, name: &str) -> io::Result<()> {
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
    Undo::copy_tree(
        source.as_raw_fd(),
        &source_name,
        target,
        &CString::new(name)?,
    )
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

pub(crate) fn current_secure(root: i32, p: &Path) -> io::Result<Option<State>> {
    let parent = p
        .parent()
        .ok_or_else(|| io::Error::other("path has no parent"))?
        .strip_prefix("/")
        .map_err(io::Error::other)?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let fd = match sys::open_restore_parent(root, &cstr(parent.as_os_str())?) {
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
/// Whether a command that started after `since` renamed, exchanged or
/// removed `p` or a folder above it.
fn moved_by_a_later_command(home: &Path, p: &Path, since: u64) -> bool {
    let Ok(entries) = fs::read_dir(home.join("cmd")) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let folder = entry.path();
        journal::read_json_optional::<journal::Meta>(&folder.join("meta"))
            .ok()
            .flatten()
            .is_some_and(|meta| meta.start_ns > since)
            && journal::read_effects(&folder).is_ok_and(|effects| {
                effects.iter().any(|e| {
                    matches!(e.op.as_str(), "rename" | "exchange" | "delete" | "rmdir")
                        && [&e.path, &e.path2].into_iter().any(|name| {
                            !name.is_empty()
                                && journal::path(name).is_ok_and(|named| p.starts_with(named))
                        })
                })
            })
    })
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
/// `p`'s name after a rename or exchange, of it or of a folder above it.
fn moved_name(p: &Path, e: &Effect) -> PathBuf {
    let (Ok(a), Ok(b)) = (journal::path(&e.path), journal::path(&e.path2)) else {
        return p.to_path_buf();
    };
    if let Ok(tail) = p.strip_prefix(&a) {
        under(&b, tail)
    } else if e.op == "exchange"
        && let Ok(tail) = p.strip_prefix(&b)
    {
        under(&a, tail)
    } else {
        p.to_path_buf()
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
/// Every name in `effects`, with its first place among them.
fn first_places(effects: &[Effect]) -> HashMap<String, usize> {
    let mut places = HashMap::new();
    for name in effects.iter().flat_map(|e| [&e.path, &e.path2]) {
        if !name.is_empty() {
            let next = places.len();
            places.entry(name.clone()).or_insert(next);
        }
    }
    places
}
fn applied_effects(record: &journal::Record) -> impl DoubleEndedIterator<Item = &Effect> {
    record.effects.iter().filter(|e| {
        record.outcomes.get(&e.seq) != Some(&false)
            && !matches!(e.op.as_str(), "blocked" | "not protected" | "expired")
    })
}
/// Where a grown file's original prefix is.
enum Prefix {
    Copy(PathBuf),
    /// A later command changed the file; undo it first.
    Later(u64),
    /// Replaced outside Saqta: no copy has it.
    Gone,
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
    let to_source = names.take_below(&dest);
    let to_dest = names.take_below(&source);
    for (name, value) in to_source {
        let tail = name.strip_prefix(&dest).map_err(io::Error::other)?;
        names.put(under(&source, tail), value);
    }
    if e.op == "exchange" {
        for (name, value) in to_dest {
            let tail = name.strip_prefix(&source).map_err(io::Error::other)?;
            names.put(under(&dest, tail), value);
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

fn conflict_message(id: u64, conflicts: &[String], backup: &Path) -> String {
    conflict_message_naming(id, conflicts, backup, &undo_command(id, false, true))
}
/// `conflict_message`, naming `command` as the way on.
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

/// For a resumed automatic restore: the names of effects not started yet
/// whose state no longer is what the command left. Only names that no later
/// effect touches, at, above or below them, are checked: reversing a later
/// effect may change the others legitimately, and the actions themselves
/// refuse to replace what they don't expect (`Undo::occupied`).
fn changed_since_restore_started(
    root: i32,
    r: &journal::Record,
    posts: &BTreeMap<String, Option<State>>,
    recovery: &Recovery,
) -> Vec<String> {
    let in_progress = (recovery.effect != 0 && recovery.completed_through != Some(recovery.effect))
        .then_some(recovery.effect);
    let applied: Vec<&Effect> = applied_effects(r).collect();
    let related = |a: &str, b: &str| {
        let (Ok(a), Ok(b)) = (journal::path(a), journal::path(b)) else {
            return true;
        };
        a.starts_with(&b) || b.starts_with(&a)
    };
    let mut changed = BTreeSet::new();
    for e in &applied {
        if recovery.completed_through.is_some_and(|done| e.seq >= done)
            || Some(e.seq) == in_progress
        {
            continue;
        }
        for name in [&e.path, &e.path2].into_iter().filter(|n| !n.is_empty()) {
            let touched_later = applied.iter().any(|later| {
                later.seq > e.seq
                    && [&later.path, &later.path2]
                        .into_iter()
                        .any(|other| !other.is_empty() && related(name, other))
            });
            let Some(expected) = posts.get(name) else {
                continue;
            };
            if touched_later {
                continue;
            }
            let now = journal::path(name)
                .ok()
                .and_then(|p| current_unfollowed(root, &p).ok());
            if now.as_ref() != Some(expected) {
                changed.insert(name.clone());
            }
        }
    }
    changed.into_iter().collect()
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
        // A path left as it is (a changed kept copy, or a rename or exchange
        // whose input is gone) was not restored.
        if undo.recovery.changed_preimages.contains(&e.seq) || undo.recovery.noted {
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
    let lock = journal::private_file(&folder.join("undo.lock"))?;
    sys::flock_exclusive(lock.as_raw_fd(), true).context("another undo is in progress")?;
    if folder.join("undone").exists() {
        if resume && folder.join("undo-in-progress").exists() {
            crate::stats::ledger::note_undo(&folder, force, true);
            fs::remove_file(folder.join("undo-in-progress"))?;
            output.line(format_args!("finished undoing command {id}"));
            return Ok(0);
        }
        return Err(AlreadyUndone(id).into());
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
        unknown,
    } = journal::post_states(&folder)?;
    crate::hold::exclude_restored(&home, &mut r, &mut posts)?;
    // A path a hold put back has the state it sealed then.
    let unknown = unknown
        .into_keys()
        .filter(|name| !posts.contains_key(name))
        .collect();
    let folders = crate::hold::closed_folders(&home, held)?;
    let backup_path = home
        .join("q/main")
        .join(format!("undo-{id}-{}", r.meta.start_ns));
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
    pub seal: Option<&'a Path>,
    /// Folders that stand and get files back, with the permission bits that
    /// they end with (decision 0069).
    pub folders: Folders,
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
    let resuming = folder.join("undo-in-progress").exists()
        || (resume && backup_path.join("state.json").exists());
    if resuming && !resume {
        bail!(
            "a previous undo stopped partway; run `saqta undo {id} --resume`; recovery files: {}",
            folder.display()
        );
    }
    let root = sys::open_at(libc::AT_FDCWD, c"/", libc::O_PATH | libc::O_DIRECTORY, 0)?;
    let resumed = if resuming {
        let mut recovery = checkpoints::load(&backup_path)?;
        // A crash while planning logged serials no checkpoint counts: never
        // reuse them.
        recovery.serial = recovery.serial.max(units::logged_serial(&backup_path)?);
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
    let places = match &resumed {
        Some(recovery) => recovery.places.clone(),
        None if automatic => BTreeMap::new(),
        None => relocate::places(home, root.as_raw_fd(), &r, &posts, &unknown),
    };
    relocate::relocate(&mut r, &mut posts, &places);
    // A resume compares what the rest of its plan expects with the disk
    // (decision 0052). Over a change, a plain resume refuses before changing
    // anything; --force plans the unit it stopped at again, when that unit
    // never started, and otherwise replays it.
    let mut stale = None;
    if let Some(recovery) = &resumed {
        let check = units::resume_check(root.as_raw_fd(), home, &backup_path, recovery);
        if force {
            stale = (check.unstarted && !check.changed.is_empty()).then_some(check.changed);
        } else {
            let mut changed = check.changed;
            // An automatic restore also compares the files it hasn't
            // reached with what the command left there.
            if automatic {
                changed.extend(changed_since_restore_started(
                    root.as_raw_fd(),
                    &r,
                    &posts,
                    recovery,
                ));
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
    if !places.is_empty() && !resuming {
        output.line(format_args!(
            "following {} path(s) the undo of an earlier command moved since",
            places.len()
        ));
        if verbose {
            for (from, to) in &places {
                output.line(format_args!("{from}: now at {to}"));
            }
        }
    }
    let observations: std::collections::BTreeMap<String, Option<State>> =
        journal::read_json_optional(&home.join("undo-posts.json"))?.unwrap_or_default();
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
        for name in [&e.path, &e.path2] {
            if name.is_empty() {
                continue;
            }
            let p = journal::path(name)?;
            let current = current_secure(root.as_raw_fd(), &p);
            if matches!(current, Ok(None))
                && e.op != "create"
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
                            same_post(expected.as_ref(), current.as_ref())
                                || (expected.as_ref().is_some_and(State::directory)
                                    && observations.get(name) == Some(&current))
                        };
                        if !matches {
                            conflicts.push(name.clone());
                        }
                    } else if r.status == "incomplete" {
                        posts.insert(name.clone(), current);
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
    // A path undo must make again under a folder that is gone or is now a
    // file, unless this command brings that folder back: a conflict. --force
    // moves a blocking file aside and makes the folders (`make_parents`).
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
        bail!("{}", conflict_message(id, &conflicts, &backup_path));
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
    let mut changed_preimages = BTreeSet::new();
    for e in r.effects.iter().filter(|_| !resuming) {
        if r.outcomes.get(&e.seq) == Some(&false) {
            continue;
        }
        if !e.quarantine.is_empty() && e.op != "expired" {
            match kept::now(&qpath, e, &r.effects)? {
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
    if dry_run {
        output.line(format_args!("would undo command {id} (dry run)"));
        if !conflicts.is_empty() {
            output.line(format_args!(
                "{}",
                conflict_message(id, &conflicts, &backup_path)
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
        for name in &git_indexes {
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
        {
            summary.record(e);
            if verbose && !matches!(e.op.as_str(), "blocked" | "not protected" | "expired") {
                output.line(format_args!("would undo {} {}", e.op, e.path));
            }
        }
        summary.print(&mut output, true, verbose, started);
        output.line(format_args!(
            "would keep displaced versions in {} (see recovery.log after undo)",
            journal::display(&backup_path)
        ));
        return Ok(0);
    }
    output.line(format_args!("undoing command {id}"));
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
    let relevant_origin = |origin: &State| {
        r.effects
            .iter()
            .filter(|effect| matches!(effect.op.as_str(), "modify" | "size"))
            .filter_map(|effect| effect.note.before.as_ref())
            .any(|before| {
                before.dev == origin.dev
                    && before.ino == origin.ino
                    && (!before.incarnation.available()
                        || !origin.incarnation.available()
                        || before.same_inode(origin))
            })
    };
    let mut recovery = if let Some(recovery) = resumed {
        recovery
    } else {
        let named: BTreeSet<_> = r
            .effects
            .iter()
            .flat_map(|effect| [&effect.path, &effect.path2])
            .filter(|name| !name.is_empty())
            .collect();
        for (name, (origin, actual)) in &alias_posts {
            let path = journal::path(name)?;
            if !relevant_origin(origin)
                || named
                    .iter()
                    .any(|name| journal::path(name).is_ok_and(|named| path.starts_with(named)))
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
                    || r.effects
                        .iter()
                        .filter_map(|effect| effect.note.before.as_ref())
                        .any(|before| {
                            before.dev == origin.dev
                                && before.ino == origin.ino
                                && !before.incarnation.available()
                        }))
            {
                // A later recorded command moved or removed the name: the
                // entry is out of date, not a change Saqta can't explain.
                if alias_times
                    .get(name)
                    .is_some_and(|&since| moved_by_a_later_command(home, &path, since))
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
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700).recursive(automatic && resume);
        builder.create(&backup_path)?;
        let mut origins = Names::default();
        for (name, (origin, actual)) in &alias_posts {
            let path = journal::path(name)?;
            if (!path.starts_with(home)
                || data_handles
                    .get(name)
                    .is_some_and(|handle| handle.same_inode(actual)))
                && origin.incarnation.available()
                && actual.incarnation.available()
                && relevant_origin(origin)
                && current_secure(root.as_raw_fd(), &path)
                    .ok()
                    .flatten()
                    .as_ref()
                    == Some(actual)
            {
                origins.insert(path, (origin.clone(), actual.clone()));
            }
        }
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
            ..Recovery::default()
        }
    };
    let log = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(backup_path.join("recovery.log"))?;
    let mut undo = Undo {
        home: home.to_owned(),
        data_handles,
        root,
        qfd: Rc::new(q),
        backup_fd: Rc::new(sys::open_at(
            libc::AT_FDCWD,
            &cstr(backup_path.as_os_str())?,
            libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW,
            0,
        )?),
        absent: if resuming {
            HashSet::new()
        } else {
            posts
                .iter()
                .filter(|(name, state)| state.is_none() && !recovery.conflicts.contains(*name))
                .map(|(name, _)| journal::path(name))
                .collect::<io::Result<_>>()?
        },
        checkpoints: checkpoints::Checkpoints::open(&backup_path, &mut recovery)?,
        log,
        recovery,
        backup_path: backup_path.clone(),
        qpath,
        alias_keys,
        aliases: first_places(&r.effects),
        known: None,
        folders,
        checked: None,
        output,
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
    if !resuming {
        journal::synced_json_write(
            &folder.join("undo-in-progress"),
            &journal::display(&backup_path),
        )?;
    }
    // Reuse the same input map after interruption, even if publishing the final
    // home observations succeeded before undo was marked complete.
    let observed_before = backup_path.join("directory-observations.json");
    let observations = if observed_before.exists() {
        journal::read_json(&observed_before)?
    } else {
        journal::synced_json_write(&observed_before, &observations)?;
        observations
    };
    let alias_before = backup_path.join("alias-observations.json");
    let times_before = backup_path.join("alias-times.json");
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
        let restored = restored_origins(&r)?;
        undo.save_directory_observations(home, &r, &restored, observations)?;
        let (alias_posts, alias_times) = reverse_alias_names(&r, alias_posts, &alias_times)?;
        undo.save_alias_observations(home, restored, alias_posts, alias_times)?;
        if let Some(path) = seal {
            crate::hold::seal_posts(undo.root.as_raw_fd(), &r.effects, path)?;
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
        fs::remove_file(folder.join("undo-in-progress"))?;
        Ok(())
    });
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
