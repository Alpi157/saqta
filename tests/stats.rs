// saqta stats: every count, nothing private in the output, and lifetime
// counts that survive gc and any interruption (decision 0056).
mod common;
use common::*;
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    time::Duration,
};

const SESSION: &str = "5e55107e-0000-4000-8000-00000000c1a0";
const VERSION: &str = env!("CARGO_PKG_VERSION");

struct Store {
    s: Sandbox,
    home: PathBuf,
    project: PathBuf,
}

impl Store {
    /// Production rules, and releases without a terminal.
    fn new(name: &str) -> Self {
        let mut s = Sandbox::new(name);
        s.env.remove(OsStr::new("SAQTA_RULES"));
        s.env.insert("USER".into(), "quokka-user".into());
        s.env.insert("SHELL".into(), "/bin/bash".into());
        // No real Claude Code: a stand-in, or none.
        s.env
            .insert("PATH".into(), "/usr/local/bin:/usr/bin:/bin".into());
        let user = PathBuf::from(&s.env[OsStr::new("HOME")]);
        let config = user.join(".config/saqta/config.toml");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(config, "release_without_terminal = true\n").unwrap();
        let project = user.join("zebra-project");
        fs::create_dir(&project).unwrap();
        let mut git = s.command("git");
        git.args(["--no-optional-locks", "init", "-q"])
            .arg(&project);
        assert_success(&run(git));
        let home = PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")]);
        Self { s, home, project }
    }
    fn saqta(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut c = self.s.saqta(args);
        c.current_dir(&self.project).envs(env.iter().copied());
        run(c)
    }
    fn ok(&self, args: &[&str]) -> String {
        let o = self.saqta(args, &[]);
        assert_success(&o);
        String::from_utf8(o.stdout).unwrap()
    }
    fn exec(&self, text: &str) {
        self.ok(&["exec", "-c", text]);
    }
    fn killed(&self, args: &[&str], env: &[(&str, &str)]) {
        let o = self.saqta(args, env);
        assert_eq!(o.status.code(), Some(86), "{args:?} {env:?}: {o:?}");
    }
    fn json(&self) -> Value {
        serde_json::from_str(&self.ok(&["stats", "--json"])).unwrap()
    }
    /// Everything gc must not change: all but the store's size and last gc.
    fn counts(&self) -> Value {
        let mut v = self.json();
        v.as_object_mut().unwrap().remove("store");
        v
    }
    fn hook(&self, payload: &Value) {
        let mut c = self.s.saqta(&["hook", "claude"]);
        c.current_dir(&self.project)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = c.spawn().unwrap();
        let input = serde_json::to_vec(payload).unwrap();
        child.stdin.take().unwrap().write_all(&input).unwrap();
        assert_success(&child.wait_with_output().unwrap());
    }
    fn payload(&self, event: &str, tool: &str, id: &str, input: Value) -> Value {
        json!({
            "session_id": SESSION,
            "transcript_path": self.s.dir.join("transcript.jsonl"),
            "cwd": self.project,
            "hook_event_name": event,
            "tool_name": tool,
            "tool_input": input,
            "tool_use_id": id,
        })
    }
    /// What Claude Code's shell prefix runs, for Claude or for a person's !.
    fn claude_shell(&self, command: &str) {
        let mut c = self.s.saqta(&["__claude-shell"]);
        c.arg(format!(
            "eval '{command}' < /dev/null && pwd -P >| {}/cwd-file",
            self.s.dir.display()
        ))
        .current_dir(&self.project)
        .env("CLAUDE_CODE_SESSION_ID", SESSION);
        assert_success(&run(c));
    }
    fn claude_command(&self, command: &str, id: &str) {
        self.hook(&self.payload("PreToolUse", "Bash", id, json!({"command": command})));
        self.claude_shell(command);
        let mut post = self.payload("PostToolUse", "Bash", id, json!({"command": command}));
        post["tool_response"] = json!({"stdout": "", "stderr": ""});
        self.hook(&post);
    }
    fn claude_write(&self, name: &str, text: &str, id: &str) {
        let file = self.project.join(name);
        let input = json!({"file_path": file, "content": text});
        self.hook(&self.payload("PreToolUse", "Write", id, input.clone()));
        fs::write(&file, text).unwrap();
        let mut post = self.payload("PostToolUse", "Write", id, input);
        post["tool_response"] = json!({"type": "create", "filePath": file, "content": text});
        self.hook(&post);
    }
    /// Remove a precious file: the rules put it back and hold the command.
    fn hold(&self) -> u64 {
        fs::write(self.project.join(".env"), "SECRET=octopus\n").unwrap();
        let o = self.saqta(&["exec", "-c", "rm .env"], &[]);
        assert_eq!(o.status.code(), Some(77), "{o:?}");
        last_id(&self.s)
    }
    /// The newest three commands are kept whatever their age.
    fn pad(&self) {
        for _ in 0..3 {
            self.exec("true");
        }
    }
    const GC: [&str; 5] = ["gc", "--older-than", "0s", "--max-size", "0B"];
    fn folders(&self) -> usize {
        fs::read_dir(self.home.join("cmd")).unwrap().count()
    }
    fn ledger(&self) -> Value {
        serde_json::from_slice(&fs::read(self.home.join("stats.json")).unwrap()).unwrap()
    }
    /// One of everything stats counts.
    fn everything() -> (Self, Value) {
        Self::everything_in("stats-everything")
    }
    fn everything_in(name: &str) -> (Self, Value) {
        let t = Self::new(name);
        let version = t.s.dir.join("claude-bin");
        fs::create_dir(&version).unwrap();
        fs::write(
            version.join("claude"),
            "#!/bin/sh\necho '9.8.7 (Claude Code)'\n",
        )
        .unwrap();
        fs::set_permissions(version.join("claude"), fs::Permissions::from_mode(0o755)).unwrap();
        let mut t = t;
        let mut path = version.into_os_string();
        path.push(":");
        path.push(&t.s.env[OsStr::new("PATH")]);
        t.s.env.insert("PATH".into(), path);
        assert_success(&t.saqta(&["init"], &[]));
        assert_success(&t.saqta(&["init", "--codex"], &[]));

        t.claude_command("echo walrus > giraffe.txt", "toolu_1"); // 1
        t.claude_command("echo walrus >> giraffe.txt", "toolu_2"); // 2
        t.claude_write("penguin.txt", "walrus\n", "toolu_3"); // 3
        t.claude_shell("echo person > badger.txt"); // 4
        t.ok(&["exec", "--session", SESSION, "-c", "echo codex > otter.txt"]); // 5
        // A gap: too large to copy. 6
        fs::write(t.project.join("ferret.bin"), "more than eight bytes").unwrap();
        let o = t.saqta(
            &["exec", "-c", ": > ferret.bin"],
            &[("SAQTA_MAX_COPY", "8")],
        );
        assert_success(&o);
        // Saqta's own error: the log of this command has a hole. 7
        fs::write(t.project.join("lemur.txt"), "lemur\n").unwrap();
        let o = t.saqta(
            &["exec", "-c", "rm lemur.txt"],
            &[("SAQTA_TEST_EFFECT_WRITE_FAIL", "1")],
        );
        assert_success(&o);
        // Undos: refused (7 needs --force), finished with --force, finished,
        // resumed after a kill. Undoing 4 again is a repeat, not a refusal.
        assert!(!t.saqta(&["undo", "7"], &[]).status.success());
        t.ok(&["undo", "7", "--force"]);
        t.ok(&["undo", "5"]);
        t.killed(&["undo", "4"], &[("SAQTA_TEST_ABORT_UNDO_FINALIZE", "1")]);
        t.ok(&["undo", "4", "--resume"]);
        assert!(!t.saqta(&["undo", "4"], &[]).status.success());
        // A dry run and an id that never ran are no undos.
        t.ok(&["undo", "2", "--dry-run"]);
        assert!(!t.saqta(&["undo", "999"], &[]).status.success());
        // Holds: released (9 is the release), dismissed, still open.
        assert_eq!(t.hold(), 8);
        t.ok(&["release", "8"]);
        assert_eq!(t.hold(), 10);
        t.ok(&["dismiss", "10"]);
        assert_eq!(t.hold(), 11);
        // Command 6 ran before versions were recorded.
        let meta = t.home.join("cmd/6/meta");
        let mut v: Value = serde_json::from_slice(&fs::read(&meta).unwrap()).unwrap();
        v.as_object_mut().unwrap().remove("saqta_version");
        fs::write(&meta, v.to_string()).unwrap();
        // One command ran two days earlier.
        let meta = t.home.join("cmd/1/meta");
        let mut v: Value = serde_json::from_slice(&fs::read(&meta).unwrap()).unwrap();
        v["start_ns"] = json!(v["start_ns"].as_u64().unwrap() - 2 * 86_400_000_000_000);
        fs::write(&meta, v.to_string()).unwrap();
        // Two calls Saqta didn't recognize, one of them long ago.
        let now = v["start_ns"].as_u64().unwrap();
        fs::create_dir_all(t.home.join("logs")).unwrap();
        fs::write(
            t.home.join("logs/hook.log"),
            format!(
                "1 claude hook: unclaimed marker /home/quokka-user/zebra-project\n{now} claude hook: unclaimed marker /home/quokka-user/zebra-project\n"
            ),
        )
        .unwrap();
        let expected = json!({
            "lifetime_counts": true,
            "days_with_commands": 2,
            "projects_set_up": 1,
            "claude_code_version": "9.8.7",
            "saqta_version": VERSION,
            "commands": {
                "total": 11,
                "claude_code_shell": 2,
                "claude_code_file_edits": 1,
                "person": 1,
                "codex": 1,
                "other": 6,
                "by_saqta_version": {VERSION: 10},
                "version_not_recorded": 1,
                "damaged_records": 0,
                "collected_without_counts": 0,
            },
            "holds": {
                "by_rule": {"R1": 0, "R2": 0, "R3": 0, "R4": 0, "R5": 0, "R6": 0},
                "released": 1,
                "dismissed": 1,
                "undone": 0,
                "open": 1,
            },
            "undos": {
                "finished": 3,
                "finished_with_force": 1,
                "finished_resumed": 1,
                "refused": 1,
            },
            "gaps": {
                "commands_with_not_protected_entries": 1,
                "unrecognized_claude_code_commands": 2,
                "unrecognized_claude_code_commands_last_7_days": 1,
                "commands_with_a_saqta_error": 1,
            },
        });
        (t, expected)
    }
}

#[test]
fn every_count() {
    let (t, mut expected) = Store::everything();
    let mut found = t.counts();
    // The rule that held .env, as the log names it.
    let rule = shown(&t.s, 8)["hold_rule"].as_str().unwrap().to_owned();
    expected["holds"]["by_rule"][&rule] = json!(3);
    let object = found.as_object_mut().unwrap();
    let kernel = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap();
    assert_eq!(object.remove("kernel").unwrap(), kernel.trim());
    let wsl = fs::read_to_string("/proc/version")
        .unwrap()
        .to_lowercase()
        .contains("microsoft");
    assert_eq!(object.remove("wsl").unwrap(), wsl);
    let first = object.remove("first_day").unwrap();
    assert_eq!(first.as_str().unwrap().len(), "2026-12-21".len());
    assert_eq!(found, expected);

    // The same as the log, where the log has it.
    let log: Value = serde_json::from_str(&t.ok(&["log", "-n", "100", "--json"])).unwrap();
    let log = log.as_array().unwrap();
    let count = |pick: &dyn Fn(&Value) -> bool| log.iter().filter(|c| pick(c)).count();
    assert_eq!(found["commands"]["total"], log.len());
    assert_eq!(found["undos"]["finished"], count(&|c| c["undone"] == true));
    assert_eq!(
        found["gaps"]["commands_with_not_protected_entries"],
        count(&|c| c["counts"]["not_protected"] != 0)
    );
    assert_eq!(
        found["holds"]["released"],
        count(&|c| c["released"] == true)
    );

    // The text form has the same numbers.
    let text = t.ok(&["stats"]);
    for line in [
        format!("Saqta {VERSION}"),
        "Claude Code: 9.8.7".into(),
        format!(
            "first command: {}; days with commands: 2; projects set up: 1",
            first.as_str().unwrap()
        ),
        "commands: 11".into(),
        "  Claude Code shell: 2".into(),
        "  Claude Code file edits: 1".into(),
        "  your ! commands: 1".into(),
        "  Codex: 1".into(),
        "  other: 6".into(),
        format!("  by Saqta version: {VERSION} 10, not recorded 1"),
        "holds: 3".into(),
        "  by outcome: released 1, dismissed 1, undone 0, still open 1".into(),
        "undos finished: 3 (with --force: 1, resumed: 1)".into(),
        "undos refused: 1".into(),
        "  commands with \"not protected\" entries: 1".into(),
        "  Claude Code commands Saqta didn't recognize: 2 (last 7 days: 1)".into(),
        "  commands with a Saqta error after they ran: 1".into(),
    ] {
        assert!(text.lines().any(|l| l == line), "{line}\n{text}");
    }
    assert!(text.contains(&format!("{rule} 3")), "{text}");
    assert!(!text.contains("These counts start"), "{text}");
    note(text);
}

/// A store full of known names: none of them is in the output, before and
/// after gc, nor in the ledger that outlives the commands.
#[test]
fn nothing_private_in_the_output() {
    let (t, _) = Store::everything_in("stats-private");
    let outputs = |t: &Store| {
        [
            t.ok(&["stats"]),
            t.ok(&["stats", "--json"]),
            fs::read_to_string(t.home.join("stats.json")).unwrap(),
        ]
    };
    let mut texts = outputs(&t).to_vec();
    t.pad();
    t.ok(&Store::GC);
    texts.extend(outputs(&t));
    // A program called claude can print anything.
    let claude = t.s.dir.join("claude-bin/claude");
    for line in ["/home/quokka-user/claude 1.0", "1.0/quokka-user", "quokka"] {
        fs::write(&claude, format!("#!/bin/sh\necho '{line}'\n")).unwrap();
        texts.push(t.ok(&["stats"]));
        assert_eq!(t.json()["claude_code_version"], Value::Null);
    }
    for text in &texts {
        for private in [
            "zebra", "giraffe", "penguin", "badger", "otter", "ferret", "lemur", // names
            ".env", "octopus", "walrus", "echo", "rm ", "exec", // contents and commands
            "quokka", "5e55107e", "toolu", "HOME", "target", &t.s.tag, // who and where
        ] {
            assert!(!text.contains(private), "{private:?} in:\n{text}");
        }
        // No path at all: a slash only ever comes with text around it.
        assert!(!text.contains('/'), "{text}");
    }
}

#[test]
fn counts_outlive_the_commands_gc_collects() {
    let (t, _) = Store::everything_in("stats-lifetime");
    t.pad();
    let before = t.counts();
    let folders = t.folders();
    let mut last = folders;
    // Released holds need two collections; more change nothing.
    for _ in 0..4 {
        t.ok(&Store::GC);
        assert_eq!(t.counts(), before);
        last = t.folders();
    }
    // Left: the open hold and the newest three.
    assert_eq!(last, 4);
    let ledger = t.ledger();
    assert_eq!(ledger["gone"]["commands"], folders - last);
    assert_eq!(ledger["leaving"], json!({}));
    // What happens next adds to it.
    t.exec("true");
    t.ok(&["dismiss", "11"]);
    let after = t.counts();
    assert_eq!(after["commands"]["total"], 15);
    assert_eq!(after["holds"]["dismissed"], 2);
    assert_eq!(after["holds"]["open"], 0);
    t.pad();
    t.ok(&Store::GC);
    let mut expected = after;
    expected["commands"]["total"] = json!(18);
    expected["commands"]["other"] = json!(13);
    expected["commands"]["by_saqta_version"][VERSION] = json!(17);
    assert_eq!(t.counts(), expected);
    // The store's size and gc time are as of now.
    let store = t.json()["store"].clone();
    assert!(store["bytes"].as_u64().unwrap() > 0, "{store}");
    assert_eq!(store["last_gc"].as_str().unwrap().len(), 19, "{store}");
}

/// gc killed at each step, and a command folder in every state its deletion
/// can leave: the counts never move.
#[test]
fn a_killed_gc_counts_nothing_twice_and_loses_nothing() {
    for step in ["counting", "counted", "half", "deleted"] {
        let (t, _) = Store::everything_in("stats-gc-killed");
        t.pad();
        let before = t.counts();
        for _ in 0..2 {
            t.killed(&Store::GC, &[("SAQTA_TEST_ABORT_GC", step)]);
            assert_eq!(t.counts(), before, "{step}");
        }
        if step == "counted" {
            // Now lose the counted folders file by file, in both orders.
            let ledger = t.ledger();
            let ids: Vec<_> = ledger["leaving"].as_object().unwrap().keys().collect();
            assert!(ids.len() >= 8, "{ids:?}");
            for (i, id) in ids.iter().enumerate() {
                let folder = t.home.join("cmd").join(id);
                let mut files: Vec<_> = fs::read_dir(&folder)
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .collect();
                files.sort();
                if i % 2 == 1 {
                    files.reverse();
                }
                for file in files {
                    fs::remove_file(&file).unwrap();
                    assert_eq!(t.counts(), before, "without {}", file.display());
                }
                fs::remove_dir(folder).unwrap();
                assert_eq!(t.counts(), before);
            }
        }
        for _ in 0..3 {
            t.ok(&Store::GC);
            assert_eq!(t.counts(), before, "{step}, then finished");
        }
        assert_eq!(t.folders(), 4, "{step}");
        assert_eq!(t.ledger()["leaving"], json!({}), "{step}");
    }
}

/// gc counted a command, was killed before deleting it, and then a person
/// undid it. The undo is counted, once.
#[test]
fn an_undo_after_a_killed_gc_is_counted() {
    let t = Store::new("stats-undo-after-gc");
    fs::write(t.project.join("file"), "old\n").unwrap();
    t.exec("echo new > file");
    t.pad();
    t.killed(&Store::GC, &[("SAQTA_TEST_ABORT_GC", "counted")]);
    assert_eq!(t.counts()["undos"]["finished"], 0);
    t.ok(&["undo", "1", "--force"]);
    let check = |t: &Store| {
        let undos = &t.counts()["undos"];
        assert_eq!(undos["finished"], 1);
        assert_eq!(undos["finished_with_force"], 1);
    };
    check(&t);
    t.ok(&Store::GC);
    assert!(!t.home.join("cmd/1").exists());
    check(&t);
}

#[test]
fn an_interrupted_undo_is_counted_once() {
    let t = Store::new("stats-undo-killed");
    let undos = |t: &Store| {
        let u = &t.counts()["undos"];
        [
            "finished",
            "finished_with_force",
            "finished_resumed",
            "refused",
        ]
        .map(|k| u[k].as_u64().unwrap())
    };
    let change = |name: &str| {
        fs::write(t.project.join(name), "old\n").unwrap();
        t.exec(&format!("rm {name}; echo new > {name}"));
        last_id(&t.s).to_string()
    };
    // Killed partway, with --force: refused without --resume, then finished.
    let id = change("a");
    t.killed(
        &["undo", &id, "--force"],
        &[("SAQTA_TEST_ABORT_AFTER", "1")],
    );
    assert_eq!(undos(&t), [0, 0, 0, 0]);
    assert!(!t.saqta(&["undo", &id], &[]).status.success());
    assert_eq!(undos(&t), [0, 0, 0, 1]);
    t.ok(&["undo", &id, "--resume"]);
    assert_eq!(undos(&t), [1, 1, 1, 1]);
    // Killed just before and just after it is marked as undone.
    let id = change("b");
    t.killed(&["undo", &id], &[("SAQTA_TEST_ABORT_UNDO_FINALIZE", "1")]);
    assert_eq!(undos(&t), [1, 1, 1, 1]);
    t.ok(&["undo", &id, "--resume"]);
    assert_eq!(undos(&t), [2, 1, 2, 1]);
    let id = change("c");
    t.killed(&["undo", &id], &[("SAQTA_TEST_ABORT_UNDO_MARKED", "1")]);
    assert_eq!(undos(&t), [3, 1, 2, 1]);
    t.ok(&["undo", &id, "--resume"]);
    assert_eq!(undos(&t), [3, 1, 3, 1]);
    // A refused --force leaves no trace on the plain undo that follows.
    let id = change("d");
    fs::write(t.project.join("d"), "a person's\n").unwrap();
    assert!(!t.saqta(&["undo", &id], &[]).status.success());
    assert_eq!(undos(&t), [3, 1, 3, 2]);
    fs::write(t.project.join("d"), "new\n").unwrap();
    t.ok(&["undo", &id, "--force"]);
    assert_eq!(undos(&t), [4, 2, 3, 2]);
}

/// There is nothing left to undo: that is a repeat, not a refusal.
#[test]
fn undoing_twice_is_no_refusal() {
    let t = Store::new("stats-undo-twice");
    fs::write(t.project.join("file"), "old\n").unwrap();
    t.exec("rm file");
    t.ok(&["undo", "1"]);
    for args in [
        &["undo", "1"][..],
        &["undo", "1", "--force"],
        &["undo", "1", "--resume"],
    ] {
        let o = t.saqta(args, &[]);
        assert_eq!(o.status.code(), Some(125), "{args:?}");
        assert_eq!(
            String::from_utf8_lossy(&o.stderr),
            "saqta: command 1 already undone\n"
        );
    }
    let undos = &t.counts()["undos"];
    assert_eq!(undos["finished"], 1);
    assert_eq!(undos["refused"], 0);
}

#[test]
fn an_interrupted_release_is_counted_once() {
    let t = Store::new("stats-release-killed");
    assert_eq!(t.hold(), 1);
    let holds = |t: &Store| {
        let v = t.counts();
        let h = &v["holds"];
        (
            ["released", "dismissed", "open"].map(|k| h[k].as_u64().unwrap()),
            v["commands"]["total"].as_u64().unwrap(),
        )
    };
    assert_eq!(holds(&t), ([0, 0, 1], 1));
    t.killed(&["release", "1"], &[("SAQTA_TEST_ABORT_AFTER", "1")]);
    // The release is a command of its own. It hasn't released anything yet.
    assert_eq!(holds(&t), ([0, 0, 1], 2));
    t.ok(&["release", "1"]);
    assert_eq!(holds(&t), ([1, 0, 0], 2));
    // Undoing the release is an undo. The hold was still released.
    t.ok(&["undo", "2"]);
    assert_eq!(holds(&t), ([1, 0, 0], 2));
    assert_eq!(t.counts()["undos"]["finished"], 1);
}

#[test]
fn a_killed_supervisor_counts_its_command_once() {
    let t = Store::new("stats-supervisor-killed");
    // The orphan holds none of the test's pipes, and ends when told to.
    let text = "exec >/dev/null 2>&1; echo up > up; i=0; while [ ! -e release ] && [ $i -lt 3000 ]; do i=$((i+1)); sleep 0.02; done";
    let mut c = t.s.exec(&["-c", text]);
    c.current_dir(&t.project);
    let running = Running::spawn(c, None);
    wait_until(Duration::from_secs(10), || {
        t.s.run_markers().len() == 1
            && fs::metadata(t.project.join("up")).is_ok_and(|m| m.len() > 0)
    });
    assert_eq!(t.counts()["commands"]["total"], 1);
    signal(t.s.run_markers()[0], libc::SIGKILL);
    assert!(!running.output().status.success());
    assert_eq!(t.counts()["commands"]["total"], 1);
    fs::write(t.project.join("release"), "").unwrap();
    let log = fs::read_to_string(t.home.join("cmd/1/effects.log")).unwrap();
    let shell = log.split('\t').nth(2).unwrap().to_owned();
    wait_until(Duration::from_secs(5), || {
        !Path::new("/proc").join(&shell).exists()
    });
    assert_eq!(shown(&t.s, 1)["status"], "incomplete");
    assert_eq!(t.counts()["commands"]["total"], 1);
    t.pad();
    assert_eq!(t.counts()["commands"]["total"], 4);
    t.ok(&Store::GC);
    assert!(!t.home.join("cmd/1").exists());
    assert_eq!(t.counts()["commands"]["total"], 4);
}

/// stats while gc deletes: every answer is the right one.
#[test]
fn stats_is_right_while_gc_runs() {
    let t = Store::new("stats-concurrent");
    for _ in 0..40 {
        t.exec("true");
    }
    let before = t.counts();
    assert_eq!(before["commands"]["total"], 40);
    let mut c = t.s.saqta(&["gc", "--older-than", "9d", "--max-size", "0B"]);
    c.stdout(Stdio::null());
    let mut gc = c.spawn().unwrap();
    let mut answers = 0;
    loop {
        let done = gc.try_wait().unwrap();
        assert_eq!(t.counts(), before);
        answers += 1;
        if let Some(status) = done {
            assert!(status.success());
            break;
        }
    }
    note(format!("{answers} answers while gc ran"));
    assert_eq!(t.folders(), 3);
}

/// An older Saqta made the store: no ledger. The counts start from what it
/// still kept, and stats says so, also after this Saqta's gc.
#[test]
fn a_store_from_an_older_saqta_says_where_its_counts_start() {
    const LATE: &str = "These counts start with the commands the store still kept when this Saqta began counting. What gc removed before that isn't in them.";
    let t = Store::new("stats-older-store");
    for _ in 0..5 {
        t.exec("true");
    }
    fs::remove_file(t.home.join("stats.json")).unwrap();
    // The older gc removed two of them.
    for id in ["1", "2"] {
        fs::remove_dir_all(t.home.join("cmd").join(id)).unwrap();
    }
    let check = |t: &Store, total: u64| {
        let v = t.counts();
        assert_eq!(v["lifetime_counts"], false);
        assert_eq!(v["commands"]["total"], total);
        let text = t.ok(&["stats"]);
        assert!(text.lines().any(|l| l == LATE), "{text}");
    };
    check(&t, 3);
    assert!(!t.home.join("stats.json").exists(), "stats only reads");
    t.pad();
    t.ok(&Store::GC);
    assert_eq!(t.folders(), 3);
    check(&t, 6);
}

/// A ledger that can't be read is kept aside, and gc goes on.
#[test]
fn a_damaged_ledger_is_kept_and_counting_starts_again() {
    let t = Store::new("stats-damaged");
    t.exec("true");
    t.pad();
    fs::write(t.home.join("stats.json"), "{\"gone\":").unwrap();
    assert_eq!(t.counts()["lifetime_counts"], false);
    assert_eq!(t.counts()["commands"]["total"], 4);
    t.ok(&Store::GC);
    assert_eq!(t.folders(), 3);
    assert_eq!(t.counts()["commands"]["total"], 4);
    assert_eq!(t.counts()["lifetime_counts"], false);
    let kept = fs::read_dir(&t.home)
        .unwrap()
        .map(|e| e.unwrap())
        .find(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("stats.damaged-")
        })
        .unwrap();
    assert_eq!(fs::read_to_string(kept.path()).unwrap(), "{\"gone\":");
}

/// gc comes first: when the counts can't be saved, the commands go all the
/// same, and gc says once that their counts are lost.
#[test]
fn gc_deletes_what_it_cannot_count() {
    let t = Store::new("stats-unwritable");
    t.exec("true");
    t.exec("true");
    t.pad();
    // A folder where the lock file goes: it can't be opened for writing.
    fs::create_dir(t.home.join("stats.lock")).unwrap();
    let text = t.ok(&Store::GC);
    let errors: Vec<_> = text.lines().filter(|l| l.starts_with("error: ")).collect();
    assert_eq!(errors.len(), 1, "{text}");
    assert!(
        errors[0]
            .starts_with("error: the counts of 2 collected commands are lost to saqta stats: "),
        "{text}"
    );
    assert_eq!(t.folders(), 3);
    assert_eq!(t.counts()["commands"]["total"], 3);
    // By size too, each command on its own: still one line.
    for _ in 0..3 {
        t.exec("true");
    }
    let text = t.ok(&["gc", "--older-than", "9d", "--max-size", "0B"]);
    let errors: Vec<_> = text.lines().filter(|l| l.starts_with("error: ")).collect();
    assert_eq!(errors.len(), 1, "{text}");
    assert!(errors[0].contains(" 3 collected commands "), "{text}");
    assert_eq!(t.folders(), 3);
    // Once the ledger can be written, everything counts again.
    fs::remove_dir(t.home.join("stats.lock")).unwrap();
    t.pad();
    let text = t.ok(&Store::GC);
    assert!(!text.contains("error: "), "{text}");
    assert_eq!(t.folders(), 3);
    assert_eq!(t.counts()["commands"]["total"], 6);
}

/// One command's counts can't be read. gc deletes it all the same, counts the
/// others, says so once, and stats knows how many are missing, also when gc is
/// killed at any step.
#[test]
fn a_command_whose_counts_cannot_be_read_goes_too() {
    for step in [
        None,
        Some("counting"),
        Some("counted"),
        Some("half"),
        Some("deleted"),
    ] {
        let t = Store::new("stats-unreadable");
        // Undone, so gc itself no longer needs the hold's plan.
        assert_eq!(t.hold(), 1);
        t.ok(&["dismiss", "1"]);
        t.ok(&["undo", "1"]);
        t.exec("true");
        t.pad();
        fs::write(t.home.join("holds/1/plan"), "{broken").unwrap();
        let commands = |t: &Store| {
            let v = t.counts()["commands"].clone();
            ["total", "damaged_records", "collected_without_counts"].map(|k| v[k].as_u64().unwrap())
        };
        assert_eq!(commands(&t), [4, 1, 0]);
        if let Some(step) = step {
            t.killed(&Store::GC, &[("SAQTA_TEST_ABORT_GC", step)]);
            // Five commands, each in one place. Killed halfway, the damaged
            // plan is gone, and the rest of its command can be read again.
            assert_eq!(commands(&t).iter().sum::<u64>(), 5, "{step}");
        }
        let text = t.ok(&Store::GC);
        let errors: Vec<_> = text.lines().filter(|l| l.starts_with("error: ")).collect();
        // Killed later than that, gc had read what is left of it.
        if matches!(step, None | Some("counting" | "counted")) {
            assert_eq!(errors.len(), 1, "{text}");
            let line = format!(
                "error: the counts of 1 collected command are lost to saqta stats: command 1: {}: ",
                t.home.join("holds/1/plan").display()
            );
            assert!(errors[0].starts_with(&line), "{text}");
        }
        assert_eq!(t.folders(), 3);
        assert!(!t.home.join("holds/1").exists());
        for _ in 0..2 {
            let [total, damaged, uncounted] = commands(&t);
            assert_eq!((total + uncounted, damaged), (5, 0), "{step:?}");
            if step.is_none() {
                assert_eq!(uncounted, 1);
                let line = "  collected by gc, but not counted: 1";
                let text = t.ok(&["stats"]);
                assert!(text.lines().any(|l| l == line), "{text}");
            }
            let text = t.ok(&Store::GC);
            assert!(!text.contains("error: "), "{text}");
        }
        assert_eq!(t.ledger()["leaving"], json!({}));
    }
}

/// A nearly full disk: room for gc's own small file, none for the counts. gc
/// deletes all the same, and that makes room for the counts.
#[test]
fn gc_frees_a_nearly_full_disk() {
    let t = Store::new("stats-full-disk");
    let small = t.s.dir.join("small");
    fs::create_dir(&small).unwrap();
    // A small disk that only this script sees. The counts of 60 commands take
    // more than one page, and one page is what is free.
    let script = r#"
mount -t tmpfs -o size=8m saqta-test "$1" 2>/dev/null || { echo SKIP; exit 0; }
export SAQTA_HOME="$1/store"
i=0
while [ $i -lt 63 ]; do "$2" exec -c true || exit 1; i=$((i+1)); done
cat /dev/zero > "$1/fill" 2>/dev/null
truncate -s -4096 "$1/fill" || exit 1
"$2" gc --older-than 0s || exit 1
ls "$SAQTA_HOME/cmd" "$SAQTA_HOME"
"$2" stats
"#;
    let mut c = t.s.command("unshare");
    c.args(["--user", "--map-root-user", "--mount", "sh", "-c", script])
        .arg("sh")
        .arg(&small)
        .arg(BIN)
        .current_dir(&t.project);
    let o = run(c);
    let text = String::from_utf8_lossy(&o.stdout);
    if text.contains("SKIP") || String::from_utf8_lossy(&o.stderr).starts_with("unshare: ") {
        println!("SKIP: can't mount a small tmpfs in a user namespace");
        return;
    }
    assert_success(&o);
    assert_eq!(text.matches(": age (").count(), 60, "{text}");
    assert!(!text.contains("error: "), "{text}");
    assert!(!text.contains("stats.new"), "{text}");
    assert!(text.contains("\n61\n62\n63\n"), "{text}");
    assert!(text.contains("\ncommands: 63\n"), "{text}");
}

/// It changes nothing, and works where nothing in the store can be written.
#[test]
fn stats_only_reads_and_works_inside_a_supervised_command() {
    let t = Store::new("stats-supervised");
    t.exec("true");
    let before = tree_hash(&t.home);
    let outside = t.counts();
    t.ok(&["stats"]);
    assert_tree(&before, &t.home);
    let o = t.saqta(&["exec", "--", BIN, "stats", "--json"], &[]);
    assert_success(&o);
    let mut inside: Value = serde_json::from_slice(&o.stdout).unwrap();
    inside.as_object_mut().unwrap().remove("store");
    // The command that runs stats counts itself.
    let mut expected = outside;
    expected["commands"]["total"] = json!(2);
    expected["commands"]["other"] = json!(2);
    expected["commands"]["by_saqta_version"][VERSION] = json!(2);
    assert_eq!(inside, expected);
    let effects = shown(&t.s, 2)["effects"].clone();
    assert_eq!(effects, json!([]), "nothing blocked, nothing written");
}

/// No store at all: zeros, and none is made.
#[test]
fn stats_without_a_store() {
    let mut t = Store::new("stats-empty");
    let nowhere = t.s.dir.join("no-store");
    t.s.env
        .insert("SAQTA_HOME".into(), nowhere.clone().into_os_string());
    let v = t.json();
    assert_eq!(v["commands"]["total"], 0);
    assert_eq!(v["lifetime_counts"], true);
    assert_eq!(v["first_day"], Value::Null);
    assert_eq!(v["store"], json!({"bytes": 0, "last_gc": null}));
    let text = t.ok(&["stats"]);
    assert!(text.contains("first command: none yet;"), "{text}");
    assert!(text.contains("store: 0 B; gc last ran: never"), "{text}");
    assert!(!nowhere.exists());
    assert!(Path::new(&t.project).exists());
}
