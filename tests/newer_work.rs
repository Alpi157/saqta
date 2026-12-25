//! A plain undo never takes away work that is newer than the command
//! (decision 0074). The names of the first tests are those of the cases that
//! main lost.
mod common;
use common::*;
use serde_json::Value;
use std::{collections::BTreeMap, ffi::OsStr, fs, path::PathBuf, process::Output, time::Duration};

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
