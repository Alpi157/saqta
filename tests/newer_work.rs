//! A plain undo never takes away work that is newer than the command
//! (decision 0074). The names of the first tests are those of the cases that
//! main lost.
mod common;
use common::*;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Output,
    time::Duration,
};

const REFUSAL: &str = "refusing to overwrite newer work:";

/// A project below its own home folder, with a repository of its own: the
/// rules hold deletions there.
struct Project {
    s: Sandbox,
    p: PathBuf,
}

/// What one step of a session does.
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
        let (mut s, p) = capture_fixture(&format!("newer-{name}"));
        s.env.remove(OsStr::new("SAQTA_RULES"));
        let config = PathBuf::from(&s.env[OsStr::new("HOME")]).join(".config/saqta");
        fs::create_dir_all(&config).unwrap();
        fs::write(
            config.join("config.toml"),
            "release_without_terminal = true\n",
        )
        .unwrap();
        let project = Self {
            s,
            p: fs::canonicalize(p).unwrap(),
        };
        project.person("git --no-optional-locks init -q .");
        project
    }

    fn home(&self) -> PathBuf {
        PathBuf::from(&self.s.env[OsStr::new("SAQTA_HOME")])
    }

    /// Files as they are before the first command.
    fn seed(&self, files: &[(&str, &str)]) {
        for (name, content) in files {
            let path = self.p.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
    }

    /// The person works, without Saqta and later than what came before: the
    /// clock of a file system ticks a few times in 20 ms.
    fn person(&self, script: &str) {
        std::thread::sleep(Duration::from_millis(50));
        let mut c = self.s.command("sh");
        c.args(["-c", script]).current_dir(&self.p);
        assert_success(&run(c));
        std::thread::sleep(Duration::from_millis(10));
    }

    fn exec(&self, script: &str) -> Output {
        std::thread::sleep(Duration::from_millis(10));
        let mut c = self.s.exec(&["--session", "newer", "-c", script]);
        c.current_dir(&self.p);
        run(c)
    }

    fn agent(&self, script: &str) {
        let o = self.exec(script);
        assert_eq!(o.status.code(), Some(0), "{script}: {}", text(&o));
    }

    /// An agent command that a rule holds.
    fn held(&self, script: &str) {
        let o = self.exec(script);
        assert_eq!(o.status.code(), Some(77), "{script}: {}", text(&o));
    }

    /// Undo `id` and kill the undo at `point`. False when it got to its end.
    fn killed(&self, id: u64, point: (&str, &str)) -> bool {
        let mut c = self.s.saqta(&["undo", &id.to_string()]);
        c.current_dir(&self.p).env(point.0, point.1);
        let o = run(c);
        let killed = o.status.code() == Some(86);
        assert!(killed || o.status.success(), "{}", text(&o));
        killed
    }

    /// Take the states at final names out of a record, as main wrote it.
    fn as_before_0074(&self, id: u64) {
        let folder = self.home().join(format!("cmd/{id}"));
        let effects = fs::read_to_string(folder.join("effects.log")).unwrap();
        let names: BTreeSet<&str> = effects
            .lines()
            .flat_map(|l| l.split('\t').skip(4).take(2))
            .collect();
        let posts = fs::read_to_string(folder.join("post.log")).unwrap();
        let named = |line: &&str| {
            let post: Value = serde_json::from_str(line).unwrap();
            names.contains(post["path"].as_str().unwrap())
        };
        let kept: Vec<&str> = posts.lines().filter(named).collect();
        assert!(kept.len() < posts.lines().count(), "nothing was added");
        fs::write(folder.join("post.log"), kept.join("\n") + "\n").unwrap();
    }

    fn saqta(&self, args: &[&str]) -> Output {
        let mut c = self.s.saqta(args);
        c.current_dir(&self.p);
        run(c)
    }

    fn ok(&self, args: &[&str]) -> Output {
        let o = self.saqta(args);
        assert!(o.status.success(), "saqta {args:?}: {}", text(&o));
        o
    }

    fn undo(&self, ids: impl IntoIterator<Item = u64>) {
        for id in ids {
            self.ok(&["undo", &id.to_string()]);
        }
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.p.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    /// Plain undo of `id` and its dry run refuse, name `newer` and change
    /// nothing.
    fn refuses(&self, id: u64, newer: &[&str]) {
        let before = tree_hash(&self.p);
        let id = id.to_string();
        let named = |o: &Output, said: &[u8]| {
            let said = String::from_utf8_lossy(said);
            let list = said
                .split_once(REFUSAL)
                .unwrap_or_else(|| panic!("no refusal: {}", text(o)))
                .1;
            for name in newer {
                let path = encoded_path(&self.p.join(name));
                assert!(list.lines().any(|l| l == path), "{name}: {}", text(o));
            }
        };
        let o = self.saqta(&["undo", &id]);
        assert!(
            !o.status.success(),
            "undo {id} took newer work away, {newer:?}: {}",
            text(&o)
        );
        named(&o, &o.stderr);
        assert_tree(&before, &self.p);
        let dry = self.ok(&["undo", &id, "--dry-run"]);
        named(&dry, &dry.stdout);
        assert_tree(&before, &self.p);
    }

    /// `undo --force` of `id` keeps `content` in its recovery folder, and
    /// says where that is.
    fn forced(&self, id: u64, content: &str) -> PathBuf {
        let o = self.ok(&["undo", &id.to_string(), "--force"]);
        let said = String::from_utf8_lossy(&o.stdout);
        let folder = said
            .lines()
            .find_map(|l| l.strip_prefix("displaced versions kept in "))
            .and_then(|l| l.strip_suffix(" (see recovery.log)"))
            .unwrap_or_else(|| panic!("{}", text(&o)));
        assert!(
            contents(Path::new(folder)).iter().any(|c| c == content),
            "{content:?} is not in {folder}"
        );
        folder.into()
    }

    /// Run `script`, kill its supervisor when the script is done, and wait
    /// until nothing of the command is there.
    fn cut(&self, script: &str) {
        self.cut_before(script, "true");
    }

    /// The same, and what is left of the shell then does `rest`.
    fn cut_before(&self, script: &str, rest: &str) {
        let line = format!("exec >/dev/null 2>&1\n{script}\n(cd .. && {WAIT})\n{rest}");
        let mut c = self.s.exec(&["--session", "newer", "-c", &line]);
        c.current_dir(&self.p);
        let up = self.p.with_file_name("up");
        let input = cut_off(&self.s, c, &up);
        // What the shell does now is clearly later than its last effect.
        std::thread::sleep(Duration::from_millis(50));
        drop(input);
        let folder = self
            .home()
            .join(format!("cmd/{}", last_folder(&self.home())));
        let waiting = fs::read_to_string(&up).unwrap();
        let shell = fs::read_to_string(folder.join("child")).unwrap();
        wait_until(Duration::from_secs(5), || {
            [&waiting, &shell]
                .iter()
                .all(|pid| !Path::new("/proc").join(pid.trim()).exists())
        });
        fs::remove_file(up).unwrap();
    }
}

fn last_folder(home: &Path) -> u64 {
    fs::read_dir(home.join("cmd"))
        .unwrap()
        .filter_map(|e| e.unwrap().file_name().to_str()?.parse().ok())
        .max()
        .unwrap()
}

/// What every file below `folder` holds.
fn contents(folder: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let kind = fs::symlink_metadata(&path).unwrap();
        if kind.is_dir() {
            found.extend(contents(&path));
        } else if kind.is_file() {
            found.push(String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned());
        }
    }
    found
}

// ------------------------------------------------------------- problem A

#[test]
fn a1_a_file_beside_one_that_a_later_command_changed() {
    let t = Project::new("a1");
    t.agent("mkdir a; echo gen > a/g");
    t.person("echo mine > a/m");
    t.agent("echo x >> a/g");
    t.undo([2]);
    t.refuses(1, &["a/m"]);
    t.forced(1, "mine\n");
}

#[test]
fn a2_a_file_that_a_hold_put_back() {
    let t = Project::new("a2");
    t.agent("mkdir a; echo gen > a/g");
    t.person("echo SECRET=1 > a/.env");
    t.held("rm a/.env");
    assert_eq!(t.read("a/.env"), "SECRET=1\n");
    t.refuses(1, &["a/.env"]);
    t.forced(1, "SECRET=1\n");
}

#[test]
fn a3_a_folder_that_a_later_command_wrote_into() {
    let t = Project::new("a3");
    t.agent("mkdir a; echo gen > a/g");
    t.person("mkdir a/sub; echo mine > a/sub/m");
    t.agent("echo x > a/sub/x");
    t.undo([2]);
    t.refuses(1, &["a/sub"]);
    t.forced(1, "mine\n");
}

#[test]
fn a4_a_file_in_a_folder_that_a_later_command_moved() {
    let t = Project::new("a4");
    t.agent("mkdir a; echo gen > a/g");
    t.person("echo mine > a/m");
    t.agent("mkdir z; mv a z/a");
    t.undo([2]);
    t.refuses(1, &["a/m"]);
    t.forced(1, "mine\n");
}

#[test]
fn a5_another_folder_at_the_name() {
    let t = Project::new("a5");
    t.seed(&[("b/f", "f\n")]);
    t.agent("mv b a");
    t.person("mv a z; mkdir a; echo mine > a/m");
    t.agent("echo x > a/x");
    t.undo([2]);
    t.refuses(1, &["a"]);
}

#[test]
fn a6_a_folder_that_a_forced_undo_brought_back() {
    let t = Project::new("a6");
    t.seed(&[("a/f", "in a\n")]);
    t.person("mkdir b; echo in b > b/f");
    t.agent("mv a z");
    t.agent("mv b a");
    t.ok(&["undo", "1", "--force"]);
    assert_eq!(t.read("a/f"), "in a\n");
    t.refuses(2, &["a"]);
    assert_eq!(t.read("a/f"), "in a\n");
}

#[test]
fn a7_a_file_in_a_folder_that_a_hold_left_standing() {
    let t = Project::new("a7");
    t.agent("mkdir u; echo g > u/g");
    t.person("echo A > u/.env");
    t.held("rm -rf u; mkdir u; echo q > u/z");
    assert_eq!(t.read("u/.env"), "A\n");
    t.undo([2]);
    t.refuses(1, &["u/.env"]);
    t.forced(1, "A\n");
}

// ------------------------------------------------------------- problem B

#[test]
fn b1_work_in_a_folder_below_one_that_the_command_renamed() {
    for (work, newer) in [
        ("echo mine > r/t/m", "r/t/m"),
        ("echo mine >> r/t/g", "r/t/g"),
    ] {
        let t = Project::new("b1");
        t.agent("mkdir -p s/t; echo gen > s/t/g; mv s r");
        t.person(work);
        t.refuses(1, &[newer]);
        let content = t.read(newer);
        t.forced(1, &content);
    }
}

#[test]
fn b2_a_file_that_the_command_wrote_before_it_renamed_the_folder() {
    for (command, newer) in [
        ("echo x >> b/f; mv b a", "a/f"),
        ("echo x > b/n; mv b a", "a/n"),
        ("echo x >> l; mv b a", "a/f"),
    ] {
        let t = Project::new("b2");
        t.seed(&[("b/f", "f\n")]);
        std::os::unix::fs::symlink("b/f", t.p.join("l")).unwrap();
        t.agent(command);
        t.person(&format!("echo mine >> {newer}"));
        t.refuses(1, &[newer]);
        let content = t.read(newer);
        t.forced(1, &content);
    }
}

#[test]
fn b3_a_file_that_the_command_grew_before_it_renamed_the_folder() {
    let t = Project::new("b3");
    if !python(&t.s) {
        return;
    }
    t.seed(&[("b/f", "8 bytes\n")]);
    t.agent("python3 -c 'import os; os.truncate(\"b/f\",64); os.rename(\"b\",\"a\")'");
    t.person("python3 -c 'open(\"a/f\",\"r+\").write(\"p\"*7001)'");
    t.refuses(1, &["a/f"]);
    // No kept copy has the first bytes: --force leaves the file as it is.
    t.ok(&["undo", "1", "--force"]);
    assert_eq!(t.read("b/f"), "p".repeat(7001));
}

#[test]
fn b4_a_name_that_the_command_left_empty_moved_with_its_folder() {
    let t = Project::new("b4");
    t.seed(&[("b/s/f", "f\n")]);
    t.agent("mv b/s/f b/s/g; mv b a");
    t.person("echo mine > a/s/f");
    t.refuses(1, &["a/s/f"]);
    t.forced(1, "mine\n");
    assert_eq!(t.read("b/s/f"), "f\n");
}

#[test]
fn b5_a_folder_moved_out_of_one_that_the_command_removed() {
    let t = Project::new("b5");
    t.agent("mkdir -p w/x/y; mv w/x z; rmdir w");
    t.person("echo mine > z/y/m");
    t.refuses(1, &["z/y/m"]);
    t.forced(1, "mine\n");
}

#[test]
fn b6_a_renamed_clone() {
    for (work, newer) in [
        ("echo mine > c2/b/m", "c2/b/m"),
        ("echo mine >> c2/b/f", "c2/b/f"),
    ] {
        let t = Project::new("b6");
        t.seed(&[("b/f", "f\n")]);
        t.person(
            "git add b && git -c user.name=S -c user.email=s@example.invalid commit -qm files",
        );
        t.agent("git clone -q . c1; mv c1 c2");
        t.person(work);
        t.refuses(1, &[newer]);
        let content = t.read(newer);
        t.forced(1, &content);
    }
}

// ------------------------------------------------------------- problem G

/// Name, files before, command, what the person does, the newer path.
type Cut = (
    &'static str,
    &'static [(&'static str, &'static str)],
    &'static str,
    &'static str,
    &'static str,
);
/// The six cases: files from before, the command, the person's work, and
/// where that is.
const CUT: [Cut; 6] = [
    ("g1", &[("f", "f\n")], "echo x >> f", "echo mine >> f", "f"),
    ("g2", &[], "echo x > n", "echo mine >> n", "n"),
    ("g3", &[], "mkdir a; echo x > a/g", "echo mine > a/m", "a/m"),
    ("g4", &[("f", "f\n")], "rm f", "echo mine > f", "f"),
    (
        "g5",
        &[("b/f", "f\n")],
        "echo x >> b/f; mv b a",
        "echo mine >> a/f",
        "a/f",
    ),
    (
        "g6",
        &[],
        "mkdir -p s/t; echo x > s/t/g; mv s r",
        "echo mine > r/t/m",
        "r/t/m",
    ),
];

/// A command whose supervisor was killed, and the work after it. With `seen`,
/// Saqta looked at the command before that work.
fn after_a_kill(case: usize, seen: bool) {
    let (name, files, command, work, newer) = CUT[case];
    let t = Project::new(name);
    t.seed(files);
    t.cut(command);
    if seen {
        t.ok(&["show", "1"]);
    }
    t.person(work);
    t.refuses(1, &[newer]);
    let content = t.read(newer);
    t.forced(1, &content);
}

#[test]
fn g1_an_append_after_a_killed_append() {
    after_a_kill(0, false);
    after_a_kill(0, true);
}
#[test]
fn g2_an_append_to_a_new_file_after_a_kill() {
    after_a_kill(1, false);
}
#[test]
fn g3_a_new_file_in_a_new_folder_after_a_kill() {
    after_a_kill(2, false);
}
#[test]
fn g4_a_new_file_at_a_deleted_name_after_a_kill() {
    after_a_kill(3, false);
}
#[test]
fn g5_an_append_in_a_renamed_folder_after_a_kill() {
    after_a_kill(4, false);
    after_a_kill(4, true);
}
#[test]
fn g6_a_new_file_below_a_renamed_folder_after_a_kill() {
    after_a_kill(5, false);
}

// ------------------------------------------------------------- problem C

const GROW: &str = "python3 -c 'import os; os.truncate(\"d/f\",4096)'";
const ORIGINAL: &str = "13 bytes long";

/// Command 1 grew `d/f`, and command 2 moved it.
fn grown_and_moved(name: &str) -> Option<Project> {
    let t = Project::new(name);
    if !python(&t.s) {
        return None;
    }
    t.seed(&[("d/f", ORIGINAL), ("d/.env", "KEY=1\n"), ("g/x", "x\n")]);
    t.agent(GROW);
    Some(t)
}

#[test]
fn c1_a_failed_rename_of_the_folder() {
    let Some(t) = grown_and_moved("c1") else {
        return;
    };
    t.agent("mv d e; ! mv -T e g 2>/dev/null");
    t.ok(&["undo", "1", "--force"]);
    assert_eq!(t.read("d/f"), ORIGINAL);
}

#[test]
fn c2_a_rename_that_a_hold_took_back() {
    let Some(t) = grown_and_moved("c2") else {
        return;
    };
    t.agent("mv d e");
    t.held("mv e h; rm h/.env");
    assert_eq!(t.read("e/.env"), "KEY=1\n");
    t.ok(&["undo", "1", "--force"]);
    assert_eq!(t.read("d/f"), ORIGINAL);
}

#[test]
fn c3_a_failed_rename_of_the_file() {
    let Some(t) = grown_and_moved("c3") else {
        return;
    };
    t.agent("mv d e");
    // `mv` would refuse this without asking the kernel.
    t.agent("! python3 -c 'import os; os.rename(\"e/f\",\"g\")' 2>/dev/null");
    t.ok(&["undo", "1", "--force"]);
    assert_eq!(t.read("d/f"), ORIGINAL);
}

#[test]
fn c4_a_command_in_between_that_took_nothing_away() {
    for between in [
        "! rmdir e 2>/dev/null",
        "! mv -T e g 2>/dev/null",
        "mv e h; rm h/.env",
    ] {
        let t = Project::new("c4");
        t.seed(&[("d/f", "f\n"), ("d/.env", "KEY=1\n"), ("g/x", "x\n")]);
        t.agent("mv d e");
        let o = t.exec(between);
        let expected = if between.contains("rm h") { 77 } else { 0 };
        assert_eq!(o.status.code(), Some(expected), "{between}: {}", text(&o));
        t.agent("echo more >> e/f");
        if expected == 77 {
            // The hold changed the folder's time.
            t.ok(&["undo", "1", "--force"]);
        } else {
            t.undo([1]);
        }
        t.undo([3]);
        assert_eq!(t.read("d/f"), "f\n", "{between}");
    }
}

#[test]
fn c5_a_file_left_as_it_is_does_not_count_as_restored() {
    let t = Project::new("c5");
    if !python(&t.s) {
        return;
    }
    t.seed(&[("d/f", ORIGINAL), ("d/h", "h\n")]);
    t.agent(&format!("{GROW}; rm d/h"));
    t.person("echo mine > new; mv new d/f");
    let o = t.ok(&["undo", "1", "--force", "--verbose"]);
    let said = String::from_utf8_lossy(&o.stdout);
    assert!(said.contains("left as it is"), "{said}");
    assert!(said.contains("restored deleted files: 1"), "{said}");
    assert!(!said.contains("restored modified files"), "{said}");
    assert!(!said.contains("restored size"), "{said}");
}

// ------------------------------------------------------- problems D and E

/// `saqta release` refuses, names `path` and changes nothing.
fn release_refuses(t: &Project, path: &str) {
    let before = tree_hash(&t.p);
    let o = t.saqta(&["release", "1"]);
    let said = String::from_utf8_lossy(&o.stderr);
    let expected = format!(
        "changed after automatic restore: {}",
        encoded_path(&t.p.join(path))
    );
    assert!(
        !o.status.success(),
        "release took newer work away: {}",
        text(&o)
    );
    assert!(said.contains(&expected), "{}", text(&o));
    assert!(said.contains("Hold kept."), "{}", text(&o));
    assert_tree(&before, &t.p);
}

#[test]
fn d1_a_change_to_a_file_that_the_command_wrote_before_it_deleted_it() {
    for command in [
        "rm .env",
        ": > .env; rm .env",
        "echo agent > .env; rm .env",
        "echo agent >> .env; rm .env",
        "truncate -s 0 .env; rm .env",
        "truncate -s 100 .env; rm .env",
        "python3 -c 'open(\".env\",\"r+\").write(\"agent\")'; rm .env",
        "mv .env x; echo agent >> x; mv x .env; rm .env",
    ] {
        let t = Project::new("d1");
        if command.contains("python3") && !python(&t.s) {
            continue;
        }
        t.seed(&[(".env", "KEY=1\n")]);
        t.held(command);
        assert_eq!(t.read(".env"), "KEY=1\n", "{command}");
        t.person("echo mine >> .env");
        release_refuses(&t, ".env");
    }
}

#[test]
fn e1_a_link_where_the_folder_was() {
    for work in [
        "mv data other; ln -s other data",
        "mv data other; ln -s data data",
    ] {
        let t = Project::new("e1");
        t.seed(&[("data/.env", "KEY=1\n")]);
        t.held("rm data/.env");
        t.person(work);
        release_refuses(&t, "data/.env");
        assert_eq!(t.read("other/.env"), "KEY=1\n");
    }
}

/// The hold took a file away again from a folder that is now behind a link.
#[test]
fn e1_a_link_where_only_a_new_file_was() {
    let t = Project::new("e1-new");
    t.seed(&[("k/.env", "KEY=1\n"), ("data/x", "x\n")]);
    t.held("mv k/.env data/y; rm data/y");
    assert_eq!(t.read("k/.env"), "KEY=1\n");
    t.person("mv data other; ln -s other data");
    let before = tree_hash(&t.p);
    let o = t.saqta(&["release", "1"]);
    let said = String::from_utf8_lossy(&o.stderr);
    if !o.status.success() {
        assert!(said.contains("changed after automatic restore"), "{said}");
        assert_tree(&before, &t.p);
    }
}

// ------------------------------------------------- the required behavior

/// Point 1: with several newer paths, all are named, and nothing changes.
#[test]
fn p01_a_refusal_names_every_newer_path() {
    let t = Project::new("p01");
    t.agent("mkdir -p s/t; echo gen > s/t/g; echo two > s/two; mv s r");
    t.person("echo mine > r/t/m; echo mine >> r/two; mkdir r/mine");
    t.refuses(1, &["r/t/m", "r/two", "r/mine"]);
}

/// Point 2: the record says how each thing was at its last name.
#[test]
fn p02_the_record_has_the_last_names() {
    let t = Project::new("p02-record");
    t.seed(&[("b/f", "f\n")]);
    t.agent("mkdir -p s/t; echo g > s/t/g; echo x > s/t/gone; rm s/t/gone; mv s r; echo x >> b/f; mv b a; mv a c");
    let posts = fs::read_to_string(t.home().join("cmd/1/post.log")).unwrap();
    let posts: BTreeMap<String, Value> = posts
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .map(|post| (post["path"].as_str().unwrap().into(), post["state"].clone()))
        .collect();
    let at = |name: &str| posts.get(t.p.join(name).to_str().unwrap());
    for name in ["r", "r/t", "r/t/g", "c", "c/f"] {
        assert!(
            at(name).is_some_and(|state| state["size"].is_u64()),
            "{name}: {posts:?}"
        );
    }
    for name in ["r/t/gone", "s", "s/t/g", "b", "b/f", "a"] {
        assert_eq!(at(name), Some(&Value::Null), "{name}");
    }
}

/// Point 2: several renames and exchanges of the folders above a name.
#[test]
fn p02_names_are_followed_through_several_moves() {
    for work in [
        "echo mine > w/q/t/m",
        "echo mine >> w/q/t/g",
        "echo mine > w/q/t/gone",
    ] {
        let t = Project::new("p02");
        t.agent("mkdir -p s/t w; echo gen > s/t/g; echo x > s/t/gone; rm s/t/gone; mv s r; mv r w/q; mv w w2; mv w2 w");
        t.person(work);
        t.refuses(1, &[work.rsplit(' ').next().unwrap()]);
    }
    let t = Project::new("p02-exchange");
    if !python(&t.s) {
        return;
    }
    t.seed(&[("b/f", "f\n"), ("c/h", "h\n")]);
    let exchange = "python3 -c 'import ctypes; c=ctypes.CDLL(None); \
        assert c.renameat2(-100,b\"b\",-100,b\"c\",2)==0'";
    t.agent(&format!("echo x >> b/f; echo y >> c/h; {exchange}; mv c d"));
    t.person("echo mine >> d/f");
    t.refuses(1, &["d/f"]);
    let t = Project::new("p02-exchange-other");
    t.seed(&[("b/f", "f\n"), ("c/h", "h\n")]);
    t.agent(&format!("echo x >> b/f; echo y >> c/h; {exchange}; mv c d"));
    t.person("echo mine >> b/h");
    t.refuses(1, &["b/h"]);
    let t = Project::new("p02-exchange-alone");
    t.seed(&[("b/f", "f\n"), ("c/h", "h\n")]);
    let before = tree_hash(&t.p);
    t.agent(&format!("echo x >> b/f; echo y >> c/h; {exchange}; mv c d"));
    t.undo([1]);
    assert_tree(&before, &t.p);
}

/// Point 3: an undo made the folder again, and another undo did again.
#[test]
fn p03_a_folder_that_undos_made_again_several_times() {
    for person in [false, true] {
        let t = Project::new("p03");
        let before = tree_hash(&t.p);
        t.agent("mkdir -p a/b; echo g > a/b/g");
        if person {
            t.person("echo mine > a/b/m");
        }
        for id in [2, 3, 4] {
            t.agent("rm -r a");
            t.undo([id]);
        }
        t.agent("mv a z");
        t.undo([5]);
        if person {
            t.refuses(1, &["a/b/m"]);
        } else {
            t.undo([1]);
            assert_tree(&before, &t.p);
        }
    }
}

/// Point 3: a folder that the person made stands for none, also when an undo
/// looked at it, and also when a hold put a file into it.
#[test]
fn p03_a_folder_that_the_person_made_again() {
    let t = Project::new("p03-person");
    t.seed(&[("b/f", "f\n")]);
    t.agent("mkdir a; echo g > a/g");
    t.person("rm -r a; mkdir a; echo mine > a/g");
    t.agent("echo x > a/x");
    t.undo([2]);
    t.refuses(1, &["a", "a/g"]);
}

/// Point 4: newer work at any depth, and none in a folder that only changed.
#[test]
fn p04_a_folder_that_the_command_made_holds_only_its_own_names() {
    let t = Project::new("p04");
    let before = tree_hash(&t.p);
    t.agent("mkdir -p a/b/c; echo g > a/b/c/g; mkdir a/d; mv a/b/c a/d/c");
    t.agent("echo x > a/d/c/x; echo x > a/b/x");
    t.undo([2]);
    t.person("mkdir -p a/d/c/mine/deep; echo mine > a/d/c/mine/deep/m");
    t.refuses(1, &["a/d/c/mine"]);
    t.person("rm -r a/d/c/mine");
    t.agent("echo x > a/d/c/x");
    t.undo([3]);
    t.undo([1]);
    assert_tree(&before, &t.p);
}

/// Point 4: names are bytes. A name that the records write in another way is
/// still the command's own.
#[test]
fn p04_names_that_are_not_plain_text() {
    let t = Project::new("p04-bytes");
    let before = tree_hash(&t.p);
    let odd = r"n=$(printf 'o\tdd \n%%41\377x')";
    t.agent(&format!(
        "{odd}; mkdir -p \"s/$n\"; echo g > \"s/$n/$n\"; mv s r"
    ));
    t.person("echo x > r/x; rm r/x");
    t.agent(&format!("{odd}; echo x > \"r/$n/x\""));
    t.undo([2]);
    t.undo([1]);
    assert_tree(&before, &t.p);
    t.agent(&format!("{odd}; mkdir -p \"s/$n\"; mv s r"));
    t.person(&format!("{odd}; echo mine > \"r/$n/$n\""));
    let after = tree_hash(&t.p);
    let o = t.saqta(&["undo", "3"]);
    assert!(
        String::from_utf8_lossy(&o.stderr).contains(REFUSAL),
        "{}",
        text(&o)
    );
    assert_tree(&after, &t.p);
}

/// Point 5: the example. The person's file goes along with the folder.
#[test]
fn p05_a_file_in_a_folder_that_the_command_only_renamed() {
    let t = Project::new("p05");
    t.seed(&[("b/f", "f\n")]);
    t.agent("mv b u");
    t.person("echo A > u/.env");
    t.held("rm -rf u; mkdir u; echo q > u/z");
    t.undo([2, 1]);
    assert_eq!(t.read("b/.env"), "A\n");
    assert_eq!(t.read("b/f"), "f\n");
}

/// Sessions with nobody else at work. `held` ones end with a deletion that a
/// rule holds.
const ALONE: &[&[&str]] = &[
    &[
        "mkdir -p s/t; echo gen > s/t/g; mv s r",
        "echo x > r/t/x; rm r/t/g",
        "mv r w",
    ],
    &["mkdir -p r/t; echo gen > r/t/g", "mv r w; echo x > w/t/x"],
    &[
        "echo x >> b/f; mv b a",
        "echo y >> a/f; mv a c",
        "rm -rf c",
        "mkdir c; echo z > c/f",
    ],
    &[
        "cp -r b k; mv k m",
        "rm -rf m; mkdir m; echo q > m/q",
        "echo z >> m/q; mv m b/m",
    ],
    &[
        "rm -rf b; mkdir b; echo q > b/z",
        "echo w > b/f; ln -s f b/l",
        "mv b/l b/k; mv b y",
    ],
    &[
        "mv b/s/f b/s/g; mv b a",
        "mv a/s/g a/s/f; rm a/f",
        "rmdir b 2>/dev/null; mv a/s s; rmdir a",
    ],
    &[
        "python3 -c 'import os; os.truncate(\"b/f\",64); os.rename(\"b\",\"a\")'",
        "python3 -c 'import os; os.truncate(\"a/f\",3); os.rename(\"a\",\"c\")'",
        "rm c/f",
    ],
    &[
        "mkdir u; echo g > u/g; echo K=1 > u/h",
        "mv u v; echo A >> v/h",
        "rm -rf v",
        "mkdir v",
    ],
    // The second one changes k/s under a name that it only has in between.
    &["cp -r b k; rm -rf k/s; mkdir k/s", "mv k b/u; mv g b/u/s/g"],
    // Held.
    &[
        "mkdir u; echo g > u/g; mv b u/b",
        "rm -rf u; mkdir u; echo q > u/z",
    ],
    &["echo x >> b/f; mv b e; rm e/.env"],
    &[
        "echo x >> b/f; mv b e; rm e/.env; mv e h",
        "echo y >> h/f || echo y >> b/f",
    ],
    &[
        "mv b u",
        "rm -rf u; mkdir u; echo q > u/z",
        "mv u w; echo n > w/n",
    ],
];

fn alone(name: &str) -> Project {
    let t = Project::new(name);
    t.seed(&[
        ("b/f", "8 bytes\n"),
        ("b/s/f", "f\n"),
        ("b/.env", "KEY=1\n"),
        ("g", "g\n"),
    ]);
    t
}

/// Point 6: newest first, plain undos never refuse and give the exact tree.
#[test]
fn p06_undo_newest_first_gives_the_exact_tree() {
    let mut holds = 0;
    for commands in ALONE {
        let t = alone("p06");
        if !python(&t.s) {
            return;
        }
        let mut before = Vec::new();
        for command in *commands {
            before.push(tree_hash(&t.p));
            holds += usize::from(t.exec(command).status.code() == Some(77));
        }
        for (at, before) in before.iter().enumerate().rev() {
            t.undo([at as u64 + 1]);
            assert_tree(before, &t.p);
        }
    }
    assert!(holds >= 4, "{holds} holds");
}

/// Point 7 is part of every case above (`forced`). Here: several at once.
#[test]
fn p07_force_keeps_every_newer_version() {
    let t = Project::new("p07");
    t.agent("mkdir -p s/t; echo gen > s/t/g; echo two > s/two; mv s r");
    t.person("echo mine > r/t/m; echo changed >> r/two");
    let folder = t.forced(1, "mine\n");
    assert!(contents(&folder).contains(&"two\nchanged\n".to_owned()));
    assert!(!t.p.join("r").exists() && !t.p.join("s").exists());
}

/// Point 8: what a hold puts back in a folder that the command renamed.
#[test]
fn p08_a_hold_after_a_renamed_folder_works_as_before() {
    let t = alone("p08");
    let before = tree_hash(&t.p);
    t.held("echo x >> b/f; mv b e; rm e/.env");
    let env: Vec<_> = ["b/.env", "e/.env"]
        .iter()
        .filter(|n| t.p.join(n).exists())
        .collect();
    assert_eq!(env.len(), 1);
    t.undo([1]);
    assert_tree(&before, &t.p);
}

/// Point 9: records without the states at final names, as main made them.
#[test]
fn p09_a_record_without_the_states_at_final_names() {
    for (command, work, newer) in [
        (
            "mkdir -p s/t; echo gen > s/t/g; mv s r",
            "echo mine > r/t/m",
            "r/t/m",
        ),
        (
            "mkdir -p s/t; echo gen > s/t/g; mv s r",
            "echo mine >> r/t/g",
            "r/t/g",
        ),
        ("echo x >> b/f; mv b a", "echo mine >> a/f", "a/f"),
        ("echo x > b/n; mv b a", "echo mine >> a/n", "a/n"),
        ("mv b/s/f b/s/g; mv b a", "echo mine > a/s/f", "a/s/f"),
        (
            "mkdir -p w/x/y; mv w/x z; rmdir w",
            "echo mine > z/y/m",
            "z/y/m",
        ),
    ] {
        let t = alone("p09");
        t.agent(command);
        t.as_before_0074(1);
        t.person(work);
        t.refuses(1, &[newer]);
        // Without that work, undo gives the exact tree.
        let t = alone("p09-alone");
        let before = tree_hash(&t.p);
        t.agent(command);
        t.as_before_0074(1);
        t.undo([1]);
        assert_tree(&before, &t.p);
    }
}

/// Point 9: the undo of an earlier command moved the folder since.
#[test]
fn p09_a_record_without_states_after_an_earlier_undo() {
    for old in [false, true] {
        let t = Project::new("p09-moved");
        t.seed(&[("d/q/f", "f\n")]);
        t.agent("mv d e");
        t.agent("mkdir -p e/q/s/t; echo g > e/q/s/t/g; mv e/q/s e/q/r");
        if old {
            t.as_before_0074(2);
        }
        t.person("echo mine > e/q/r/t/m");
        t.undo([1]);
        assert_eq!(t.read("d/q/r/t/m"), "mine\n");
        t.refuses(2, &["d/q/r/t/m"]);
    }
}

/// Only the time of a folder changed: that is no work of anyone.
#[test]
fn p06_a_folder_whose_time_changed_does_not_stop_undo() {
    let t = alone("p06-time");
    let before = tree_hash(&t.p);
    t.agent("mkdir -p s/t; echo gen > s/t/g; mv s r; mv b/s b/t; mv b c");
    t.person("echo x > r/t/x; rm r/t/x; echo x > c/t/x; rm c/t/x");
    t.undo([1]);
    assert_tree(&before, &t.p);

    let t = Project::new("p06-clone-index");
    t.seed(&[("b/f", "f\n")]);
    t.person("git add -A; git -c user.name=a -c user.email=a@example.invalid commit -qm a");
    t.agent("git clone -q . c1; mv c1 c2");
    // A clone shares its object files, and git sets their time again.
    t.person("for o in .git/objects/??/*; do touch -c $o; done");
    t.person("cp c2/.git/index i; mv i c2/.git/index");
    t.undo([1]);
    assert!(!t.p.join("c2").exists());
}

/// Point 10: with nobody else at work, undo of a killed command works.
#[test]
fn p10_undo_of_a_killed_command() {
    for (name, files, command, ..) in CUT {
        let t = Project::new(&format!("p10-{name}"));
        t.seed(files);
        let before = tree_hash(&t.p);
        t.cut(command);
        t.undo([1]);
        assert_tree(&before, &t.p);
    }
}

/// Point 10: a program that went on writing to an open file looks like a
/// person who did.
#[test]
fn p10_a_killed_command_that_went_on_writing() {
    let t = Project::new("p10-writes");
    t.seed(&[("f", "f\n")]);
    std::thread::sleep(Duration::from_millis(50));
    t.cut_before("exec 3>>f; echo one >&3; sleep 0.1", "echo two >&3");
    assert_eq!(t.read("f"), "f\none\ntwo\n");
    t.refuses(1, &["f"]);
    t.forced(1, "f\none\ntwo\n");
    assert_eq!(t.read("f"), "f\n");
}

/// Point 10 with a file that grew without a kept copy: its first bytes come
/// from the grown file, but never from what a person wrote over it.
#[test]
fn p10_a_file_that_grew_before_the_kill() {
    for (command, name) in [
        ("python3 -c 'import os; os.truncate(\"b/f\",64)'", "b/f"),
        (
            "python3 -c 'import os; os.truncate(\"b/f\",64); os.rename(\"b\",\"a\")'",
            "a/f",
        ),
    ] {
        for work in ["", "over", "append"] {
            let t = alone("p10-grew");
            if !python(&t.s) {
                return;
            }
            let before = tree_hash(&t.p);
            t.cut(command);
            if work.is_empty() {
                t.undo([1]);
                assert_tree(&before, &t.p);
                continue;
            }
            let to = if work == "over" { "1<>" } else { ">>" };
            t.person(&format!("printf %07001d 7 {to} {name}"));
            t.refuses(1, &[name]);
            let mine = t.read(name);
            let o = t.saqta(&["undo", "1", "--force"]);
            let kept = contents(&t.home().join("q/main")).contains(&mine);
            let there = contents(&t.p).contains(&mine);
            assert!(kept || there, "{}", text(&o));
            let now = fs::read(t.p.join("b/f")).unwrap_or_default();
            assert!(
                !now.starts_with(b"0000") || now.len() > 7000,
                "{now:?}: {}",
                text(&o)
            );
        }
    }
}

/// Point 12: a killed and resumed undo leaves the same as one without a kill,
/// also for the undo after it.
#[test]
fn p12_a_killed_undo_leaves_the_same_record() {
    for person in [false, true] {
        let ends = [
            ("SAQTA_TEST_ABORT_UNDO_FINALIZE", 1),
            ("SAQTA_TEST_ABORT_UNDO_MARKED", 1),
        ];
        let steps = (1..100).map(|step| ("SAQTA_TEST_ABORT_AFTER", step));
        let mut kills = 0;
        for (point, value) in ends.into_iter().chain(steps) {
            let t = Project::new("p12");
            let before = tree_hash(&t.p);
            t.agent("mkdir -p a/b; echo g > a/b/g; mv a c");
            if person {
                t.person("echo mine > c/b/m");
            }
            let after = tree_hash(&t.p);
            t.agent("rm -r c/b/g; mv c d; rm -r d; mkdir d; echo x > d/x");
            let killed = t.killed(2, (point, &value.to_string()));
            if killed {
                t.ok(&["undo", "2", "--resume"]);
            }
            assert_tree(&after, &t.p);
            if person {
                t.refuses(1, &["c/b/m"]);
            } else {
                t.undo([1]);
                assert_tree(&before, &t.p);
            }
            if !killed {
                break;
            }
            kills += 1;
        }
        assert!((6..99).contains(&kills), "{kills} kills");
    }
}

/// Point 13: a rename makes a path longer than the kernel takes at once.
#[test]
fn p13_a_path_that_became_too_long() {
    let deep = vec!["d".repeat(190); 19].join("/");
    let long = "l".repeat(240);
    let command =
        format!("mkdir -p s/{deep} && echo g > s/{deep}/g && echo two > s/two && mv s {long}");
    let look = |t: &Project, script: &str| {
        let into = vec![format!("cd {}", "d".repeat(190)); 19].join(" && ");
        t.person(&format!("cd {long} && {into} && {script}"));
    };
    let t = Project::new("p13");
    assert!(
        t.p.as_os_str().len() + deep.len() < 4000,
        "the project's path is too long for this test"
    );
    t.agent(&command);
    look(&t, "test -f g");
    // Every other path has its state, and the command has its end.
    let shown = shown(&t.s, 1);
    assert_eq!(shown["status"], "finished");
    t.undo([1]);
    assert!(!t.p.join("s").exists() && !t.p.join(&long).exists());

    let t = Project::new("p13-newer");
    t.agent(&command);
    look(&t, "echo mine > m");
    let o = t.saqta(&["undo", "1"]);
    let said = String::from_utf8_lossy(&o.stderr);
    assert!(
        !o.status.success() && said.contains(REFUSAL),
        "{}",
        text(&o)
    );
    assert!(said.lines().any(|l| l.ends_with("/m")), "{}", text(&o));
    look(&t, "test -f m");
}

/// Point 13: Saqta could not read the state at one final name.
#[test]
fn p13_a_final_name_whose_state_is_unknown() {
    for (work, newer) in [
        ("true", None),
        ("echo mine >> r/t/g", Some("r/t/g")),
        ("echo mine >> r/two", Some("r/two")),
    ] {
        let mut t = Project::new("p13-unknown");
        let before = tree_hash(&t.p);
        t.s.env
            .insert("SAQTA_TEST_SNAPSHOT_FAIL".into(), "r/t/g".into());
        t.agent("mkdir -p s/t; echo gen > s/t/g; echo two > s/two; mv s r");
        t.s.env.remove(OsStr::new("SAQTA_TEST_SNAPSHOT_FAIL"));
        t.person(work);
        match newer {
            Some(newer) => t.refuses(1, &[newer]),
            None => {
                t.undo([1]);
                assert_tree(&before, &t.p);
            }
        }
    }
}

// --------------------------------------- found by the random sessions

/// An older version stands at another name of the file: undo 1 brought it
/// back there, and command 2 never had it.
#[test]
fn n1_another_name_of_a_file_holds_an_older_version() {
    for undo in [&["undo", "2"][..], &["undo", "2", "--force"]] {
        let t = Project::new("n1");
        t.seed(&[
            ("a/f", "in a/f\n"),
            ("a/.env", "A\n"),
            ("b/f", "in b/f\n"),
            ("b/s/f", "in b/s/f\n"),
        ]);
        let empty = "python3 -I -S -c 'import os; os.truncate(\"b/s/u/f\", 0)'";
        t.agent(&format!("mv -T a b/s/u; {empty}"));
        t.agent(empty);
        t.held("rm -rf b/s; mkdir b/s; echo t2 > b/s/f");
        t.ok(&["undo", "1", "--force"]);
        assert_eq!(t.read("a/f"), "in a/f\n");
        t.ok(&["undo", "3", "--force"]);
        let o = t.ok(undo);
        assert_eq!(t.read("a/f"), "in a/f\n", "{}", text(&o));
    }
}

const COPIED_AND_REMOVED: &str = "cp -rT a u; mv -T a u/u; rm -rf u";

/// Holds from here on are as an older Saqta made them: it took a new folder
/// away and said nothing of what had moved into it (decision 0048).
fn older_holds(t: &mut Project) {
    t.s.env.insert("SAQTA_TEST_OLDER_HOLD".into(), "1".into());
}

/// A project where the hold of a command took back its new folder `u`.
fn taken_away(name: &str, rest: &str) -> (Project, BTreeMap<Vec<u8>, u64>) {
    let mut t = Project::new(name);
    older_holds(&mut t);
    t.seed(&[("a/f", "in a/f\n"), ("a/.env", "A\n")]);
    let before = tree_hash(&t.p);
    t.held(&format!("{COPIED_AND_REMOVED}{rest}"));
    assert_tree(&before, &t.p);
    (t, before)
}

#[test]
fn n2a_files_made_in_a_folder_that_a_hold_took_away() {
    let (t, before) = taken_away("n2a", "");
    t.undo([1]);
    assert_tree(&before, &t.p);
}

#[test]
fn n2b_a_file_in_a_folder_that_the_command_made_again() {
    let (t, before) = taken_away("n2b", "; mkdir u; echo t1 > u/f");
    t.undo([1]);
    assert_tree(&before, &t.p);
}

/// Commands that a hold took a folder `u` away from, and that moved something
/// out of it or into it, or changed a file through a name in it.
const ACROSS: [&str; 9] = [
    "cp -rT a u; mv -T a u/u; mv u/f z; rm -rf u",
    "cp -rT a u; mv -T a u/u; rm -rf u; mkdir u; echo t1 > u/f; mv u/f z",
    "cp -rT a u; mv -T a u/u; rm -rf u; mkdir u; cp free u/n; mv u/n free",
    "cp -rT a u; mv -T a u/u; mkdir u/k; echo 1 > u/k/n; mv u/k k; echo 2 > k/m; rm -rf u",
    "cp -rT a u; mv -T a u/u; mv d u/d; mv u/d d2; rm -rf u",
    "mkdir u; mv g u/g; mv a u/a; rm -rf u",
    "mkdir u; mv d u/d; mv a u/a; rm -rf u",
    "mkdir -p u/v; ln g u/v/g; echo more >> u/v/g; mv a u/a; rm -rf u",
    "rm -rf a; mkdir a; echo 1 > a/n; mv a/n z; rm -rf a",
];

fn moved_across(name: &str, script: &str) -> (Project, BTreeMap<Vec<u8>, u64>) {
    let mut t = Project::new(name);
    older_holds(&mut t);
    held_across(t, script)
}

fn held_across(t: Project, script: &str) -> (Project, BTreeMap<Vec<u8>, u64>) {
    t.seed(&[
        ("a/f", "in a/f\n"),
        ("a/.env", "A\n"),
        ("d/one", "d1\n"),
        ("g", "g\n"),
        ("free", "free\n"),
    ]);
    // In a commit: the hold doesn't put them back.
    t.person(
        "git add d g && git -c user.name=n -c user.email=n@example.org \
         -c commit.gpgsign=false commit -qm one",
    );
    let before = tree_hash(&t.p);
    t.held(script);
    (t, before)
}

#[test]
fn n2_things_that_moved_across_the_border_of_the_folder() {
    for script in ACROSS {
        let (t, before) = moved_across("n2-across", script);
        t.undo([1]);
        assert_tree(&before, &t.p);
    }
}

/// Point 12: also when the undo is killed at any step.
#[test]
fn n2_a_killed_undo_across_the_border_of_the_folder() {
    for script in [ACROSS[0], ACROSS[1], ACROSS[5]] {
        for steps in 1.. {
            let (t, before) = moved_across("n2-killed", script);
            let steps = steps.to_string();
            let killed = t.killed(1, ("SAQTA_TEST_ABORT_AFTER", &steps));
            if killed {
                t.ok(&["undo", "1", "--resume"]);
            }
            assert_tree(&before, &t.p);
            if !killed {
                break;
            }
        }
    }
}

/// The hold was released: undo of the release and of the command, in both
/// orders.
#[test]
fn n2_a_release_in_between() {
    for script in [ACROSS[0], ACROSS[1], ACROSS[2], ACROSS[5]] {
        for order in [[2, 1], [1, 2]] {
            let (t, before) = moved_across("n2-release", script);
            t.ok(&["release", "1"]);
            t.undo(order);
            assert_tree(&before, &t.p);
        }
    }
}

/// A file from before the command that went away with the folder is no work
/// of the command: a plain undo says that it is missing. Only the hold of an
/// older Saqta leaves such a record.
#[test]
fn n2_a_file_from_before_that_went_with_the_folder() {
    let (t, _) = moved_across(
        "n2-before",
        "cp -rT a u; mv -T a u/u; rm -rf u; mkdir u; mv g u/g",
    );
    t.refuses(1, &["u/g"]);
}

/// A person's new file at the name of one that went with the folder.
#[test]
fn n2_a_persons_file_where_a_hold_took_a_folder_away() {
    for rest in ["", "; mkdir u; echo t1 > u/f"] {
        for name in ["u/f", "u/.env", "u/mine"] {
            for undo in [&["undo", "1"][..], &["undo", "1", "--force"]] {
                let (t, _) = taken_away("n2-person", rest);
                t.person(&format!("mkdir u; echo mine > {name}"));
                let mine = tree_hash(&t.p);
                let o = t.saqta(undo);
                assert_eq!(mine, tree_hash(&t.p), "{rest} {undo:?}: {}", text(&o));
            }
        }
    }
}

// ------------------------------------------------ the record of folders

const FOLDERS: &str = "undo-folders.log";

/// gc keeps the record as small as the commands that are left need it.
#[test]
fn folders_gc_keeps_the_record_small() {
    let t = Project::new("folders-gc");
    t.seed(&[("k/f", "f\n")]);
    let before = tree_hash(&t.p);
    t.agent("mkdir -p a/b; echo g > a/b/g");
    for id in 2..12 {
        t.agent("rm -r a k");
        t.undo([id]);
    }
    let lines = || {
        fs::read_to_string(t.home().join(FOLDERS))
            .unwrap()
            .lines()
            .count()
    };
    assert_eq!(lines(), 30);
    // A dry run changes nothing.
    t.ok(&["gc", "--dry-run"]);
    assert_eq!(lines(), 30);
    t.ok(&["gc"]);
    // One for each folder of the only command that can be undone.
    assert_eq!(lines(), 2);
    t.undo([1]);
    assert_tree(&before, &t.p);
    t.ok(&["gc"]);
    assert_eq!(lines(), 0);
}

/// A line that a full disk cut off says nothing and does not spoil the next.
#[test]
fn folders_a_line_that_was_cut_off() {
    use std::io::Write;
    let t = Project::new("folders-cut");
    let before = tree_hash(&t.p);
    t.agent("mkdir a; echo g > a/g");
    t.agent("rm -r a");
    t.undo([2]);
    let log = t.home().join(FOLDERS);
    let mut open = fs::OpenOptions::new().append(true).open(&log).unwrap();
    open.write_all(b"{\"new\":{\"dev\":1").unwrap();
    t.agent("rm -r a");
    t.undo([3, 1]);
    assert_tree(&before, &t.p);
    assert_eq!(fs::read_to_string(log).unwrap().lines().count(), 2);
}

// ------------------------------------------------------- another version

/// Records of one version read by another. `SAQTA_OLD_BIN` names a debug
/// build from before decision 0074.
fn old_build() -> Option<PathBuf> {
    let old = std::env::var_os("SAQTA_OLD_BIN").map(PathBuf::from);
    if old.is_none() {
        note("SKIP: SAQTA_OLD_BIN names no older build");
    }
    old
}

impl Project {
    /// Run one agent command or undo with the build `saqta`.
    fn with(&self, saqta: &Path, args: &[&str]) -> Output {
        std::thread::sleep(Duration::from_millis(10));
        let mut c = self.s.command(saqta);
        c.args(args).current_dir(&self.p);
        run(c)
    }
}

/// Run `commands` with one build and undo them newest first with another.
/// Returns how each undo ended and the tree after it.
fn made_and_undone(commands: &[&str], made: &Path, undone: &Path) -> Vec<(Option<i32>, bool)> {
    let t = alone("mixed");
    let mut before = Vec::new();
    for command in commands {
        before.push(tree_hash(&t.p));
        t.with(made, &["exec", "--session", "newer", "-c", command]);
    }
    let mut found = Vec::new();
    for (at, before) in before.iter().enumerate().rev() {
        let o = t.with(undone, &["undo", &(at + 1).to_string()]);
        found.push((o.status.code(), tree_hash(&t.p) == *before));
        if !o.status.success() {
            break;
        }
    }
    found
}

/// The sessions in `ALONE` whose folder a hold of the old build made again.
const HELD_BY_OLD: [usize; 4] = [2, 3, 9, 12];

/// Point 11, and the other way round.
#[test]
fn p11_records_of_an_older_build_and_for_it() {
    let Some(old) = old_build() else { return };
    let new = Path::new(BIN);
    let (mut better, mut refused) = (0, Vec::new());
    for (at, commands) in ALONE.iter().enumerate() {
        let its_own = made_and_undone(commands, &old, &old);
        let of_new = made_and_undone(commands, new, &old);
        assert_eq!(
            of_new, its_own,
            "the old build reads the new records: {commands:?}"
        );
        let of_old = made_and_undone(commands, &old, new);
        let all = vec![(Some(0), true); commands.len()];
        if of_old == all {
            better += usize::from(its_own != all);
        } else {
            refused.push(at);
        }
    }
    note(format!(
        "{better} sessions that only the new build undoes, {refused:?} refused"
    ));
    // There the hold of the old build made a folder again, and nothing says
    // for which one it stands. It could be the person's, as in A5.
    assert_eq!(refused, HELD_BY_OLD);
    // B1 and B2 refuse on records that the old build made.
    for (command, work, newer) in [
        (
            "mkdir -p s/t; echo gen > s/t/g; mv s r",
            "echo mine > r/t/m",
            "r/t/m",
        ),
        (
            "mkdir -p s/t; echo gen > s/t/g; mv s r",
            "echo mine >> r/t/g",
            "r/t/g",
        ),
        ("echo x >> b/f; mv b a", "echo mine >> a/f", "a/f"),
        ("echo x > b/n; mv b a", "echo mine >> a/n", "a/n"),
    ] {
        let t = alone("mixed-newer");
        assert_success(&t.with(&old, &["exec", "--session", "newer", "-c", command]));
        t.person(work);
        t.refuses(1, &[newer]);
    }
}

// --------------------------------------------------- undo of a release

/// A hold that was released: command 2 put a whole new `data` in place.
/// Returns the tree from before the release.
fn released(name: &str, more: &str) -> (Project, BTreeMap<Vec<u8>, u64>) {
    let t = Project::new(name);
    for folder in ["data", "new"] {
        for file in [".env", "s/f1", "s/f2", "s/t/g", "top"] {
            t.seed(&[(&format!("{folder}/{file}"), folder)]);
        }
    }
    t.person(&format!("mkdir new/empty; echo older > older; {more}"));
    t.held("rm -rf data; mv new data");
    let before = tree_hash(&t.p);
    t.ok(&["release", "1"]);
    assert_eq!(t.read("data/s/f1"), "new");
    (t, before)
}

/// Take what the record of the release has below its folders out of it.
fn without_entries_below(t: &Project) {
    let path = t.home().join("cmd/2/recovered-post.json");
    let mut posts: Vec<Value> = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let all = posts.len();
    let folder = format!("{}/", encoded_path(&t.p.join("data")));
    posts.retain(|post| !post["path"].as_str().unwrap().starts_with(&folder));
    assert!(posts.len() < all, "no entries below the folder");
    fs::write(path, serde_json::to_vec(&posts).unwrap()).unwrap();
}

/// What the person does in the released folder, the path that is newer then,
/// and a content that only `--force` moves away.
const IN_RELEASED: [(&str, &str, &str); 4] = [
    ("echo mine >> data/s/f1", "data/s/f1", "newmine\n"),
    ("echo mine > data/top", "data/top", "mine\n"),
    ("echo mine > data/s/mine", "data/s/mine", "mine\n"),
    (
        "mkdir data/s/m; echo mine > data/s/m/x",
        "data/s/m",
        "mine\n",
    ),
];

#[test]
fn release_with_newer_work_below_its_folder() {
    for old_record in [false, true] {
        for (work, newer, content) in IN_RELEASED {
            let (t, before) = released("below", ":");
            if old_record {
                without_entries_below(&t);
            }
            t.person(work);
            t.refuses(2, &[newer]);
            t.forced(2, content);
            assert_tree(&before, &t.p);
        }
    }
}

#[test]
fn release_with_a_missing_an_older_or_a_replaced_entry() {
    for (work, newer) in [
        ("rm data/s/f1", "data/s/f1"),
        ("rm -r data/s", "data/s"),
        ("mv older data/s/", "data/s/older"),
        ("mv data/s/f1 data/s/f3", "data/s/f3"),
        ("mkdir data/s/m", "data/s/m"),
        ("rm data/s/f1; mkdir data/s/f1", "data/s/f1"),
        ("rm -r data/s; echo mine > data/s", "data/s"),
        ("rm data/top; ln -s older data/top", "data/top"),
        (
            "rm -r data/s; mkdir data/s; cp -p older data/s/f1",
            "data/s",
        ),
        ("mv older data/empty/", "data/empty/older"),
    ] {
        let (t, _) = released("below-other", ":");
        t.person(work);
        t.refuses(2, &[newer]);
    }
    // Without a recorded state, a file from before that moved in directly.
    let (t, _) = released("below-moved-in", ":");
    without_entries_below(&t);
    t.person("mv older data/");
    t.refuses(2, &["data/older"]);
}

#[test]
fn release_whose_folder_only_has_another_time() {
    for old_record in [false, true] {
        for work in [
            ":",
            "touch data data/s data/s/t data/empty",
            "echo x > data/x; rm data/x; mkdir data/s/x; rmdir data/s/x",
        ] {
            let (t, before) = released("below-time", ":");
            if old_record {
                without_entries_below(&t);
            }
            t.person(work);
            t.undo([2]);
            assert_tree(&before, &t.p);
        }
    }
}

#[test]
fn release_and_a_later_command_in_its_folder_that_was_undone() {
    for old_record in [false, true] {
        for later in [
            "echo agent >> data/s/f1; echo agent > data/new; mkdir data/s/m; echo a > data/s/m/x; rm data/top data/s/f2",
            "sed -i s/new/agent/ data/s/f1; rm -r data/s/t; mv data/top data/s/top",
            "mv data/s data/r; rm -r data/r/t; mkdir data/s; echo a > data/s/f1",
            "mv data moved; echo a > moved/s/f1; rm moved/top",
        ] {
            let (t, before) = released("below-later", ":");
            let all = tree_hash(&t.p);
            if old_record {
                without_entries_below(&t);
            }
            // Without recorded states only a clearly later time says so.
            t.person(":");
            t.agent(later);
            t.refuses(2, &[]);
            t.undo([3]);
            assert_tree(&all, &t.p);
            t.undo([2]);
            assert_tree(&before, &t.p);
            t.undo([1]);
        }
    }
}

/// Git only refreshes the index of a repository in the folder, and an undo
/// left objects there.
/// `before` runs, then a held command. The undos of both the release and the
/// held command work. Returns what was there before the held command.
fn undone_release(name: &str, before: &[Step], held: &str) -> (Project, u64) {
    let t = Project::new(name);
    t.seed(&[("b/.env", "b"), ("b/f", "b"), ("a/f", "a"), ("a/s/f", "a")]);
    t.person(":");
    let mut agents = 0;
    for step in before {
        match step {
            Step::Agent(script) => {
                t.agent(script);
                agents += 1;
            }
            Step::Person(script) => t.person(script),
        }
    }
    let id = agents + 1;
    let tree = tree_hash(&t.p);
    t.held(held);
    t.ok(&["release", &id.to_string()]);
    t.undo([id + 1, id]);
    assert_tree(&tree, &t.p);
    (t, agents)
}

enum Step {
    Agent(&'static str),
    Person(&'static str),
}
use Step::{Agent, Person};

/// The release keeps copies of folders, and its undo puts them there. They
/// stand for the folders of the earlier commands.
#[test]
fn release_of_folders_that_earlier_commands_moved() {
    for (before, held) in [
        (&[Agent("mv a b/u")][..], "rm -rf b; echo t > f"),
        (
            &[Agent("rm a/f"), Agent("mv b u")],
            "mv u/f a/.env; mv u v; rm v/.env",
        ),
        (
            &[Agent("mkdir -p b/n/m; mv a b/n/m/a")],
            "rm -rf b; echo t > f",
        ),
        (
            &[Agent("mv a b/u"), Agent("mv b/u/s b/s")],
            "mv b c; rm c/.env",
        ),
    ] {
        let (t, agents) = undone_release("release-moved", before, held);
        for id in (1..=agents).rev() {
            t.ok(&["undo", &id.to_string()]);
        }
        let mut files: Vec<_> = tree_hash(&t.p)
            .into_keys()
            .map(|name| String::from_utf8(name).unwrap())
            .filter(|name| !name.is_empty() && !name.starts_with(".git"))
            .collect();
        files.sort();
        assert_eq!(
            files,
            ["a", "a/f", "a/s", "a/s/f", "b", "b/.env", "b/f"],
            "{held}"
        );
    }
}

const MADE_W: Step = Agent("mkdir -p w/k; echo gen > w/g; echo gen > w/k/g");

/// What a person had there before the release is in the copy too. It stays
/// newer than the earlier commands.
#[test]
fn release_with_a_persons_work_from_before_it() {
    let held = "rm -rf w; echo t > f";
    for (before, held, newer) in [
        (
            &[MADE_W, Person("echo mine > w/k/mine; echo s > w/.env")],
            held,
            "w/k/mine",
        ),
        (
            &[MADE_W, Person("echo mine >> w/k/g; echo s > w/.env")],
            held,
            "w/k/g",
        ),
        (
            &[
                Agent("mv a b/u"),
                Person("mv b/u z; mkdir b/u; echo mine > b/u/m"),
            ],
            "rm -rf b; echo t > f",
            "b/u",
        ),
        // The command moved the folder, and has no list of what was in it.
        (
            &[Agent("mv a b/u"), Person("echo mine > b/u/mine")],
            "rm -rf b; echo t > f",
            "b/u",
        ),
        (
            &[Agent("mv a b/u"), Person("echo mine >> b/u/s/f")],
            "rm -rf b; echo t > f",
            "b/u",
        ),
        (
            &[
                Agent("mv a b/u"),
                Person("mkdir b/u/s/m; echo mine > b/u/s/m/x"),
            ],
            "rm -rf b; echo t > f",
            "b/u",
        ),
    ] {
        let (t, _) = undone_release("release-persons", before, held);
        let o = t.saqta(&["undo", "1"]);
        assert_eq!(o.status.code(), Some(125), "{}", text(&o));
        t.refuses(1, &[newer]);
    }
}

/// A hold brings no empty folder back, so the copy has none. The undo of the
/// held command makes it again, and it goes where the folder around it goes.
#[test]
fn release_with_a_persons_empty_folder_from_before_it() {
    let before = [Agent("mv a b/u"), Person("mkdir b/u/s/mine")];
    let (t, _) = undone_release("release-empty", &before, "rm -rf b; echo t > f");
    t.undo([1]);
    assert!(t.p.join("a/s/mine").is_dir());
}

/// The person works in the folders between the release and its undo.
#[test]
fn release_with_a_persons_work_before_its_undo() {
    for work in [
        "mkdir -p w/k; echo mine > w/k/mine",
        "mkdir -p w/k; echo mine >> w/k/g",
    ] {
        for held_too in [true, false] {
            let t = Project::new("release-between");
            t.agent("mkdir -p w/k; echo gen > w/g; echo gen > w/k/g");
            t.person("echo s > w/.env");
            t.held("rm -rf w; echo t > f");
            t.ok(&["release", "2"]);
            t.person(work);
            t.refuses(3, &["w"]);
            let recovery = t.forced(3, "mine\n");
            if held_too {
                t.undo([2]);
            }
            let before = tree_hash(&t.p);
            let o = t.saqta(&["undo", "1"]);
            assert_eq!(o.status.code(), Some(125), "{}", text(&o));
            assert_tree(&before, &t.p);
            assert_eq!(t.read("w/.env"), "s\n");
            assert!(contents(&recovery).iter().any(|c| c == "mine\n"));
        }
    }
}

#[test]
fn release_with_a_repository_in_its_folder() {
    let git = "git -c user.name=n -c user.email=n@example.invalid";
    let (t, before) = released(
        "below-git",
        &format!("cd new/s; git init -q; git add -A; {git} commit -qm new"),
    );
    t.agent(&format!(
        "cd data/s; echo w > w; git add w; {git} commit -qm w"
    ));
    t.undo([3]);
    t.person("cd data/s; git read-tree HEAD");
    let o = t.ok(&["undo", "2"]);
    assert!(
        String::from_utf8_lossy(&o.stdout).contains("displaced versions kept"),
        "{}",
        text(&o)
    );
    assert_tree(&before, &t.p);
}

// ------------------------------- what moved into a folder that a hold takes

/// Hold `script`: `notes` and `k` are there again, wherever `found` says, and
/// the plain undo gives the exact old tree.
fn moved_into_a_new_folder(script: &str, committed: bool, back: &[&str], told: &[&str]) {
    let t = Project::new("into");
    t.seed(&[
        ("a/f", "in a/f\n"),
        ("a/.env", "A\n"),
        (".env", "KEY=1\n"),
        ("notes", "notes\n"),
        ("k/n", "n\n"),
        ("k/m/o", "o\n"),
    ]);
    if committed {
        // Then no rule holds these for themselves.
        t.person(
            "git add -f a/f notes k && git -c user.name=n -c user.email=n@example.org \
             -c commit.gpgsign=false commit -qm one",
        );
    }
    let before = tree_hash(&t.p);
    std::thread::sleep(Duration::from_millis(10));
    let o = t.exec(script);
    assert_eq!(o.status.code(), Some(77), "{script}: {}", text(&o));
    for (name, content) in [("notes", "notes\n"), ("k/n", "n\n"), ("k/m/o", "o\n")] {
        let found = back.iter().any(|at| {
            let at = t.p.join(at);
            fs::read_to_string(at.join(name)).is_ok_and(|now| now == content)
        });
        assert!(found, "{script}: {name} is gone: {}", text(&o));
    }
    let said = String::from_utf8_lossy(&o.stderr);
    for name in told {
        assert!(said.contains(name), "{script}: {name}: {said}");
    }
    t.undo([1]);
    assert_tree(&before, &t.p);
}

#[test]
fn c_what_moved_into_a_new_folder_comes_back_with_the_hold() {
    const START: &str = "mkdir u; mv a u/a; rm -rf u; mkdir u; ";
    for committed in [false, true] {
        let moved = |script: &str, told: &[&str]| {
            moved_into_a_new_folder(script, committed, &["."], told);
        };
        moved(&format!("{START}mv notes u/notes"), &["notes"]);
        moved(&format!("{START}mv k u/k"), &[" k,"]);
        moved(
            &format!("{START}mkdir -p u/v; mv notes u/v/notes"),
            &["notes"],
        );
        moved(
            &format!("{START}echo g > u/gen; mv notes u/notes"),
            &["notes"],
        );
        moved(
            "mkdir u; mv .env u/; mv notes u/; rm -rf u; mkdir u; mv k u/k",
            &["notes"],
        );
        moved(&format!("{START}ln notes u/notes; rm notes"), &["notes"]);
        // Through other names of the file, and in several steps.
        moved(
            &format!("{START}ln notes x; rm notes; ln x u/n; rm x"),
            &["notes"],
        );
        moved(
            &format!("{START}mv k u/k; mv u/k/n u/n; mv notes u/k/notes; echo more >> u/k/notes"),
            &["notes"],
        );
        moved(
            &format!("{START}ln notes u/n; rm notes; mv u/n u/n2; echo new > notes"),
            &["notes"],
        );
        moved_into_a_new_folder(
            "mkdir -p p/q; mv a p/q/a; mv notes p/notes; rm -rf p/q; mkdir p/q; mv k p/q/k",
            committed,
            &[".", "p"],
            &["k"],
        );
    }
}

/// Everything that crosses the border of such a folder, with today's holds.
#[test]
fn c_things_that_moved_across_the_border_are_part_of_the_hold() {
    for script in ACROSS
        .into_iter()
        .chain(["cp -rT a u; mv -T a u/u; rm -rf u; mkdir u; mv g u/g"])
    {
        for order in [&[1][..], &[2, 1], &[1, 2]] {
            // Undo of the older one first refuses here, now as before: the
            // release took the folder away that the hold's files were in.
            if script == ACROSS[8] && order == [1, 2] {
                continue;
            }
            let (t, before) = held_across(Project::new("c-across"), script);
            // A change through a link is one to `g`, which stays in place.
            assert!(t.read("g").starts_with("g\n"), "{script}");
            assert_eq!(t.read("d/one"), "d1\n", "{script}");
            if order.len() > 1 {
                t.ok(&["release", "1"]);
            }
            t.undo(order.iter().copied());
            assert_tree(&before, &t.p);
        }
    }
}

/// A folder from before that the command made again still stands, with what
/// moved into it (decision 0069).
#[test]
fn c_a_folder_from_before_that_was_made_again_keeps_what_moved_in() {
    let t = Project::new("c-again");
    t.seed(&[("a/f", "f\n"), ("a/.env", "A\n"), ("notes", "notes\n")]);
    let before = tree_hash(&t.p);
    t.held("rm -rf a; mkdir a; mv notes a/notes");
    assert_eq!(t.read("a/notes"), "notes\n");
    assert_eq!(t.read("a/.env"), "A\n");
    t.undo([1]);
    assert_tree(&before, &t.p);
}

/// A small project with `.env` ignored and all but `notes` committed.
fn mixed(name: &str) -> Project {
    let t = Project::new(name);
    t.seed(&[(".gitignore", ".env\n")]);
    for name in ["a/f", "b/f", "b/s/f", "b/s/k", "f", "k/n", "d/one"] {
        t.seed(&[(name, &format!("in {name}\n"))]);
    }
    t.person(
        "git add -A && git -c user.name=n -c user.email=n@example.org \
         -c commit.gpgsign=false commit -qm start",
    );
    t.seed(&[("a/.env", "A\n"), ("k/.env", "K\n"), ("notes", "notes\n")]);
    t
}

/// `script` is held. Then every file from before is there with its content, and
/// the message names `told`. A plain undo gives the old tree.
fn hold_loses_nothing(script: &str, told: &[&str]) -> Project {
    let t = mixed("c-loses");
    let before = tree_hash(&t.p);
    let files = contents(&t.p);
    let o = t.exec(script);
    let said = text(&o);
    assert_eq!(o.status.code(), Some(77), "{script}: {said}");
    let there = contents(&t.p);
    for file in files.iter().filter(|c| c.len() < 20) {
        assert!(there.contains(file), "{script}: {file:?} is gone: {said}");
    }
    for name in told {
        assert!(said.contains(name), "{script}: {name} isn't named: {said}");
    }
    let undone = t.saqta(&["undo", "1"]);
    assert!(undone.status.success(), "{script}: {}", text(&undone));
    assert_tree(&before, &t.p);
    t
}

/// A folder that a hold takes away can have had the same name before. The
/// folder above it was renamed, so it doesn't stand (decision 0069).
#[test]
fn c_what_moved_into_a_folder_made_again_below_a_renamed_one() {
    const AGAIN: &str = "mv b u; mv a u/s/; rm -rf u/s; mkdir u/s; ";
    let again = |last: &str, told: &[&str]| {
        hold_loses_nothing(&format!("{AGAIN}{last}"), told);
    };
    // The session of seed 6038740065658047701.
    hold_loses_nothing(
        "mv -T b u; mv -T a u/s/u; rm -rf u/s; mkdir u/s; echo t > u/s/f",
        &["u/s"],
    );
    again("echo t > u/s/new", &["u/s"]);
    again("mv notes u/s/notes", &["notes"]);
    again("mv k u/s/k", &["k"]);
    again("mv f u/s/f", &["u/s"]);
    hold_loses_nothing(
        "mkdir -p v/s; mv a/.env v/s/; rm -rf v/s; cp -r k v/s; mv notes v/s/",
        &["notes"],
    );
    hold_loses_nothing(
        "mkdir -p u/s; mv k u/s/; rm -rf u/s; mkdir -p u/s/n; mv notes u/s/; mv notes u/",
        &["notes"],
    );
}

/// A hold that takes a link away gives the file its other names back.
#[test]
fn c_the_last_name_of_a_file_from_before_stays() {
    for script in [
        "mv k w; rm -rf w; mkdir k; ln notes k/l; rm notes",
        "mv b u; mv a u/s/a; rm -rf u/s; cp -r k u/s; ln notes u/s/l; rm notes",
        // Another file has the name now.
        "mv k w; rm -rf w; mkdir k; ln notes k/l; echo new > x; mv x notes",
        // Through a third name, and through a folder that moved.
        "mv k w; rm -rf w; mkdir k; ln notes x; rm notes; ln x k/l; rm x",
        "mv k w; rm -rf w; mkdir k; mv notes d/m; ln d/m k/l; rm d/m",
        "mkdir w; mv k/.env w/; rm -rf w; mkdir w; ln notes w/l; rm notes; mv w k/w",
        // The link itself has the name that goes back.
        "rm k/.env; ln notes k/.env; rm notes",
        "rm k/.env; ln notes x; rm notes; mv x k/.env",
        "rm -rf k; ln notes k; rm notes",
    ] {
        let t = hold_loses_nothing(script, &["notes"]);
        assert_eq!(t.read("notes"), "notes\n", "{script}");
    }
}

/// Without a rename above it, such a folder stands (decision 0069).
#[test]
fn c_a_folder_made_again_keeps_the_commands_new_files() {
    let t = mixed("c-stands");
    let before = tree_hash(&t.p);
    t.held("mv -T a b/s/u; rm -rf b/s; mkdir b/s; echo t > b/s/f");
    assert_eq!(t.read("b/s/f"), "t\n");
    assert_eq!(t.read("a/.env"), "A\n");
    t.undo([1]);
    assert_tree(&before, &t.p);
}

// ---------------------- the folder of something that has to go back is gone

/// `(command, person, folder)`: the person removes `folder`, which the
/// command only renamed with a folder above it.
const FOLDER_GONE: [(&str, &str, &str); 6] = [
    ("rm b/s/t/f; mv b u", "rm -r u/s/t", "u/s/t"),
    ("rm b/s/t/f; mv b u", "rm -r u/s", "u/s"),
    ("mv b/s/f b/g; mv b u", "rm -r u/s", "u/s"),
    ("mv b/s/t b/w; mv b u", "rm -r u/s", "u/s"),
    ("mv b/s/t/f b/s/g; mv b u; mv u v", "rm -r v/s/t", "v/s/t"),
    (
        "rm b/s/t/f; mv b u",
        "rm -r u/s/t; echo mine > u/s/t",
        "u/s/t",
    ),
];

/// Each name with its kind, its bits and its content, without those of git.
/// The times of two runs of a command differ.
fn plain_tree(p: &Path) -> BTreeMap<PathBuf, (u32, Option<Vec<u8>>)> {
    let mut found = BTreeMap::new();
    let mut open = vec![p.to_owned()];
    while let Some(folder) = open.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let kind = fs::symlink_metadata(&path).unwrap();
            if path == p.join(".git") {
                continue;
            }
            let content = (!kind.is_dir()).then(|| fs::read(&path).unwrap());
            let name = path.strip_prefix(p).unwrap().to_owned();
            found.insert(name, (kind.permissions().mode(), content));
            if kind.is_dir() {
                open.push(path);
            }
        }
    }
    found
}

/// The hold of `script` takes nothing out of the project and says at which
/// other names it changed something. A plain undo gives the old tree. So does
/// one after a release and its undo, and those are exact too.
fn hold_and_back(setup: &str, script: &str, told: &[&str]) {
    let alone = hold_ready(setup);
    let old = contents(&alone.p);
    alone.person(script);
    let kept = contents(&alone.p);
    let start = || {
        let t = hold_ready(setup);
        let before = tree_hash(&t.p);
        let o = t.exec(script);
        let said = text(&o);
        assert_eq!(o.status.code(), Some(77), "{script}: {said}");
        let there = contents(&t.p);
        for file in kept
            .iter()
            .filter(|c| c.starts_with("in ") || *c == "notes\n")
        {
            let lost = old.contains(file) && !there.contains(file);
            assert!(!lost, "{script}: {file:?} is gone: {said}");
        }
        assert_eq!(t.read("a/.env"), "A\n", "{script}");
        let sentence = said.split("Also put back").skip(1).collect::<String>();
        let sentence = sentence.split('\n').next().unwrap_or_default().to_owned();
        for name in told {
            let mut words = sentence.split([' ', ',']);
            let named = words.any(|word| word.trim_end_matches('.') == *name);
            assert!(named, "{script}: {name} isn't named: {said}");
        }
        assert_eq!(told.is_empty(), sentence.is_empty(), "{script}: {said}");
        assert!(said.lines().count() <= 8, "{script}: {said}");
        let show = t.ok(&["show", "1"]);
        let show = String::from_utf8_lossy(&show.stdout).into_owned();
        let also = show.lines().find(|line| line.starts_with("also put back"));
        for name in told {
            let path = encoded_path(&t.p.join(name));
            assert!(
                also.is_some_and(|line| line.contains(&path)),
                "{name}: {show}"
            );
        }
        (t, before)
    };
    let (t, before) = start();
    let undone = t.saqta(&["undo", "1"]);
    assert!(undone.status.success(), "{script}: {}", text(&undone));
    assert_tree(&before, &t.p);

    let (t, before) = start();
    let after = tree_hash(&t.p);
    t.ok(&["release", "1"]);
    assert_eq!(plain_tree(&t.p), plain_tree(&alone.p), "{script}");
    t.undo([2]);
    assert_tree(&after, &t.p);
    t.undo([1]);
    assert_tree(&before, &t.p);
}

fn hold_ready(setup: &str) -> Project {
    let t = mixed("c-back");
    t.person(setup);
    t
}

/// The content of a held file goes back in place, so it changes at every name
/// of the file, whichever one the command wrote through (decision 0048).
#[test]
fn c_every_name_of_a_written_file_is_part_of_the_hold() {
    let held = |script: &str, told: &[&str]| hold_and_back("true", script, told);
    held("ln a/.env u; echo new > u; rm -f a/.env", &["u"]);
    held("ln a/.env u; echo new >> u; rm -f a/.env", &["u"]);
    held("ln a/.env u; echo new > u", &["u"]);
    held("ln a/.env u; echo new > a/.env; rm -f a/.env", &["u"]);
    held("ln a/.env u; ln u w; echo new > w; rm -f a/.env u", &["w"]);
    held(
        "cp -l a/.env u; echo new > a/.env; mv a/.env b/.env",
        &["u"],
    );
    held("ln a/.env u; echo new >> a/.env; rm -rf a", &["u"]);
    // The hold takes these names away with what the command did to them.
    held(
        "ln a/.env u; echo new > u; mv u w; rm -f a/.env",
        &["u", "w"],
    );
    held("ln a/.env u; rm -f a/.env; echo new > u", &["u"]);
    held("mv a/.env u; echo new > u", &[]);
    // In a folder that moved, and with another file at the old name.
    held("ln a/.env b/l; echo new > b/l; mv b c; rm a/.env", &["c/l"]);
    held("ln a/.env u; echo new > u; cp f x; mv x a/.env", &["u"]);
}

/// The log has no word of a link that the command never used.
#[test]
fn c_a_link_from_before_is_part_of_the_hold() {
    let held = |script: &str| hold_and_back("ln a/.env b/s/l", script, &["b/s/l"]);
    held("echo new > a/.env; rm a/.env");
    held("echo new > a/.env; mv a/.env b/");
    // One outside the project keeps it from no other name.
    let script = "echo new > a/.env; rm a/.env";
    hold_and_back("ln a/.env ../l; ln a/.env b/s/l", script, &["b/s/l"]);
}

/// What the person changes after the hold stops the undo of a command that
/// left one of the names.
#[test]
fn c_a_change_to_a_name_of_a_held_file_is_newer_work() {
    for script in [
        "ln a/.env u; echo new > u; rm -f a/.env",
        "ln a/.env u; echo new > u",
        "ln a/.env u; echo new > a/.env; rm -f a/.env",
        "cp -l a/.env u; echo new > a/.env; mv a/.env b/.env",
        "ln a/.env u; echo new >> a/.env; rm -rf a",
    ] {
        for edit in [
            "echo mine >> u",
            "echo mine >> a/.env",
            "echo mine > t; mv t u",
        ] {
            let t = hold_ready("true");
            t.held(script);
            t.person(edit);
            t.refuses(1, &["u"]);
            assert!(t.read("u").contains("mine"), "{script}");
        }
        // Nothing is left to undo at `a/.env`: the hold did it.
        let t = hold_ready("true");
        t.held(script);
        t.person("echo mine > t; mv t a/.env");
        t.undo([1]);
        assert_eq!(t.read("a/.env"), "mine\n", "{script}");
    }
}

/// A copy that a hold takes away can be all that is left of a file.
#[test]
fn c_the_original_of_a_copy_goes_back_with_the_hold() {
    let again = |last: &str, told: &[&str]| {
        let script = format!("mkdir w; mv a w/; rm -rf w; mkdir w; {last}");
        hold_and_back("true", &script, told);
    };
    again("cp notes w/n; rm notes", &["notes"]);
    again("cp f w/f; rm f", &["f"]);
    again("cat f > w/f; rm f", &["f"]);
    again("cp -r k w; rm k/n", &["k/n"]);
    // Overwritten, replaced or longer than before.
    again("cp notes w/e; echo z > notes", &["notes"]);
    again("cp notes w/e; cp f notes; rm f", &["notes"]);
    again("cp notes w/e; mv f notes", &["notes"]);
    again("cp notes w/e; echo z >> notes", &["notes"]);
    // Moved before it was deleted, and one with another name.
    again("cp notes w/e; mv notes x; rm x", &["notes", "x"]);
    again("cp notes w/e; ln notes x; echo z > notes", &["notes", "x"]);
    // The copy moved in its folder, and the original went with its own.
    again(
        "cp -r b w; mv w/b w/c; rm -rf b",
        &["b/f", "b/s/f", "b/s/k"],
    );
    // Two files with the same bytes.
    let script = "mkdir w; mv a w/; rm -rf w; mkdir w; cp f w/f; rm f g";
    hold_and_back("cp f g", script, &["f", "g"]);
    // What stood in the copy's place was the held file itself.
    hold_and_back("true", "cp notes a/.env; rm notes", &["notes"]);
    // One goes back, so the next copy goes away.
    let chain = "cp notes a/.env; cp f notes; cp k/n f; rm k/n";
    hold_and_back("true", chain, &["f", "k/n", "notes"]);
    // The shrunk session of the random test.
    let session = "mkdir -p w; mv a w/; mv -T w gone; rm -rf gone; cp -rT b w; rm -rf b/s";
    hold_and_back("true", session, &["b/s/f", "b/s/k"]);
}

/// Another file, an empty one, or one that is still there stays as the command
/// left it.
#[test]
fn c_only_the_original_of_a_copy_goes_back() {
    for last in [
        "echo in g > w/n; rm f",
        "touch w/n; rm empty",
        "cp notes w/n",
        "sed s/in/IN/ f > w/f; rm f",
    ] {
        let t = hold_ready("touch empty");
        let script = format!("mkdir w; mv a w/; rm -rf w; mkdir w; {last}");
        let o = t.exec(&script);
        assert_eq!(o.status.code(), Some(77), "{script}: {}", text(&o));
        assert!(
            !text(&o).contains("Also put back"),
            "{script}: {}",
            text(&o)
        );
        for name in ["f", "empty"] {
            let stays = !last.contains(&format!("rm {name}"));
            assert_eq!(t.p.join(name).exists(), stays, "{script}");
        }
    }
    // Git's own files and those that tools rebuild. The clone has the old
    // commit under the name of the branch.
    let t = hold_ready("mkdir dist; echo built > dist/x");
    let commit = "git -c user.name=n -c user.email=n@example.org \
                  -c commit.gpgsign=false commit --allow-empty -qm second";
    t.held(&format!(
        "mkdir w; mv a w/; rm -rf w; git clone -q . w; {commit}; cp dist/x w/x; rm dist/x"
    ));
    assert!(!t.p.join("w").exists() && !t.p.join("dist/x").exists());
    t.person("test $(git rev-list --count HEAD) = 2 && git --no-optional-locks fsck");
}

fn folders_in_folders(name: &str) -> Project {
    let t = Project::new(name);
    t.seed(&[
        ("a/f", "in a/f\n"),
        ("b/f", "in b/f\n"),
        ("b/s/f", "in b/s/f\n"),
        ("b/s/t/f", "in b/s/t/f\n"),
    ]);
    t
}

#[test]
fn e_a_folder_that_is_gone_refuses_before_anything_changes() {
    for (command, work, folder) in FOLDER_GONE {
        let t = folders_in_folders("gone");
        t.agent(command);
        t.person(work);
        t.refuses(1, &[folder]);
        assert!(!t.home().join("cmd/1/undo-in-progress").exists());
    }
}

#[test]
fn e_force_makes_the_folder_that_is_gone() {
    for (command, work, _) in FOLDER_GONE {
        let t = folders_in_folders("gone-force");
        let before = tree_hash(&t.p);
        t.agent(command);
        t.person(work);
        if work.contains("mine") {
            t.forced(1, "mine\n");
        } else {
            t.ok(&["undo", "1", "--force"]);
        }
        // What the command took away is there again, at its old name.
        let after = tree_hash(&t.p);
        let taken = if command.contains("b/s/f") {
            "b/s/f"
        } else {
            "b/s/t/f"
        };
        assert_eq!(t.read(taken), format!("in {taken}\n"));
        let new: Vec<_> = after.keys().filter(|n| !before.contains_key(*n)).collect();
        assert!(new.is_empty(), "{command}: {new:?}");
    }
}

/// The command put something else in the place of the folder. Undo brings the
/// folder back, so it isn't missing. Found by the harness.
#[test]
fn e_a_file_in_the_place_of_the_folder() {
    let ready = || {
        let t = folders_in_folders("file-for-folder");
        t.person(
            "git add -A; git -c user.name=n -c user.email=n@example.org \
             -c commit.gpgsign=false commit -qm files",
        );
        t
    };
    for command in [
        "rm -rf b; mv a/f b",
        "rm -rf b; echo new > b",
        "rm -rf b; ln -s a b",
        "mv b/s/t/f g; rm -rf b/s; echo new > b/s",
        "rm b/s/t/f; mv b u; echo new > b",
        "mkdir u; mv b/f u/f; rm -rf u; echo new > u",
    ] {
        // 0: no kill.
        for step in 0..=3 {
            let t = ready();
            let before = tree_hash(&t.p);
            t.agent(command);
            t.ok(&["undo", "1", "--dry-run"]);
            if step > 0 {
                let point = ("SAQTA_TEST_ABORT_AFTER", &*step.to_string());
                assert!(t.killed(1, point), "{command}: {step}");
                t.ok(&["undo", "1", "--resume"]);
            } else {
                t.undo([1]);
            }
            assert_tree(&before, &t.p);
        }
    }
    // What the person changed there still refuses.
    for work in ["echo mine > b", "rm b", "rm b; mkdir b; echo mine > b/m"] {
        let t = ready();
        t.agent("rm -rf b; echo new > b");
        t.person(work);
        t.refuses(1, &["b"]);
    }
}

/// Found by the random sessions, seed 20261228102.
#[test]
fn e_a_later_command_moved_the_folder_away() {
    for undo in [&[][..], &["--force"]] {
        let t = folders_in_folders("gone-session");
        let before = tree_hash(&t.p);
        t.agent("rm b/s/f; mv -T b u");
        t.agent("mv -T u/s a/u");
        t.agent("echo t1 > u/f");
        t.undo([3]);
        if undo.is_empty() {
            t.refuses(1, &["u/s"]);
            t.undo([2, 1]);
            assert_tree(&before, &t.p);
        } else {
            t.ok(&["undo", "1", "--force"]);
            assert_eq!(t.read("b/s/f"), "in b/s/f\n");
            assert_eq!(t.read("a/u/t/f"), "in b/s/t/f\n");
        }
    }
}

/// Someone removes the folder when the undo has begun: a plain resume makes
/// it again.
#[test]
fn e_an_undo_that_has_begun_makes_the_folder() {
    for point in ["SAQTA_TEST_ABORT_AFTER", "SAQTA_TEST_ABORT_PLANNED"] {
        for (work, resume) in [
            ("rm -r b/s", &["undo", "1", "--resume"][..]),
            ("rm -r b/s", &["undo", "1", "--resume", "--force"]),
            (
                "rm -r b/s; echo mine > b/s",
                &["undo", "1", "--resume", "--force"],
            ),
        ] {
            let t = folders_in_folders("gone-begun");
            t.agent("rm b/s/t/f; mv b u");
            // `u` is `b` again, and the file is not back yet.
            assert!(t.killed(1, (point, "1")), "{point}");
            t.person(work);
            if work.contains("mine") {
                let o = t.saqta(&["undo", "1", "--resume"]);
                assert_eq!(o.status.code(), Some(125), "{}", text(&o));
                assert_eq!(t.read("b/s"), "mine\n");
            }
            t.ok(resume);
            assert_eq!(t.read("b/s/t/f"), "in b/s/t/f\n");
            if work.contains("mine") {
                let kept = fs::read_dir(t.home().join("q/main"))
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .find(|p| {
                        p.file_name()
                            .unwrap()
                            .as_encoded_bytes()
                            .starts_with(b"undo-1-")
                    })
                    .unwrap();
                assert!(contents(&kept).iter().any(|c| c == "mine\n"));
            }
        }
    }
}

/// The same with an undo that an older Saqta began and that got stuck.
#[test]
fn e_an_undo_that_an_older_saqta_left_stuck() {
    let Some(old) = old_build() else {
        return;
    };
    let t = folders_in_folders("gone-older");
    let before = tree_hash(&t.p);
    t.agent("rm b/s/t/f; mv b u");
    t.person("rm -r u/s/t");
    let o = t.with(&old, &["undo", "1"]);
    assert_eq!(o.status.code(), Some(125), "{}", text(&o));
    assert!(t.home().join("cmd/1/undo-in-progress").exists());
    t.ok(&["undo", "1", "--resume"]);
    let after = tree_hash(&t.p);
    assert!(before.keys().eq(after.keys()));
    assert_eq!(t.read("b/s/t/f"), "in b/s/t/f\n");
}
