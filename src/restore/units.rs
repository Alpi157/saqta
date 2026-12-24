//! Units of a plan, what a restore expects at the project paths a plan
//! names, and planning the rest of an effect again when a person changed
//! one of those paths before its unit started (decision 0052).
use super::*;

/// One unit of a plan: from one read of a project entry (a move or an
/// exchange whose input is a project path, or the plan's first action) to
/// the next. The rest of a unit reads only the store, and writes the
/// project only by publishing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Unit {
    /// Index of the unit's first action in `pending`.
    pub(super) start: usize,
    /// The name a modify or size effect puts back in this unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) repair: Option<String>,
    /// What planning the unit changed in the bookkeeping, in order, each
    /// with the value before. Undone newest first, they restore it exactly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) book: Vec<Book>,
}

/// One change planning made to the bookkeeping.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) enum Book {
    /// A name taken out of `conflicts`.
    Conflict(String),
    /// A name taken out of `git_indexes`.
    GitIndex(String),
    /// A `data_handles` entry set, with its value before.
    Handle(String, Option<State>),
    /// A `repaired_aliases` entry set, with its value before.
    Repaired(String, Option<(State, State)>),
    /// An `alias_parents` entry set, with its value before.
    Parent(String, Option<State>),
}

/// Planning changes the bookkeeping only through these, so each change is
/// recorded in the unit being planned.
impl Recovery {
    /// Start a unit at the next action. A unit with no action yet is kept,
    /// so a block that changes bookkeeping and then moves an entry aside
    /// stays one unit.
    pub(super) fn begin_unit(&mut self, repair: Option<String>) {
        let start = self.pending.len();
        if self.units.last().is_some_and(|unit| unit.start == start) {
            if repair.is_some()
                && let Some(unit) = self.units.change(self.units.len() - 1)
            {
                unit.repair = repair;
            }
            return;
        }
        self.units.push(Unit {
            start,
            repair,
            book: Vec::new(),
        });
    }
    fn book(&mut self, entry: Book) {
        if self.units.is_empty() {
            self.begin_unit(None);
        }
        if let Some(unit) = self.units.change(self.units.len() - 1) {
            unit.book.push(entry);
        }
    }
    pub(super) fn take_conflict(&mut self, name: &str) -> bool {
        let taken = self.conflicts.remove(name);
        if taken {
            self.book(Book::Conflict(name.to_owned()));
        }
        taken
    }
    pub(super) fn take_git_index(&mut self, name: &str) -> bool {
        let taken = self.git_indexes.remove(name);
        if taken {
            self.book(Book::GitIndex(name.to_owned()));
        }
        taken
    }
    pub(super) fn set_handle(&mut self, name: impl Into<PathBuf>, state: State) {
        let name = name.into();
        let text = journal::display(&name);
        let old = self.data_handles.insert(name, state);
        self.book(Book::Handle(text, old));
    }
    pub(super) fn set_repaired(&mut self, name: impl Into<PathBuf>, value: (State, State)) {
        let name = name.into();
        let text = journal::display(&name);
        let old = self.repaired_aliases.insert(name, value);
        self.book(Book::Repaired(text, old));
    }
    pub(super) fn set_parent(&mut self, name: impl Into<PathBuf>, state: State) {
        let name = name.into();
        let text = journal::display(&name);
        let old = self.alias_parents.insert(name, state);
        self.book(Book::Parent(text, old));
    }
    /// Give up the plan of an effect that never started: a hold took the
    /// effect out of its plan (decision 0068).
    pub(super) fn give_up_unstarted(&mut self) -> io::Result<()> {
        self.revert_units(0)?;
        self.pending.clear();
        self.finished.clear();
        self.expected.clear();
        self.before = None;
        self.noted = false;
        Ok(())
    }
    /// Drop the units that start at or after `cursor`, and undo what
    /// planning them changed, newest change first.
    pub(super) fn revert_units(&mut self, cursor: usize) -> io::Result<()> {
        fn put<T: names::About>(map: &mut Names<T>, name: &str, old: Option<T>) -> io::Result<()> {
            let name = journal::path(name)?;
            match old {
                Some(value) => map.insert(name, value),
                None => map.remove(&name),
            };
            Ok(())
        }
        let split = self
            .units
            .iter()
            .position(|u| u.start >= cursor)
            .unwrap_or(self.units.len());
        for unit in self.units.split_off(split).into_iter().rev() {
            for entry in unit.book.into_iter().rev() {
                match entry {
                    Book::Conflict(name) => {
                        self.conflicts.insert(name);
                    }
                    Book::GitIndex(name) => {
                        self.git_indexes.insert(name);
                    }
                    Book::Handle(name, old) => put(&mut self.data_handles, &name, old)?,
                    Book::Repaired(name, old) => put(&mut self.repaired_aliases, &name, old)?,
                    Book::Parent(name, old) => put(&mut self.alias_parents, &name, old)?,
                }
            }
        }
        Ok(())
    }
}

/// A unit start whose project paths are no longer what the plan expects.
#[derive(Debug)]
struct Stale {
    paths: Vec<String>,
    message: String,
}
impl std::fmt::Display for Stale {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Stale {}

/// The changed paths, when `e` stopped a unit before it started.
pub(super) fn stale_paths(e: &io::Error) -> Option<Vec<String>> {
    e.get_ref()?
        .downcast_ref::<Stale>()
        .map(|stale| stale.paths.clone())
}

/// The same entry: device, inode and identity.
fn same_entry(a: &State, b: &State) -> bool {
    a.dev == b.dev && a.ino == b.ino && a.incarnation == b.incarnation
}

/// Whether `now` is what the plan expects. A file or link must be the same
/// entry with the same mode, size and mtime, so a save in place counts as
/// a change. A folder's mtime changes as the restore fills it, so a folder
/// only has to be the same folder.
pub(super) fn unchanged(expected: Option<&State>, now: Option<&State>) -> bool {
    match (expected, now) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            same_entry(a, b)
                && a.mode & libc::S_IFMT == b.mode & libc::S_IFMT
                && (a.directory()
                    || (a.mode == b.mode
                        && a.size == b.size
                        && a.mtime == b.mtime
                        && a.mtime_ns == b.mtime_ns))
        }
        _ => false,
    }
}

/// The names an action reads or writes.
pub(super) fn named(action: &Action) -> Vec<&String> {
    match action {
        Action::Move { from, to } | Action::Copy { from, to } | Action::Write { from, to, .. } => {
            vec![from, to]
        }
        Action::Directory { path, .. } => vec![path],
        Action::Exchange { a, b, .. } => vec![a, b],
    }
}

/// A path outside Saqta's home: where people work.
fn in_project(home: &Path, name: &str) -> bool {
    !name.is_empty() && journal::path(name).is_ok_and(|p| !p.starts_with(home))
}

/// Whether a unit starts at action `at`. A checkpoint from before units
/// were recorded has none: it replays as it always did.
pub(super) fn unit_start(recovery: &Recovery, at: usize) -> bool {
    at < recovery.pending.len() && recovery.units.iter().any(|u| u.start == at)
}

/// The project paths `pending[from..]` names whose state is not what the
/// plan expects, leaving out `skip`. A state that can't be read counts as
/// changed.
fn changed_paths(
    root: i32,
    home: &Path,
    recovery: &Recovery,
    from: usize,
    skip: &BTreeSet<String>,
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut changed = Vec::new();
    for name in recovery.pending.iter().skip(from).flat_map(named) {
        if skip.contains(name) || !in_project(home, name) || !seen.insert(name) {
            continue;
        }
        let Some(expected) = recovery.expected.named(name) else {
            continue;
        };
        let same = journal::path(name)
            .and_then(|p| current_secure(root, &p))
            .is_ok_and(|now| unchanged(expected.as_ref(), now.as_ref()));
        if !same {
            changed.push(name.clone());
        }
    }
    changed
}

/// For a resume: whether the unit at the cursor provably never started
/// (decision 0052). A unit that may have started, or a cursor inside a
/// unit, replays.
fn unstarted(root: i32, home: &Path, backup: &Path, recovery: &Recovery) -> bool {
    let at = recovery.cursor;
    if recovery.completed_through == Some(recovery.effect) || !unit_start(recovery, at) {
        return false;
    }
    // A finished cross-device copy stands for the entry: the step goes on
    // from it. An unfinished one of a project entry changed nothing yet.
    let reads_project =
        matches!(&recovery.pending[at], Action::Move { from, .. } if in_project(home, from));
    match copying(backup, recovery) {
        Ok(Copying::No) => {}
        Ok(Copying::Begun) if reads_project => {}
        _ => return false,
    }
    let state = |name: &str| {
        journal::path(name)
            .ok()
            .and_then(|p| current_secure(root, &p).ok())
            .flatten()
    };
    match &recovery.pending[at] {
        Action::Move { from, to } => {
            let Some(before) = &recovery.before else {
                return true;
            };
            if !in_project(home, to) {
                // Into the store: to a fresh name only this move makes.
                state(to).is_none()
            } else if !in_project(home, from) {
                // Out of the store, which no person changes.
                state(from).is_some_and(|s| same_entry(&s, before))
            } else {
                // Within the project: it ran if the destination has the
                // entry. When neither name has it, nothing this step would
                // move is left, and planning again loses nothing.
                !state(to).is_some_and(|s| same_entry(&s, before))
            }
        }
        // No marker: a copy into the project never began.
        Action::Copy { from, to } => {
            let kept = journal::path(from).and_then(|from| Ok((from, journal::path(to)?)));
            !kept.is_ok_and(|(from, to)| kept_copy(home, &from, &to)) || state(to).is_none()
        }
        Action::Exchange {
            a,
            b,
            first,
            second,
        } => {
            // Its identities are checkpointed just before the swap. Either
            // side swapped means it ran.
            recovery.before.is_none()
                || !(state(a).is_some_and(|s| same_entry(&s, second))
                    || state(b).is_some_and(|s| same_entry(&s, first)))
        }
        // Making a folder is idempotent, and it moves aside what is in the
        // way the way publishing does: replay it. A Write never starts a
        // unit.
        Action::Directory { .. } | Action::Write { .. } => false,
    }
}

/// Whether a copy stays in the store, so that it has no marker.
pub(super) fn kept_copy(home: &Path, from: &Path, to: &Path) -> bool {
    from.starts_with(home) && to.starts_with(home)
}

/// What a resume found at the paths its plan names.
pub(super) struct ResumeCheck {
    /// The unit at the cursor never started: `--force` plans it again.
    pub(super) unstarted: bool,
    /// The project paths that changed since the plan expected them.
    pub(super) changed: Vec<String>,
}

/// Compare every project path the rest of the plan names with what the
/// plan expects. When the action at the cursor may have run, the paths it
/// changed are left out: a crash may have kept its checkpoint from
/// recording what it did. Those are the paths it names, and for a Write
/// every name of the inode it writes. Replaying the action deals with
/// them, and the executor compares them again at the next unit start.
pub(super) fn resume_check(
    root: i32,
    home: &Path,
    backup: &Path,
    recovery: &Recovery,
) -> ResumeCheck {
    let unstarted = unstarted(root, home, backup, recovery);
    let at = recovery.cursor;
    if recovery.completed_through == Some(recovery.effect) || at >= recovery.pending.len() {
        return ResumeCheck {
            unstarted,
            changed: Vec::new(),
        };
    }
    let mut skip = BTreeSet::new();
    if !unstarted {
        let action = &recovery.pending[at];
        skip.extend(named(action).into_iter().cloned());
        if let Action::Write { to, .. } = action
            && let Some(written) = journal::path(to)
                .ok()
                .and_then(|p| current_secure(root, &p).ok())
                .flatten()
        {
            skip.extend(
                recovery
                    .expected
                    .of(names::inode(&written))
                    .filter(|(_, s)| s.as_ref().is_some_and(|s| same_entry(s, &written)))
                    .map(|(name, _)| journal::display(name)),
            );
        }
    }
    ResumeCheck {
        unstarted,
        changed: changed_paths(root, home, recovery, at, &skip),
    }
}

/// The refusal over changed paths. It names the command that finishes the
/// restore and keeps every version.
pub(super) fn changed_message(id: u64, automatic: bool, paths: &[String], backup: &Path) -> String {
    let mut list = paths
        .iter()
        .take(10)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    if paths.len() > 10 {
        list.push_str(&format!("\n+{} more", paths.len() - 10));
    }
    let when = if automatic {
        format!("after the automatic restore of command {id} started")
    } else {
        format!("after the undo of command {id} planned to restore them")
    };
    format!(
        "paths changed {when}; kept both versions:\n{list}\nRun `{}` to finish it. Every newer version is moved to {} first, so nothing is lost.",
        undo_command(id, true, true),
        journal::display(backup)
    )
}

/// Notes of paths a restore left as they are, in its recovery folder. An
/// automatic restore prints nothing, so `saqta undo N --resume` prints them.
const NOTES: &str = "notes.log";

/// The notes an automatic restore wrote in `backup`, each once.
pub(super) fn notes(backup: &Path) -> Vec<String> {
    let text = fs::read_to_string(backup.join(NOTES)).unwrap_or_default();
    let mut seen = HashSet::new();
    text.lines()
        .filter(|line| seen.insert(*line))
        .map(str::to_owned)
        .collect()
}

/// The largest serial that `recovery.log` or a file in `backup` names. A
/// crash while planning leaves lines no checkpoint counted, and a power cut
/// can take the last lines and leave the files (decision 0071).
pub(super) fn used_serial(backup: &Path) -> io::Result<u64> {
    let number = |name: &[u8]| std::str::from_utf8(name).ok()?.parse::<u64>().ok();
    let mut serials: Vec<u64> = Vec::new();
    for entry in fs::read_dir(backup)? {
        let name = entry?.file_name();
        let name = name.as_bytes();
        let name = name.strip_prefix(b"inode-").unwrap_or(name);
        serials.extend(number(name.strip_suffix(b"-post").unwrap_or(name)));
    }
    match fs::read(backup.join("recovery.log")) {
        Ok(bytes) => serials.extend(
            bytes
                .split(|&b| b == b'\n')
                .filter_map(|line| number(line.split(|&b| b == b'\t').next()?)),
        ),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(serials.into_iter().max().unwrap_or(0))
}

impl Undo {
    fn project(&self, name: &str) -> bool {
        in_project(&self.home, name)
    }
    /// The entry a move should find at its source: what the plan expects
    /// at a project path, the entry itself in the store.
    pub(super) fn input_state(&self, from: &str) -> io::Result<Option<State>> {
        if self.project(from)
            && let Some(expected) = self.recovery.expected.named(from)
        {
            return Ok(expected.clone());
        }
        self.state(&journal::path(from)?)
    }
    /// After `action` ran: what the plan now expects at the project paths
    /// it names. A Write changed its inode under every name, so every name
    /// of that inode changes with it.
    pub(super) fn expect_after(&mut self, action: &Action) -> io::Result<()> {
        if let Action::Write { to, .. } = action
            && let Some(written) = self.state(&journal::path(to)?)?
        {
            let names: Vec<_> = self
                .recovery
                .expected
                .of(names::inode(&written))
                .filter(|(_, s)| s.as_ref().is_some_and(|s| same_entry(s, &written)))
                .map(|(name, _)| name.clone())
                .collect();
            for name in names {
                self.recovery.expected.insert(name, Some(written.clone()));
            }
        }
        for name in named(action) {
            if self.project(name) && self.recovery.expected.named(name).is_some() {
                let path = journal::path(name)?;
                let now = self.state(&path)?;
                self.recovery.expected.insert(path, now);
            }
        }
        Ok(())
    }
    /// The identity check before an exchange: each side must still be what
    /// the plan expects.
    pub(super) fn exchange_input(&self, name: &str) -> io::Result<State> {
        let now = self.state(&journal::path(name)?)?;
        let expected = self.recovery.expected.named(name);
        match now {
            Some(now) if expected.is_none_or(|e| unchanged(e.as_ref(), Some(&now))) => Ok(now),
            _ => Err(self.stale(vec![name.to_owned()])),
        }
    }
    /// Plan effect `e` from the disk now, after the actions already in
    /// `pending`; record what it expects at each project path it names;
    /// checkpoint it.
    pub(super) fn plan_from(&mut self, e: &Effect) -> io::Result<()> {
        let start = self.recovery.pending.len();
        self.recovery.expected.clear();
        self.recovery.noted = false;
        self.recovery.begin_unit(None);
        self.plan(e)?;
        let mut names: Vec<String> = self.recovery.pending[start..]
            .iter()
            .flat_map(named)
            .filter(|name| self.project(name))
            .cloned()
            .collect();
        names.sort();
        names.dedup();
        for name in names {
            let path = journal::path(&name)?;
            let state = if self.absent.contains(&path) {
                None
            } else {
                self.state(&path)?
            };
            self.recovery.expected.insert(path, state);
        }
        self.recovery.before = match self.recovery.pending.get(start) {
            Some(Action::Move { from, .. }) => self.input_state(from)?,
            _ => None,
        };
        // Just compared with the disk: the executor need not check again.
        self.checked = Some(start);
        // Fault injection: a crash after planning logged its displaced
        // versions and before its checkpoint.
        #[cfg(debug_assertions)]
        abort_at("SAQTA_TEST_ABORT_PLANNING", self.recovery.steps);
        self.save_state()?;
        // Fault injection: a crash right after the plan's checkpoint.
        #[cfg(debug_assertions)]
        abort_at("SAQTA_TEST_ABORT_PLANNED", self.recovery.steps);
        Ok(())
    }
    /// Plan the rest of effect `e` again from the disk now. The unit at the
    /// cursor never started, and `changed` names the paths a person changed
    /// since the plan expected them. The units already done stay done, and
    /// the bookkeeping returns to what it was before the rest was planned.
    /// The changed paths then count as conflicts, as in a fresh
    /// `undo --force` (decision 0052).
    pub(super) fn replan(&mut self, e: &Effect, changed: &[String]) -> io::Result<()> {
        self.retire_copy()?;
        let cursor = self.recovery.cursor;
        let done: Vec<String> = self
            .recovery
            .units
            .iter()
            .filter(|u| u.start < cursor)
            .filter_map(|u| u.repair.clone())
            .collect();
        for name in done {
            self.recovery.finished.insert(name);
        }
        self.recovery.revert_units(cursor)?;
        // Only a path some effect names can be a conflict: those are the
        // only ones planning looks up.
        for name in changed {
            self.changed(&journal::path(name)?);
            if !self.aliases.places.contains_key(name) {
                continue;
            }
            self.recovery.conflicts.insert(name.clone());
            if !self.automatic && journal::path(name).is_ok_and(|p| is_git_index(&p)) {
                self.recovery.git_indexes.insert(name.clone());
            }
        }
        self.recovery.pending.split_off(cursor);
        self.recovery.before = None;
        // Absences proved earlier may no longer hold.
        self.absent.clear();
        self.plan_from(e)
    }
    /// At a unit start not compared yet: refuse when a path the rest of
    /// the plan names changed, leaving the unit unstarted.
    pub(super) fn check_unit_start(&mut self) -> io::Result<()> {
        let at = self.recovery.cursor;
        if self.checked == Some(at) || !unit_start(&self.recovery, at) {
            return Ok(());
        }
        self.checked = Some(at);
        let paths = changed_paths(
            self.root.as_raw_fd(),
            &self.home,
            &self.recovery,
            at,
            &BTreeSet::new(),
        );
        if paths.is_empty() {
            return Ok(());
        }
        Err(self.stale(paths))
    }
    /// The refusal of a unit start over changed `paths`.
    pub(super) fn stale(&self, paths: Vec<String>) -> io::Error {
        io::Error::other(Stale {
            message: changed_message(self.id, self.automatic, &paths, &self.backup_path),
            paths,
        })
    }
    /// The refusal of a publication at `path`, where something newer is
    /// now. Nothing was moved.
    pub(super) fn occupied_refusal(&self, path: String, message: String) -> io::Error {
        io::Error::other(Stale {
            message,
            paths: vec![path],
        })
    }
    /// A path this effect leaves as it is: say so, and keep the effect out
    /// of the summary. An automatic restore keeps the note for
    /// `saqta undo N --resume`.
    pub(super) fn note(&mut self, text: String) -> io::Result<()> {
        self.recovery.noted = true;
        self.output.line(format_args!("{text}"));
        if self.automatic {
            let log = match &mut self.notes {
                Some(log) => log,
                none => none.insert(
                    OpenOptions::new()
                        .create(true)
                        .append(true)
                        .mode(0o600)
                        .open(self.backup_path.join(NOTES))?,
                ),
            };
            writeln!(log, "{text}")?;
        }
        Ok(())
    }
    /// Fault injection: a person replaces a path while the restore runs,
    /// just before the step after `SAQTA_TEST_EDIT_BEFORE` steps.
    #[cfg(debug_assertions)]
    pub(super) fn race_edit(&self) {
        let due = std::env::var("SAQTA_TEST_EDIT_BEFORE")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            == Some(self.recovery.steps);
        if let (true, Some(path)) = (due, std::env::var_os("SAQTA_TEST_EDIT_PATH")) {
            let path = PathBuf::from(path);
            let temp = path.with_file_name(".saqta-test-edit");
            if fs::write(&temp, b"race\n").is_ok() {
                let _ = fs::rename(&temp, &path);
            }
        }
    }
}

/// Fault injection: exit as a crash would, when `var` names `steps`.
#[cfg(debug_assertions)]
pub(super) fn abort_at(var: &str, steps: u64) {
    if std::env::var(var).ok().and_then(|s| s.parse::<u64>().ok()) == Some(steps) {
        sys::exit(86);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn a_number_that_a_line_or_a_file_has_is_used() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/saqta-tests")
            .join(format!("serials-{}-{}", sys::pid(), journal::now()));
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(used_serial(&dir).unwrap(), 0);
        for (name, serial) in [
            ("state.json", 0),
            ("size-90", 0),
            ("3", 3),
            ("inode-5", 5),
            ("7-post", 7),
        ] {
            fs::write(dir.join(name), "").unwrap();
            assert_eq!(used_serial(&dir).unwrap(), serial, "{name}");
        }
        fs::write(dir.join("recovery.log"), "6\t/a\t{}\n12\t/b").unwrap();
        assert_eq!(used_serial(&dir).unwrap(), 12);
        fs::remove_dir_all(&dir).unwrap();
    }

    fn state(n: u64) -> State {
        State {
            mode: libc::S_IFREG | 0o644,
            dev: 1,
            ino: n,
            size: 0,
            mtime: 0,
            mtime_ns: 0,
            incarnation: sys::Incarnation::default(),
        }
    }

    /// One change planning can make, on a few names.
    #[derive(Clone, Debug)]
    enum Change {
        Unit,
        Conflict(u8),
        GitIndex(u8),
        Handle(u8, u64),
        Repaired(u8, u64),
        Parent(u8, u64),
        Action,
    }
    fn change() -> impl Strategy<Value = Change> {
        prop_oneof![
            Just(Change::Unit),
            (0u8..4).prop_map(Change::Conflict),
            (0u8..4).prop_map(Change::GitIndex),
            (0u8..4, 0u64..4).prop_map(|(n, s)| Change::Handle(n, s)),
            (0u8..4, 0u64..4).prop_map(|(n, s)| Change::Repaired(n, s)),
            (0u8..4, 0u64..4).prop_map(|(n, s)| Change::Parent(n, s)),
            Just(Change::Action),
        ]
    }
    fn name(n: u8) -> String {
        format!("/p/{n}")
    }
    fn apply(r: &mut Recovery, c: &Change) {
        match c {
            Change::Unit => r.begin_unit(None),
            Change::Conflict(n) => {
                r.take_conflict(&name(*n));
            }
            Change::GitIndex(n) => {
                r.take_git_index(&name(*n));
            }
            Change::Handle(n, s) => r.set_handle(name(*n), state(*s)),
            Change::Repaired(n, s) => r.set_repaired(name(*n), (state(*s), state(*s + 1))),
            Change::Parent(n, s) => r.set_parent(name(*n), state(*s)),
            Change::Action => r.pending.push(Action::Directory {
                path: String::new(),
                before: state(0),
            }),
        }
    }
    fn bookkeeping(r: &Recovery) -> String {
        serde_json::to_string(&(
            r.conflicts.iter().collect::<BTreeSet<_>>(),
            r.git_indexes.iter().collect::<BTreeSet<_>>(),
            &r.data_handles,
            &r.repaired_aliases,
            &r.alias_parents,
        ))
        .unwrap()
    }

    proptest! {
        /// Reverting the units from any unit start gives back exactly the
        /// bookkeeping from just before that unit was planned.
        #[test]
        fn reverting_units_restores_the_bookkeeping_before_them(
            earlier in proptest::collection::vec(change(), 0..12),
            changes in proptest::collection::vec(change(), 0..40),
            pick in any::<usize>(),
        ) {
            let mut r = Recovery::default();
            // Bookkeeping from earlier effects, outside any unit.
            for n in 0..4 {
                r.conflicts.insert(name(n));
                r.git_indexes.insert(name(n));
            }
            for c in &earlier {
                apply(&mut r, c);
            }
            r.units.clear();
            r.pending.clear();
            // Each unit start, with the bookkeeping just before the unit.
            let mut starts = vec![(0usize, bookkeeping(&r))];
            r.begin_unit(None);
            for c in &changes {
                if matches!(c, Change::Unit)
                    && r.units.last().is_some_and(|u| u.start < r.pending.len())
                {
                    starts.push((r.pending.len(), bookkeeping(&r)));
                }
                apply(&mut r, c);
            }
            let (cursor, expected) = &starts[pick % starts.len()];
            r.revert_units(*cursor).unwrap();
            prop_assert_eq!(&bookkeeping(&r), expected);
            prop_assert!(r.units.iter().all(|u| u.start < *cursor));
        }
    }

    #[test]
    fn a_save_in_place_and_a_new_entry_are_changes_a_filling_folder_is_not() {
        let file = state(1);
        let mut saved = file.clone();
        saved.mtime_ns = 1;
        let mut replaced = file.clone();
        replaced.ino = 2;
        assert!(unchanged(Some(&file), Some(&file)));
        assert!(!unchanged(Some(&file), Some(&saved)));
        assert!(!unchanged(Some(&file), Some(&replaced)));
        assert!(!unchanged(Some(&file), None));
        assert!(!unchanged(None, Some(&file)));
        assert!(unchanged(None, None));
        let mut folder = state(3);
        folder.mode = libc::S_IFDIR | 0o755;
        let mut filled = folder.clone();
        filled.mtime = 9;
        filled.size = 4096;
        assert!(unchanged(Some(&folder), Some(&filled)));
        let mut other = folder.clone();
        other.ino = 4;
        assert!(!unchanged(Some(&folder), Some(&other)));
    }
}
