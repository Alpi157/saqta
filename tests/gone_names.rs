//! What a command made and what someone removed since is no newer work
//! (decision 0074). Plain undo goes on, and takes nothing else away.
mod common;
use common::*;
use std::{collections::BTreeMap, ffi::OsStr, fs, path::PathBuf, process::Output, time::Duration};

const REFUSAL: &str = "refusing to overwrite newer work:";
const SEED: &str = "echo a > a.py; echo b > b.py; echo c > c.txt; mkdir old; echo o > old/o";

struct Project {
    s: Sandbox,
    p: PathBuf,
}
type Tree = BTreeMap<Vec<u8>, u64>;

fn text(o: &Output) -> String {
    format!(
        "status {:?}\nstdout: {}\nstderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

impl Project {
    fn new(name: &str) -> Self {
        let (mut s, p) = capture_fixture(&format!("gone-{name}"));
        s.env.insert("SAQTA_RULES".into(), "off".into());
        let t = Self { s, p };
        t.person(SEED);
        t
    }

    fn home(&self) -> PathBuf {
        PathBuf::from(&self.s.env[OsStr::new("SAQTA_HOME")])
    }

    fn person(&self, script: &str) {
        std::thread::sleep(Duration::from_millis(30));
        let mut c = self.s.command("sh");
        c.args(["-ec", script]).current_dir(&self.p);
        let o = run(c);
        assert!(o.status.success(), "{script}: {}", text(&o));
        std::thread::sleep(Duration::from_millis(30));
    }

    fn exec(&self, script: &str) -> Output {
        let mut c = self
            .s
            .exec(&["--session", "gone", "--", "sh", "-ec", script]);
        c.current_dir(&self.p);
        run(c)
    }

    fn agent(&self, script: &str) {
        let o = self.exec(script);
        assert!(o.status.success(), "{script}: {}", text(&o));
    }

    fn undo(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut c = self.s.saqta(&["undo"]);
        c.args(args).current_dir(&self.p).envs(env.iter().copied());
        run(c)
    }

    /// Everything, but not the times of folders.
    fn tree(&self) -> Tree {
        tree_hash(&self.p)
    }
}

#[track_caller]
fn same(before: &Tree, after: &Tree, what: &str) {
    let names = before.keys().chain(after.keys());
    let different: Vec<_> = names
        .filter(|name| before.get(*name) != after.get(*name))
        .map(|name| String::from_utf8_lossy(name))
        .collect();
    assert!(different.is_empty(), "{what}: {different:?}");
}

/// Plain undo goes on, also after a kill at each step, and gives the exact old
/// tree. `counts` are the lines of the summary.
fn goes_on(agent: &str, person: &str, counts: &[&str]) {
    let start = || {
        let t = Project::new("on");
        let old = t.tree();
        t.agent(agent);
        t.person(person);
        (t, old)
    };
    let what = format!("{agent} | {person}");
    let (t, old) = start();
    let before = t.tree();
    let o = t.undo(&["1", "--dry-run"], &[]);
    let said = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(!said.contains(REFUSAL), "{what}: {said}");
    same(&before, &t.tree(), &what);
    let o = t.undo(&["1"], &[]);
    assert!(o.status.success(), "{what}: {}", text(&o));
    same(&old, &t.tree(), &what);
    let said = String::from_utf8_lossy(&o.stdout).into_owned();
    let found: Vec<&str> = said
        .lines()
        .filter(|line| {
            ["restored ", "removed ", "recreated ", "reversed ", "left "]
                .iter()
                .any(|start| line.starts_with(start))
        })
        .collect();
    assert_eq!(found, counts, "{what}: {said}");
    for step in 1.. {
        let (t, old) = start();
        let o = t.undo(&["1"], &[("SAQTA_TEST_ABORT_AFTER", &step.to_string())]);
        if o.status.success() {
            break;
        }
        assert_eq!(o.status.code(), Some(86), "{what}: {}", text(&o));
        let o = t.undo(&["1", "--resume"], &[]);
        assert!(o.status.success(), "{what}, step {step}: {}", text(&o));
        same(&old, &t.tree(), &format!("{what}, step {step}"));
    }
}

/// Plain undo refuses over these names, and changes nothing.
fn refuses(agent: &str, person: &str, names: &[&str]) {
    let t = Project::new("refuses");
    t.agent(agent);
    t.person(person);
    let before = t.tree();
    let o = t.undo(&["1"], &[]);
    let what = format!("{agent} | {person}: {}", text(&o));
    assert_eq!(o.status.code(), Some(125), "{what}");
    same(&before, &t.tree(), &what);
    let said = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(said.contains(REFUSAL), "{what}");
    let found: Vec<String> = said
        .lines()
        .skip(1)
        .take_while(|line| !line.starts_with("Run "))
        .map(|line| {
            let path = PathBuf::from(line);
            let project = fs::canonicalize(&t.p).unwrap();
            path.strip_prefix(project).unwrap().display().to_string()
        })
        .collect();
    assert_eq!(found, names, "{what}");
}

#[test]
fn a_new_file_that_the_person_removed() {
    let one = "restored modified files: 1";
    goes_on(
        "echo junk > junk.txt; echo x >> a.py",
        "rm junk.txt",
        &[one],
    );
    // Written in several steps, by several programs.
    goes_on(
        "echo 1 > j; echo 2 >> j; sed -i s/1/3/ j; echo 4 > j; echo x >> a.py",
        "rm j",
        &[one],
    );
    goes_on("echo 1 > t; mv t j; echo x >> a.py", "rm j", &[one]);
    goes_on(
        "echo 1 > j; echo 2 > t; mv t j; echo x >> a.py",
        "rm j",
        &[one],
    );
    goes_on(
        "ln -s a.py l; mkfifo f; ln a.py h; echo x > c.txt",
        "rm l f h",
        &[one],
    );
    // Over an older name, and on to a free one. The old file comes back.
    goes_on(
        "echo 1 > t; mv t a.py; mv a.py z",
        "rm z",
        &["restored deleted files: 1"],
    );
    goes_on(
        "echo 1 > t; mv t z; mv b.py t; mv c.txt b.py",
        "rm z",
        &["reversed renames: 2"],
    );
    // A second name of an old file, whose own name is kept.
    goes_on(
        "ln b.py l; mv l new; rm b.py",
        "rm new",
        &["restored deleted files: 1"],
    );
    // A new file is at the name again.
    refuses("echo 1 > j; echo x >> a.py", "rm j; echo mine > j", &["j"]);
}

#[test]
fn a_file_that_moved_in_between_is_not_touched() {
    let t = Project::new("renamed");
    t.agent("echo junk > junk.txt; echo x >> a.py");
    t.person("mv junk.txt mine.txt");
    let o = t.undo(&["1"], &[]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(fs::read_to_string(t.p.join("mine.txt")).unwrap(), "junk\n");
    assert_eq!(fs::read_to_string(t.p.join("a.py")).unwrap(), "a\n");
}

#[test]
fn a_new_folder_that_the_person_removed() {
    let one = "restored modified files: 1";
    let made = "mkdir -p out/sub; echo j > out/j; echo k > out/sub/k; echo x >> a.py";
    goes_on(made, "rm -r out", &[one]);
    goes_on(made, "rm -r out/sub", &[one, "removed created paths: 2"]);
    goes_on(&format!("{made}; mv out o2"), "rm -r o2", &[one]);
    // In a folder from before.
    goes_on("echo 1 > old/new; echo x >> a.py", "rm old/new", &[one]);
}

#[test]
fn something_missing_in_a_new_folder() {
    let two = "mkdir out; echo j > out/j; echo k > out/k";
    goes_on(two, "rm out/j", &["removed created paths: 2"]);
    goes_on(two, "rm out/j out/k", &["removed created paths: 1"]);
    let deep = "mkdir -p out/a; echo j > out/a/j; echo k > out/k; mv out o2";
    goes_on(
        deep,
        "rm o2/a/j",
        &["removed created paths: 3", "reversed renames: 1"],
    );
    refuses(two, "rm out/j; echo mine > out/mine", &["out/mine"]);
    refuses(two, "rm out/j; echo mine >> out/k", &["out/k"]);
    refuses(two, "rm out/j; mkdir out/j", &["out", "out/j"]);
    refuses(two, "rm out/j; mv b.py out/", &["out/b.py"]);
    refuses(
        "mkdir -p out/a; echo j > out/j; echo k > out/a/k",
        "rm out/j; echo mine > out/a/mine",
        &["out/a", "out/a/mine"],
    );
}

/// Something from before is gone from where the command moved it.
#[test]
fn what_was_there_before_is_still_a_conflict() {
    refuses("mv b.py d.py", "rm d.py", &["d.py"]);
    refuses("mkdir out; mv b.py out/", "rm -r out", &["out/b.py"]);
    refuses("mkdir out; mv b.py out/", "mv out w", &["out/b.py"]);
    refuses("mkdir out; mv old out/", "rm -r out", &["out/old"]);
    refuses(
        "mkdir out; mv b.py out/; echo j > out/j",
        "rm out/b.py",
        &["out", "out/b.py"],
    );
    // The name existed before.
    refuses("echo new > t; mv t a.py", "rm a.py", &["a.py"]);
    refuses("rm a.py; echo new > a.py", "rm a.py", &["a.py"]);
    refuses(
        "rm -r old; mkdir old; echo 1 > old/o",
        "rm old/o",
        &["old", "old/o"],
    );
    refuses(
        "mv old o2; rm o2/o; echo 1 > o2/o",
        "rm o2/o",
        &["o2", "o2/o"],
    );
    refuses("echo x >> a.py", "rm a.py", &["a.py"]);
    refuses("mv b.py t; mv t new", "rm new", &["new"]);
    refuses(
        "rm -r old; mkdir n; echo 1 > n/o; mv n old",
        "rm old/o",
        &["old", "old/o"],
    );
}

/// Something that is still there came through a folder that is gone. The undo
/// takes it back the same way.
#[test]
fn what_came_through_a_folder_that_is_gone() {
    goes_on(
        "mkdir out; echo 1 > out/t; mv out/t new; echo x >> a.py",
        "rm -r out",
        &[
            "restored modified files: 1",
            "removed created paths: 1",
            "reversed renames: 1",
        ],
    );
    goes_on(
        "mkdir -p out/sub; mv b.py out/sub/b; mv out/sub/b b2.py",
        "rm -r out",
        &["reversed renames: 2"],
    );
    goes_on(
        "mkdir out; mv b.py out/b; mv out o2; mv o2/b b2.py",
        "rm -r o2",
        &["reversed renames: 2"],
    );
}

/// A link to a file from before. What the command wrote through it has to go
/// back to that file, so its name still counts.
#[test]
fn a_link_that_the_command_wrote_through() {
    let t = Project::new("link");
    t.agent("ln a.py l; sed -i.bak s/a/z/ c.txt; printf z > l");
    t.person("rm l");
    let before = t.tree();
    let o = t.undo(&["1"], &[]);
    if o.status.success() {
        assert_eq!(fs::read_to_string(t.p.join("a.py")).unwrap(), "a\n");
    } else {
        same(&before, &t.tree(), "a refusal");
    }
}

/// `--force` leaves out the same things, and nothing that was moved.
#[test]
fn with_force() {
    let t = Project::new("force");
    let old = t.tree();
    t.agent("mkdir out; echo j > out/j; mv b.py out/; echo x >> a.py; echo n > n");
    t.person("rm n out/j; echo mine >> a.py");
    let o = t.undo(&["1", "--force"], &[]);
    assert!(o.status.success(), "{}", text(&o));
    same(&old, &t.tree(), "--force");
}

/// Git's own work in the background removed its lock.
#[test]
fn a_lock_that_git_removed_after_a_hold() {
    let (mut s, p) = capture_fixture("gone-lock");
    s.env.remove(OsStr::new("SAQTA_RULES"));
    for name in ["GIT_AUTHOR", "GIT_COMMITTER"] {
        s.env.insert(format!("{name}_NAME").into(), "n".into());
        s.env
            .insert(format!("{name}_EMAIL").into(), "n@example.invalid".into());
    }
    let t = Project { s, p };
    t.person("git init -q .; echo c > a.py; git add -A; git commit -qm 1; echo s > .env");
    let old = fs::read(t.p.join("a.py")).unwrap();
    let o = t
        .exec("echo c >> a.py; rm .env; git commit -qam y; echo 1 > .git/objects/maintenance.lock");
    assert_eq!(o.status.code(), Some(77), "{}", text(&o));
    t.person("rm .git/objects/maintenance.lock");
    let o = t.undo(&["1"], &[]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(fs::read(t.p.join("a.py")).unwrap(), old);
    assert_eq!(fs::read_to_string(t.p.join(".env")).unwrap(), "s\n");
    assert!(!t.home().join("cmd/1/undo-in-progress").exists());
}
