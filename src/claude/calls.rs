//! Claude Code's file tools (Edit, Write, MultiEdit, NotebookEdit) as Saqta commands.
//!
//! PreToolUse opens a call: a journal, a copy of each watched path, `claude-call.json`
//! and an index entry. While the call could still write it has no end and no effects,
//! so it shows as "pending". A closing event that proves the call is over closes it:
//! Saqta compares each path with its kept version, journals what changed, then drops
//! the copies no effect needs. Closing is locked and idempotent, so it journals once.
use super::{agent_transcript, component, result_since};
use crate::{
    capture::{Capture, Kept, Moves},
    classify::{Birth, Indexes},
    hook::{log, normalize},
    journal::{self, Detail, Effect, Journal, Origin, State},
    liveness::start_time,
    regenerable::{Rebuilt, named_component},
    rules::Policy,
    sys,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashSet},
    fs, io,
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
};

pub const FILE_TOOLS: [&str; 4] = ["Edit", "Write", "MultiEdit", "NotebookEdit"];
const CALL_FILE: &str = "claude-call.json";
const LOCK_FILE: &str = "claude-call.lock";
/// Exit status 1: Claude Code didn't report success. An older Saqta also ended
/// a call this way when a batch reported it.
const NOT_REPORTED: i32 = 1 << 8;

/// One path a call watches, with the version kept at PreToolUse.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Watched {
    /// "target", or "link target" for the file a symlink target names.
    pub role: String,
    #[serde(flatten)]
    pub kept: Kept,
    /// For a path that did not exist: its folders that did not exist either,
    /// outermost first.
    #[serde(default)]
    pub missing: Vec<String>,
}

/// `cmd/<id>/claude-call.json`, written once when the call opens.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Call {
    pub version: u32,
    pub tool: String,
    pub tool_use_id: String,
    pub session_id: String,
    pub agent_id: Option<String>,
    pub transcript: Option<String>,
    pub offset: Option<u64>,
    pub agent_transcript: Option<String>,
    pub agent_offset: Option<u64>,
    pub claude_pid: i32,
    pub claude_start: Option<u64>,
    pub opened_ns: u64,
    pub paths: Vec<Watched>,
}

/// Why a call closes.
#[derive(Clone, Copy)]
pub enum How<'a> {
    /// PostToolUse, with its `tool_response`: the call finished.
    Post(&'a Value),
    /// A batch says that the call finished.
    Batch,
    /// The call is over. Nothing says in time that it finished, so what is
    /// there now can be a person's change (decision 0032).
    Over,
}

impl How<'_> {
    /// What a batch says about one of its calls. An entry has no field for an
    /// error, only the text that Claude gets, so just the texts of recorded
    /// calls that worked count.
    pub fn listed(call: &Value) -> Self {
        let input = |key: &str| call["tool_input"][key].as_str().unwrap_or_default();
        let path = input("file_path");
        let worked = [
            format!("The file {path} has been updated successfully"),
            format!("File created successfully at: {path}"),
            format!("Updated cell {} with ", input("cell_id")),
        ];
        let result = call["tool_response"].as_str().unwrap_or_default();
        if worked.iter().any(|text| result.starts_with(text)) {
            Self::Batch
        } else {
            Self::Over
        }
    }
}

/// Whether the command in `folder` is a call that closed without a report.
pub fn unreported(folder: &Path) -> Result<bool> {
    if !folder.join(CALL_FILE).exists() {
        return Ok(false);
    }
    let end: Option<journal::End> = journal::read_json_optional(&folder.join("end"))?;
    Ok(end.is_some_and(|end| end.status == NOT_REPORTED))
}

pub fn calls_root(home: &Path) -> PathBuf {
    home.join("claude/calls")
}

fn index_path(home: &Path, session: &str, tool_use_id: &str) -> PathBuf {
    calls_root(home)
        .join(component(session))
        .join(component(tool_use_id))
}

fn folder(home: &Path, id: u64) -> PathBuf {
    home.join("cmd").join(id.to_string())
}

fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .with_context(|| format!("missing {key}"))
}

// ---------------------------------------------------------------- opening

/// PreToolUse on a file tool the guard allowed: open the call. Prints nothing
/// unless no copy could be kept. Never denies: Saqta fails open.
pub fn pre_tool_use(
    home: &Path,
    v: &Value,
    tool: &str,
    target: &Path,
    cwd: Option<&Path>,
) -> Option<Value> {
    let Some(cwd) = cwd else {
        log("claude hook: cannot open a file-tool call: missing cwd");
        let shown = String::from_utf8_lossy(target.as_os_str().as_bytes()).into_owned();
        return Some(couldnt_keep(&shown, "missing cwd"));
    };
    let shown = shown_path(target, cwd);
    match open(home, v, tool, target, cwd, &shown) {
        Ok(warning) => warning,
        Err(e) => {
            log(&format!("claude hook: cannot open a file-tool call: {e:#}"));
            Some(couldnt_keep(&shown, &format!("{e:#}")))
        }
    }
}

fn couldnt_keep(shown: &str, reason: &str) -> Value {
    json!({"systemMessage": format!(
        "[saqta] Saqta couldn't keep the current version of {shown}: {reason}. If this edit goes ahead, saqta undo can't reverse it."
    )})
}

/// The target as the command text shows it: relative to cwd when inside it,
/// else absolute.
fn shown_bytes(target: &Path, cwd: &Path) -> PathBuf {
    let target = normalize(target);
    match target.strip_prefix(normalize(cwd)) {
        Ok(rel) if !rel.as_os_str().is_empty() => rel.to_owned(),
        _ => target,
    }
}

fn shown_path(target: &Path, cwd: &Path) -> String {
    String::from_utf8_lossy(shown_bytes(target, cwd).as_os_str().as_bytes()).into_owned()
}

fn open(
    home: &Path,
    v: &Value,
    tool: &str,
    target: &Path,
    cwd: &Path,
    shown: &str,
) -> Result<Option<Value>> {
    let session = text(v, "session_id")?;
    let tool_use_id = text(v, "tool_use_id")?;
    let entry = index_path(home, session, tool_use_id);
    if fs::symlink_metadata(&entry).is_ok() {
        log(&format!(
            "claude hook: call already open {}",
            journal::display(&entry)
        ));
        return Ok(None);
    }
    let mut command = format!("{tool} ").into_bytes();
    command.extend_from_slice(shown_bytes(target, cwd).as_os_str().as_bytes());
    let origin = Origin {
        command: Some(journal::command_text(&command)),
        origin: Some("claude".into()),
        tool_use_id: Some(tool_use_id.to_owned()),
        agent_id: v["agent_id"].as_str().map(str::to_owned),
        cwd_file: None,
    };
    let journal = Journal::start_origin(
        home.to_owned(),
        &[],
        cwd,
        -1,
        Some(session.to_owned()),
        origin,
    )?;
    let id = journal.meta.id;
    match keep_and_record(journal, v, tool, target, &entry) {
        Ok(kept) => Ok(warning(&kept, target).then(|| couldnt_keep(shown, &kept.message))),
        Err(e) => {
            abandon(home, id, &entry, &e);
            Err(e)
        }
    }
}

/// Keep each watched path, then write claude-call.json and the index entry.
/// Returns what was kept for the target.
fn keep_and_record(
    journal: Journal,
    v: &Value,
    tool: &str,
    target: &Path,
    entry: &Path,
) -> Result<Kept> {
    let id = journal.meta.id;
    let mut capture = Capture::new(journal)?;
    let mut paths = vec![watch("target", capture.keep_file(target))];
    let link = fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_symlink());
    if link {
        let resolved = super::hook::resolve(target);
        if journal::display(&resolved) != paths[0].kept.path {
            paths.push(watch("link target", capture.keep_file(&resolved)));
        }
    }
    let (transcript, offset) = transcript_at(v["transcript_path"].as_str());
    let agent_id = v["agent_id"].as_str().map(str::to_owned);
    let agent = transcript
        .as_deref()
        .zip(agent_id.as_deref())
        .and_then(|(t, a)| agent_transcript(t, a));
    let agent_offset = agent.as_deref().and_then(|p| file_length(Path::new(p)));
    let claude_pid = sys::parent_pid();
    let call = Call {
        version: 1,
        tool: tool.to_owned(),
        tool_use_id: text(v, "tool_use_id")?.to_owned(),
        session_id: text(v, "session_id")?.to_owned(),
        agent_id,
        transcript,
        offset,
        agent_transcript: agent,
        agent_offset,
        claude_pid,
        claude_start: start_time(claude_pid).ok(),
        opened_ns: journal::now(),
        paths,
    };
    journal::json_write(&capture.journal.folder.join(CALL_FILE), &call)?;
    write_index(entry, id)?;
    Ok(call.paths[0].kept.clone())
}

fn watch(role: &str, kept: Kept) -> Watched {
    let missing = if kept.before.is_none() && !kept.failed {
        missing_folders(&kept.path)
    } else {
        Vec::new()
    };
    Watched {
        role: role.into(),
        kept,
        missing,
    }
}

/// The folders on a missing path's way that are missing too, outermost first.
fn missing_folders(path: &str) -> Vec<String> {
    let Ok(path) = journal::path(path) else {
        return Vec::new();
    };
    let mut missing: Vec<String> = path
        .ancestors()
        .skip(1)
        .take_while(|a| fs::symlink_metadata(a).is_err_and(|e| e.kind() == io::ErrorKind::NotFound))
        .map(journal::display)
        .collect();
    missing.reverse();
    missing
}

/// The transcript path, when absolute, and its length now, like M7a's marker.
fn transcript_at(path: Option<&str>) -> (Option<String>, Option<u64>) {
    let path = path.filter(|p| Path::new(p).is_absolute());
    (
        path.map(str::to_owned),
        path.and_then(|p| file_length(Path::new(p))),
    )
}

fn file_length(path: &Path) -> Option<u64> {
    fs::metadata(path)
        .ok()
        .filter(fs::Metadata::is_file)
        .map(|m| m.len())
}

/// Warn when the target holds data no copy protects. Claude Code can't
/// write a directory, FIFO, socket or device, so those stay quiet.
fn warning(kept: &Kept, target: &Path) -> bool {
    if !kept.failed {
        return false;
    }
    let kind = kept
        .before
        .as_ref()
        .map(|b| b.mode)
        .or_else(|| fs::symlink_metadata(target).ok().map(|m| m.mode()));
    kind.is_some_and(|mode| matches!(mode & libc::S_IFMT, libc::S_IFREG | libc::S_IFLNK))
}

/// Opening failed after the journal existed: finish it with the reason, so
/// no journal stays incomplete, and leave no index entry.
fn abandon(home: &Path, id: u64, entry: &Path, e: &anyhow::Error) {
    if let Ok(journal) = Journal::reopen(home.to_owned(), id) {
        journal.error(&io::Error::other(format!("{e:#}")));
        if let Err(e) = journal.finish(NOT_REPORTED) {
            log(&format!("claude hook: cannot finish command {id}: {e}"));
        }
    }
    let _ = fs::remove_file(entry);
    // No effect refers to these copies: the journal is finished without any.
    if let Ok(copies) = fs::read_dir(home.join("q/main").join(id.to_string())) {
        for copy in copies.flatten() {
            let _ = fs::remove_file(copy.path());
        }
    }
}

/// Write the index entry atomically: a temp file, then rename.
fn write_index(entry: &Path, id: u64) -> io::Result<()> {
    let dir = entry
        .parent()
        .ok_or_else(|| io::Error::other("index entry has no folder"))?;
    let name = entry
        .file_name()
        .ok_or_else(|| io::Error::other("index entry has no name"))?;
    // A sweep may remove an empty session folder between the two steps. Retry once.
    let mut attempt = 0;
    loop {
        match write_atomic(dir, name.as_bytes(), id.to_string().as_bytes()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && attempt == 0 => attempt += 1,
            other => return other,
        }
    }
}

fn write_atomic(dir: &Path, name: &[u8], bytes: &[u8]) -> io::Result<()> {
    journal::private_dir(dir)?;
    let mut temporary = format!(".tmp-{}-", std::process::id()).into_bytes();
    temporary.extend_from_slice(name);
    let temporary = dir.join(std::ffi::OsStr::from_bytes(&temporary));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    file.write_all(bytes)?;
    fs::rename(&temporary, dir.join(std::ffi::OsStr::from_bytes(name)))
}

// ---------------------------------------------------------------- closing

/// Close one call: observe, journal, finish. Safe to run twice, at once, and
/// after a crash. Returns the stale warning for PostToolUse, if any.
pub fn close(home: &Path, id: u64, how: How<'_>) -> Result<Option<Value>> {
    let folder = folder(home, id);
    let lock =
        journal::private_file(&folder.join(LOCK_FILE)).with_context(|| format!("command {id}"))?;
    if !lock_within(&lock, 5000) {
        log(&format!(
            "claude hook: lock wait: another hook is closing command {id}"
        ));
        return Ok(None);
    }
    let call: Call = journal::read_json(&folder.join(CALL_FILE))?;
    let entry = index_path(home, &call.session_id, &call.tool_use_id);
    if folder.join("end").exists() {
        remove_entry(&entry, id);
        return Ok(None);
    }
    let mut journal = Journal::reopen(home.to_owned(), id)?;
    let mut message = None;
    // Effects already there mean a closer appended them and stopped before
    // `end`. They are the whole decision: never append twice.
    if journal.next_seq() == 1 {
        let (mut effects, own) = decide_all(&call, &journal.quarantine)?;
        if let (How::Post(response), Some(i)) = (how, own) {
            let seq = journal.next_seq() + i as u64;
            message = stale(&call, response, &mut effects[i], seq, &journal)?;
        }
        if !effects.is_empty() {
            note_tracked(&mut effects, &journal);
            journal.append_batch(effects)?;
        }
        // Fault injection: stop like a crash after the append, before `end`.
        #[cfg(debug_assertions)]
        if std::env::var_os("SAQTA_TEST_ABORT_CLOSE").is_some_and(|s| s == "1") {
            sys::exit(86);
        }
    }
    write_births(&folder, &call)?;
    journal.finish(match how {
        How::Post(_) | How::Batch => 0,
        How::Over => NOT_REPORTED,
    })?;
    remove_entry(&entry, id);
    drop_unused_copies(&folder, &journal.quarantine, &call);
    Ok(message)
}

/// Note the files that git tracks in folders that tools rebuild, so that
/// cleanup keeps their old versions as long as any other (decision 0061). A
/// file tool never changes git's index, so asking now is soon enough.
fn note_tracked(effects: &mut [Effect], journal: &Journal) {
    let named = |e: &Effect| {
        !e.quarantine.is_empty() && journal::path(&e.path).is_ok_and(|p| named_component(&p))
    };
    if !effects.iter().any(named) {
        return;
    }
    let Ok(cwd) = journal::path(&journal.meta.cwd) else {
        return;
    };
    let (policy, _) = Policy::load(&cwd);
    crate::git::settle(&journal.home, &policy.project);
    let mut indexes = Indexes::default();
    for e in effects.iter_mut().filter(|e| named(e)) {
        if let Ok(path) = journal::path(&e.path)
            && let Rebuilt::Named(folder) = policy.rebuilt(&path)
        {
            let moves = Moves::default();
            e.note.ordinary = indexes.tracks(&path, &folder, &journal.folder, &policy, &moves);
        }
    }
}

/// Take an exclusive flock, trying every 10 ms, like next-id.
fn lock_within(lock: &fs::File, ms: i64) -> bool {
    let deadline = sys::monotonic_ms() + ms;
    loop {
        match sys::flock_exclusive(lock.as_raw_fd(), true) {
            Ok(()) => return true,
            Err(e)
                if e.raw_os_error() == Some(libc::EWOULDBLOCK)
                    && sys::monotonic_ms() < deadline =>
            {
                sys::poll(&mut [], 10);
            }
            Err(_) => return false,
        }
    }
}

fn remove_entry(entry: &Path, id: u64) {
    // Only an entry that still names this command: never another call's.
    let names_this = fs::read_to_string(entry).is_ok_and(|t| t.trim() == id.to_string());
    if names_this && let Err(e) = fs::remove_file(entry) {
        log(&format!(
            "claude hook: cannot remove {}: {e}",
            journal::display(entry)
        ));
    }
}

/// Every watched path's effects, in order, and the index of the target's own
/// effect: its modify, its delete, or the create of the target itself.
fn decide_all(call: &Call, quarantine: &Path) -> Result<(Vec<Effect>, Option<usize>)> {
    let mut effects = Vec::new();
    let mut own = None;
    for w in &call.paths {
        let now = journal::capture_state(&journal::path(&w.kept.path)?)?;
        let (decided, index) = decide(w, now.as_ref(), quarantine)?;
        if w.role == "target" {
            own = index.map(|i| effects.len() + i);
        }
        effects.extend(decided);
    }
    Ok((effects, own))
}

fn effect(op: &str, path: &str) -> Effect {
    Effect {
        fault: None,
        seq: 0,
        time_ns: journal::now(),
        pid: std::process::id(),
        op: op.into(),
        path: path.into(),
        path2: String::new(),
        quarantine: String::new(),
        flags: 0,
        note: Detail::default(),
    }
}

fn kept_effect(op: &str, w: &Watched) -> Effect {
    let mut e = effect(op, &w.kept.path);
    e.quarantine = w.kept.quarantine.clone();
    e.note.before = w.kept.before.clone();
    e.note.kept = w.kept.kept.clone();
    e
}

fn not_protected(w: &Watched) -> Effect {
    let mut e = effect("not protected", &w.kept.path);
    e.note.before = w.kept.before.clone();
    e.note.message = w.kept.message.clone();
    e
}

/// The effect table: compare one path's kept version with what is there now.
/// Rows are checked top to bottom; the first match decides.
fn decide(
    w: &Watched,
    now: Option<&State>,
    quarantine: &Path,
) -> io::Result<(Vec<Effect>, Option<usize>)> {
    let none = Ok((Vec::new(), None));
    let Some(before) = &w.kept.before else {
        // A denied path has no recorded state. Never a create for it.
        if w.kept.failed {
            return if now.is_some() {
                Ok((vec![not_protected(w)], None))
            } else {
                none
            };
        }
        if now.is_none() {
            return none;
        }
        let mut effects = Vec::new();
        for folder in &w.missing {
            let state = journal::capture_state(&journal::path(folder)?)?;
            if state.is_some_and(|s| s.directory()) {
                effects.push(effect("create", folder));
            }
        }
        effects.push(effect("create", &w.kept.path));
        let own = effects.len() - 1;
        return Ok((effects, Some(own)));
    };
    let copied = !w.kept.quarantine.is_empty();
    let kind = before.mode & libc::S_IFMT;
    let replaced = |now: Option<&State>| {
        let mut effects = vec![kept_effect("delete", w)];
        if now.is_some() {
            effects.push(effect("create", &w.kept.path));
        }
        Ok((effects, Some(0)))
    };
    if copied && kind == libc::S_IFREG {
        let copy = quarantine.join(&w.kept.quarantine);
        let path = journal::path(&w.kept.path)?;
        if now.is_some_and(|n| n.mode == before.mode && same_bytes(&copy, &path)) {
            return none;
        }
        if now.is_some_and(|n| n.same_inode(before)) {
            return Ok((vec![kept_effect("modify", w)], Some(0)));
        }
        return replaced(now);
    }
    if copied && kind == libc::S_IFLNK {
        if now.is_some_and(|n| n.dev == before.dev && n.ino == before.ino) {
            return none;
        }
        return replaced(now);
    }
    let same = |n: &State| n.dev == before.dev && n.ino == before.ino && n.mode == before.mode;
    if !copied && kind == libc::S_IFDIR && now.is_some_and(same) {
        return none;
    }
    let untouched = |n: &State| {
        same(n) && n.size == before.size && n.mtime == before.mtime && n.mtime_ns == before.mtime_ns
    };
    if !copied && now.is_some_and(untouched) {
        return none;
    }
    Ok((vec![not_protected(w)], None))
}

/// True when both are regular files with the same bytes. Anything that can't
/// be read counts as different, so the change is recorded with its copy.
fn same_bytes(copy: &Path, current: &Path) -> bool {
    let (Ok(mut a), Ok(mut b)) = (read_only(copy), read_only(current)) else {
        return false;
    };
    let (Ok(ma), Ok(mb)) = (a.metadata(), b.metadata()) else {
        return false;
    };
    if !ma.is_file() || !mb.is_file() || ma.len() != mb.len() {
        return false;
    }
    let mut x = vec![0u8; 64 * 1024];
    let mut y = vec![0u8; 64 * 1024];
    loop {
        let Ok(n) = a.read(&mut x) else {
            return false;
        };
        if n == 0 {
            // Equal lengths: the other file must end here too.
            return b.read(&mut y[..1]).is_ok_and(|m| m == 0);
        }
        if b.read_exact(&mut y[..n]).is_err() || x[..n] != y[..n] {
            return false;
        }
    }
}

fn read_only(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

/// The stale check: did the file change between PreToolUse and the write?
/// Claude Code's `originalFile` is the text it actually replaced.
fn stale(
    call: &Call,
    response: &Value,
    own: &mut Effect,
    seq: u64,
    journal: &Journal,
) -> io::Result<Option<Value>> {
    let key = if call.tool == "NotebookEdit" {
        "original_file"
    } else {
        "originalFile"
    };
    let Some(orig) = response[key].as_str() else {
        return Ok(None);
    };
    let Some(target) = call.paths.iter().find(|w| w.role == "target") else {
        return Ok(None);
    };
    if let Some(before) = &target.kept.before {
        // Existed but no copy: its effect already says "not protected".
        if target.kept.quarantine.is_empty() || before.mode & libc::S_IFMT != libc::S_IFREG {
            return Ok(None);
        }
        let mut copy = Vec::new();
        let read = read_only(&journal.quarantine.join(&target.kept.quarantine))
            .and_then(|mut f| f.read_to_end(&mut copy));
        if let Err(e) = read {
            log(&format!("claude hook: stale check skipped: {e}"));
            return Ok(None);
        }
        let Ok(text) = std::str::from_utf8(&copy) else {
            // Binary or another encoding: no reliable comparison.
            return Ok(None);
        };
        if copy == orig.as_bytes() || as_claude_reads(text) == orig {
            return Ok(None);
        }
    }
    let file = journal.quarantine.join(format!("replaced-{seq}"));
    write_new(&file, orig.as_bytes())?;
    let file = fs::canonicalize(&file).unwrap_or(file);
    own.note.message = format!(
        "changed while the edit waited for approval; undo restores the version from before that change. Claude Code's copy of the text it replaced: {}",
        String::from_utf8_lossy(file.as_os_str().as_bytes())
    );
    let id = journal.meta.id;
    let shown = journal::display_command(&journal.meta.command);
    let shown = shown
        .strip_prefix(&format!("{} ", call.tool))
        .unwrap_or(&shown);
    Ok(Some(json!({"systemMessage": format!(
        "[saqta] {shown} changed while Claude's edit waited for approval. saqta undo {id} would also remove that change; details: saqta show {id}"
    )})))
}

/// Text as Claude Code reads it: one leading BOM dropped, CRLF as LF.
fn as_claude_reads(text: &str) -> String {
    text.strip_prefix('\u{feff}')
        .unwrap_or(text)
        .replace("\r\n", "\n")
}

/// Create a file that no effect refers to yet. A leftover from a closer that
/// stopped before appending is Saqta's own unreferenced file: replace it.
fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let create = || {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
    };
    let mut file = match create() {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            fs::remove_file(path)?;
            create()?
        }
        other => other?,
    };
    file.write_all(bytes)
}

/// The births of the files this call created, so R4 treats them as the
/// agent's. A replaced file never gets one: an edited `.env` stays the person's.
fn write_births(folder: &Path, call: &Call) -> io::Result<()> {
    let mut births = HashSet::new();
    for w in call
        .paths
        .iter()
        .filter(|w| w.kept.before.is_none() && !w.kept.failed)
    {
        let path = journal::path(&w.kept.path)?;
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
            && let Some(birth) = Birth::read(&path)
        {
            births.insert(birth);
        }
    }
    if births.is_empty() {
        return Ok(());
    }
    journal::json_write(&folder.join("created"), &births)
}

/// Remove kept copies no effect refers to. Runs after `end`, so a crash can
/// never leave an effect without its copy.
fn drop_unused_copies(folder: &Path, quarantine: &Path, call: &Call) {
    let used: BTreeSet<String> = match journal::read_effects(folder) {
        Ok(effects) => effects.into_iter().map(|e| e.quarantine).collect(),
        Err(e) => {
            log(&format!("claude hook: kept every copy: {e:#}"));
            return;
        }
    };
    for w in &call.paths {
        let name = &w.kept.quarantine;
        if name.is_empty() || used.contains(name) {
            continue;
        }
        match fs::remove_file(quarantine.join(name)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => log(&format!("claude hook: cannot drop an unused copy: {e}")),
        }
    }
}

// ---------------------------------------------------------------- sweeps

/// The command id an index entry names.
fn entry_id(entry: &Path) -> Option<u64> {
    fs::read_to_string(entry).ok()?.trim().parse().ok()
}

/// Close the call one tool_use_id opened, if it is open.
pub fn close_tool_use(
    home: &Path,
    session: &str,
    tool_use_id: &str,
    how: How<'_>,
) -> Option<Value> {
    let entry = index_path(home, session, tool_use_id);
    let id = entry_id(&entry)?;
    match close(home, id, how) {
        Ok(message) => message,
        Err(e) => {
            log(&format!("claude hook: cannot close command {id}: {e:#}"));
            None
        }
    }
}

/// Close every open call of one session (or of every session) that `closes`
/// picks. Entries of gone or finished commands are removed.
pub fn sweep(home: &Path, session: Option<&str>, closes: impl Fn(&Call) -> bool) {
    let root = calls_root(home);
    let sessions: Vec<PathBuf> = match session {
        Some(s) => vec![root.join(component(s))],
        None => match fs::read_dir(&root) {
            Ok(entries) => entries.flatten().map(|e| e.path()).collect(),
            Err(_) => return,
        },
    };
    for dir in sessions {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_name().as_bytes().starts_with(b".") {
                continue;
            }
            sweep_entry(home, &entry.path(), &closes);
        }
        // Fails harmlessly while the folder still holds entries.
        let _ = fs::remove_dir(&dir);
    }
}

fn sweep_entry(home: &Path, entry: &Path, closes: &impl Fn(&Call) -> bool) {
    let Some(id) = entry_id(entry) else {
        return;
    };
    let folder = folder(home, id);
    if !folder.exists() || folder.join("end").exists() {
        remove_entry(entry, id);
        return;
    }
    let call: Call = match journal::read_json(&folder.join(CALL_FILE)) {
        Ok(call) => call,
        Err(e) => {
            log(&format!("claude hook: command {id}: {e}"));
            return;
        }
    };
    if closes(&call)
        && let Err(e) = close(home, id, How::Over)
    {
        log(&format!("claude hook: cannot close command {id}: {e:#}"));
    }
}

/// True when the call already has a result in its transcript, or in its
/// subagent's transcript. Any result counts: file tools never run in the
/// background. It proves that the call is over, but it is read too late to be
/// a report.
pub fn answered(call: &Call) -> bool {
    let id = call.tool_use_id.as_str();
    let main = call
        .transcript
        .as_deref()
        .is_some_and(|t| result_since(Path::new(t), call.offset.unwrap_or(0), id, false));
    main || call
        .agent_transcript
        .as_deref()
        .is_some_and(|t| result_since(Path::new(t), call.agent_offset.unwrap_or(0), id, false))
}

/// True only when Claude Code's process is provably gone: its stat is missing
/// or it started at another time. Unknown never closes a call.
pub fn gone(call: &Call) -> bool {
    let Some(expected) = call.claude_start else {
        return false;
    };
    if call.claude_pid <= 0 {
        return false;
    }
    match start_time(call.claude_pid) {
        Ok(started) => started != expected,
        Err(e) => e.kind() == io::ErrorKind::NotFound,
    }
}

/// True when command `id` is an open call whose Claude Code process is gone.
pub fn is_gone(home: &Path, id: u64) -> bool {
    let folder = folder(home, id);
    !folder.join("end").exists()
        && journal::read_json::<Call>(&folder.join(CALL_FILE)).is_ok_and(|c| gone(&c))
}

/// Every call with no `end`, found by scanning cmd/, so a lost index entry
/// can't strand a call. Sorted by id.
pub fn open_calls(home: &Path) -> Vec<(u64, Call)> {
    let mut calls = Vec::new();
    let Ok(entries) = fs::read_dir(home.join("cmd")) else {
        return calls;
    };
    for entry in entries.flatten() {
        let Some(id) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
            continue;
        };
        let folder = entry.path();
        if folder.join("end").exists() || !folder.join(CALL_FILE).exists() {
            continue;
        }
        if let Ok(call) = journal::read_json(&folder.join(CALL_FILE)) {
            calls.push((id, call));
        }
    }
    calls.sort_by_key(|(id, _)| *id);
    calls
}

/// Close every open call whose Claude Code process is gone (gc, undo).
pub fn close_gone(home: &Path, only: Option<u64>) {
    for (id, call) in open_calls(home) {
        if only.is_some_and(|o| o != id) || !gone(&call) {
            continue;
        }
        if let Err(e) = close(home, id, How::Over) {
            log(&format!("claude calls: cannot close command {id}: {e:#}"));
        }
    }
}

/// The `saqta status` line for open calls, if any.
pub fn status(home: &Path) {
    let open = open_calls(home);
    if let Some((oldest, _)) = open.first() {
        println!(
            "Claude Code file edits still open: {} (oldest: command {oldest})",
            open.len()
        );
    }
}
