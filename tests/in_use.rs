//! A database that the person's app has open while the agent's command
//! deletes or replaces it (decisions 0065 and 0066). The hold links the old
//! file back, which writes into no file, and the app goes on with the file it
//! has. What the app wrote in the meantime comes back with it.
//!
//! Each case runs for `dev.db` and `dev.sqlite3`, with an app that commits
//! rows without a pause and with an idle one. The busy app races with the
//! command and the restore for real. The agent's command waits until the app
//! has tried more rows after the delete, so the race always happens.
mod common;
use common::*;
use rusqlite::Connection;
use std::{
    collections::HashSet,
    ffi::OsStr,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Child, Output},
    time::Duration,
};

/// A database with the person's 1000 rows, closed cleanly, in the journal
/// mode named by the second argument.
const CLOSED: &str = r#"
import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
db.execute("pragma journal_mode=" + sys.argv[2])
db.execute("create table person(id integer primary key, v text)")
db.executemany("insert into person(v) values (?)", [("p%d" % i,) for i in range(1000)])
db.commit()
db.close()
"#;

/// The person's app. It keeps the database open until the test stops it.
/// `busy` commits one row after the other without a pause, `paced` one
/// every 5 ms. `idle` commits five rows when the test asks. Each row has its own number, and the app
/// says in the end which numbers SQLite refused, so the test knows every row
/// that the app counts as committed.
const APP: &str = r#"
import json, os, sqlite3, sys, time
path, control, mode = sys.argv[1:4]
db = sqlite3.connect(path, timeout=60, isolation_level=None)
db.execute("pragma journal_mode=" + ("wal" if "wal" in mode else "delete"))
db.execute("create table if not exists app(n integer primary key)")
failed, n = [], 0
def put(name, value):
    with open("%s/%s.tmp" % (control, name), "w") as f:
        f.write(str(value))
    os.rename("%s/%s.tmp" % (control, name), "%s/%s" % (control, name))
def write():
    global n
    n += 1
    try:
        db.execute("insert into app(n) values (?)", (n,))
    except sqlite3.Error:
        failed.append(n)
    put("tried", n)
    put("committed", n - len(failed))
write()
open(control + "/ready", "w").close()
step = 1
while not os.path.exists(control + "/stop"):
    if "busy" in mode:
        write()
    elif "paced" in mode:
        write()
        time.sleep(0.005)
    elif os.path.exists("%s/write-%d" % (control, step)):
        for row in range(5):
            write()
        put("done-%d" % step, n)
        step += 1
    else:
        time.sleep(0.01)
db.close()
put("result", json.dumps({"last": n, "failed": failed}))
"#;

/// The person's app in the middle of a transaction in rollback mode: pages
/// are in the file already, and the journal can roll them back. It commits
/// when the test says so.
const IN_A_TRANSACTION: &str = r#"
import os, sqlite3, sys, time
path, control = sys.argv[1:3]
db = sqlite3.connect(path, timeout=60, isolation_level=None)
db.execute("pragma cache_size=5")
db.execute("begin")
db.execute("update person set v = 'changed' || v || '%s'" % ("x" * 200))
open(control + "/ready", "w").close()
while not os.path.exists(control + "/go"):
    time.sleep(0.01)
try:
    db.execute("commit")
except sqlite3.Error:
    pass
open(control + "/done", "w").close()
while not os.path.exists(control + "/stop"):
    time.sleep(0.01)
db.close()
"#;

/// The person's app in rollback mode. When the agent's new database has a
/// journal on disk that SQLite takes for one to roll back, the app uses its
/// connection once. SQLite in the app then plays that journal into the
/// app's own file, the old one.
const READS_WHEN_HOT: &str = r#"
import os, sqlite3, sys, time
path, control = sys.argv[1:3]
db = sqlite3.connect(path, timeout=60, isolation_level=None)
db.execute("pragma journal_mode=delete")
db.execute("select count(*) from person").fetchone()
open(control + "/ready", "w").close()
while not os.path.exists(control + "/hot"):
    time.sleep(0.01)
try:
    db.execute("select count(*) from person").fetchone()
except sqlite3.Error:
    pass
open(control + "/used", "w").close()
while not os.path.exists(control + "/stop"):
    time.sleep(0.01)
db.close()
"#;

/// The agent makes a new database in one transaction that is larger than
/// the page cache. SQLite then writes pages into the file before the
/// commit, and syncs the journal first. In that state the agent's program
/// waits until the person's app has used its connection.
const BIG_NEWDB: &str = r#"
import os, sqlite3, sys, time
path, control = sys.argv[1:3]
db = sqlite3.connect(path, timeout=60, isolation_level=None)
db.execute("pragma cache_size=10")
db.execute("begin")
db.execute("create table agent(id integer primary key, v text)")
db.executemany("insert into agent(v) values (?)", [("a" * 1000,) for i in range(3000)])
open(control + "/hot", "w").close()
for i in range(6000):
    if os.path.exists(control + "/used"):
        break
    time.sleep(0.01)
try:
    db.execute("commit")
except sqlite3.Error:
    pass
db.close()
"#;

/// A second program of the person. It opens the new database as soon as
/// one is at the name, and keeps it open.
const SECOND: &str = r#"
import os, sqlite3, sys, time
path, control = sys.argv[1:3]
old = os.stat(path).st_ino
open(control + "/watching", "w").close()
while True:
    try:
        if os.stat(path).st_ino != old and os.path.getsize(path) > 0:
            break
    except OSError:
        pass
db = sqlite3.connect(path, timeout=60)
db.execute("select count(*) from sqlite_master").fetchone()
open(control + "/opened", "w").close()
while not os.path.exists(control + "/stop"):
    time.sleep(0.01)
db.close()
"#;

/// The agent makes a new database with one row of its own.
const NEWDB: &str = r#"
import sqlite3, sys
db = sqlite3.connect(sys.argv[1], timeout=60)
db.execute("create table agent(id integer primary key, v text)")
db.execute("insert into agent(v) values ('the agent''s row')")
db.commit()
db.close()
"#;

/// A project whose git ignores its databases, with Saqta's rules on, and a
/// person who may release without a terminal.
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
    fs::write(p.join(".gitignore"), "*.db*\n*.sqlite3*\nfresh\n").unwrap();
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

fn err(o: &Output) -> &str {
    std::str::from_utf8(&o.stderr).unwrap()
}

fn out(o: &Output) -> &str {
    std::str::from_utf8(&o.stdout).unwrap()
}

fn beside(db: &Path, suffix: &str) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// A program of the person, running outside Saqta, with its control folder.
struct Program {
    child: Child,
    control: PathBuf,
}

impl Program {
    fn start(s: &Sandbox, p: &Path, folder: &str, code: &str, args: &[&str], ready: &str) -> Self {
        let control = s.dir.join(folder);
        fs::create_dir(&control).unwrap();
        let mut c = s.command("python3");
        c.current_dir(p).args(["-c", code, args[0]]).arg(&control);
        c.args(&args[1..]);
        let program = Self {
            child: c.spawn().unwrap(),
            control,
        };
        program.wait_for(ready);
        program
    }

    fn wait_for(&self, file: &str) {
        wait_until(Duration::from_secs(60), || self.control.join(file).exists());
    }

    fn number(&self, file: &str) -> u64 {
        let text = fs::read_to_string(self.control.join(file)).unwrap();
        text.parse().unwrap()
    }

    fn stop(&mut self) {
        fs::write(self.control.join("stop"), "").unwrap();
        assert!(self.child.wait().unwrap().success());
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The rows that the app counts as committed: every number up to `last`
/// that SQLite did not refuse.
struct Committed {
    last: i64,
    failed: HashSet<i64>,
}

/// One case: a project with the person's database and their app on it.
struct Case {
    s: Sandbox,
    p: PathBuf,
    name: String,
    app: Program,
    busy: bool,
    step: u32,
}

impl Case {
    /// `mode` is `wal` or `rollback`.
    fn start(test: &str, name: &str, mode: &str, busy: bool) -> Option<Self> {
        Self::start_as(test, name, mode, if busy { "busy" } else { "idle" })
    }

    /// `kind` is `busy`, `paced` or `idle`.
    fn start_as(test: &str, name: &str, mode: &str, kind: &str) -> Option<Self> {
        let busy = kind != "idle";
        let (s, p) = fixture(&format!("{test}-{mode}-{kind}"))?;
        let journal = if mode == "wal" { "wal" } else { "delete" };
        let mut c = s.command("python3");
        c.current_dir(&p).args(["-c", CLOSED, name, journal]);
        assert_success(&run(c));
        let app = Program::start(
            &s,
            &p,
            "app",
            APP,
            &[name, &format!("{mode} {kind}")],
            "ready",
        );
        Some(Self {
            s,
            p,
            name: name.to_owned(),
            app,
            busy,
            step: 0,
        })
    }

    fn db(&self) -> PathBuf {
        self.p.join(&self.name)
    }

    /// An agent's command: `saqta exec --session`. `eval "$WAIT"` in it
    /// waits until the busy app has tried twenty more rows.
    fn agent_command(&self, code: &str) -> std::process::Command {
        let tried = self.app.control.join("tried");
        let wait = if self.busy {
            format!(
                "t=$(cat '{0}'); i=0; while [ \"$(cat '{0}')\" -le $((t+20)) ] && [ $i -lt 200000 ]; do i=$((i+1)); done",
                tried.display()
            )
        } else {
            ":".into()
        };
        let mut c = self.s.exec(&["--session", "a", "-c", code]);
        c.current_dir(&self.p).env("WAIT", wait).env("NEWDB", NEWDB);
        c
    }

    fn agent(&self, code: &str) -> Output {
        run(self.agent_command(code))
    }

    /// The app goes on: it commits more rows.
    fn goes_on(&mut self) {
        if self.busy {
            let before = self.app.number("committed");
            wait_until(Duration::from_secs(60), || {
                self.app.number("committed") >= before + 20
            });
        } else {
            let before = self.app.number("committed");
            self.step += 1;
            fs::write(self.app.control.join(format!("write-{}", self.step)), "").unwrap();
            self.app.wait_for(&format!("done-{}", self.step));
            assert_eq!(self.app.number("committed"), before + 5);
        }
    }

    /// Stop the app. It closes the database first.
    fn stop(&mut self) -> Committed {
        self.app.stop();
        let result = fs::read_to_string(self.app.control.join("result")).unwrap();
        let result: serde_json::Value = serde_json::from_str(&result).unwrap();
        let failed = result["failed"].as_array().unwrap();
        Committed {
            last: result["last"].as_i64().unwrap(),
            failed: failed.iter().map(|n| n.as_i64().unwrap()).collect(),
        }
    }

    fn saqta(&self, args: &[&str]) -> Output {
        run(self.s.saqta(args))
    }
}

/// The person's 1000 rows and every row that the app counts as committed
/// are in `db`, the file is sound, and nothing of the agent's is in it.
fn all_rows_in(db: &Path, committed: &Committed) {
    let open = Connection::open(db).unwrap();
    let integrity: String = open
        .query_row("pragma integrity_check(1)", [], |row| row.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
    let person: i64 = open
        .query_row("select count(*) from person", [], |row| row.get(0))
        .unwrap();
    assert_eq!(person, 1000);
    let mut rows = open.prepare("select n from app").unwrap();
    let have: HashSet<i64> = rows
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let missing: Vec<i64> = (1..=committed.last)
        .filter(|n| !committed.failed.contains(n) && !have.contains(n))
        .collect();
    assert!(
        missing.is_empty(),
        "{} committed rows are missing, first {:?}",
        missing.len(),
        missing.first()
    );
    assert!(!has_table(&open, "agent"));
}

fn has_table(open: &Connection, table: &str) -> bool {
    open.query_row(
        "select count(*) from sqlite_master where name = ?1",
        [table],
        |row| row.get::<_, i64>(0),
    )
    .unwrap()
        == 1
}

/// `db` is the agent's new database: its one row, and nothing of the
/// person's.
fn the_agents(db: &Path) {
    let open = Connection::open(db).unwrap();
    let agent: i64 = open
        .query_row("select count(*) from agent", [], |row| row.get(0))
        .unwrap();
    assert_eq!(agent, 1);
    assert!(!has_table(&open, "person"));
    assert!(!has_table(&open, "app"));
}

fn held(o: &Output, prefix: &str) {
    assert_eq!(o.status.code(), Some(77), "{}", err(o));
    assert!(err(o).starts_with(prefix), "{}", err(o));
    assert_eq!(err(o).lines().count(), 5, "{}", err(o));
}

/// The app is stopped and its rows are checked. Then `saqta release` brings
/// the agent's new database back, and undoing the release brings back the
/// person's, with every row.
fn release_brings_the_agents_database(case: &Case, committed: &Committed) {
    let db = case.db();
    assert_success(&case.saqta(&["release", "1"]));
    the_agents(&db);
    assert_success(&case.saqta(&["undo", "2"]));
    all_rows_in(&db, committed);
}

macro_rules! for_both_names {
    ($($(#[$attribute:meta])* $case:ident),* $(,)?) => {
        mod dev_db {
            $($(#[$attribute])* #[test] fn $case() { super::$case("dev.db"); })*
        }
        mod dev_sqlite3 {
            $($(#[$attribute])* #[test] fn $case() { super::$case("dev.sqlite3"); })*
        }
    };
}

for_both_names!(
    case_a_every_file_of_a_wal_database_in_use_is_deleted,
    case_b_a_new_database_after_every_file_was_deleted,
    case_c_a_new_database_in_the_place_of_one_in_use,
    case_c_a_seed_file_moved_over_a_database_in_use,
    case_d_a_rollback_database_in_use_is_deleted,
    a_new_database_that_a_second_program_has_open_is_left_alone,
    release_waits_until_the_app_has_closed_the_database,
    a_stale_journal_is_not_put_back_over_a_later_commit,
    a_journal_that_the_agent_made_is_no_reason_to_leave_a_database,
    a_database_that_its_app_emptied_is_not_put_back_as_if_whole,
    #[cfg(debug_assertions)]
    undo_puts_a_database_in_use_back_after_a_restore_that_could_not_start,
);

fn delete_all(name: &str) -> String {
    format!("rm -f {name} {name}-wal {name}-shm {name}-journal")
}

/// Case A: the app writes in WAL mode, and the agent deletes every file of
/// the database. The app goes on writing to the files it has open, which
/// are Saqta's kept versions. They go back as they are now (Q2).
fn case_a_every_file_of_a_wal_database_in_use_is_deleted(name: &str) {
    for busy in [true, false] {
        let Some(mut case) = Case::start("in-use-a", name, "wal", busy) else {
            return;
        };
        let o = case.agent(&format!("{}; eval \"$WAIT\"", delete_all(name)));
        held(&o, "[saqta 1] Restored 2 precious files");
        case.goes_on();
        let committed = case.stop();
        all_rows_in(&case.db(), &committed);
    }
}

/// Case B: as A, and the same command then makes a new database. Nobody
/// else has the new one open, so the hold takes it away, keeps it for
/// release and links the old files back (Q1).
fn case_b_a_new_database_after_every_file_was_deleted(name: &str) {
    for busy in [true, false] {
        let Some(mut case) = Case::start("in-use-b", name, "wal", busy) else {
            return;
        };
        let o = case.agent(&format!(
            "{}; eval \"$WAIT\"; python3 -c \"$NEWDB\" {name}",
            delete_all(name)
        ));
        held(&o, "[saqta 1] Restored 2 precious files");
        case.goes_on();
        let committed = case.stop();
        all_rows_in(&case.db(), &committed);
        release_brings_the_agents_database(&case, &committed);
    }
}

/// Case C: the agent deletes the database and makes a new one.
///
/// In rollback mode the two databases share the name of their journal, and
/// SQLite rolls back a journal that it finds there. That happens with or
/// without Saqta, and it can go three ways:
/// - Nobody looks while the other's journal is there. The old file goes
///   back with every row. This is what the test is for.
/// - The app uses its connection while the new database's journal is
///   there. SQLite in the app rolls it back into the app's own file, the
///   old one, and empties it or cuts it short.
/// - The agent's program opens the new database while the app's journal is
///   there, and SQLite in it deletes that journal.
///
/// An app that tries a row without any pause looks at the journal's name
/// all the time, so the rollback case has an app that commits a row every
/// 5 ms. In the second and third way Saqta must not claim the database, and
/// the test says with `--nocapture` which way a run went.
fn case_c_a_new_database_in_the_place_of_one_in_use(name: &str) {
    for (mode, kind) in [
        ("wal", "busy"),
        ("wal", "idle"),
        ("rollback", "paced"),
        ("rollback", "idle"),
    ] {
        let Some(mut case) = Case::start_as("in-use-c-new", name, mode, kind) else {
            return;
        };
        let old = fs::metadata(case.db()).unwrap();
        let o = case.agent(&format!(
            "rm -f {name}; python3 -c \"$NEWDB\" {name}; eval \"$WAIT\""
        ));
        if kind == "paced"
            && let Some(way) = sqlite_took_the_journal(&case, &o, &old)
        {
            println!("NOTE: {name}: {way}");
            // Nothing is claimed, and the old file is not at the name.
            assert_success(&o);
            assert_ne!(
                fs::metadata(case.db()).map(|new| new.ino()).ok(),
                Some(old.ino())
            );
            case.stop();
            continue;
        }
        if kind == "paced" {
            println!("NOTE: {name}: put back with every row");
        }
        held(&o, "[saqta 1] Restored ");
        case.goes_on();
        let committed = case.stop();
        all_rows_in(&case.db(), &committed);
        release_brings_the_agents_database(&case, &committed);
    }
}

/// Case C: the agent moves a new database over the old one. Only the
/// database itself is replaced. In WAL mode the -wal and the -shm stay
/// untouched and open: they don't matter to the restore (Q1).
fn case_c_a_seed_file_moved_over_a_database_in_use(name: &str) {
    for (mode, busy) in [
        ("wal", true),
        ("wal", false),
        ("rollback", true),
        ("rollback", false),
    ] {
        let Some(mut case) = Case::start("in-use-c-move", name, mode, busy) else {
            return;
        };
        let db = case.db();
        let inode = |suffix: &str| {
            fs::metadata(beside(&db, suffix))
                .map(|file| file.ino())
                .ok()
        };
        let (old, wal, shm) = (inode(""), inode("-wal"), inode("-shm"));
        assert_eq!(wal.is_some(), mode == "wal");
        let o = case.agent(&format!(
            "python3 -c \"$NEWDB\" fresh && mv fresh {name}; eval \"$WAIT\""
        ));
        held(&o, "[saqta 1] Restored 1 precious file");
        assert_eq!(inode(""), old);
        assert_eq!((inode("-wal"), inode("-shm")), (wal, shm));
        // The agent made `fresh` in the same command, so it is gone too.
        assert!(!case.p.join("fresh").exists());
        case.goes_on();
        let committed = case.stop();
        all_rows_in(&db, &committed);
        release_brings_the_agents_database(&case, &committed);
        assert!(!case.p.join("fresh").exists());
    }
}

/// Case D: the app writes in rollback mode, and the agent deletes the
/// database. SQLite refuses the app's rows while the name is gone. The app
/// goes on once the file is back.
fn case_d_a_rollback_database_in_use_is_deleted(name: &str) {
    for busy in [true, false] {
        let Some(mut case) = Case::start("in-use-d", name, "rollback", busy) else {
            return;
        };
        let o = case.agent(&format!("rm -f {name}; eval \"$WAIT\""));
        held(&o, "[saqta 1] Restored 1 precious file");
        case.goes_on();
        let committed = case.stop();
        all_rows_in(&case.db(), &committed);
    }
}

/// Q1: a second program of the person already has the agent's new database
/// open. Putting the old one back would take that file away from it, so
/// the whole database stays, with the notice. Undo brings the old version
/// back once both programs are closed.
fn a_new_database_that_a_second_program_has_open_is_left_alone(name: &str) {
    let Some(mut case) = Case::start("in-use-second-program", name, "rollback", false) else {
        return;
    };
    let mut second = Program::start(&case.s, &case.p, "second", SECOND, &[name], "watching");
    let opened = second.control.join("opened");
    let o = case.agent(&format!(
        "rm -f {name}; python3 -c \"$NEWDB\" {name}; while [ ! -e '{}' ]; do :; done",
        opened.display()
    ));
    assert_success(&o);
    assert!(
        err(&o).starts_with("[saqta 1] kept the old version"),
        "{}",
        err(&o)
    );
    let notice = format!(
        "\n  Not put back: {name}. Another program has this database open. Once it is closed, the user can run saqta undo 1 to bring the old version back.\n"
    );
    assert!(err(&o).ends_with(&notice), "{}", err(&o));
    the_agents(&case.db());
    second.stop();
    let committed = case.stop();
    assert_success(&case.saqta(&["undo", "1"]));
    all_rows_in(&case.db(), &committed);
}

/// Q2: after the hold of case B the app goes on writing. Release would take
/// the files away from it, so it refuses and names what works. Once the app
/// has closed the database, release brings the agent's database, and its
/// undo the person's.
fn release_waits_until_the_app_has_closed_the_database(name: &str) {
    let Some(mut case) = Case::start("in-use-release", name, "wal", true) else {
        return;
    };
    let o = case.agent(&format!(
        "{}; eval \"$WAIT\"; python3 -c \"$NEWDB\" {name}",
        delete_all(name)
    ));
    held(&o, "[saqta 1] Restored 2 precious files");
    case.goes_on();
    let o = case.saqta(&["release", "1"]);
    assert_eq!(o.status.code(), Some(125), "{}", err(&o));
    for part in [
        "a program still has it open. Hold kept.",
        "run saqta release 1 again",
        "saqta dismiss 1",
    ] {
        assert!(err(&o).contains(part), "{}", err(&o));
    }
    case.goes_on();
    let committed = case.stop();
    all_rows_in(&case.db(), &committed);
    release_brings_the_agents_database(&case, &committed);
}

/// The app is in the middle of a transaction in rollback mode when the
/// agent deletes the database and its journal. The app then commits into
/// the file it has open. Back at its name, the old journal would make
/// SQLite undo that commit, so Saqta puts neither file back and keeps both.
fn a_stale_journal_is_not_put_back_over_a_later_commit(name: &str) {
    let Some((s, p)) = fixture("in-use-stale-journal") else {
        return;
    };
    let mut c = s.command("python3");
    c.current_dir(&p).args(["-c", CLOSED, name, "delete"]);
    assert_success(&run(c));
    let mut app = Program::start(&s, &p, "app", IN_A_TRANSACTION, &[name], "ready");
    let db = p.join(name);
    assert!(fs::metadata(beside(&db, "-journal")).unwrap().len() > 0);
    let mut c = s.exec(&["--session", "a", "-c"]);
    c.arg(format!(
        "rm -f {name} {name}-journal; touch '{0}/go'; while [ ! -e '{0}/done' ]; do :; done",
        app.control.display()
    ));
    c.current_dir(&p);
    let o = run(c);
    assert_success(&o);
    assert!(
        err(&o).starts_with("[saqta 1] Saqta could not put back 2 files"),
        "{}",
        err(&o)
    );
    assert!(!db.exists() && !beside(&db, "-journal").exists());
    app.stop();
    // Plain undo refuses too, and names the command that keeps both.
    let o = run(s.saqta(&["undo", "1"]));
    assert_eq!(o.status.code(), Some(125), "{}", err(&o));
    assert!(err(&o).contains("pre-image changed for"), "{}", err(&o));
    assert!(err(&o).contains("saqta undo 1 --force"), "{}", err(&o));
    assert!(!db.exists());
}

/// Q2 for plain undo: the restore could not start, and the app goes on
/// with the files it has open. `saqta undo` then links them back as they
/// are now, with every row.
#[cfg(debug_assertions)]
fn undo_puts_a_database_in_use_back_after_a_restore_that_could_not_start(name: &str) {
    for (mode, busy) in [
        ("wal", true),
        ("wal", false),
        ("rollback", true),
        ("rollback", false),
    ] {
        let Some(mut case) = Case::start("in-use-undo", name, mode, busy) else {
            return;
        };
        let delete = if mode == "wal" {
            delete_all(name)
        } else {
            format!("rm -f {name}")
        };
        let mut c = case.agent_command(&format!("{delete}; eval \"$WAIT\""));
        c.env("SAQTA_TEST_FAIL_RESTORE_AFTER", "0");
        let o = run(c);
        assert_success(&o);
        assert!(err(&o).contains("could not put back"), "{}", err(&o));
        assert!(!case.db().exists());
        if mode == "wal" {
            // In WAL mode SQLite takes rows while the files have no name.
            case.goes_on();
        }
        assert_success(&case.saqta(&["undo", "1"]));
        case.goes_on();
        let committed = case.stop();
        all_rows_in(&case.db(), &committed);
    }
}

/// For case C in rollback mode: SQLite rolled back a journal that it found
/// at the shared name, in the app or in the agent's program. Says which,
/// after checking that Saqta's message says the same. `old` is the
/// database before the command.
fn sqlite_took_the_journal(case: &Case, o: &Output, old: &fs::Metadata) -> Option<&'static str> {
    let kept = kept_files(&case.s);
    if let Some(kept) = kept.iter().find(|kept| kept.ino() == old.ino())
        && kept.len() < old.len()
    {
        let said = if kept.len() == 0 {
            "the program that had it open emptied it"
        } else {
            "the program that had it open cut it short"
        };
        assert!(err(o).contains(said), "{}", err(o));
        assert!(err(o).contains("could not put back"), "{}", err(o));
        return Some("SQLite in the app rolled the new journal back into the old file");
    }
    let shown = case.saqta(&["show", "1"]);
    let journal = format!("{}-journal ", case.db().display());
    let deleted = out(&shown).lines().any(|line| {
        line.contains(&journal) && line.contains(" delete ") && line.contains(" hard link ")
    });
    if deleted {
        assert!(
            err(o).contains("[saqta 1] Saqta could not put back 2 files"),
            "{}",
            err(o)
        );
        return Some("SQLite in the agent's program deleted the app's journal");
    }
    None
}

/// The kept versions that command 1 has in the store.
fn kept_files(s: &Sandbox) -> Vec<fs::Metadata> {
    let store = PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")]).join("q/main/1");
    fs::read_dir(store)
        .unwrap()
        .map(|entry| entry.unwrap().metadata().unwrap())
        .collect()
}

/// The app is in the middle of a transaction when the agent deletes the
/// database. The app ends the transaction and removes its own journal.
/// Only then the agent makes a journal at that name and deletes it: once as
/// a plain file, once by making a new database the way SQLite does. That
/// journal is the agent's, so it is no reason to leave the database out.
/// The file goes back as the app left it.
fn a_journal_that_the_agent_made_is_no_reason_to_leave_a_database(name: &str) {
    let plain = format!("echo junk > {name}-journal; rm -f {name}-journal");
    let database = format!("python3 -c \"$NEWDB\" {name}");
    for (variant, makes_a_journal) in [("file", plain), ("database", database)] {
        let Some((s, p)) = fixture(&format!("in-use-own-journal-{variant}")) else {
            return;
        };
        let mut c = s.command("python3");
        c.current_dir(&p).args(["-c", CLOSED, name, "delete"]);
        assert_success(&run(c));
        let mut app = Program::start(&s, &p, "app", IN_A_TRANSACTION, &[name], "ready");
        let db = p.join(name);
        let journal = beside(&db, "-journal");
        assert!(fs::metadata(&journal).unwrap().len() > 0);
        let before = fs::metadata(&db).unwrap();
        let mut c = s.exec(&["--session", "a", "-c"]);
        c.arg(format!(
            "rm -f {name}; touch '{0}/go'; while [ ! -e '{0}/done' ]; do :; done; \
             [ ! -e {name}-journal ] || exit 9; {makes_a_journal}",
            app.control.display()
        ));
        c.current_dir(&p).env("NEWDB", NEWDB);
        let o = run(c);
        held(&o, "[saqta 1] Restored 1 precious file");
        // The command did make and delete a journal with content.
        let shown = run(s.saqta(&["show", "1"]));
        let made = format!("{} ", journal.display());
        let lines = |operation: &str| {
            out(&shown)
                .lines()
                .filter(|line| line.contains(&made) && line.contains(operation))
                .count()
        };
        assert!(
            lines(" create ") > 0 && lines(" delete ") > 0,
            "{}",
            out(&shown)
        );
        let after = fs::metadata(&db).unwrap();
        assert_eq!(after.ino(), before.ino());
        // The app wrote into its file after the delete: this is no file
        // that is as the command found it.
        assert_ne!(
            (after.mtime(), after.mtime_nsec(), after.len()),
            (before.mtime(), before.mtime_nsec(), before.len())
        );
        assert!(!journal.exists());
        app.stop();
        let open = Connection::open(&db).unwrap();
        let integrity: String = open
            .query_row("pragma integrity_check(1)", [], |row| row.get(0))
            .unwrap();
        assert_eq!(integrity, "ok");
        let person: i64 = open
            .query_row("select count(*) from person", [], |row| row.get(0))
            .unwrap();
        assert_eq!(person, 1000);
        assert!(!has_table(&open, "agent"));
    }
}

/// The agent deletes the database and makes a new one in a transaction
/// that is larger than the page cache. While the new database's journal is
/// on disk, the app uses its connection, and SQLite in the app empties the
/// app's old file. That happens without Saqta too. The kept file is that
/// same file, so it is empty now. Saqta doesn't put it back as if it were
/// whole, takes nothing of the agent's away and says what happened.
fn a_database_that_its_app_emptied_is_not_put_back_as_if_whole(name: &str) {
    for other_files in [false, true] {
        let Some((s, p)) = fixture(&format!("in-use-emptied-{other_files}")) else {
            return;
        };
        let mut c = s.command("python3");
        c.current_dir(&p).args(["-c", CLOSED, name, "delete"]);
        assert_success(&run(c));
        fs::write(p.join(".env"), "KEY=person\n").unwrap();
        let mut app = Program::start(&s, &p, "app", READS_WHEN_HOT, &[name], "ready");
        let db = p.join(name);
        let old = fs::metadata(&db).unwrap();
        assert!(old.len() > 0);
        let also = if other_files { "rm -f .env; " } else { "" };
        let mut c = s.exec(&["--session", "a", "-c"]);
        c.arg(format!(
            "{also}rm -f {name}; python3 -c \"$BIG_NEWDB\" {name} '{}'",
            app.control.display()
        ));
        c.current_dir(&p).env("BIG_NEWDB", BIG_NEWDB);
        let o = run(c);
        assert!(app.control.join("used").exists());
        // SQLite in the app emptied the file that Saqta kept.
        let kept: Vec<_> = kept_files(&s)
            .into_iter()
            .filter(|kept| kept.ino() == old.ino())
            .collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].len(), 0, "{}", err(&o));
        let said = "the program that had it open emptied it";
        if other_files {
            held(&o, "[saqta 1] Restored 1 precious file");
            let left = format!(
                " Not put back: {name}: {said}. The user can run saqta undo 1 --force for the rest: it keeps every version. Details: saqta show 1."
            );
            assert!(err(&o).contains(&left), "{}", err(&o));
            assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "KEY=person\n");
        } else {
            assert_success(&o);
            assert_eq!(
                err(&o),
                format!(
                    "[saqta 1] Saqta could not put back 1 file this command discarded:\n  {name}\n  Nothing was restored: {said}. Details: saqta show 1\n"
                )
            );
        }
        // Nothing of the agent's is removed: its database is at the name.
        let new = fs::metadata(&db).unwrap();
        assert_ne!(new.ino(), old.ino());
        assert!(new.len() > 0);
        let shown = run(s.saqta(&["show", "1"]));
        assert!(out(&shown).contains("open emptied it"), "{}", out(&shown));
        app.stop();
        // Plain undo refuses and doesn't claim the database either.
        let o = run(s.saqta(&["undo", "1"]));
        assert_eq!(o.status.code(), Some(125), "{}", err(&o));
        assert!(err(&o).contains(said), "{}", err(&o));
        assert!(err(&o).contains("saqta undo 1 --force"), "{}", err(&o));
        assert_eq!(fs::metadata(&db).unwrap().ino(), new.ino());
        // --force leaves the path alone and keeps the emptied file.
        let o = run(s.saqta(&["undo", "1", "--force"]));
        assert_success(&o);
        let line = format!(
            "{}: not put back: the program that had it open emptied",
            db.display()
        );
        assert!(out(&o).contains(&line), "{}", out(&o));
        assert!(!out(&o).contains("restored"), "{}", out(&o));
        // The agent's database is kept too, in the recovery folder.
        assert!(!db.exists());
        let store = PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")]).join("q/main");
        let recovery = fs::read_dir(store)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|folder| {
                folder
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with("undo-1-")
            })
            .unwrap();
        let kept_new = fs::read_dir(recovery)
            .unwrap()
            .map(|entry| entry.unwrap().metadata().unwrap())
            .any(|file| file.ino() == new.ino());
        assert!(kept_new);
    }
}
