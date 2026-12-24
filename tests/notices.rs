//! A notice reaches the agent once, and looking for one costs the same in a
//! long session as in a new one (decision 0072).
mod common;
use common::*;
use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Output,
    time::Duration,
};

const HELD: &str =
    "[saqta 1] Restored files discarded by a background job (details: saqta show 1)\n";
const FAILED: &str = "[saqta 1] An automatic restore after a background job could not finish. The user can run saqta undo 1 in their own terminal (details: saqta show 1)\n";

fn home(s: &Sandbox) -> PathBuf {
    PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")])
}

fn in_session(s: &Sandbox, p: &Path, session: &str, text: &str, env: &[(&str, &str)]) -> Output {
    let mut c = s.exec(&["--session", session, "-c", text]);
    c.current_dir(p).envs(env.iter().copied());
    let o = run(c);
    assert_success(&o);
    o
}

fn said(s: &Sandbox, p: &Path, session: &str) -> String {
    let o = in_session(s, p, session, "true", &[]);
    String::from_utf8(o.stderr).unwrap()
}

/// Command 1 of the session "server" returns at once. Its background job
/// deletes a person's file `after` this many seconds, and Saqta puts it back.
fn background_job(name: &str, after: &str, env: &[(&str, &str)]) -> (Sandbox, PathBuf) {
    let (mut s, p) = capture_fixture(name);
    s.env.remove(OsStr::new("SAQTA_RULES"));
    let mut c = s.command("git");
    c.current_dir(&p).args(["init", "-q"]);
    assert_success(&run(c));
    fs::write(p.join(".env"), "keep").unwrap();
    let text = format!("(sleep {after}; rm .env) </dev/null >/dev/null 2>&1 &");
    in_session(&s, &p, "server", &text, env);
    (s, p)
}

fn finished(s: &Sandbox) {
    let end = home(s).join("cmd/1/end");
    wait_until(Duration::from_secs(10), || end.exists());
}

/// Exactly once, and never to another session.
fn told_once(s: &Sandbox, p: &Path, notice: &str) {
    assert_eq!(said(s, p, "other"), "");
    assert_eq!(said(s, p, "server"), notice);
    assert_eq!(said(s, p, "server"), "");
    assert_eq!(said(s, p, "other"), "");
    // Nothing is left to look at.
    let left: Vec<_> = fs::read_dir(home(s).join("notices/s-server"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, [".complete"]);
}

#[test]
fn a_background_job_is_told_once() {
    for (fail, notice) in [(None, HELD), (Some("0"), FAILED)] {
        let env = fail.map(|n| ("SAQTA_TEST_FAIL_RESTORE_AFTER", n));
        let (s, p) = background_job("notices-once", ".1", env.as_slice());
        finished(&s);
        told_once(&s, &p, notice);
    }
}

#[test]
fn a_store_without_the_lists_still_tells_it_once() {
    for (fail, notice) in [(None, HELD), (Some("0"), FAILED)] {
        let env = fail.map(|n| ("SAQTA_TEST_FAIL_RESTORE_AFTER", n));
        let (s, p) = background_job("notices-old", ".1", env.as_slice());
        finished(&s);
        fs::remove_dir_all(home(&s).join("notices")).unwrap();
        told_once(&s, &p, notice);
        // A notice that was given stays given.
        fs::remove_dir_all(home(&s).join("notices")).unwrap();
        assert_eq!(said(&s, &p, "server"), "");
    }
}

/// The supervisor of an older Saqta, which started before the update, writes
/// nothing to the lists.
#[test]
fn a_job_that_an_older_saqta_still_runs_is_told_once() {
    let (s, p) = background_job("notices-running", "1", &[]);
    let list = home(&s).join("notices/s-server");
    let _ = fs::remove_dir_all(home(&s).join("notices"));
    assert_eq!(said(&s, &p, "server"), "");
    assert!(list.join("running-1").exists());
    finished(&s);
    let _ = fs::remove_file(list.join("held-1"));
    told_once(&s, &p, HELD);
}

#[test]
fn a_job_whose_hold_was_closed_is_not_told() {
    let (s, p) = background_job("notices-closed", ".1", &[]);
    finished(&s);
    let o = run(s.saqta(&["undo", "1"]));
    assert_success(&o);
    assert_eq!(said(&s, &p, "server"), "");
    assert!(!home(&s).join("notices/s-server/held-1").exists());
}

/// How many files and folders of the store a read-only command opens.
const OPENS: &str = r#"
import ctypes, os, struct, subprocess, sys
saqta, store, session = sys.argv[1:]
libc = ctypes.CDLL(None, use_errno=True)
fd = libc.inotify_init1(os.O_NONBLOCK | os.O_CLOEXEC)
if fd < 0: print('SKIP: inotify unavailable'); sys.exit(0)
IN_OPEN, IN_Q_OVERFLOW = 0x20, 0x4000
for folder, _, _ in list(os.walk(store)):
    if libc.inotify_add_watch(fd, os.fsencode(folder), IN_OPEN) < 0:
        print('SKIP: cannot watch the store'); sys.exit(0)
subprocess.run([saqta, 'exec', '--session', session, 'true'], check=True)
opens = 0
while True:
    try: data = os.read(fd, 1 << 16)
    except BlockingIOError: break
    offset = 0
    while offset < len(data):
        _, mask, _, length = struct.unpack_from('iIII', data, offset)
        offset += 16 + length
        assert not mask & IN_Q_OVERFLOW
        opens += bool(mask & IN_OPEN)
print(opens)
"#;

fn opens(s: &Sandbox, p: &Path, session: &str) -> Option<i64> {
    let mut c = s.command("python3");
    c.args(["-c", OPENS, BIN]).arg(home(s)).arg(session);
    c.current_dir(p);
    let o = run(c);
    assert_success(&o);
    let text = String::from_utf8(o.stdout).unwrap();
    let count = text.trim().parse().ok();
    if count.is_none() {
        note(text);
    }
    count
}

#[test]
fn a_long_session_costs_a_read_only_command_nothing_more() {
    let (s, p) = capture_fixture("notices-long");
    if !python(&s) {
        return;
    }
    for _ in 0..300 {
        assert_eq!(said(&s, &p, "long"), "");
    }
    let Some(long) = opens(&s, &p, "long") else {
        return;
    };
    let new = opens(&s, &p, "new").unwrap();
    println!("files opened: {long} after 300 commands, {new} in a new session");
    assert!(new > 0 && (long - new).abs() <= 10, "{long} and {new}");
}
