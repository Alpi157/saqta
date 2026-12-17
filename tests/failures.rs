//! Saqta's own failures after a command starts (decisions 0050 and 0051).
//! Each test reproduces one failure, with a permission error where a normal
//! user can make one, and with debug-only fault injection so it also runs
//! as root.
#![cfg(debug_assertions)]
mod common;
use common::*;
use serde_json::Value;
use std::{
    ffi::OsStr,
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Output,
};

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}
fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}
fn home(s: &Sandbox) -> PathBuf {
    PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")])
}
fn git(s: &Sandbox, p: &Path, args: &[&str]) {
    let mut c = s.command("git");
    c.current_dir(p).arg("--no-optional-locks").args(args);
    assert_success(&run(c));
}
/// A Git repository with the automatic restore rules on.
fn fixture(name: &str) -> (Sandbox, PathBuf) {
    let (mut s, p) = capture_fixture(name);
    s.env.remove(OsStr::new("SAQTA_RULES"));
    git(&s, &p, &["init", "-q"]);
    git(&s, &p, &["config", "user.name", "Saqta"]);
    git(&s, &p, &["config", "user.email", "saqta@example.invalid"]);
    fs::write(p.join("README"), "committed\n").unwrap();
    git(&s, &p, &["add", "."]);
    git(&s, &p, &["commit", "-qm", "initial"]);
    let config = PathBuf::from(&s.env[OsStr::new("HOME")]).join(".config/saqta");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        "release_without_terminal = true\n",
    )
    .unwrap();
    (s, p)
}
/// Root ignores folder permissions, so the permission-based variants need
/// a normal user.
fn root_user(p: &Path) -> bool {
    let root = fs::metadata(p).unwrap().uid() == 0;
    if root {
        note("SKIP: running as root, which ignores folder permissions");
    }
    root
}
fn chmod(p: &Path, mode: u32) {
    fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
}
fn exec_with(s: &Sandbox, p: &Path, text: &str, env: &[(&str, &str)]) -> Output {
    let mut c = s.exec(&["-c", text]);
    c.current_dir(p);
    for (key, value) in env {
        c.env(key, value);
    }
    run(c)
}
fn saqta(s: &Sandbox, args: &[&str]) -> Output {
    run(s.saqta(args))
}
fn show_text(s: &Sandbox, id: u64) -> String {
    let o = saqta(s, &["show", &id.to_string()]);
    assert_success(&o);
    out(&o)
}
/// The `saqta ...` command a refusal names, in backticks.
fn named_command(o: &Output) -> Vec<String> {
    let text = err(o);
    let start = text
        .find("`saqta ")
        .unwrap_or_else(|| panic!("no command named: {text}"));
    let rest = &text[start + 1..];
    let end = rest.find('`').unwrap();
    rest[..end].split(' ').skip(1).map(str::to_owned).collect()
}
/// Every file's content under `dir`.
fn contents(dir: &Path) -> Vec<Vec<u8>> {
    let mut found = Vec::new();
    let Ok(m) = fs::symlink_metadata(dir) else {
        return found;
    };
    if m.is_file() {
        found.push(fs::read(dir).unwrap());
    } else if m.is_dir() {
        for entry in fs::read_dir(dir).unwrap() {
            found.extend(contents(&entry.unwrap().path()));
        }
    }
    found
}
/// Content in an undo recovery folder of command `id`.
fn recovered(s: &Sandbox, id: u64) -> Vec<Vec<u8>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(home(s).join("q/main")).unwrap() {
        let entry = entry.unwrap();
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(&format!("undo-{id}-"))
        {
            found.extend(contents(&entry.path()));
        }
    }
    found
}

// ---------------------------------------------------------------- P1

fn unknown_post_state(s: &Sandbox, p: &Path, inject: bool) {
    fs::create_dir(p.join("locked")).unwrap();
    fs::write(p.join("locked/notes.txt"), "one\n").unwrap();
    let o = if inject {
        exec_with(
            s,
            p,
            "echo two > locked/notes.txt",
            &[("SAQTA_TEST_SNAPSHOT_FAIL", "locked/notes.txt")],
        )
    } else {
        exec_with(s, p, "echo two > locked/notes.txt; chmod 600 locked", &[])
    };
    if !inject {
        chmod(&p.join("locked"), 0o700);
    }
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let shown = show_text(s, 1);
    assert!(
        shown.contains("warning: post-state unknown: ") && shown.contains("locked/notes.txt"),
        "{shown}"
    );
    assert!(!shown.contains("journal error"), "{shown}");
    let o = undo(s, 1);
    assert!(!o.status.success());
    assert!(
        err(&o).contains("refusing to overwrite newer work"),
        "{}",
        err(&o)
    );
    let next = named_command(&o);
    assert_eq!(next, ["undo", "1", "--force"], "{}", err(&o));
    let args: Vec<&str> = next.iter().map(String::as_str).collect();
    assert_success(&saqta(s, &args));
    assert_eq!(fs::read(p.join("locked/notes.txt")).unwrap(), b"one\n");
    assert!(recovered(s, 1).contains(&b"two\n".to_vec()));
}

#[test]
fn unreadable_post_state_keeps_the_exit_status_and_undo_with_force() {
    let (s, p) = fixture("fail-unknown-post");
    if root_user(&p) {
        return;
    }
    unknown_post_state(&s, &p, false);
}

#[test]
fn injected_unknown_post_state_keeps_the_exit_status_and_undo_with_force() {
    let (s, p) = fixture("fail-unknown-post-injected");
    unknown_post_state(&s, &p, true);
}

// ---------------------------------------------------------------- P2

fn hold_under_unknown_post_state(s: &Sandbox, p: &Path, inject: bool) {
    for name in ["u1.txt", "u2.txt", "u3.txt"] {
        fs::write(p.join(name), format!("{name} draft\n")).unwrap();
    }
    let text = "rm u1.txt u2.txt u3.txt; mkdir newdir; echo x > newdir/f";
    let o = if inject {
        exec_with(s, p, text, &[("SAQTA_TEST_SNAPSHOT_FAIL", "newdir/f")])
    } else {
        exec_with(s, p, &format!("{text}; chmod 600 newdir"), &[])
    };
    if !inject {
        chmod(&p.join("newdir"), 0o700);
    }
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    for name in ["u1.txt", "u2.txt", "u3.txt"] {
        assert_eq!(
            fs::read_to_string(p.join(name)).unwrap(),
            format!("{name} draft\n")
        );
    }
    let o = saqta(s, &["status"]);
    assert_success(&o);
    assert!(out(&o).contains("open hold: 1"), "{}", out(&o));
    let o = saqta(s, &["dismiss", "1"]);
    assert_success(&o);
}

#[test]
fn hold_completes_when_another_path_is_unreadable() {
    let (s, p) = fixture("fail-hold-unknown");
    if root_user(&p) {
        return;
    }
    hold_under_unknown_post_state(&s, &p, false);
}

#[test]
fn hold_completes_when_another_post_state_is_injected_unknown() {
    let (s, p) = fixture("fail-hold-unknown-injected");
    hold_under_unknown_post_state(&s, &p, true);
}

// ------------------------------------------------- incomplete effect log

#[test]
fn incomplete_log_needs_force_and_lists_unnamed_kept_copies() {
    let (s, p) = capture_fixture("fail-incomplete-log");
    fs::write(p.join("a"), "first\n").unwrap();
    fs::write(p.join("b"), "second\n").unwrap();
    let o = exec_with(
        &s,
        &p,
        "rm a; rm b",
        &[("SAQTA_TEST_EFFECT_WRITE_FAIL", "2")],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(show_text(&s, 1).contains("journal error: the effect log may be incomplete"));
    let o = undo(&s, 1);
    assert!(!o.status.success());
    assert!(err(&o).contains("may be incomplete"), "{}", err(&o));
    let next = named_command(&o);
    assert_eq!(next, ["undo", "1", "--force"], "{}", err(&o));
    let args: Vec<&str> = next.iter().map(String::as_str).collect();
    let o = saqta(&s, &args);
    assert_success(&o);
    assert_eq!(fs::read(p.join("a")).unwrap(), b"first\n");
    // b's effect never reached the log: its kept copy stays in the store,
    // listed for the person.
    let text = out(&o);
    let listed: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("kept copy not named by any effect"))
        .collect();
    assert_eq!(listed.len(), 1, "{}", out(&o));
    let copy = listed[0].rsplit(": ").next().unwrap();
    assert_eq!(fs::read(copy).unwrap(), b"second\n");
}

// ------------------------------------------- failed automatic restores

fn drafts(p: &Path) {
    for name in ["u1.txt", "u2.txt", "u3.txt"] {
        fs::write(p.join(name), format!("{name} draft\n")).unwrap();
    }
}
fn assert_drafts(p: &Path) {
    for name in ["u1.txt", "u2.txt", "u3.txt"] {
        assert_eq!(
            fs::read_to_string(p.join(name)).unwrap(),
            format!("{name} draft\n")
        );
    }
}
/// Run the command a refusal names and return its output.
fn follow(s: &Sandbox, refusal: &Output) -> Output {
    let next = named_command(refusal);
    let args: Vec<&str> = next.iter().map(String::as_str).collect();
    saqta(s, &args)
}

#[test]
fn restore_that_fails_before_changing_anything_leaves_no_hold() {
    let (s, p) = fixture("fail-hold-before");
    drafts(&p);
    let o = exec_with(
        &s,
        &p,
        "rm u1.txt u2.txt u3.txt",
        &[("SAQTA_TEST_HOLD_RACE", "1")],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    for name in ["u1.txt", "u2.txt", "u3.txt", "saqta undo 1"] {
        assert!(err(&o).contains(name), "{}", err(&o));
    }
    assert!(!home(&s).join("holds/1").exists());
    assert!(show_text(&s, 1).contains("automatic restore: automatic restore did not start"));
    // The race left a newer u1.txt: plain undo refuses and names --force,
    // which puts back all three and keeps the newer version.
    let o = undo(&s, 1);
    assert!(
        err(&o).contains("refusing to overwrite newer work"),
        "{}",
        err(&o)
    );
    assert_eq!(named_command(&o), ["undo", "1", "--force"]);
    assert_success(&follow(&s, &o));
    assert_drafts(&p);
    assert!(recovered(&s, 1).contains(&b"newer\n".to_vec()));
    let o = saqta(&s, &["gc", "--json"]);
    assert_success(&o);
    let report: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(report["deferred"].is_null(), "{report}");
    assert!(home(&s).join("last-gc").exists());
}

fn partway(name: &str) -> (Sandbox, PathBuf) {
    let (s, p) = fixture(name);
    drafts(&p);
    let o = exec_with(
        &s,
        &p,
        "rm u1.txt u2.txt u3.txt",
        &[("SAQTA_TEST_FAIL_RESTORE_AFTER", "1")],
    );
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert!(err(&o).contains("saqta undo 1 --resume"), "{}", err(&o));
    // The restore runs newest effect first: u3.txt is back, the others not.
    assert_eq!(
        fs::read_to_string(p.join("u3.txt")).unwrap(),
        "u3.txt draft\n"
    );
    assert!(!p.join("u1.txt").exists());
    assert!(show_text(&s, 1).contains("stopped partway"));
    (s, p)
}

#[test]
fn restore_that_fails_partway_resumes() {
    let (s, p) = partway("fail-hold-partway");
    let o = saqta(&s, &["dismiss", "1"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("--resume --force"), "{}", err(&o));
    assert_eq!(named_command(&o), ["undo", "1", "--resume"]);
    assert_success(&follow(&s, &o));
    assert_drafts(&p);
    assert!(out(&saqta(&s, &["status"])).contains("open hold: 1"));
    assert_success(&saqta(&s, &["dismiss", "1"]));
}

#[test]
fn resume_over_newer_work_refuses_and_force_keeps_both() {
    let (s, p) = partway("fail-hold-partway-newer");
    fs::write(p.join("u1.txt"), "hand\n").unwrap();
    let o = saqta(&s, &["release", "1"]);
    assert!(!o.status.success());
    assert_eq!(named_command(&o), ["undo", "1", "--resume"]);
    let o = follow(&s, &o);
    assert!(!o.status.success());
    assert!(
        err(&o).contains("after the automatic restore of command 1 started"),
        "{}",
        err(&o)
    );
    assert_eq!(named_command(&o), ["undo", "1", "--resume", "--force"]);
    let o = follow(&s, &o);
    assert_success(&o);
    assert_drafts(&p);
    assert!(contents(&home(&s).join("holds/1/restore")).contains(&b"hand\n".to_vec()));
    assert_success(&saqta(&s, &["dismiss", "1"]));
}

fn background_failure(fail_after: &str) {
    let (s, p) = fixture("fail-background");
    drafts(&p);
    let mut c = s.exec(&[
        "--session",
        "server",
        "-c",
        "(sleep .2; rm u1.txt u2.txt u3.txt) </dev/null >/dev/null 2>&1 &",
    ]);
    c.current_dir(&p)
        .env("SAQTA_TEST_FAIL_RESTORE_AFTER", fail_after);
    assert_success(&run(c));
    let marker = home(&s).join("cmd/1/restore-failed");
    wait_until(std::time::Duration::from_secs(10), || marker.exists());
    let exit = if fail_after == "0" {
        "saqta undo 1"
    } else {
        "saqta undo 1 --resume"
    };
    let mut c = s.exec(&["--session", "server", "true"]);
    c.current_dir(&p);
    let o = run(c);
    assert_success(&o);
    assert_eq!(
        err(&o),
        format!(
            "[saqta 1] An automatic restore after a background job could not finish. The user can run {exit} in their own terminal (details: saqta show 1)\n"
        )
    );
    let o = saqta(&s, &["status"]);
    assert!(out(&o).contains(exit), "{}", out(&o));
    let mut c = s.exec(&["--session", "server", "true"]);
    c.current_dir(&p);
    let o = run(c);
    assert_eq!(err(&o), "");
    let args: Vec<&str> = exit.split(' ').skip(1).collect();
    assert_success(&saqta(&s, &args));
    assert_drafts(&p);
}

#[test]
fn background_restore_that_fails_before_changing_anything_is_noticed() {
    background_failure("0");
}

#[test]
fn background_restore_that_fails_partway_is_noticed() {
    background_failure("1");
}

// Keep the helpers used by later sections reachable from the first ones.
#[allow(dead_code)]
fn log_json(s: &Sandbox) -> Value {
    let o = saqta(s, &["log", "--json", "-n", "1000"]);
    assert_success(&o);
    serde_json::from_slice(&o.stdout).unwrap()
}
