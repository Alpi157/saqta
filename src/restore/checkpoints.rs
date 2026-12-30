//! The undo log (decision 0070). `state.log` gets one line before each step,
//! with only what changed since the line before. `state.json` holds a whole
//! state, and the number of the last line that it contains.
use super::{
    names::{Edits, Tail},
    *,
};

/// A smaller log is never worth a new whole state.
const SMALLEST: u64 = 64 * 1024;
/// How a line starts. An older Saqta takes any JSON object for a whole state,
/// also one that says only what changed, so a line must not be one.
const START: u8 = b'+';

/// One line of the log, without its first byte.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Line {
    line: u64,
    completed_through: Option<u64>,
    serial: u64,
    effect: u64,
    cursor: usize,
    before: Option<State>,
    steps: u64,
    noted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origins: Option<Edits<(State, State)>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    alias_parents: Option<Edits<State>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    repaired_aliases: Option<Edits<(State, State)>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    data_handles: Option<Edits<State>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expected: Option<Edits<Option<State>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    conflicts: Option<Edits<()>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    git_indexes: Option<Edits<()>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    finished: Option<Edits<()>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<Tail<Action>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    units: Option<Tail<units::Unit>>,
}

impl Recovery {
    /// The next line: what changed since the last one.
    fn line(&mut self) -> Line {
        // Every field is named here, so a new one can't be forgotten.
        let Self {
            logged,
            completed_through,
            origins,
            alias_parents,
            // These four never change once the undo started.
            places: _,
            left_out: _,
            changed_preimages: _,
            orphans: _,
            repaired_aliases,
            serial,
            conflicts,
            git_indexes,
            pending,
            effect,
            cursor,
            before,
            steps,
            data_handles,
            units,
            expected,
            finished,
            noted,
        } = self;
        let line = logged.unwrap_or(0) + 1;
        *logged = Some(line);
        Line {
            line,
            completed_through: *completed_through,
            serial: *serial,
            effect: *effect,
            cursor: *cursor,
            before: before.clone(),
            steps: *steps,
            noted: *noted,
            origins: origins.edits(),
            alias_parents: alias_parents.edits(),
            repaired_aliases: repaired_aliases.edits(),
            data_handles: data_handles.edits(),
            expected: expected.edits(),
            conflicts: conflicts.edits(),
            git_indexes: git_indexes.edits(),
            finished: finished.edits(),
            pending: pending.edits(),
            units: units.edits(),
        }
    }

    /// Do what the line after the last one says.
    fn redo(&mut self, line: Line) -> io::Result<()> {
        if line.line != self.logged.unwrap_or(0) + 1 {
            return Err(io::Error::other("a line of the undo log is missing"));
        }
        self.logged = Some(line.line);
        self.completed_through = line.completed_through;
        self.serial = line.serial;
        self.effect = line.effect;
        self.cursor = line.cursor;
        self.before = line.before;
        self.steps = line.steps;
        self.noted = line.noted;
        if let Some(edits) = line.origins {
            self.origins.redo(edits)?;
        }
        if let Some(edits) = line.alias_parents {
            self.alias_parents.redo(edits)?;
        }
        if let Some(edits) = line.repaired_aliases {
            self.repaired_aliases.redo(edits)?;
        }
        if let Some(edits) = line.data_handles {
            self.data_handles.redo(edits)?;
        }
        if let Some(edits) = line.expected {
            self.expected.redo(edits)?;
        }
        if let Some(edits) = line.conflicts {
            self.conflicts.redo(edits);
        }
        if let Some(edits) = line.git_indexes {
            self.git_indexes.redo(edits);
        }
        if let Some(edits) = line.finished {
            self.finished.redo(edits);
        }
        if let Some(tail) = line.pending {
            self.pending.redo(tail)?;
        }
        if let Some(tail) = line.units {
            self.units.redo(tail)?;
        }
        Ok(())
    }
}

/// The JSON of a line, in either form: a line of this version, or a whole
/// state, as alpha.3 wrote one for each step.
pub(super) fn json(line: &[u8]) -> &[u8] {
    line.strip_prefix(&[START]).unwrap_or(line)
}

/// A whole state on a line of its own. Any JSON object would pass for one,
/// so the fields that alpha.3 always wrote must be there.
fn whole_state(path: &Path, line: &[u8]) -> io::Result<Recovery> {
    let fields: serde_json::Map<String, serde_json::Value> = journal::parse_json(path, line)?;
    let written = [
        "completed_through",
        "origins",
        "serial",
        "conflicts",
        "git_indexes",
        "pending",
        "effect",
        "cursor",
        "before",
        "steps",
        "data_handles",
    ];
    if let Some(missing) = written.iter().find(|name| !fields.contains_key(**name)) {
        return Err(io::Error::other(format!(
            "{}: unknown form of a line: it has no {missing}",
            journal::display(path)
        )));
    }
    journal::parse_json(path, line)
}

pub(super) fn load(folder: &Path) -> io::Result<Recovery> {
    let mut recovery: Recovery = journal::read_json(&folder.join("state.json"))?;
    let path = folder.join("state.log");
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(recovery),
        Err(e) => return Err(e),
    };
    // An incomplete final write cannot have authorized its mutation. Retain it
    // on open; malformed complete lines are damage and must refuse recovery.
    let Some(end) = bytes.iter().rposition(|&b| b == b'\n') else {
        return Ok(recovery);
    };
    // A crash between a new whole state and an empty log leaves lines that
    // the state already contains: the numbered ones up to its number, and
    // every whole state, which only a state without a number comes before.
    let contained = recovery.logged;
    let mut whole = false;
    for line in bytes[..end].split(|&b| b == b'\n') {
        let damaged = |e: io::Error| io::Error::other(format!("{}: {e}", journal::display(&path)));
        if line.first() == Some(&START) {
            let line: Line = journal::parse_json(&path, json(line))?;
            if whole {
                return Err(damaged(io::Error::other("lines of two forms")));
            }
            if recovery.logged != contained || line.line > contained.unwrap_or(0) {
                recovery.redo(line).map_err(damaged)?;
            }
        } else {
            let state = whole_state(&path, line)?;
            if recovery.logged != contained {
                return Err(damaged(io::Error::other("lines of two forms")));
            }
            whole = true;
            if contained.is_none() {
                recovery = state;
            }
        }
    }
    Ok(recovery)
}

pub(super) struct Checkpoints {
    folder: PathBuf,
    log: File,
    /// The size of the log, and of the whole state it goes on from.
    size: u64,
    whole: u64,
    #[cfg(debug_assertions)]
    replayed: Recovery,
    #[cfg(debug_assertions)]
    written: u64,
}

impl Checkpoints {
    /// Write the whole state and start an empty log after it.
    pub(super) fn open(folder: &Path, recovery: &mut Recovery) -> io::Result<Self> {
        let path = folder.join("state.log");
        let unfinished =
            fs::read(&path).is_ok_and(|bytes| !bytes.is_empty() && !bytes.ends_with(b"\n"));
        let open = || {
            OpenOptions::new()
                .append(true)
                .create(true)
                .mode(0o600)
                .open(&path)
        };
        let mut checkpoints = Self {
            folder: folder.to_owned(),
            log: open()?,
            size: 0,
            whole: 0,
            #[cfg(debug_assertions)]
            replayed: Recovery::default(),
            #[cfg(debug_assertions)]
            written: 0,
        };
        checkpoints.write_whole(recovery)?;
        if unfinished {
            fs::rename(
                &path,
                folder.join(format!("state-tail-{}.log", journal::now())),
            )?;
            checkpoints.log = open()?;
        }
        checkpoints.empty()?;
        Ok(checkpoints)
    }

    /// Write what changed since the last call. A step may run only after the
    /// line that says so.
    pub(super) fn record(&mut self, recovery: &mut Recovery) -> io::Result<()> {
        let mut line = vec![START];
        serde_json::to_writer(&mut line, &recovery.line()).map_err(io::Error::other)?;
        line.push(b'\n');
        self.log.write_all(&line)?;
        self.size += line.len() as u64;
        #[cfg(debug_assertions)]
        self.replay(&line, recovery)?;
        // The whole state is at most what it was and what the log added, so
        // all of them together stay in proportion to the lines.
        if self.size >= self.whole.max(smallest()) {
            self.publish(recovery)?;
        }
        Ok(())
    }

    pub(super) fn publish(&mut self, recovery: &mut Recovery) -> io::Result<()> {
        self.write_whole(recovery)?;
        self.empty()
    }

    fn write_whole(&mut self, recovery: &mut Recovery) -> io::Result<()> {
        // It contains every change, also those that no line says yet.
        recovery.line();
        let path = self.folder.join("state.json");
        journal::json_write(&path, recovery)?;
        self.whole = fs::metadata(&path)?.len();
        #[cfg(debug_assertions)]
        {
            self.replayed = journal::read_json(&path)?;
            self.written += 1;
            // A crash that leaves the lines that the state contains, after
            // this many whole states of this run.
            units::abort_at("SAQTA_TEST_ABORT_WHOLE", self.written);
        }
        Ok(())
    }

    fn empty(&mut self) -> io::Result<()> {
        self.log.set_len(0)?;
        self.size = 0;
        Ok(())
    }

    /// A debug build reads back each line that it writes: together they must
    /// give the state that the undo goes on with. Not for a big state, which
    /// would take long to compare.
    #[cfg(debug_assertions)]
    fn replay(&mut self, line: &[u8], recovery: &Recovery) -> io::Result<()> {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        self.replayed.redo(journal::parse_json(
            &self.folder.join("state.log"),
            json(line),
        )?)?;
        if self.whole < 32 * 1024 && self.replayed != *recovery {
            return Err(io::Error::other("the undo log misses a change"));
        }
        Ok(())
    }
}

fn smallest() -> u64 {
    // Tests make a short undo go through whole states too.
    #[cfg(debug_assertions)]
    if let Some(bytes) = std::env::var("SAQTA_TEST_WHOLE_AFTER")
        .ok()
        .and_then(|s| s.parse().ok())
    {
        return bytes;
    }
    SMALLEST
}
