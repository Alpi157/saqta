//! An undo that stopped goes on from its log (decision 0070): to the exact
//! earlier tree, or it refuses and changes nothing.
mod common;
use common::{undo_log::undo_states, *};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

type Tree = BTreeMap<Vec<u8>, u64>;

/// Command 1 changes files in several ways.
fn changed(name: &str, files: usize) -> (Sandbox, PathBuf, Tree) {
    let (s, p) = capture_fixture(name);
    fs::create_dir_all(p.join("t/old")).unwrap();
    for i in 0..files {
        fs::write(p.join(format!("t/old/f{i:03}")), format!("before {i}\n")).unwrap();
    }
    fs::hard_link(p.join("t/old/f000"), p.join("t/link")).unwrap();
    let before = tree_hash(&p);
    let change = "mv t/old t/new; i=0; for f in t/new/*; do i=$((i+1)); \
        case $((i%4)) in 0) echo more >> $f;; 1) rm $f;; 2) echo new > $f;; 3) mv $f $f.moved;; esac; \
        done; echo made > t/made";
    assert_success(&script(&s, &p, change));
    (s, p, before)
}

fn backup(s: &Sandbox) -> PathBuf {
    let home = PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")]);
    fs::read_dir(home.join("q/main"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .as_encoded_bytes()
                .starts_with(b"undo-1-")
        })
        .unwrap()
}

fn undo_with(s: &Sandbox, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut c = s.saqta(&["undo", "1"]);
    c.args(args).envs(env.iter().copied());
    run(c)
}

fn stopped(s: &Sandbox, args: &[&str], env: &[(&str, &str)]) {
    let o = undo_with(s, args, env);
    assert_eq!(o.status.code(), Some(86), "{o:?}");
}

fn resumed(s: &Sandbox, p: &Path, before: &Tree) {
    let o = undo_with(s, &["--resume"], &[]);
    assert_success(&o);
    assert_tree(before, p);
}

/// Every file below `folder`, with its bytes.
fn contents(folder: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fs::read_dir(folder)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_file())
        .map(|p| (p.clone(), fs::read(p).unwrap()))
        .collect()
}

#[test]
fn a_line_says_only_what_changed_and_no_json_object() {
    let (s, _, _) = changed("log-lines", 40);
    stopped(&s, &[], &[("SAQTA_TEST_ABORT_AFTER", "60")]);
    let log = fs::read(backup(&s).join("state.log")).unwrap();
    let lines: Vec<_> = log.split_inclusive(|&b| b == b'\n').collect();
    assert!(lines.len() >= 60, "{}", lines.len());
    // alpha.3 takes any JSON object for a whole state.
    assert!(lines.iter().all(|line| line.starts_with(b"+{")));
    // No line names what an earlier effect did.
    let size = |lines: &[&[u8]]| lines.iter().map(|l| l.len()).sum::<usize>() / lines.len();
    let (early, late) = (size(&lines[10..30]), size(&lines[lines.len() - 20..]));
    assert!(late < early * 2, "{early} bytes a line, later {late}");
}

#[test]
fn a_kill_between_the_whole_state_and_the_empty_log() {
    for nth in ["2", "3", "4"] {
        let (s, p, before) = changed("log-whole", 40);
        let env = [
            ("SAQTA_TEST_WHOLE_AFTER", "6000"),
            ("SAQTA_TEST_ABORT_WHOLE", nth),
        ];
        stopped(&s, &[], &env);
        let state: serde_json::Value =
            serde_json::from_slice(&fs::read(backup(&s).join("state.json")).unwrap()).unwrap();
        // The log still has every line that the state contains.
        let log = fs::read(backup(&s).join("state.log")).unwrap();
        let lines = log.iter().filter(|&&b| b == b'\n').count();
        assert!(lines > 1 && state["steps"].as_u64().unwrap() > 1, "{state}");
        resumed(&s, &p, &before);
    }
}

/// Every undo without --resume says that one stopped partway, whatever else
/// would stop it.
fn refuses_without_resume(s: &Sandbox, folder: &Path) {
    let said = format!(
        "saqta: a previous undo stopped partway; run `saqta undo 1 --resume`; recovery files: {}\n",
        folder.display()
    );
    fs::write(folder.join("error"), "an effect write failed").unwrap();
    for args in [&[][..], &["--force"], &["--dry-run"]] {
        let o = run(s.saqta(&[&["undo", "1"][..], args].concat()));
        assert_eq!(o.status.code(), Some(125), "{args:?}");
        assert_eq!(String::from_utf8_lossy(&o.stderr), said, "{args:?}");
    }
    fs::remove_file(folder.join("error")).unwrap();
}

#[test]
fn a_kill_before_the_undo_is_marked_as_begun() {
    for state in [true, false] {
        let (s, p, before) = changed("log-begun", 40);
        // The first whole state is there, and `undo-in-progress` is not.
        stopped(&s, &[], &[("SAQTA_TEST_ABORT_WHOLE", "1")]);
        let folder = PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")]).join("cmd/1");
        assert!(!folder.join("undo-in-progress").exists());
        if !state {
            // Killed a moment before that.
            fs::remove_file(backup(&s).join("state.json")).unwrap();
        }
        if state {
            refuses_without_resume(&s, &folder);
        }
        // The resume is killed too, and gc can see that it began.
        stopped(&s, &["--resume"], &[("SAQTA_TEST_ABORT_AFTER", "9")]);
        assert!(folder.join("undo-in-progress").exists());
        resumed(&s, &p, &before);
        assert!(folder.join("undone").exists() && !folder.join("undo-in-progress").exists());
    }
}

/// A copy within the store has no marker: its name says that it is done. Kill
/// the undo inside each copy, and after each step before the log says so.
#[test]
fn a_kill_at_a_copy_within_the_store() {
    for hook in ["SAQTA_TEST_ABORT_COPYING", "SAQTA_TEST_ABORT_AFTER"] {
        let mut stops = 0;
        for step in 0..20 {
            let (s, p) = capture_fixture("log-copy");
            fs::write(p.join("a"), "before\n").unwrap();
            fs::hard_link(p.join("a"), p.join("b")).unwrap();
            let before = tree_hash(&p);
            assert_success(&script(&s, &p, "echo after > a; echo made > c"));
            let o = undo_with(&s, &[], &[(hook, &step.to_string())]);
            if o.status.code() == Some(86) {
                stops += 1;
                resumed(&s, &p, &before);
            }
            assert_tree(&before, &p);
            // What the undo moved aside is there, under its number.
            let kept: Vec<_> = contents(&backup(&s))
                .into_iter()
                .filter(|(path, _)| {
                    let name = path.file_name().unwrap().to_str().unwrap();
                    name.parse::<u64>().is_ok()
                })
                .map(|(_, bytes)| bytes)
                .collect();
            for text in ["after\n", "made\n"] {
                assert!(
                    kept.iter().any(|bytes| bytes == text.as_bytes()),
                    "{hook}={step}: {text:?} is not in {kept:?}"
                );
            }
        }
        // Two copies, among more steps.
        assert!(stops >= 2, "{hook}: {stops}");
    }
}

/// Write the log as alpha.3 did: a whole state on each line, no numbers.
fn as_alpha_3(folder: &Path) {
    let mut states = undo_states(folder);
    for state in &mut states {
        state.as_object_mut().unwrap().remove("logged");
    }
    assert!(states.len() > 2);
    fs::write(
        folder.join("state.json"),
        serde_json::to_vec(&states[0]).unwrap(),
    )
    .unwrap();
    let mut log = Vec::new();
    for state in &states[1..] {
        serde_json::to_writer(&mut log, state).unwrap();
        log.push(b'\n');
    }
    fs::write(folder.join("state.log"), log).unwrap();
}

#[test]
fn a_log_of_whole_states_resumes() {
    for step in ["5", "17", "50"] {
        let (s, p, before) = changed("log-alpha3", 40);
        stopped(&s, &[], &[("SAQTA_TEST_ABORT_AFTER", step)]);
        as_alpha_3(&backup(&s));
        // Also when the resume is killed before it emptied that log.
        stopped(&s, &["--resume"], &[("SAQTA_TEST_ABORT_WHOLE", "1")]);
        stopped(&s, &["--resume"], &[("SAQTA_TEST_ABORT_AFTER", "55")]);
        resumed(&s, &p, &before);
    }
}

#[test]
fn a_damaged_or_unknown_line_refuses_and_changes_nothing() {
    let (s, p, before) = changed("log-damaged", 40);
    stopped(&s, &[], &[("SAQTA_TEST_ABORT_AFTER", "30")]);
    let log = backup(&s).join("state.log");
    let bytes = fs::read(&log).unwrap();
    let lines: Vec<_> = bytes.split_inclusive(|&b| b == b'\n').collect();
    let last = *lines.last().unwrap();
    let text = std::str::from_utf8(last).unwrap();
    let without = |at: usize| [&lines[..at], &lines[at + 1..]].concat().concat();
    let with = |line: &str| [&bytes, line.as_bytes()].concat();
    let damaged = [
        (
            "a cut line",
            [&bytes, &last[..last.len() / 2], b"\n"].concat(),
        ),
        ("a missing line", without(lines.len() / 2)),
        ("a line twice", with(text)),
        ("an empty line", with("\n")),
        (
            "an unknown field",
            with(&text.replacen("{", "{\"later\":1,", 1)),
        ),
        ("an empty change", with("+{}\n")),
        ("any JSON object", with("{}\n")),
        ("a change without its mark", with(&text[1..])),
        ("another mark", with(&text.replacen('+', "-", 1))),
    ];
    let tree = tree_hash(&p);
    for (what, damaged) in damaged {
        fs::write(&log, damaged).unwrap();
        let kept = contents(&backup(&s));
        for args in [&["--resume"][..], &["--resume", "--force"]] {
            let o = undo_with(&s, args, &[]);
            assert!(!o.status.success(), "{what}");
            assert!(
                String::from_utf8_lossy(&o.stderr).contains("state.log"),
                "{what}: {o:?}"
            );
            assert_tree(&tree, &p);
            assert_eq!(contents(&backup(&s)), kept, "{what}");
        }
    }
    fs::write(&log, &bytes).unwrap();
    resumed(&s, &p, &before);
}

const FILES: usize = 2000;
const KILLS: usize = 20;

/// 2,000 files that a command changes, half of them in place and half by a
/// rename, and that its undo puts back.
struct Killed {
    s: Sandbox,
    p: PathBuf,
    before: Tree,
    id: u64,
    /// How long the last whole undo took.
    whole: Duration,
}

impl Killed {
    fn new(name: &str) -> Self {
        let (s, p) = capture_fixture(name);
        for i in 0..FILES {
            let path = p.join(format!("t/d{}/f{i:04}", i / 100));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("before {i}\n")).unwrap();
        }
        let before = tree_hash(&p);
        let mut killed = Self {
            s,
            p,
            before,
            id: 0,
            whole: Duration::ZERO,
        };
        killed.change();
        let started = Instant::now();
        assert_success(&killed.undo(&[]));
        killed.whole = started.elapsed();
        assert_tree(&killed.before, &killed.p);
        killed
    }

    fn change(&mut self) {
        let change = "import os
for i in range(2000):
    path = f't/d{i // 100}/f{i:04}'
    if i % 2:
        open(path, 'w').write('in place\\n')
    else:
        open(path + '.new', 'w').write('by a rename\\n')
        os.rename(path + '.new', path)";
        let mut c = self.s.exec(&["--", "python3", "-c", change]);
        c.current_dir(&self.p);
        assert_success(&Running::spawn(c, None).output_with_timeout(Duration::from_secs(60)));
        self.id += 1;
    }

    fn undo(&self, args: &[&str]) -> Output {
        let mut c = self.s.saqta(&["undo", &self.id.to_string()]);
        c.args(args);
        Running::spawn(c, None).output_with_timeout(Duration::from_secs(60))
    }

    /// Kill an undo after `delay`. False when it was done before that.
    fn kill_after(&self, delay: Duration) -> bool {
        let mut c = self.s.saqta(&["undo", &self.id.to_string()]);
        let mut child = c
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(delay);
        // SIGKILL.
        child.kill().unwrap();
        child.wait().unwrap();
        // It may be over already, or have only its exit left.
        let folder =
            PathBuf::from(&self.s.env[OsStr::new("SAQTA_HOME")]).join(format!("cmd/{}", self.id));
        !folder.join("undone").exists() || folder.join("undo-in-progress").exists()
    }
}

#[test]
fn a_kill_at_any_moment_resumes_to_the_exact_tree() {
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    if !python(&capture_fixture("log-python").0) {
        return;
    }
    // Four projects at once, each with its own store.
    std::thread::scope(|scope| {
        for thread in 0..4u32 {
            scope.spawn(move || {
                let mut undo = Killed::new(&format!("log-kill-{thread}"));
                // Far apart for each project, and never zero.
                let mut random = (u64::from(seed) << 8 | u64::from(thread + 1))
                    .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                    | 1;
                let mut kills = 0;
                while kills < KILLS / 4 {
                    undo.change();
                    // xorshift64
                    random ^= random << 13;
                    random ^= random >> 7;
                    random ^= random << 17;
                    let part = (random % 1000) as f64 / 1000.0;
                    let delay = undo.whole.mul_f64(part);
                    if undo.kill_after(delay) {
                        kills += 1;
                        println!("project {thread}: killed {delay:?} into {:?}", undo.whole);
                        let o = undo.undo(&["--resume"]);
                        let said = String::from_utf8_lossy(&o.stderr);
                        assert!(o.status.success(), "seed {seed}, {delay:?}: {said}");
                    }
                    assert_tree(&undo.before, &undo.p);
                }
            });
        }
    });
}
