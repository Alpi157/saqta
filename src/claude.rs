//! Claude Code integration: the shell prefix, the hooks, and installation.
//!
//! Claude Code runs every shell command through `CLAUDE_CODE_SHELL_PREFIX` with
//! one argument: its whole invocation, which contains the agent's command as
//! `eval '<command>' < /dev/null`, or as `eval <word> < /dev/null` when one
//! word needs no quoting. A command with its own input, such as a heredoc, has
//! no ` < /dev/null`. The PreToolUse hook leaves a marker with the agent's
//! command, and the prefix claims it to tell Claude's commands from the
//! person's own `!` commands, which fire no hook.
pub mod calls;
pub mod hook;
pub mod install;
pub mod shell;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs, io,
    io::{Read, Seek},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

/// Markers older than this are pruned by the hook.
pub const MARKER_TTL_NS: u64 = 3600 * 1_000_000_000;

/// The most transcript text read to see whether a call was answered.
const TRANSCRIPT_CAP: u64 = 64 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
pub struct Marker {
    pub tool_use_id: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// Claude Code's session transcript, and its length when the hook ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub background: bool,
    /// A subagent's transcript length when the hook ran. Absent means read
    /// it from the start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_offset: Option<u64>,
}

pub fn pending_root(home: &Path) -> PathBuf {
    home.join("claude/pending")
}
pub fn claimed_root(home: &Path) -> PathBuf {
    home.join("claude/claimed")
}

/// A safe single path component for an id from Claude Code. Real ids are
/// UUIDs and `toolu_...` strings; anything else gets a stable hashed name.
pub fn component(id: &str) -> String {
    let safe = !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if safe {
        return id.to_owned();
    }
    // FNV-1a: stable across builds, no extra dependency. Collisions only merge
    // two odd ids into one directory, where the exact command match still decides.
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in id.bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("h{hash:016x}-{}", id.len())
}

/// The marker file name: time first, so name order is age order.
pub fn marker_name(time_ns: u64, tool_use_id: &str) -> String {
    format!("{time_ns:020}-{}.json", component(tool_use_id))
}

/// The tool_use_id component of a marker file name.
pub fn marker_tool(name: &str) -> Option<&str> {
    name.strip_suffix(".json")?.get(21..)
}

/// Claude Code's single quoting. It quotes a command only when needed; when it
/// does, every `'` becomes `'"'"'`.
pub fn quote(command: &[u8]) -> Vec<u8> {
    let mut out = vec![b'\''];
    for &b in command {
        if b == b'\'' {
            out.extend_from_slice(b"'\"'\"'");
        } else {
            out.push(b);
        }
    }
    out.push(b'\'');
    out
}

/// The exact text a quoted agent command takes inside Claude Code's invocation.
pub fn needle(command: &[u8]) -> Vec<u8> {
    let mut out = b"eval ".to_vec();
    out.extend(quote(command));
    out.extend_from_slice(b" < /dev/null");
    out
}

/// Claude Code's fixed end of an invocation: ` && pwd -P >| /tmp/claude-<hex>-cwd`,
/// with ` < /dev/null` before it unless the command has its own input. Returns
/// where the eval word ends and the cwd file. Claude Code appends all of this
/// after the agent's command, so the agent can't produce it. The shape is
/// strict: anything else is None.
fn fixed_end(invocation: &[u8]) -> Option<(usize, String)> {
    const PREFIX: &[u8] = b"/tmp/claude-";
    let rest = invocation.strip_suffix(b"-cwd")?;
    let digits = rest
        .iter()
        .rev()
        .take_while(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        .count();
    if !(1..=16).contains(&digits) {
        return None;
    }
    let head = rest[..rest.len() - digits].strip_suffix(PREFIX)?;
    let head = head.strip_suffix(b" && pwd -P >| ")?;
    let end = head.strip_suffix(b" < /dev/null").unwrap_or(head).len();
    let path = &invocation[invocation.len() - (PREFIX.len() + digits + 4)..];
    Some((end, String::from_utf8(path.to_vec()).ok()?))
}

/// The file Claude Code names in its fixed end. Without one, every file is
/// recorded as usual.
pub fn cwd_file(invocation: &[u8]) -> Option<String> {
    fixed_end(invocation).map(|(_, path)| path)
}

/// A command Claude Code passed without quotes: the one word that ends its
/// eval. Reading it off the end works whatever characters Claude Code leaves
/// unquoted. The word has no whitespace and no quote, so it is never a piece of
/// a longer or quoted command.
pub fn bare(invocation: &[u8]) -> Option<&[u8]> {
    let (end, _) = fixed_end(invocation)?;
    let rest = &invocation[..end];
    let space = rest.iter().rposition(u8::is_ascii_whitespace)?;
    let (head, word) = rest.split_at(space + 1);
    let plain = !word.is_empty() && !word.contains(&b'\'') && !word.contains(&b'"');
    (plain && head.ends_with(b"&& eval ")).then_some(word)
}

/// True when the quoted command is the eval word at the fixed end.
fn quoted_at_end(invocation: &[u8], command: &[u8]) -> bool {
    fixed_end(invocation).is_some_and(|(end, _)| {
        invocation[..end]
            .strip_suffix(quote(command).as_slice())
            .is_some_and(|head| head.ends_with(b"&& eval "))
    })
}

/// True when the invocation runs exactly this command: bare or quoted at the
/// fixed end, or anywhere as the full needle. The needle is compared only where
/// `eval '` starts, so a long command costs one linear scan, not a quadratic one.
pub fn matches(invocation: &[u8], command: &str) -> bool {
    if bare(invocation) == Some(command.as_bytes()) || quoted_at_end(invocation, command.as_bytes())
    {
        return true;
    }
    let needle = needle(command.as_bytes());
    let open = &needle[..6];
    invocation
        .windows(open.len())
        .enumerate()
        .any(|(i, w)| w == open && invocation[i..].starts_with(&needle))
}

/// The command in an invocation: the bare or quoted word at the fixed end, else
/// the last `eval '...' < /dev/null`. Claude Code's quoting is undone. None
/// when nothing parses.
pub fn extract(invocation: &[u8]) -> Option<Vec<u8>> {
    if let Some(word) = bare(invocation) {
        return Some(word.to_vec());
    }
    if let Some((end, _)) = fixed_end(invocation)
        && let Some(command) = quoted_ending_at(invocation, end)
    {
        return Some(command);
    }
    const OPEN: &[u8] = b"eval '";
    let starts: Vec<usize> = invocation
        .windows(OPEN.len())
        .enumerate()
        .filter(|(_, w)| *w == OPEN)
        .map(|(i, _)| i + OPEN.len())
        .collect();
    starts
        .into_iter()
        .rev()
        .find_map(|start| unquote_until_redirect(&invocation[start..]))
}

/// The command of the leftmost `&& eval '` whose closing quote is the last byte
/// before `end`.
fn quoted_ending_at(invocation: &[u8], end: usize) -> Option<Vec<u8>> {
    const OPEN: &[u8] = b"&& eval '";
    invocation[..end]
        .windows(OPEN.len())
        .enumerate()
        .filter(|(_, w)| *w == OPEN)
        .find_map(|(i, _)| {
            let start = i + OPEN.len();
            let (command, close) = unquote(&invocation[start..end])?;
            (start + close + 1 == end).then_some(command)
        })
}

/// Undo Claude Code's quoting from just inside an opening quote. Returns the
/// command and the index of its closing quote.
fn unquote(rest: &[u8]) -> Option<(Vec<u8>, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    loop {
        let b = *rest.get(i)?;
        if b != b'\'' {
            out.push(b);
            i += 1;
            continue;
        }
        if rest[i + 1..].starts_with(b"\"'\"'") {
            out.push(b'\'');
            i += 5;
            continue;
        }
        return Some((out, i));
    }
}

fn unquote_until_redirect(rest: &[u8]) -> Option<Vec<u8>> {
    let (out, close) = unquote(rest)?;
    rest[close + 1..]
        .starts_with(b" < /dev/null")
        .then_some(out)
}

/// A subagent's own transcript, as Claude Code 2.1.339 lays it out:
/// `<transcript without .jsonl>/subagents/agent-<agent_id>.jsonl`. None when
/// the transcript has another shape or the id isn't a plain name.
pub fn agent_transcript(transcript: &str, agent_id: &str) -> Option<String> {
    let stem = transcript.strip_suffix(".jsonl")?;
    (component(agent_id) == agent_id).then(|| format!("{stem}/subagents/agent-{agent_id}.jsonl"))
}

/// True when the transcript already holds a result for the marker's call, so
/// that call can't be the command starting now. A subagent's result is in its
/// own transcript. A background call's first result only says it started, so
/// for one only an error counts. Anything that can't be read is not an answer.
fn answered(marker: &Marker) -> bool {
    let id = marker.tool_use_id.as_str();
    let main = matches!(
        (&marker.transcript, marker.offset),
        (Some(path), Some(offset)) if result_since(Path::new(path), offset, id, marker.background)
    );
    main || marker
        .transcript
        .as_deref()
        .zip(marker.agent_id.as_deref())
        .and_then(|(t, a)| agent_transcript(t, a))
        .is_some_and(|path| {
            result_since(
                Path::new(&path),
                marker.agent_offset.unwrap_or(0),
                id,
                marker.background,
            )
        })
}

/// True when a `tool_result` for this call was written to the transcript
/// after `offset`.
pub(crate) fn result_since(path: &Path, offset: u64, id: &str, errors_only: bool) -> bool {
    let Ok(written) = written_since(path, offset) else {
        return false;
    };
    // An unparsable line is skipped, not trusted. The first one can be the end
    // of a record Claude Code was still writing when the hook ran.
    written.split(|&b| b == b'\n').any(|line| {
        std::str::from_utf8(line)
            .ok()
            .filter(|line| line.contains(id))
            .and_then(|line| serde_json::from_str::<Value>(line).ok())
            .is_some_and(|record| has_result(&record, id, errors_only))
    })
}

pub(crate) fn written_since(path: &Path, offset: u64) -> io::Result<Vec<u8>> {
    // Non-blocking, so a path that turns out to be a pipe can't stall the command.
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let mut written = Vec::new();
    if file.metadata()?.is_file() {
        file.seek(io::SeekFrom::Start(offset))?;
        file.take(TRANSCRIPT_CAP).read_to_end(&mut written)?;
    }
    Ok(written)
}

/// A `tool_result` for this call, at any depth. serde_json limits the depth.
pub(crate) fn has_result(value: &Value, id: &str, errors_only: bool) -> bool {
    match value {
        Value::Object(map) => {
            let here = value["type"] == "tool_result"
                && value["tool_use_id"] == id
                && (!errors_only || value["is_error"] == true);
            here || map.values().any(|v| has_result(v, id, errors_only))
        }
        Value::Array(items) => items.iter().any(|v| has_result(v, id, errors_only)),
        _ => false,
    }
}

/// A marker whose call was answered can never be claimed. Remove it.
fn drop_answered(marker: &Path) {
    let what = match fs::remove_file(marker) {
        Ok(()) => "dropped marker of a call that already has a result".to_owned(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return,
        Err(e) => format!("cannot remove an answered marker ({e})"),
    };
    crate::hook::log(&format!(
        "claude prefix: {what} {}",
        crate::journal::display(marker)
    ));
}

/// Claim the oldest pending marker whose command occurs in the invocation and
/// whose call has no result yet. Without a session, every session's markers are candidates.
pub fn claim(home: &Path, session: Option<&str>, invocation: &[u8]) -> io::Result<Option<Marker>> {
    let pending = pending_root(home);
    let sessions = match session {
        Some(s) => vec![component(s)],
        None => match fs::read_dir(&pending) {
            Ok(entries) => entries
                .filter_map(|e| e.ok()?.file_name().into_string().ok())
                .collect(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        },
    };
    let mut candidates = Vec::new();
    for dir in sessions {
        let folder = pending.join(&dir);
        let entries = match fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        for entry in entries {
            let name = entry?.file_name();
            if let Some(name) = name.to_str().filter(|n| marker_tool(n).is_some())
                && !name.starts_with('.')
            {
                candidates.push((name.to_owned(), dir.clone()));
            }
        }
    }
    candidates.sort();
    for (name, dir) in candidates {
        let from = pending.join(&dir).join(&name);
        let marker: Marker = match fs::read(&from) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(m) => m,
                Err(_) => continue,
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if !matches(invocation, &marker.command) {
            continue;
        }
        if answered(&marker) {
            drop_answered(&from);
            continue;
        }
        let claimed = claimed_root(home).join(&dir);
        crate::journal::private_dir(&claimed)?;
        match fs::rename(&from, claimed.join(&name)) {
            Ok(()) => return Ok(Some(marker)),
            // Another process claimed it first. Try the next one.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn extract_undoes_quoting_and_takes_the_last_segment() {
        let cmd = br#"printf '%s|' "a b" 'c$d' "e'f" && echo"#;
        let mut invocation = b"source x 2>/dev/null || true && { 'eval' 'case x in '\"'\"''\"'\"') ;; esac' 2>/dev/null || :; } && ".to_vec();
        invocation.extend(needle(cmd));
        invocation.extend_from_slice(b" && pwd -P >| /tmp/claude-ab12-cwd");
        assert_eq!(extract(&invocation).as_deref(), Some(cmd.as_slice()));
        assert!(contains(&invocation, &needle(cmd)));
        for odd in [
            b"".as_slice(),
            b"'",
            b"''",
            b"eval 'x' < /dev/null",
            b"a'\"'\"'b",
        ] {
            let mut inv = b"x && ".to_vec();
            inv.extend(needle(odd));
            inv.extend_from_slice(b" && pwd");
            assert_eq!(extract(&inv).as_deref(), Some(odd), "{odd:?}");
        }
        assert_eq!(extract(b"bash hook.sh"), None);
    }

    // Protects claiming: only the one word at Claude Code's fixed end is bare.
    #[test]
    fn bare_command_shape_is_strict() {
        let fixture = include_bytes!("../tests/fixtures/claude-code/bash-invocation-bare.txt");
        let quoted = include_bytes!("../tests/fixtures/claude-code/bash-invocation.txt");
        assert_eq!(bare(fixture), Some(b"ls".as_slice()));
        assert_eq!(bare(quoted), None);
        assert_eq!(extract(fixture).as_deref(), Some(b"ls".as_slice()));
        assert_eq!(
            extract(quoted).as_deref(),
            Some(br#"printf '%s|' "a b" 'c$d' "e'f" && echo"#.as_slice())
        );
        let tail = " < /dev/null && pwd -P >| /tmp/claude-0d8c-cwd";
        let good = format!("x && eval ./wipe.sh{tail}");
        assert_eq!(bare(good.as_bytes()), Some(b"./wipe.sh".as_slice()));
        for bad in [
            "x && eval ls < /dev/null".to_owned(),
            "x && eval ls < /dev/null && pwd -P >| /home/user/cwd-file".to_owned(),
            format!("x && eval ls{tail}\n"),
            format!("x && eval ls{tail} && true"),
            format!("x && eval l's{tail}"),
            format!("x && eval l\"s{tail}"),
            format!("x && eval l\ts{tail}"),
            format!("x && eval {tail}"),
            format!("x && eval  ls{tail}"),
            format!("x & eval ls{tail}"),
            format!("x ; eval ls{tail}"),
            format!("x &&eval ls{tail}"),
        ] {
            assert_eq!(bare(bad.as_bytes()), None, "{bad:?}");
        }
    }

    // Protects capture: only Claude Code's exact cwd file tail may skip a record.
    #[test]
    fn cwd_file_shape_is_strict() {
        let fixture = include_bytes!("../tests/fixtures/claude-code/bash-invocation.txt");
        assert_eq!(cwd_file(fixture).as_deref(), Some("/tmp/claude-f1a7-cwd"));
        let with = |tail: &str| {
            let mut v = b"x && eval 'true' < /dev/null && pwd -P >| ".to_vec();
            v.extend_from_slice(tail.as_bytes());
            cwd_file(&v)
        };
        for hex in ["a", "0d8c", "0123456789abcdef"] {
            let path = format!("/tmp/claude-{hex}-cwd");
            assert_eq!(with(&path).as_deref(), Some(path.as_str()));
        }
        for bad in [
            "/tmp/claude--cwd",
            "/tmp/claude-0123456789abcdef0-cwd",
            "/tmp/claude-0D8C-cwd",
            "/tmp/claude-f1x7-cwd",
            "/tmp/claude-0d8c-cwd\n",
            "/tmp/claude-0d8c-cwd ",
            "/var/tmp/claude-0d8c-cwd",
            "/tmp/sub/claude-0d8c-cwd",
            "tmp/claude-0d8c-cwd",
            "'/tmp/claude-0d8c-cwd'",
            "\"/tmp/claude-0d8c-cwd\"",
        ] {
            assert_eq!(with(bad), None, "{bad:?}");
        }
        // Claude Code leaves out ` < /dev/null` when a command has its own input.
        assert_eq!(
            cwd_file(b"x && eval 'true' && pwd -P >| /tmp/claude-0d8c-cwd").as_deref(),
            Some("/tmp/claude-0d8c-cwd")
        );
        for bad in [
            b"x && eval 'true' < /dev/null && pwd -P > /tmp/claude-0d8c-cwd".as_slice(),
            b"x && eval 'true' < /dev/null >| /tmp/claude-0d8c-cwd",
            b"/tmp/claude-0d8c-cwd",
            // The pattern only inside the agent's quoted command.
            b"x && eval 'true < /dev/null && pwd -P >| /tmp/claude-0d8c-cwd' < /dev/null",
            b"x && eval 'true < /dev/null && pwd -P >| /tmp/claude-0d8c-cwd'",
        ] {
            assert_eq!(cwd_file(bad), None, "{:?}", String::from_utf8_lossy(bad));
        }
    }

    // Protects claiming every live shape, with and without ` < /dev/null`.
    #[test]
    fn fixed_end_reads_every_live_shape() {
        let shapes: [(&[u8], &str, &str); 4] = [
            (
                include_bytes!("../tests/fixtures/claude-code/bash-invocation-heredoc.txt"),
                "cat <<'EOF' > heredoc.txt\nhello\nEOF",
                "/tmp/claude-0e59-cwd",
            ),
            (
                include_bytes!("../tests/fixtures/claude-code/bash-invocation-redirect.txt"),
                "wc -l < story.txt",
                "/tmp/claude-74af-cwd",
            ),
            (
                include_bytes!("../tests/fixtures/claude-code/bash-invocation-bare.txt"),
                "ls",
                "/tmp/claude-a6cb-cwd",
            ),
            (
                include_bytes!("../tests/fixtures/claude-code/bash-invocation.txt"),
                r#"printf '%s|' "a b" 'c$d' "e'f" && echo"#,
                "/tmp/claude-f1a7-cwd",
            ),
        ];
        for (invocation, command, cwd) in shapes {
            let (end, path) = fixed_end(invocation).unwrap();
            assert_eq!(path, cwd);
            let word = if command == "ls" {
                b"ls".to_vec()
            } else {
                quote(command.as_bytes())
            };
            assert!(invocation[..end].ends_with(&word), "{command}");
            assert_eq!(cwd_file(invocation).as_deref(), Some(cwd));
            assert_eq!(extract(invocation).as_deref(), Some(command.as_bytes()));
            assert!(matches(invocation, command), "{command}");
        }
        let hook = include_bytes!("../tests/fixtures/claude-code/hook-invocation.txt");
        assert!(fixed_end(hook).is_none());
    }

    // Protects every claim: a match always means the same command.
    #[test]
    fn quoted_matching_never_confuses_two_commands() {
        const PIECES: [&str; 15] = [
            "a",
            "ls",
            "'",
            "\"",
            " ",
            "<",
            "<<",
            "eval ",
            "&& ",
            "&& eval '",
            "'\"'\"'",
            "\n",
            "\\",
            " < /dev/null",
            " && pwd -P >| /tmp/claude-ab-cwd",
        ];
        const TAILS: [&str; 2] = [
            " < /dev/null && pwd -P >| /tmp/claude-0d8c-cwd",
            " && pwd -P >| /tmp/claude-0d8c-cwd",
        ];
        // xorshift: the same pairs on every run.
        let mut state = 0x5a97a_u64;
        let mut below = move |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n as u64) as usize
        };
        let build = |below: &mut dyn FnMut(usize) -> usize| -> String {
            (0..below(7)).map(|_| PIECES[below(PIECES.len())]).collect()
        };
        for pair in 0..60_000 {
            let ran = build(&mut below);
            // Half the time, cut the other command out of the one that ran,
            // where a confusion would hide.
            let other = if pair % 2 == 0 {
                build(&mut below)
            } else {
                let from = below(ran.len() + 1);
                let to = from + below(ran.len() - from + 1);
                ran[from..to].to_owned()
            };
            let plain = !ran.is_empty()
                && !ran
                    .bytes()
                    .any(|b| b.is_ascii_whitespace() || b == b'\'' || b == b'"');
            let mut words = vec![quote(ran.as_bytes())];
            if plain {
                words.push(ran.clone().into_bytes());
            }
            for word in &words {
                for (tail, end) in TAILS.iter().enumerate() {
                    let mut invocation = b"source s || true && eval ".to_vec();
                    invocation.extend_from_slice(word);
                    invocation.extend_from_slice(end.as_bytes());
                    if matches(&invocation, &other) {
                        assert_eq!(other, ran, "tail {tail}");
                    }
                    // Claude Code sends a bare word only with ` < /dev/null`.
                    if tail == 0 || word != ran.as_bytes() {
                        assert!(matches(&invocation, &ran), "{ran:?} tail {tail}");
                        assert_eq!(extract(&invocation).as_deref(), Some(ran.as_bytes()));
                    }
                }
            }
        }
    }

    // Protects claiming: only a later result for this very call drops a marker.
    #[test]
    fn only_a_later_result_for_this_call_answers_it() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/saqta-tests")
            .join(format!("answered-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("transcript.jsonl");
        let _ = fs::remove_file(&path);
        let result = |id: &str, error: bool| {
            format!(
                "{{\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"tool_use_id\":\"{id}\",\"is_error\":{error}}}]}}}}\n"
            )
        };
        // An older marker has none of the new fields.
        let old: Marker =
            serde_json::from_str(r#"{"tool_use_id":"toolu_a","command":"x"}"#).unwrap();
        assert!(old.transcript.is_none() && old.offset.is_none() && !old.background);
        assert!(!answered(&old));
        let marker = |offset: u64, background: bool| Marker {
            transcript: Some(path.to_str().unwrap().to_owned()),
            offset: Some(offset),
            background,
            tool_use_id: "toolu_a".into(),
            command: "x".into(),
            agent_id: None,
            agent_offset: None,
        };
        assert!(!answered(&marker(0, false)), "no transcript yet");
        let call = "{\"type\":\"tool_use\",\"id\":\"toolu_a\"}\n";
        let mention = "{\"type\":\"text\",\"text\":\"tool_result toolu_a\"}\n";
        let unanswered = [
            call,
            mention,
            &result("toolu_b", true),
            "not json toolu_a\n",
        ]
        .concat();
        fs::write(&path, &unanswered).unwrap();
        assert!(!answered(&marker(0, false)));
        let running = [unanswered.as_str(), &result("toolu_a", false)].concat();
        fs::write(&path, &running).unwrap();
        assert!(answered(&marker(0, false)));
        assert!(!answered(&marker(0, true)), "background only started");
        let length = running.len() as u64;
        assert!(
            !answered(&marker(length, false)),
            "written before the marker"
        );
        assert!(!answered(&marker(length + 100, false)), "a shorter file");
        fs::write(&path, [running, result("toolu_a", true)].concat()).unwrap();
        assert!(answered(&marker(0, true)));
        let mut folder = marker(0, false);
        folder.transcript = Some(dir.to_str().unwrap().to_owned());
        assert!(!answered(&folder));
        fs::remove_file(&path).unwrap();
        fs::remove_dir(&dir).unwrap();
    }

    // Protects the subagent transcript check: only the 2.1.339 layout, only
    // for a plain agent id.
    #[test]
    fn agent_transcript_follows_the_live_layout() {
        assert_eq!(
            agent_transcript("/t/p/0f1e.jsonl", "a0000000000000001").as_deref(),
            Some("/t/p/0f1e/subagents/agent-a0000000000000001.jsonl")
        );
        assert_eq!(agent_transcript("/t/p/0f1e.json", "a1"), None);
        assert_eq!(agent_transcript("/t/p/0f1e.jsonl", "../a1"), None);
        assert_eq!(agent_transcript("/t/p/0f1e.jsonl", ""), None);
    }

    #[test]
    fn component_keeps_real_ids_and_hashes_others() {
        assert_eq!(component("toolu_01ABC"), "toolu_01ABC");
        assert_eq!(
            component("0f1e2d3c-4b5a-4968-8776-655443322110"),
            "0f1e2d3c-4b5a-4968-8776-655443322110"
        );
        for odd in ["", "..", "../x", "a/b", ".hidden"] {
            let c = component(odd);
            assert!(c.starts_with('h') && !c.contains('/'), "{c}");
        }
        assert_eq!(marker_tool(&marker_name(5, "toolu_1")), Some("toolu_1"));
    }
}
