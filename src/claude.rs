//! Claude Code integration: the shell prefix, the hooks, and installation.
//!
//! Claude Code runs every shell command through `CLAUDE_CODE_SHELL_PREFIX` with
//! one argument: its whole invocation, which contains the agent's command as
//! `eval '<command>' < /dev/null`, or as `eval <word> < /dev/null` when one
//! word needs no quoting. The PreToolUse hook leaves a marker with the
//! agent's command, and the prefix claims it to tell Claude's commands from the
//! person's own `!` commands, which fire no hook.
pub mod hook;
pub mod install;
pub mod shell;

use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Markers older than this are pruned by the hook.
pub const MARKER_TTL_NS: u64 = 3600 * 1_000_000_000;

/// What Claude Code appends after the command, before its cwd file path.
const TAIL: &[u8] = b" < /dev/null && pwd -P >| ";

#[derive(Debug, Serialize, Deserialize)]
pub struct Marker {
    pub tool_use_id: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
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

/// A command Claude Code passed without quotes: the one word right before its
/// fixed tail. Reading it off the end works whatever characters Claude Code
/// leaves unquoted. The word has no whitespace and no quote, so it is never a
/// piece of a longer or quoted command.
pub fn bare(invocation: &[u8]) -> Option<&[u8]> {
    let path = cwd_file(invocation)?;
    let rest = invocation[..invocation.len() - path.len()].strip_suffix(TAIL)?;
    let space = rest.iter().rposition(u8::is_ascii_whitespace)?;
    let (head, word) = rest.split_at(space + 1);
    let plain = !word.is_empty() && !word.contains(&b'\'') && !word.contains(&b'"');
    (plain && head.ends_with(b"&& eval ")).then_some(word)
}

/// True when the invocation runs exactly this command, bare or quoted. The
/// full needle is compared only where `eval '` starts, so a long command costs
/// one linear scan, not a quadratic one.
pub fn matches(invocation: &[u8], command: &str) -> bool {
    if bare(invocation) == Some(command.as_bytes()) {
        return true;
    }
    let needle = needle(command.as_bytes());
    let open = &needle[..6];
    invocation
        .windows(open.len())
        .enumerate()
        .any(|(i, w)| w == open && invocation[i..].starts_with(&needle))
}

/// The file Claude Code names in its fixed invocation tail,
/// ` < /dev/null && pwd -P >| /tmp/claude-<hex>-cwd`. Claude Code appends the
/// tail after the agent's command, so the agent can't produce it. The
/// shape is strict: anything else is None, and the file is recorded as usual.
pub fn cwd_file(invocation: &[u8]) -> Option<String> {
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
    if !head.ends_with(TAIL) {
        return None;
    }
    let path = &invocation[invocation.len() - (PREFIX.len() + digits + 4)..];
    String::from_utf8(path.to_vec()).ok()
}

/// The command in an invocation: the bare word at the fixed end, else the last
/// `eval '...' < /dev/null` with Claude Code's quoting undone. None when
/// neither parses.
pub fn extract(invocation: &[u8]) -> Option<Vec<u8>> {
    if let Some(word) = bare(invocation) {
        return Some(word.to_vec());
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

fn unquote_until_redirect(rest: &[u8]) -> Option<Vec<u8>> {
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
        return rest[i + 1..].starts_with(b" < /dev/null").then_some(out);
    }
}

/// Claim the oldest pending marker whose command occurs in the invocation.
/// Without a session, every session's markers are candidates.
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
        for bad in [
            b"x && eval 'true' < /dev/null && pwd -P > /tmp/claude-0d8c-cwd".as_slice(),
            b"x && eval 'true' && pwd -P >| /tmp/claude-0d8c-cwd",
            b"x && eval 'true' < /dev/null >| /tmp/claude-0d8c-cwd",
            b"/tmp/claude-0d8c-cwd",
            // The pattern only inside the agent's quoted command.
            b"x && eval 'true < /dev/null && pwd -P >| /tmp/claude-0d8c-cwd' < /dev/null",
            b"x && eval 'true < /dev/null && pwd -P >| /tmp/claude-0d8c-cwd'",
        ] {
            assert_eq!(cwd_file(bad), None, "{:?}", String::from_utf8_lossy(bad));
        }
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
