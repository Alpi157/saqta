//! Random sessions of agent commands, a person's work in between, releases of
//! holds, and undos (decision 0074). A plain undo never takes away what is newer than its
//! command, and with nobody else at work it never refuses.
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
    path::{Path, PathBuf},
    process::Output,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
    time::Duration,
};

/// Ordinary runs replay this seed, as in tests/harness.rs (decision 0049).
const DEFAULT_SEED: u64 = 7401586327719406318;

fn config() -> Config {
    let base = Config::default();
    Config {
        cases: std::env::var("SAQTA_NEWER_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(48),
        failure_persistence: Some(Box::new(FileFailurePersistence::Direct(
            "tests/newer_sessions.proptest-regressions",
        ))),
        rng_seed: match base.rng_seed {
            RngSeed::Random => RngSeed::Fixed(DEFAULT_SEED),
            seed => seed,
        },
        ..base
    }
}

/// One operation. `a`, `b` and `n` choose among what is there.
#[derive(Clone, Copy, Debug)]
struct Op {
    kind: u8,
    a: u8,
    b: u8,
    n: u8,
}

#[derive(Clone, Debug)]
enum Step {
    /// One command.
    Agent(Vec<Op>),
    Person(Op),
    /// The person lets the result of a held command stand after all: which of
    /// the open holds. It is a command that can be undone too.
    Release(u8),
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

fn op(kinds: std::ops::Range<u8>) -> impl Strategy<Value = Op> {
    (kinds, any::<u8>(), any::<u8>(), any::<u8>()).prop_map(|(kind, a, b, n)| Op { kind, a, b, n })
}
fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        6 => proptest::collection::vec(op(0..14), 1..=4).prop_map(Step::Agent),
        4 => op(0..7).prop_map(Step::Person),
        3 => any::<u8>().prop_map(Step::Release),
        1 => undo_step().prop_map(Step::Undo),
    ]
}
fn undo_step() -> impl Strategy<Value = Undo> {
    let pick = prop_oneof![3 => Just(None), 1 => any::<u8>().prop_map(Some)];
    let kill = prop_oneof![3 => Just(None), 1 => (1..12u8).prop_map(Some)];
    (pick, prop::bool::weighted(0.2), kill).prop_map(|(pick, force, kill)| Undo {
        pick,
        force,
        kill,
    })
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Entry {
    Folder,
    File(String),
    Link(PathBuf),
}
/// The project without `.git`.
type Tree = BTreeMap<PathBuf, Entry>;

fn tree(root: &Path) -> Tree {
    let mut found = Tree::new();
    let mut open = vec![root.to_owned()];
    while let Some(folder) = open.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(root).unwrap().to_owned();
            if name == Path::new(".git") {
                continue;
            }
            let kind = fs::symlink_metadata(&path).unwrap();
            let entry = if kind.is_dir() {
                open.push(path);
                Entry::Folder
            } else if kind.is_symlink() {
                Entry::Link(fs::read_link(path).unwrap())
            } else {
                Entry::File(String::from_utf8_lossy(&fs::read(path).unwrap()).into_owned())
            };
            found.insert(name, entry);
        }
    }
    found
}

/// The contents of a tree, wherever they are: of files, of links, and the
/// folders that the person made, whose names are unique.
fn contents(tree: &Tree) -> BTreeSet<String> {
    tree.iter()
        .filter_map(|(name, entry)| match entry {
            Entry::File(text) => Some(text.clone()),
            Entry::Link(to) => Some(format!("link to {}", to.display())),
            Entry::Folder => {
                let name = name.file_name()?.to_str()?;
                name.starts_with("mine").then(|| format!("folder {name}"))
            }
        })
        .collect()
}

/// A command that ran.
struct Ran {
    id: u64,
    script: String,
    before: Tree,
    after: Tree,
    undone: bool,
    /// It has a hold that nobody closed.
    held: bool,
}

struct Session {
    s: Sandbox,
    p: PathBuf,
    /// Makes every text unique.
    texts: usize,
    commands: Vec<Ran>,
    /// Contents that the person took away.
    destroyed: BTreeSet<String>,
    log: Vec<String>,
}

const FILES: [&str; 4] = ["f", "g", ".env", "n"];
const FOLDERS: [&str; 4] = ["u", "v", "w", "s"];

impl Session {
    fn new() -> Self {
        let (mut s, p) = capture_fixture("newer-sessions");
        s.env.remove(OsStr::new("SAQTA_RULES"));
        let session = Self {
            s,
            p,
            texts: 0,
            commands: Vec::new(),
            destroyed: BTreeSet::new(),
            log: Vec::new(),
        };
        let config = Path::new(&session.s.env[OsStr::new("HOME")]).join(".config/saqta");
        fs::create_dir_all(&config).unwrap();
        fs::write(
            config.join("config.toml"),
            "release_without_terminal = true\n",
        )
        .unwrap();
        let mut git = session.s.command("git");
        git.args(["--no-optional-locks", "init", "-q", "."])
            .current_dir(&session.p);
        assert_success(&run(git));
        for (name, text) in [
            ("a/f", "in a/f\n"),
            ("a/.env", "in a/.env\n"),
            ("b/f", "in b/f, longer\n"),
            ("b/s/f", "in b/s/f\n"),
            ("g", "in g\n"),
        ] {
            let path = session.p.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        std::thread::sleep(Duration::from_millis(10));
        session
    }

    fn text(&mut self) -> String {
        self.texts += 1;
        format!("t{}{}", self.texts, "+".repeat(self.texts % 7))
    }

    /// The shell line for one operation of an agent, in a project with
    /// `there`, which it changes in the same way.
    fn line(&mut self, op: Op, there: &mut BTreeMap<PathBuf, u8>) -> Option<String> {
        const FOLDER: u8 = 0;
        const FILE: u8 = 1;
        const LINK: u8 = 2;
        let of = |there: &BTreeMap<PathBuf, u8>, kinds: &[u8]| -> Vec<PathBuf> {
            let of_kind = there.iter().filter(|(_, kind)| kinds.contains(kind));
            of_kind.map(|(name, _)| name.clone()).collect()
        };
        let pick = |from: Vec<PathBuf>, n: u8| -> Option<PathBuf> {
            (!from.is_empty()).then(|| from[n as usize % from.len()].clone())
        };
        let folders = of(there, &[FOLDER]);
        let mut parents = vec![PathBuf::new()];
        parents.extend(folders.iter().cloned());
        let parent = pick(parents, op.b)?;
        let new_file = parent.join(FILES[op.n as usize % 4]);
        let new_folder = parent.join(FOLDERS[op.n as usize % 4]);
        let any_file = pick(of(there, &[FILE]), op.a);
        let any_folder = pick(folders, op.a);
        let name = |path: &Path| format!("'./{}'", path.display());
        let forget = |there: &mut BTreeMap<PathBuf, u8>, gone: &Path| {
            there.retain(|name, _| !name.starts_with(gone));
        };
        let below = |there: &BTreeMap<PathBuf, u8>, from: &Path, to: &Path| {
            let found = there.iter().filter_map(|(name, kind)| {
                let tail = name.strip_prefix(from).ok()?;
                Some((to.components().chain(tail.components()).collect(), *kind))
            });
            found.collect::<Vec<(PathBuf, u8)>>()
        };
        Some(match op.kind {
            0 | 1 => {
                if there.get(&new_file) == Some(&FOLDER) {
                    return None;
                }
                let line = format!("echo {} > {}", self.text(), name(&new_file));
                there.insert(new_file, FILE);
                line
            }
            2 => format!("echo {} >> {}", self.text(), name(&any_file?)),
            3 => format!("echo {} > {}", self.text(), name(&any_file?)),
            4 => {
                let file = pick(of(there, &[FILE, LINK]), op.a)?;
                forget(there, &file);
                format!("rm {}", name(&file))
            }
            5 => {
                let folder = any_folder?;
                forget(there, &folder);
                format!("rm -rf {}", name(&folder))
            }
            6 => {
                let folder = any_folder?;
                forget(there, &folder);
                there.insert(folder.clone(), FOLDER);
                let file = folder.join(FILES[op.n as usize % 4]);
                there.insert(file.clone(), FILE);
                let folder = name(&folder);
                let text = self.text();
                format!(
                    "rm -rf {folder}; mkdir {folder}; echo {text} > {}",
                    name(&file)
                )
            }
            7 => {
                let file = any_file?;
                if there.get(&new_file) == Some(&FOLDER) || new_file == file {
                    return None;
                }
                forget(there, &file);
                there.insert(new_file.clone(), FILE);
                format!("mv -T {} {}", name(&file), name(&new_file))
            }
            8..=10 => {
                let folder = any_folder?;
                if there.contains_key(&new_folder) || new_folder.starts_with(&folder) {
                    return None;
                }
                let copies = below(there, &folder, &new_folder);
                let copy = op.kind == 10;
                if !copy {
                    forget(there, &folder);
                }
                there.extend(copies);
                let how = if copy { "cp -rT" } else { "mv -T" };
                format!("{how} {} {}", name(&folder), name(&new_folder))
            }
            11 => {
                if there.contains_key(&new_folder) {
                    return None;
                }
                let line = format!("mkdir {}", name(&new_folder));
                there.insert(new_folder, FOLDER);
                line
            }
            12 => {
                if there.contains_key(&new_file) {
                    return None;
                }
                let line = format!("ln -s to-{} {}", self.text(), name(&new_file));
                there.insert(new_file, LINK);
                line
            }
            _ => format!(
                "python3 -I -S -c 'import os; os.truncate(\"{}\",{})'",
                any_file?.display(),
                [0, 3, 64, 5000][op.n as usize % 4]
            ),
        })
    }

    fn agent(&mut self, ops: &[Op]) {
        let before = tree(&self.p);
        let mut there = before
            .iter()
            .map(|(name, entry)| {
                let kind = match entry {
                    Entry::Folder => 0,
                    Entry::File(_) => 1,
                    Entry::Link(_) => 2,
                };
                (name.clone(), kind)
            })
            .collect();
        let lines: Vec<String> = ops
            .iter()
            .filter_map(|op| self.line(*op, &mut there))
            .collect();
        if lines.is_empty() {
            return;
        }
        let script = lines.join("\n");
        let mut c = self.s.exec(&["--session", "random", "-c", &script]);
        c.current_dir(&self.p);
        let o = run(c);
        let id = last_id(&self.s);
        let code = o.status.code();
        self.log
            .push(format!("command {id}, exit {code:?}:\n{script}"));
        assert!(matches!(code, Some(0 | 1 | 77)), "{}", self.said(&o));
        let after = tree(&self.p);
        self.commands.push(Ran {
            id,
            script,
            before,
            after,
            undone: false,
            held: code == Some(77),
        });
    }

    /// `alone`: only agent commands and releases.
    fn release(&mut self, pick: u8, alone: bool) {
        let held: Vec<usize> = (0..self.commands.len())
            .filter(|&at| self.commands[at].held && !self.commands[at].undone)
            .collect();
        if held.is_empty() {
            return;
        }
        let at = held[pick as usize % held.len()];
        let id = self.commands[at].id;
        let before = tree(&self.p);
        let mut c = self.s.saqta(&["release", &id.to_string()]);
        c.current_dir(&self.p);
        let o = run(c);
        let after = tree(&self.p);
        if !o.status.success() {
            self.log.push(format!("release {id}: refused"));
            assert!(
                !alone || at + 1 < self.commands.len(),
                "refused with nobody else at work: {}",
                self.said(&o)
            );
            assert!(
                before == after,
                "a refusal changed something: {}",
                self.said(&o)
            );
            return;
        }
        let released = last_id(&self.s);
        self.log
            .push(format!("release {id}, as command {released}: done"));
        self.commands[at].held = false;
        self.commands.push(Ran {
            id: released,
            script: format!("saqta release {id}"),
            before,
            after,
            undone: false,
            held: false,
        });
    }

    /// Later than what the last command left: file times have a coarse clock.
    fn person(&mut self, op: Op) {
        std::thread::sleep(Duration::from_millis(12));
        let before = tree(&self.p);
        let of = |folder: bool| -> Vec<PathBuf> {
            let kind = before.iter().filter(|(_, entry)| match entry {
                Entry::Folder => folder,
                Entry::File(_) => !folder,
                Entry::Link(_) => false,
            });
            kind.map(|(name, _)| self.p.join(name)).collect()
        };
        let pick = |from: Vec<PathBuf>, n: u8| -> Option<PathBuf> {
            (!from.is_empty()).then(|| from[n as usize % from.len()].clone())
        };
        let (file, folder) = (pick(of(false), op.a), pick(of(true), op.a));
        let place = folder.clone().unwrap_or_else(|| self.p.clone());
        let text = format!("mine {}\n", self.text());
        let unique = format!("mine{}", self.texts);
        let what = match (op.kind, file, folder) {
            (0 | 1, ..) => {
                let name = if op.n.is_multiple_of(3) {
                    FILES[op.b as usize % 4]
                } else {
                    &unique
                };
                let path = place.join(name);
                if fs::symlink_metadata(&path).is_ok() {
                    return;
                }
                fs::write(&path, &text).unwrap();
                format!("adds {}", path.display())
            }
            (2, Some(file), _) => {
                use std::io::Write;
                let mut open = fs::OpenOptions::new().append(true).open(&file).unwrap();
                open.write_all(text.as_bytes()).unwrap();
                format!("appends to {}", file.display())
            }
            (3, Some(file), _) => {
                let new = self.p.with_file_name("new");
                fs::write(&new, &text).unwrap();
                fs::rename(new, &file).unwrap();
                format!("replaces {}", file.display())
            }
            (4, ..) => {
                let path = place.join(&unique);
                fs::create_dir(&path).unwrap();
                if op.n.is_multiple_of(2) {
                    fs::write(path.join("f"), &text).unwrap();
                }
                format!("makes {}", path.display())
            }
            (5, Some(file), _) => {
                fs::remove_file(&file).unwrap();
                format!("deletes {}", file.display())
            }
            (6, _, Some(folder)) => {
                let away = self.p.join(&unique);
                fs::rename(&folder, &away).unwrap();
                if op.n.is_multiple_of(2) {
                    fs::create_dir(&folder).unwrap();
                    fs::write(folder.join(&unique), &text).unwrap();
                }
                format!(
                    "moves {} to {}, again: {}",
                    folder.display(),
                    away.display(),
                    op.n.is_multiple_of(2)
                )
            }
            _ => return,
        };
        let after = contents(&tree(&self.p));
        let gone = contents(&before);
        self.destroyed.extend(gone.difference(&after).cloned());
        self.log.push(format!("the person {what}"));
    }

    fn said(&self, o: &Output) -> String {
        format!(
            "{}\nstatus {:?}\nstdout: {}\nstderr: {}\nproject: {:#?}",
            self.log.join("\n"),
            o.status.code(),
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr),
            tree(&self.p)
        )
    }

    /// `alone`: only agent commands, undone newest first.
    fn undo(&mut self, how: Undo, alone: bool) -> Reached {
        let open: Vec<usize> = (0..self.commands.len())
            .rev()
            .filter(|&at| !self.commands[at].undone)
            .collect();
        let at = open[how.pick.unwrap_or(0) as usize % open.len()];
        let id = self.commands[at].id.to_string();
        let before = tree(&self.p);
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
        let after = tree(&self.p);
        if !done {
            assert!(
                !alone,
                "refused with nobody else at work: {}",
                self.said(&o)
            );
            assert!(!killed, "the resume refused: {}", self.said(&o));
            assert!(
                before == after,
                "a refusal changed something: {}",
                self.said(&o)
            );
            return Reached::Refused;
        }
        let command = &self.commands[at];
        let (had, has) = (contents(&before), contents(&after));
        if !how.force {
            let at_end = contents(&command.after);
            for text in had.difference(&at_end) {
                assert!(
                    has.contains(text),
                    "(a) undo {id} took newer work away: {text:?}: {}\n{:#?} before",
                    self.said(&o),
                    before
                );
            }
            let newest = self.commands[at + 1..].iter().all(|later| later.undone);
            for text in contents(&command.before).difference(&at_end) {
                assert!(
                    !newest || has.contains(text) || self.destroyed.contains(text),
                    "(c) undo {id} didn't bring back {text:?}: {}",
                    self.said(&o)
                );
            }
        }
        if alone {
            assert!(
                after == command.before,
                "(b) not the tree from before command {id}:\n{}\n{:#?} expected: {}",
                command.script,
                command.before,
                self.said(&o)
            );
        }
        self.commands[at].undone = true;
        if how.force {
            Reached::Forced
        } else {
            Reached::Undone
        }
    }
}

enum Reached {
    Undone,
    Forced,
    Refused,
}

fn check(steps: &[Step], undos: &[Undo], alone: bool) -> [usize; 6] {
    let mut session = Session::new();
    let mut reached = [0; 6];
    let mut undo = |session: &mut Session, mut how: Undo| {
        if session.commands.iter().all(|command| command.undone) {
            return;
        }
        if alone {
            (how.pick, how.force) = (None, false);
        }
        reached[match session.undo(how, alone) {
            Reached::Undone => 1,
            Reached::Forced => 2,
            Reached::Refused => 3,
        }] += 1;
    };
    for step in steps {
        match step {
            Step::Agent(ops) => session.agent(ops),
            Step::Person(op) if !alone => session.person(*op),
            Step::Person(_) => {}
            Step::Release(pick) => session.release(*pick, alone),
            Step::Undo(how) => undo(&mut session, *how),
        }
    }
    let every = if alone { session.commands.len() } else { 0 };
    for how in undos.iter().cycle().take(undos.len().max(every)) {
        undo(&mut session, *how);
    }
    let lines = |with: &str| {
        let lines = session.log.iter();
        lines.filter(|line| line.contains(with)).count()
    };
    reached[4] = lines("exit Some(77)");
    reached[5] = lines(", as command ");
    reached[0] = session.commands.len() - reached[5];
    reached
}

static REACHED: [AtomicUsize; 7] = [const { AtomicUsize::new(0) }; 7];

proptest! {
    #![proptest_config(config())]
    #[test]
    fn undo_never_takes_newer_work_away(
        steps in proptest::collection::vec(step(), 1..=7),
        undos in proptest::collection::vec(undo_step(), 1..=6),
        alone in prop::bool::weighted(0.3),
    ) {
        let reached = check(&steps, &undos, alone);
        let mut total = [0; 7];
        for (at, count) in std::iter::once(1).chain(reached).enumerate() {
            total[at] = REACHED[at].fetch_add(count, Relaxed) + count;
        }
        if total[0].is_multiple_of(50) || total[0] == config().cases as usize {
            eprintln!(
                "newer work: {} sessions, {} agent commands, {} held, {} released; {} plain undos, {} with --force, {} refused",
                total[0], total[1], total[5], total[6], total[2], total[3], total[4]
            );
        }
    }
}

// ----------------------------------------- sessions that seeds found

fn agent(ops: &[(u8, u8, u8, u8)]) -> Step {
    let op = |&(kind, a, b, n)| Op { kind, a, b, n };
    Step::Agent(ops.iter().map(op).collect())
}

fn newest(force: bool) -> Undo {
    Undo {
        pick: None,
        force,
        kill: None,
    }
}

/// Seed 20261225162502: the last undo emptied a file that an earlier one had
/// brought back, and did not name it.
#[test]
fn another_name_of_a_file_holds_an_older_version() {
    let person = Op {
        kind: 5,
        a: 24,
        b: 0,
        n: 0,
    };
    let steps = [
        Step::Person(person),
        agent(&[(8, 135, 3, 0), (13, 71, 0, 0)]),
        agent(&[(13, 55, 0, 0)]),
        agent(&[(6, 94, 0, 32)]),
        agent(&[(0, 0, 0, 0)]),
    ];
    let second = Undo {
        pick: Some(2),
        ..newest(true)
    };
    check(
        &steps,
        &[newest(false), second, newest(true), newest(false)],
        false,
    );
}

/// Seed 301: a hold took a folder away with what the command had made in it.
#[test]
fn a_hold_takes_a_new_folder_away() {
    for last in [(5, 72, 0, 0), (6, 72, 0, 0)] {
        let steps = [
            agent(&[(5, 136, 0, 0)]),
            agent(&[(10, 0, 56, 0), (8, 6, 65, 0), last]),
        ];
        check(&steps, &[newest(false)], true);
    }
}

/// Seeds 11 and 12 of the sessions with releases: the undo of a release made
/// folders again that an earlier command had moved.
#[test]
fn a_release_makes_a_moved_folder_again() {
    for steps in [
        vec![
            agent(&[(8, 45, 86, 4)]),
            agent(&[(5, 0, 0, 0), (0, 0, 0, 0)]),
            Step::Release(0),
        ],
        vec![
            agent(&[(4, 76, 0, 0)]),
            agent(&[(8, 136, 148, 0)]),
            agent(&[(7, 38, 105, 94), (8, 235, 20, 1)]),
            Step::Release(0),
        ],
    ] {
        check(&steps, &[newest(false)], true);
    }
}
