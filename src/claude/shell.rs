//! `saqta __claude-shell COMMAND`: the program behind Claude Code's shell prefix.
//!
//! Claude Code starts Bash tool calls and `!` commands directly, and hooks and
//! the status line through `sh -c`. A shell parent therefore means a hook or the
//! status line, which pass through unsupervised. Every other shape runs
//! supervised, so an unknown caller fails toward protection.
use crate::{
    exec::{self, Launch, Prepared},
    hook::log,
    journal::{self, Origin},
    paths,
};
use anyhow::Result;
use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub fn run(args: Vec<OsString>) -> Result<i32> {
    let [command] = args.as_slice() else {
        log(&format!(
            "claude-shell: expected one argument, got {}; ran them unsupervised",
            args.len()
        ));
        if args.is_empty() {
            return Ok(0);
        }
        direct(args);
    };
    let off = std::env::var_os("SAQTA_OFF").is_some_and(|v| v == "1");
    if !off && shell_parent() {
        // Hooks and the status line run as Claude Code runs them without a prefix.
        direct(vec!["/bin/sh".into(), "-c".into(), command.clone()]);
    }
    let argv = vec![shell().into_os_string(), "-c".into(), command.clone()];
    if off {
        direct(argv);
    }
    let session = std::env::var("CLAUDE_CODE_SESSION_ID")
        .ok()
        .filter(|s| !s.is_empty() && !s.contains('\0'));
    let origin = if exec::is_supervised() {
        // A nested call: the outer supervisor already covers this tree.
        Origin::default()
    } else {
        origin(session.as_deref(), command.as_bytes())
    };
    exec::supervise(Launch {
        args: argv,
        session,
        origin,
    })
}

fn direct(argv: Vec<OsString>) -> ! {
    match Prepared::direct(argv) {
        Ok(p) => p.execute(),
        Err(e) => {
            log(&format!("claude-shell: cannot prepare command: {e:#}"));
            crate::sys::write(2, b"[saqta] cannot run this command\n");
            crate::sys::exit(126)
        }
    }
}

/// CLAUDE_CODE_SHELL if it names an executable bash or zsh, else SHELL if it
/// is bash or zsh, else /bin/bash.
fn shell() -> PathBuf {
    let usable = |var: &str| {
        let path = PathBuf::from(std::env::var_os(var)?);
        let name = path.file_name()?.to_str()?;
        (matches!(name, "bash" | "zsh") && path.is_absolute() && executable(&path)).then_some(path)
    };
    usable("CLAUDE_CODE_SHELL")
        .or_else(|| usable("SHELL"))
        .unwrap_or_else(|| "/bin/bash".into())
}

fn executable(path: &Path) -> bool {
    std::ffi::CString::new(path.as_os_str().as_bytes())
        .is_ok_and(|c| crate::sys::executable(&c) && !path.is_dir())
}

/// True when the parent process runs a shell executable.
fn shell_parent() -> bool {
    let Ok(exe) = std::fs::read_link(format!("/proc/{}/exe", crate::sys::parent_pid())) else {
        return false;
    };
    let name = exe.file_name().map(OsStr::as_bytes).unwrap_or_default();
    let name = name.strip_suffix(b" (deleted)").unwrap_or(name);
    matches!(name, b"sh" | b"dash" | b"bash" | b"zsh" | b"busybox")
}

/// Claude's command when a marker matches, else the person's own command.
fn origin(session: Option<&str>, invocation: &[u8]) -> Origin {
    let claimed = paths::home().and_then(|home| super::claim(&home, session, invocation));
    let cwd_file = super::cwd_file(invocation);
    match claimed {
        Ok(Some(marker)) => Origin {
            command: Some(journal::command_text(marker.command.as_bytes())),
            origin: Some("claude".into()),
            tool_use_id: Some(marker.tool_use_id),
            agent_id: marker.agent_id,
            cwd_file,
        },
        Ok(None) => {
            let mut text = b"! ".to_vec();
            text.extend(super::extract(invocation).unwrap_or_else(|| invocation.to_vec()));
            Origin {
                command: Some(journal::command_text(&text)),
                origin: Some("person".into()),
                cwd_file,
                ..Origin::default()
            }
        }
        Err(e) => {
            // Without the markers Saqta can't tell who ran it. Keep the rules.
            log(&format!("claude-shell: cannot read markers: {e}"));
            Origin {
                command: super::extract(invocation).map(|c| journal::command_text(&c)),
                origin: Some("claude".into()),
                cwd_file,
                ..Origin::default()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::journal::{COMMAND_CAP, Origin, command_text, decode};

    #[test]
    fn origin_argument_stays_small_for_any_command() {
        // Encoding turns one byte into at most three, and JSON escapes only
        // the quote and backslash that encoding leaves alone.
        for byte in [0x01u8, b'"', b'\\', b'%', b'\n', 0xff, b'a'] {
            let command = vec![byte; 200_000];
            let origin = Origin {
                command: Some(command_text(&command)),
                origin: Some("person".into()),
                tool_use_id: Some("toolu_".repeat(20)),
                agent_id: Some("a".repeat(64)),
                cwd_file: Some("/tmp/claude-0123456789abcdef-cwd".into()),
            };
            let argument = serde_json::to_string(&origin).unwrap();
            assert!(argument.len() < 32 * 1024, "{byte}: {}", argument.len());
        }
    }

    #[test]
    fn command_text_cuts_on_a_character_boundary() {
        let mut command = vec![b'x'; COMMAND_CAP - 1];
        command.extend("λλ".as_bytes());
        let text = decode(&command_text(&command)).unwrap();
        let kept = &text[..text.len() - " ... (4099 bytes)".len()];
        assert_eq!(kept.len(), COMMAND_CAP - 1);
        assert!(std::str::from_utf8(&text).is_ok());
        assert!(text.ends_with(b" ... (4099 bytes)"));
        assert_eq!(command_text(b"printf '%s'"), "printf '%25s'");
    }
}
