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
/// Each file's name and bytes under `root`, without times.
fn files(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut found = std::collections::BTreeMap::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        let name = path.strip_prefix(root).unwrap().to_path_buf();
        if path.is_dir() {
            for (inner, bytes) in files(&path) {
                found.insert(name.join(inner), bytes);
            }
        } else {
            found.insert(name, fs::read(&path).unwrap());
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
    // The other path's post-state is recorded as unknown, with its reason.
    let shown = show_text(s, 1);
    assert!(
        shown
            .lines()
            .any(|l| l.starts_with("warning: post-state unknown: ") && l.contains("newdir/f")),
        "{shown}"
    );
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
    // The restore fails as a whole, before its first step. A race on one
    // path no longer does that: the hold leaves that path out (decision
    // 0066, `a_path_that_changes_under_the_plan_is_left_out`).
    let o = exec_with(
        &s,
        &p,
        "rm u1.txt u2.txt u3.txt",
        &[("SAQTA_TEST_FAIL_RESTORE_AFTER", "0")],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    for name in ["u1.txt", "u2.txt", "u3.txt", "saqta undo 1"] {
        assert!(err(&o).contains(name), "{}", err(&o));
    }
    assert!(!home(&s).join("holds/1").exists());
    assert!(show_text(&s, 1).contains("automatic restore: automatic restore did not start"));
    // A newer u1.txt appears, as the race left one: plain undo refuses and
    // names --force, which puts back all three and keeps the newer version.
    fs::write(p.join("u1.txt"), "newer\n").unwrap();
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

/// A foreground restore that failed before changing anything: the agent had
/// the message, so status lists the exit until the command is undone, and
/// the session's next command prints no notice.
#[test]
fn a_foreground_restore_that_failed_before_is_listed_until_undone() {
    let (s, p) = fixture("fail-hold-before-status");
    drafts(&p);
    let session = |text: &str, env: &[(&str, &str)]| {
        let mut c = s.exec(&["--session", "agent", "-c", text]);
        c.current_dir(&p);
        for (key, value) in env {
            c.env(key, value);
        }
        run(c)
    };
    let o = session(
        "rm u1.txt u2.txt u3.txt",
        &[("SAQTA_TEST_FAIL_RESTORE_AFTER", "0")],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(
        err(&o).contains("could not put back 3 files"),
        "{}",
        err(&o)
    );
    let status = status_text(&s);
    assert!(
        status.contains(
            "automatic restore could not finish: command 1 (run saqta undo 1 in your own terminal)"
        ),
        "{status}"
    );
    let o = session("true", &[]);
    assert_success(&o);
    assert_eq!(err(&o), "");
    // Nothing changed since, so the undo that status names is enough.
    assert_success(&saqta(&s, &["undo", "1"]));
    assert_drafts(&p);
    let status = status_text(&s);
    assert!(!status.contains("saqta undo 1"), "{status}");
}

/// Q3, the race the two tests above used to fail a whole restore with: a
/// path changes between the hold's plan and its first write. The hold plans
/// again without it and puts back the others. The message names the path,
/// and `saqta undo --force` brings its old version back and keeps the newer.
#[test]
fn a_path_that_changes_under_the_plan_is_left_out() {
    let (s, p) = fixture("hold-race-leaves-one-out");
    drafts(&p);
    let o = exec_with(
        &s,
        &p,
        "rm u1.txt u2.txt u3.txt",
        &[("SAQTA_TEST_HOLD_RACE", "1")],
    );
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    let text = err(&o);
    assert!(
        text.starts_with("[saqta 1] Restored 2 untracked user files that this command discarded:\n  u2.txt, u3.txt\n"),
        "{text}"
    );
    assert!(
        text.contains(
            " Not put back: u1.txt: changed after the command. The user can run saqta undo 1 --force: it puts the old versions back too and keeps every newer one. Details: saqta show 1.\n"
        ),
        "{text}"
    );
    assert_eq!(text.lines().count(), 5, "{text}");
    assert_eq!(fs::read_to_string(p.join("u1.txt")).unwrap(), "newer\n");
    for name in ["u2.txt", "u3.txt"] {
        assert_eq!(
            fs::read_to_string(p.join(name)).unwrap(),
            format!("{name} draft\n")
        );
    }
    let shown = show_text(&s, 1);
    assert!(
        shown.contains("automatic restore: the automatic restore left 1 path(s) as they are: ")
            && shown.contains("u1.txt (changed after the command)"),
        "{shown}"
    );
    assert!(status_text(&s).contains("open hold: 1 "));
    // Plain undo still refuses as a whole over the changed path.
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
}

/// Q3's limit: when another path changes under every new plan, the restore
/// gives up after a few plans and ends as one that could not start.
/// Nothing was put back, and undo --force brings all of it back.
#[test]
fn a_restore_gives_up_when_paths_keep_changing_under_its_plans() {
    let (s, p) = fixture("hold-race-limit");
    let names: Vec<String> = (1..=6).map(|i| format!("u{i}.txt")).collect();
    for name in &names {
        fs::write(p.join(name), format!("{name} draft\n")).unwrap();
    }
    let o = exec_with(
        &s,
        &p,
        &format!("rm {}", names.join(" ")),
        &[("SAQTA_TEST_HOLD_RACE", "always")],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(
        err(&o).contains("could not put back 6 files"),
        "{}",
        err(&o)
    );
    assert!(!home(&s).join("holds/1").exists());
    // One path changed under the first plan and under each of three more.
    let newer = |name: &String| fs::read_to_string(p.join(name)).ok() == Some("newer\n".into());
    assert_eq!(names.iter().filter(|name| newer(name)).count(), 4);
    assert_eq!(names.iter().filter(|name| p.join(name).exists()).count(), 4);
    assert_success(&saqta(&s, &["undo", "1", "--force"]));
    for name in &names {
        assert_eq!(
            fs::read_to_string(p.join(name)).unwrap(),
            format!("{name} draft\n")
        );
    }
    assert_eq!(
        recovered(&s, 1)
            .iter()
            .filter(|kept| kept.as_slice() == b"newer\n")
            .count(),
        4
    );
}

/// A real failure, no injection: the command deletes files in d2, then in
/// d1, then makes d1 read-only. The restore runs newest effect first, so its
/// first step fails in d1. Nothing changed, but the step began, so the
/// restore stays pending and its messages don't claim files were put back.
#[test]
fn a_restore_whose_first_step_fails_says_it_may_have_put_back_files() {
    let (s, p) = fixture("fail-hold-first-step");
    if root_user(&p) {
        return;
    }
    for (dir, name) in [("d1", "a.txt"), ("d1", "b.txt"), ("d2", "c.txt")] {
        fs::create_dir_all(p.join(dir)).unwrap();
        fs::write(p.join(dir).join(name), format!("{name} draft\n")).unwrap();
    }
    let o = exec_with(
        &s,
        &p,
        "rm d2/c.txt; rm d1/a.txt d1/b.txt; chmod 500 d1",
        &[],
    );
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert!(err(&o).contains("may have put back"), "{}", err(&o));
    assert!(!err(&o).contains("after putting back"), "{}", err(&o));
    for name in ["d1/a.txt", "d1/b.txt", "d2/c.txt"] {
        assert!(!p.join(name).exists(), "{name}");
    }
    let hold = home(&s).join("holds/1");
    assert!(hold.join("plan").exists() && !hold.join("ready").exists());
    let shown = show_text(&s, 1);
    assert!(shown.contains("may have put back some files"), "{shown}");
    assert!(!shown.contains("after changing files"), "{shown}");
    let o = saqta(&s, &["dismiss", "1"]);
    assert!(!o.status.success());
    assert!(!err(&o).contains("after changing files"), "{}", err(&o));
    assert_eq!(named_command(&o), ["undo", "1", "--resume"]);
    let o = saqta(&s, &["undo", "1", "--resume"]);
    assert!(!o.status.success(), "{}", out(&o));
    assert!(err(&o).contains("Permission denied"), "{}", err(&o));
    chmod(&p.join("d1"), 0o700);
    assert_success(&saqta(&s, &["undo", "1", "--resume"]));
    for (dir, name) in [("d1", "a.txt"), ("d1", "b.txt"), ("d2", "c.txt")] {
        assert_eq!(
            fs::read_to_string(p.join(dir).join(name)).unwrap(),
            format!("{name} draft\n")
        );
    }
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

// --------------------------------------------- store-wide passes (E, F, G)

/// Make command `id` look `days` old.
fn age(s: &Sandbox, id: u64, days: u64) {
    let path = home(s).join(format!("cmd/{id}/meta"));
    let mut meta: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    meta["start_ns"] = Value::from(now - days * 86_400_000_000_000);
    fs::write(path, serde_json::to_vec(&meta).unwrap()).unwrap();
}
fn gc_json(s: &Sandbox, args: &[&str]) -> Value {
    let mut all = vec!["gc", "--json"];
    all.extend_from_slice(args);
    let o = saqta(s, &all);
    assert_success(&o);
    serde_json::from_slice(&o.stdout).unwrap()
}
fn status_text(s: &Sandbox) -> String {
    let o = saqta(s, &["status"]);
    assert_success(&o);
    out(&o)
}
fn commands(s: &Sandbox) -> Vec<u64> {
    let mut ids: Vec<u64> = fs::read_dir(home(s).join("cmd"))
        .unwrap()
        .filter_map(|e| e.unwrap().file_name().to_str()?.parse().ok())
        .collect();
    ids.sort_unstable();
    ids
}
/// The recovery folder of the unfinished undo of `id`.
fn backup(s: &Sandbox, id: u64) -> PathBuf {
    fs::read_dir(home(s).join("q/main"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .as_encoded_bytes()
                .starts_with(format!("undo-{id}-").as_bytes())
        })
        .unwrap()
}

fn damaged_store(cut_last_byte: bool) {
    let (s, p) = capture_fixture("fail-damaged");
    for name in ["a1", "a2", "a3", "b", "c", "d"] {
        fs::write(p.join(name), format!("{name}\n")).unwrap();
    }
    for text in ["rm a1 a2 a3", "rm b", "rm c", "rm d", "true", "true"] {
        assert_success(&script(&s, &p, text));
    }
    for id in 1..=4 {
        age(&s, id, 10);
    }
    let effects = home(&s).join("cmd/1/effects.log");
    let mut bytes = fs::read(&effects).unwrap();
    if cut_last_byte {
        bytes.pop();
    } else {
        let lines: Vec<&[u8]> = bytes.split(|&b| b == b'\n').collect();
        assert!(lines.len() >= 4, "three effect lines");
        let mut damaged = Vec::new();
        for (n, line) in lines.iter().enumerate() {
            damaged.extend_from_slice(if n == 1 { b"not an effect" } else { line });
            if n + 1 < lines.len() {
                damaged.push(b'\n');
            }
        }
        bytes = damaged;
    }
    fs::write(&effects, bytes).unwrap();
    fs::write(home(&s).join("cmd/2/meta"), b"not json\n").unwrap();

    let o = saqta(&s, &["log", "--json"]);
    assert_success(&o);
    let log: Value = serde_json::from_slice(&o.stdout).unwrap();
    let entry = |id: u64| {
        log.as_array()
            .unwrap()
            .iter()
            .find(|v| v["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(entry(2)["status"], "damaged");
    assert!(entry(2)["damaged"].as_str().unwrap().contains("cmd/2/meta"));
    assert_eq!(entry(1)["status"], "damaged", "{}", entry(1));
    assert!(
        entry(1)["damaged"]
            .as_str()
            .unwrap()
            .contains("effects.log"),
        "{}",
        entry(1)
    );
    for id in 3..=6 {
        assert_ne!(entry(id)["status"], "damaged", "{log}");
    }
    let text = out(&saqta(&s, &["log"]));
    assert!(text.contains("damaged: "), "{text}");
    let status = status_text(&s);
    assert!(
        status.contains("damaged record, kept: command 2: "),
        "{status}"
    );

    let report = gc_json(&s, &["--older-than", "7d"]);
    let damaged: Vec<u64> = report["damaged"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["id"].as_u64().unwrap())
        .collect();
    assert!(damaged.contains(&2), "{report}");
    assert!(report["errors"].as_array().unwrap().is_empty(), "{report}");
    assert!(home(&s).join("cmd/1").exists() && home(&s).join("cmd/2").exists());
    assert!(!home(&s).join("cmd/3").exists(), "{report}");
    assert!(damaged.contains(&1), "{report}");
    assert!(home(&s).join("last-gc").exists());
    assert!(!home(&s).join("last-rotation-error").exists());
    assert!(show_text(&s, 4).contains("rm d"));
    assert_success(&saqta(&s, &["undo", "4"]));
    assert_eq!(fs::read_to_string(p.join("d")).unwrap(), "d\n");
}

#[test]
fn damaged_records_are_skipped_kept_and_reported() {
    damaged_store(false);
}

#[test]
fn a_cut_effects_log_never_stops_a_store_wide_pass() {
    damaged_store(true);
}

/// A manual undo stops with a move planned: put f0, which the command moved
/// over, back at f1. A person then saves f0. The plain resume refuses before
/// changing anything and names `--resume --force`. That plans the rename
/// again, as a fresh `undo --force` would: the save goes to the recovery
/// folder, a copy of it goes back to f1, and the original f0 comes back
/// (decision 0052).
#[test]
fn a_resumed_undo_whose_move_source_was_replaced_needs_force_and_keeps_both() {
    let (s, p) = capture_fixture("fail-undo-replaced-source");
    fs::write(p.join("f0"), "original f0\n").unwrap();
    fs::write(p.join("f1"), "original f1\n").unwrap();
    assert_success(&script(&s, &p, "mv f1 f0; echo agent > f1"));
    let mut c = s.saqta(&["undo", "1"]);
    c.env("SAQTA_TEST_FAIL_RESTORE_AFTER", "1");
    let o = run(c);
    assert!(!o.status.success(), "{}", out(&o));
    // The create is undone; the move of f0 back to f1 is planned.
    assert!(!p.join("f1").exists());
    assert_eq!(fs::read_to_string(p.join("f0")).unwrap(), "original f1\n");
    fs::write(p.join(".f0.tmp"), "hand\n").unwrap();
    fs::rename(p.join(".f0.tmp"), p.join("f0")).unwrap();
    let before = files(&p);
    let o = saqta(&s, &["undo", "1", "--resume"]);
    assert!(!o.status.success(), "{}", out(&o));
    assert!(err(&o).contains("kept both versions"), "{}", err(&o));
    assert!(
        err(&o).contains(&format!("\n{}\n", p.join("f0").display())),
        "{}",
        err(&o)
    );
    assert_eq!(named_command(&o), ["undo", "1", "--resume", "--force"]);
    assert_eq!(files(&p), before, "the refusal changed nothing");
    let o = follow(&s, &o);
    assert_success(&o);
    assert!(!out(&o).contains("as it is"), "{}", out(&o));
    assert!(out(&o).contains("reversed renames: 1"), "{}", out(&o));
    assert_eq!(fs::read_to_string(p.join("f0")).unwrap(), "original f0\n");
    assert_eq!(fs::read_to_string(p.join("f1")).unwrap(), "hand\n");
    let kept = recovered(&s, 1);
    for version in ["hand\n", "agent\n"] {
        assert!(kept.contains(&version.as_bytes().to_vec()), "{version}");
    }
}

/// As above, but the person deletes f0 instead of saving it. The plain
/// resume refuses before changing anything. `--resume --force` plans the
/// rename again: what it moved is gone, so it leaves f1 as it is, says so
/// and doesn't count the rename as reversed (decision 0052).
#[test]
fn a_resumed_undo_whose_move_source_was_deleted_needs_force() {
    let (s, p) = capture_fixture("fail-undo-deleted-source");
    fs::write(p.join("f0"), "original f0\n").unwrap();
    fs::write(p.join("f1"), "original f1\n").unwrap();
    assert_success(&script(&s, &p, "mv f1 f0; echo agent > f1"));
    let mut c = s.saqta(&["undo", "1"]);
    c.env("SAQTA_TEST_FAIL_RESTORE_AFTER", "1");
    assert!(!run(c).status.success());
    assert!(!p.join("f1").exists());
    fs::remove_file(p.join("f0")).unwrap();
    let before = files(&p);
    let o = saqta(&s, &["undo", "1", "--resume"]);
    assert!(!o.status.success(), "{}", out(&o));
    assert!(
        err(&o).contains(&format!(
            "kept both versions:\n{}\n",
            p.join("f0").display()
        )),
        "{}",
        err(&o)
    );
    assert_eq!(named_command(&o), ["undo", "1", "--resume", "--force"]);
    assert_eq!(files(&p), before, "the refusal changed nothing");
    let o = follow(&s, &o);
    assert_success(&o);
    assert!(out(&o).contains("f1 as it is"), "{}", out(&o));
    assert!(
        out(&o).contains("f0, where command 1 moved it, is gone"),
        "{}",
        out(&o)
    );
    assert!(!out(&o).contains("reversed renames"), "{}", out(&o));
    assert_eq!(fs::read_to_string(p.join("f0")).unwrap(), "original f0\n");
    assert!(!p.join("f1").exists());
    assert!(recovered(&s, 1).contains(&b"agent\n".to_vec()));
}

/// The automatic case: the command renames d1/f1 over the precious d2/f0
/// and makes d1/f1 again. The restore stops with the move of d2/f0 back to
/// d1/f1 planned, and the person deletes d2/f0. The plain resume refuses
/// and names `--resume --force`, which leaves d1/f1 as it is, puts back
/// d2/f0, finishes and prints the note the restore kept (decision 0052).
#[test]
fn a_resumed_automatic_restore_whose_move_source_was_deleted_needs_force() {
    let (s, p) = fixture("fail-hold-deleted-source");
    for (dir, name, text) in [("d1", "f1", "one"), ("d2", "f0", "two")] {
        fs::create_dir_all(p.join(dir)).unwrap();
        fs::write(p.join(dir).join(name), text).unwrap();
    }
    fs::write(p.join(".saqta.toml"), "precious = [\"d2/f0\"]\n").unwrap();
    let o = exec_with(
        &s,
        &p,
        "mv d1/f1 d2/f0; : > d1/f1",
        &[("SAQTA_TEST_FAIL_RESTORE_AFTER", "1")],
    );
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    let hold = home(&s).join("holds/1");
    assert!(hold.join("plan").exists() && !hold.join("ready").exists());
    fs::remove_file(p.join("d2/f0")).unwrap();
    let before = files(&p);
    let o = saqta(&s, &["undo", "1", "--resume"]);
    assert!(!o.status.success(), "{}", out(&o));
    assert!(
        err(&o).contains(&format!(
            "after the automatic restore of command 1 started; kept both versions:\n{}\n",
            p.join("d2/f0").display()
        )),
        "{}",
        err(&o)
    );
    assert_eq!(named_command(&o), ["undo", "1", "--resume", "--force"]);
    assert_eq!(files(&p), before, "the refusal changed nothing");
    let o = follow(&s, &o);
    assert_success(&o);
    assert!(out(&o).contains("d1/f1 as it is"), "{}", out(&o));
    assert_eq!(fs::read_to_string(p.join("d2/f0")).unwrap(), "two");
    assert!(!p.join("d1/f1").exists());
    assert!(!hold.join("plan").exists() || hold.join("ready").exists());
    assert_success(&saqta(&s, &["dismiss", "1"]));
}

// ----------------------------- resume after a person's edit (decision 0052)

const FAIL_AFTER: &str = "SAQTA_TEST_FAIL_RESTORE_AFTER";

/// A person saves `p` the way an editor does: a new file renamed over it.
fn save(p: &Path, text: &str) {
    let temp = p.with_file_name(".hand-save");
    fs::write(&temp, text).unwrap();
    fs::rename(&temp, p).unwrap();
}
/// Run `saqta undo 1`, with `env`, and expect it to stop.
fn undo_stops(s: &Sandbox, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut c = s.saqta(args);
    for (key, value) in env {
        c.env(key, value);
    }
    let o = run(c);
    assert!(!o.status.success(), "{}", out(&o));
    o
}
/// The plain resume refuses over `changed` before changing anything, and
/// names `--resume --force`.
fn resume_refuses(s: &Sandbox, p: &Path, changed: &Path) -> Output {
    let before = files(p);
    let o = saqta(s, &["undo", "1", "--resume"]);
    assert!(!o.status.success(), "{}", out(&o));
    assert!(
        err(&o).contains(&format!("kept both versions:\n{}\n", changed.display())),
        "{}",
        err(&o)
    );
    assert_eq!(named_command(&o), ["undo", "1", "--resume", "--force"]);
    assert_eq!(files(p), before, "the refusal changed nothing");
    o
}
/// recovery.log of command 1's undo: each line's serial and path.
fn logged(s: &Sandbox) -> Vec<(String, PathBuf)> {
    let log = fs::read(backup(s, 1).join("recovery.log")).unwrap();
    log.split(|&b| b == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            let mut fields = line.splitn(3, |&b| b == b'\t');
            let serial = String::from_utf8_lossy(fields.next().unwrap()).into_owned();
            let path = String::from_utf8_lossy(fields.next().unwrap()).into_owned();
            (serial, PathBuf::from(path))
        })
        .collect()
}
/// The command exchanges `a` and `b` with renameat2.
fn exchange(a: &str, b: &str) -> String {
    format!(
        "python3 -I -c 'import ctypes; l=ctypes.CDLL(None, use_errno=True); assert l.renameat2(-100, b\"{a}\", -100, b\"{b}\", 2) == 0'"
    )
}

#[derive(Clone, Copy)]
enum Edit {
    Save,
    Delete,
    InPlace,
}
/// A manual undo of a write stops before its first step, with the restore
/// of f in place planned. A person then changes f. The plain resume refuses
/// before changing anything and names `--resume --force`, which plans f
/// again from the disk: the original comes back, and a newer version goes
/// to the recovery folder under a serial recovery.log names for f.
fn resume_over_a_changed_in_place_restore(name: &str, edit: Edit) {
    let (s, p) = capture_fixture(name);
    let f = p.join("f");
    fs::write(&f, "original\n").unwrap();
    assert_success(&script(&s, &p, "printf agent > f"));
    undo_stops(&s, &["undo", "1"], &[(FAIL_AFTER, "0")]);
    assert_eq!(fs::read_to_string(&f).unwrap(), "agent");
    let newer = match edit {
        Edit::Save => {
            save(&f, "hand\n");
            Some("hand\n")
        }
        Edit::Delete => {
            fs::remove_file(&f).unwrap();
            None
        }
        Edit::InPlace => {
            fs::write(&f, "hand in place\n").unwrap();
            Some("hand in place\n")
        }
    };
    let o = resume_refuses(&s, &p, &f);
    assert_success(&follow(&s, &o));
    assert_eq!(fs::read_to_string(&f).unwrap(), "original\n");
    if let Some(newer) = newer {
        let folder = backup(&s, 1);
        let lines = logged(&s);
        assert!(
            lines.iter().any(|(serial, path)| path == &f
                && fs::read(folder.join(serial)).is_ok_and(|b| b == newer.as_bytes())),
            "{lines:?}"
        );
    }
}

#[test]
fn a_resumed_in_place_restore_over_a_save_refuses_then_force_keeps_it() {
    resume_over_a_changed_in_place_restore("resume-in-place-save", Edit::Save);
}

#[test]
fn a_resumed_in_place_restore_over_a_deletion_refuses_then_force_restores() {
    resume_over_a_changed_in_place_restore("resume-in-place-delete", Edit::Delete);
}

#[test]
fn a_resumed_in_place_restore_over_a_write_in_place_refuses_then_force_keeps_it() {
    resume_over_a_changed_in_place_restore("resume-in-place-write", Edit::InPlace);
}

/// A manual undo stops with the exchange of d1/f1 and d2/f0 planned, and a
/// person deletes d2/f0. The plain resume refuses before changing anything
/// and names `--resume --force`, which plans the exchange again: what is
/// left goes back to d2/f0, d1/f1 is left empty, and the output says so.
#[test]
fn a_resumed_undo_whose_exchange_lost_a_side_needs_force() {
    let (s, p) = capture_fixture("resume-exchange-side");
    if !python(&s) {
        return;
    }
    for (name, text) in [("d1/f1", "one\n"), ("d2/f0", "two\n"), ("d3/f0", "three\n")] {
        fs::create_dir_all(p.join(name).parent().unwrap()).unwrap();
        fs::write(p.join(name), text).unwrap();
    }
    let command = format!("{} && rm d3/f0", exchange("d1/f1", "d2/f0"));
    assert_success(&script(&s, &p, &command));
    undo_stops(&s, &["undo", "1"], &[(FAIL_AFTER, "1")]);
    assert_eq!(fs::read_to_string(p.join("d3/f0")).unwrap(), "three\n");
    assert_eq!(fs::read_to_string(p.join("d2/f0")).unwrap(), "one\n");
    fs::remove_file(p.join("d2/f0")).unwrap();
    let o = resume_refuses(&s, &p, &p.join("d2/f0"));
    let o = follow(&s, &o);
    assert_success(&o);
    let note = format!(
        "left {} empty: {}, which command 1 exchanged with it, is gone",
        p.join("d1/f1").display(),
        p.join("d2/f0").display()
    );
    assert!(out(&o).contains(&note), "{}", out(&o));
    assert!(!out(&o).contains("reversed renames"), "{}", out(&o));
    assert_eq!(fs::read_to_string(p.join("d2/f0")).unwrap(), "two\n");
    assert!(!p.join("d1/f1").exists());
    assert_eq!(fs::read_to_string(p.join("d3/f0")).unwrap(), "three\n");
}

/// The automatic case: the command exchanges the precious d2/f0 with d1/f1,
/// then deletes d1/f1. The restore stops with the exchange planned, and a
/// person deletes d2/f0. The plain resume refuses; `--resume --force` puts
/// the precious content back at d2/f0 and prints the note the restore kept.
#[test]
fn a_resumed_automatic_restore_whose_exchange_lost_a_side_needs_force() {
    let (s, p) = fixture("resume-hold-exchange-side");
    if !python(&s) {
        return;
    }
    for (name, text) in [("d1/f1", "one"), ("d2/f0", "two")] {
        fs::create_dir_all(p.join(name).parent().unwrap()).unwrap();
        fs::write(p.join(name), text).unwrap();
    }
    fs::write(p.join(".saqta.toml"), "precious = [\"d2/f0\"]\n").unwrap();
    let command = format!("{} && rm d1/f1", exchange("d1/f1", "d2/f0"));
    let o = exec_with(&s, &p, &command, &[(FAIL_AFTER, "1")]);
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    fs::remove_file(p.join("d2/f0")).unwrap();
    let o = resume_refuses(&s, &p, &p.join("d2/f0"));
    assert!(
        err(&o).contains("after the automatic restore of command 1 started"),
        "{}",
        err(&o)
    );
    let o = follow(&s, &o);
    assert_success(&o);
    let note = format!(
        "left {} empty: {}, which command 1 exchanged with it, is gone",
        p.join("d1/f1").display(),
        p.join("d2/f0").display()
    );
    assert!(out(&o).contains(&note), "{}", out(&o));
    assert_eq!(fs::read_to_string(p.join("d2/f0")).unwrap(), "two");
    assert!(!p.join("d1/f1").exists());
    assert_success(&saqta(&s, &["dismiss", "1"]));
}

/// The command links d2/f1 to d2/f0, then writes the file. A manual undo
/// puts the original back under d2/f0 and stops before the unit for d2/f1,
/// the file's other name. A person then saves d2/f1. The plain resume
/// refuses, and `--resume --force` plans d2/f1 again and skips d2/f0,
/// already put back: both names end as before the command, the save is
/// kept, and the recovery folder gets no needless copy of the original.
#[test]
fn a_resumed_undo_stopped_between_two_names_of_a_file_plans_the_second_again() {
    let (s, p) = capture_fixture("resume-second-name");
    fs::create_dir(p.join("d2")).unwrap();
    fs::write(p.join("d2/f0"), "original\n").unwrap();
    assert_success(&script(&s, &p, "ln d2/f0 d2/f1 && printf agent > d2/f0"));
    undo_stops(&s, &["undo", "1"], &[(FAIL_AFTER, "7")]);
    for name in ["d2/f0", "d2/f1"] {
        assert_eq!(fs::read_to_string(p.join(name)).unwrap(), "original\n");
    }
    save(&p.join("d2/f1"), "hand\n");
    let o = resume_refuses(&s, &p, &p.join("d2/f1"));
    assert_success(&follow(&s, &o));
    assert_eq!(fs::read_to_string(p.join("d2/f0")).unwrap(), "original\n");
    assert!(!p.join("d2/f1").exists());
    let kept = recovered(&s, 1);
    for version in ["hand\n", "agent"] {
        assert!(kept.contains(&version.as_bytes().to_vec()), "{version}");
    }
    assert!(
        !kept.contains(&b"original\n".to_vec()),
        "a needless copy of the original"
    );
}

/// An undo crashes right after the first step of the in-place restore of
/// f: f is in the recovery folder, and the checkpoint still says the step
/// is next. A person then makes a new f. The step provably ran, so the
/// resume continues it and doesn't plan f again: the plain resume refuses
/// at the step that puts f back, and `--resume --force` moves the new f
/// aside and puts back the command's own file, the same inode.
#[test]
fn a_crash_after_a_units_first_step_continues_the_unit() {
    let (s, p) = capture_fixture("crash-continues-unit");
    let f = p.join("f");
    fs::write(&f, "original\n").unwrap();
    let inode = fs::metadata(&f).unwrap().ino();
    assert_success(&script(&s, &p, "printf agent > f"));
    let o = undo_stops(&s, &["undo", "1"], &[("SAQTA_TEST_ABORT_AFTER", "1")]);
    assert_eq!(o.status.code(), Some(86));
    assert!(!f.exists());
    fs::write(&f, "hand\n").unwrap();
    let before = files(&p);
    let o = saqta(&s, &["undo", "1", "--resume"]);
    assert!(!o.status.success(), "{}", out(&o));
    assert!(
        err(&o).contains(&format!(
            "after this undo planned its step: {}; kept both versions",
            f.display()
        )),
        "{}",
        err(&o)
    );
    assert_eq!(named_command(&o), ["undo", "1", "--resume", "--force"]);
    assert_eq!(files(&p), before, "the refusal changed nothing");
    assert_success(&follow(&s, &o));
    assert_eq!(fs::read_to_string(&f).unwrap(), "original\n");
    assert_eq!(fs::metadata(&f).unwrap().ino(), inode);
    assert!(recovered(&s, 1).contains(&b"hand\n".to_vec()));
}

/// As above, for a file with two names: the crash comes right after the
/// first step for d2/f0, and the person makes a new d2/f0 and saves d2/f1,
/// the input of the later unit. The plain resume refuses before changing
/// anything. `--resume --force` continues the started unit, then plans
/// d2/f1 again: d2/f0 gets the command's own file back, d2/f1 ends as
/// before the command, and both of the person's files are kept.
#[test]
fn a_crash_after_a_units_first_step_plans_a_later_changed_unit_again() {
    let (s, p) = capture_fixture("crash-later-unit");
    fs::create_dir(p.join("d2")).unwrap();
    let (f0, f1) = (p.join("d2/f0"), p.join("d2/f1"));
    fs::write(&f0, "original\n").unwrap();
    let inode = fs::metadata(&f0).unwrap().ino();
    assert_success(&script(&s, &p, "ln d2/f0 d2/f1 && printf agent > d2/f0"));
    let o = undo_stops(&s, &["undo", "1"], &[("SAQTA_TEST_ABORT_AFTER", "1")]);
    assert_eq!(o.status.code(), Some(86));
    assert!(!f0.exists());
    fs::write(&f0, "hand0\n").unwrap();
    save(&f1, "hand1\n");
    let o = resume_refuses(&s, &p, &f1);
    assert_success(&follow(&s, &o));
    assert_eq!(fs::read_to_string(&f0).unwrap(), "original\n");
    assert_eq!(fs::metadata(&f0).unwrap().ino(), inode);
    assert!(!f1.exists());
    let kept = recovered(&s, 1);
    for version in ["hand0\n", "hand1\n", "agent"] {
        assert!(kept.contains(&version.as_bytes().to_vec()), "{version}");
    }
}

/// `saqta args` with the project on its own mount, so every move between
/// the project and the store is a cross-device copy.
fn across_devices(s: &Sandbox, p: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut c = s.command("unshare");
    c.args(["-Urm", "sh", "-c"])
        .arg("mount --bind \"$1\" \"$1\" && cd \"$1\" && shift && exec \"$@\"")
        .arg("sh")
        .arg(p)
        .arg(env!("CARGO_BIN_EXE_saqta"))
        .args(args);
    for (key, value) in env {
        c.env(key, value);
    }
    run(c)
}
/// The undo of a write to f crashes at `crash`, while its first step copies
/// the agent's f to a store on another device. The person then edits f. The
/// plain resume refuses and leaves f alone. `--resume --force` finishes:
/// the original comes back, and the edit is in the recovery folder.
fn resume_over_an_interrupted_copy(name: &str, crash: (&str, &str), edit: Edit) {
    let (s, p) = capture_fixture(name);
    let mut probe = s.command("unshare");
    probe.args(["-Urm", "sh", "-c", "mount --bind \"$1\" \"$1\"", "sh"]);
    probe.arg(&p);
    if !probe.output().is_ok_and(|o| o.status.success()) {
        println!("SKIP: unshare -Urm with a bind mount is not permitted here");
        return;
    }
    let f = p.join("f");
    fs::write(&f, "original\n").unwrap();
    assert_success(&script(&s, &p, "printf agent > f"));
    let o = across_devices(&s, &p, &["undo", "1"], &[crash]);
    assert_eq!(o.status.code(), Some(86), "{}", err(&o));
    let newer = match edit {
        Edit::Save => {
            save(&f, "hand\n");
            Some("hand\n")
        }
        Edit::InPlace => {
            fs::write(&f, "hand in place\n").unwrap();
            Some("hand in place\n")
        }
        Edit::Delete => {
            fs::remove_file(&f).unwrap();
            None
        }
    };
    if let Some(newer) = newer {
        let o = across_devices(&s, &p, &["undo", "1", "--resume"], &[]);
        assert!(!o.status.success(), "{}", out(&o));
        assert!(err(&o).contains("kept both versions"), "{}", err(&o));
        assert_eq!(named_command(&o), ["undo", "1", "--resume", "--force"]);
        // The original may be staged beside f by now, for the next resume.
        assert_eq!(fs::read_to_string(&f).unwrap(), newer);
        let o = across_devices(&s, &p, &["undo", "1", "--resume", "--force"], &[]);
        assert_success(&o);
        assert!(
            recovered(&s, 1).contains(&newer.as_bytes().to_vec()),
            "{crash:?}: the person's version is in the recovery folder"
        );
    } else {
        let o = across_devices(&s, &p, &["undo", "1", "--resume", "--force"], &[]);
        assert_success(&o);
    }
    assert_eq!(fs::read_to_string(&f).unwrap(), "original\n");
    assert_eq!(files(&p).len(), 1, "no staged copy is left behind");
}

/// The copy never finished, so the step never ran: it is planned again, and
/// the new step doesn't take the old copy for its own.
#[test]
fn an_unfinished_cross_device_copy_is_planned_again_over_an_edit() {
    for (name, edit) in [
        ("copy-begun-save", Edit::Save),
        ("copy-begun-in-place", Edit::InPlace),
        ("copy-begun-delete", Edit::Delete),
    ] {
        resume_over_an_interrupted_copy(name, ("SAQTA_TEST_ABORT_COPYING", "0"), edit);
    }
}

/// The copy finished but wasn't published, so the step goes on from it. The
/// person's file at its source is newer than the copy, and is never removed
/// as if the copy had kept it.
#[test]
fn a_finished_cross_device_copy_never_removes_a_newer_source() {
    for (name, edit) in [
        ("copy-staged-save", Edit::Save),
        ("copy-staged-in-place", Edit::InPlace),
        ("copy-staged-delete", Edit::Delete),
    ] {
        resume_over_an_interrupted_copy(name, ("SAQTA_TEST_ABORT_STAGED", "0"), edit);
    }
}

/// The copy was published and its source removed before the crash: the step
/// ran, and a new file at the source belongs to the person.
#[test]
fn a_published_cross_device_copy_continues_over_a_new_file() {
    resume_over_an_interrupted_copy(
        "copy-published-save",
        ("SAQTA_TEST_ABORT_AFTER", "1"),
        Edit::Save,
    );
}

/// A file with two names that existed before the command, which writes it
/// through one of them. Only that name is in the command's effects, so the
/// undo logs one displaced version.
fn two_names_written(name: &str) -> (Sandbox, PathBuf, std::collections::BTreeMap<Vec<u8>, u64>) {
    let (s, p) = capture_fixture(name);
    fs::create_dir(p.join("d2")).unwrap();
    fs::write(p.join("d2/f0"), "original\n").unwrap();
    fs::hard_link(p.join("d2/f0"), p.join("d2/f1")).unwrap();
    let before = tree_hash(&p);
    assert_success(&script(&s, &p, "printf agent > d2/f0"));
    (s, p, before)
}

/// An undo crashes right after it checkpoints its plan, before any step.
/// Nothing changed since, so the resume replays the plan: the files end as
/// before the command, and the resume logs nothing new in recovery.log.
#[test]
fn a_crash_right_after_planning_replays_the_plan() {
    let (s, p, before) = two_names_written("crash-after-planning");
    let o = undo_stops(&s, &["undo", "1"], &[("SAQTA_TEST_ABORT_PLANNED", "0")]);
    assert_eq!(o.status.code(), Some(86));
    let log = fs::read(backup(&s, 1).join("recovery.log")).unwrap();
    assert_eq!(logged(&s).len(), 1);
    assert_success(&saqta(&s, &["undo", "1", "--resume"]));
    assert_tree(&before, &p);
    assert_eq!(fs::read(backup(&s, 1).join("recovery.log")).unwrap(), log);
}

/// An undo crashes after planning logged the versions it will move aside
/// and before its checkpoint. The resume plans again and never reuses a
/// serial recovery.log already names, so each line names its own copy.
#[test]
fn a_crash_while_planning_never_reuses_a_logged_serial() {
    let (s, p, before) = two_names_written("crash-while-planning");
    let o = undo_stops(&s, &["undo", "1"], &[("SAQTA_TEST_ABORT_PLANNING", "0")]);
    assert_eq!(o.status.code(), Some(86));
    assert_eq!(logged(&s).len(), 1);
    assert_success(&saqta(&s, &["undo", "1", "--resume"]));
    assert_tree(&before, &p);
    let serials: Vec<String> = logged(&s).into_iter().map(|(serial, _)| serial).collect();
    let unique: std::collections::BTreeSet<&String> = serials.iter().collect();
    assert_eq!(unique.len(), serials.len(), "{serials:?}");
    assert_eq!(serials.len(), 2, "{serials:?}");
}

/// While an undo of a file with two names runs, a person saves the second
/// name just before its unit starts. The undo stops there, before changing
/// it, and names `--resume --force`; the plain resume refuses too. The
/// forced resume plans that name again and finishes, keeping the save.
#[test]
fn a_save_while_the_undo_runs_stops_it_before_that_unit() {
    let (s, p) = capture_fixture("race-later-unit");
    fs::create_dir(p.join("d2")).unwrap();
    fs::write(p.join("d2/f0"), "original\n").unwrap();
    assert_success(&script(&s, &p, "ln d2/f0 d2/f1 && printf agent > d2/f0"));
    let f1 = p.join("d2/f1");
    let target = f1.display().to_string();
    let o = undo_stops(
        &s,
        &["undo", "1"],
        &[
            ("SAQTA_TEST_EDIT_BEFORE", "7"),
            ("SAQTA_TEST_EDIT_PATH", &target),
        ],
    );
    assert!(
        err(&o).contains(&format!("kept both versions:\n{}\n", f1.display())),
        "{}",
        err(&o)
    );
    assert_eq!(named_command(&o), ["undo", "1", "--resume", "--force"]);
    assert_eq!(fs::read_to_string(&f1).unwrap(), "race\n");
    assert_eq!(fs::read_to_string(p.join("d2/f0")).unwrap(), "original\n");
    let o = resume_refuses(&s, &p, &f1);
    assert_success(&follow(&s, &o));
    assert_eq!(fs::read_to_string(p.join("d2/f0")).unwrap(), "original\n");
    assert!(!f1.exists());
    assert!(recovered(&s, 1).contains(&b"race\n".to_vec()));
}

/// A manual undo of `rmdir d` stops before it makes d again, and a person
/// puts a file at d. The plain resume refuses before changing anything and
/// names `--resume --force`, which moves the file to the recovery folder
/// and makes the folder.
#[test]
fn a_resumed_undo_over_a_file_where_a_folder_goes_needs_force() {
    let (s, p) = capture_fixture("resume-folder-over-file");
    fs::create_dir(p.join("d")).unwrap();
    assert_success(&script(&s, &p, "rmdir d"));
    undo_stops(&s, &["undo", "1"], &[(FAIL_AFTER, "0")]);
    fs::write(p.join("d"), "hand\n").unwrap();
    let before = files(&p);
    let o = saqta(&s, &["undo", "1", "--resume"]);
    assert!(!o.status.success(), "{}", out(&o));
    assert!(err(&o).contains("kept both versions"), "{}", err(&o));
    assert_eq!(named_command(&o), ["undo", "1", "--resume", "--force"]);
    assert_eq!(files(&p), before, "the refusal changed nothing");
    assert_success(&follow(&s, &o));
    assert!(p.join("d").is_dir());
    assert!(recovered(&s, 1).contains(&b"hand\n".to_vec()));
}

/// An undo --force leaves a grown file whose original bytes are gone as it
/// is, and stops partway. The plain resume refuses over that file. It names
/// `--resume --force`, which finishes, not `--force`, which refuses while
/// an undo is unfinished.
#[test]
fn a_resumed_undo_over_a_lost_prefix_names_a_command_that_works() {
    let (s, p) = capture_fixture("resume-lost-prefix");
    if !python(&s) {
        return;
    }
    fs::write(p.join("other1"), "one\n").unwrap();
    fs::write(p.join("other2"), "two\n").unwrap();
    fs::write(p.join("grown"), "base\n").unwrap();
    let grow = "python3 -I -c 'import os; os.truncate(\"grown\", 100)'";
    assert_success(&script(&s, &p, &format!("rm other1; {grow}; rm other2")));
    save(&p.join("grown"), "x");
    undo_stops(&s, &["undo", "1", "--force"], &[(FAIL_AFTER, "1")]);
    let o = saqta(&s, &["undo", "1", "--resume"]);
    assert!(!o.status.success(), "{}", out(&o));
    assert!(err(&o).contains("missing original prefix"), "{}", err(&o));
    assert_eq!(named_command(&o), ["undo", "1", "--resume", "--force"]);
    assert_success(&follow(&s, &o));
    assert_eq!(fs::read_to_string(p.join("other1")).unwrap(), "one\n");
    assert_eq!(fs::read_to_string(p.join("other2")).unwrap(), "two\n");
    assert_eq!(fs::read_to_string(p.join("grown")).unwrap(), "x");
}

/// `text` with each recovery serial in a path under `folder` renamed by
/// `rank`.
fn renumbered(text: &str, folder: &str, rank: &std::collections::BTreeMap<u64, usize>) -> String {
    let Some(rest) = text.strip_prefix(folder) else {
        return text.to_owned();
    };
    let (first, tail) = rest.split_once('/').map_or((rest, ""), |(a, b)| (a, b));
    let (lead, number, trail) = serial_parts(first);
    match number.and_then(|n| rank.get(&n)) {
        Some(r) if tail.is_empty() => format!("{folder}{lead}#{r}{trail}"),
        Some(r) => format!("{folder}{lead}#{r}{trail}/{tail}"),
        None => text.to_owned(),
    }
}
/// `inode-12`, `12` or `12-post`: the text around the serial, and the serial.
fn serial_parts(name: &str) -> (&str, Option<u64>, &str) {
    let lead = if name.starts_with("inode-") {
        "inode-"
    } else {
        ""
    };
    let rest = &name[lead.len()..];
    let trail = if rest.ends_with("-post") { "-post" } else { "" };
    let number = rest[..rest.len() - trail.len()].parse().ok();
    (lead, number, trail)
}
fn each_string(value: &Value, found: &mut impl FnMut(&str)) {
    match value {
        Value::String(text) => found(text),
        Value::Array(items) => items.iter().for_each(|item| each_string(item, found)),
        Value::Object(map) => {
            for (key, item) in map {
                found(key);
                each_string(item, found);
            }
        }
        _ => {}
    }
}
fn map_strings(value: &Value, f: &impl Fn(&str) -> String) -> Value {
    match value {
        Value::String(text) => Value::String(f(text)),
        Value::Array(items) => {
            Value::Array(items.iter().map(|item| map_strings(item, f)).collect())
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (f(key), map_strings(item, f)))
                .collect(),
        ),
        other => other.clone(),
    }
}
/// The checkpoint of command 1's undo: what planning changes in the
/// bookkeeping, the plan and what it expects. Recovery serials are numbered
/// from 1 in order, so two plans that differ only in serials compare equal.
fn planned(s: &Sandbox) -> Value {
    let folder = backup(s, 1);
    // As a resume reads it: the last complete state.log frame, else
    // state.json (a run's first checkpoint goes there and empties the log).
    let log = fs::read(folder.join("state.log")).unwrap_or_default();
    let complete = &log[..log.iter().rposition(|&b| b == b'\n').unwrap_or(0)];
    let frame: Value = match complete.split(|&b| b == b'\n').rfind(|l| !l.is_empty()) {
        Some(last) => serde_json::from_slice(last).unwrap(),
        None => serde_json::from_slice(&fs::read(folder.join("state.json")).unwrap()).unwrap(),
    };
    let prefix = format!("{}/", folder.display());
    let mut serials = std::collections::BTreeSet::new();
    each_string(&frame, &mut |text| {
        if let Some(rest) = text.strip_prefix(&prefix)
            && let (_, Some(n), _) = serial_parts(rest.split('/').next().unwrap())
        {
            serials.insert(n);
        }
    });
    let rank = serials
        .into_iter()
        .enumerate()
        .map(|(i, n)| (n, i + 1))
        .collect();
    let frame = map_strings(&frame, &|text| renumbered(text, &prefix, &rank));
    let sorted = |key: &str| {
        let mut names: Vec<String> = frame[key]
            .as_array()
            .map(|a| a.iter().map(|n| n.as_str().unwrap().to_owned()).collect())
            .unwrap_or_default();
        names.sort();
        names
    };
    serde_json::json!({
        "conflicts": sorted("conflicts"),
        "git_indexes": sorted("git_indexes"),
        "data_handles": frame["data_handles"],
        "repaired_aliases": frame["repaired_aliases"],
        "alias_parents": frame["alias_parents"],
        "units": frame["units"],
        "pending": frame["pending"],
        "expected": frame["expected"],
        "before": frame["before"],
    })
}
/// The command runs, an undo stops before its first step, and the person
/// edits. Then the plan `--resume --force` makes again, and the plan a
/// first `undo --force` makes from the same disk.
fn replanned_and_first(name: &str, command: &str, edit: impl Fn(&Path)) -> (Value, Value) {
    let (s, p) = capture_fixture(name);
    fs::create_dir(p.join("d")).unwrap();
    fs::write(p.join("d/f0"), "original\n").unwrap();
    assert_success(&script(&s, &p, command));
    undo_stops(&s, &["undo", "1"], &[(FAIL_AFTER, "0")]);
    edit(&p);
    undo_stops(
        &s,
        &["undo", "1", "--resume", "--force"],
        &[(FAIL_AFTER, "0")],
    );
    let replanned = planned(&s);
    // Neither run changed the project: forget them, and plan afresh.
    fs::remove_dir_all(backup(&s, 1)).unwrap();
    fs::remove_file(home(&s).join("cmd/1/undo-in-progress")).unwrap();
    undo_stops(&s, &["undo", "1", "--force"], &[(FAIL_AFTER, "0")]);
    (replanned, planned(&s))
}

/// Planning again starts from exactly the bookkeeping a first plan starts
/// from: a plan made again after a stop and a person's edit equals the plan
/// a first `undo --force` makes from the same disk, conflicts, git indexes,
/// data handles, repaired aliases and alias parents included.
#[test]
fn planning_again_starts_from_the_bookkeeping_of_a_first_plan() {
    // Two names of a file: data handles, a repaired alias and its parent.
    let (replanned, first) = replanned_and_first(
        "replan-bookkeeping-aliases",
        "ln d/f0 d/f1 && printf agent > d/f0",
        |p| fs::write(p.join("d/f1"), "hand in place\n").unwrap(),
    );
    assert_eq!(replanned, first);
    for key in ["data_handles", "repaired_aliases", "alias_parents"] {
        assert!(
            replanned[key].as_object().is_some_and(|m| !m.is_empty()),
            "{key}: {replanned}"
        );
    }
    // A rename over a changed destination: a conflict planning consumes.
    let (replanned, first) =
        replanned_and_first("replan-bookkeeping-conflict", "mv d/f0 d/f1", |p| {
            save(&p.join("d/f1"), "hand\n")
        });
    assert_eq!(replanned, first);
    assert!(
        replanned["units"].to_string().contains("Conflict"),
        "{replanned}"
    );
}

/// Commands: 1 deletes an unrelated file, 2 the files whose undo is
/// interrupted, then three no-ops. Returns the project tree before command 2.
fn interrupted(name: &str) -> (Sandbox, PathBuf, std::collections::BTreeMap<Vec<u8>, u64>) {
    let (s, p) = capture_fixture(name);
    fs::write(p.join("unrelated"), "old\n").unwrap();
    assert_success(&script(&s, &p, "rm unrelated"));
    fs::write(p.join("x"), "x\n").unwrap();
    fs::write(p.join("y"), "y\n").unwrap();
    let before = tree_hash(&p);
    assert_success(&script(&s, &p, "touch new; rm x y"));
    for _ in 0..3 {
        assert_success(&script(&s, &p, "true"));
    }
    let mut c = s.saqta(&["undo", "2"]);
    c.env("SAQTA_TEST_ABORT_AFTER", "1");
    assert_eq!(run(c).status.code(), Some(86));
    (s, p, before)
}

#[test]
fn gc_collects_around_an_unfinished_undo_and_status_names_it() {
    let (s, p, before) = interrupted("fail-unfinished");
    let report = gc_json(&s, &["--older-than", "0s"]);
    let deferred = report["deferred"].as_str().unwrap();
    assert!(
        deferred.contains("undo in progress for command 2: collection deferred for commands 2 "),
        "{deferred}"
    );
    assert!(!home(&s).join("cmd/1").exists(), "{report}");
    assert!(home(&s).join("cmd/2").exists());
    let status = status_text(&s);
    assert!(
        status.contains(
            "unfinished: undo in progress for command 2 (run saqta undo 2 --resume in your own terminal)"
        ),
        "{status}"
    );
    assert!(!status.contains("last gc: never"), "{status}");
    assert!(!status.contains("gc deferred"), "{status}");
    assert_success(&saqta(&s, &["undo", "2", "--resume"]));
    assert_tree(&before, &p);
}

#[test]
fn gc_between_interruption_and_resume_matches_an_uninterrupted_undo() {
    let (s, p, before) = interrupted("fail-gc-then-resume");
    let report = gc_json(&s, &["--older-than", "0s", "--max-size", "0B"]);
    assert!(!home(&s).join("cmd/1").exists(), "{report}");
    assert_success(&saqta(&s, &["undo", "2", "--resume"]));
    // An uninterrupted undo of command 2 puts back exactly the tree before it.
    assert_tree(&before, &p);
    let (r, rp) = capture_fixture("fail-gc-then-resume-reference");
    fs::write(rp.join("x"), "x\n").unwrap();
    fs::write(rp.join("y"), "y\n").unwrap();
    assert_success(&script(&r, &rp, "touch new; rm x y"));
    assert_success(&saqta(&r, &["undo", "1"]));
    assert_eq!(files(&p), files(&rp));
}

#[test]
fn a_whole_store_deferral_is_reported_and_is_not_a_collection() {
    let (s, _p, _) = interrupted("fail-store-deferral");
    gc_json(&s, &["--older-than", "0s"]);
    let last = fs::read(home(&s).join("last-gc")).unwrap();
    fs::write(backup(&s, 2).join("state.json"), b"not json\n").unwrap();
    let report = gc_json(&s, &["--older-than", "0s", "--max-size", "0B"]);
    let deferred = report["deferred"].as_str().unwrap();
    assert!(
        deferred.contains("collection deferred for the whole store"),
        "{deferred}"
    );
    assert!(deferred.contains("state.json"), "{deferred}");
    assert!(report["collections"].as_array().unwrap().is_empty());
    assert_eq!(fs::read(home(&s).join("last-gc")).unwrap(), last);
    let status = status_text(&s);
    assert!(status.contains("gc deferred since "), "{status}");
}

#[test]
fn a_partial_checkpoint_frame_keeps_the_narrow_set() {
    let (s, p, before) = interrupted("fail-partial-frame");
    let log = backup(&s, 2).join("state.log");
    let mut bytes = fs::read(&log).unwrap_or_default();
    bytes.extend_from_slice(b"{\"completed_through\":");
    fs::write(&log, bytes).unwrap();
    let report = gc_json(&s, &["--older-than", "0s"]);
    let deferred = report["deferred"].as_str().unwrap();
    assert!(!deferred.contains("whole store"), "{deferred}");
    assert!(!home(&s).join("cmd/1").exists(), "{report}");
    assert_success(&saqta(&s, &["undo", "2", "--resume"]));
    assert_tree(&before, &p);
}

#[test]
fn an_unstaged_size_prefix_keeps_later_commands() {
    let (s, p) = capture_fixture("fail-size-prefix");
    if !python(&s) {
        return;
    }
    fs::write(p.join("grown"), "original\n").unwrap();
    let before = tree_hash(&p);
    // A growing truncate records a size effect: undo stages the prefix.
    let code =
        "import ctypes; l=ctypes.CDLL(None,use_errno=True); assert l.truncate(b'grown',100)==0";
    let mut c = s.exec(&["--", "python3", "-c", code]);
    c.current_dir(&p);
    assert_success(&run(c));
    let first = &commands(&s)[0];
    let effects = fs::read_to_string(home(&s).join(format!("cmd/{first}/effects.log"))).unwrap();
    assert!(effects.contains("\tsize\t"), "{effects}");
    for _ in 0..5 {
        assert_success(&script(&s, &p, "true"));
    }
    let mut c = s.saqta(&["undo", "1"]);
    c.env("SAQTA_TEST_ABORT_BEFORE_SIZES", "1");
    assert_eq!(run(c).status.code(), Some(86));
    assert!(home(&s).join("cmd/1/undo-in-progress").exists());
    let later: Vec<u64> = commands(&s).into_iter().filter(|&id| id > 1).collect();
    let report = gc_json(&s, &["--older-than", "0s", "--max-size", "0B"]);
    assert_eq!(
        commands(&s)
            .into_iter()
            .filter(|&id| id > 1)
            .collect::<Vec<_>>(),
        later,
        "{report}"
    );
    assert_success(&saqta(&s, &["undo", "1", "--resume"]));
    assert_tree(&before, &p);
}

#[test]
fn a_half_done_release_keeps_both_commands_and_the_hold() {
    let (s, p) = fixture("fail-half-release");
    fs::write(p.join("unrelated"), "old\n").unwrap();
    assert_success(&exec_with(&s, &p, "rm unrelated", &[]));
    fs::write(p.join(".env"), "human").unwrap();
    let o = exec_with(&s, &p, "echo agent > .env", &[]);
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    let mut release = s.saqta(&["release", "2"]);
    release.env("SAQTA_TEST_ABORT_AFTER", "1");
    assert_eq!(run(release).status.code(), Some(86));
    let ids = commands(&s);
    let r = *ids.last().unwrap();
    assert!(r > 2);
    for _ in 0..3 {
        assert_success(&exec_with(&s, &p, "true", &[]));
    }
    let report = gc_json(&s, &["--older-than", "0s", "--max-size", "0B"]);
    assert!(!home(&s).join("cmd/1").exists(), "{report}");
    for kept in [
        home(&s).join("cmd/2"),
        home(&s).join(format!("cmd/{r}")),
        home(&s).join("holds/2"),
    ] {
        assert!(kept.exists(), "{}: {report}", kept.display());
    }
    assert!(
        report["deferred"]
            .as_str()
            .unwrap()
            .contains("release of command 2 is incomplete"),
        "{report}"
    );
    assert!(status_text(&s).contains("run saqta release 2"));
    assert_success(&saqta(&s, &["release", "2"]));
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "agent\n");
}

// Keep the helpers used by later sections reachable from the first ones.
#[allow(dead_code)]
fn log_json(s: &Sandbox) -> Value {
    let o = saqta(s, &["log", "--json", "-n", "1000"]);
    assert_success(&o);
    serde_json::from_slice(&o.stdout).unwrap()
}
