//! Random commands that a rule holds, on a small tree (decisions 0048 and
//! 0069). A hold never takes a file away that the command itself had kept,
//! and a plain undo afterwards gives the exact old tree. A release gives what
//! the command leaves without Saqta, and its undo gives the hold back.
mod common;
use common::*;
use proptest::{
    prelude::*,
    test_runner::{Config, FileFailurePersistence, RngSeed},
};
use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsStr,
    fs,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::{Path, PathBuf},
    process::Output,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
    time::Duration,
};

/// Ordinary runs replay this seed, as in tests/harness.rs (decision 0049).
const DEFAULT_SEED: u64 = 4075318826640917352;

fn config() -> Config {
    let base = Config::default();
    Config {
        cases: std::env::var("SAQTA_HELD_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(32),
        failure_persistence: Some(Box::new(FileFailurePersistence::Direct(
            "tests/held_commands.proptest-regressions",
        ))),
        rng_seed: match base.rng_seed {
            RngSeed::Random => RngSeed::Fixed(DEFAULT_SEED),
            seed => seed,
        },
        ..base
    }
}

/// The folder that comes and goes. Two are below one that can be renamed.
const TARGETS: [&str; 6] = ["u", "u/s", "v/s", "k", "b/s", "w"];
const FOLDERS: [&str; 5] = ["a", "b", "k", "d", "b/s"];
const PROTECTED: [&str; 5] = ["a", "a/.env", "k/.env", "k", ".env"];
/// Every file from before, each with its own content.
const FILES: [&str; 12] = [
    "notes", "f", "k/n", "d/one", "b/f", "b/s/f", "b/s/k", "a/f", "g", ".env", "a/.env", "k/.env",
];
/// Names for what a random step makes.
const NEW: [&str; 6] = ["x", "u", "w", "d/x", "u/x", "v"];

/// One step. `a` and `b` choose among the names.
#[derive(Clone, Copy, Debug)]
struct Op {
    kind: u8,
    a: u8,
    b: u8,
}

fn op() -> impl Strategy<Value = Op> {
    (any::<u8>(), any::<u8>(), any::<u8>()).prop_map(|(kind, a, b)| Op { kind, a, b })
}

fn pick(names: &[&'static str], at: u8) -> &'static str {
    names[at as usize % names.len()]
}

/// One command: a folder is made, gets something protected, goes away, is
/// made again and filled, and perhaps goes once more.
#[derive(Clone, Debug)]
struct Script {
    target: u8,
    make: Op,
    protect: Op,
    remove: Op,
    again: Op,
    fill: Vec<Op>,
    last: Option<Op>,
    /// Random steps, each before the part with this number.
    between: Vec<(u8, Op)>,
}

fn script() -> impl Strategy<Value = Script> {
    (
        any::<u8>(),
        (op(), op(), op(), op()),
        proptest::collection::vec(op(), 0..=3),
        proptest::option::weighted(0.3, op()),
        proptest::collection::vec((0..6_u8, op()), 0..=2),
    )
        .prop_map(
            |(target, (make, protect, remove, again), fill, last, between)| Script {
                target,
                make,
                protect,
                remove,
                again,
                fill,
                last,
                between,
            },
        )
}

/// One command that links a protected file, then changes it through one of
/// its names, and moves, deletes or replaces others.
#[derive(Clone, Debug)]
struct Links {
    file: u8,
    link: Op,
    second: Option<Op>,
    write: Op,
    then: Vec<Op>,
    between: Vec<(u8, Op)>,
}

fn links() -> impl Strategy<Value = Links> {
    (
        any::<u8>(),
        op(),
        proptest::option::weighted(0.4, op()),
        op(),
        proptest::collection::vec(op(), 0..=3),
        proptest::collection::vec((0..5_u8, op()), 0..=2),
    )
        .prop_map(|(file, link, second, write, then, between)| Links {
            file,
            link,
            second,
            write,
            then,
            between,
        })
}

const SECRETS: [&str; 3] = ["a/.env", "k/.env", ".env"];
const LINKS: [&str; 6] = ["u", "0", "b/l", "d/x", "a/l", "k/l"];

impl Links {
    fn text(&self) -> String {
        let file = pick(&SECRETS, self.file);
        let mut names = vec![file.to_owned()];
        let mut parts = vec![Vec::new()];
        for op in std::iter::once(&self.link).chain(&self.second) {
            let from = names[op.a as usize % names.len()].clone();
            let to = pick(&LINKS, op.b).to_owned();
            let ln = ["ln", "cp -l"][op.kind as usize % 2];
            parts.push(vec![format!("{ln} {from} {to}")]);
            names.push(to);
        }
        parts.push(vec![write(&names, self.write)]);
        let then = self.then.iter().map(|op| change(&mut names, *op));
        parts.push(then.collect());
        woven(parts, &self.between)
    }
}

fn write(names: &[String], op: Op) -> String {
    let name = &names[op.a as usize % names.len()];
    match op.kind % 4 {
        0 => format!("echo more >> {name}"),
        1 => format!("true > {name}"),
        2 => format!("cp {} {name}", pick(&FILES, op.b)),
        _ => format!("echo new > {name}"),
    }
}

/// Something that happens to one of the names, or to the folder of one.
fn change(names: &mut [String], op: Op) -> String {
    let at = op.a as usize % names.len();
    let name = names[at].clone();
    let folder = name.split_once('/').map_or("a", |(folder, _)| folder);
    match op.kind % 8 {
        0 => write(names, op),
        1 => {
            names[at] = format!("m{}", op.b % 3);
            format!("mv {name} {}", names[at])
        }
        2 => format!("echo other > t; mv t {name}"),
        3 => format!("rm -f {name}; cp {} {name}", pick(&FILES, op.b)),
        4 => format!("rm -rf {folder}"),
        5 => format!("mv -T {folder} {folder}2"),
        _ => format!("rm -f {name}"),
    }
}

/// The lines of all parts, with the random steps before theirs.
fn woven(parts: Vec<Vec<String>>, between: &[(u8, Op)]) -> String {
    let mut lines = Vec::new();
    for (at, part) in parts.into_iter().enumerate() {
        let between = between.iter().filter(|(before, _)| *before == at as u8);
        lines.extend(between.map(|(_, op)| random(*op)));
        lines.extend(part);
    }
    lines.join("\n")
}

fn command() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => script().prop_map(|script| script.text()),
        2 => links().prop_map(|links| links.text()),
    ]
}

impl Script {
    fn text(&self) -> String {
        let target = pick(&TARGETS, self.target);
        let parts = [
            vec![make(target, self.make, true)],
            vec![format!("mv {} {target}/", pick(&PROTECTED, self.protect.a))],
            vec![remove(target, self.remove)],
            vec![make(target, self.again, false)],
            self.fill.iter().map(|op| fill(target, *op)).collect(),
            self.last.iter().map(|op| last(target, *op)).collect(),
        ];
        woven(parts.into(), &self.between)
    }
}

/// What `cp` leaves of a folder that it copies into itself depends on the
/// order in which it reads it, so two runs can differ.
fn inside(name: &str, folder: &str) -> bool {
    Path::new(name).starts_with(folder)
}

/// Make `target`. `above`: perhaps by renaming a folder above it.
fn make(target: &str, op: Op, above: bool) -> String {
    let from = pick(&FOLDERS, op.a);
    match (op.kind % 4, target.split_once('/')) {
        (0, Some((top, _))) if above => format!("mv -T b {top}"),
        (1, _) if !inside(target, from) => format!("cp -rT {from} {target}"),
        (2, _) => format!("mv -T {from} {target}"),
        _ => format!("mkdir -p {target}"),
    }
}

fn remove(target: &str, op: Op) -> String {
    match op.kind % 4 {
        0 => format!("mv -T {target} gone; rm -rf gone"),
        _ => format!("rm -rf {target}"),
    }
}

fn fill(target: &str, op: Op) -> String {
    let file = pick(&FILES, op.a);
    let name = ["f", "n", ".env"][op.b as usize % 3];
    match op.kind % 8 {
        0 => format!("mv {file} {target}/"),
        1 => format!("mv {} {target}/", pick(&FOLDERS, op.a)),
        2 => format!("echo new > {target}/{name}"),
        3 => format!("cp {file} {target}/{name}"),
        4 => format!("mkdir -p {target}/m; mv {file} {target}/m/"),
        5 => format!("ln {file} x{name}; rm -f {file}; ln x{name} {target}/l; rm -f x{name}"),
        _ => format!("ln {file} {target}/l{name} && rm -f {file}"),
    }
}

fn last(target: &str, op: Op) -> String {
    match op.kind % 4 {
        0 => format!("mv -T {target} {}", pick(&NEW, op.a)),
        1 => format!("mv {target}/* d/"),
        2 => format!("rm -rf {target}"),
        _ => format!("mv -T {target} gone; mkdir -p {target}"),
    }
}

fn random(op: Op) -> String {
    let (file, folder) = (pick(&FILES, op.a), pick(&FOLDERS, op.a));
    let new = pick(&NEW, op.b);
    match op.kind % 9 {
        0 => format!("mkdir -p {new}"),
        1 => format!("mv -T {folder} {new}"),
        2 => format!("mv {file} {new}"),
        3 if !inside(new, folder) => format!("cp -r {folder} {new}"),
        4 => format!("ln {file} {new}"),
        5 => format!("rm -rf {folder}"),
        6 => format!("rm -f {file}"),
        7 => format!("echo more >> {file}"),
        _ => format!("echo new > {new}"),
    }
}

/// Each name with its kind, its bits and its content, without those of git.
/// The times of two runs differ.
fn tree(root: &Path) -> BTreeMap<PathBuf, (u32, Option<Vec<u8>>)> {
    let mut found = BTreeMap::new();
    let mut open = vec![root.to_owned()];
    while let Some(folder) = open.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path == root.join(".git") {
                continue;
            }
            let kind = fs::symlink_metadata(&path).unwrap();
            let content = (!kind.is_dir()).then(|| fs::read(&path).unwrap());
            let name = path.strip_prefix(root).unwrap().to_owned();
            found.insert(name, (kind.permissions().mode(), content));
            if kind.is_dir() {
                open.push(path);
            }
        }
    }
    found
}

/// The content of each file. An empty one holds nothing that can be lost.
fn contents(root: &Path) -> HashSet<Vec<u8>> {
    let files = tree(root).into_values().filter_map(|(_, content)| content);
    files.filter(|content| !content.is_empty()).collect()
}

/// The names at which two trees differ.
fn different<K: Ord + Clone, V: PartialEq>(a: &BTreeMap<K, V>, b: &BTreeMap<K, V>) -> Vec<K> {
    let names = a.keys().chain(b.keys());
    let mut names: Vec<K> = names.filter(|k| a.get(k) != b.get(k)).cloned().collect();
    names.sort();
    names.dedup();
    names
}

/// `different` for the names of `tree_hash`.
fn changed(a: &BTreeMap<Vec<u8>, u64>, b: &BTreeMap<Vec<u8>, u64>) -> Vec<PathBuf> {
    let names = different(a, b).into_iter();
    names.map(|n| OsStr::from_bytes(&n).into()).collect()
}

/// Whether the command was held, how many files it had kept, and whether the
/// hold was released.
fn check(script: &str, release: bool) -> Option<(usize, bool)> {
    let (mut s, p) = capture_fixture("held-commands");
    s.env.remove(OsStr::new("SAQTA_RULES"));
    let config = PathBuf::from(&s.env[OsStr::new("HOME")]).join(".config/saqta");
    fs::create_dir_all(&config).unwrap();
    let setting = "release_without_terminal = true\n";
    fs::write(config.join("config.toml"), setting).unwrap();
    let p = fs::canonicalize(p).unwrap();
    for file in FILES {
        let path = p.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("in {file}\n")).unwrap();
    }
    let sh = |folder: &Path, script: &str| -> Output {
        let mut c = s.command("sh");
        c.args(["-c", script]).current_dir(folder);
        run(c)
    };
    // `notes` and `k/n` are in no commit.
    let bare = p.with_file_name("bare");
    assert_success(&sh(
        &p,
        "set -e; echo .env > .gitignore; git init -q .; git add -A; git rm -q --cached notes k/n
         git -c user.name=n -c user.email=n@example.invalid -c commit.gpgsign=false commit -qm one
         cp -a . ../bare",
    ));
    let old = contents(&p);
    let before = tree_hash(&p);
    std::thread::sleep(Duration::from_millis(25));
    let quiet = format!("exec 2>/dev/null\n{script}\n:");
    sh(&bare, &quiet);
    let mut c = s.exec(&["--session", "random", "-c", &quiet]);
    c.current_dir(&p);
    let held = run(c);
    let said = |o: &Output| {
        format!(
            "\n{script}\nexit {:?}\n{}\nthen: {}\nproject: {}",
            held.status.code(),
            String::from_utf8_lossy(&held.stderr),
            String::from_utf8_lossy(&o.stderr),
            p.display()
        )
    };
    match held.status.code() {
        Some(0) => return None,
        code => assert_eq!(code, Some(77), "{}", said(&held)),
    }
    let mut kept = contents(&bare);
    kept.retain(|content| old.contains(content));
    let there = contents(&p);
    let lost: Vec<_> = kept
        .iter()
        .filter(|content| !there.contains(*content))
        .map(|content| String::from_utf8_lossy(content))
        .collect();
    assert!(
        lost.is_empty(),
        "(a) the hold took a file away: {lost:?}{}",
        said(&held)
    );
    let saqta = |args: &[&str]| {
        let mut c = s.saqta(args);
        c.current_dir(&p);
        run(c)
    };
    let undo = |what: &str, id: &str, want: &BTreeMap<Vec<u8>, u64>| {
        let undone = saqta(&["undo", id]);
        let ok = undone.status.success();
        assert!(ok, "{what} the undo refused: {}", said(&undone));
        let other = changed(want, &tree_hash(&p));
        let as_it_was = other.is_empty();
        assert!(
            as_it_was,
            "{what} not the tree from before: {other:?}{}",
            said(&undone)
        );
    };
    if release {
        let after_hold = tree_hash(&p);
        let released = saqta(&["release", "1"]);
        let ok = released.status.success();
        assert!(ok, "(c) the release refused: {}", said(&released));
        let other = different(&tree(&bare), &tree(&p));
        let exact = other.is_empty();
        assert!(
            exact,
            "(c) not what the command left: {other:?}{}",
            said(&released)
        );
        undo("(c) after the release,", "2", &after_hold);
    }
    undo("(b)", "1", &before);
    Some((kept.len(), release))
}

static REACHED: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];

proptest! {
    #![proptest_config(config())]
    #[test]
    fn a_hold_takes_no_file_away(
        script in command(),
        release in proptest::bool::weighted(0.4),
    ) {
        let held = check(&script, release);
        let (files, released) = held.unwrap_or_default();
        let mut total = [0; 4];
        let reached = [1, held.is_some() as usize, files, released as usize];
        for (at, count) in reached.into_iter().enumerate() {
            total[at] = REACHED[at].fetch_add(count, Relaxed) + count;
        }
        if total[0].is_multiple_of(50) || total[0] == config().cases as usize {
            eprintln!(
                "held commands: {} commands, {} held; {} files that they had kept; {} released, {} undos",
                total[0], total[1], total[2], total[3], total[1] + total[3]
            );
        }
    }
}
