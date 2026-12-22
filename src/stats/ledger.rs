//! Counts that outlive the commands they describe (decision 0056).
//!
//! A command's own folder is the record of what happened to it, so nothing is
//! counted while it runs. Before gc deletes that folder it writes the
//! command's counts to `stats.json` in one atomic step, under `leaving`. Once
//! the folder is gone they move to `gone`, again in one step. So a crash
//! anywhere leaves each command in its folder, in `leaving`, or in both, and
//! `Command::join` makes both one.
//!
//! gc comes first: a command whose counts can't be read or saved is deleted
//! all the same, and `uncounted` says how many went that way.
use crate::{
    hold,
    journal::{self, Meta},
    rules::Rule,
    sys,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, BufRead, BufReader, Write},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::Path,
    time::Duration,
};

const FILE: &str = "stats.json";
const LOCK: &str = "stats.lock";
/// In a command's folder: how the undo that finished, or is under way, ran.
const HOW: &str = "undo-how.json";

/// Who ran a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    ClaudeShell,
    ClaudeFileEdit,
    Person,
    Codex,
    Other,
}

/// How a hold stands. The order is time: a hold only moves up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldState {
    Open,
    /// Closed because the command was undone (decision 0058).
    Undone,
    Dismissed,
    Released,
}

/// How a finished undo ran.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Undo {
    pub force: bool,
    pub resumed: bool,
}

/// Everything stats counts about one command. No path, no command text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    /// The local day it started, such as 2026-12-21.
    day: String,
    kind: Kind,
    /// None before 0.1.0-alpha.1.
    version: Option<String>,
    hold: Option<(Rule, HoldState)>,
    undo: Option<Undo>,
    not_protected: bool,
    own_error: bool,
}

impl Command {
    /// Read `cmd/ID`. None when its `meta` isn't there: no command ran, or gc
    /// is deleting the folder.
    pub fn read(home: &Path, id: u64) -> Result<Option<Self>> {
        let folder = home.join("cmd").join(id.to_string());
        let meta: Meta = match journal::read_json(&folder.join("meta")) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let exists = |name: &str| folder.join(name).exists();
        Ok(Some(Self {
            day: day(meta.start_ns)?,
            kind: kind(&folder, &meta),
            version: meta.saqta_version,
            hold: hold::rule_for(home, id)?.map(|rule| (rule, hold_state(home, id))),
            undo: exists("undone").then(|| how(&folder)),
            not_protected: not_protected(&folder)?,
            // Decision 0050: a hole in the effect log, a warning, a rule that
            // couldn't be checked, or an automatic restore that failed.
            own_error: ["error", "warnings", "rules-error", "restore-failed"]
                .into_iter()
                .any(exists),
        }))
    }

    /// The same command, seen twice while gc deletes it. What is counted only
    /// ever grows and a deletion only takes away, so the larger is right.
    fn join(self, other: Self) -> Self {
        Self {
            hold: self.hold.max(other.hold),
            undo: self.undo.max(other.undo),
            not_protected: self.not_protected || other.not_protected,
            own_error: self.own_error || other.own_error,
            ..self
        }
    }
}

fn day(ns: u64) -> io::Result<String> {
    let mut time = sys::local_time(ns)?;
    time.truncate("2026-12-21".len());
    Ok(time)
}

fn kind(folder: &Path, meta: &Meta) -> Kind {
    let exists = |name: &str| folder.join(name).exists();
    match meta.origin.as_deref() {
        // A file edit has no process of its own. One that couldn't be opened
        // has no call file either.
        Some("claude") if exists("claude-call.json") || (exists("error") && !exists("child")) => {
            Kind::ClaudeFileEdit
        }
        Some("claude") => Kind::ClaudeShell,
        Some("person") => Kind::Person,
        // Only Codex's hooks give a command a session and no origin.
        None if meta.session.is_some() => Kind::Codex,
        _ => Kind::Other,
    }
}

fn hold_state(home: &Path, id: u64) -> HoldState {
    let folder = hold::directory(home, id);
    if folder.join("released").exists() {
        HoldState::Released
    } else if folder.join("dismissed").exists() {
        HoldState::Dismissed
    } else if hold::closed_by_undo(home, id) {
        HoldState::Undone
    } else {
        HoldState::Open
    }
}

/// Whether `saqta show` has a "not protected" entry for the command: one whose
/// call didn't fail. Only complete lines of the log count.
fn not_protected(folder: &Path) -> io::Result<bool> {
    let lines = |name: &str| -> io::Result<Vec<Vec<u8>>> {
        let file = match File::open(folder.join(name)) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut reader = BufReader::new(file);
        let (mut found, mut line) = (Vec::new(), Vec::new());
        while reader.read_until(b'\n', &mut line)? > 0 {
            let fields: Vec<_> = line.split(|b| *b == b'\t').collect();
            let wanted = match name {
                "effects.log" => fields.get(3) == Some(&&b"not protected"[..]),
                _ => fields.get(1) == Some(&&b"0\n"[..]),
            };
            if wanted && line.ends_with(b"\n") {
                found.push(fields[0].to_vec());
            }
            line.clear();
        }
        Ok(found)
    };
    let entries = lines("effects.log")?;
    if entries.is_empty() {
        return Ok(false);
    }
    let failed = lines("outcomes.log")?;
    Ok(entries.iter().any(|seq| !failed.contains(seq)))
}

fn how(folder: &Path) -> Undo {
    journal::read_json_optional(&folder.join(HOW))
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Before an undo of the command in `folder` starts or goes on: note how it
/// runs. It counts only once `undone` exists. Undo matters more than its
/// count, so a failure here is no reason to stop.
pub fn note_undo(folder: &Path, force: bool, resuming: bool) {
    let mut how = if resuming {
        how(folder)
    } else {
        Undo::default()
    };
    how.force |= force;
    how.resumed |= resuming;
    let _ = journal::synced_json_write(&folder.join(HOW), &how);
}

/// Counts added up. Its size depends on the days, the versions and the rules
/// seen, never on the number of commands.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Totals {
    pub commands: u64,
    pub kinds: BTreeMap<Kind, u64>,
    pub versions: BTreeMap<String, u64>,
    pub days: BTreeSet<String>,
    pub holds: BTreeMap<Rule, BTreeMap<HoldState, u64>>,
    pub undone: u64,
    pub undone_with_force: u64,
    pub undone_resumed: u64,
    pub not_protected: u64,
    pub own_errors: u64,
}

impl Totals {
    fn add(&mut self, c: &Command) {
        self.commands += 1;
        *self.kinds.entry(c.kind).or_default() += 1;
        if let Some(version) = &c.version {
            *self.versions.entry(version.clone()).or_default() += 1;
        }
        self.days.insert(c.day.clone());
        if let Some((rule, state)) = c.hold {
            *self
                .holds
                .entry(rule)
                .or_default()
                .entry(state)
                .or_default() += 1;
        }
        if let Some(undo) = c.undo {
            self.undone += 1;
            self.undone_with_force += u64::from(undo.force);
            self.undone_resumed += u64::from(undo.resumed);
        }
        self.not_protected += u64::from(c.not_protected);
        self.own_errors += u64::from(c.own_error);
    }
}

/// Commands gc is about to delete, by id. None: its counts can't be read.
pub type Leaving = BTreeMap<u64, Option<Command>>;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Ledger {
    /// Counting began after gc could already have removed commands: an older
    /// Saqta made the store, or the ledger was lost.
    late: bool,
    /// Commands whose folders are gone.
    gone: Totals,
    /// Commands gc counted and may have begun to delete.
    leaving: Leaving,
    /// Commands whose folders are gone and whose counts couldn't be read.
    #[serde(default)]
    uncounted: u64,
    /// Undos that ended before they changed a file.
    refused: u64,
}

impl Ledger {
    /// None when there is none, or none that can be read.
    fn parse(bytes: Option<&[u8]>) -> Option<Self> {
        serde_json::from_slice(bytes?).ok()
    }
    fn late() -> Self {
        Self {
            late: true,
            ..Self::default()
        }
    }
    fn leave(&mut self, commands: &Leaving) {
        for (id, command) in commands {
            // An earlier collection may have counted it and stopped.
            let counted = self.leaving.remove(id).flatten();
            self.leaving.insert(*id, join(counted, command.clone()));
        }
    }
    fn settle(&mut self, home: &Path) {
        let Ledger {
            gone,
            leaving,
            uncounted,
            ..
        } = self;
        leaving.retain(|id, command| {
            let folder = home.join("cmd").join(id.to_string());
            // Anything but "not there" keeps the entry for the next time.
            let there = !matches!(
                fs::symlink_metadata(folder),
                Err(e) if e.kind() == io::ErrorKind::NotFound
            );
            match command {
                _ if there => {}
                Some(command) => gone.add(command),
                None => *uncounted += 1,
            }
            there
        });
    }
}

fn join(counted: Option<Command>, command: Option<Command>) -> Option<Command> {
    match (counted, command) {
        (Some(counted), Some(command)) => Some(counted.join(command)),
        (counted, command) => counted.or(command),
    }
}

fn ledger_bytes(home: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(home.join(FILE)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// A new store counts from its first command. Never replaces a ledger.
pub fn begin(home: &Path) -> io::Result<()> {
    let temporary = home.join(format!("stats.new-{}", sys::pid()));
    journal::json_write(&temporary, &Ledger::default())?;
    let linked = fs::hard_link(&temporary, home.join(FILE));
    fs::remove_file(&temporary)?;
    match linked {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e),
        _ => Ok(()),
    }
}

/// Change the ledger in one atomic, durable step, one writer at a time.
fn update(home: &Path, change: impl FnOnce(&mut Ledger)) -> io::Result<()> {
    let lock = journal::private_file(&home.join(LOCK))?;
    sys::flock_exclusive(lock.as_raw_fd(), false)?;
    let file = home.join(FILE);
    let bytes = ledger_bytes(home)?;
    let old = Ledger::parse(bytes.as_deref());
    if old.is_none() && bytes.is_some() {
        // Never overwrite what can't be read.
        fs::rename(
            &file,
            home.join(format!("stats.damaged-{}", journal::now())),
        )?;
    }
    let mut ledger = old.clone().unwrap_or_else(Ledger::late);
    change(&mut ledger);
    if old.as_ref() == Some(&ledger) {
        return Ok(());
    }
    replace(home, &ledger)
}

/// The caller holds the lock, so one temporary name is enough. A failed write
/// removes it: on a full disk gc needs that room for itself.
fn replace(home: &Path, ledger: &Ledger) -> io::Result<()> {
    let bytes = serde_json::to_vec(ledger).map_err(io::Error::other)?;
    let temporary = home.join("stats.new");
    let written =
        write_synced(&temporary, &bytes).and_then(|()| fs::rename(&temporary, home.join(FILE)));
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written?;
    // The rename must be on disk before gc deletes what it counts.
    File::open(home)?.sync_all()
}
fn write_synced(p: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(p)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// gc is about to delete these commands: their counts must be durable first.
pub fn leave(home: &Path, commands: &Leaving) -> io::Result<()> {
    if commands.is_empty() {
        return Ok(());
    }
    update(home, |ledger| ledger.leave(commands))
}

/// After a collection: add up the commands whose folders are gone. `unsaved`
/// are those that `leave` couldn't save. Deleting may have made room for them.
pub fn settle(home: &Path, unsaved: &Leaving) -> io::Result<()> {
    let waiting = Ledger::parse(ledger_bytes(home)?.as_deref())
        .is_some_and(|ledger| !ledger.leaving.is_empty());
    if !waiting && unsaved.is_empty() {
        return Ok(());
    }
    update(home, |ledger| {
        ledger.leave(unsaved);
        ledger.settle(home);
    })
}

/// An undo of an existing command ended before it changed a file.
pub fn undo_refused(home: &Path, id: u64) {
    if home.join("cmd").join(id.to_string()).join("meta").exists() {
        let _ = update(home, |ledger| ledger.refused += 1);
    }
}

/// The counts as of now.
pub struct Snapshot {
    pub totals: Totals,
    pub refused: u64,
    /// Whether counting began with the store's first command.
    pub lifetime: bool,
    /// Commands whose record can't be read. gc keeps them.
    pub damaged: u64,
    /// Commands gc collected without their counts.
    pub uncounted: u64,
}

/// Read everything without writing or locking, so it also works inside a
/// supervised command. gc writes the ledger before it deletes a folder, so
/// when the ledger is the same before and after the scan, every folder that
/// went missing meanwhile is in it.
pub fn snapshot(home: &Path) -> Result<Snapshot> {
    for _ in 0..100 {
        let before = ledger_bytes(home)?;
        let (live, damaged) = scan(home)?;
        if ledger_bytes(home)? != before {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }
        let ledger = Ledger::parse(before.as_deref()).unwrap_or_else(|| Ledger {
            // A store that never held a command has missed none.
            late: home.join("cmd").exists(),
            ..Ledger::default()
        });
        let mut commands = ledger.leaving;
        for (id, command) in live {
            let counted = commands.remove(&id).flatten();
            commands.insert(id, join(counted, Some(command)));
        }
        let (mut totals, mut uncounted) = (ledger.gone, ledger.uncounted);
        for (id, command) in &commands {
            match command {
                Some(command) => totals.add(command),
                // Still there: it is one of the damaged.
                None if damaged.contains(id) => {}
                None => uncounted += 1,
            }
        }
        return Ok(Snapshot {
            lifetime: !ledger.late,
            totals,
            refused: ledger.refused,
            damaged: damaged.len() as u64,
            uncounted,
        });
    }
    anyhow::bail!("gc is changing the store; try again in a moment")
}

/// The commands that are there, and the ids of those that can't be read.
fn scan(home: &Path) -> Result<(BTreeMap<u64, Command>, BTreeSet<u64>)> {
    let (mut found, mut damaged) = (BTreeMap::new(), BTreeSet::new());
    let entries = match fs::read_dir(home.join("cmd")) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((found, damaged)),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let Some(id) = entry?.file_name().to_str().and_then(|s| s.parse().ok()) else {
            continue;
        };
        match Command::read(home, id) {
            Ok(Some(command)) => {
                found.insert(id, command);
            }
            Ok(None) => {}
            Err(_) => {
                damaged.insert(id);
            }
        }
    }
    Ok((found, damaged))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(undo: Option<Undo>, hold: Option<HoldState>) -> Command {
        Command {
            day: "2026-12-21".into(),
            kind: Kind::ClaudeShell,
            version: Some("1".into()),
            hold: hold.map(|state| (Rule::R2, state)),
            undo,
            not_protected: undo.is_some(),
            own_error: false,
        }
    }

    /// Whatever a deletion already took, or a person did since: the join is
    /// the most that was ever true, in either order.
    #[test]
    fn join_keeps_the_most_that_was_true() {
        let forced = Undo {
            force: true,
            resumed: false,
        };
        let states = [
            command(None, None),
            command(None, Some(HoldState::Open)),
            command(None, Some(HoldState::Released)),
            command(Some(Undo::default()), Some(HoldState::Released)),
            command(Some(forced), Some(HoldState::Released)),
        ];
        for (i, a) in states.iter().enumerate() {
            for (j, b) in states.iter().enumerate() {
                assert_eq!(a.clone().join(b.clone()), states[i.max(j)], "{i} {j}");
            }
        }
    }

    /// Months of use: the ledger's size follows the days, not the commands.
    #[test]
    fn the_ledger_stays_small() {
        let size = |days: u64, each: u64| {
            let mut totals = Totals::default();
            for day in 0..days {
                let mut c = command(Some(Undo::default()), Some(HoldState::Dismissed));
                c.day = format!("{:04}-{:02}-{:02}", 2026 + day / 372, day % 12, day % 31);
                for _ in 0..each {
                    totals.add(&c);
                }
            }
            serde_json::to_vec(&totals).unwrap().len()
        };
        assert!(size(365, 1000) < 6000, "{}", size(365, 1000));
        assert!(size(365, 1000) - size(365, 1) < 100);
    }
}
