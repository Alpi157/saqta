//! show, log and status inside an agent's command (decision 0062). They print
//! what they print outside, and write nothing to the store.
mod common;
use common::*;
use serde_json::Value;
use std::{
    ffi::OsStr,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Output,
    time::Duration,
};

fn store(s: &Sandbox) -> PathBuf {
    s.env[OsStr::new("SAQTA_HOME")].clone().into()
}
fn folder(s: &Sandbox, id: u64) -> PathBuf {
    store(s).join(format!("cmd/{id}"))
}
fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}
fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}
/// A project with the production rules on. A test closes holds without a
/// terminal, which only the person's own settings can allow.
fn fixture(name: &str) -> (Sandbox, PathBuf) {
    let (mut s, p) = capture_fixture(name);
    s.env.remove(OsStr::new("SAQTA_RULES"));
    s.env.remove(OsStr::new("SAQTA_DEBUG"));
    let config = PathBuf::from(&s.env[OsStr::new("HOME")]).join(".config/saqta");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        "release_without_terminal = true\n",
    )
    .unwrap();
    (s, p)
}
fn outside(s: &Sandbox, p: &Path, args: &str) -> Output {
    let mut c = s.saqta(&args.split(' ').collect::<Vec<_>>());
    c.current_dir(p);
    run(c)
}
fn inside(s: &Sandbox, p: &Path, args: &str) -> Output {
    let mut c = s.exec(&["--session", "one", "-c", &format!("saqta {args}")]);
    c.current_dir(p);
    run(c)
}
/// The agent runs `text`, and the exit code is `code`.
fn agent(s: &Sandbox, p: &Path, text: &str, code: i32) {
    let o = script(s, p, text);
    assert_eq!(o.status.code(), Some(code), "{text}: {}", err(&o));
}
/// The JSON log's entries for commands 1 to `last`, and all newer ones.
fn entries(o: &Output, last: u64) -> (Vec<Value>, Vec<Value>) {
    assert_success(o);
    let all: Vec<Value> = serde_json::from_slice(&o.stdout).unwrap();
    all.into_iter()
        .partition(|v| v["id"].as_u64().unwrap() <= last)
}
/// Lines of the log or status that don't belong to a command after `last`.
/// The size of the store counts the command that asks, too.
fn lines(o: &Output, last: u64) -> Vec<String> {
    assert_success(o);
    let newer = |line: &str| {
        let id = line.split_whitespace().next().unwrap_or("").parse::<u64>();
        id.is_ok_and(|id| id > last) || line.starts_with("store size: ")
    };
    let text = out(o);
    text.lines()
        .filter(|l| !newer(l))
        .map(str::to_owned)
        .collect()
}
/// All three commands say inside what they say outside about commands 1 to
/// `last`. Inside goes first: outside may settle or index a record.
fn same(s: &Sandbox, p: &Path, last: u64) {
    let shows = (1..=last).flat_map(|id| [format!("show {id}"), format!("show {id} --json")]);
    let shows: Vec<_> = shows.map(|args| (inside(s, p, &args), args)).collect();
    let log = inside(s, p, "log -n 1000");
    let json = inside(s, p, "log -n 1000 --json");
    let status = inside(s, p, "status");
    for (seen, args) in shows {
        let o = outside(s, p, &args);
        assert_eq!(out(&seen), out(&o), "{args}");
        assert_eq!(err(&seen), err(&o), "{args}");
        assert_eq!(seen.status.code(), o.status.code(), "{args}");
    }
    assert_eq!(
        lines(&log, last),
        lines(&outside(s, p, "log -n 1000"), last)
    );
    assert_eq!(
        entries(&json, last).0,
        entries(&outside(s, p, "log -n 1000 --json"), last).0
    );
    let rest = |o: &Output| -> Vec<String> {
        let mut lines = lines(o, last);
        // status ends with the newest five commands.
        lines.retain(|l| !l.trim_start().starts_with(|c: char| c.is_ascii_digit()));
        lines
    };
    assert_eq!(rest(&status), rest(&outside(s, p, "status")));
}
/// Commands 1 to 5: finished, undone, held, dismissed, and one with a refusal.
fn five(s: &Sandbox, p: &Path) {
    fs::write(p.join("a"), "one\n").unwrap();
    agent(s, p, "echo two > a; echo new > b; mkdir d; mv b d/b", 0);
    agent(s, p, "rm a", 0);
    assert_success(&undo(s, 2));
    for _ in 3..=4 {
        fs::write(p.join(".env"), "KEY=1\n").unwrap();
        agent(s, p, "rm .env", 77);
    }
    assert_success(&outside(s, p, "dismiss 4"));
    agent(s, p, "echo no > \"$SAQTA_HOME/cmd/mine\"", 2);
}
/// Command 1 is dead: its supervisor was killed, and nothing of it is left.
fn dead(s: &Sandbox, p: &Path) {
    fs::write(p.join("old"), "before\n").unwrap();
    let mut c = s.exec(&[
        "-c",
        "exec >/dev/null 2>&1; rm old; echo $$ > up; while [ ! -e release ]; do sleep 0.02; done",
    ]);
    c.current_dir(p);
    let running = Running::spawn(c, None);
    let log = folder(s, 1).join("effects.log");
    wait_until(Duration::from_secs(5), || {
        s.run_markers().len() == 1
            && fs::metadata(p.join("up")).is_ok_and(|m| m.len() > 0)
            && fs::read(&log).is_ok_and(|b| b.ends_with(b"\n"))
    });
    let shell: i32 = fs::read_to_string(p.join("up"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let supervisor = s.run_markers()[0];
    signal(supervisor, libc::SIGKILL);
    assert!(!running.output().status.success());
    fs::write(p.join("release"), "").unwrap();
    wait_until(Duration::from_secs(5), || {
        [supervisor, shell]
            .iter()
            .all(|pid| !Path::new(&format!("/proc/{pid}")).exists())
    });
}

#[test]
fn finished_commands_read_the_same_inside() {
    let (s, p) = fixture("reading-same");
    five(&s, &p);
    same(&s, &p, 5);
    let words: Vec<_> = entries(&inside(&s, &p, "log -n 1000 --json"), 5)
        .0
        .iter()
        .map(|v| ["undone", "held", "dismissed"].map(|k| v[k] == true))
        .collect();
    assert_eq!(
        words,
        [
            [false, false, false],
            [false, true, true],
            [false, true, false],
            [true, false, false],
            [false, false, false]
        ]
    );
    // The number of commands counts from the newest, as outside.
    let o = inside(&s, &p, "log -n 2 --json");
    assert_eq!(entries(&o, 0).1.len(), 2);
}

/// Also for the person's own `!` commands in Claude Code.
#[test]
fn the_command_that_asks_is_running() {
    let (s, p) = fixture("reading-running");
    agent(&s, &p, "echo one > a", 0);
    let o = inside(&s, &p, "log --json");
    let own = &entries(&o, 1).1[0];
    assert_eq!((&own["id"], &own["status"]), (&2.into(), &"running".into()));
    let o = script(&s, &p, "echo two > a; saqta show 3 --json");
    assert_success(&o);
    let own: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(own["status"], "running");
    assert_eq!(own["effects"][0]["op"], "modify", "{own}");
    let mut c = s.saqta(&["__claude-shell", "saqta show 1 && saqta status"]);
    c.current_dir(&p).env("CLAUDE_CODE_SESSION_ID", "one");
    let o = run(c);
    assert_success(&o);
    let row = out(&o);
    let row = row.lines().find(|l| l.trim_start().starts_with("4 "));
    assert!(row.unwrap().contains(" running "), "{}", out(&o));
}

/// Whatever state the store is in, reading it inside changes no file but the
/// record of the command that reads, and that has no refusal in it.
#[test]
fn reading_inside_writes_nothing() {
    let (s, p) = fixture("reading-writes");
    dead(&s, &p);
    let log = folder(&s, 1).join("effects.log");
    let mut log = fs::OpenOptions::new().append(true).open(log).unwrap();
    log.write_all(b"9\t17").unwrap();
    fs::write(p.join(".env"), "KEY=1\n").unwrap();
    agent(&s, &p, "rm .env", 77);
    let home = store(&s);
    let read = |id: u64| {
        let list = |name: &str| {
            format!(
                "cd \"$SAQTA_HOME\" && find . \\( -path ./cmd/{id} -o -path ./q/main/{id} \\) -prune -o -printf '%p %y %i %s %T@ %C@\\n' | sort > \"$HOME/project/{name}\"; cd \"$HOME/project\""
            )
        };
        let text = format!(
            "{}; saqta show 1 && saqta show 2 --json && saqta log && saqta log --json && saqta status; code=$?; {}; exit $code",
            list("before"),
            list("after"),
        );
        let o = script(&s, &p, &text);
        assert_success(&o);
        let [before, after] = ["before", "after"].map(|f| fs::read_to_string(p.join(f)).unwrap());
        assert!(before.contains("./cmd/1/effects.log f "), "{before}");
        assert_eq!(before, after);
        let effects = fs::read_to_string(folder(&s, id).join("effects.log")).unwrap();
        assert!(!effects.contains("blocked"), "{effects}");
    };
    assert!(!home.join("journal.db").exists());
    read(3);
    // What outside would settle: the cut line, the final states, the marker.
    for file in ["tail-recovery.json", "recovered-post.json"] {
        assert!(!folder(&s, 1).join(file).exists(), "{file}");
    }
    assert_eq!(s.run_markers().len(), 1);
    assert_success(&outside(&s, &p, "log"));
    assert!(home.join("journal.db").exists());
    read(4);
    // A command killed while it writes to the index leaves part of it in the WAL.
    let db = rusqlite::Connection::open(home.join("journal.db")).unwrap();
    db.execute("UPDATE imports SET stamp=x'00'", []).unwrap();
    assert!(fs::metadata(home.join("journal.db-wal")).unwrap().len() > 0);
    read(5);
}

/// The index holds the state of the last time a person looked.
#[test]
fn the_record_decides_over_an_older_index() {
    let (s, p) = fixture("reading-stale");
    five(&s, &p);
    assert_success(&outside(&s, &p, "log"));
    assert_success(&outside(&s, &p, "dismiss 3"));
    assert_success(&undo(&s, 1));
    let o = inside(&s, &p, "log -n 1000 --json");
    let old = entries(&o, 5).0;
    assert_eq!(old[2]["dismissed"], true, "{old:?}");
    assert_eq!(old[4]["undone"], true, "{old:?}");
    assert!(out(&inside(&s, &p, "show 3")).contains("hold dismissed"));
    assert!(!out(&inside(&s, &p, "status")).contains("open hold"));
    same(&s, &p, 5);
}

#[test]
fn a_missing_or_broken_index_changes_nothing() {
    let (s, p) = fixture("reading-index");
    five(&s, &p);
    let index = store(&s).join("journal.db");
    assert!(!index.exists());
    same(&s, &p, 5);
    // One that changed outside its file: only the WAL knows.
    let db = rusqlite::Connection::open(&index).unwrap();
    db.execute("UPDATE imports SET summary='{}'", []).unwrap();
    let seen = entries(&inside(&s, &p, "log -n 1000 --json"), 5).0;
    drop(db);
    for text in ["", "not a database\n"] {
        fs::write(&index, text).unwrap();
        assert_eq!(
            entries(&inside(&s, &p, "log -n 1000 --json"), 5).0,
            seen,
            "{text:?}"
        );
    }
    for file in ["journal.db", "journal.db-wal", "journal.db-shm"] {
        let _ = fs::remove_file(store(&s).join(file));
    }
    same(&s, &p, 5);
    assert_eq!(seen.len(), 5);
    assert_eq!(
        seen,
        entries(&outside(&s, &p, "log -n 1000 --json"), 5).0,
        "the records decide"
    );
}

/// A damaged record is listed with its reason beside the others.
#[test]
fn a_damaged_record_stops_nothing_inside() {
    let (s, p) = fixture("reading-damaged");
    five(&s, &p);
    fs::write(folder(&s, 2).join("meta"), "not json\n").unwrap();
    let effects = folder(&s, 1).join("effects.log");
    let text = fs::read_to_string(&effects).unwrap();
    let (first, rest) = text.split_once('\n').unwrap();
    fs::write(&effects, format!("{first}\nnot an effect\n{rest}")).unwrap();
    let path = folder(&s, 5).join("effects.log");
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("/mine\t"), "{text}");
    fs::write(&path, text.replace("/mine\t", "/mine%zz\t")).unwrap();
    let old = entries(&inside(&s, &p, "log -n 1000 --json"), 5).0;
    let words: Vec<_> = old.iter().map(|v| v["status"].as_str().unwrap()).collect();
    assert_eq!(
        words,
        ["damaged", "finished", "finished", "damaged", "damaged"]
    );
    let status = out(&inside(&s, &p, "status"));
    for id in [1, 2, 5] {
        let line = format!("damaged record, kept: command {id}: ");
        assert!(status.contains(&line), "{status}");
    }
    same(&s, &p, 5);
}

/// The supervisor died inside a line of its log. Inside, the complete lines
/// are listed, and the record waits for the person's terminal to settle it.
#[test]
fn a_record_that_needs_recovery_is_listed_as_it_is() {
    let (s, p) = fixture("reading-recovery");
    dead(&s, &p);
    let effects = folder(&s, 1).join("effects.log");
    let whole = fs::read_to_string(&effects).unwrap();
    fs::write(&effects, format!("{whole}9\t17")).unwrap();
    let json = |o: Output| -> Value {
        assert_success(&o);
        serde_json::from_slice(&o.stdout).unwrap()
    };
    let mut seen = json(inside(&s, &p, "show 1 --json"));
    assert_eq!(seen["status"], "incomplete");
    assert_eq!(
        seen["effects"].as_array().unwrap().len(),
        whole.lines().count()
    );
    let text = out(&inside(&s, &p, "show 1"));
    let note = format!(
        "the last line of {} is incomplete, so it isn't listed here",
        encoded_path(&effects)
    );
    assert!(text.lines().any(|l| l == note), "{text}");
    let log = entries(&inside(&s, &p, "log --json"), 1).0;
    assert!(!folder(&s, 1).join("tail-recovery.json").exists());
    // Outside recovers it, and then both say the same again.
    let mut settled = json(outside(&s, &p, "show 1 --json"));
    for v in [&mut seen, &mut settled] {
        assert!(v["recovery_note"].take().is_string());
    }
    assert_eq!(seen, settled);
    assert_eq!(log, entries(&outside(&s, &p, "log --json"), 1).0);
    assert!(folder(&s, 1).join("tail-recovery.json").exists());
    same(&s, &p, 1);
}

#[test]
fn an_unknown_command_gets_the_same_error_inside() {
    let (s, p) = fixture("reading-unknown");
    agent(&s, &p, "true", 0);
    for args in ["show 42", "show 42 --json"] {
        let o = inside(&s, &p, args);
        assert_eq!(o.status.code(), Some(125));
        assert!(
            err(&o).starts_with("saqta: command not found: "),
            "{}",
            err(&o)
        );
        assert_eq!(err(&o), err(&outside(&s, &p, args)));
    }
    // Nor does looking at a store that isn't there create it.
    let o = script(&s, &p, "SAQTA_HOME=$PWD/none saqta log");
    assert_success(&o);
    assert_eq!(out(&o).lines().count(), 1, "{}", out(&o));
    assert!(!p.join("none").exists());
}

/// A guard: what changes files stays with the person.
#[test]
fn guard_the_other_commands_refuse_inside() {
    let (s, p) = fixture("reading-refuse");
    five(&s, &p);
    let before = tree_hash(&p);
    let person =
        |name: &str| format!("saqta: {name} must be run by a person in their own terminal\n");
    let own = |name: &str| format!("saqta: run {name} in your own terminal\n");
    for (args, message) in [
        ("undo 1", own("undo")),
        ("undo 1 --dry-run", own("undo")),
        ("gc", own("gc")),
        ("gc --dry-run", own("gc")),
        ("release 3", person("release")),
        ("dismiss 3", person("dismiss")),
    ] {
        let o = inside(&s, &p, args);
        assert_eq!(o.status.code(), Some(125), "{args}");
        assert_eq!(err(&o), message, "{args}");
        assert_eq!(out(&o), "", "{args}");
    }
    assert_success(&inside(&s, &p, "stats"));
    assert_tree(&before, &p);
    assert!(out(&outside(&s, &p, "status")).contains("open hold: 3 "));
}
