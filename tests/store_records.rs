//! What one undo does with the records of the whole store: it leaves what
//! belongs to other undos alone, and keeps no copy of it.
mod common;
use common::*;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const FOR_A_RESUME: [&str; 3] = [
    "directory-observations.json",
    "alias-observations.json",
    "alias-times.json",
];

fn home(s: &Sandbox) -> PathBuf {
    PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")])
}

fn backup(s: &Sandbox, id: u64) -> PathBuf {
    let prefix = format!("undo-{id}-");
    fs::read_dir(home(s).join("q/main"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with(&prefix)
        })
        .unwrap()
}

fn size(folder: &Path) -> u64 {
    fs::read_dir(folder)
        .unwrap()
        .map(|e| e.unwrap().metadata().unwrap().len())
        .sum()
}

/// The entries of `undo-aliases.json` about files in recovery folders.
fn retained(s: &Sandbox) -> BTreeMap<String, Value> {
    let bytes = fs::read(home(s).join("undo-aliases.json")).unwrap();
    let entries: BTreeMap<String, Value> = serde_json::from_slice(&bytes).unwrap();
    let store = home(s).to_str().unwrap().to_owned();
    entries
        .into_iter()
        .filter(|(name, _)| name.starts_with(&store))
        .collect()
}

/// Command 1 edits `files` files as `sed -i` does, and is undone.
fn after_an_undo(name: &str, files: usize) -> (Sandbox, PathBuf) {
    let (s, p) = capture_fixture(name);
    fs::create_dir(p.join("t")).unwrap();
    for i in 0..files {
        fs::write(p.join(format!("t/f{i}")), format!("before {i}\n")).unwrap();
    }
    let edit = "find t -type f -print0 | xargs -0 sed -i s/before/after/";
    let limit = Duration::from_secs(60);
    let mut c = s.exec(&["--", "sh", "-c", edit]);
    c.current_dir(&p);
    assert_success(&Running::spawn(c, None).output_with_timeout(limit));
    let undo = Running::spawn(s.saqta(&["undo", "1"]), None);
    assert_success(&undo.output_with_timeout(limit));
    (s, p)
}

#[test]
fn a_small_undo_keeps_no_copy_of_a_large_ones_records() {
    let (s, p) = after_an_undo("records-small", 2000);
    let entries = retained(&s);
    assert_eq!(entries.len(), 2000);
    assert_success(&script(&s, &p, "echo more >> t/f7"));
    assert_success(&run(s.saqta(&["undo", "2"])));
    assert_eq!(fs::read(p.join("t/f7")).unwrap(), b"before 7\n");
    let left = size(&backup(&s, 2));
    assert!(left < 100_000, "{left} bytes in the recovery folder");
    // What the first undo moved aside is still known, as it was.
    let now = retained(&s);
    assert!(entries.iter().all(|(name, entry)| now[name] == *entry));
}

#[test]
fn entries_go_with_their_recovery_folder() {
    let (s, p) = after_an_undo("records-gone", 20);
    let folder = backup(&s, 1);
    // As gc does.
    fs::remove_dir_all(&folder).unwrap();
    assert_success(&script(&s, &p, "echo more >> t/f7"));
    assert_success(&run(s.saqta(&["undo", "2"])));
    let gone = folder.to_str().unwrap();
    assert!(retained(&s).keys().all(|name| !name.starts_with(gone)));
    let handles = fs::read_to_string(home(&s).join("undo-data-handles.json")).unwrap();
    assert!(!handles.contains(gone), "{handles}");
}

#[test]
fn a_killed_undo_keeps_what_a_resume_needs_until_it_is_done() {
    let (s, p) = after_an_undo("records-killed", 20);
    let before = tree_hash(&p);
    assert_success(&script(&s, &p, "for f in t/*; do echo more >> $f; done"));
    let stop = |point: &str, args: &[&str]| {
        let mut c = s.saqta(&["undo", "2"]);
        c.args(args).env(point, "1");
        assert_eq!(run(c).status.code(), Some(86));
        assert_tree(&before, &p);
    };
    let there = || FOR_A_RESUME.map(|name| backup(&s, 2).join(name).exists());
    stop("SAQTA_TEST_ABORT_UNDO_FINALIZE", &[]);
    assert_eq!(there(), [true; 3]);
    stop("SAQTA_TEST_ABORT_UNDO_MARKED", &["--resume"]);
    assert_eq!(there(), [true; 3]);
    assert_success(&run(s.saqta(&["undo", "2", "--resume"])));
    assert_eq!(there(), [false; 3]);
    assert_tree(&before, &p);
}

/// gc can't shorten a damaged record of folders. It goes on, leaves the file
/// as it is, and undo names it.
#[test]
fn gc_leaves_a_damaged_record_of_folders() {
    let (s, p) = capture_fixture("records-folders");
    assert_success(&script(&s, &p, "mkdir a; echo x > a/x"));
    assert_success(&script(&s, &p, "rm -r a"));
    assert_success(&run(s.saqta(&["undo", "2"])));
    let log = home(&s).join("undo-folders.log");
    let good = fs::read_to_string(&log).unwrap();
    let damaged = format!("not json\n{good}");
    fs::write(&log, &damaged).unwrap();
    assert_success(&run(s.saqta(&["gc"])));
    assert_eq!(fs::read_to_string(&log).unwrap(), damaged);
    let o = run(s.saqta(&["undo", "1"]));
    assert_eq!(o.status.code(), Some(125));
    assert!(String::from_utf8_lossy(&o.stderr).contains(&encoded_path(&log)));
    fs::write(&log, good).unwrap();
    assert_success(&run(s.saqta(&["undo", "1"])));
    assert!(!p.join("a").exists());
}
