//! A program of the person goes on writing in the project while the agent's
//! command deletes files there (decision 0066).
//!
//! A file that the program has open comes back as it is now, with what the
//! program wrote (Q2). A path that changed after the command is left out
//! with what belongs to it, and everything else is put back (Q3).
//!
//! The server is a real program that races with the command and the
//! restore. The agent's command waits until the server has written again
//! after the delete, so the race happens every time. Where one exact path
//! must change between the end of the command and the restore, a debug
//! build's fault injection does it: `SAQTA_TEST_OUTSIDE_CHANGE`.
mod common;
use common::*;
use rusqlite::Connection;
use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{Child, Output},
    time::Duration,
};

/// The person's dev server. It writes one line after the other to
/// `data/server.log`, without a pause, and counts the lines that it wrote.
/// - `fd`: it keeps the log open and appends.
/// - `name`: it opens the log by name for each line.
/// - `mkdir`: as `name`, and it makes the folder again when it is gone.
/// - `rename`: it writes its newest line to a file beside the log and
///   renames that over the log.
///
/// While the process that `pause` names is alive, the server holds still.
const SERVER: &str = r#"
import os, sys
control, kind = sys.argv[1:3]
log, n = "data/server.log", 0
def put(name, value):
    with open("%s/%s.tmp" % (control, name), "w") as f:
        f.write(str(value))
    os.rename("%s/%s.tmp" % (control, name), "%s/%s" % (control, name))
held = open(log, "a") if kind == "fd" else None
def line():
    global n
    text = "line %d\n" % (n + 1)
    try:
        if kind == "fd":
            held.write(text)
            held.flush()
        elif kind == "rename":
            with open("data/server.tmp", "w") as out:
                out.write(text)
            os.rename("data/server.tmp", log)
        else:
            if kind == "mkdir":
                os.makedirs("data", exist_ok=True)
            with open(log, "a") as out:
                out.write(text)
    except OSError:
        return
    n += 1
    put("lines", n)
line()
open(control + "/ready", "w").close()
while not os.path.exists(control + "/stop"):
    if os.path.exists(control + "/pause"):
        with open(control + "/pause") as f:
            pid = f.read().strip()
        open(control + "/paused", "w").close()
        while os.path.exists("/proc/" + pid):
            pass
        os.remove(control + "/pause")
    line()
if held:
    held.close()
put("result", n)
"#;

/// The person's app, killed with 1000 committed rows that are only in the
/// WAL.
const CRASHED_WAL: &str = r#"
import os, sqlite3, sys
db = sqlite3.connect(sys.argv[1])
db.execute("pragma journal_mode=wal")
db.execute("create table person(id integer primary key, v text)")
db.executemany("insert into person(v) values (?)", [("p%d" % i,) for i in range(1000)])
db.commit()
os.kill(os.getpid(), 9)
"#;

fn err(o: &Output) -> &str {
    std::str::from_utf8(&o.stderr).unwrap()
}

fn home(s: &Sandbox) -> PathBuf {
    PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")])
}

/// A git project with Saqta's rules on. Git ignores what `ignore` lists.
fn fixture(name: &str, ignore: &str) -> Option<(Sandbox, PathBuf)> {
    let (mut s, p) = capture_fixture(name);
    s.env.remove(OsStr::new("SAQTA_RULES"));
    let cache = s.dir.join("XDG_CACHE_HOME");
    fs::create_dir(&cache).unwrap();
    s.env.insert("XDG_CACHE_HOME".into(), cache.into());
    if !python(&s) {
        return None;
    }
    let git = |args: &[&str]| {
        let mut c = s.command("git");
        c.current_dir(&p).arg("--no-optional-locks").args(args);
        assert_success(&run(c));
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "Saqta"]);
    git(&["config", "user.email", "saqta@example.invalid"]);
    fs::write(p.join(".gitignore"), ignore).unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "initial"]);
    let config = PathBuf::from(&s.env[OsStr::new("HOME")]).join(".config/saqta");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        "release_without_terminal = true\n",
    )
    .unwrap();
    Some((s, p))
}

/// A program of the person, running outside Saqta, with its control folder.
struct Program {
    child: Child,
    control: PathBuf,
}

impl Program {
    fn start(s: &Sandbox, p: &Path, folder: &str, code: &str, args: &[&str]) -> Self {
        let control = s.dir.join(folder);
        fs::create_dir(&control).unwrap();
        let mut c = s.command("python3");
        c.current_dir(p).args(["-c", code]).arg(&control).args(args);
        let program = Self {
            child: c.spawn().unwrap(),
            control,
        };
        program.wait_for("ready");
        program
    }

    fn wait_for(&self, file: &str) {
        wait_until(Duration::from_secs(60), || self.control.join(file).exists());
    }

    fn number(&self, file: &str) -> u64 {
        let text = fs::read_to_string(self.control.join(file)).unwrap();
        text.parse().unwrap()
    }

    /// Shell text that waits until the program has written three more
    /// lines.
    fn more_lines(&self) -> String {
        format!(
            "t=$(cat '{0}'); i=0; while [ \"$(cat '{0}')\" -le $((t+3)) ] && [ $i -lt 200000 ]; do i=$((i+1)); done",
            self.control.join("lines").display()
        )
    }

    /// Shell text that makes the server hold still until the shell is
    /// gone. The server then goes on at once, while Saqta plans and
    /// restores.
    fn holds_still(&self) -> String {
        let control = self.control.display();
        format!(
            "echo $$ > '{control}/pause.new' && mv '{control}/pause.new' '{control}/pause'; i=0; while [ ! -e '{control}/paused' ] && [ $i -lt 200000 ]; do i=$((i+1)); done"
        )
    }

    /// The server goes on: it writes more lines.
    fn goes_on(&self) {
        let before = self.number("lines");
        wait_until(Duration::from_secs(60), || {
            self.number("lines") >= before + 20
        });
    }

    /// Stop the server. Returns the number of lines that it wrote.
    fn stop(&mut self) -> u64 {
        fs::write(self.control.join("stop"), "").unwrap();
        assert!(self.child.wait().unwrap().success());
        self.number("result")
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// An agent's command: `saqta exec --session`.
fn agent_command(s: &Sandbox, p: &Path, code: &str) -> std::process::Command {
    let mut c = s.exec(&["--session", "a", "-c", code]);
    c.current_dir(p);
    c
}

fn agent(s: &Sandbox, p: &Path, code: &str) -> Output {
    run(agent_command(s, p, code))
}

fn saqta(s: &Sandbox, args: &[&str]) -> Output {
    run(s.saqta(args))
}

fn held(o: &Output, prefix: &str) {
    assert_eq!(o.status.code(), Some(77), "{}", err(o));
    assert!(err(o).starts_with(prefix), "{}", err(o));
    assert_eq!(err(o).lines().count(), 5, "{}", err(o));
}

/// The sentence of a hold's message for what it left out.
fn not_put_back(names: &str, why: &str) -> String {
    format!(
        " Not put back: {names}: {why}. The user can run saqta undo 1 --force: it puts the old versions back too and keeps every newer one. Details: saqta show 1.\n"
    )
}

fn open_hold_listed(s: &Sandbox) -> bool {
    let status = saqta(s, &["status"]);
    assert_success(&status);
    String::from_utf8_lossy(&status.stdout).contains("open hold: 1 ")
}

/// A folder `data` with `count` files beside the server's log.
fn data(p: &Path, count: usize) {
    fs::create_dir(p.join("data")).unwrap();
    for i in 1..=count {
        fs::write(p.join(format!("data/f{i}")), format!("file {i}\n")).unwrap();
    }
}

fn data_is_back(p: &Path, count: usize) {
    for i in 1..=count {
        assert_eq!(
            fs::read_to_string(p.join(format!("data/f{i}"))).unwrap(),
            format!("file {i}\n")
        );
    }
}

/// The numbers of the lines in a log, which must be `line N` each.
fn lines(text: &str) -> Vec<u64> {
    text.lines()
        .map(|line| line.strip_prefix("line ").unwrap().parse().unwrap())
        .collect()
}

/// Every line that the server wrote is in the log, once and in order.
fn every_line(p: &Path, wrote: u64) {
    let log = fs::read_to_string(p.join("data/server.log")).unwrap();
    assert_eq!(lines(&log), (1..=wrote).collect::<Vec<_>>());
}

/// The contents of the files in the recovery folders of command 1's undo.
fn recovered(s: &Sandbox) -> Vec<String> {
    fn files(dir: &Path, found: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files(&path, found);
            } else if let Ok(text) = fs::read_to_string(&path) {
                found.push(text);
            }
        }
    }
    let mut found = Vec::new();
    for entry in fs::read_dir(home(s).join("q/main")).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name().to_string_lossy().starts_with("undo-1-") {
            files(&entry.path(), &mut found);
        }
    }
    found
}

/// The contents of the files that a forced resume of command 1's automatic
/// restore moved aside.
#[cfg(debug_assertions)]
fn recovered_anywhere(s: &Sandbox) -> Vec<String> {
    let mut found = recovered(s);
    let folder = home(s).join("holds/1/restore");
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        if let Ok(text) = fs::read_to_string(entry.path()) {
            found.push(text);
        }
    }
    found
}

const STOPPED: &str = "[saqta 1] Stopped this command: it discarded more than 200 files that git can't bring back. Restored ";

/// Case E: a folder with 300 files that git ignores, and a server that has
/// `data/server.log` open and appends to it. R1 stops the command. The log
/// alone used to cost all 201 files. Now it comes back with every line.
#[test]
fn case_e_a_log_that_a_server_has_open_comes_back_with_every_line() {
    let Some((s, p)) = fixture("running-e", "data/\n") else {
        return;
    };
    data(&p, 300);
    let mut server = Program::start(&s, &p, "server", SERVER, &["fd"]);
    let o = agent(
        &s,
        &p,
        &format!("rm data/server.log; {}; rm -rf data", server.more_lines()),
    );
    held(&o, &format!("{STOPPED}201 files:"));
    assert!(!err(&o).contains("Not put back"), "{}", err(&o));
    server.goes_on();
    let wrote = server.stop();
    data_is_back(&p, 300);
    every_line(&p, wrote);
}

/// Case E for the whole project: the command deletes the project folder.
#[test]
fn case_e_deleting_the_whole_project_under_a_server() {
    let Some((s, p)) = fixture("running-e-project", "data/\n") else {
        return;
    };
    data(&p, 300);
    let mut server = Program::start(&s, &p, "server", SERVER, &["fd"]);
    let o = agent(
        &s,
        &p,
        &format!(
            "rm data/server.log; {}; cd .. && rm -rf project",
            server.more_lines()
        ),
    );
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert!(err(&o).starts_with(STOPPED), "{}", err(&o));
    assert!(!err(&o).contains("Not put back"), "{}", err(&o));
    server.goes_on();
    let wrote = server.stop();
    data_is_back(&p, 300);
    every_line(&p, wrote);
    assert_eq!(fs::read_to_string(p.join(".gitignore")).unwrap(), "data/\n");
}

/// Case G: five untracked files and a growing one in a folder, below R1's
/// limit. R3 fires, and all six come back.
#[test]
fn case_g_a_growing_file_among_untracked_ones_comes_back() {
    let Some((s, p)) = fixture("running-g", "") else {
        return;
    };
    data(&p, 5);
    let mut server = Program::start(&s, &p, "server", SERVER, &["fd"]);
    let o = agent(&s, &p, &format!("rm -rf data; {}", server.more_lines()));
    held(
        &o,
        "[saqta 1] Restored 6 untracked user files that this command discarded:",
    );
    server.goes_on();
    let wrote = server.stop();
    data_is_back(&p, 5);
    every_line(&p, wrote);
}

/// Case F: the server's new log stays, the other files come back, and the
/// message says so. Afterwards `saqta undo 1 --force` brings the old log
/// back and keeps the new one: no line is lost.
fn case_f(kind: &str, files: usize) {
    let ignore = if files > 200 { "data/\n" } else { "" };
    let Some((s, p)) = fixture(&format!("running-f-{kind}"), ignore) else {
        return;
    };
    data(&p, files);
    let mut server = Program::start(&s, &p, "server", SERVER, &[kind]);
    let command = if kind == "rename" {
        // Capture has a race of its own with a rename over the file that
        // the command deletes at that moment: its record is then damaged.
        // That is not what this test is about, so the server holds still
        // until the command is gone.
        format!("{}; rm data/server.log; rm -rf data", server.holds_still())
    } else if files > 200 {
        format!("rm data/server.log; {}; rm -rf data", server.more_lines())
    } else {
        format!("rm -rf data; {}", server.more_lines())
    };
    let o = agent(&s, &p, &command);
    let restored = if files > 200 {
        format!("{STOPPED}200 files:")
    } else {
        format!("[saqta 1] Restored {files} untracked user files that this command discarded:")
    };
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    // `rm` complains first when the server made the folder again under it.
    let message = &err(&o)[err(&o).find("[saqta 1]").unwrap()..];
    assert!(message.starts_with(&restored), "{message}");
    assert_eq!(message.lines().count(), 5, "{message}");
    let left = not_put_back("data/server.log", "changed after the command");
    if files > 200 {
        assert!(message.contains(&left), "{message}");
    } else {
        // The server may have made its new log while the command still
        // ran. Then no rule names the log, and the hold never looked at it.
        assert!(
            message.contains(&left) || !message.contains("Not put back"),
            "{message}"
        );
    }
    data_is_back(&p, files);
    server.goes_on();
    let wrote = server.stop();
    // The log at the name is the server's new one, up to its last line.
    let new = fs::read_to_string(p.join("data/server.log")).unwrap();
    let new_lines = lines(&new);
    assert_eq!(new_lines.last(), Some(&wrote));
    assert!(new_lines[0] > 1);
    // Plain undo refuses as a whole over it and names --force.
    let o = saqta(&s, &["undo", "1"]);
    assert_eq!(o.status.code(), Some(125), "{}", err(&o));
    assert!(
        err(&o).contains("refusing to overwrite newer work") && err(&o).contains("data/server.log"),
        "{}",
        err(&o)
    );
    assert!(err(&o).contains("saqta undo 1 --force"), "{}", err(&o));
    assert_success(&saqta(&s, &["undo", "1", "--force"]));
    data_is_back(&p, files);
    let old = fs::read_to_string(p.join("data/server.log")).unwrap();
    let kept = recovered(&s);
    assert!(kept.contains(&new), "the new log is kept");
    if kind != "rename" {
        // Appended logs: the oldest version is back at the name. With the
        // versions that undo moved aside, no line is lost.
        let mut all = lines(&old);
        assert_eq!(all[0], 1);
        let logs = kept.iter().filter(|text| text.starts_with("line "));
        all.extend(logs.flat_map(|text| lines(text)));
        all.sort_unstable();
        assert_eq!(all, (1..=wrote).collect::<Vec<_>>());
    }
}

#[test]
fn case_f_a_server_that_opens_its_log_by_name() {
    case_f("name", 300);
}

#[test]
fn case_f_a_server_that_makes_the_folder_again() {
    case_f("mkdir", 5);
}

#[test]
fn case_f_a_server_that_makes_the_folder_again_under_r1() {
    case_f("mkdir", 300);
}

#[test]
fn case_f_a_server_that_renames_a_new_file_over_its_log() {
    case_f("rename", 300);
}

/// Q2 for plain undo, case E: the restore could not start, and the server
/// goes on writing to the log it has open. `saqta undo` brings everything
/// back, with the lines written since, while the server still writes.
#[cfg(debug_assertions)]
#[test]
fn undo_brings_a_log_in_use_back_after_a_restore_that_could_not_start() {
    let Some((s, p)) = fixture("running-undo", "data/\n") else {
        return;
    };
    data(&p, 300);
    let mut server = Program::start(&s, &p, "server", SERVER, &["fd"]);
    let mut c = agent_command(
        &s,
        &p,
        &format!("rm data/server.log; {}; rm -rf data", server.more_lines()),
    );
    c.env("SAQTA_TEST_FAIL_RESTORE_AFTER", "0");
    let o = run(c);
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert!(
        err(&o).contains("could not put back 201 files"),
        "{}",
        err(&o)
    );
    assert!(!p.join("data/server.log").exists());
    server.goes_on();
    assert_success(&saqta(&s, &["undo", "1"]));
    server.goes_on();
    let wrote = server.stop();
    data_is_back(&p, 300);
    every_line(&p, wrote);
}

/// What the fault injection writes.
#[cfg(debug_assertions)]
fn newer(p: &Path, name: &str) {
    assert_eq!(fs::read_to_string(p.join(name)).unwrap(), "newer\n");
}

#[cfg(debug_assertions)]
fn drafts(p: &Path, names: &[&str]) {
    for name in names {
        assert_eq!(
            fs::read_to_string(p.join(name)).unwrap(),
            format!("{name} draft\n")
        );
    }
}

/// An agent's command, with a change that a program outside it makes to
/// `path` between the end of the command and the restore.
#[cfg(debug_assertions)]
fn agent_then_outside(
    s: &Sandbox,
    p: &Path,
    code: &str,
    how: &str,
    path: &Path,
) -> std::process::Command {
    let mut change = std::ffi::OsString::from(format!("{how}:"));
    change.push(path);
    let mut c = agent_command(s, p, code);
    c.env("SAQTA_TEST_OUTSIDE_CHANGE", change);
    c
}

/// Four untracked drafts. The command deletes them, and another program
/// then puts a new `u1.txt` in place. The hold leaves it out and puts back
/// the other three.
#[cfg(debug_assertions)]
fn left_out(name: &str, env: &[(&str, &str)]) -> Option<(Sandbox, PathBuf, Output)> {
    let (s, p) = fixture(name, "")?;
    for name in ["u1.txt", "u2.txt", "u3.txt", "u4.txt"] {
        fs::write(p.join(name), format!("{name} draft\n")).unwrap();
    }
    let delete = "rm u1.txt u2.txt u3.txt u4.txt";
    let mut c = agent_then_outside(&s, &p, delete, "save", &p.join("u1.txt"));
    for (key, value) in env {
        c.env(key, value);
    }
    let o = run(c);
    Some((s, p, o))
}

/// The hold that the next tests start from.
#[cfg(debug_assertions)]
fn left_out_hold(name: &str) -> Option<(Sandbox, PathBuf)> {
    let (s, p, o) = left_out(name, &[])?;
    held(
        &o,
        "[saqta 1] Restored 3 untracked user files that this command discarded:\n  u2.txt, u3.txt, u4.txt\n",
    );
    let left = not_put_back("u1.txt", "changed after the command");
    assert!(err(&o).contains(&left), "{}", err(&o));
    newer(&p, "u1.txt");
    drafts(&p, &["u2.txt", "u3.txt", "u4.txt"]);
    assert!(open_hold_listed(&s));
    let shown = saqta(&s, &["show", "1"]);
    let shown = String::from_utf8_lossy(&shown.stdout).into_owned();
    assert!(
        shown.contains("automatic restore: the automatic restore left 1 path(s) as they are: ")
            && shown.contains("u1.txt (changed after the command)"),
        "{shown}"
    );
    Some((s, p))
}

/// The command deleted a folder, and another program then made it again
/// with a new file in it. The folder needs nothing, so the other files go
/// back into it, and the new file stays.
#[cfg(debug_assertions)]
#[test]
fn a_folder_that_was_made_again_gets_its_other_files_back() {
    let Some((s, p)) = fixture("running-folder-made-again", "") else {
        return;
    };
    data(&p, 5);
    fs::write(p.join("data/server.log"), "line 1\n").unwrap();
    let log = p.join("data/server.log");
    let o = run(agent_then_outside(&s, &p, "rm -rf data", "save", &log));
    held(
        &o,
        "[saqta 1] Restored 5 untracked user files that this command discarded:",
    );
    let left = not_put_back("data/server.log", "changed after the command");
    assert!(err(&o).contains(&left), "{}", err(&o));
    data_is_back(&p, 5);
    newer(&p, "data/server.log");
    // Release takes the five files away again and leaves the new log.
    assert_success(&saqta(&s, &["release", "1"]));
    newer(&p, "data/server.log");
    assert_eq!(fs::read_dir(p.join("data")).unwrap().count(), 1);
    assert_success(&saqta(&s, &["undo", "2"]));
    data_is_back(&p, 5);
    // Undo of the command brings the old log back and keeps the new one.
    let o = saqta(&s, &["undo", "1"]);
    assert_eq!(o.status.code(), Some(125), "{}", err(&o));
    assert!(err(&o).contains("saqta undo 1 --force"), "{}", err(&o));
    assert_success(&saqta(&s, &["undo", "1", "--force"]));
    data_is_back(&p, 5);
    let old = fs::read_to_string(&log).unwrap();
    assert_eq!(old, "line 1\n");
    assert!(recovered(&s).contains(&"newer\n".to_owned()));
}

/// A program makes a file and removes it again, over and over, as a
/// server does with the temporary file that it renames. The file is gone
/// whenever the hold plans and there whenever the restore looks. The hold
/// leaves it out after the first time and puts back the other three.
#[cfg(debug_assertions)]
#[test]
fn a_path_that_comes_and_goes_is_left_out() {
    let Some((s, p)) = fixture("running-comes-and-goes", "") else {
        return;
    };
    for name in ["u1.txt", "u2.txt", "u3.txt", "u4.txt"] {
        fs::write(p.join(name), format!("{name} draft\n")).unwrap();
    }
    let mut c = agent_command(&s, &p, "rm u1.txt u2.txt u3.txt u4.txt");
    c.env("SAQTA_TEST_HOLD_FLICKER", p.join("u1.txt"));
    let o = run(c);
    held(
        &o,
        "[saqta 1] Restored 3 untracked user files that this command discarded:\n  u2.txt, u3.txt, u4.txt\n",
    );
    let left = not_put_back("u1.txt", "changed after the command");
    assert!(err(&o).contains(&left), "{}", err(&o));
    newer(&p, "u1.txt");
    drafts(&p, &["u2.txt", "u3.txt", "u4.txt"]);
}

/// An agent's command. While its files go back, another program puts a
/// new file at `path`, after the first file is back.
#[cfg(debug_assertions)]
fn agent_then_during(s: &Sandbox, p: &Path, code: &str, path: &Path) -> Output {
    let mut c = agent_command(s, p, code);
    c.env("SAQTA_TEST_EDIT_BEFORE", "1")
        .env("SAQTA_TEST_EDIT_PATH", path);
    run(c)
}

/// What that fault injection writes.
#[cfg(debug_assertions)]
fn raced(p: &Path, name: &str) {
    assert_eq!(fs::read_to_string(p.join(name)).unwrap(), "race\n");
}

/// Four untracked drafts. While the hold puts them back, another program
/// makes a new `u2.txt`. The restore used to stop there, partway. Now the
/// hold leaves that path out and goes on with the rest. Release, undo of
/// the release and undo of the command work as on any hold with a path
/// left out, and the new file is never removed.
#[cfg(debug_assertions)]
#[test]
fn a_path_that_changes_while_the_files_go_back_is_left_out() {
    let Some((s, p)) = fixture("running-during", "") else {
        return;
    };
    for name in ["u1.txt", "u2.txt", "u3.txt", "u4.txt"] {
        fs::write(p.join(name), format!("{name} draft\n")).unwrap();
    }
    let delete = "rm u1.txt u2.txt u3.txt u4.txt";
    let o = agent_then_during(&s, &p, delete, &p.join("u2.txt"));
    held(
        &o,
        "[saqta 1] Restored 3 untracked user files that this command discarded:\n  u1.txt, u3.txt, u4.txt\n",
    );
    let left = not_put_back("u2.txt", "changed after the command");
    assert!(err(&o).contains(&left), "{}", err(&o));
    raced(&p, "u2.txt");
    drafts(&p, &["u1.txt", "u3.txt", "u4.txt"]);
    assert!(open_hold_listed(&s));
    let shown = saqta(&s, &["show", "1"]);
    let shown = String::from_utf8_lossy(&shown.stdout).into_owned();
    assert!(
        shown.contains("u2.txt (changed after the command)"),
        "{shown}"
    );
    // Release takes the three files away again and leaves the new one.
    assert_success(&saqta(&s, &["release", "1"]));
    raced(&p, "u2.txt");
    for name in ["u1.txt", "u3.txt", "u4.txt"] {
        assert!(!p.join(name).exists());
    }
    assert_success(&saqta(&s, &["undo", "2"]));
    drafts(&p, &["u1.txt", "u3.txt", "u4.txt"]);
    raced(&p, "u2.txt");
    // Undo of the command brings the old draft back and keeps the new file.
    let o = saqta(&s, &["undo", "1"]);
    assert_eq!(o.status.code(), Some(125), "{}", err(&o));
    assert!(err(&o).contains("saqta undo 1 --force"), "{}", err(&o));
    assert_success(&saqta(&s, &["undo", "1", "--force"]));
    drafts(&p, &["u1.txt", "u2.txt", "u3.txt", "u4.txt"]);
    assert!(recovered(&s).contains(&"race\n".to_owned()));
}

/// The same inside a folder that the command removed and the hold made
/// again. Release would remove that folder, so the hold doesn't go on
/// without the path: the restore stops partway, as before, and the forced
/// resume finishes it and keeps the new file.
#[cfg(debug_assertions)]
#[test]
fn a_path_that_changes_inside_a_folder_the_hold_made_stops_the_restore() {
    let Some((s, p)) = fixture("running-during-folder", "") else {
        return;
    };
    data(&p, 5);
    let o = agent_then_during(&s, &p, "rm -rf data", &p.join("data/f3"));
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert!(
        err(&o).starts_with("[saqta 1] Saqta's automatic restore stopped partway"),
        "{}",
        err(&o)
    );
    raced(&p, "data/f3");
    assert_success(&saqta(&s, &["undo", "1", "--resume", "--force"]));
    data_is_back(&p, 5);
    assert!(recovered_anywhere(&s).contains(&"race\n".to_owned()));
}

/// After a hold with a left-out path, release applies the agent's version of
/// the held files only. The newer file stays. Undoing the release brings
/// the held files back.
#[cfg(debug_assertions)]
#[test]
fn release_after_a_hold_with_a_left_out_path() {
    let Some((s, p)) = left_out_hold("running-left-out-release") else {
        return;
    };
    assert_success(&saqta(&s, &["release", "1"]));
    newer(&p, "u1.txt");
    for name in ["u2.txt", "u3.txt", "u4.txt"] {
        assert!(!p.join(name).exists());
    }
    assert_success(&saqta(&s, &["undo", "2"]));
    newer(&p, "u1.txt");
    drafts(&p, &["u2.txt", "u3.txt", "u4.txt"]);
}

/// Dismiss closes such a hold and changes no file.
#[cfg(debug_assertions)]
#[test]
fn dismiss_after_a_hold_with_a_left_out_path() {
    let Some((s, p)) = left_out_hold("running-left-out-dismiss") else {
        return;
    };
    assert_success(&saqta(&s, &["dismiss", "1"]));
    assert!(!open_hold_listed(&s));
    newer(&p, "u1.txt");
    drafts(&p, &["u2.txt", "u3.txt", "u4.txt"]);
}

/// Plain undo refuses as a whole over the changed path and names --force.
/// That brings the old version back, keeps the newer one, and closes the
/// hold.
#[cfg(debug_assertions)]
#[test]
fn undo_after_a_hold_with_a_left_out_path() {
    let Some((s, p)) = left_out_hold("running-left-out-undo") else {
        return;
    };
    let o = saqta(&s, &["undo", "1"]);
    assert_eq!(o.status.code(), Some(125), "{}", err(&o));
    assert!(
        err(&o).contains("refusing to overwrite newer work") && err(&o).contains("u1.txt"),
        "{}",
        err(&o)
    );
    assert!(err(&o).contains("saqta undo 1 --force"), "{}", err(&o));
    newer(&p, "u1.txt");
    assert_success(&saqta(&s, &["undo", "1", "--force"]));
    drafts(&p, &["u1.txt", "u2.txt", "u3.txt", "u4.txt"]);
    assert!(recovered(&s).contains(&"newer\n".to_owned()));
    assert!(!open_hold_listed(&s));
}

/// A restore that leaves a path out dies after its first step. `saqta undo
/// N --resume` finishes it for the held files, and the newer file stays.
#[cfg(debug_assertions)]
#[test]
fn an_interrupted_restore_with_a_left_out_path_resumes() {
    let Some((s, p, o)) = left_out(
        "running-left-out-resume",
        &[("SAQTA_TEST_ABORT_AFTER", "1")],
    ) else {
        return;
    };
    assert_eq!(o.status.code(), Some(125), "{}", err(&o));
    let back = ["u2.txt", "u3.txt", "u4.txt"]
        .iter()
        .filter(|name| p.join(name).exists())
        .count();
    assert_eq!(back, 1, "the restore stopped after its first step");
    assert_success(&saqta(&s, &["undo", "1", "--resume"]));
    assert!(open_hold_listed(&s));
    newer(&p, "u1.txt");
    drafts(&p, &["u2.txt", "u3.txt", "u4.txt"]);
}

/// One left-out path and what is tied to it. The command deletes three
/// notes and more. Another program then puts a new file at `changed`. The
/// hold puts back the notes alone and names `left`. `saqta undo 1 --force`
/// then brings back the rest and keeps the newer version.
#[cfg(debug_assertions)]
struct Tie<'a> {
    test: &'a str,
    /// What the command deletes besides the notes.
    command: &'a str,
    changed: &'a str,
    left: &'a str,
    why: &'a str,
}

#[cfg(debug_assertions)]
const NOTES: [&str; 3] = ["n1.txt", "n2.txt", "n3.txt"];

#[cfg(debug_assertions)]
fn tie(
    tie: Tie<'_>,
    setup: impl Fn(&Sandbox, &Path),
    left_as_it_is: impl Fn(&Path),
    as_before: impl Fn(&Path),
) {
    let Some((s, p)) = fixture(tie.test, "*.db*\n") else {
        return;
    };
    for name in NOTES {
        fs::write(p.join(name), format!("{name} draft\n")).unwrap();
    }
    setup(&s, &p);
    let command = format!("{} && rm {}", tie.command, NOTES.join(" "));
    let o = run(agent_then_outside(
        &s,
        &p,
        &command,
        "save",
        &p.join(tie.changed),
    ));
    held(
        &o,
        "[saqta 1] Restored 3 untracked user files that this command discarded:\n  n1.txt, n2.txt, n3.txt\n",
    );
    let left = not_put_back(tie.left, tie.why);
    assert!(err(&o).contains(&left), "{}", err(&o));
    drafts(&p, &NOTES);
    newer(&p, tie.changed);
    left_as_it_is(&p);
    let o = saqta(&s, &["undo", "1"]);
    assert_eq!(o.status.code(), Some(125), "{}", err(&o));
    assert!(err(&o).contains("saqta undo 1 --force"), "{}", err(&o));
    newer(&p, tie.changed);
    left_as_it_is(&p);
    assert_success(&saqta(&s, &["undo", "1", "--force"]));
    drafts(&p, &NOTES);
    as_before(&p);
    assert!(recovered(&s).contains(&"newer\n".to_owned()));
}

#[cfg(debug_assertions)]
const TIED: &str = "changed after the command, or tied to such a path";

/// A database is one set: a new -wal at the name leaves the whole database
/// out, and the other files come back.
#[cfg(debug_assertions)]
#[test]
fn a_left_out_wal_leaves_its_database_out() {
    tie(
        Tie {
            test: "running-tie-database",
            command: "rm -f dev.db dev.db-wal dev.db-shm",
            changed: "dev.db-wal",
            left: "dev.db, dev.db-wal",
            why: TIED,
        },
        |s, p| {
            let mut c = s.command("python3");
            c.current_dir(p).args(["-c", CRASHED_WAL, "dev.db"]);
            assert!(run(c).status.code().is_none());
        },
        |p| assert!(!p.join("dev.db").exists()),
        |p| {
            let open = Connection::open(p.join("dev.db")).unwrap();
            let rows: i64 = open
                .query_row("select count(*) from person", [], |row| row.get(0))
                .unwrap();
            assert_eq!(rows, 1000);
        },
    );
}

/// All names of one file belong together (decision 0048): a new file at one
/// name leaves the other name out too.
#[cfg(debug_assertions)]
#[test]
fn a_left_out_name_leaves_the_files_other_name_out() {
    tie(
        Tie {
            test: "running-tie-second-name",
            command: "rm report.txt copy.txt",
            changed: "report.txt",
            left: "copy.txt, report.txt",
            why: TIED,
        },
        |_, p| {
            fs::write(p.join("report.txt"), "report.txt draft\n").unwrap();
            fs::hard_link(p.join("report.txt"), p.join("copy.txt")).unwrap();
        },
        |p| assert!(!p.join("copy.txt").exists()),
        |p| {
            drafts(p, &["report.txt"]);
            let copy = fs::read_to_string(p.join("copy.txt")).unwrap();
            assert_eq!(copy, "report.txt draft\n");
        },
    );
}

/// The command's own rename ties two paths: a new file at the old name
/// leaves out the file that the command deleted under its new name.
#[cfg(debug_assertions)]
#[test]
fn a_left_out_name_leaves_out_what_a_rename_ties_to_it() {
    tie(
        Tie {
            test: "running-tie-rename",
            command: "mv draft.txt final.txt && rm final.txt",
            changed: "draft.txt",
            left: "draft.txt",
            why: "changed after the command",
        },
        |_, p| fs::write(p.join("draft.txt"), "draft.txt draft\n").unwrap(),
        |p| assert!(!p.join("final.txt").exists()),
        |p| {
            drafts(p, &["draft.txt"]);
            assert!(!p.join("final.txt").exists());
        },
    );
}

/// A folder that is now a file can't be restored, and neither can anything
/// below it.
#[cfg(debug_assertions)]
#[test]
fn a_folder_that_is_now_a_file_leaves_out_what_was_in_it() {
    tie(
        Tie {
            test: "running-tie-folder",
            command: "rm -rf docs",
            changed: "docs",
            left: "docs, docs/a.txt, docs/b.txt",
            why: TIED,
        },
        |_, p| {
            fs::create_dir(p.join("docs")).unwrap();
            fs::write(p.join("docs/a.txt"), "docs/a.txt draft\n").unwrap();
            fs::write(p.join("docs/b.txt"), "docs/b.txt draft\n").unwrap();
        },
        |_| {},
        |p| drafts(p, &["docs/a.txt", "docs/b.txt"]),
    );
}

/// Decision 0047 stays for a file that still has a name outside the store:
/// its kept version changed through that name, so the hold leaves the
/// deleted name out, and plain undo refuses as before.
#[cfg(debug_assertions)]
#[test]
fn a_kept_version_that_changed_through_another_name_is_left_out() {
    let Some((s, p)) = fixture("running-kept-changed", "") else {
        return;
    };
    for name in NOTES {
        fs::write(p.join(name), format!("{name} draft\n")).unwrap();
    }
    fs::write(p.join("report.txt"), "report.txt draft\n").unwrap();
    let outside = s.dir.join("outside.txt");
    fs::hard_link(p.join("report.txt"), &outside).unwrap();
    let delete = format!("rm report.txt {}", NOTES.join(" "));
    let o = run(agent_then_outside(&s, &p, &delete, "append", &outside));
    held(
        &o,
        "[saqta 1] Restored 3 untracked user files that this command discarded:\n  n1.txt, n2.txt, n3.txt\n",
    );
    let left = not_put_back("report.txt", "the kept version changed since the command");
    assert!(err(&o).contains(&left), "{}", err(&o));
    drafts(&p, &NOTES);
    assert!(!p.join("report.txt").exists());
    let o = saqta(&s, &["undo", "1"]);
    assert_eq!(o.status.code(), Some(125), "{}", err(&o));
    assert!(err(&o).contains("pre-image changed for"), "{}", err(&o));
    assert!(err(&o).contains("saqta undo 1 --force"), "{}", err(&o));
    let kept = fs::read_to_string(&outside).unwrap();
    assert_eq!(kept, "report.txt draft\nnewer\n");
}
