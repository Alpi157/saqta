//! A SQLite database is one set of files (decision 0065): NAME with NAME-wal,
//! NAME-shm and NAME-journal. Each case runs for a name that the default
//! patterns matched in full before, `dev.sqlite3`, and for one whose
//! companions they missed, `dev.db`.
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

/// The person's app, killed with 1000 committed rows that are only in the WAL.
const CRASHED_WAL: &str = r#"
import os, sqlite3, sys
db = sqlite3.connect(sys.argv[1])
db.execute("pragma journal_mode=wal")
db.execute("create table person(id integer primary key, v text)")
db.executemany("insert into person(v) values (?)", [("p%d" % i,) for i in range(1000)])
db.commit()
os.kill(os.getpid(), 9)
"#;

/// The person's app, killed in the middle of a transaction: some of its pages
/// are in the file, and the journal can still roll them back.
const HOT_JOURNAL: &str = r#"
import os, sqlite3, sys
db = sqlite3.connect(sys.argv[1], isolation_level=None)
db.execute("pragma journal_mode=delete")
db.execute("create table person(id integer primary key, v text)")
db.execute("begin")
db.executemany("insert into person(v) values (?)", [("p%d" % i + "x" * 200,) for i in range(1000)])
db.execute("commit")
db.execute("pragma cache_size=5")
db.execute("begin")
db.execute("update person set v = 'gone' || v")
os.kill(os.getpid(), 9)
"#;

/// A database in WAL mode with the person's 1000 rows, closed cleanly.
const CLOSED_WAL: &str = r#"
import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
db.execute("pragma journal_mode=wal")
db.execute("create table person(id integer primary key, v text)")
db.executemany("insert into person(v) values (?)", [("p%d" % i,) for i in range(1000)])
db.commit()
db.close()
"#;

/// A database in rollback mode whose last commit left an empty journal.
const EMPTY_JOURNAL: &str = r#"
import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
db.execute("pragma journal_mode=truncate")
db.execute("create table person(id integer primary key, v text)")
db.executemany("insert into person(v) values (?)", [("p%d" % i,) for i in range(1000)])
db.commit()
db.close()
"#;

/// A database in rollback mode with the person's 1000 rows, closed cleanly.
const CLOSED_ROLLBACK: &str = r#"
import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
db.execute("create table person(id integer primary key, v text)")
db.executemany("insert into person(v) values (?)", [("p%d" % i,) for i in range(1000)])
db.commit()
db.close()
"#;

/// The person's app. It keeps the database open until the test stops it,
/// then says how many rows it committed. `busy` writes all the time, though
/// never enough for SQLite to move the WAL into the database on its own.
/// `reader` only reads, and keeps the file open like the others.
const APP: &str = r#"
import os, sqlite3, sys, time
path, control, mode = sys.argv[1:4]
db = sqlite3.connect(path, timeout=60, isolation_level=None)
count = 0
def write():
    global count
    db.execute("insert into app(v) values ('row')")
    count += 1
if "reader" in mode:
    db.execute("select count(*) from person").fetchone()
else:
    db.execute("pragma journal_mode=" + ("wal" if "wal" in mode else "delete"))
    db.execute("create table if not exists app(id integer primary key, v text)")
    write()
open(control + "/ready", "w").close()
step = 1
while not os.path.exists(control + "/stop"):
    if "busy" in mode and count < 300:
        write()
        time.sleep(0.005)
    elif os.path.exists("%s/write-%d" % (control, step)):
        for row in range(5):
            write()
        open("%s/done-%d" % (control, step), "w").close()
        step += 1
    else:
        time.sleep(0.01)
with open(control + "/result.tmp", "w") as result:
    result.write(str(count))
os.rename(control + "/result.tmp", control + "/result")
db.close()
"#;

/// The agent inserts one row.
const INSERT: &str = r#"
import sqlite3, sys
db = sqlite3.connect(sys.argv[1], timeout=60)
db.execute("create table if not exists agent(id integer primary key, v text)")
db.execute("insert into agent(v) values ('the agent''s row')")
db.commit()
db.close()
"#;

/// The agent has SQLite move what it can from the WAL into the database, as
/// any connection does on its own once the WAL is long enough.
const CHECKPOINT: &str = r#"
import sqlite3, sys
db = sqlite3.connect(sys.argv[1], timeout=60)
db.execute("pragma wal_checkpoint").fetchall()
db.close()
"#;

/// The agent only reads: connect, count, close.
const READ: &str = r#"
import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
print(db.execute("select count(*) from person").fetchone()[0])
db.close()
"#;

/// The agent's server: 60 transactions of 200 rows, then killed. That is
/// enough for SQLite to move pages from the WAL into the database on the way.
/// The shell's own child waits for it, so the shell reports no killed job.
const SERVER: &str = r#"
import os, sqlite3, sys
server = os.fork()
if server:
    os.waitpid(server, 0)
    sys.exit(0)
db = sqlite3.connect(sys.argv[1])
db.execute("create table if not exists agent(id integer primary key, v text)")
for transaction in range(60):
    db.executemany("insert into agent(v) values (?)", [("a" * 400,) for i in range(200)])
    db.commit()
os.kill(os.getpid(), 9)
"#;

/// A project whose git ignores its databases, with Saqta's rules on.
fn fixture(name: &str) -> Option<(Sandbox, PathBuf)> {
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
    fs::write(p.join(".gitignore"), "*.db*\n*.sqlite3*\n*.vault*\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "initial"]);
    Some((s, p))
}

/// Run a person's program, outside Saqta. Some of them end by killing
/// themselves, as a crashed app does.
fn person(s: &Sandbox, p: &Path, code: &str, args: &[&str]) {
    let mut c = s.command("python3");
    c.current_dir(p).args(["-c", code]).args(args);
    let o = run(c);
    assert!(
        o.status.success() || o.status.code().is_none(),
        "{}",
        err(&o)
    );
}

/// An agent's command: `saqta exec --session`. Its programs are in the
/// environment: `python3 -c "$READ" dev.db`.
fn agent(s: &Sandbox, p: &Path, code: &str) -> Output {
    run(agent_command(s, p, code))
}

fn agent_command(s: &Sandbox, p: &Path, code: &str) -> std::process::Command {
    let mut c = s.exec(&["--session", "a", "-c", code]);
    c.current_dir(p)
        .env("READ", READ)
        .env("SERVER", SERVER)
        .env("INSERT", INSERT)
        .env("CHECKPOINT", CHECKPOINT)
        .env("APP", APP);
    c
}

/// The person's app, running outside Saqta with the database open.
struct App {
    child: Child,
    control: PathBuf,
}

impl App {
    fn start(s: &Sandbox, p: &Path, name: &str, mode: &str) -> Self {
        let control = s.dir.join("app");
        fs::create_dir(&control).unwrap();
        let mut c = s.command("python3");
        c.current_dir(p)
            .args(["-c", APP, name])
            .arg(&control)
            .arg(mode);
        let app = Self {
            child: c.spawn().unwrap(),
            control,
        };
        app.wait_for("ready");
        app
    }

    fn wait_for(&self, file: &str) {
        wait_until(Duration::from_secs(60), || self.control.join(file).exists());
    }

    /// Have the app commit five more rows.
    fn write(&self, step: u32) {
        fs::write(self.control.join(format!("write-{step}")), "").unwrap();
        self.wait_for(&format!("done-{step}"));
    }

    /// Stop the app. Returns the number of rows it committed, by its own
    /// count.
    fn stop(mut self) -> i64 {
        fs::write(self.control.join("stop"), "").unwrap();
        assert!(self.child.wait().unwrap().success());
        let count = fs::read_to_string(self.control.join("result")).unwrap();
        count.parse().unwrap()
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn err(o: &Output) -> &str {
    std::str::from_utf8(&o.stderr).unwrap()
}

fn settings(s: &Sandbox, text: &str) {
    let config = PathBuf::from(&s.env[OsStr::new("HOME")]).join(".config/saqta");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("config.toml"), text).unwrap();
}

/// What a database holds when the person opens it next.
#[derive(Debug, PartialEq)]
struct Rows {
    person: i64,
    /// None without the agent's table.
    agent: Option<i64>,
    /// None without the app's table.
    app: Option<i64>,
    integrity: String,
}

fn rows(db: &Path) -> Rows {
    let open = Connection::open(db).unwrap();
    let count = |table: &str| {
        open.query_row(&format!("select count(*) from {table}"), [], |row| {
            row.get(0)
        })
    };
    let integrity = open
        .query_row("pragma integrity_check(1)", [], |row| row.get(0))
        .unwrap_or_else(|e| e.to_string());
    Rows {
        person: count("person").unwrap_or(-1),
        agent: count("agent").ok(),
        app: count("app").ok(),
        integrity,
    }
}

/// The person's 1000 rows, nothing of the agent's, and a sound file.
fn the_persons(db: &Path) {
    let expected = Rows {
        person: 1000,
        agent: None,
        app: None,
        integrity: "ok".into(),
    };
    assert_eq!(rows(db), expected);
}

fn held(o: &Output, prefix: &str) {
    assert_eq!(o.status.code(), Some(77), "{}", err(o));
    assert!(err(o).starts_with(prefix), "{}", err(o));
    assert_eq!(err(o).lines().count(), 5, "{}", err(o));
}

fn silent(o: &Output) {
    assert_success(o);
    assert_eq!(err(o), "");
}

fn beside(db: &Path, suffix: &str) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

macro_rules! for_both_names {
    ($($case:ident),* $(,)?) => {
        mod dev_db {
            $(#[test] fn $case() { super::$case("dev.db"); })*
        }
        mod dev_sqlite3 {
            $(#[test] fn $case() { super::$case("dev.sqlite3"); })*
        }
    };
}

for_both_names!(
    case_1_reading_after_a_crash_keeps_the_rows_in_the_wal,
    case_2_reading_after_a_crash_keeps_the_journal,
    case_3_a_killed_server_leaves_no_companion,
    case_3_undo_after_the_hold,
    case_3_dismiss_keeps_the_persons_database,
    case_3_an_interrupted_restore_resumes,
    case_3_an_interrupted_release_resumes,
    a_closed_database_is_held_after_an_ordinary_insert,
    a_closed_database_that_was_deleted_or_emptied_is_held,
    case_4_an_insert_beside_a_writing_app_is_left_alone,
    case_4_a_database_that_an_app_writes_is_not_put_back,
    case_5_a_database_that_an_app_has_open_is_not_put_back,
    case_6_a_deleted_database_goes_back_to_the_app_that_has_it_open,
    undo_brings_the_old_version_back_once_the_app_is_closed,
    a_replaced_database_goes_back_to_the_app_that_has_the_old_file_open,
    case_7_deleting_a_wal_with_rows_is_held,
    another_file_is_still_held_beside_an_open_database,
    a_lock_shows_a_database_open_in_a_process_saqta_cannot_inspect,
    a_program_that_opens_the_database_before_the_restore_is_seen,
    a_late_program_leaves_the_hold_for_the_other_files,
    an_earlier_commands_server_counts_as_another_program,
    a_background_job_says_at_the_next_command_what_it_left,
    deleting_a_journal_in_use_is_held,
    deleting_only_the_shm_is_no_loss,
    deleting_an_empty_journal_is_no_loss,
    an_excluded_database_excludes_its_companions,
    a_database_with_a_version_saqta_could_not_keep_stays_whole,
    a_hold_for_another_file_leaves_an_incomplete_database,
    a_stopped_command_puts_back_the_whole_database,
);

fn open_hold_listed(s: &Sandbox) -> bool {
    let status = run(s.saqta(&["status"]));
    assert_success(&status);
    String::from_utf8_lossy(&status.stdout).contains("open hold: 1 ")
}

/// P5: `saqta dismiss` closes the hold of case 3 and changes no file.
fn case_3_dismiss_keeps_the_persons_database(name: &str) {
    let Some((s, p)) = killed_server(name, "database-case-3-dismiss") else {
        return;
    };
    settings(&s, "release_without_terminal = true\n");
    assert_success(&run(s.saqta(&["dismiss", "1"])));
    assert!(!open_hold_listed(&s));
    assert_eq!(companions(&p.join(name)), [""; 0]);
    the_persons(&p.join(name));
}

/// P5: a restore that dies after its first step is finished by
/// `saqta undo N --resume`, for the whole database.
fn case_3_an_interrupted_restore_resumes(name: &str) {
    let Some((s, p)) = fixture("database-case-3-resume") else {
        return;
    };
    person(&s, &p, CLOSED_WAL, &[name]);
    let mut c = agent_command(&s, &p, &format!("python3 -c \"$SERVER\" {name}"));
    c.env("SAQTA_TEST_ABORT_AFTER", "1");
    assert_eq!(run(c).status.code(), Some(125));
    assert_success(&run(s.saqta(&["undo", "1", "--resume"])));
    assert!(open_hold_listed(&s));
    assert_eq!(companions(&p.join(name)), [""; 0]);
    the_persons(&p.join(name));
}

/// P5: a release that dies after its first step is finished by running it
/// again, for the agent's whole database.
fn case_3_an_interrupted_release_resumes(name: &str) {
    let Some((s, p)) = killed_server(name, "database-case-3-release-resume") else {
        return;
    };
    settings(&s, "release_without_terminal = true\n");
    let mut release = s.saqta(&["release", "1"]);
    release.env("SAQTA_TEST_ABORT_AFTER", "1");
    assert_eq!(run(release).status.code(), Some(86));
    assert_success(&run(s.saqta(&["release", "1"])));
    assert_eq!(companions(&p.join(name)), ["-wal", "-shm"]);
    let released = Rows {
        person: 1000,
        agent: Some(12_000),
        app: None,
        integrity: "ok".into(),
    };
    assert_eq!(rows(&p.join(name)), released);
}

/// P5: a closed database that the agent changed is held as before, also
/// after an ordinary insert, in either mode.
fn a_closed_database_is_held_after_an_ordinary_insert(name: &str) {
    for (mode, closed) in [("wal", CLOSED_WAL), ("rollback", CLOSED_ROLLBACK)] {
        let Some((s, p)) = fixture(&format!("database-closed-insert-{mode}")) else {
            return;
        };
        person(&s, &p, closed, &[name]);
        let o = agent(&s, &p, &format!("python3 -c \"$INSERT\" {name}"));
        held(&o, "[saqta 1] Restored 1 precious file");
        assert_eq!(companions(&p.join(name)), [""; 0]);
        the_persons(&p.join(name));
    }
}

/// P5: so is one that the agent deleted or emptied.
fn a_closed_database_that_was_deleted_or_emptied_is_held(name: &str) {
    for (how, command) in [("deleted", "rm"), ("emptied", ": >")] {
        let Some((s, p)) = fixture(&format!("database-closed-{how}")) else {
            return;
        };
        person(&s, &p, CLOSED_ROLLBACK, &[name]);
        let o = agent(&s, &p, &format!("{command} {name}"));
        held(&o, "[saqta 1] Restored 1 precious file");
        the_persons(&p.join(name));
    }
}

fn companions(db: &Path) -> Vec<&'static str> {
    ["-wal", "-shm", "-journal"]
        .into_iter()
        .filter(|suffix| beside(db, suffix).exists())
        .collect()
}

/// Case 1: the agent's read moves the rows from the WAL into the database
/// and deletes the WAL. A hold must put back all of it.
fn case_1_reading_after_a_crash_keeps_the_rows_in_the_wal(name: &str) {
    let Some((s, p)) = fixture("database-case-1") else {
        return;
    };
    person(&s, &p, CRASHED_WAL, &[name]);
    let o = agent(&s, &p, &format!("python3 -c \"$READ\" {name}"));
    assert_eq!(o.stdout, b"1000\n");
    held(&o, "[saqta 1] Restored ");
    assert_eq!(companions(&p.join(name)), ["-wal", "-shm"]);
    the_persons(&p.join(name));
}

/// Case 2: the agent's read rolls the half-done transaction back and
/// deletes the journal.
fn case_2_reading_after_a_crash_keeps_the_journal(name: &str) {
    let Some((s, p)) = fixture("database-case-2") else {
        return;
    };
    person(&s, &p, HOT_JOURNAL, &[name]);
    let o = agent(&s, &p, &format!("python3 -c \"$READ\" {name}"));
    assert_eq!(o.stdout, b"1000\n");
    held(&o, "[saqta 1] Restored ");
    assert_eq!(companions(&p.join(name)), ["-journal"]);
    the_persons(&p.join(name));
    let open = Connection::open(p.join(name)).unwrap();
    let gone: i64 = open
        .query_row(
            "select count(*) from person where v like 'gone%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(gone, 0);
}

fn killed_server(name: &str, fixture_name: &str) -> Option<(Sandbox, PathBuf)> {
    let (s, p) = fixture(fixture_name)?;
    person(&s, &p, CLOSED_WAL, &[name]);
    let o = agent(&s, &p, &format!("python3 -c \"$SERVER\" {name}"));
    held(&o, "[saqta 1] Restored 1 precious file");
    let message = format!(
        "\n  {name}; to keep each database whole, also put back or removed: {name}-shm, {name}-wal\n"
    );
    assert!(err(&o).contains(&message), "{}", err(&o));
    // The agent's WAL and its index are gone with its version of the file.
    assert_eq!(companions(&p.join(name)), [""; 0]);
    Some((s, p))
}

/// Case 3: the agent's own server writes in WAL mode and is killed. The old
/// database alone, under the new WAL, is malformed.
fn case_3_a_killed_server_leaves_no_companion(name: &str) {
    let Some((s, p)) = killed_server(name, "database-case-3") else {
        return;
    };
    the_persons(&p.join(name));
    for suffix in ["-wal", "-shm"] {
        let _ = fs::remove_file(beside(&p.join(name), suffix));
    }
    // Release brings the agent's whole set back.
    settings(&s, "release_without_terminal = true\n");
    assert_success(&run(s.saqta(&["release", "1"])));
    assert_eq!(companions(&p.join(name)), ["-wal", "-shm"]);
    let released = Rows {
        person: 1000,
        agent: Some(12_000),
        app: None,
        integrity: "ok".into(),
    };
    assert_eq!(rows(&p.join(name)), released);
}

/// `saqta undo` after the hold of case 3 closes it and leaves the person's
/// database.
fn case_3_undo_after_the_hold(name: &str) {
    let Some((s, p)) = killed_server(name, "database-case-3-undo") else {
        return;
    };
    assert!(open_hold_listed(&s));
    assert_success(&undo(&s, 1));
    assert!(!open_hold_listed(&s));
    assert_eq!(companions(&p.join(name)), [""; 0]);
    the_persons(&p.join(name));
}

/// Case 4: the person's app writes in WAL mode all the time. The agent
/// inserts a row, and its command goes on for a second. Only the WAL grew
/// and the -shm changed, so nothing is held: putting back the -shm alone
/// loses rows of both.
fn case_4_an_insert_beside_a_writing_app_is_left_alone(name: &str) {
    let Some((s, p)) = fixture("database-case-4") else {
        return;
    };
    person(&s, &p, CLOSED_WAL, &[name]);
    let app = App::start(&s, &p, name, "busy wal");
    let o = agent(&s, &p, &format!("python3 -c \"$INSERT\" {name}; sleep 1"));
    silent(&o);
    let written = app.stop();
    note(format!("case 4, {name}: the app committed {written} rows"));
    let all = Rows {
        person: 1000,
        agent: Some(1),
        app: Some(written),
        integrity: "ok".into(),
    };
    assert_eq!(rows(&p.join(name)), all);
}

/// The notice for a database that another program has open: the command
/// keeps its exit status, and nothing of the database is put back.
fn left_open(o: &Output, name: &str) {
    assert_success(o);
    assert!(
        err(o).starts_with("[saqta 1] kept the old version"),
        "{}",
        err(o)
    );
    let open = format!(
        "\n  Not put back: {name}. Another program has this database open. Once it is closed, the user can run saqta undo 1 to bring the old version back.\n"
    );
    assert!(err(o).ends_with(&open), "{}", err(o));
    assert_eq!(err(o).lines().count(), 2, "{}", err(o));
}

/// Case 4, when SQLite moves rows from the WAL into the database during the
/// command: a rule names the database, but the app has it open.
fn case_4_a_database_that_an_app_writes_is_not_put_back(name: &str) {
    let Some((s, p)) = fixture("database-case-4-checkpoint") else {
        return;
    };
    person(&s, &p, CLOSED_WAL, &[name]);
    let app = App::start(&s, &p, name, "busy wal");
    let o = agent(
        &s,
        &p,
        &format!("python3 -c \"$INSERT\" {name}; python3 -c \"$CHECKPOINT\" {name}; sleep 1"),
    );
    left_open(&o, name);
    assert!(!open_hold_listed(&s));
    let written = app.stop();
    let all = Rows {
        person: 1000,
        agent: Some(1),
        app: Some(written),
        integrity: "ok".into(),
    };
    assert_eq!(rows(&p.join(name)), all);
}

/// Case 5: the person's app has the database open in rollback mode and is
/// idle. The agent inserts a row. Old content must not go into the file
/// that the app has open.
fn case_5_a_database_that_an_app_has_open_is_not_put_back(name: &str) {
    let Some((s, p)) = fixture("database-case-5") else {
        return;
    };
    person(&s, &p, CLOSED_ROLLBACK, &[name]);
    let app = App::start(&s, &p, name, "rollback");
    let o = agent(&s, &p, &format!("python3 -c \"$INSERT\" {name}"));
    left_open(&o, name);
    app.write(1);
    let written = app.stop();
    assert_eq!(written, 6);
    let all = Rows {
        person: 1000,
        agent: Some(1),
        app: Some(written),
        integrity: "ok".into(),
    };
    assert_eq!(rows(&p.join(name)), all);
}

/// P4: once the app is closed, `saqta undo` brings the old version back,
/// as the notice says.
fn undo_brings_the_old_version_back_once_the_app_is_closed(name: &str) {
    let Some((s, p)) = fixture("database-open-then-undo") else {
        return;
    };
    person(&s, &p, CLOSED_ROLLBACK, &[name]);
    let app = App::start(&s, &p, name, "rollback");
    let o = agent(&s, &p, &format!("python3 -c \"$INSERT\" {name}"));
    left_open(&o, name);
    assert_eq!(app.stop(), 1);
    assert_success(&undo(&s, 1));
    // The row that the app wrote before the command is in the old version.
    let old = Rows {
        person: 1000,
        agent: None,
        app: Some(1),
        integrity: "ok".into(),
    };
    assert_eq!(rows(&p.join(name)), old);
}

/// Q1: the agent puts a new file in the database's place. The app still
/// has the old file open, and Saqta's kept version is that file. Nobody has
/// the new file open, so the hold takes it away and links the old one back:
/// that writes into no file, and the app goes on with the file it has.
fn a_replaced_database_goes_back_to_the_app_that_has_the_old_file_open(name: &str) {
    let Some((s, p)) = fixture("database-replaced-while-open") else {
        return;
    };
    person(&s, &p, CLOSED_ROLLBACK, &[name]);
    let app = App::start(&s, &p, name, "rollback");
    let replace = format!("cp {name} next && python3 -c \"$INSERT\" next && mv next {name}");
    held(
        &agent(&s, &p, &replace),
        "[saqta 1] Restored 1 precious file",
    );
    app.write(1);
    let written = app.stop();
    assert_eq!(written, 6);
    let all = Rows {
        person: 1000,
        agent: None,
        app: Some(written),
        integrity: "ok".into(),
    };
    assert_eq!(rows(&p.join(name)), all);
}

/// Case 6: as case 5, but the agent deletes the database. The hold links
/// the same file back, so rows the app writes afterwards are in it.
fn case_6_a_deleted_database_goes_back_to_the_app_that_has_it_open(name: &str) {
    let Some((s, p)) = fixture("database-case-6") else {
        return;
    };
    person(&s, &p, CLOSED_ROLLBACK, &[name]);
    let app = App::start(&s, &p, name, "rollback");
    let o = agent(&s, &p, &format!("rm {name}"));
    held(&o, "[saqta 1] Restored 1 precious file");
    app.write(1);
    let written = app.stop();
    assert_eq!(written, 6);
    let all = Rows {
        person: 1000,
        agent: None,
        app: Some(written),
        integrity: "ok".into(),
    };
    assert_eq!(rows(&p.join(name)), all);
}

/// P4: the command's other files are held as usual.
fn another_file_is_still_held_beside_an_open_database(name: &str) {
    let Some((s, p)) = fixture("database-open-beside-a-hold") else {
        return;
    };
    person(&s, &p, CLOSED_ROLLBACK, &[name]);
    fs::write(p.join("id_ed25519"), "the person's key\n").unwrap();
    let app = App::start(&s, &p, name, "rollback");
    let o = agent(
        &s,
        &p,
        &format!("python3 -c \"$INSERT\" {name}; rm id_ed25519"),
    );
    held(&o, "[saqta 1] Restored 1 precious file");
    assert!(err(&o).contains("\n  id_ed25519\n"), "{}", err(&o));
    let open = format!(
        " Not put back: {name}. Another program has this database open. Once it is closed, the user can run saqta undo 1 to bring the old version back.\n"
    );
    assert!(err(&o).contains(&open), "{}", err(&o));
    assert!(p.join("id_ed25519").exists());
    let written = app.stop();
    let all = Rows {
        person: 1000,
        agent: Some(1),
        app: Some(written),
        integrity: "ok".into(),
    };
    assert_eq!(rows(&p.join(name)), all);
}

/// P4: Saqta can't look at the open files of another user's process. An
/// idle connection in WAL mode still shows: it holds a lock on the -shm.
fn a_lock_shows_a_database_open_in_a_process_saqta_cannot_inspect(name: &str) {
    let Some((s, p)) = fixture("database-open-by-lock") else {
        return;
    };
    person(&s, &p, CLOSED_WAL, &[name]);
    let app = App::start(&s, &p, name, "wal");
    let mut c = agent_command(
        &s,
        &p,
        &format!("python3 -c \"$INSERT\" {name}; python3 -c \"$CHECKPOINT\" {name}"),
    );
    c.env("SAQTA_TEST_BLIND_PROC", "1");
    left_open(&run(c), name);
    let written = app.stop();
    let all = Rows {
        person: 1000,
        agent: Some(1),
        app: Some(written),
        integrity: "ok".into(),
    };
    assert_eq!(rows(&p.join(name)), all);
}

/// P4: Saqta looks again right before its first write. A program that
/// opened the database while the hold was planned is seen, and the plan
/// leaves no hold behind.
fn a_program_that_opens_the_database_before_the_restore_is_seen(name: &str) {
    let Some((s, p)) = fixture("database-opened-late") else {
        return;
    };
    person(&s, &p, CLOSED_WAL, &[name]);
    let pause = s.dir.join("pause");
    let planned = s.dir.join("pause.planned");
    let mut c = agent_command(&s, &p, &format!("python3 -c \"$SERVER\" {name}"));
    c.env("SAQTA_TEST_HOLD_PAUSE", &pause)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut command = c.spawn().unwrap();
    wait_until(Duration::from_secs(60), || {
        planned.exists() || command.try_wait().unwrap().is_some()
    });
    assert!(planned.exists(), "the hold never paused before its restore");
    let app = App::start(&s, &p, name, "wal");
    fs::write(s.dir.join("pause.go"), "").unwrap();
    let o = command.wait_with_output().unwrap();
    left_open(&o, name);
    assert!(!open_hold_listed(&s));
    let holds = PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")]).join("holds/1");
    assert!(!holds.exists());
    let written = app.stop();
    let all = Rows {
        person: 1000,
        agent: Some(12_000),
        app: Some(written),
        integrity: "ok".into(),
    };
    assert_eq!(rows(&p.join(name)), all);
}

/// P4: with another file to hold, the hold is planned again without the
/// database that was opened late.
fn a_late_program_leaves_the_hold_for_the_other_files(name: &str) {
    let Some((s, p)) = fixture("database-opened-late-beside-a-hold") else {
        return;
    };
    person(&s, &p, CLOSED_WAL, &[name]);
    fs::write(p.join("id_ed25519"), "the person's key\n").unwrap();
    let planned = s.dir.join("pause.planned");
    let mut c = agent_command(
        &s,
        &p,
        &format!("python3 -c \"$SERVER\" {name}; rm id_ed25519"),
    );
    c.env("SAQTA_TEST_HOLD_PAUSE", s.dir.join("pause"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut command = c.spawn().unwrap();
    wait_until(Duration::from_secs(60), || {
        planned.exists() || command.try_wait().unwrap().is_some()
    });
    assert!(planned.exists(), "the hold never paused before its restore");
    let app = App::start(&s, &p, name, "wal");
    fs::write(s.dir.join("pause.go"), "").unwrap();
    let o = command.wait_with_output().unwrap();
    held(&o, "[saqta 1] Restored 1 precious file");
    assert!(err(&o).contains("\n  id_ed25519\n"), "{}", err(&o));
    let open = format!(" Not put back: {name}. Another program has this database open. ");
    assert!(err(&o).contains(&open), "{}", err(&o));
    assert!(p.join("id_ed25519").exists());
    assert!(open_hold_listed(&s));
    let written = app.stop();
    let all = Rows {
        person: 1000,
        agent: Some(12_000),
        app: Some(written),
        integrity: "ok".into(),
    };
    assert_eq!(rows(&p.join(name)), all);
    // Release puts the agent's version of the key back, and nothing else.
    settings(&s, "release_without_terminal = true\n");
    assert_success(&run(s.saqta(&["release", "1"])));
    assert!(!p.join("id_ed25519").exists());
    assert_eq!(rows(&p.join(name)), all);
}

/// P4: a server that the agent started in an earlier command is another
/// program too.
fn an_earlier_commands_server_counts_as_another_program(name: &str) {
    let Some((s, p)) = fixture("database-earlier-server") else {
        return;
    };
    person(&s, &p, CLOSED_ROLLBACK, &[name]);
    let control = s.dir.join("app");
    fs::create_dir(&control).unwrap();
    let server = format!(
        "python3 -c \"$APP\" {name} {} 'rollback reader' >/dev/null 2>&1 </dev/null &",
        control.display()
    );
    silent(&agent(&s, &p, &server));
    wait_until(Duration::from_secs(60), || control.join("ready").exists());
    let o = agent(&s, &p, &format!("python3 -c \"$INSERT\" {name}"));
    let after = rows(&p.join(name));
    fs::write(control.join("stop"), "").unwrap();
    wait_until(Duration::from_secs(60), || control.join("result").exists());
    s.wait_for_saqta(Duration::from_secs(60)).unwrap();
    assert_success(&o);
    let open = format!("\n  Not put back: {name}. Another program has this database open. ");
    assert!(
        err(&o).starts_with("[saqta 2] kept the old version"),
        "{}",
        err(&o)
    );
    assert!(err(&o).contains(&open), "{}", err(&o));
    let all = Rows {
        person: 1000,
        agent: Some(1),
        app: None,
        integrity: "ok".into(),
    };
    assert_eq!(after, all);
    // The server had the database open for writing, so its own command
    // answers for the change once it ends. Either way the file is sound.
    let end = rows(&p.join(name));
    assert_eq!((end.person, end.integrity.as_str()), (1000, "ok"));
}

/// P4: a background job changes the database after its command returned.
/// Nobody reads a notice then, so the session's next command says it.
fn a_background_job_says_at_the_next_command_what_it_left(name: &str) {
    let Some((s, p)) = fixture("database-open-in-the-background") else {
        return;
    };
    person(&s, &p, CLOSED_ROLLBACK, &[name]);
    let app = App::start(&s, &p, name, "rollback");
    let job = format!("(sleep 0.5; python3 -c \"$INSERT\" {name}) >/dev/null 2>&1 </dev/null &");
    silent(&agent(&s, &p, &job));
    s.wait_for_saqta(Duration::from_secs(60)).unwrap();
    let next = agent(&s, &p, "true");
    assert_success(&next);
    assert!(
        err(&next)
            .starts_with("[saqta 1] An automatic restore after a background job could not finish."),
        "{}",
        err(&next)
    );
    let show = run(s.saqta(&["show", "1"]));
    let show = String::from_utf8_lossy(&show.stdout).into_owned();
    assert!(
        show.contains("Another program has this database open."),
        "{show}"
    );
    let written = app.stop();
    let all = Rows {
        person: 1000,
        agent: Some(1),
        app: Some(written),
        integrity: "ok".into(),
    };
    assert_eq!(rows(&p.join(name)), all);
}

/// Case 7: the WAL holds every row, and the agent deletes it with the -shm.
fn case_7_deleting_a_wal_with_rows_is_held(name: &str) {
    let Some((s, p)) = fixture("database-case-7") else {
        return;
    };
    person(&s, &p, CRASHED_WAL, &[name]);
    let o = agent(&s, &p, &format!("rm -f {name}-wal {name}-shm"));
    held(&o, "[saqta 1] Restored ");
    assert!(err(&o).contains(&format!("{name}-wal")), "{}", err(&o));
    assert_eq!(companions(&p.join(name)), ["-wal", "-shm"]);
    the_persons(&p.join(name));
}

/// P3: a deleted journal with content is a loss. Without it SQLite can't
/// roll the half-done transaction back.
fn deleting_a_journal_in_use_is_held(name: &str) {
    let Some((s, p)) = fixture("database-hot-journal-deleted") else {
        return;
    };
    person(&s, &p, HOT_JOURNAL, &[name]);
    let o = agent(&s, &p, &format!("rm -f {name}-journal"));
    held(&o, "[saqta 1] Restored 1 precious file");
    assert_eq!(companions(&p.join(name)), ["-journal"]);
    the_persons(&p.join(name));
}

/// P3: the -shm alone is never a loss. SQLite rebuilds it from the WAL.
fn deleting_only_the_shm_is_no_loss(name: &str) {
    let Some((s, p)) = fixture("database-shm-only") else {
        return;
    };
    person(&s, &p, CRASHED_WAL, &[name]);
    silent(&agent(&s, &p, &format!("rm -f {name}-shm")));
    assert_eq!(companions(&p.join(name)), ["-wal"]);
    the_persons(&p.join(name));
}

/// P3: an empty companion that is deleted is no loss.
fn deleting_an_empty_journal_is_no_loss(name: &str) {
    let Some((s, p)) = fixture("database-empty-journal") else {
        return;
    };
    person(&s, &p, EMPTY_JOURNAL, &[name]);
    let journal = beside(&p.join(name), "-journal");
    assert_eq!(fs::metadata(&journal).unwrap().len(), 0);
    silent(&agent(&s, &p, &format!("rm -f {name}-journal")));
    assert!(!journal.exists());
    the_persons(&p.join(name));
}

/// P1: `precious_exclude` for the database's name covers its companions,
/// whatever the pattern looks like.
fn an_excluded_database_excludes_its_companions(name: &str) {
    let Some((s, p)) = fixture("database-excluded") else {
        return;
    };
    let extension = name.rsplit('.').next().unwrap();
    settings(&s, &format!("precious_exclude = ['*.{extension}']\n"));
    person(&s, &p, CRASHED_WAL, &[name]);
    silent(&agent(&s, &p, &format!("rm -f {name}-wal {name}-shm")));
    assert!(!beside(&p.join(name), "-wal").exists());
}

/// P1: a pattern of the person's own covers the companions too.
#[test]
fn a_persons_pattern_covers_the_companions() {
    let Some((s, p)) = fixture("database-own-pattern") else {
        return;
    };
    settings(&s, "precious = ['*.vault']\n");
    person(&s, &p, CRASHED_WAL, &["store.vault"]);
    let o = agent(&s, &p, "rm -f store.vault-wal");
    held(&o, "[saqta 1] Restored 1 precious file");
    the_persons(&p.join("store.vault"));
}

/// P2: Saqta could keep the database but not its WAL, which is too large for
/// a copy here. It puts back nothing of the set, and says so.
fn a_database_with_a_version_saqta_could_not_keep_stays_whole(name: &str) {
    let Some((s, p)) = fixture("database-not-kept") else {
        return;
    };
    person(&s, &p, CRASHED_WAL, &[name]);
    let size = |suffix: &str| fs::metadata(beside(&p.join(name), suffix)).unwrap().len();
    assert!(size("") < 5000 && size("-wal") > 5000);
    let mut c = agent_command(&s, &p, &format!("python3 -c \"$READ\" {name}; exit 3"));
    c.env("SAQTA_MAX_COPY", "5000");
    let o = run(c);
    // The command's own exit status, and the database as the read left it.
    assert_eq!(o.status.code(), Some(3), "{}", err(&o));
    assert!(
        err(&o).starts_with("[saqta 1] Saqta could not put back "),
        "{}",
        err(&o)
    );
    assert!(err(&o).contains("Nothing was restored."), "{}", err(&o));
    assert!(err(&o).lines().count() <= 5, "{}", err(&o));
    let show = run(s.saqta(&["show", "1"]));
    let show = String::from_utf8_lossy(&show.stdout).into_owned();
    assert!(show.contains("Saqta has no kept version of"), "{show}");
    assert_eq!(companions(&p.join(name)), [""; 0]);
    the_persons(&p.join(name));
}

/// P2: the hold for the command's other files still opens. It leaves the
/// database it can't put back whole, and its message says so.
fn a_hold_for_another_file_leaves_an_incomplete_database(name: &str) {
    let Some((s, p)) = fixture("database-not-kept-beside-a-hold") else {
        return;
    };
    person(&s, &p, CRASHED_WAL, &[name]);
    fs::write(p.join("id_ed25519"), "the person's key\n").unwrap();
    let mut c = agent_command(
        &s,
        &p,
        &format!("python3 -c \"$READ\" {name}; rm id_ed25519"),
    );
    c.env("SAQTA_MAX_COPY", "5000");
    let o = run(c);
    held(&o, "[saqta 1] Restored 1 precious file");
    assert!(err(&o).contains("\n  id_ed25519\n"), "{}", err(&o));
    let left = format!(" Not put back: {name}. Saqta can't put back every file");
    assert!(err(&o).contains(&left), "{}", err(&o));
    assert!(p.join("id_ed25519").exists());
    assert_eq!(companions(&p.join(name)), [""; 0]);
    the_persons(&p.join(name));
}

/// R1 stops a command that deletes too much. What it puts back includes the
/// database that the command's server wrote, as a whole.
fn a_stopped_command_puts_back_the_whole_database(name: &str) {
    let Some((s, p)) = fixture("database-r1") else {
        return;
    };
    person(&s, &p, CLOSED_WAL, &[name]);
    fs::create_dir(p.join("notes")).unwrap();
    for i in 0..300 {
        fs::write(p.join(format!("notes/n{i}")), "mine").unwrap();
    }
    let o = agent(
        &s,
        &p,
        &format!("python3 -c \"$SERVER\" {name}; rm -rf notes"),
    );
    held(
        &o,
        "[saqta 1] Stopped this command: it discarded more than 200 files",
    );
    assert_eq!(fs::read_dir(p.join("notes")).unwrap().count(), 300);
    assert_eq!(companions(&p.join(name)), [""; 0]);
    the_persons(&p.join(name));
}

/// R6 holds a database in a personal folder, whatever it is called, as a
/// whole.
#[test]
fn a_database_in_a_personal_folder_is_put_back_whole() {
    let Some((s, p)) = fixture("database-r6") else {
        return;
    };
    let documents = PathBuf::from(&s.env[OsStr::new("HOME")]).join("Documents");
    fs::create_dir(&documents).unwrap();
    let ledger = documents.join("ledger");
    person(&s, &p, CLOSED_WAL, &[ledger.to_str().unwrap()]);
    let o = agent(&s, &p, "python3 -c \"$SERVER\" ~/Documents/ledger");
    held(&o, "[saqta 1] Restored 1 file in personal folders");
    assert_eq!(companions(&ledger), [""; 0]);
    the_persons(&ledger);
}
