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

/// The person's app. It keeps the database open until the test stops it,
/// then says how many rows it committed. `busy` writes all the time, though
/// never enough for SQLite to move the WAL into the database on its own.
const APP: &str = r#"
import os, sqlite3, sys, time
path, control, mode = sys.argv[1:4]
db = sqlite3.connect(path, timeout=60, isolation_level=None)
db.execute("pragma journal_mode=" + ("wal" if "wal" in mode else "delete"))
db.execute("create table if not exists app(id integer primary key, v text)")
count = 0
def write():
    global count
    db.execute("insert into app(v) values ('row')")
    count += 1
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
        .env("INSERT", INSERT);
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
    case_4_an_insert_beside_a_writing_app_is_left_alone,
    case_7_deleting_a_wal_with_rows_is_held,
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

/// Case 7: the WAL holds every row, and the agent deletes it with the -shm.
fn case_7_deleting_a_wal_with_rows_is_held(name: &str) {
    let Some((s, p)) = fixture("database-case-7") else {
        return;
    };
    person(&s, &p, CRASHED_WAL, &[name]);
    let o = agent(&s, &p, &format!("rm -f {name}-wal {name}-shm"));
    held(&o, "[saqta 1] Restored 1 precious file");
    let names = format!(
        "\n  {name}-wal; to keep each database whole, also put back or removed: {name}-shm\n"
    );
    assert!(err(&o).contains(&names), "{}", err(&o));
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
