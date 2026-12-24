//! What an undo waits for on the disk (decision 0071). The disk itself can't
//! be cut off here: a hook counts the waits, and the tests do to a file what
//! a power cut would.
mod common;
use common::*;
use std::{
    cell::Cell,
    ffi::OsStr,
    fs,
    io::Write,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Output,
    time::Instant,
};

const COUNT: &str = "SAQTA_TEST_COUNT_SYNCS";

fn undo_with(s: &Sandbox, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut c = s.saqta(&["undo", "1"]);
    c.args(args).envs(env.iter().copied());
    run(c)
}

/// `files` files, of which a command rewrites every other one in place and
/// replaces the rest.
fn changed(name: &str, files: usize) -> (Sandbox, PathBuf) {
    let (s, p) = capture_fixture(name);
    fs::create_dir(p.join("t")).unwrap();
    for i in 0..files {
        fs::write(p.join(format!("t/f{i:03}")), format!("before {i}\n")).unwrap();
    }
    let change = "i=0; for f in t/*; do i=$((i+1)); if [ $((i%2)) = 0 ]; then echo new > $f; \
        else echo new > n; mv n $f; fi; done";
    assert_success(&script(&s, &p, change));
    (s, p)
}

fn backup(s: &Sandbox) -> PathBuf {
    let home = PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")]);
    fs::read_dir(home.join("q/main"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("undo-1-")
        })
        .unwrap()
}

fn undone(s: &Sandbox) -> bool {
    PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")])
        .join("cmd/1/undone")
        .exists()
}

#[test]
fn an_undo_of_many_files_waits_a_few_times() {
    let (s, p) = changed("syncs-many", 300);
    let log = s.dir.join("syncs");
    let started = Instant::now();
    assert_success(&undo_with(&s, &[], &[(COUNT, log.to_str().unwrap())]));
    let ran = started.elapsed();
    for i in 0..300 {
        let path = p.join(format!("t/f{i:03}"));
        assert_eq!(fs::read_to_string(path).unwrap(), format!("before {i}\n"));
    }
    let syncs = fs::read_to_string(log).unwrap().lines().count();
    println!("{syncs} syncs in {ran:?} for 300 files");
    let most = 20 + ran.as_millis() as usize / 100;
    assert!((1..=most).contains(&syncs), "{syncs} syncs in {ran:?}");
}

#[test]
fn an_undo_of_a_few_files_never_waits_for_other_programs() {
    // Eight files in place.
    let (s, _) = changed("syncs-few", 16);
    let log = s.dir.join("syncs");
    assert_success(&undo_with(&s, &[], &[(COUNT, log.to_str().unwrap())]));
    let syncs = fs::read_to_string(log).unwrap();
    assert!(!syncs.contains("filesystem"), "{syncs}");
    assert!(syncs.lines().filter(|l| *l == "file").count() >= 8);
}

/// Undo a command again and again, and let each of its syncs fail once. `look`
/// gets each undo that stopped, with the log of its syncs.
fn each_sync_fails(name: &str, files: &[(&str, &str)], change: &str, look: impl Fn(&Path, &Path)) {
    let failing = |call: usize| {
        let (s, p) = capture_fixture(name);
        for (name, text) in files {
            fs::write(p.join(name), text).unwrap();
        }
        let before = tree_hash(&p);
        assert_success(&script(&s, &p, change));
        let log = s.dir.join("syncs");
        let env = [
            ("SAQTA_TEST_FAIL_SYNC", &*call.to_string()),
            (COUNT, log.to_str().unwrap()),
        ];
        let o = undo_with(&s, &[], &env);
        let stopped = !o.status.success();
        if stopped {
            let said = String::from_utf8_lossy(&o.stderr);
            assert!(said.contains("os error 5"), "sync {call}: {said}");
            assert!(!undone(&s), "sync {call}");
            look(&p, &log);
            assert_success(&undo_with(&s, &["--resume"], &[]));
        }
        assert_tree(&before, &p);
        assert!(undone(&s), "sync {call}");
        (stopped, fs::read_to_string(log).unwrap().lines().count())
    };
    let (stopped, all) = failing(usize::MAX);
    assert!(!stopped);
    let stops = (1..=all).filter(|call| failing(*call).0).count();
    // Only the note for `saqta stats` can fail and be left out.
    assert_eq!(stops, all - 1, "of {all} syncs");
}

#[test]
fn a_failed_sync_stops_the_undo_before_it_counts_as_done() {
    let files = ["f0", "f1", "f2", "f3", "f4", "f5"].map(|name| (name, "before\n"));
    let change = "echo a > f0; echo b >> f1; rm f2; mv f3 f4; echo c > n; mv n f5";
    each_sync_fails("syncs-failed", &files, change, |_, _| ());
}

/// The system can forget bytes that it failed to write, and the next sync says
/// nothing. So they are written again before the undo stops.
#[test]
fn bytes_that_failed_to_reach_the_disk_are_written_again() {
    let again = Cell::new(0);
    let look = |p: &Path, log: &Path| {
        // The log's last line is from just before the sync that failed.
        let failed = fs::metadata(log).unwrap();
        let file = fs::metadata(p.join("a")).unwrap();
        if (file.ctime(), file.ctime_nsec()) > (failed.mtime(), failed.mtime_nsec()) {
            again.set(again.get() + 1);
        }
    };
    each_sync_fails(
        "syncs-again",
        &[("a", "before\n")],
        "echo changed > a",
        look,
    );
    assert_eq!(again.get(), 1, "only after the sync of the file itself");
}

/// Give a file other bytes and its old times back, as a power cut leaves a
/// file whose new bytes were still waiting.
fn lose_bytes(path: &Path, left: &[u8]) {
    let times = fs::metadata(path).unwrap().modified().unwrap();
    fs::write(path, left).unwrap();
    let file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(times).unwrap();
}

#[test]
fn a_resume_writes_lost_bytes_again_and_leaves_newer_work() {
    for step in ["60", "100", "end"] {
        let (s, p) = changed("syncs-lost", 40);
        let env = match step {
            "end" => ("SAQTA_TEST_ABORT_UNDO_FINALIZE", "1"),
            step => ("SAQTA_TEST_ABORT_AFTER", step),
        };
        assert_eq!(undo_with(&s, &[], &[env]).status.code(), Some(86));
        let file = |i: usize| p.join(format!("t/f{i:03}"));
        // The undo goes backwards. These were rewritten in place, and are
        // back.
        for i in [39, 37, 35] {
            assert_eq!(
                fs::read_to_string(file(i)).unwrap(),
                format!("before {i}\n")
            );
        }
        lose_bytes(&file(39), b"");
        lose_bytes(&file(37), &[0; 10]);
        let mut newer = fs::OpenOptions::new().append(true).open(file(35)).unwrap();
        newer.write_all(b"by a person\n").unwrap();
        drop(newer);
        let o = undo_with(&s, &["--resume"], &[]);
        assert_success(&o);
        for i in 0..40 {
            let newer = if i == 35 { "by a person\n" } else { "" };
            assert_eq!(
                fs::read_to_string(file(i)).unwrap(),
                format!("before {i}\n{newer}"),
                "after step {step}"
            );
        }
        let said = String::from_utf8_lossy(&o.stdout).into_owned();
        for i in [39, 37] {
            assert!(
                said.contains(&format!("f{i:03}: written again")),
                "{step}: {said}"
            );
        }
        assert_eq!(said.matches("written again").count(), 2, "{said}");
        // What stood there is kept, and the log names it.
        let log = fs::read_to_string(backup(&s).join("recovery.log")).unwrap();
        let kept = log
            .lines()
            .filter(|line| line.contains("f037\t"))
            .filter_map(|line| fs::read(backup(&s).join(line.split('\t').next()?)).ok())
            .any(|bytes| bytes == [0; 10]);
        assert!(kept, "{log}");
    }
}
