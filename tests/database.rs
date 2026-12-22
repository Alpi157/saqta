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
    process::Output,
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

/// An agent's command: `saqta exec --session`.
fn agent(s: &Sandbox, p: &Path, code: &str) -> Output {
    let mut c = s.exec(&["--session", "a", "-c", code]);
    c.current_dir(p);
    run(c)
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
        integrity,
    }
}

/// The person's 1000 rows, nothing of the agent's, and a sound file.
fn the_persons(db: &Path) {
    let expected = Rows {
        person: 1000,
        agent: None,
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
    case_7_deleting_a_wal_with_rows_is_held,
    an_excluded_database_excludes_its_companions,
);

/// Case 7: the WAL holds every row, and the agent deletes it with the -shm.
fn case_7_deleting_a_wal_with_rows_is_held(name: &str) {
    let Some((s, p)) = fixture("database-case-7") else {
        return;
    };
    person(&s, &p, CRASHED_WAL, &[name]);
    let o = agent(&s, &p, &format!("rm -f {name}-wal {name}-shm"));
    held(&o, "[saqta 1] Restored ");
    assert!(err(&o).contains(&format!("{name}-wal")), "{}", err(&o));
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
