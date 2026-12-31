//! An undo never brings back a file of git that names a deleted object
//! (decision 0075). Plain undo refuses, and `--force` leaves such a file.
mod common;
use common::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Output,
    time::Duration,
};

struct Project {
    s: Sandbox,
    p: PathBuf,
}

fn text(o: &Output) -> String {
    format!(
        "status {:?}\nstdout: {}\nstderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

const REFUSAL: &str = "git has deleted objects (git prune or git gc) that these files need";

impl Project {
    /// A repository with one commit, and what `before` does to it.
    fn new(name: &str, before: &str) -> Self {
        Self::with(name, "git init -q -b master .", before)
    }

    fn with(name: &str, init: &str, before: &str) -> Self {
        let (mut s, p) = capture_fixture(&format!("needs-{name}"));
        for (name, value) in [
            // No rule holds what the commands do to the repository.
            ("SAQTA_RULES", "off"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_EDITOR", "true"),
            ("GIT_AUTHOR_NAME", "n"),
            ("GIT_AUTHOR_EMAIL", "n@example.invalid"),
            ("GIT_COMMITTER_NAME", "n"),
            ("GIT_COMMITTER_EMAIL", "n@example.invalid"),
            // The names of the commits are always the same.
            ("GIT_AUTHOR_DATE", "1700000000 +0000"),
            ("GIT_COMMITTER_DATE", "1700000000 +0000"),
        ] {
            s.env.insert(name.into(), value.into());
        }
        let t = Self {
            s,
            p: fs::canonicalize(p).unwrap(),
        };
        t.person(&format!(
            "{init}\necho a > a.py; echo b > b.py; git add -A; git commit -qm base\n{before}"
        ));
        t
    }

    fn sh(&self, script: &str) -> Output {
        let mut c = self.s.command("sh");
        c.args(["-ec", script]).current_dir(&self.p);
        run(c)
    }

    /// The person works, without Saqta and clearly later.
    fn person(&self, script: &str) {
        std::thread::sleep(Duration::from_millis(30));
        let o = self.sh(script);
        assert!(o.status.success(), "{script}: {}", text(&o));
        std::thread::sleep(Duration::from_millis(30));
    }

    fn agent(&self, script: &str) {
        let mut c = self.s.exec(&["--", "sh", "-ec", script]);
        c.current_dir(&self.p);
        let o = run(c);
        assert!(o.status.success(), "{script}: {}", text(&o));
    }

    fn undo_with(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut c = self.s.saqta(&["undo"]);
        c.args(args).current_dir(&self.p).envs(env.iter().copied());
        run(c)
    }

    fn undo(&self, args: &[&str]) -> String {
        let o = self.undo_with(args, &[]);
        assert!(o.status.success(), "undo {args:?}: {}", text(&o));
        String::from_utf8(o.stdout).unwrap()
    }

    /// What `git fsck` says is wrong, and whether `git gc` and the lists of
    /// the stash and the reflog work in a copy of the repository.
    fn wrong(&self) -> BTreeSet<String> {
        let o = self.sh("git fsck --full --no-dangling 2>&1 || :
             rm -rf ../copy; cp -a . ../copy; cd ../copy
             git gc -q 2>&1 || echo 'gc fails'
             git stash list > ../list 2>&1 || cat ../list
             git log -g --all --oneline > ../list 2>&1 || cat ../list
             rm -rf ../copy");
        assert!(o.status.success(), "{}", text(&o));
        let lines = String::from_utf8(o.stdout).unwrap();
        lines.lines().map(str::to_owned).collect()
    }

    /// The files of git, by the names that the messages have.
    fn named(&self, files: &[&str]) -> Vec<String> {
        let folder = self.p.join(".git");
        files
            .iter()
            .map(|file| folder.join(file).display().to_string())
            .collect()
    }

    fn read(&self, file: &str) -> Option<Vec<u8>> {
        fs::read(self.p.join(".git").join(file)).ok()
    }
}

/// Plain undo and its dry run say why they can't bring `files` back, and
/// change nothing. `--force` leaves them, and undoes the rest.
fn loses(t: &Project, files: &[&str]) {
    let named = t.named(files);
    let before = tree_hash(&t.p);
    let wrong = t.wrong();
    for args in [&["1"][..], &["1", "--dry-run"]] {
        let o = t.undo_with(args, &[]);
        let dry = args.len() > 1;
        assert_eq!(
            o.status.code(),
            Some(if dry { 0 } else { 125 }),
            "{}",
            text(&o)
        );
        let said = String::from_utf8(if dry { o.stdout } else { o.stderr }).unwrap();
        assert!(said.contains(REFUSAL), "{said}");
        assert!(
            said.contains(&format!("\n{}\n", named.join(", "))),
            "{said}"
        );
        assert!(said.contains("saqta undo 1 --force"), "{said}");
        assert!(dry || said.lines().count() <= 5, "{said}");
        assert_tree(&before, &t.p);
    }
    let left = |said: &str, words: &str| {
        let line = format!(
            "{words} as they are now, because git has deleted objects that their old versions need: {}",
            named.join(", ")
        );
        assert!(said.lines().any(|found| found == line), "{said}");
    };
    left(&t.undo(&["1", "--dry-run", "--force"]), "would leave");
    assert_tree(&before, &t.p);
    let now: Vec<_> = files.iter().map(|file| t.read(file)).collect();
    left(&t.undo(&["1", "--force"]), "left");
    let after: Vec<_> = files.iter().map(|file| t.read(file)).collect();
    assert!(now == after, "a file changed: {files:?}");
    let new: Vec<_> = t.wrong().difference(&wrong).cloned().collect();
    assert!(new.is_empty(), "{new:#?}");
}

/// One of the reproduced cases.
fn case(name: &str, before: &str, agent: &str, person: &str, files: &[&str]) -> Project {
    let t = Project::new(name, before);
    t.agent(agent);
    t.person(person);
    loses(&t, files);
    t
}

const STASH: [&str; 2] = ["logs/refs/stash", "refs/stash"];
const TWO_STASHES: &str = "echo 1 > a.py; git stash -q; echo 2 > a.py; git stash -q";

#[test]
fn a_stash_that_the_command_popped() {
    let t = case(
        "pop",
        "echo mine > a.py; git stash -q",
        "git stash pop -q",
        "git prune",
        &STASH,
    );
    // The person's change is in the recovery folder now.
    assert_eq!(fs::read_to_string(t.p.join("a.py")).unwrap(), "a\n");
    let kept = PathBuf::from(&t.s.env[OsStr::new("SAQTA_HOME")]).join("q/main");
    let undo = fs::read_dir(kept)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("undo-1-")
        })
        .unwrap();
    let mine = |entry: fs::DirEntry| fs::read(entry.path()).is_ok_and(|bytes| bytes == b"mine\n");
    assert!(
        fs::read_dir(undo)
            .unwrap()
            .any(|entry| mine(entry.unwrap()))
    );
}

#[test]
fn a_stash_that_the_command_dropped() {
    case(
        "drop-0",
        TWO_STASHES,
        "git stash drop -q",
        "git prune",
        &STASH,
    );
    // Only the reflog names this one.
    case(
        "drop-1",
        TWO_STASHES,
        "git stash drop -q 'stash@{1}'",
        "git prune",
        &STASH[..1],
    );
}

#[test]
fn a_branch_or_a_tag_that_the_command_deleted() {
    let side =
        "git switch -qc side; echo 1 > s; git add s; git commit -qm side; git switch -q master";
    case(
        "branch",
        side,
        "git branch -qD side",
        "git reflog expire --expire=now --all; git prune",
        &["logs/refs/heads/side", "refs/heads/side"],
    );
    let tag = "git switch -q --detach; echo 1 > s; git add s; git commit -qm t; git tag t
               git switch -q master; git reflog expire --expire=now --all";
    case("tag", tag, "git tag -d t", "git prune", &["refs/tags/t"]);
    let annotated = tag.replace("git tag t", "git tag -am m t");
    case(
        "annotated",
        &annotated,
        "git tag -d t",
        "git prune",
        &["refs/tags/t"],
    );
    case(
        "packed-tag",
        &format!("{tag}; git pack-refs --all"),
        "git tag -d t",
        "git prune",
        &["packed-refs"],
    );
}

#[test]
fn a_file_that_was_only_in_the_index() {
    let new = "echo n > n.py; git add n.py";
    case(
        "cached",
        new,
        "git rm -q --cached n.py",
        "git prune",
        &["index"],
    );
    let t = case("rm", new, "git rm -qf n.py", "git prune", &["index"]);
    // The file itself comes back.
    assert_eq!(fs::read_to_string(t.p.join("n.py")).unwrap(), "n\n");
    let staged = "echo 1 > a.py; git add a.py";
    case(
        "staged",
        staged,
        "git restore --staged a.py",
        "git prune",
        &["index"],
    );
    // `git add -N` names the empty file.
    let announced = "echo n > n.py; git add -N n.py";
    case(
        "announced",
        announced,
        "git rm -q --cached n.py",
        "git prune",
        &["index"],
    );
    for version in ["3", "4"] {
        let before = format!("{new}; git update-index --index-version {version}");
        let name = format!("index-{version}");
        case(
            &name,
            &before,
            "git rm -q --cached n.py",
            "git prune",
            &["index"],
        );
    }
}

/// The trees that an index remembers can go too: `git gc` then fails.
#[test]
fn a_tree_that_only_the_index_names() {
    case(
        "tree",
        "git rm -q --cached b.py; git write-tree",
        "git reset -q",
        "git prune",
        &["index"],
    );
}

#[test]
fn a_repository_with_longer_names() {
    let t = Project::with(
        "sha256",
        "git init -q -b master --object-format=sha256 .",
        "git tag -am m t; echo n > n.py; git add n.py",
    );
    t.agent("git tag -d t; git rm -q --cached n.py");
    t.person("git prune");
    loses(&t, &["index", "refs/tags/t"]);
}

/// `HEAD` names a branch that can't come back.
#[test]
fn a_head_on_a_lost_branch() {
    case(
        "head",
        "git switch -qc side; echo 1 > s; git add s; git commit -qm side",
        "git switch -q master; git branch -qD side; git reflog expire --expire=now --all",
        "git prune",
        &[
            "HEAD",
            "index",
            "logs/HEAD",
            "logs/refs/heads/side",
            "refs/heads/side",
        ],
    );
    // This one is there again, at another commit.
    case(
        "head-again",
        "git switch -qc side; echo 1 > s; git add s; git commit -qm side; git rm -qr --cached .; git add a.py",
        "git reset -q; git switch -q master; git branch -qD side; git branch side; git reflog expire --expire=now --all",
        "git prune",
        &["logs/HEAD", "logs/refs/heads/side", "refs/heads/side"],
    );
}

#[test]
fn a_worktree_and_a_submodule() {
    // Its folder is broken without its HEAD, so nothing of it comes back.
    case(
        "worktree",
        "git worktree add -q --detach ../w; cd ../w; echo 1 > s; git add s; git commit -qm w",
        "git worktree remove ../w",
        "git prune",
        &[
            "worktrees/w/HEAD",
            "worktrees/w/index",
            "worktrees/w/logs/HEAD",
        ],
    );
    // One that stays.
    case(
        "worktree-index",
        "git worktree add -q --detach ../w; echo 1 > ../w/s; git -C ../w add s",
        "git -C ../w rm -q --cached s",
        "git prune",
        &["worktrees/w/index"],
    );
    let t = case(
        "submodule",
        "mkdir -p m .git/modules/a; git init -q --separate-git-dir .git/modules/a/b m; cd m; echo 1 > s; git add s
         git commit -qm s; echo 2 > s; git stash -q",
        "git -C m stash drop -q",
        "git -C m prune",
        &["modules/a/b/logs/refs/stash", "modules/a/b/refs/stash"],
    );
    let o = t.sh("git -C m fsck --full --no-dangling 2>&1");
    assert!(o.status.success(), "{}", text(&o));
}

/// The command deleted the folder of a branch and made it again. Undo leaves
/// the branch that is there now, so it leaves the folder too.
#[test]
fn a_branch_in_a_folder_that_was_made_again() {
    let t = case(
        "folder",
        "git switch -qc f/x; echo 1 > s; git add s; git commit -qm s; git switch -q master; git reflog expire --expire=now HEAD",
        "git branch -qD f/x; git branch f/x; git branch f/y",
        "git prune",
        &["logs/refs/heads/f/x", "refs/heads/f/x"],
    );
    assert!(t.read("refs/heads/f/x").is_some());
    assert_eq!(t.read("refs/heads/f/y"), None);
}

/// A renamed branch: its reflog moves, and its old entries are gone.
#[test]
fn a_reflog_that_moved() {
    case(
        "moved-log",
        "git switch -qc side; echo 1 > s; git add s; git commit -qm 1; git commit -q --amend -m 2; git switch -q master
         git reflog expire --expire=now HEAD",
        "git reflog delete --rewrite 'side@{1}'; git branch -m side topic",
        "git prune",
        &["logs/refs/heads/side"],
    );
}

// ------------------------------------------------------- nothing is missing

type Tree = BTreeMap<Vec<u8>, u64>;

#[track_caller]
fn same(before: &Tree, after: &Tree) {
    let different: BTreeSet<_> = (before.keys().chain(after.keys()))
        .filter(|name| before.get(*name) != after.get(*name))
        .map(|name| String::from_utf8_lossy(name))
        .collect();
    assert!(different.is_empty(), "{different:?}");
}

/// Plain undo gives the exact old tree, but for new objects.
fn undone(t: &Project, before: &Tree) {
    let said = t.undo(&["1", "--dry-run"]);
    assert!(!said.contains(REFUSAL), "{said}");
    t.undo(&["1"]);
    let after = tree_hash(&t.p);
    // Git sets the time of an object that it needs again.
    let object = |name: &Vec<u8>| name.starts_with(b".git/objects/");
    for name in before.keys().filter(|name| object(name)) {
        assert!(
            after.contains_key(name),
            "{}",
            String::from_utf8_lossy(name)
        );
    }
    let others = |tree: &Tree| {
        tree.clone()
            .into_iter()
            .filter(|(name, _)| !object(name))
            .collect()
    };
    same(&others(before), &others(&after));
}

fn comes_back(name: &str, before: &str, agent: &str, person: &str) -> Project {
    let t = Project::new(name, before);
    let old = tree_hash(&t.p);
    t.agent(agent);
    t.person(person);
    undone(&t, &old);
    t
}

#[test]
fn objects_that_the_same_undo_brings_back() {
    let pruned = "git stash drop -q; git prune";
    let t = comes_back("same", TWO_STASHES, pruned, ":");
    assert_eq!(t.wrong(), BTreeSet::new());
    // They were in a pack, and its place takes a new one.
    let packed = format!("{TWO_STASHES}; git gc -q");
    let t = comes_back(
        "same-pack",
        &packed,
        "git stash drop -q; git gc -q --prune=now",
        ":",
    );
    assert_eq!(t.wrong(), BTreeSet::new());
    let t = comes_back(
        "same-folder",
        TWO_STASHES,
        "git stash drop -q; mv .git/objects ../o; mkdir .git/objects",
        ":",
    );
    assert_eq!(t.wrong(), BTreeSet::new());
}

#[test]
fn objects_that_something_else_still_names() {
    let kept = "git switch -qc side; echo 1 > s; git add s; git commit -qm s; git switch -q master; git tag t side";
    comes_back("tagged", kept, "git branch -qD side", "git prune");
}

#[test]
fn a_commit_of_a_submodule_is_not_here() {
    let hash = "1".repeat(40);
    comes_back(
        "gitlink",
        &format!("git update-index --add --cacheinfo 160000,{hash},sub"),
        "git rm -q --cached sub",
        "git prune",
    );
}

/// The present version names the missing object too: it is no worse.
#[test]
fn a_repository_that_was_broken_before() {
    let hash = "1".repeat(40);
    let zero = "0".repeat(40);
    comes_back(
        "broken",
        &format!("echo '{zero} {hash} n <n> 1 +0000	x' >> .git/logs/HEAD"),
        "echo 1 > a.py; git commit -qam 1; git reflog delete 'HEAD@{0}'",
        ":",
    );
}

/// A repository without some of its files, which it can fetch.
fn partial(name: &str, before: &str) -> Project {
    let init = "git init -q -b master ../origin; cd ../origin; git config uploadpack.allowFilter true
        echo big > big; git add big; git commit -qm origin
        git clone -q --no-checkout --filter=blob:none \"file://$PWD\" ../project; cd ../project; git read-tree HEAD";
    Project::with(name, init, before)
}

#[test]
fn a_file_that_a_partial_clone_has_not_fetched() {
    let t = partial(
        "partial",
        "git update-index --add --cacheinfo \"100644,$(git rev-parse origin/master:big),big\"",
    );
    let o =
        t.sh("git config remote.origin.promisor; git cat-file --batch-all-objects --batch-check");
    assert!(
        !String::from_utf8_lossy(&o.stdout).contains("blob 4"),
        "{}",
        text(&o)
    );
    let old = tree_hash(&t.p);
    t.agent("git rm -q --cached big");
    t.person("git prune");
    undone(&t, &old);
}

#[test]
fn a_stash_in_a_partial_clone() {
    let t = partial("partial-stash", "echo 1 > a.py; git stash -q -- a.py");
    t.agent("git stash drop -q");
    t.person("git prune");
    loses(&t, &STASH);
}

/// Without an answer from git, undo works as it did before.
#[test]
fn no_git_that_answers() {
    for (name, person, env) in [
        ("none", ":", ("SAQTA_TEST_HIDE_SYSTEM_GIT", "1")),
        ("slow", ":", ("SAQTA_TEST_SLOW_GIT", "1")),
        ("fails", "echo '[' >> .git/config", ("LANG", "C")),
    ] {
        let t = Project::new(name, "echo mine > a.py; git stash -q");
        t.agent("git stash drop -q");
        t.person(&format!("git prune; {person}"));
        let mut c = t.s.saqta(&["undo", "1"]);
        c.current_dir(&t.p).env(env.0, env.1);
        if name == "none" {
            c.env("PATH", "/nowhere");
        }
        let o = run(c);
        assert!(o.status.success(), "{name}: {}", text(&o));
        assert!(t.read("refs/stash").is_some());
        // Nothing of the question stays behind.
        let record = PathBuf::from(&t.s.env[OsStr::new("SAQTA_HOME")]).join("cmd/1");
        for left in ["git-query", "git-result"] {
            assert!(!record.join(left).exists(), "{left}");
        }
    }
}

// ----------------------------------------------------------- killed undos

/// Every file with its content, and what git says.
fn state(t: &Project) -> (BTreeMap<PathBuf, Vec<u8>>, BTreeSet<String>) {
    let wrong = t.wrong();
    let mut files = BTreeMap::new();
    let mut open = vec![t.p.clone()];
    while let Some(folder) = open.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(&t.p).unwrap().to_owned();
            if path.is_dir() {
                open.push(path);
                files.insert(name, Vec::new());
            } else if name != Path::new(".git/index") {
                files.insert(name, fs::read(path).unwrap());
            }
        }
    }
    (files, wrong)
}

#[test]
fn a_killed_undo_with_force_leaves_the_same_files() {
    let start = |name: &str| {
        let t = Project::new(name, TWO_STASHES);
        t.agent("git stash pop -q; echo 1 > new; git add new");
        t.person("git prune");
        t
    };
    let t = start("whole");
    let stash = STASH.map(|file| t.read(file));
    t.undo(&["1", "--force"]);
    let whole = state(&t);
    assert_eq!(STASH.map(|file| t.read(file)), stash);
    let mut kills = 0;
    for step in 1.. {
        let t = start(&format!("killed-{step}"));
        let steps = step.to_string();
        let o = t.undo_with(&["1", "--force"], &[("SAQTA_TEST_ABORT_AFTER", &steps)]);
        if o.status.success() {
            break;
        }
        assert_eq!(o.status.code(), Some(86), "{}", text(&o));
        kills += 1;
        t.undo(&["1", "--resume"]);
        let now = state(&t);
        let names: Vec<_> = (whole.0.keys().chain(now.0.keys()))
            .filter(|name| whole.0.get(*name) != now.0.get(*name))
            .collect();
        assert!(names.is_empty(), "after {step} steps: {names:?}");
        assert_eq!(whole.1, now.1);
    }
    assert!(kills > 3, "{kills}");
}

/// Nothing was missing when the undo started. Its resume goes on.
#[test]
fn a_resume_keeps_to_what_the_start_decided() {
    let t = Project::new("resume", TWO_STASHES);
    let old = tree_hash(&t.p);
    t.agent("git stash drop -q; echo 1 > a.py");
    let o = t.undo_with(&["1"], &[("SAQTA_TEST_ABORT_AFTER", "1")]);
    assert_eq!(o.status.code(), Some(86), "{}", text(&o));
    t.person("git prune");
    t.undo(&["1", "--resume"]);
    let mut after = tree_hash(&t.p);
    let objects = |name: &Vec<u8>| !name.starts_with(b".git/objects/");
    after.retain(|name, _| objects(name));
    let mut old = old;
    old.retain(|name, _| objects(name));
    same(&old, &after);
}
