//! Random git sessions of an agent and a person in one repository, with
//! undos (decision 0075). No undo breaks the repository, and with nobody
//! else at work no plain undo refuses.
mod common;
use common::*;
use proptest::{
    prelude::*,
    test_runner::{Config, FileFailurePersistence, RngSeed},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Output,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
    time::{Duration, Instant},
};

/// Ordinary runs replay this seed, as in tests/harness.rs (decision 0049).
const DEFAULT_SEED: u64 = 7512638140226819043;

fn config() -> Config {
    let base = Config::default();
    Config {
        cases: std::env::var("SAQTA_GIT_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(32),
        failure_persistence: Some(Box::new(FileFailurePersistence::Direct(
            "tests/git_sessions.proptest-regressions",
        ))),
        rng_seed: match base.rng_seed {
            RngSeed::Random => RngSeed::Fixed(DEFAULT_SEED),
            seed => seed,
        },
        ..base
    }
}

/// One operation. `a` and `b` choose the file, the content, the branch.
#[derive(Clone, Copy, Debug)]
struct Op {
    kind: u8,
    a: u8,
    b: u8,
}

#[derive(Clone, Debug)]
enum Step {
    /// One command of the agent.
    Agent(Vec<Op>),
    Person(Vec<Op>),
    /// The repository that the project was cloned from gets a commit.
    Origin(Op),
    /// An undo between the commands.
    Undo(Undo),
}

/// How a command is undone.
#[derive(Clone, Copy, Debug)]
struct Undo {
    /// Which of the commands not undone yet. None: the newest.
    pick: Option<u8>,
    force: bool,
    /// Kill the undo after this many steps, then resume it.
    kill: Option<u8>,
}

const KINDS: u8 = 32;

fn op() -> impl Strategy<Value = Op> {
    (0..KINDS, any::<u8>(), any::<u8>()).prop_map(|(kind, a, b)| Op { kind, a, b })
}
fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        6 => proptest::collection::vec(op(), 1..=4).prop_map(Step::Agent),
        3 => proptest::collection::vec(op(), 1..=3).prop_map(Step::Person),
        1 => op().prop_map(Step::Origin),
        2 => undo_step().prop_map(Step::Undo),
    ]
}
fn undo_step() -> impl Strategy<Value = Undo> {
    let pick = prop_oneof![3 => Just(None), 1 => any::<u8>().prop_map(Some)];
    let kill = prop_oneof![3 => Just(None), 1 => (1..40u8).prop_map(Some)];
    (pick, prop::bool::weighted(0.25), kill).prop_map(|(pick, force, kill)| Undo {
        pick,
        force,
        kill,
    })
}

/// The shell line of an operation. Files, contents and names are few, so
/// that equal contents and equal commits come back often.
fn line(op: Op) -> String {
    let of = |names: &[&'static str], n: u8| names[n as usize % names.len()];
    let file = of(&["a", "b", "d/c", "e"], op.a);
    let other = of(&["b", "e", "a", "d/f"], op.b);
    let content = of(&["one", "two", "three"], op.b);
    let branch = of(&["master", "x", "y"], op.a);
    let commit = of(&["origin/master", "x", "y", "HEAD~1", "master"], op.a);
    let back = of(&["HEAD", "HEAD~1", "origin/master"], op.a);
    let tag = of(&["v", "w"], op.a);
    match op.kind {
        0..=3 => format!("mkdir -p d; echo {content} > {file}"),
        4 => format!("mkdir -p d; echo {content} >> {file}"),
        5 => "git add -A".into(),
        6 => format!("git add {file}"),
        7..=9 => format!("git add -A; git commit -qm {content}"),
        10 => "git commit -qa --amend --no-edit".into(),
        11 | 12 => "git stash -q".into(),
        13 | 14 => "git stash pop -q".into(),
        15 => format!("git branch {branch}"),
        16 => format!("git switch -q {branch}"),
        17 => format!("git switch -qc {branch}"),
        18 => format!("git merge -q --no-edit {commit} || git merge --abort"),
        19 => "git revert --no-edit HEAD || git revert --abort".into(),
        20 => format!("git cherry-pick {commit} || git cherry-pick --abort"),
        21 => "git reset -q --soft HEAD~1".into(),
        22 => format!("git reset -q {back}"),
        23 => format!("git reset -q --hard {back}"),
        24 => format!("git tag {tag}"),
        25 => format!("git rm -qf {file}"),
        26 => format!("mkdir -p d; git mv -f {file} {other}"),
        27 | 28 => "git fetch -q".into(),
        29 => of(&["git gc -q", "git gc -q --prune=now"], op.a).into(),
        30 => of(&["git repack -adq", "git prune"], op.a).into(),
        _ => "git clean -fdq".into(),
    }
}

/// Every file outside `.git/objects` and the index, by its bytes.
type Tree = BTreeMap<PathBuf, (u32, Vec<u8>)>;

fn tree(root: &Path) -> Tree {
    let mut found = Tree::new();
    let mut open = vec![root.to_owned()];
    while let Some(folder) = open.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(root).unwrap().to_owned();
            if [".git/objects", ".git/index"]
                .map(Path::new)
                .contains(&name.as_path())
            {
                continue;
            }
            let kind = fs::symlink_metadata(&path).unwrap();
            let bytes = if kind.is_dir() {
                open.push(path);
                Vec::new()
            } else {
                fs::read(path).unwrap()
            };
            found.insert(name, (kind.permissions().mode(), bytes));
        }
    }
    found
}

#[derive(Clone, PartialEq)]
struct State {
    tree: Tree,
    /// The refs, HEAD and the status, as git prints them.
    git: String,
}

/// How long a record may take to end, on a slow machine too.
const RECORDS_END: Duration = Duration::from_secs(20);

struct Session {
    s: Sandbox,
    p: PathBuf,
    /// The records in the store, oldest first, and whether each is undone.
    /// What a held command left running has a record of its own.
    commands: Vec<(u64, bool)>,
    log: Vec<String>,
}

impl Session {
    fn new() -> Self {
        let (mut s, p) = capture_fixture("git-sessions");
        s.env.remove(OsStr::new("SAQTA_RULES"));
        for (name, value) in [
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_EDITOR", "true"),
            ("GIT_AUTHOR_NAME", "n"),
            ("GIT_AUTHOR_EMAIL", "n@example.invalid"),
            ("GIT_COMMITTER_NAME", "n"),
            ("GIT_COMMITTER_EMAIL", "n@example.invalid"),
            // Equal commits have one name, on every day.
            ("GIT_AUTHOR_DATE", "2000000000 +0000"),
            ("GIT_COMMITTER_DATE", "2000000000 +0000"),
        ] {
            s.env.insert(name.into(), value.into());
        }
        let session = Self {
            s,
            p,
            commands: Vec::new(),
            log: Vec::new(),
        };
        let o = session.sh(
            "set -e; git init -q -b master ../origin; cd ../origin; mkdir d
             echo one > a; echo two > b; echo three > d/c; git add -A; git commit -qm one
             echo two >> a; git commit -qam two
             git clone -q . ../project",
        );
        assert!(o.status.success(), "{}", session.said(&o));
        std::thread::sleep(Duration::from_millis(10));
        session
    }

    fn sh(&self, script: &str) -> Output {
        let mut c = self.s.command("sh");
        c.args(["-c", script]).current_dir(&self.p);
        run(c)
    }

    fn script(ops: &[Op]) -> String {
        let lines: Vec<String> = ops.iter().map(|op| line(*op)).collect();
        lines.join("\n") + "\n:"
    }

    fn agent(&mut self, script: &str) {
        std::thread::sleep(Duration::from_millis(5));
        let mut c = self.s.exec(&["--session", "random", "-c", script]);
        c.current_dir(&self.p);
        let o = run(c);
        let known = self.commands.len();
        self.read_records();
        let new: Vec<u64> = self.commands[known..].iter().map(|(id, _)| *id).collect();
        let code = o.status.code();
        self.log
            .push(format!("command {new:?}, exit {code:?}:\n{script}"));
        assert!(matches!(code, Some(0 | 77)), "{}", self.said(&o));
        assert!(!new.is_empty(), "no record: {}", self.said(&o));
    }

    /// Adds the records that are new in the store. Returns those that have
    /// not ended.
    fn read_records(&mut self) -> Vec<String> {
        let o = run(self.s.saqta(&["log", "--json", "-n", "1000"]));
        assert!(o.status.success(), "{}", self.said(&o));
        let records: Vec<serde_json::Value> = serde_json::from_slice(&o.stdout).unwrap();
        let mut open = Vec::new();
        for record in records.iter().rev() {
            let id = record["id"].as_u64().unwrap();
            if self.commands.iter().all(|(known, _)| *known != id) {
                self.commands.push((id, false));
            }
            if record["status"] != "finished" {
                open.push(format!("{id}, {}: {}", record["status"], record["command"]));
            }
        }
        open
    }

    /// Undo refuses while a command runs. The run marker of its supervisor
    /// can stay for a moment after the record has ended.
    fn wait_for_records(&mut self) {
        let deadline = Instant::now() + RECORDS_END;
        loop {
            let open = self.read_records();
            let supervisors = self.s.run_markers();
            if open.is_empty() && supervisors.is_empty() {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "still running after {RECORDS_END:?}: records {open:#?}, supervisors {supervisors:?}\n{}",
                self.log.join("\n")
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Later than what the last command left: file times have a coarse clock.
    fn person(&mut self, script: &str, who: &str) {
        std::thread::sleep(Duration::from_millis(25));
        self.sh(script);
        std::thread::sleep(Duration::from_millis(5));
        self.log.push(format!("{who}:\n{script}"));
    }

    fn said(&self, o: &Output) -> String {
        format!(
            "{}\nstatus {:?}\nstdout: {}\nstderr: {}\nproject: {}",
            self.log.join("\n"),
            o.status.code(),
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr),
            self.p.display()
        )
    }

    /// What `git fsck` says is wrong.
    fn fsck(&self) -> BTreeSet<String> {
        let o = self.sh("git fsck --full --no-dangling 2>&1");
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter(|line| !line.starts_with("notice: "))
            .map(str::to_owned)
            .collect()
    }

    fn state(&self) -> State {
        let git = "git for-each-ref; cat .git/HEAD; git --no-optional-locks status --porcelain";
        State {
            tree: tree(&self.p),
            git: String::from_utf8_lossy(&self.sh(git).stdout).into_owned(),
        }
    }

    /// `alone`: only agent commands, undone newest first. None: every record
    /// is undone already.
    fn undo(&mut self, how: Undo, alone: bool) -> Option<Reached> {
        self.wait_for_records();
        let open: Vec<usize> = (0..self.commands.len())
            .rev()
            .filter(|&at| !self.commands[at].1)
            .collect();
        if open.is_empty() {
            return None;
        }
        let at = open[how.pick.unwrap_or(0) as usize % open.len()];
        let id = self.commands[at].0.to_string();
        let (before, wrong) = (tree(&self.p), self.fsck());
        let undo = |extra: &[&str], kill: Option<u8>| {
            let mut c = self.s.saqta(&["undo", &id]);
            c.args(extra).current_dir(&self.p);
            if how.force {
                c.arg("--force");
            }
            if let Some(steps) = kill {
                c.env("SAQTA_TEST_ABORT_AFTER", steps.to_string());
            }
            run(c)
        };
        let mut o = undo(&[], how.kill);
        let killed = o.status.code() == Some(86);
        if killed {
            o = undo(&["--resume"], None);
        }
        let done = o.status.success();
        self.log.push(format!(
            "undo {id}, force {}, killed {killed}: {}",
            how.force,
            if done { "done" } else { "refused" }
        ));
        let new: Vec<String> = self.fsck().difference(&wrong).cloned().collect();
        assert!(
            new.is_empty(),
            "(a) undo {id} broke the repository: {new:#?}\n{}",
            self.said(&o)
        );
        if !done {
            assert!(
                !alone,
                "(b) refused with nobody else at work: {}",
                self.said(&o)
            );
            assert!(!killed, "the resume refused: {}", self.said(&o));
            assert!(
                before == tree(&self.p),
                "a refusal changed something: {}",
                self.said(&o)
            );
            return Some(Reached::Refused);
        }
        self.commands[at].1 = true;
        Some(if how.force {
            Reached::Forced
        } else {
            Reached::Undone
        })
    }
}

enum Reached {
    Undone,
    Forced,
    Refused,
}

fn check(steps: &[Step], undos: &[Undo], alone: bool) -> [usize; 4] {
    let mut session = Session::new();
    let start = session.state();
    let mut reached = [0; 4];
    let mut undo = |session: &mut Session, mut how: Undo| {
        if alone {
            (how.pick, how.force) = (None, false);
        }
        reached[match session.undo(how, alone) {
            None => return,
            Some(Reached::Undone) => 1,
            Some(Reached::Forced) => 2,
            Some(Reached::Refused) => 3,
        }] += 1;
    };
    for step in steps {
        match step {
            Step::Agent(ops) => session.agent(&Session::script(ops)),
            Step::Person(ops) if !alone => session.person(&Session::script(ops), "the person"),
            Step::Person(_) => {}
            Step::Origin(op) => {
                let add = Op { kind: 0, ..*op };
                let script = format!("cd ../origin; {}; git add -A; git commit -qm o", line(add));
                session.person(&script, "the origin");
            }
            Step::Undo(how) => undo(&mut session, *how),
        }
    }
    session.wait_for_records();
    let every = if alone { session.commands.len() } else { 0 };
    for how in undos.iter().cycle().take(undos.len().max(every)) {
        undo(&mut session, *how);
    }
    if alone {
        let end = session.state();
        let names = start.tree.keys().chain(end.tree.keys());
        let different: BTreeSet<&PathBuf> = names
            .filter(|name| start.tree.get(*name) != end.tree.get(*name))
            .collect();
        assert!(
            different.is_empty() && start.git == end.git,
            "(b) not as at the start: {different:?}\n{}\n--- at the start:\n{}\n{}",
            end.git,
            start.git,
            session.log.join("\n")
        );
    }
    reached[0] = session.commands.len();
    reached
}

/// Newer versions of git leave `git maintenance` running. When the command
/// is held, what goes on has a record of its own, with the next id.
#[test]
fn a_background_job_of_a_held_command_is_undone_like_the_others() {
    let mut session = Session::new();
    session.person("echo secret > .env", "the person");
    let start = session.state();
    // The job goes on when the test says so, or after some seconds.
    session.agent(
        "(n=0; while [ ! -f ../go ] && [ \"$n\" -lt 500 ]; do n=$((n+1)); sleep .02; done
         sleep .3; git tag late; echo late >> a) </dev/null >/dev/null 2>&1 &
         rm .env",
    );
    fs::write(session.p.join("../go"), "").unwrap();
    session.agent("echo next > b");
    session.wait_for_records();
    let changed = session.state();
    assert!(
        changed.git.contains("refs/tags/late")
            && changed.tree[Path::new("a")].1.ends_with(b"late\n"),
        "the job changed nothing: {}",
        changed.git
    );

    let plain = Undo {
        pick: None,
        force: false,
        kill: None,
    };
    while session.undo(plain, true).is_some() {}
    assert!(
        session.state() == start,
        "not as at the start:\n{}",
        session.log.join("\n")
    );
    assert_eq!(shown(&session.s, 1)["held"], true);
    let job = &shown(&session.s, 2)["meta"]["command"];
    assert_eq!(job, "background of command 1");
    assert_eq!(session.commands, [(1, true), (2, true), (3, true)]);
}

static REACHED: [AtomicUsize; 5] = [const { AtomicUsize::new(0) }; 5];

proptest! {
    #![proptest_config(config())]
    #[test]
    fn undo_never_breaks_a_repository(
        steps in proptest::collection::vec(step(), 2..=9),
        undos in proptest::collection::vec(undo_step(), 1..=6),
        alone in prop::bool::weighted(0.4),
    ) {
        let reached = check(&steps, &undos, alone);
        let mut total = [0; 5];
        for (at, count) in std::iter::once(1).chain(reached).enumerate() {
            total[at] = REACHED[at].fetch_add(count, Relaxed) + count;
        }
        if total[0].is_multiple_of(50) || total[0] == config().cases as usize {
            eprintln!(
                "git: {} sessions, {} agent commands; {} plain undos, {} with --force, {} refused",
                total[0], total[1], total[2], total[3], total[4]
            );
        }
    }
}
