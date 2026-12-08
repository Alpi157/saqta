//! `saqta hook claude`: Claude Code's exec-form hooks.
//!
//! PreToolUse Bash leaves a marker for the shell prefix, noting where the
//! session transcript ends so the prefix can see a later result. PreToolUse on
//! a file tool denies edits to protected files. PostToolUse and
//! PostToolUseFailure for Bash, the events that mean the command started, warn
//! about a marker no prefix claimed. PostToolBatch also lists calls that never
//! ran (denied or blocked). It removes claimed copies, and silently clears the
//! pending marker of every foreground call, so a call that never ran can't claim
//! a later command of the person's. On any error the hook prints nothing, logs
//! to logs/hook.log and exits 0.
use super::{Marker, claimed_root, component, marker_name, marker_tool, pending_root};
use crate::{
    hook::{log, normalize},
    journal, paths,
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    fs, io,
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

pub const DENY_REASON: &str = "Saqta protects this file. A person can change it from their own terminal, for example with saqta uninstall --claude.";
pub const UNCLAIMED: &str = "[saqta] The last command didn't run under Saqta as Claude's command. Run saqta doctor in your own terminal.";
const FILE_TOOLS: [&str; 4] = ["Edit", "Write", "MultiEdit", "NotebookEdit"];

pub fn run() {
    if std::env::var_os("SAQTA_OFF").is_some_and(|v| v == "1") {
        return;
    }
    let result = read_input().and_then(|v| handle(&v));
    match result {
        Ok(Some(output)) => {
            let _ = std::io::stdout().write_all(output.to_string().as_bytes());
        }
        Ok(None) => {}
        Err(e) => log(&format!("claude hook: {e:#}")),
    }
    if let Ok(home) = paths::home() {
        prune(&home, journal::now());
    }
}

fn read_input() -> Result<Value> {
    let mut input = Vec::new();
    std::io::stdin()
        .take(16 * 1024 * 1024)
        .read_to_end(&mut input)?;
    Ok(serde_json::from_slice(&input)?)
}

fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .with_context(|| format!("missing {key}"))
}

fn handle(v: &Value) -> Result<Option<Value>> {
    let event = text(v, "hook_event_name")?;
    let tool = v["tool_name"].as_str().unwrap_or_default();
    match event {
        "PreToolUse" if tool == "Bash" => {
            mark(v)?;
            Ok(None)
        }
        "PreToolUse" if FILE_TOOLS.contains(&tool) => guard(v, tool),
        "PostToolUse" | "PostToolUseFailure" if tool == "Bash" => {
            if background(&v["tool_input"]) {
                return Ok(None);
            }
            finished(v)
        }
        "PostToolBatch" => {
            batch_ended(v)?;
            Ok(None)
        }
        _ => Ok(None),
    }
}

/// Leave the agent's command where the shell prefix can claim it.
fn mark(v: &Value) -> Result<()> {
    let transcript = v["transcript_path"]
        .as_str()
        .filter(|p| Path::new(p).is_absolute());
    let marker = Marker {
        tool_use_id: text(v, "tool_use_id")?.to_owned(),
        command: v["tool_input"]["command"]
            .as_str()
            .context("missing tool_input.command")?
            .to_owned(),
        agent_id: v["agent_id"].as_str().map(str::to_owned),
        transcript: transcript.map(str::to_owned),
        offset: transcript
            .and_then(|p| fs::metadata(p).ok())
            .filter(fs::Metadata::is_file)
            .map(|m| m.len()),
        background: background(&v["tool_input"]),
    };
    let home = paths::home()?;
    let dir = pending_root(&home).join(component(text(v, "session_id")?));
    let name = marker_name(journal::now(), &marker.tool_use_id);
    let bytes = serde_json::to_vec(&marker)?;
    // Pruning may remove an empty session folder between the two steps. Retry once.
    let mut attempt = 0;
    loop {
        match write_atomic(&dir, &name, &bytes) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && attempt == 0 => attempt += 1,
            other => return Ok(other?),
        }
    }
}

fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    journal::private_dir(dir)?;
    let temporary = dir.join(format!(".tmp-{}-{name}", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    file.write_all(bytes)?;
    fs::rename(&temporary, dir.join(name))
}

/// Deny a file tool that targets a protected path.
fn guard(v: &Value, tool: &str) -> Result<Option<Value>> {
    let key = if tool == "NotebookEdit" {
        "notebook_path"
    } else {
        "file_path"
    };
    let raw = Path::new(text(&v["tool_input"], key)?);
    let joined = if raw.is_absolute() {
        raw.to_owned()
    } else {
        let cwd = Path::new(text(v, "cwd")?);
        if !cwd.is_absolute() {
            bail!("relative cwd");
        }
        cwd.join(raw)
    };
    let home = fs::canonicalize(paths::home()?)?;
    if protected_target(&crate::paths::Protected::load(&home), &joined) {
        return Ok(Some(json!({"hookSpecificOutput":{
            "hookEventName":"PreToolUse",
            "permissionDecision":"deny",
            "permissionDecisionReason":DENY_REASON,
        }})));
    }
    Ok(None)
}

pub fn protected_target(protected: &crate::paths::Protected, path: &Path) -> bool {
    protected.denies(&normalize(path), false) || protected.denies(&resolve(path), false)
}

/// Resolve symlinks in the parents and in the final name when it exists, as
/// the kernel would when the tool opens the file.
fn resolve(path: &Path) -> PathBuf {
    let mut path = path.to_owned();
    for _ in 0..40 {
        let resolved = match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => canonical_prefix(parent).join(name),
            _ => return normalize(&path),
        };
        match fs::read_link(&resolved) {
            Ok(target) => {
                let base = resolved.parent().unwrap_or(Path::new("/"));
                path = base.join(target);
            }
            Err(_) => return resolved,
        }
    }
    normalize(&path)
}

/// Canonicalize the deepest existing ancestor and append the missing tail.
fn canonical_prefix(dir: &Path) -> PathBuf {
    let mut ancestor = dir;
    let mut tail = PathBuf::new();
    loop {
        if let Ok(base) = fs::canonicalize(ancestor) {
            return normalize(&base.join(&tail));
        }
        match (ancestor.parent(), ancestor.file_name()) {
            (Some(parent), Some(name)) => {
                tail = Path::new(name).join(tail);
                ancestor = parent;
            }
            _ => return normalize(dir),
        }
    }
}

/// A background call can start its prefix after the hooks report it. Its
/// pending marker stays for the prefix; prune covers leftovers.
fn background(tool_input: &Value) -> bool {
    tool_input["run_in_background"] == true
}

/// A foreground call ran. A marker still pending means no prefix claimed it:
/// remove it and warn.
fn finished(v: &Value) -> Result<Option<Value>> {
    let ids = [text(v, "tool_use_id")?];
    remove_markers(v, claimed_root, &ids)?;
    let unclaimed = remove_markers(v, pending_root, &ids)?;
    for path in &unclaimed {
        log(&format!(
            "claude hook: unclaimed marker {}",
            journal::display(path)
        ));
    }
    Ok((!unclaimed.is_empty()).then(|| json!({ "systemMessage": UNCLAIMED })))
}

/// Every foreground call that ran has claimed its marker by now, or PostToolUse
/// removed it. One still pending belongs to a call that never ran.
fn batch_ended(v: &Value) -> Result<()> {
    let calls = v["tool_calls"].as_array().context("missing tool_calls")?;
    let (mut all, mut foreground) = (Vec::new(), Vec::new());
    for call in calls.iter().filter(|c| c["tool_name"] == "Bash") {
        let Some(id) = call["tool_use_id"].as_str() else {
            continue;
        };
        all.push(id);
        if !background(&call["tool_input"]) {
            foreground.push(id);
        }
    }
    remove_markers(v, claimed_root, &all)?;
    for path in remove_markers(v, pending_root, &foreground)? {
        log(&format!(
            "claude hook: cleared marker of a call that never ran {}",
            journal::display(&path)
        ));
    }
    Ok(())
}

/// Remove these calls' markers under one root. Returns the ones that were there.
fn remove_markers(v: &Value, root: fn(&Path) -> PathBuf, ids: &[&str]) -> Result<Vec<PathBuf>> {
    let mut removed = Vec::new();
    if ids.is_empty() {
        return Ok(removed);
    }
    let folder = root(&paths::home()?).join(component(text(v, "session_id")?));
    for id in ids {
        for path in markers_for(&folder, &component(id))? {
            match fs::remove_file(&path) {
                Ok(()) => removed.push(path),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(removed)
}

fn markers_for(dir: &Path, id: &str) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        if let Some(name) = entry.file_name().to_str()
            && !name.starts_with('.')
            && marker_tool(name) == Some(id)
        {
            found.push(entry.path());
        }
    }
    Ok(found)
}

/// Remove markers and leftover temporary files older than an hour, and old
/// empty session folders.
pub fn prune(home: &Path, now: u64) {
    for root in [pending_root(home), claimed_root(home)] {
        let Ok(sessions) = fs::read_dir(&root) else {
            continue;
        };
        for session in sessions.flatten() {
            let dir = session.path();
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                if age(&entry, now).is_some_and(|age| age > super::MARKER_TTL_NS) {
                    match fs::remove_file(entry.path()) {
                        Ok(()) => log(&format!(
                            "claude hook: pruned {}",
                            journal::display(&entry.path())
                        )),
                        Err(e) => log(&format!("claude hook: prune: {e}")),
                    }
                }
            }
            let old = session
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|d| d.as_nanos() > u128::from(super::MARKER_TTL_NS));
            if old {
                // Fails harmlessly while the folder still holds markers.
                let _ = fs::remove_dir(&dir);
            }
        }
    }
}

fn age(entry: &fs::DirEntry, now: u64) -> Option<u64> {
    let name = entry.file_name();
    let name = name.to_str()?;
    let stamp = name
        .get(..20)
        .filter(|_| marker_tool(name).is_some())
        .and_then(|s| s.parse::<u64>().ok());
    match stamp {
        Some(stamp) => Some(now.saturating_sub(stamp)),
        None => entry
            .metadata()
            .ok()?
            .modified()
            .ok()?
            .elapsed()
            .ok()
            .map(|d| d.as_nanos().min(u128::from(u64::MAX)) as u64),
    }
}
