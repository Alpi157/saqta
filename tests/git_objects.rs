//! An undo leaves the git objects that its command added (decision 0075):
//! anything may need them. Everything else in `.git` is undone.
mod common;
use common::*;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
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

impl Project {
    /// A project below its own home folder, without a repository.
    fn empty(name: &str) -> Self {
        let (mut s, p) = capture_fixture(&format!("objects-{name}"));
        s.env.remove(OsStr::new("SAQTA_RULES"));
        for (name, value) in [
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_AUTHOR_NAME", "n"),
            ("GIT_AUTHOR_EMAIL", "n@example.invalid"),
            ("GIT_COMMITTER_NAME", "n"),
            ("GIT_COMMITTER_EMAIL", "n@example.invalid"),
            // The names of the commits, and so their folders, are always the
            // same.
            ("GIT_AUTHOR_DATE", "1700000000 +0000"),
            ("GIT_COMMITTER_DATE", "1700000000 +0000"),
        ] {
            s.env.insert(name.into(), value.into());
        }
        let p = fs::canonicalize(p).unwrap();
        Self { s, p }
    }

    /// A project with a repository that has one commit.
    fn new(name: &str) -> Self {
        let t = Self::empty(name);
        t.person("git init -q -b master .; echo a > a.py; echo b > b.py; git add -A; git commit -qm base");
        t
    }

    /// No rule holds what the commands do to the repository.
    fn without_rules(mut self) -> Self {
        self.s.env.insert("SAQTA_RULES".into(), "off".into());
        self
    }

    fn home(&self) -> PathBuf {
        PathBuf::from(&self.s.env[OsStr::new("SAQTA_HOME")])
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

    /// What a command prints.
    fn asks(&self, script: &str) -> String {
        let o = self.sh(script);
        assert!(o.status.success(), "{script}: {}", text(&o));
        String::from_utf8(o.stdout).unwrap()
    }

    fn agent(&self, script: &str) {
        std::thread::sleep(Duration::from_millis(30));
        let mut c = self.s.exec(&["--session", "a", "--", "sh", "-ec", script]);
        c.current_dir(&self.p);
        let o = run(c);
        assert!(o.status.success(), "{script}: {}", text(&o));
    }

    fn undo_with(&self, args: &[&str]) -> Output {
        let mut c = self.s.saqta(&["undo"]);
        c.args(args).current_dir(&self.p);
        run(c)
    }

    /// An undo that succeeds and leaves a whole repository. Returns what it
    /// printed.
    fn undo(&self, args: &[&str]) -> String {
        let o = self.undo_with(args);
        assert!(o.status.success(), "undo {args:?}: {}", text(&o));
        self.whole();
        String::from_utf8(o.stdout).unwrap()
    }

    fn undo_all(&self, newest: u64) {
        for id in (1..=newest).rev() {
            self.undo(&[&id.to_string()]);
        }
    }

    fn refuses(&self, id: &str) -> String {
        let before = tree_hash(&self.p);
        let o = self.undo_with(&[id]);
        assert_eq!(o.status.code(), Some(125), "undo {id}: {}", text(&o));
        assert_tree(&before, &self.p);
        String::from_utf8(o.stderr).unwrap()
    }

    fn whole(&self) {
        if !self.p.join(".git").exists() {
            return;
        }
        let o = self.sh("git fsck --full --no-dangling 2>&1");
        let said = String::from_utf8_lossy(&o.stdout).into_owned();
        let bad: Vec<&str> = said
            .lines()
            .filter(|line| !line.starts_with("notice: "))
            .collect();
        assert!(o.status.success() && bad.is_empty(), "git fsck: {said}");
    }

    /// Everything but the objects and the index.
    fn tree(&self) -> BTreeMap<Vec<u8>, u64> {
        let mut tree = tree_hash(&self.p);
        tree.retain(|name, _| !name.starts_with(b".git/objects/") && name != b".git/index");
        tree
    }

    fn state(&self) -> (BTreeMap<Vec<u8>, u64>, String) {
        let git = "git for-each-ref; cat .git/HEAD; git status --porcelain";
        (self.tree(), self.asks(git))
    }

    #[track_caller]
    fn is_as(&self, before: &(BTreeMap<Vec<u8>, u64>, String)) {
        let now = self.state();
        let names = now.0.keys().chain(before.0.keys());
        let different: Vec<_> = names
            .filter(|name| now.0.get(*name) != before.0.get(*name))
            .map(|name| String::from_utf8_lossy(name))
            .collect();
        assert!(different.is_empty(), "different paths: {different:?}");
        assert_eq!(now.1, before.1);
    }

    /// The object of a text, by its path in the project.
    fn object(&self, content: &str) -> PathBuf {
        let hash = self.asks(&format!("printf %s '{content}' | git hash-object --stdin"));
        let hash = hash.trim();
        self.p
            .join(".git/objects")
            .join(&hash[..2])
            .join(&hash[2..])
    }

    fn record(&self, id: u64) -> PathBuf {
        self.home().join("cmd").join(id.to_string())
    }

    /// The lines of a command's effect log, in columns.
    fn effects(&self, id: u64) -> Vec<Vec<String>> {
        fs::read_to_string(self.record(id).join("effects.log"))
            .unwrap()
            .lines()
            .map(|line| line.split('\t').map(str::to_owned).collect())
            .collect()
    }
}

// ----------------------------------- what the person did needs an object

#[test]
fn case_1_a_commit_of_what_the_command_added() {
    for args in [vec!["1"], vec!["1", "--force"]] {
        let t = Project::new("case-1");
        t.agent("echo w > c.py; git add -A");
        t.person("git commit -qm mine");
        // The commit changed the index, and nothing else that undo names.
        t.undo(&args);
        assert_eq!(t.asks("git show HEAD:c.py"), "w\n");
        assert_eq!(t.asks("git log --format=%s"), "mine\nbase\n");
    }
}

#[test]
fn case_2_a_merge_of_what_the_command_fetched() {
    for (args, pack) in [
        (vec!["1"], false),
        (vec!["1"], true),
        (vec!["1", "--force"], true),
    ] {
        let t = Project::empty("case-2");
        t.person(
            "git init -q -b master ../origin; cd ../origin; echo a > a.py; git add -A
             git commit -qm base; git clone -q . ../project
             echo b > b.py; git add -A; git commit -qm theirs",
        );
        let limit = if pack { 1 } else { 100 };
        t.agent(&format!("git -c fetch.unpackLimit={limit} fetch -q"));
        t.person("git merge -q --ff-only origin/master");
        t.undo(&args);
        assert_eq!(t.asks("git show HEAD:b.py"), "b\n");
        assert_eq!(t.asks("git log --format=%s"), "theirs\nbase\n");
    }
}

#[test]
fn case_3_a_branch_or_a_tag_on_the_commands_commit() {
    for name in ["branch keep", "tag keep", "tag -a -m t keep"] {
        for args in [vec!["1"], vec!["1", "--force"]] {
            let t = Project::new("case-3");
            t.agent("echo w > c.py; git add -A; git commit -qm agent");
            t.person(&format!("git {name}"));
            t.undo(&args);
            assert_eq!(t.asks("git show keep:c.py"), "w\n", "{name}");
            assert_eq!(t.asks("git log --format=%s keep"), "agent\nbase\n");
            assert_eq!(t.asks("git log --format=%s"), "base\n");
        }
    }
    // A later command of the agent that stays.
    let t = Project::new("case-3-later");
    t.agent("echo w > c.py; git add -A; git commit -qm agent");
    t.agent("git branch later");
    t.undo(&["1"]);
    assert_eq!(t.asks("git show later:c.py"), "w\n");
}

// ------------------------------------------- nobody else was at work

/// Run the commands and undo them all, newest first.
fn alone(name: &str, prepare: &str, commands: &[&str]) {
    let t = Project::new(name);
    t.person(prepare);
    let before = t.state();
    for command in commands {
        t.agent(command);
    }
    t.undo_all(commands.len() as u64);
    t.is_as(&before);
}

#[test]
fn case_4_stash_and_stash_pop() {
    alone("case-4", "echo x >> a.py", &["git stash", "git stash pop"]);
}

#[test]
fn case_5_two_files_with_one_content() {
    alone("case-5", ":", &["touch e1 e2; git add -A"]);
}

#[test]
fn case_6_a_content_that_comes_back() {
    let one = "echo c >> a.py; git commit -qam 1";
    let back = "echo a > a.py; git commit -qam 2";
    alone("case-6", ":", &[one, back, one]);
}

#[test]
fn case_7_two_reverts() {
    let revert = "git revert --no-edit HEAD";
    alone(
        "case-7",
        ":",
        &["echo c >> a.py; git commit -qam 1", revert, revert],
    );
}

#[test]
fn case_8_a_copy_of_a_file() {
    alone(
        "case-8",
        ":",
        &[
            "echo c > n; git add n; git commit -qm 1",
            "cp n m; git add m; git commit -qm 2",
        ],
    );
}

#[test]
fn case_9_a_kept_object_gets_a_new_time() {
    for pack in ["git gc -q", "git repack -adq"] {
        // Through a clone made before: it shares the loose objects.
        let t = Project::new("case-9");
        t.person("echo x > x; git add x; git commit -qm x; git clone -q . ../clone");
        let before = t.state();
        t.agent(pack);
        t.person("cd ../clone; echo x > y; git add y; touch .git/objects/??/*");
        t.undo(&["1"]);
        t.is_as(&before);
        // A later command makes a two-digit folder again.
        let t = Project::new("case-9-folder");
        t.person("git prune");
        let before = t.state();
        t.agent(pack);
        t.agent("for i in 1 2 3 4 5 6 7 8; do echo $i > f$i; done; echo a > z; git add -A; git commit -qm 2");
        t.undo_all(2);
        t.is_as(&before);
    }
}

// ----------------------------------------------- what else stays, or not

#[test]
fn an_undo_says_how_many_objects_it_left() {
    let t = Project::new("count");
    t.agent("echo w > c.py; git add -A");
    t.agent("echo v > d.py; git add -A; git commit -qm agent");
    let left = |said: &str, line: &str| {
        let lines: Vec<&str> = said.lines().filter(|l| l.contains("git object")).collect();
        assert_eq!(lines, [line], "{said}");
        assert!(!said.contains("example path: ") || !said.contains(".git/objects/"));
    };
    left(
        &t.undo(&["2", "--dry-run"]),
        "would leave 3 new git objects in place: a commit may need them",
    );
    left(
        &t.undo(&["2"]),
        "left 3 new git objects in place: a commit may need them",
    );
    left(
        &t.undo(&["1", "--dry-run"]),
        "would leave 1 new git object in place: a commit may need it",
    );
    let said = t.undo(&["1"]);
    left(
        &said,
        "left 1 new git object in place: a commit may need it",
    );
    // c.py and nothing of the objects.
    assert!(said.contains("removed created paths: 2\n"), "{said}");
    let t = Project::new("count-none");
    t.agent("echo w > c.py; git branch b");
    assert!(!t.undo(&["1"]).contains("git object"));
}

#[test]
fn everything_else_in_git_is_undone() {
    let t = Project::new("else");
    t.person("git tag old; git pack-refs --all; git config a.b c");
    let before = t.state();
    t.agent(
        "git switch -qc feat; echo c >> a.py; git commit -qam y; git tag new; git config a.b d
         git gc -q; git multi-pack-index write; git pack-refs --all; echo n > .git/objects/info/mine",
    );
    t.undo(&["1"]);
    t.is_as(&before);
    for gone in [
        "info/mine",
        "info/packs",
        "info/commit-graph",
        "pack/multi-pack-index",
    ] {
        assert!(!t.p.join(".git/objects").join(gone).exists(), "{gone}");
    }
    assert!(t.asks("ls .git/objects/pack").contains(".pack"));
}

#[test]
fn an_object_that_is_there_again_stays() {
    let t = Project::new("again").without_rules();
    let object = t.object("a\n");
    let number = |path: &Path| std::os::unix::fs::MetadataExt::ino(&fs::metadata(path).unwrap());
    let before = number(&object);
    t.agent(&format!("rm -rf '{}'", object.parent().unwrap().display()));
    t.person("git hash-object -w a.py");
    let again = number(&object);
    assert_ne!(before, again);
    t.undo(&["1"]);
    assert_eq!(number(&object), again);

    // One that only moved away comes back to an empty name, and leaves the
    // one that is there.
    for again in [false, true] {
        let t = Project::new("again-moved").without_rules();
        let object = t.object("a\n");
        t.agent(&format!("mv '{}' moved", object.display()));
        if again {
            t.person("git hash-object -w a.py");
        }
        t.undo(&["1"]);
        assert!(!t.p.join("moved").exists());
        assert!(object.exists());
    }
}

#[test]
fn an_object_comes_back_into_a_missing_folder() {
    let t = Project::new("missing").without_rules();
    let object = t.object("a\n");
    t.agent(&format!("rm -f '{}'", object.display()));
    t.person(&format!("rmdir '{}'", object.parent().unwrap().display()));
    t.undo(&["1"]);
    assert!(object.exists());
}

#[test]
fn a_file_from_before_that_became_an_object_has_its_name_back() {
    for how in ["mv", "ln"] {
        let t = Project::new("became").without_rules();
        let object = t.object("lost\n");
        t.person(&format!(
            "printf 'lost\\n' | git hash-object -w --stdin; mv '{}' ../saved",
            object.display()
        ));
        assert!(!object.exists());
        t.person("mv ../saved saved");
        let saved = fs::read(t.p.join("saved")).unwrap();
        let o = object.display();
        t.agent(&match how {
            "mv" => format!(
                "mkdir -p '{}'; mv saved '{o}'",
                object.parent().unwrap().display()
            ),
            _ => format!(
                "mkdir -p '{}'; ln saved '{o}'; rm -f saved",
                object.parent().unwrap().display()
            ),
        });
        t.person("printf 'lost\\n' > mine; git add mine; git commit -qm mine");
        let said = t.undo(&["1"]);
        assert!(said.contains("left 1 new git object"), "{how}: {said}");
        assert_eq!(fs::read(t.p.join("saved")).unwrap(), saved, "{how}");
        assert_eq!(t.asks("git show HEAD:mine"), "lost\n");
    }
}

// ----------------------------------- a repository that the command made

const MADE: [(&str, &str); 7] = [
    (
        "init",
        "git init -q z; cd z; echo x > x; git add x; git commit -qm x",
    ),
    ("clone", "git clone -q . z"),
    ("clone-packed", "git clone -q --no-local . z"),
    (
        "submodule",
        "git -c protocol.file.allow=always submodule --quiet add ../other z",
    ),
    ("copy", "cp -r . ../copy; mv ../copy z"),
    (
        "renamed",
        "git init -q y; cd y; echo x > x; git add x; git commit -qm x; cd ..; mv y z",
    ),
    (
        "again",
        "rm -rf .git; git init -q; git add -A; git commit -qm new",
    ),
];

#[test]
fn a_repository_that_the_command_made_goes_away() {
    for (name, script) in MADE {
        let t = Project::new(name).without_rules();
        t.person(
            "git init -q -b master ../other; cd ../other; echo o > o; git add o; git commit -qm o",
        );
        let before = tree_hash(&t.p);
        t.agent(script);
        let after = tree_hash(&t.p);
        assert_ne!(before, after, "{name}");
        let said = t.undo(&["1"]);
        if name == "submodule" {
            // It also adds .gitmodules to the index of the project.
            assert!(said.contains("left 1 new git object "), "{said}");
            t.person("git prune");
        } else {
            assert!(!said.contains("git object"), "{name}: {said}");
        }
        let now = tree_hash(&t.p);
        let names = |tree: &BTreeMap<Vec<u8>, u64>| -> Vec<String> {
            let names = tree.iter().filter(|(name, _)| **name != b".git/index");
            names
                .map(|(name, hash)| format!("{} {hash}", String::from_utf8_lossy(name)))
                .collect()
        };
        assert_eq!(names(&now), names(&before), "{name}");
    }
}

#[test]
fn newer_things_in_such_a_repository_refuse() {
    for work in [
        "echo mine > z/mine",
        "cd z; echo mine > mine; git add mine; rm mine",
        "cd z; git commit -q --allow-empty -m mine",
        "cd z; echo mine | git hash-object -w --stdin",
    ] {
        for (name, script) in &MADE[..2] {
            let t = Project::new(name);
            t.agent(script);
            t.person(work);
            t.refuses("1");
            t.undo(&["1", "--force"]);
            assert!(!t.p.join("z").exists());
        }
    }
}

/// The undo of the second command leaves objects in the repository of the
/// first. They are nobody's work.
#[test]
fn what_an_undo_left_in_such_a_repository_is_not_newer() {
    for (name, script) in &MADE[..2] {
        for work in [
            "echo w > w; git add w; git commit -qm w",
            "git gc -q",
            "git gc -q --prune=now; cp .git/config w; git add w",
            "git commit -q --allow-empty -m w; git gc -q; git commit -q --allow-empty -m v",
        ] {
            let t = Project::new(name);
            let before = t.state();
            t.agent(script);
            t.agent(&format!("cd z; {work}"));
            t.agent("cd z; echo w > other; git add other");
            t.undo_all(3);
            t.is_as(&before);
            assert!(!t.p.join("z").exists());
        }
    }
}

#[test]
fn a_repository_from_before_in_a_new_folder_stays_one() {
    let t = Project::empty("moved");
    t.person("git init -q -b master r; cd r; echo a > a; git add a; git commit -qm base");
    let before = t.asks("cat r/.git/HEAD; git -C r for-each-ref");
    t.agent("mkdir d; mv r d/r; cd d/r; echo w > w; git add w; git commit -qm agent; git branch b");
    let said = t.undo(&["1"]);
    assert!(said.contains("left 3 new git objects"), "{said}");
    assert!(!t.p.join("d").exists());
    assert_eq!(t.asks("cat r/.git/HEAD; git -C r for-each-ref"), before);
    assert_eq!(t.asks("git -C r fsck --full --no-dangling 2>/dev/null"), "");
    assert!(t.p.join("r/.git/objects").exists());
}

// ------------------------ a file that the command made and deleted again

#[test]
fn a_file_that_came_and_went_needs_no_kept_copy() {
    let t = Project::new("passing");
    let before = tree_hash(&t.p);
    t.agent("echo 1 > t; ln t u; echo 2 >> t; rm t; mv u v; ln v w; rm v; echo 3 >> w; rm w; echo n > n");
    let mut kept = 0;
    for line in t.effects(1) {
        if !line[6].is_empty() {
            kept += 1;
            let copy = t.home().join("q/main/1").join(&line[6]);
            if kept % 2 == 0 {
                fs::remove_file(copy).unwrap();
            } else {
                fs::write(copy, "changed").unwrap();
            }
        }
    }
    assert!(kept > 1, "nothing was kept");
    t.undo(&["1"]);
    assert_tree(&before, &t.p);
}

#[test]
fn nor_does_it_need_its_folder() {
    let t = Project::new("passing-folder");
    t.person("mkdir -p d/e");
    t.agent("echo 1 > d/e/t; mv d/e/t d/e/u; rm d/e/u; echo n > n");
    t.person("rm -r d");
    t.undo(&["1"]);
    assert!(!t.p.join("n").exists());
    assert!(!t.p.join("d").exists());
}

#[test]
fn another_name_of_a_file_from_before_needs_its_kept_versions() {
    let t = Project::new("alias");
    t.person("echo old > old");
    let before = tree_hash(&t.p);
    t.agent("ln old a; echo x >> a; rm a");
    assert_eq!(t.asks("cat old"), "old\nx\n");
    t.undo(&["1"]);
    assert_tree(&before, &t.p);

    let t = Project::new("alias-changed");
    t.person("echo old > old");
    t.agent("ln old a; echo x >> a; rm a");
    for line in t.effects(1).iter().filter(|line| line[3] == "modify") {
        fs::write(t.home().join("q/main/1").join(&line[6]), "changed").unwrap();
    }
    assert!(t.refuses("1").contains("pre-image changed"));
}

// ---------------------------------------- an undo that an older one began

/// The recovery folder of an undo of command 1 by main's program that was
/// killed at the object of `git add`, before (`steps` 0) or after it moved
/// the object to the recovery folder.
fn stopped_at_an_object(t: &Project, steps: usize) {
    let effects = t.effects(1);
    let find = |op: &str, name: &str| {
        effects
            .iter()
            .find(|line| line[3] == op && line[4].contains(name))
            .unwrap_or_else(|| panic!("no {op} of {name}: {effects:#?}"))
    };
    let store = t.home().join("q/main/1");
    let git = t.p.join(".git");
    // What main had reversed: the new index, the old one, and tmp_obj.
    fs::rename(git.join("index"), git.join("index.lock")).unwrap();
    fs::rename(
        store.join(&find("delete", ".git/index")[6]),
        git.join("index"),
    )
    .unwrap();
    let temp = find("delete", "/tmp_obj_");
    fs::rename(store.join(&temp[6]), &temp[4]).unwrap();
    let object = effects
        .iter()
        .find(|line| line[3] == "create" && Path::new(&line[4]).file_name().unwrap().len() == 38)
        .unwrap();
    let post = fs::read_to_string(t.record(1).join("post.log")).unwrap();
    let state = post
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|post| post["path"] == object[4].as_str())
        .unwrap()["state"]
        .clone();
    let meta: Value = serde_json::from_slice(&fs::read(t.record(1).join("meta")).unwrap()).unwrap();
    let folder = t.home().join(format!(
        "q/main/undo-1-{}",
        meta["start_ns"].as_u64().unwrap()
    ));
    fs::create_dir(&folder).unwrap();
    let at = |name: &str| folder.join(name).to_str().unwrap().to_owned();
    // Main saves these before it moves a kept version.
    let pins = t.record(1).join("inode-pins.json");
    let mut pinned: Value =
        serde_json::from_slice(&fs::read(&pins).unwrap_or(b"{}".to_vec())).unwrap();
    pinned[temp[6].as_str()] = state.clone();
    fs::write(pins, pinned.to_string()).unwrap();
    let mut handles = json!({});
    handles[at("inode-1")] = state.clone();
    let mut expected = json!({});
    expected[object[4].as_str()] = if steps == 0 {
        state.clone()
    } else {
        Value::Null
    };
    let seq = |line: &[String]| line[0].parse::<u64>().unwrap();
    let stopped = json!({
        "logged": 1, "completed_through": seq(temp), "origins": {}, "serial": 1,
        "conflicts": [], "git_indexes": [], "effect": seq(object), "cursor": steps,
        "before": state, "steps": 3 + steps, "data_handles": handles, "expected": expected,
        "units": [{"start": 0}],
        "pending": [
            {"Move": {"from": object[4], "to": at("1")}},
            {"Move": {"from": at("1"), "to": at("inode-1")}},
            {"Copy": {"from": at("inode-1"), "to": at("1")}},
        ],
    });
    fs::write(folder.join("state.json"), stopped.to_string()).unwrap();
    fs::write(
        folder.join("recovery.log"),
        format!("1\t{}\t{state}\n", object[4]),
    )
    .unwrap();
    fs::write(
        t.record(1).join("undo-in-progress"),
        json!(folder.to_str().unwrap()).to_string(),
    )
    .unwrap();
    if steps == 1 {
        fs::rename(&object[4], folder.join("1")).unwrap();
    }
}

#[test]
fn an_undo_that_stopped_at_an_object_finishes() {
    for steps in [0, 1] {
        for touched in [false, true] {
            let t = Project::new("resume");
            let before = t.state();
            t.agent("echo w > c.py; git add -A");
            stopped_at_an_object(&t, steps);
            if touched {
                // The person needs the object, and git sets its time or
                // writes it again.
                t.person("printf 'w\\n' | git hash-object -w --stdin");
            }
            assert_eq!(t.undo_with(&["1"]).status.code(), Some(125));
            let said = t.undo(&["1", "--resume"]);
            t.is_as(&before);
            let there = t.object("w\n").exists();
            assert_eq!(there, steps == 0 || touched, "{said}");
            assert_eq!(said.contains("left 1 new git object"), there, "{said}");
            let left = t.asks("find .git/objects -name 'tmp_*'");
            assert_eq!(left, "", "steps {steps}");
        }
    }
}

/// `SAQTA_OLD_BIN` names a debug build from before decision 0075. Its undo is
/// killed at each step, and this build finishes it.
#[test]
fn an_undo_of_an_older_saqta_finishes_from_every_step() {
    let Some(old) = std::env::var_os("SAQTA_OLD_BIN") else {
        note("SKIP: SAQTA_OLD_BIN names no older build");
        return;
    };
    for script in [
        "echo w > c.py; git add -A",
        "echo c >> a.py; git add -A; git commit -qm y",
        "git gc -q",
    ] {
        for var in ["SAQTA_TEST_ABORT_AFTER", "SAQTA_TEST_ABORT_PLANNED"] {
            for step in 0.. {
                let t = Project::new("older");
                let before = t.state();
                t.agent(script);
                let mut c = t.s.command(&old);
                c.args(["undo", "1"])
                    .env(var, step.to_string())
                    .current_dir(&t.p);
                let o = run(c);
                if o.status.success() && step > 0 {
                    assert!(step > 2, "{script}: {}", text(&o));
                    break;
                }
                if o.status.code() == Some(86) {
                    t.undo(&["1", "--resume"]);
                }
                t.is_as(&before);
                assert_eq!(
                    t.asks("find .git/objects -name '*tmp*'"),
                    "",
                    "{var}={step}"
                );
            }
        }
    }
}

/// What an undo with --force says about names that it left without their file.
fn notes(t: &Project) -> Vec<String> {
    let said = t.undo(&["1", "--force"]);
    let notes = said.lines().filter(|line| line.starts_with("left "));
    let mut notes: Vec<String> = notes.map(str::to_owned).collect();
    notes.retain(|line| !line.contains("git object"));
    notes
}

const EXCHANGE: &str = "exchange() { python3 -c 'import ctypes, os, sys; a, b = map(os.fsencode, sys.argv[1:]); sys.exit(ctypes.CDLL(None).renameat2(-100, a, -100, b, 2) != 0)' \"$1\" \"$2\"; };";

#[test]
fn no_note_about_what_the_command_made() {
    // Nothing is gone here: the command replaced its own versions.
    for command in [
        "echo c >> a.py; git add -A; git commit -qm y",
        "git switch -qc feat; echo c >> a.py; git commit -qam y; git switch -q master",
    ] {
        let t = Project::new("no-note");
        let before = t.state();
        t.agent(command);
        assert_eq!(notes(&t), Vec::<String>::new(), "{command}");
        t.is_as(&before);
    }
    // The person removed the command's own file.
    let mut cases = vec![
        ("echo 1 > t; mv t c.py".to_owned(), "c.py"),
        ("echo 1 > t; mv t b.py".to_owned(), "b.py"),
        ("ln b.py t; mv t c.py".to_owned(), "c.py"),
    ];
    if python(&Project::empty("python").s) {
        cases.push((format!("{EXCHANGE} echo 1 > t; exchange t b.py"), "b.py"));
        cases.push((format!("{EXCHANGE} echo 1 > t; exchange b.py t"), "b.py"));
    }
    for (command, removed) in cases {
        let t = Project::new("no-note-gone");
        let before = t.tree();
        t.agent(&command);
        t.person(&format!("rm {removed}"));
        assert_eq!(notes(&t), Vec::<String>::new(), "{command}");
        assert_eq!(t.tree(), before, "{command}");
    }
}

#[test]
fn a_note_about_a_file_from_before_that_is_gone() {
    let mut cases = vec![(
        "mv b.py c.py".to_owned(),
        "c.py",
        "left {}/b.py as it is: {}/c.py, where command 1 moved it, is gone",
    )];
    if python(&Project::empty("python").s) {
        cases.push((
            format!("{EXCHANGE} echo 1 > t; exchange t b.py"),
            "t",
            "left {}/b.py empty: {}/t, which command 1 exchanged with it, is gone",
        ));
    }
    for (command, removed, note) in cases {
        let t = Project::new("note");
        t.agent(&command);
        t.person(&format!("rm {removed}"));
        let note = note.replace("{}", t.p.to_str().unwrap());
        assert_eq!(notes(&t), [note], "{command}");
        assert!(!t.p.join("b.py").exists());
    }
}
