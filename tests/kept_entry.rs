//! One entry never makes a record unreadable (decision 0067).
//!
//! Saqta keeps a deleted file by a hard link in its store. When that kept
//! version is gone, or is not the file that its entry describes, only that
//! entry is affected: show and log say which one it is, the automatic
//! restore leaves its path out, plain undo refuses and names `--force`, and
//! `undo --force` brings back everything else.
//!
//! Capture itself no longer writes such an entry: when another program
//! renames a new file over a name between capture's look and its link, the
//! record describes the file that the link holds. A debug build's fault
//! injection gives that race a fixed order: `SAQTA_TEST_LINK_PAUSE`.
mod common;
use common::*;
use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Output,
    thread,
    time::Duration,
};

fn err(o: &Output) -> &str {
    std::str::from_utf8(&o.stderr).unwrap()
}

fn out(o: &Output) -> &str {
    std::str::from_utf8(&o.stdout).unwrap()
}

fn home(s: &Sandbox) -> PathBuf {
    PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")])
}

/// A git project. With `rules`, Saqta's rules are on.
fn fixture(name: &str, rules: bool) -> (Sandbox, PathBuf) {
    let (mut s, p) = capture_fixture(name);
    if rules {
        s.env.remove(OsStr::new("SAQTA_RULES"));
    }
    let cache = s.dir.join("XDG_CACHE_HOME");
    fs::create_dir(&cache).unwrap();
    s.env.insert("XDG_CACHE_HOME".into(), cache.into());
    let git = |args: &[&str]| {
        let mut c = s.command("git");
        c.current_dir(&p).arg("--no-optional-locks").args(args);
        assert_success(&run(c));
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "Saqta"]);
    git(&["config", "user.email", "saqta@example.invalid"]);
    fs::write(p.join("README"), "a project\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "initial"]);
    (s, p)
}

/// A folder `data` with twenty files of the person and `data/state.json`.
fn data(p: &Path) {
    fs::create_dir(p.join("data")).unwrap();
    for i in 1..=20 {
        fs::write(p.join(format!("data/f{i}")), format!("file {i}\n")).unwrap();
    }
    fs::write(p.join("data/state.json"), "old state\n").unwrap();
}

fn others_are_back(p: &Path) {
    for i in 1..=20 {
        assert_eq!(
            fs::read_to_string(p.join(format!("data/f{i}"))).unwrap(),
            format!("file {i}\n")
        );
    }
}

fn agent(s: &Sandbox, p: &Path, code: &str) -> std::process::Command {
    let mut c = s.exec(&["--session", "a", "-c", code]);
    c.current_dir(p);
    c
}

fn saqta(s: &Sandbox, args: &[&str]) -> Output {
    run(s.saqta(args))
}

/// The first entry of `saqta log --json`.
fn newest(s: &Sandbox) -> serde_json::Value {
    let o = saqta(s, &["log", "--json"]);
    assert_success(&o);
    let log: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    log[0].clone()
}

/// Shell text that waits until `file` is there.
fn wait_for(file: &Path) -> String {
    format!(
        "i=0; while [ ! -e '{}' ] && [ $i -lt 3000000 ]; do i=$((i+1)); done",
        file.display()
    )
}

/// The contents of the files in the recovery folder of command 1's undo.
fn recovered(s: &Sandbox) -> Vec<String> {
    fn files(dir: &Path, found: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files(&path, found);
            } else if let Ok(text) = fs::read_to_string(&path) {
                found.push(text);
            }
        }
    }
    let mut found = Vec::new();
    for entry in fs::read_dir(home(s).join("q/main")).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name().to_string_lossy().starts_with("undo-1-") {
            files(&entry.path(), &mut found);
        }
    }
    found
}

/// While capture waits between its look at `target` and its link to it,
/// another program renames a new file over `target`.
#[cfg(debug_assertions)]
fn rename_in_the_pause(
    c: &mut std::process::Command,
    s: &Sandbox,
    target: &Path,
) -> thread::JoinHandle<()> {
    let control = s.dir.join("pause");
    fs::create_dir(&control).unwrap();
    let new = s.dir.join("state.new");
    fs::write(&new, "newer state\n").unwrap();
    c.env("SAQTA_TEST_LINK_PAUSE", target)
        .env("SAQTA_TEST_LINK_PAUSE_DIR", &control);
    let target = target.to_owned();
    thread::spawn(move || {
        wait_until(Duration::from_secs(60), || control.join("paused").exists());
        fs::rename(&new, &target).unwrap();
        fs::write(control.join("go"), "").unwrap();
    })
}

/// The record of command 1 is whole: show and log read it, and no entry
/// has a kept version that is gone or is another file.
#[cfg(debug_assertions)]
fn record_is_whole(s: &Sandbox) {
    let shown = saqta(s, &["show", "1"]);
    assert_success(&shown);
    assert!(!out(&shown).contains("kept version"), "{}", out(&shown));
    let listed = newest(s);
    assert_ne!(listed["status"], "damaged", "{listed}");
    assert!(listed["kept_faults"].is_null(), "{listed}");
}

/// The race of a server that renames a new file over `data/state.json`
/// while the agent deletes the folder, in a fixed order. The link holds the
/// server's new file, and the record says so. Every file is back, and the
/// state is the server's newest.
#[cfg(debug_assertions)]
#[test]
fn a_rename_between_the_look_and_the_link_of_a_delete() {
    let (s, p) = fixture("kept-entry-race-delete", true);
    data(&p);
    let mut c = agent(&s, &p, "rm -rf data");
    let renamed = rename_in_the_pause(&mut c, &s, &p.join("data/state.json"));
    let o = run(c);
    renamed.join().unwrap();
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert!(
        err(&o).starts_with("[saqta 1] Restored 21 untracked user files"),
        "{}",
        err(&o)
    );
    others_are_back(&p);
    assert_eq!(
        fs::read_to_string(p.join("data/state.json")).unwrap(),
        "newer state\n"
    );
    record_is_whole(&s);
}

/// The rename can also take the old file's last name while the link is
/// being made. The link then fails as if there were no file, although the
/// name holds the new one. Capture links again, and gets the new file.
/// Before, the delete went on with nothing kept.
#[cfg(debug_assertions)]
#[test]
fn a_rename_during_the_link_of_a_delete() {
    let (s, p) = fixture("kept-entry-race-gone", true);
    data(&p);
    let mut c = agent(&s, &p, "rm -rf data");
    c.env("SAQTA_TEST_LINK_GONE", "1");
    let renamed = rename_in_the_pause(&mut c, &s, &p.join("data/state.json"));
    let o = run(c);
    renamed.join().unwrap();
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert!(
        err(&o).starts_with("[saqta 1] Restored 21 untracked user files"),
        "{}",
        err(&o)
    );
    assert!(!err(&o).contains("could not be protected"), "{}", err(&o));
    others_are_back(&p);
    assert_eq!(
        fs::read_to_string(p.join("data/state.json")).unwrap(),
        "newer state\n"
    );
    record_is_whole(&s);
}

/// The same race for a rename over a file: the agent moves a file of its
/// own over `data/state.json`.
#[cfg(debug_assertions)]
#[test]
fn a_rename_between_the_look_and_the_link_of_a_rename_over() {
    let (s, p) = fixture("kept-entry-race-rename", true);
    data(&p);
    let mut c = agent(
        &s,
        &p,
        "rm data/f*; echo agent > fresh.json; mv fresh.json data/state.json",
    );
    let renamed = rename_in_the_pause(&mut c, &s, &p.join("data/state.json"));
    let o = run(c);
    renamed.join().unwrap();
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert!(err(&o).starts_with("[saqta 1] Restored 2"), "{}", err(&o));
    others_are_back(&p);
    record_is_whole(&s);
    // Undoing the rest brings the state back that the agent's file replaced.
    assert_success(&saqta(&s, &["undo", "1"]));
    others_are_back(&p);
    assert_eq!(
        fs::read_to_string(p.join("data/state.json")).unwrap(),
        "newer state\n"
    );
    assert!(!p.join("fresh.json").exists());
}

/// The agent deletes `data`. Before the command ends, the kept version of
/// `data/state.json` is taken out of the store, or another file takes its
/// place there. alpha.2 wrote the second kind of record when a server
/// renamed a file over the name at the wrong moment.
fn a_bad_entry(kind: &str, rules: bool) {
    let (s, p) = fixture(&format!("kept-entry-{kind}-{rules}"), rules);
    data(&p);
    let control = s.dir.join("control");
    fs::create_dir(&control).unwrap();
    let store = home(&s).join("q/main/1");
    let (deleted, changed) = (control.join("deleted"), control.join("changed"));
    let spoil = {
        let (kind, deleted, changed) = (kind.to_owned(), deleted.clone(), changed.clone());
        thread::spawn(move || {
            wait_until(Duration::from_secs(60), || deleted.exists());
            let kept = fs::read_dir(&store)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|kept| fs::read(kept).unwrap() == b"old state\n")
                .unwrap();
            if kind == "missing" {
                fs::remove_file(&kept).unwrap();
            } else {
                let other = store.join("another-file");
                fs::write(&other, "another file\n").unwrap();
                fs::rename(&other, &kept).unwrap();
            }
            fs::write(changed, "").unwrap();
        })
    };
    let o = run(agent(
        &s,
        &p,
        &format!(
            "rm -rf data; touch '{}'; {}",
            deleted.display(),
            wait_for(&changed)
        ),
    ));
    spoil.join().unwrap();
    let state = p.join("data/state.json");
    let words = if kind == "missing" {
        "its kept version is gone from the store"
    } else {
        "its kept version is not the file that the command removed"
    };
    if rules {
        // The automatic restore leaves that path out and puts back the rest.
        assert_eq!(o.status.code(), Some(77), "{}", err(&o));
        assert!(
            err(&o).starts_with("[saqta 1] Restored 20 untracked user files"),
            "{}",
            err(&o)
        );
        let left = " Not put back: data/state.json: the kept version is gone or is another file. The user can run saqta undo 1 --force for the rest: it keeps every version. Details: saqta show 1.\n";
        assert!(err(&o).contains(left), "{}", err(&o));
        assert_eq!(err(&o).lines().count(), 5, "{}", err(&o));
        others_are_back(&p);
        assert!(!state.exists());
    } else {
        assert_success(&o);
        assert!(!p.join("data").exists());
    }
    // show and log show the command and say which entry it is.
    let shown = saqta(&s, &["show", "1"]);
    assert_success(&shown);
    let summary = newest(&s);
    let seq = summary["kept_faults"][0]["seq"].as_u64().unwrap();
    let entry = format!("entry {seq}, {}: {words}", state.display());
    assert!(out(&shown).contains(&entry), "{}", out(&shown));
    assert!(out(&shown).contains("rm -rf data"), "{}", out(&shown));
    let listed = saqta(&s, &["log"]);
    assert_success(&listed);
    assert!(out(&listed).contains("rm -rf data"), "{}", out(&listed));
    let entry = format!("entry {seq}, ");
    assert!(out(&listed).contains(&entry), "{}", out(&listed));
    assert!(!out(&listed).contains("damaged"), "{}", out(&listed));
    assert_eq!(summary["kept_faults"].as_array().unwrap().len(), 1);
    let fault = if kind == "missing" {
        "missing"
    } else {
        "other"
    };
    assert_eq!(summary["kept_faults"][0]["fault"], fault, "{summary}");
    // gc keeps the command like one whose kept version changed (0041).
    let o = saqta(&s, &["gc", "--json"]);
    assert_success(&o);
    let report: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(report["damaged"], serde_json::json!([]), "{report}");
    let kept = report["kept"].as_str().unwrap();
    assert!(kept.contains("kept commands 1 "), "{kept}");
    let reason = if kind == "missing" {
        "missing pre-image in command 1"
    } else {
        "pre-image changed in command 1"
    };
    assert!(kept.contains(reason), "{kept}");
    // Plain undo refuses, names the path and names --force.
    let o = saqta(&s, &["undo", "1"]);
    assert_eq!(o.status.code(), Some(125), "{}", err(&o));
    assert!(
        err(&o).contains(&format!("{}: {words}", state.display())),
        "{}",
        err(&o)
    );
    assert!(err(&o).contains("saqta undo 1 --force"), "{}", err(&o));
    assert_eq!(p.join("data").exists(), rules);
    // --force brings back everything else and keeps the file from the store.
    let o = saqta(&s, &["undo", "1", "--force"]);
    assert_success(&o);
    let line = format!("{}: not put back: {words}", state.display());
    assert!(out(&o).contains(&line), "{}", out(&o));
    others_are_back(&p);
    assert!(!state.exists());
    let another = recovered(&s).contains(&"another file\n".to_owned());
    assert_eq!(another, kind == "replaced");
    assert_success(&saqta(&s, &["show", "1"]));
}

#[test]
fn a_kept_version_that_another_file_replaced_under_the_rules() {
    a_bad_entry("replaced", true);
}

#[test]
fn a_kept_version_that_another_file_replaced() {
    a_bad_entry("replaced", false);
}

#[test]
fn a_kept_version_that_is_missing_under_the_rules() {
    a_bad_entry("missing", true);
}

#[test]
fn a_kept_version_that_is_missing() {
    a_bad_entry("missing", false);
}

/// The agent made `.env` in one command and replaced it in the next, so
/// deleting it in a third is its own business: no rule fires. With
/// `spoiled`, the kept version of the second command's delete is another
/// file. That entry then proves nothing, so the file counts as the
/// person's, and the third command is held.
fn the_agents_own_file(spoiled: bool) {
    let (s, p) = fixture(&format!("kept-entry-owner-{spoiled}"), true);
    assert_success(&run(agent(&s, &p, "echo first > .env")));
    assert_success(&run(agent(&s, &p, "rm .env; echo second > .env")));
    if spoiled {
        let store = home(&s).join("q/main/2");
        let kept = fs::read_dir(&store)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|kept| fs::read(kept).unwrap() == b"first\n")
            .unwrap();
        let other = store.join("another-file");
        fs::write(&other, "another file\n").unwrap();
        fs::rename(&other, &kept).unwrap();
    }
    let o = run(agent(&s, &p, "rm .env"));
    if spoiled {
        assert_eq!(o.status.code(), Some(77), "{}", err(&o));
        assert!(
            err(&o).starts_with("[saqta 3] Restored 1 precious file"),
            "{}",
            err(&o)
        );
        assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "second\n");
    } else {
        assert_success(&o);
        assert!(!err(&o).contains("Restored"), "{}", err(&o));
        assert!(!p.join(".env").exists());
    }
}

#[test]
fn a_whole_record_proves_that_a_file_is_the_agents() {
    the_agents_own_file(false);
}

#[test]
fn a_bad_entry_never_proves_that_a_file_is_the_agents() {
    the_agents_own_file(true);
}
