//! What log, show and status read inside an agent's command, where the store
//! takes no writes (decision 0062). The records decide. The index only saves
//! reading one that hasn't changed since it was indexed.
use super::{
    Record, acknowledged_effects, decode, display, load_with, parse_json, source_stamp, summary,
};
use anyhow::{Result, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs, io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
};

/// One command's record, with nothing settled or recovered on disk.
pub(super) fn record(home: &Path, id: u64) -> Result<Record> {
    let mut cut_short = None;
    let mut record = load_with(home, id, |folder, _| {
        let log = acknowledged_effects(folder)?;
        if log.tail.is_empty() {
            bail!("damaged complete effects.log in {}", folder.display());
        }
        cut_short = Some(folder.join("effects.log"));
        Ok(log.effects)
    })?;
    // A running command may be writing that line now.
    if let Some(log) = cut_short
        && record.status != "running"
    {
        record.recovery_note = Some(format!(
            "the last line of {} is incomplete, so it isn't listed here",
            display(&log)
        ));
    }
    Ok(record)
}

/// The summaries of the newest `n` commands, as `import` gives them.
pub(super) fn list(home: &Path, n: usize) -> Result<Vec<Value>> {
    let commands = home.join("cmd");
    let entries = match fs::read_dir(&commands) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut ids: Vec<u64> = Vec::new();
    for entry in entries {
        if let Some(id) = entry?.file_name().to_str().and_then(|s| s.parse().ok()) {
            ids.push(id);
        }
    }
    ids.sort_unstable_by(|a, b| b.cmp(a));
    let recorded = |id: &u64| commands.join(id.to_string()).join("meta").exists();
    let ids: Vec<u64> = ids.into_iter().filter(recorded).take(n).collect();
    let indexed = indexed(home, &ids).unwrap_or_default();
    let mut values = Vec::new();
    for id in ids {
        match current(home, id, indexed.get(&id)) {
            Ok(value) => values.push(value),
            // gc can have collected it since.
            Err(_) if !recorded(&id) => {}
            Err(e) => values.push(super::damaged_summary(id, &e)),
        }
    }
    Ok(values)
}

/// A finished command's summary from the index if its record hasn't changed
/// since, and otherwise from the record.
fn current(home: &Path, id: u64, indexed: Option<&Row>) -> Result<Value> {
    if let Some((stamp, bytes)) = indexed
        && let folder = home.join("cmd").join(id.to_string())
        && source_stamp(&folder, &crate::hold::directory(home, id)).is_ok_and(|now| now == *stamp)
        && let Ok(value) = parse_json::<Value>(&home.join("journal.db"), bytes)
        && value["status"] == "finished"
    {
        return Ok(value);
    }
    let record = record(home, id)?;
    // `import` can't index such a path, so it calls the record damaged.
    for effect in &record.effects {
        decode(&effect.path)?;
        decode(&effect.path2)?;
    }
    Ok(summary(&record))
}

/// A stamp and a summary, as `import_one` stored them.
type Row = (Vec<u8>, Vec<u8>);

/// What the index says about these commands. SQLite creates files beside a
/// database in WAL mode even to read it, so this opens the file as one that
/// nothing changes, and makes sure that was true.
fn indexed(home: &Path, ids: &[u64]) -> Result<HashMap<u64, Row>> {
    let before = unchanging(home)?;
    let db = Connection::open_with_flags(
        immutable(&home.join("journal.db")),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )?;
    let mut rows = HashMap::new();
    let mut query = db.prepare("SELECT stamp,summary FROM imports WHERE id=?1")?;
    for &id in ids {
        let row = query
            .query_row([i64::try_from(id)?], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        if let Some(row) = row {
            rows.insert(id, row);
        }
    }
    if unchanging(home)? != before {
        bail!("the index changed while Saqta read it");
    }
    Ok(rows)
}

/// The state of the index file, when all of the index is in it: a command
/// that is writing to the index, or was killed then, leaves some in the WAL.
fn unchanging(home: &Path) -> Result<(u64, u64, i64, i64, i64, i64)> {
    let m = fs::metadata(home.join("journal.db"))?;
    if fs::metadata(home.join("journal.db-wal")).is_ok_and(|wal| wal.len() > 0) {
        bail!("the index has changes outside its file");
    }
    Ok((
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    ))
}

fn immutable(path: &Path) -> String {
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/._-".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri + "?immutable=1"
}
