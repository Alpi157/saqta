//! `saqta hook claude`: Claude Code's exec-form hooks.
//!
//! PreToolUse Bash leaves a marker for the shell prefix, noting where the
//! session transcript ends so the prefix can see a later result. PreToolUse on
//! a file tool denies edits to protected files, and otherwise opens a call that
//! keeps the file's current version (calls.rs). The events that prove a call
//! is over close it: PostToolUse, PostToolUseFailure, PostToolBatch, Stop,
//! StopFailure, SubagentStop, UserPromptSubmit, SessionEnd and SessionStart.
//! Only PreToolUse and PostToolUse ever print. PostToolUse and
//! PostToolUseFailure for Bash, the events that mean the command started, warn
//! about a marker no prefix claimed. PostToolBatch also lists calls that never
//! ran (denied or blocked). It removes claimed copies, and silently clears the
//! pending marker of every foreground call, so a call that never ran can't claim
//! a later command of the person's. On any error the hook prints nothing, logs
//! to logs/hook.log and exits 0.
use super::{
    Marker, agent_transcript,
    calls::{self, FILE_TOOLS, How},
    claimed_root, component, marker_name, marker_tool, pending_root,
};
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
pub const TOO_LARGE: &str = "[saqta] This tool call is too large for Saqta to read. If it changes files, saqta undo can't reverse it.";
/// The most hook input Saqta reads. A Write's content can be large.
const INPUT_CAP: u64 = 64 * 1024 * 1024;
/// How much of an oversized input is searched for its event name.
const HEAD: usize = 64 * 1024;

pub fn run() {
    if std::env::var_os("SAQTA_OFF").is_some_and(|v| v == "1") {
        return;
    }
    let result = read_input().and_then(|input| match input {
        Input::Parsed(v) => handle(&v),
        Input::TooLarge { pre_tool_use } => {
            log("claude hook: input larger than 64 MiB; not read");
            Ok(pre_tool_use.then(|| json!({ "systemMessage": TOO_LARGE })))
        }
    });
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

enum Input {
    Parsed(Value),
    TooLarge { pre_tool_use: bool },
}

/// Read at most 64 MiB. A larger input is drained, never parsed. Claude Code
/// sends compact JSON with the event name before `tool_input`, so its head
/// tells whether a PreToolUse was cut off.
fn read_input() -> Result<Input> {
    let mut stdin = std::io::stdin().lock();
    let mut input = Vec::new();
    (&mut stdin).take(INPUT_CAP + 1).read_to_end(&mut input)?;
    if input.len() as u64 > INPUT_CAP {
        io::copy(&mut stdin, &mut io::sink())?;
        let head = &input[..HEAD];
        let needle = br#""hook_event_name":"PreToolUse""#;
        let pre_tool_use = head.windows(needle.len()).any(|w| w == needle);
        return Ok(Input::TooLarge { pre_tool_use });
    }
    Ok(Input::Parsed(serde_json::from_slice(&input)?))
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
    let home = || paths::home().context("SAQTA_HOME");
    match event {
        "PreToolUse" if tool == "Bash" => {
            mark(v)?;
            Ok(None)
        }
        "PreToolUse" if FILE_TOOLS.contains(&tool) => {
            let target = target(v, tool)?;
            if let Some(deny) = guard(&target)? {
                return Ok(Some(deny));
            }
            let cwd = v["cwd"].as_str().map(Path::new);
            let cwd = cwd.filter(|c| c.is_absolute());
            Ok(calls::pre_tool_use(&home()?, v, tool, &target, cwd))
        }
        "PostToolUse" if FILE_TOOLS.contains(&tool) => Ok(calls::close_tool_use(
            &home()?,
            text(v, "session_id")?,
            text(v, "tool_use_id")?,
            How::Post(&v["tool_response"]),
        )),
        "PostToolUseFailure" if FILE_TOOLS.contains(&tool) => {
            calls::close_tool_use(
                &home()?,
                text(v, "session_id")?,
                text(v, "tool_use_id")?,
                How::Over,
            );
            Ok(None)
        }
        "PostToolUse" | "PostToolUseFailure" if tool == "Bash" => {
            if background(&v["tool_input"]) {
                return Ok(None);
            }
            finished(v)
        }
        "PostToolBatch" => {
            // Close file-tool calls even when the Bash part fails.
            let closed = batch_closes_calls(&home()?, v);
            batch_ended(v)?;
            closed.map(|()| None)
        }
        "Stop" | "StopFailure" => {
            // Absent on Stop: the main thread's calls, which can't still run.
            let agent = v["agent_id"].as_str();
            calls::sweep(&home()?, Some(text(v, "session_id")?), |c| {
                c.agent_id.as_deref() == agent
            });
            Ok(None)
        }
        "SubagentStop" => {
            let agent = text(v, "agent_id")?;
            let home = home()?;
            calls::sweep(&home, Some(text(v, "session_id")?), |c| {
                c.agent_id.as_deref() == Some(agent)
            });
            clear_subagent_markers(&home, text(v, "session_id")?, agent)?;
            Ok(None)
        }
        "UserPromptSubmit" => {
            calls::sweep(&home()?, Some(text(v, "session_id")?), calls::answered);
            Ok(None)
        }
        "SessionEnd" => {
            calls::sweep(&home()?, Some(text(v, "session_id")?), |_| true);
            Ok(None)
        }
        "SessionStart" => {
            calls::sweep(&home()?, None, calls::gone);
            Ok(None)
        }
        _ => Ok(None),
    }
}

/// Close every file-tool call a batch lists.
fn batch_closes_calls(home: &Path, v: &Value) -> Result<()> {
    let session = text(v, "session_id")?;
    let calls = v["tool_calls"].as_array().context("missing tool_calls")?;
    for call in calls {
        let tool = call["tool_name"].as_str().unwrap_or_default();
        if let (true, Some(id)) = (FILE_TOOLS.contains(&tool), call["tool_use_id"].as_str()) {
            calls::close_tool_use(home, session, id, How::listed(call));
        }
    }
    Ok(())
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
        offset: transcript.and_then(length),
        background: background(&v["tool_input"]),
        agent_offset: transcript
            .zip(v["agent_id"].as_str())
            .and_then(|(t, a)| agent_transcript(t, a))
            .and_then(|p| length(&p)),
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

fn length(path: &str) -> Option<u64> {
    fs::metadata(path)
        .ok()
        .filter(fs::Metadata::is_file)
        .map(|m| m.len())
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

/// The file a file tool names, made absolute against the payload's cwd.
fn target(v: &Value, tool: &str) -> Result<PathBuf> {
    let key = if tool == "NotebookEdit" {
        "notebook_path"
    } else {
        "file_path"
    };
    let raw = Path::new(text(&v["tool_input"], key)?);
    if raw.is_absolute() {
        return Ok(raw.to_owned());
    }
    let cwd = Path::new(text(v, "cwd")?);
    if !cwd.is_absolute() {
        bail!("relative cwd");
    }
    Ok(cwd.join(raw))
}

/// Deny a file tool that targets a protected path.
fn guard(joined: &Path) -> Result<Option<Value>> {
    let home = fs::canonicalize(paths::home()?)?;
    if protected_target(&crate::paths::Protected::load(&home), joined) {
        return Ok(Some(json!({"hookSpecificOutput":{
            "hookEventName":"PreToolUse",
            "permissionDecision":"deny",
            "permissionDecisionReason":DENY_REASON,
        }})));
    }
    Ok(None)
}

/// Whether a file tool or a patch could write a protected file through this
/// path. A path with `..` has two readings. Removing `..` by text (as Codex
/// does) can give a different file than the kernel does, because the kernel
/// follows a symlink before it applies `..`. Both readings count, and each
/// one is followed through symlinks: `dir/../link` is protected when `link`
/// points at a protected file, wherever `dir` points.
pub fn protected_target(protected: &crate::paths::Protected, path: &Path) -> bool {
    let by_text = normalize(path);
    protected.denies(&by_text, false)
        || protected.denies(&resolve(path), false)
        || protected.denies(&resolve(&by_text), false)
}

/// Resolve symlinks in the parents and in the final name when it exists, as
/// the kernel would when the tool opens the file.
pub(crate) fn resolve(path: &Path) -> PathBuf {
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

/// How hook.log records a Bash call that ran without its marker being claimed.
/// `unclaimed` counts these lines, so every version writes the same words.
const UNCLAIMED_LOG: &str = "claude hook: unclaimed marker";

/// How many Bash calls ran without Saqta seeing them as Claude's command, in
/// all and since `since_ns`. hook.log is the record: nothing else is kept.
pub fn unclaimed(home: &Path, since_ns: u64) -> (u64, u64) {
    let (mut all, mut recent) = (0, 0);
    let Ok(file) = std::fs::File::open(home.join("logs/hook.log")) else {
        return (0, 0);
    };
    let lines = std::io::BufRead::split(std::io::BufReader::new(file), b'\n');
    for line in lines.map_while(Result::ok) {
        let line = String::from_utf8_lossy(&line);
        let Some((time, reason)) = line.split_once(' ') else {
            continue;
        };
        if let Ok(time) = time.parse::<u64>()
            && reason.starts_with(UNCLAIMED_LOG)
        {
            all += 1;
            recent += u64::from(time >= since_ns);
        }
    }
    (all, recent)
}

/// A foreground call ran. A marker still pending means no prefix claimed it:
/// remove it and warn.
fn finished(v: &Value) -> Result<Option<Value>> {
    let ids = [text(v, "tool_use_id")?];
    remove_markers(v, claimed_root, &ids)?;
    let unclaimed = remove_markers(v, pending_root, &ids)?;
    for path in &unclaimed {
        log(&format!("{UNCLAIMED_LOG} {}", journal::display(path)));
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

/// A subagent that stopped can't still start a foreground command. Its pending
/// foreground markers can only belong to calls that never ran. Background
/// markers stay for pruning, as at PostToolBatch.
fn clear_subagent_markers(home: &Path, session: &str, agent: &str) -> Result<()> {
    let folder = pending_root(home).join(component(session));
    let entries = match fs::read_dir(&folder) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let path = entry?.path();
        let ours = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| !n.starts_with('.') && marker_tool(n).is_some());
        let Some(marker) = ours
            .then(|| fs::read(&path).ok())
            .flatten()
            .and_then(|b| serde_json::from_slice::<Marker>(&b).ok())
        else {
            continue;
        };
        if marker.agent_id.as_deref() != Some(agent) || marker.background {
            continue;
        }
        match fs::remove_file(&path) {
            Ok(()) => log(&format!(
                "claude hook: cleared marker of a subagent that stopped {}",
                journal::display(&path)
            )),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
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
