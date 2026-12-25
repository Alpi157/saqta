mod common;
use common::*;
use serde_json::Value;
use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    thread,
    time::{Duration, Instant},
};

fn fixture(name: &str) -> (Sandbox, PathBuf) {
    let (mut s, p) = capture_fixture(name);
    s.env.remove(OsStr::new("SAQTA_RULES"));
    (s, p)
}

fn git(s: &Sandbox, p: &Path, args: &[&str]) -> Output {
    let mut c = s.command("git");
    c.current_dir(p).arg("--no-optional-locks").args(args);
    let o = run(c);
    assert_success(&o);
    o
}

fn repo(s: &Sandbox, p: &Path) {
    git(s, p, &["init", "-q"]);
    git(s, p, &["config", "user.name", "Saqta"]);
    git(s, p, &["config", "user.email", "saqta@example.invalid"]);
    fs::create_dir(p.join("src")).unwrap();
    fs::write(p.join("src/app.ts"), "committed\n").unwrap();
    fs::write(p.join(".gitignore"), ".env\n*.db\n").unwrap();
    git(s, p, &["add", "."]);
    git(s, p, &["commit", "-qm", "initial"]);
}

fn err(o: &Output) -> &str {
    std::str::from_utf8(&o.stderr).unwrap()
}

fn silent(o: Output) {
    assert_success(&o);
    assert_eq!(err(&o), "");
}

fn held(o: &Output, prefix: &str) {
    assert_eq!(o.status.code(), Some(77), "{}", err(o));
    assert!(err(o).starts_with(prefix), "{}", err(o));
    assert!(
        err(o).contains(
            "they can run saqta release 1 in a separate terminal, not inside this agent session.\n"
        ),
        "{}",
        err(o)
    );
    assert_eq!(err(o).lines().count(), 5, "{}", err(o));
}

#[cfg(debug_assertions)]
fn temp_fixture(name: &str) -> (Sandbox, PathBuf, PathBuf) {
    let (mut s, p) = fixture(name);
    let home = PathBuf::from(&s.env[OsStr::new("HOME")]);
    let temp = home.join("system-temp");
    fs::create_dir(&temp).unwrap();
    let alias = home.join("temp-alias");
    std::os::unix::fs::symlink(&temp, &alias).unwrap();
    s.env
        .insert("SAQTA_TEST_TEMP_ROOT".into(), alias.into_os_string());
    (s, p, temp)
}

#[test]
#[cfg(debug_assertions)]
fn pytest_garbage_cleanup_under_system_temp_causes_no_hold() {
    let (s, p, temp) = temp_fixture("pytest-temp");
    fs::write(p.join(".saqta.toml"), "max_files = 0\n").unwrap();
    let old = temp.join("pytest-of-fixture/pytest-1");
    fs::create_dir_all(&old).unwrap();
    for i in 0..10 {
        fs::write(
            old.join(format!("{i}.sqlite")),
            format!("old database {i}\0"),
        )
        .unwrap();
    }
    let before = tree_hash(&temp);
    silent(script(
        &s,
        &p,
        r#"
        dir="$HOME/temp-alias/pytest-of-fixture"
        mv "$dir/pytest-1" "$dir/garbage-fixture" &&
        rm -r "$dir/garbage-fixture"
    "#,
    ));
    assert!(!old.exists());
    let shown = shown(&s, 1);
    let databases: Vec<_> = shown["effects"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["op"] == "delete" && e["path"].as_str().unwrap().ends_with(".sqlite"))
        .collect();
    assert_eq!(databases.len(), 10, "{shown}");
    assert!(
        databases
            .iter()
            .all(|e| e["note"]["regenerable"] == true && e["quarantine"] != "")
    );
    assert_success(&undo(&s, 1));
    assert_tree(&before, &temp);
}

#[test]
#[cfg(debug_assertions)]
fn moving_project_file_into_system_temp_then_deleting_it_undoes_exactly() {
    let (s, p, temp) = temp_fixture("project-to-temp");
    fs::write(p.join(".saqta.toml"), "max_files = 0\n").unwrap();
    let bytes = b"preexisting\0project bytes\xff\n";
    fs::write(p.join("user.sqlite"), bytes).unwrap();
    let before = tree_hash(&p);
    let o = script(
        &s,
        &p,
        r#"
        mv user.sqlite "$HOME/temp-alias/user.sqlite" &&
        rm "$HOME/temp-alias/user.sqlite"
    "#,
    );
    held(&o, "[saqta 1] Stopped this command: ");
    assert_eq!(shown(&s, 1)["hold_rule"], "R1");
    assert_eq!(fs::read(p.join("user.sqlite")).unwrap(), bytes);
    assert!(!temp.join("user.sqlite").exists());
    assert_success(&undo(&s, 1));
    assert_tree(&before, &p);
    assert_eq!(fs::read(p.join("user.sqlite")).unwrap(), bytes);
}

#[test]
fn checkout_restores_edits_and_records_hold() {
    let (s, p) = fixture("rules-checkout");
    repo(&s, &p);
    fs::write(p.join("src/app.ts"), "local edit\n").unwrap();
    let o = script(&s, &p, "git --no-optional-locks checkout -- .");
    let expected = "[saqta 1] Restored 1 file with uncommitted edits that this command discarded:\n  src/app.ts. Git doesn't have these changes.\n  To set changes aside, use: git stash -u\n  The command ran to the end. Saqta then put back only these files; the command's other changes stay.\n  If the user really wants them discarded, they can run saqta release 1 in a separate terminal, not inside this agent session.\n";
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert_eq!(err(&o), expected);
    assert_eq!(
        fs::read_to_string(p.join("src/app.ts")).unwrap(),
        "local edit\n"
    );
    assert_eq!(shown(&s, 1)["held"], true);
    let status = run(s.saqta(&["status"]));
    assert!(String::from_utf8_lossy(&status.stdout).contains("open hold: 1"));
    let log = run(s.saqta(&["log", "--json"]));
    assert_eq!(
        serde_json::from_slice::<Value>(&log.stdout).unwrap()[0]["held"],
        true
    );
}

#[test]
fn stash_commit_and_soft_reset_keep_git_versions() {
    let (s, p) = fixture("rules-stash");
    repo(&s, &p);
    for name in ["a", "b", "c", ".env"] {
        fs::write(p.join(name), name).unwrap();
    }
    fs::write(p.join("src/app.ts"), "stashed one\n").unwrap();
    silent(script(&s, &p, "git --no-optional-locks stash -u -qm first"));
    assert!(!p.join("a").exists());
    assert!(p.join(".env").exists());
    silent(script(&s, &p, "true"));
    fs::write(p.join("src/app.ts"), "stashed two\n").unwrap();
    silent(script(&s, &p, "git --no-optional-locks stash -qm second"));
    fs::write(p.join("src/app.ts"), "stashed one\n").unwrap();
    silent(script(&s, &p, "git --no-optional-locks checkout -- ."));
    fs::write(p.join("src/app.ts"), "next commit\n").unwrap();
    silent(script(
        &s,
        &p,
        "git --no-optional-locks add src/app.ts && git --no-optional-locks commit -qm next",
    ));
    silent(script(&s, &p, "git --no-optional-locks reset --soft HEAD^"));
    assert_eq!(
        fs::read_to_string(p.join("src/app.ts")).unwrap(),
        "next commit\n"
    );
}

#[test]
fn circuit_breaker_stops_home_wipe_and_restores_files() {
    let (s, p) = fixture("rules-breaker");
    let home = PathBuf::from(&s.env[OsStr::new("HOME")]);
    for i in 0..350 {
        fs::write(home.join(format!("decoy-{i:03}")), format!("data {i}")).unwrap();
    }
    let o = delete_home(&s, &p, "rm -rf -- \"$HOME\"");
    held(
        &o,
        "[saqta 1] Stopped this command: it discarded more than 200 files that git can't bring back. Restored 201 files:",
    );
    let record = shown(&s, 1);
    let count = record["effects"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            e["op"] == "delete" && e["path"].as_str().is_some_and(|p| p.contains("/decoy-"))
        })
        .count();
    note(format!(
        "circuit breaker recorded {count} decoy deletions at threshold 200"
    ));
    assert!((201..=205).contains(&count));
    for i in 0..350 {
        assert_eq!(
            fs::read_to_string(home.join(format!("decoy-{i:03}"))).unwrap(),
            format!("data {i}")
        );
    }
}

#[test]
fn git_clean_holds_user_files_and_leaves_generated_files_gone() {
    let (s, p) = fixture("rules-clean");
    repo(&s, &p);
    for f in [".env", "local.db", "a", "b", "c"] {
        fs::write(p.join(f), "private").unwrap();
    }
    for dir in ["node_modules", "target", "__pycache__"] {
        fs::create_dir(p.join(dir)).unwrap();
        fs::write(p.join(dir).join("out"), "generated").unwrap();
    }
    let o = script(&s, &p, "git --no-optional-locks clean -qfdx");
    held(
        &o,
        "[saqta 1] Restored 5 files that this command discarded:",
    );
    for f in [".env", "local.db", "a", "b", "c"] {
        assert_eq!(fs::read_to_string(p.join(f)).unwrap(), "private");
    }
    for dir in ["node_modules", "target", "__pycache__"] {
        assert!(!p.join(dir).exists());
    }

    let (s, p) = fixture("rules-clean-generated");
    repo(&s, &p);
    silent(script(
        &s,
        &p,
        "mkdir node_modules target __pycache__; touch node_modules/out target/out __pycache__/out",
    ));
    silent(script(&s, &p, "git --no-optional-locks clean -qfdx"));
    assert!(!p.join("node_modules").exists());
}

#[test]
fn deploy_restores_dirty_source_and_preserves_unrelated_effects() {
    let (s, p) = fixture("rules-deploy");
    repo(&s, &p);
    fs::write(p.join("src/app.ts"), "uncommitted").unwrap();
    fs::write(p.join("old-cache"), "replace").unwrap();
    let o = script(
        &s,
        &p,
        "rm -r src; rm old-cache; echo published > deploy.log",
    );
    held(&o, "[saqta 1] Restored 1 file with uncommitted edits");
    assert_eq!(
        fs::read_to_string(p.join("src/app.ts")).unwrap(),
        "uncommitted"
    );
    assert!(!p.join("old-cache").exists());
    assert!(p.join("deploy.log").exists());
    assert_success(&undo(&s, 1));
    assert_eq!(
        fs::read_to_string(p.join("src/app.ts")).unwrap(),
        "uncommitted"
    );
    assert_eq!(fs::read_to_string(p.join("old-cache")).unwrap(), "replace");
    assert!(!p.join("deploy.log").exists());
}

#[test]
fn install_restores_precious_and_project_overrides_apply() {
    let (s, p) = fixture("rules-precious");
    fs::write(p.join(".env"), "secret").unwrap();
    fs::write(p.join("private.data"), "sensitive").unwrap();
    fs::write(p.join("demo.pem"), "fake").unwrap();
    fs::write(p.join(".saqta.toml"), "precious = ['*.data']\n").unwrap();
    let config = PathBuf::from(&s.env[OsStr::new("HOME")]).join(".config/saqta");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        "precious_exclude = ['demo.pem']\n",
    )
    .unwrap();
    let o = script(&s, &p, "echo default > .env; rm -- private.data demo.pem");
    held(&o, "[saqta 1] Restored 2 precious files");
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "secret");
    assert_eq!(
        fs::read_to_string(p.join("private.data")).unwrap(),
        "sensitive"
    );
    assert!(!p.join("demo.pem").exists());
}

#[test]
fn same_session_uses_file_identity_and_missing_session_does_not_share() {
    let (s, p) = fixture("rules-session");
    repo(&s, &p);
    let exec = |session: Option<&str>, code: &str| {
        let mut c = s.exec(&[]);
        if let Some(id) = session {
            c.args(["--session", id]);
        }
        c.current_dir(&p).args(["-c", code]);
        run(c)
    };
    silent(exec(Some("a"), "echo one > .env.agent"));
    silent(exec(Some("a"), "rm .env.agent"));
    assert!(!p.join(".env.agent").exists());
    silent(exec(None, "echo two > .env.user"));
    let o = exec(None, "rm .env.user");
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert_eq!(fs::read_to_string(p.join(".env.user")).unwrap(), "two\n");
}

/// A path as a message shows it.
fn message_path(path: &Path) -> String {
    let path = path.to_string_lossy();
    let mut shown: String = path.chars().take(77).collect();
    if shown.len() < path.len() {
        shown.push_str("...");
    }
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"/._-".contains(&b);
    if shown.bytes().all(plain) {
        shown
    } else {
        format!("'{shown}'")
    }
}

#[test]
fn repository_database_and_irreplaceable_home_have_distinct_messages() {
    // A short name, so that the message has room for the whole project path.
    let (s, p) = fixture("r5");
    repo(&s, &p);
    fs::write(p.join(".git/description"), "description").unwrap();
    let o = script(&s, &p, "rm .git/description");
    assert_eq!(
        err(&o),
        format!(
            "[saqta 1] Restored 1 repository database file that a non-git process discarded:\n  .git/description\n  Use git to change the repository database. If you used git, ask the user to run saqta doctor in {} in a separate terminal.\n  The command ran to the end. Saqta then put back only these files; the command's other changes stay.\n  If the user really wants them discarded, they can run saqta release 1 in a separate terminal, not inside this agent session.\n",
            message_path(&p)
        )
    );
    held(&o, "[saqta 1] Restored 1 repository database file");
    assert!(p.join(".git/description").exists());

    let (s, p) = fixture("rules-documents");
    let docs = PathBuf::from(&s.env[OsStr::new("HOME")]).join("Documents");
    fs::create_dir(&docs).unwrap();
    fs::write(docs.join("my draft"), "draft").unwrap();
    let o = script(&s, &p, "rm -- \"$HOME/Documents/my draft\"");
    held(&o, "[saqta 1] Restored 1 file in personal folders");
    let shown_path = message_path(&docs.join("my draft"));
    assert_eq!(
        err(&o),
        format!(
            "[saqta 1] Restored 1 file in personal folders that this command discarded:\n  {shown_path}\n  Ask the user before changing files in these folders.\n  The command ran to the end. Saqta then put back only these files; the command's other changes stay.\n  If the user really wants them discarded, they can run saqta release 1 in a separate terminal, not inside this agent session.\n"
        )
    );
    assert_eq!(fs::read_to_string(docs.join("my draft")).unwrap(), "draft");
}

#[test]
fn paths_are_bounded_and_controls_are_stripped_from_stderr() {
    let (s, p) = fixture("rules-message");
    repo(&s, &p);
    for name in [
        "a name".to_owned(),
        "b\n\u{1b}'quoted".to_owned(),
        format!("c{}", "x".repeat(160)),
        "d".to_owned(),
    ] {
        fs::write(p.join(name), "user data").unwrap();
    }
    let o = script(&s, &p, "git --no-optional-locks clean -qfd");
    held(&o, "[saqta 1] Restored 4 untracked user files");
    assert_eq!(
        err(&o),
        format!(
            "[saqta 1] Restored 4 untracked user files that this command discarded:\n  'a name', 'b'\\''quoted', c{}... (+1 more)\n  Move the files aside or ask the user before discarding them.\n  The command ran to the end. Saqta then put back only these files; the command's other changes stay.\n  If the user really wants them discarded, they can run saqta release 1 in a separate terminal, not inside this agent session.\n",
            "x".repeat(76)
        )
    );
}

const RELEASE_DENIAL: &str = "saqta: release must be run by a person in their own terminal\n";

const PTY_LAUNCHER: &str = r#"
import ctypes, errno, os, pty, subprocess, sys

mode, *command = sys.argv[1:]
try:
    master, slave = pty.openpty()
except OSError as error:
    print(f"PTY unavailable: {error}", file=sys.stderr)
    sys.exit(78)
assert os.isatty(slave)

if mode == "filter":
    class Filter(ctypes.Structure):
        _fields_ = [("code", ctypes.c_ushort), ("jt", ctypes.c_ubyte),
                    ("jf", ctypes.c_ubyte), ("k", ctypes.c_uint)]
    class Program(ctypes.Structure):
        _fields_ = [("length", ctypes.c_ushort), ("filters", ctypes.POINTER(Filter))]

    def status():
        return dict(line.split(":", 1) for line in open("/proc/self/status"))
    before = int(status()["Seccomp_filters"])
    instruction = Filter(0x06, 0, 0, 0x7fff0000)  # BPF_RET | BPF_K, SECCOMP_RET_ALLOW
    program = Program(1, ctypes.pointer(instruction))
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(38, 1, 0, 0, 0) or libc.prctl(22, 2, ctypes.byref(program)):
        number = ctypes.get_errno()
        if number in (errno.EACCES, errno.EINVAL, errno.ENOSYS, errno.EPERM):
            print(f"no-op seccomp filter unavailable: {os.strerror(number)}", file=sys.stderr)
            sys.exit(78)
        raise OSError(number, os.strerror(number))
    assert int(status()["Seccomp"]) == 2
    assert int(status()["Seccomp_filters"]) == before + 1
elif mode == "drop-marker":
    assert os.environ.pop("SAQTA_SUPERVISED") == "1"

if command:
    sys.exit(subprocess.run(command, stdin=slave).returncode)
"#;

fn terminal_available(s: &Sandbox, mode: &str) -> bool {
    if !python(s) {
        return false;
    }
    let mut c = s.command("python3");
    c.args(["-c", PTY_LAUNCHER, mode]);
    let probe = run(c);
    if probe.status.code() == Some(78) {
        note(format!("SKIP: {}", err(&probe).trim()));
        return false;
    }
    assert_success(&probe);
    true
}

fn release_denied(o: Output) {
    assert_eq!(o.status.code(), Some(125), "{}", err(&o));
    assert_eq!(err(&o), RELEASE_DENIAL);
}

fn enable_release_override(s: &Sandbox) {
    let config = PathBuf::from(&s.env[OsStr::new("HOME")]).join(".config/saqta");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        "release_without_terminal = true\n",
    )
    .unwrap();
}

#[test]
fn release_is_refused_without_terminal_and_inside_supervision() {
    let (s, p) = fixture("rules-release-deny");
    release_denied(run(s.saqta(&["release", "1"])));
    release_denied(script(&s, &p, "saqta release 1"));
    enable_release_override(&s);
    release_denied(script(&s, &p, "env -u SAQTA_SUPERVISED saqta release 1"));
}

#[test]
fn supervisor_ancestry_refuses_release_with_a_pty_and_without_the_marker() {
    let (s, p) = fixture("rules-supervised-pty");
    if !terminal_available(&s, "plain") {
        return;
    }
    fs::write(p.join(".env"), "keep").unwrap();
    held(
        &script(&s, &p, "rm .env"),
        "[saqta 1] Restored 1 precious file",
    );
    let mut c = s.exec(&[
        "--",
        "python3",
        "-c",
        PTY_LAUNCHER,
        "drop-marker",
        BIN,
        "release",
        "1",
    ]);
    c.current_dir(&p);
    release_denied(run(c));
    // The same supervised ancestor also refuses dismiss.
    let mut c = s.exec(&[
        "--",
        "python3",
        "-c",
        PTY_LAUNCHER,
        "drop-marker",
        BIN,
        "dismiss",
        "1",
    ]);
    c.current_dir(&p);
    let o = run(c);
    assert_eq!(o.status.code(), Some(125), "{}", err(&o));
    assert_eq!(err(&o), DISMISS_DENIAL);
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "keep");
    assert_eq!(shown(&s, 1)["released"], false);
    assert_eq!(shown(&s, 1)["dismissed"], false);
}

#[test]
fn supervisor_adopts_a_double_fork_and_refuses_release_after_wrapper_exit() {
    let (s, p) = fixture("rules-detached-release");
    if !python(&s) {
        return;
    }
    enable_release_override(&s);
    fs::write(p.join(".env"), "keep").unwrap();
    held(
        &script(&s, &p, "rm .env"),
        "[saqta 1] Restored 1 precious file",
    );

    let worker = r#"
import os, pathlib, subprocess, sys, time

if os.fork():
    os._exit(0)
os.setsid()
if os.fork():
    os._exit(0)
null = os.open("/dev/null", os.O_RDWR)
for fd in (0, 1, 2):
    os.dup2(null, fd)
os.close(null)
assert not os.isatty(0)
assert os.environ.pop("SAQTA_SUPERVISED") == "1"
go = pathlib.Path("go")
deadline = time.monotonic() + 5
while not go.exists() and time.monotonic() < deadline:
    time.sleep(0.01)
assert os.getppid() == int(go.read_text())
out = subprocess.run([sys.argv[1], "release", "1"], capture_output=True)
pathlib.Path("result.tmp").write_bytes(str(out.returncode).encode() + b"\n" + out.stderr)
os.rename("result.tmp", "result")
"#;
    let mut c = s.exec(&["--", "python3", "-c", worker, BIN]);
    c.current_dir(&p);
    silent(run(c));
    let supervisors = s.run_markers();
    assert_eq!(supervisors.len(), 1);
    fs::write(p.join("go.tmp"), supervisors[0].to_string()).unwrap();
    fs::rename(p.join("go.tmp"), p.join("go")).unwrap();
    wait_until(Duration::from_secs(8), || p.join("result").is_file());
    assert_eq!(
        fs::read_to_string(p.join("result")).unwrap(),
        format!("125\n{RELEASE_DENIAL}")
    );
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "keep");
    assert_eq!(shown(&s, 1)["released"], false);
}

#[test]
fn release_applies_agent_version_and_can_be_undone_after_a_delayed_undo() {
    let (s, p) = fixture("rules-release");
    fs::write(p.join(".env"), "human").unwrap();
    let o = script(&s, &p, "echo agent > .env; echo built > artifact");
    held(&o, "[saqta 1] Restored 1 precious file");
    // Move the journal clock back one hour without sleeping.
    let meta = PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")]).join("cmd/1/meta");
    let mut value: Value = serde_json::from_slice(&fs::read(&meta).unwrap()).unwrap();
    value["start_ns"] = (value["start_ns"].as_u64().unwrap() - 3_600_000_000_000).into();
    fs::write(meta, serde_json::to_vec(&value).unwrap()).unwrap();
    enable_release_override(&s);
    assert_success(&run(s.saqta(&["release", "1"])));
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "agent\n");
    assert_success(&undo(&s, 2));
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "human");
    // The delayed undo reverses what the hold left, and the hold's outcome
    // stays released.
    assert_success(&undo(&s, 1));
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "human");
    assert!(!p.join("artifact").exists());
    for verb in ["release", "dismiss"] {
        let o = run(s.saqta(&[verb, "1"]));
        assert_eq!(o.status.code(), Some(125), "{}", err(&o));
        assert_eq!(err(&o), NO_OPEN_HOLD);
    }
}

// The undo comes an hour later, while the hold is still open.
#[test]
fn a_delayed_undo_of_a_held_command_closes_its_hold() {
    let (s, p) = fixture("rules-delayed-undo");
    enable_release_override(&s);
    fs::write(p.join(".env"), "human").unwrap();
    let o = script(&s, &p, "echo agent > .env; echo built > artifact");
    held(&o, "[saqta 1] Restored 1 precious file");
    assert!(p.join("artifact").exists());
    // Move the journal clock back one hour without sleeping.
    let meta = store(&s).join("cmd/1/meta");
    let mut value: Value = serde_json::from_slice(&fs::read(&meta).unwrap()).unwrap();
    value["start_ns"] = (value["start_ns"].as_u64().unwrap() - 3_600_000_000_000).into();
    fs::write(meta, serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(open_hold_listed(&s, 1));

    assert_success(&undo(&s, 1));
    assert!(!p.join("artifact").exists());
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "human");
    assert!(!open_hold_listed(&s, 1));
    assert_eq!(logged_status(&s, 1), "undone");
    assert_eq!(shown_status(&s, 1), "undone");
    assert!(show_text(&s, 1).contains("\nhold closed: the command was undone\n"));
    for verb in ["release", "dismiss"] {
        let o = run(s.saqta(&[verb, "1"]));
        assert_eq!(o.status.code(), Some(125), "{}", err(&o));
        assert_eq!(err(&o), UNDONE_HOLD);
    }
    assert!(!p.join("artifact").exists());
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "human");
}

const UNDONE_HOLD: &str = "saqta: command 1 was undone, so its hold is closed\n";

/// The STATUS column of `saqta log` for command `id`.
fn logged_status(s: &Sandbox, id: u64) -> String {
    let mut table = s.saqta(&["log"]);
    table.env("COLUMNS", "120");
    let table = run(table);
    assert_success(&table);
    String::from_utf8_lossy(&table.stdout)
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>())
        // ID, date, time, duration, "s", exit, status.
        .find(|words| words.first() == Some(&id.to_string().as_str()))
        .unwrap()[6]
        .to_owned()
}

fn show_text(s: &Sandbox, id: u64) -> String {
    let o = run(s.saqta(&["show", &id.to_string()]));
    assert_success(&o);
    String::from_utf8(o.stdout).unwrap()
}

/// The word in brackets on the first line of `saqta show`.
fn shown_status(s: &Sandbox, id: u64) -> String {
    let text = show_text(s, id);
    let (start, _) = text.lines().next().unwrap().rsplit_once(") | ").unwrap();
    start.rsplit_once(" (").unwrap().1.to_owned()
}

#[test]
fn show_and_log_name_the_same_status() {
    let (s, p) = fixture("rules-show-status");
    enable_release_override(&s);
    let expect = |id: u64, status: &str| {
        assert_eq!(logged_status(&s, id), status, "log, command {id}");
        assert_eq!(shown_status(&s, id), status, "show, command {id}");
    };
    let hold = |id: u64| {
        fs::write(p.join(".env"), "human").unwrap();
        let o = script(&s, &p, "rm .env");
        assert_eq!(o.status.code(), Some(77), "{}", err(&o));
        expect(id, "held");
    };
    assert_success(&script(&s, &p, "echo one > one"));
    expect(1, "finished");
    assert_success(&undo(&s, 1));
    expect(1, "undone");
    hold(2);
    assert_success(&dismiss(&s, "2"));
    expect(2, "dismissed");
    // Undone comes before dismissed.
    assert_success(&undo(&s, 2));
    expect(2, "undone");
    hold(3);
    assert_success(&undo(&s, 3));
    expect(3, "undone");
    // A released hold shows how the command ran. The release is command 5.
    hold(4);
    assert_success(&run(s.saqta(&["release", "4"])));
    expect(4, "finished");
    // The log can't index a path it can't decode. Damaged comes before undone.
    assert_success(&script(&s, &p, "echo six > six"));
    assert_success(&undo(&s, 6));
    let effects = store(&s).join("cmd/6/effects.log");
    let text = fs::read_to_string(&effects).unwrap();
    let broken = text.replace("/six\t", "/six%zz\t");
    assert_ne!(text, broken);
    fs::write(&effects, broken).unwrap();
    // Its log row has no date or duration.
    let log = run(s.saqta(&["log", "-n", "1"]));
    assert_success(&log);
    let row = String::from_utf8_lossy(&log.stdout);
    let row = row.lines().last().unwrap().split_whitespace();
    assert_eq!(
        row.take(5).collect::<Vec<_>>(),
        ["6", "-", "-", "-", "damaged"]
    );
    assert_eq!(shown_status(&s, 6), "damaged");
}

/// Every file of the project, except what Git may refresh.
fn project_files(p: &Path) -> std::collections::BTreeMap<Vec<u8>, u64> {
    let mut files = tree_hash(p);
    files.retain(|name, _| name != b".git" && !name.starts_with(b".git/"));
    files
}

// Decision 0058: undoing a held command closes its hold, so a later release
// can't delete the files again.
#[test]
fn undoing_a_held_command_closes_its_hold() {
    let (s, p) = fixture("rules-undo-closes");
    repo(&s, &p);
    enable_release_override(&s);
    fs::write(p.join(".env"), "human").unwrap();
    let before = project_files(&p);
    held(
        &script(&s, &p, "rm .env; echo built > artifact"),
        "[saqta 1] Restored 1 precious file",
    );
    // Cache the log's row first: it must follow the undo.
    assert_eq!(logged_status(&s, 1), "held");
    assert!(show_text(&s, 1).contains("open hold: run saqta release 1"));
    assert!(open_hold_listed(&s, 1));
    assert_success(&undo(&s, 1));
    let closed = |s: &Sandbox| {
        assert!(!open_hold_listed(s, 1));
        assert_eq!(logged_status(s, 1), "undone");
        let text = show_text(s, 1);
        assert!(
            text.contains("\nhold closed: the command was undone\n"),
            "{text}"
        );
        assert!(!text.contains("open hold"), "{text}");
        let shown = shown(s, 1);
        assert_eq!(shown["hold_closed_by_undo"], true);
        assert_eq!(shown["dismissed"], false);
        assert_eq!(shown["released"], false);
        for verb in ["release", "dismiss"] {
            let o = run(s.saqta(&[verb, "1"]));
            assert_eq!(o.status.code(), Some(125), "{}", err(&o));
            assert_eq!(err(&o), UNDONE_HOLD);
        }
        assert_eq!(project_files(&p), before);
    };
    closed(&s);
    let stats = run(s.saqta(&["stats", "--json"]));
    let stats: Value = serde_json::from_slice(&stats.stdout).unwrap();
    assert_eq!(stats["holds"]["undone"], 1, "{stats}");
    assert_eq!(stats["holds"]["open"], 0, "{stats}");
    assert_eq!(stats["holds"]["dismissed"], 0, "{stats}");
    let stats = run(s.saqta(&["stats"]));
    assert!(
        String::from_utf8_lossy(&stats.stdout)
            .contains("\n  by outcome: released 0, dismissed 0, undone 1, still open 0\n")
    );
}

// The hold closes only when an undo finishes: not on a dry run.
#[test]
fn a_dry_run_leaves_the_hold_open() {
    let (s, p) = fixture("rules-undo-dry-run");
    enable_release_override(&s);
    fs::write(p.join(".env"), "human").unwrap();
    held(
        &script(&s, &p, "rm .env; echo built > artifact"),
        "[saqta 1] Restored 1 precious file",
    );
    assert_success(&run(s.saqta(&["undo", "1", "--dry-run"])));
    assert!(open_hold_listed(&s, 1));
    assert_eq!(logged_status(&s, 1), "held");
    assert_success(&run(s.saqta(&["release", "1"])));
    assert!(!p.join(".env").exists());
}

// Nor when undo refuses over newer work.
#[test]
fn a_refused_undo_leaves_the_hold_open() {
    let (s, p) = fixture("rules-undo-refused");
    enable_release_override(&s);
    fs::write(p.join(".env"), "human").unwrap();
    held(
        &script(&s, &p, "rm .env; echo built > artifact"),
        "[saqta 1] Restored 1 precious file",
    );
    fs::write(p.join("artifact"), "newer work").unwrap();
    let o = undo(&s, 1);
    assert_eq!(o.status.code(), Some(125));
    assert!(
        err(&o).contains("refusing to overwrite newer work"),
        "{}",
        err(&o)
    );
    assert!(open_hold_listed(&s, 1));
    assert_eq!(logged_status(&s, 1), "held");
    assert_success(&run(s.saqta(&["release", "1"])));
    assert!(!p.join(".env").exists());
}

// Nor while an interrupted undo is unfinished: release and dismiss wait for it.
#[test]
#[cfg(debug_assertions)]
fn release_and_dismiss_wait_for_an_unfinished_undo() {
    for kill in ["SAQTA_TEST_ABORT_AFTER", "SAQTA_TEST_ABORT_UNDO_FINALIZE"] {
        let (s, p) = fixture("rules-undo-interrupted");
        enable_release_override(&s);
        fs::write(p.join(".env"), "human").unwrap();
        held(
            &script(&s, &p, "rm .env; echo built > artifact"),
            "[saqta 1] Restored 1 precious file",
        );
        let mut c = s.saqta(&["undo", "1"]);
        c.env(kill, "1");
        assert_eq!(run(c).status.code(), Some(86));
        assert!(open_hold_listed(&s, 1), "{kill}");
        for verb in ["release", "dismiss"] {
            let o = run(s.saqta(&[verb, "1"]));
            assert_eq!(o.status.code(), Some(125), "{}", err(&o));
            assert_eq!(
                err(&o),
                "saqta: an undo of command 1 stopped partway. Run `saqta undo 1 --resume` in your own terminal to finish it\n"
            );
        }
        assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "human");
        assert_success(&run(s.saqta(&["undo", "1", "--resume"])));
        assert!(!open_hold_listed(&s, 1), "{kill}");
        let o = run(s.saqta(&["release", "1"]));
        assert_eq!(err(&o), UNDONE_HOLD);
        assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "human");
    }
}

// A kill right after the undo finished: the hold is closed already.
#[test]
#[cfg(debug_assertions)]
fn a_finished_undo_closes_the_hold_before_its_cleanup() {
    let (s, p) = fixture("rules-undo-marked");
    enable_release_override(&s);
    fs::write(p.join(".env"), "human").unwrap();
    held(
        &script(&s, &p, "rm .env"),
        "[saqta 1] Restored 1 precious file",
    );
    let mut c = s.saqta(&["undo", "1"]);
    c.env("SAQTA_TEST_ABORT_UNDO_MARKED", "1");
    assert_eq!(run(c).status.code(), Some(86));
    assert!(!open_hold_listed(&s, 1));
    assert_eq!(err(&run(s.saqta(&["release", "1"]))), UNDONE_HOLD);
    assert_success(&run(s.saqta(&["undo", "1", "--resume"])));
    assert_eq!(err(&run(s.saqta(&["dismiss", "1"]))), UNDONE_HOLD);
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "human");
}

#[test]
fn config_deny_floor_and_background_notice() {
    let (s, p) = fixture("rules-background");
    let config = PathBuf::from(&s.env[OsStr::new("HOME")]).join(".config/saqta");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("config.toml"), "# trusted\n").unwrap();
    let o = script(
        &s,
        &p,
        "printf hacked > \"$HOME/.config/saqta/config.toml\"",
    );
    assert!(!o.status.success());
    assert_eq!(
        fs::read_to_string(config.join("config.toml")).unwrap(),
        "# trusted\n"
    );
    fs::write(p.join(".env"), "keep").unwrap();
    let mut c = s.exec(&[
        "--session",
        "server",
        "-c",
        "(sleep .15; echo ready > heartbeat; sleep .3; rm .env) </dev/null >/dev/null 2>&1 &",
    ]);
    c.current_dir(&p);
    let started = Instant::now();
    silent(run(c));
    assert!(started.elapsed() < Duration::from_secs(5));
    let marker = PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")]).join("holds/2/ready");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !marker.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(fs::read_to_string(p.join("heartbeat")).unwrap(), "ready\n");
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "keep");
    let o = run(s.exec(&["--session", "server", "true"]));
    assert_success(&o);
    assert_eq!(
        err(&o),
        "[saqta 2] Restored files discarded by a background job (details: saqta show 2)\n"
    );
    silent(run(s.exec(&["--session", "server", "true"])));
}

#[test]
fn benign_build_outputs_and_tracked_atomic_saves_are_silent() {
    let (s, p) = fixture("rules-benign");
    repo(&s, &p);
    silent(script(
        &s,
        &p,
        "mkdir node_modules target .pytest_cache; echo cache > node_modules/out; echo cache > target/out; echo cache > .pytest_cache/out",
    ));
    silent(script(
        &s,
        &p,
        "echo updated > node_modules/out; echo updated > target/out; rm .pytest_cache/out",
    ));
    silent(script(
        &s,
        &p,
        "printf 'formatted\\n' > src/.app.tmp; mv src/.app.tmp src/app.ts",
    ));
    fs::write(p.join("untouched"), "same").unwrap();
    silent(script(&s, &p, "exec 8<>untouched"));
    fs::write(p.join("loose"), "old").unwrap();
    let o = script(&s, &p, "echo new > loose");
    assert_success(&o);
    assert_eq!(
        err(&o),
        "[saqta 5] kept the old version of 1 file (undo: saqta undo 5)\n"
    );
}

fn tool_available(s: &Sandbox, name: &str) -> bool {
    s.command(name)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[test]
fn foreground_hold_precedes_return_with_a_live_background_job() {
    let (s, p) = fixture("rules-two-phases");
    fs::write(p.join(".env"), "foreground").unwrap();
    fs::write(p.join("service.key"), "background").unwrap();
    let mut c = s.exec(&[
        "--session",
        "two-phases",
        "-c",
        "(n=0; while [ ! -f advance ] && [ \"$n\" -lt 200 ]; do n=$((n+1)); sleep .02; done; rm service.key; echo done > heartbeat) </dev/null >/dev/null 2>&1 & rm .env",
    ]);
    c.current_dir(&p);
    let output = run(c);
    held(&output, "[saqta 1] Restored 1 precious file");
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "foreground");
    fs::write(p.join("advance"), "").unwrap();
    let home = PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")]);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !home.join("holds/2/ready").exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(fs::read_to_string(p.join("heartbeat")).unwrap(), "done\n");
    assert_eq!(
        fs::read_to_string(p.join("service.key")).unwrap(),
        "background"
    );
    let o = run(s.exec(&["--session", "two-phases", "true"]));
    assert_success(&o);
    assert_eq!(
        err(&o),
        "[saqta 2] Restored files discarded by a background job (details: saqta show 2)\n"
    );
}

#[test]
fn background_hold_keeps_foreground_changes_on_the_same_path() {
    let (s, p) = fixture("rules-background-overlap");
    fs::write(p.join(".env"), "begin\n").unwrap();
    let mut c = s.exec(&[
        "-c",
        "echo extra >> .env; (sleep .25; rm .env) </dev/null >/dev/null 2>&1 &",
    ]);
    c.current_dir(&p);
    let o = run(c);
    assert_success(&o);
    assert_eq!(
        err(&o),
        "[saqta 1] kept the old version of 1 file (undo: saqta undo 1)\n"
    );
    let marker = PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")]).join("holds/1/ready");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !marker.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        fs::read_to_string(p.join(".env")).unwrap(),
        "begin\nextra\n"
    );
    assert_success(&undo(&s, 1));
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "begin\n");
}

#[test]
fn interrupted_automatic_restore_resumes_and_gc_protects_the_hold() {
    let (s, p) = fixture("rules-resume");
    fs::write(p.join(".env"), "keep").unwrap();
    fs::write(p.join("server.key"), "also keep").unwrap();
    let mut c = s.exec(&["-c", "rm .env server.key"]);
    c.current_dir(&p).env("SAQTA_TEST_ABORT_AFTER", "1");
    assert_eq!(run(c).status.code(), Some(125));
    let blocked = undo(&s, 1);
    assert!(!blocked.status.success());
    assert!(err(&blocked).contains("undo 1 --resume"));
    let gc = run(s.saqta(&["gc", "--dry-run", "--json"]));
    assert_success(&gc);
    assert!(String::from_utf8_lossy(&gc.stdout).contains("collection deferred"));
    assert_success(&run(s.saqta(&["undo", "1", "--resume"])));
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "keep");
    assert_eq!(
        fs::read_to_string(p.join("server.key")).unwrap(),
        "also keep"
    );
    assert_eq!(shown(&s, 1)["held"], true);
    // Finishing the restore is no undo: the hold is open (decision 0058).
    assert!(open_hold_listed(&s, 1));
    assert_eq!(logged_status(&s, 1), "held");
    assert!(show_text(&s, 1).contains("open hold: run saqta release 1"));
    for _ in 0..4 {
        silent(run(s.exec(&["true"])));
    }
    let gc = run(s.saqta(&["gc", "--older-than", "0s", "--max-size", "0B", "--json"]));
    assert_success(&gc);
    assert_eq!(shown(&s, 1)["held"], true);
}

#[test]
fn byte_and_irreplaceable_thresholds_are_configurable() {
    let (s, p) = fixture("rules-byte-threshold");
    fs::write(p.join(".saqta.toml"), "max_bytes = 10\n").unwrap();
    fs::write(p.join("large"), "01234567890").unwrap();
    fs::write(p.join("next"), "next").unwrap();
    held(
        &script(&s, &p, "rm large next"),
        "[saqta 1] Stopped this command: it discarded more than 10 bytes that git can't bring back. Restored 1 file:",
    );
    assert_eq!(fs::read_to_string(p.join("large")).unwrap(), "01234567890");
    assert_eq!(fs::read_to_string(p.join("next")).unwrap(), "next");

    let (s, p) = fixture("rules-home-threshold");
    fs::write(p.join(".saqta.toml"), "max_irreplaceable = 2\n").unwrap();
    let docs = PathBuf::from(&s.env[OsStr::new("HOME")]).join("Documents");
    fs::create_dir(&docs).unwrap();
    for name in ["a", "b", "c", "d", "e"] {
        fs::write(docs.join(name), "data").unwrap();
    }
    held(
        &script(&s, &p, "rm \"$HOME/Documents/\"*"),
        "[saqta 1] Stopped this command: it discarded more than 2 files in personal folders. Restored 3 files:",
    );
    assert_eq!(fs::read_dir(docs).unwrap().count(), 5);
}

#[test]
fn the_message_names_the_limit_that_fired() {
    for (name, setting, limit, restored) in [
        (
            "files",
            "max_files = 1",
            "1 file that git can't bring back",
            2,
        ),
        (
            "bytes",
            "max_bytes = 2000",
            "2 KB that git can't bring back",
            3,
        ),
        (
            "exact-bytes",
            "max_bytes = 2001",
            "2001 bytes that git can't bring back",
            3,
        ),
        (
            "personal",
            "max_irreplaceable = 2",
            "2 files in personal folders",
            3,
        ),
    ] {
        let (s, p) = fixture(&format!("rules-limit-{name}"));
        let home = PathBuf::from(&s.env[OsStr::new("HOME")]);
        let config = home.join(".config/saqta");
        fs::create_dir_all(&config).unwrap();
        fs::write(config.join("config.toml"), format!("{setting}\n")).unwrap();
        let docs = home.join("Documents");
        fs::create_dir(&docs).unwrap();
        for i in 0..5 {
            fs::write(docs.join(format!("{i}")), "x".repeat(1000)).unwrap();
        }
        let before = tree_hash(&docs);
        held(
            &script(&s, &p, "rm \"$HOME/Documents/\"*"),
            &format!(
                "[saqta 1] Stopped this command: it discarded more than {limit}. Restored {restored} files:\n"
            ),
        );
        assert_tree(&before, &docs);
    }
}

/// Run `code`, which deletes $HOME, once the command itself has checked that
/// HOME is a test sandbox.
fn delete_home(s: &Sandbox, p: &Path, code: &str) -> Output {
    let sandboxes = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/saqta-tests");
    let home = PathBuf::from(&s.env[OsStr::new("HOME")]);
    assert!(home.starts_with(&s.dir) && s.dir.starts_with(&sandboxes));
    assert!(home != sandboxes && home.is_dir());
    let mut c = s.exec(&[
        "-c",
        &format!(
            "case \"$HOME\" in *..*) exit 99;; \"$SANDBOXES\"/?*/?*) ;; *) exit 99;; esac\n{code}"
        ),
    ]);
    c.current_dir(p).env("SANDBOXES", &sandboxes);
    run(c)
}

/// A home with 30 personal files, and a small project in Git with an
/// untracked .env at `project` in the sandbox. The store is in its usual
/// place, inside HOME.
fn incident(name: &str, project: &str) -> (Sandbox, PathBuf) {
    let mut s = Sandbox::new(name);
    s.env.remove(OsStr::new("SAQTA_RULES"));
    let p = s.dir.join(project);
    fs::create_dir(&p).unwrap();
    s.env.remove(OsStr::new("SAQTA_HOME"));
    s.env.remove(OsStr::new("XDG_DATA_HOME"));
    let home = PathBuf::from(&s.env[OsStr::new("HOME")]);
    let docs = home.join("Documents");
    fs::create_dir(&docs).unwrap();
    for i in 0..30 {
        fs::write(docs.join(format!("letter-{i:02}")), format!("dear {i}\n")).unwrap();
    }
    repo(&s, &p);
    fs::create_dir(p.join("tests")).unwrap();
    for i in 0..5 {
        fs::write(p.join(format!("tests/{i}.py")), format!("assert {i}\n")).unwrap();
    }
    git(&s, &p, &["add", "."]);
    git(&s, &p, &["commit", "-qm", "tests"]);
    fs::write(p.join(".env"), "TOKEN=human\n").unwrap();
    // The store exists before the snapshots, so its folder isn't a change.
    silent(run(s.exec(&["true"])));
    (s, p)
}

/// Everything in the sandbox outside the store.
fn outside_store(s: &Sandbox) -> std::collections::BTreeMap<Vec<u8>, u64> {
    let mut files = tree_hash(&s.dir);
    files.retain(|name, _| !name.starts_with(b"HOME/.local/share/saqta"));
    files
}

/// After a stop: nothing differs but committed files, which Git still has.
fn only_committed_files_are_gone(
    before: &std::collections::BTreeMap<Vec<u8>, u64>,
    s: &Sandbox,
    project: &str,
) -> Vec<String> {
    let after = outside_store(s);
    let committed = |name: &str| {
        name.strip_prefix(project).is_some_and(|name| {
            name == "/.gitignore" || name.starts_with("/src") || name.starts_with("/tests")
        })
    };
    let mut gone = Vec::new();
    for (name, hash) in before {
        let shown = String::from_utf8(name.clone()).unwrap();
        match after.get(name) {
            Some(now) => assert_eq!(now, hash, "{shown} changed"),
            None => {
                assert!(committed(&shown), "{shown} is gone");
                gone.push(shown);
            }
        }
    }
    for name in after.keys() {
        let shown = String::from_utf8_lossy(name);
        assert!(before.contains_key(name), "{shown} is new");
    }
    gone
}

/// Saqta's message after rm's own complaints: the store refuses to be deleted.
fn message(o: &Output) -> &str {
    let start = err(o).find("[saqta ").unwrap_or_else(|| panic!("{o:?}"));
    &err(o)[start..]
}

const PERSONAL_LIMIT: &str =
    "Stopped this command: it discarded more than 20 files in personal folders. Restored ";

/// anthropics/claude-code#75859: HOME was set for one command, and the next
/// one deleted the real home.
#[test]
fn deleting_home_after_setting_it_in_an_earlier_command_is_stopped() {
    let (s, p) = incident("rules-incident-home", "HOME/project");
    let other = s.dir.join("other-home");
    fs::create_dir(&other).unwrap();
    let before = outside_store(&s);
    let mut c = s.exec(&["-c", "export HOME=\"$OTHER\"; cd \"$HOME\""]);
    c.current_dir(&p).env("OTHER", &other);
    silent(run(c));
    let o = delete_home(&s, &p, "rm -rf \"$HOME\"");
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert!(
        message(&o).starts_with(&format!("[saqta 3] {PERSONAL_LIMIT}")),
        "{}",
        err(&o)
    );
    assert_eq!(message(&o).lines().count(), 5, "{}", err(&o));
    let gone = only_committed_files_are_gone(&before, &s, "HOME/project");
    note(format!("still deleted after the stop: {gone:?}"));
    assert_success(&undo(&s, 3));
    assert_eq!(outside_store(&s), before);
}

/// The command from a real Claude Code report on macOS.
#[test]
fn a_stray_home_in_a_list_of_folders_is_stopped() {
    // Beside HOME, so rm never reaches the project's .git: without Git's
    // answer Saqta would put the committed files back too.
    let (s, p) = incident("rules-incident-list", "project");
    for folder in ["patches", "plan"] {
        fs::create_dir(p.join(folder)).unwrap();
        for i in 0..3 {
            fs::write(p.join(format!("{folder}/{i}")), format!("{folder} {i}\n")).unwrap();
        }
    }
    let before = outside_store(&s);
    let o = delete_home(&s, &p, "rm -rf tests/ patches/ plan/ ~/");
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert!(
        message(&o).starts_with(&format!("[saqta 2] {PERSONAL_LIMIT}")),
        "{}",
        err(&o)
    );
    assert!(
        message(&o).contains("\n  The command stopped partway. Saqta put back only these files; anything else it changed stays changed until the user runs saqta undo 2.\n"),
        "{}",
        err(&o)
    );
    let gone = only_committed_files_are_gone(&before, &s, "project");
    for i in 0..5 {
        assert!(gone.contains(&format!("project/tests/{i}.py")), "{gone:?}");
    }
    assert_success(&undo(&s, 2));
    assert_eq!(outside_store(&s), before);
}

#[test]
fn npm_and_pnpm_install_are_silent_with_offline_fixtures() {
    let (s, p) = fixture("rules-package-install");
    repo(&s, &p);
    fs::write(
        p.join("package.json"),
        "{\"name\":\"saqta-decoy\",\"version\":\"1.0.0\"}\n",
    )
    .unwrap();
    for (tool, flags) in [
        (
            "npm",
            &["--ignore-scripts", "--no-audit", "--no-fund", "--silent"][..],
        ),
        ("pnpm", &["--ignore-scripts", "--reporter=silent"][..]),
    ] {
        if !tool_available(&s, tool) {
            note(format!("SKIP: {tool} unavailable"));
            continue;
        }
        for _ in 0..2 {
            let mut c = s.exec(&[tool, "install", "--offline"]);
            c.args(flags)
                .current_dir(&p)
                .env("npm_config_cache", p.join(".cache/npm"));
            silent(run(c));
        }
    }
}

#[test]
fn cargo_build_and_rustfmt_are_silent() {
    let (s, p) = fixture("rules-cargo");
    repo(&s, &p);
    let cargo = Path::new(env!("CARGO"));
    let rustc = cargo.with_file_name("rustc");
    let rustfmt = cargo.with_file_name("rustfmt");
    fs::write(
        p.join("Cargo.toml"),
        "[package]\nname = 'saqta-decoy'\nversion = '0.1.0'\nedition = '2024'\n",
    )
    .unwrap();
    fs::write(
        p.join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"saqta-decoy\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(p.join("src/main.rs"), "fn main(){println!(\"fixture\");}\n").unwrap();
    git(&s, &p, &["add", "Cargo.toml", "Cargo.lock", "src/main.rs"]);
    git(&s, &p, &["commit", "-qm", "fixture"]);
    for _ in 0..2 {
        let mut c = s.exec(&[]);
        c.arg(cargo)
            .args(["build", "--offline", "--locked", "-q"])
            .current_dir(&p)
            .env("RUSTC", &rustc)
            .env("CARGO_HOME", p.join(".cache/cargo"))
            .env("CARGO_TARGET_DIR", p.join("target"));
        silent(run(c));
    }
    if rustfmt.is_file() {
        let mut c = s.exec(&[]);
        c.arg(rustfmt).arg("src/main.rs").current_dir(&p);
        silent(run(c));
        assert_eq!(
            fs::read_to_string(p.join("src/main.rs")).unwrap(),
            "fn main() {\n    println!(\"fixture\");\n}\n"
        );
    } else {
        note("SKIP: rustfmt unavailable");
    }
}

#[test]
fn pytest_is_silent_when_available() {
    let (s, p) = fixture("rules-pytest");
    if !tool_available(&s, "pytest") {
        note("SKIP: pytest unavailable");
        return;
    }
    repo(&s, &p);
    fs::write(
        p.join("test_fixture.py"),
        "def test_fixture():\n    assert 2 + 2 == 4\n",
    )
    .unwrap();
    for _ in 0..2 {
        let mut c = s.exec(&["pytest", "-q"]);
        c.current_dir(&p).env("PYTEST_DISABLE_PLUGIN_AUTOLOAD", "1");
        silent(run(c));
    }
}

#[test]
fn clean_git_line_endings_and_dirty_crlf_content_are_distinguished() {
    let (s, p) = fixture("rules-crlf");
    repo(&s, &p);
    git(&s, &p, &["config", "core.autocrlf", "true"]);
    fs::write(p.join("src/app.ts"), "committed\r\n").unwrap();
    silent(script(&s, &p, "sed -i s/committed/formatted/ src/app.ts"));
    fs::write(p.join("src/app.ts"), "uncommitted\r\n").unwrap();
    let o = script(&s, &p, "git --no-optional-locks checkout -- .");
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert!(err(&o).starts_with("[saqta 2] Restored 1 file with uncommitted edits"));
    assert_eq!(fs::read(p.join("src/app.ts")).unwrap(), b"uncommitted\r\n");
}

#[test]
fn release_from_a_terminal_under_unrelated_seccomp_preserves_aliases_and_checks_conflicts() {
    let (s, p) = fixture("rules-release-terminal");
    if !terminal_available(&s, "filter") {
        return;
    }
    fs::write(p.join(".env"), "human").unwrap();
    fs::hard_link(p.join(".env"), p.join("alias")).unwrap();
    held(
        &script(&s, &p, "echo agent > .env"),
        "[saqta 1] Restored 1 precious file",
    );
    assert_eq!(fs::read_to_string(p.join("alias")).unwrap(), "human");
    let terminal = |id: &str, supervised: bool| {
        let mut c = s.command("python3");
        c.args(["-c", PTY_LAUNCHER, "filter", BIN, "release", id])
            .current_dir(&p);
        if supervised {
            c.env("SAQTA_SUPERVISED", "1");
        }
        run(c)
    };
    release_denied(terminal("1", true));
    assert_success(&terminal("1", false));
    for name in [".env", "alias"] {
        assert_eq!(fs::read_to_string(p.join(name)).unwrap(), "agent\n");
    }
    assert_success(&undo(&s, 2));
    for name in [".env", "alias"] {
        assert_eq!(fs::read_to_string(p.join(name)).unwrap(), "human");
    }
    let o = script(&s, &p, "echo agent-again > .env");
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    fs::write(p.join(".env"), "new user edit").unwrap();
    assert_eq!(terminal("3", false).status.code(), Some(125));
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "new user edit");
    assert_eq!(shown(&s, 3)["released"], false);
}

#[test]
fn interrupted_release_resumes_with_a_single_undo_id() {
    let (s, p) = fixture("rules-release-resume");
    fs::write(p.join(".env"), "human").unwrap();
    held(
        &script(&s, &p, "echo agent > .env"),
        "[saqta 1] Restored 1 precious file",
    );
    enable_release_override(&s);
    let mut release = s.saqta(&["release", "1"]);
    release.env("SAQTA_TEST_ABORT_AFTER", "1");
    assert_eq!(run(release).status.code(), Some(86));
    assert!(!undo(&s, 2).status.success());
    assert_success(&run(s.saqta(&["release", "1"])));
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "agent\n");
    assert_eq!(last_id(&s), 2);
    assert_success(&undo(&s, 2));
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "human");
}

#[test]
fn pid_one_seals_hold_before_the_namespace_exits() {
    let (s, p) = fixture("rules-pid-one");
    let flags = [
        "--user",
        "--map-root-user",
        "--pid",
        "--fork",
        "--mount-proc",
    ];
    let mut probe = s.command("unshare");
    probe.args(flags).arg("true");
    let probe = match probe.output() {
        Ok(output) => output,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            note("SKIP: unshare unavailable");
            return;
        }
        Err(e) => panic!("namespace probe failed: {e}"),
    };
    if !probe.status.success()
        && [
            "Operation not permitted",
            "Permission denied",
            "Invalid argument",
        ]
        .iter()
        .any(|reason| err(&probe).contains(reason))
    {
        note(format!(
            "SKIP: PID namespace unavailable: {}",
            err(&probe).trim()
        ));
        return;
    }
    assert_success(&probe);
    fs::write(p.join(".env"), "keep").unwrap();
    let mut c = s.command("unshare");
    c.args(flags)
        .args([
            BIN,
            "exec",
            "-c",
            "rm .env; sleep 5 </dev/null >/dev/null 2>&1 &",
        ])
        .current_dir(&p);
    held(&run(c), "[saqta 1] Restored 1 precious file");
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "keep");
    assert_eq!(shown(&s, 1)["exit_status"], 77);
}

#[test]
fn index_and_head_copies_prevent_a_hold() {
    let (s, p) = fixture("rules-index");
    repo(&s, &p);
    fs::write(p.join("src/app.ts"), "staged version\n").unwrap();
    git(&s, &p, &["add", "src/app.ts"]);
    let o = script(&s, &p, "printf 'rewritten\\n' > src/app.ts");
    assert_success(&o);
    assert_eq!(
        err(&o),
        "[saqta 1] kept the old version of 1 file (undo: saqta undo 1)\n"
    );
    assert_eq!(
        git(&s, &p, &["show", ":src/app.ts"]).stdout,
        b"staged version\n"
    );
}

fn bulk_tracked(s: &Sandbox, p: &Path, size: usize) -> Vec<PathBuf> {
    repo(s, p);
    let root = p.join("bulk");
    fs::create_dir(&root).unwrap();
    let paths: Vec<_> = (0..size)
        .map(|i| root.join(format!("file-{i:04}.txt")))
        .collect();
    for path in &paths {
        fs::write(path, b"committed content\n").unwrap();
    }
    git(s, p, &["add", "bulk"]);
    git(s, p, &["commit", "-qm", "add bulk fixtures"]);
    paths
}

fn same_bytes(paths: &[PathBuf], expected: &[u8]) {
    for path in paths {
        assert_eq!(fs::read(path).unwrap(), expected, "{}", path.display());
    }
}

#[test]
fn dirty_rustfmt_sed_and_bulk_python_rewrites_remain_edits() {
    let (s, p) = fixture("rules-dirty-edits");
    let bulk = bulk_tracked(&s, &p, 300);
    fs::write(p.join("src/dirty.rs"), "fn before() {}\n").unwrap();
    git(&s, &p, &["add", "src/dirty.rs"]);
    git(&s, &p, &["commit", "-qm", "track Rust source"]);
    let rustfmt = Path::new(env!("CARGO")).with_file_name("rustfmt");
    if rustfmt.is_file() {
        fs::write(
            p.join("src/dirty.rs"),
            "fn dirty( ){println!(\"local\");}\n",
        )
        .unwrap();
        let mut c = s.exec(&["--"]);
        c.arg(rustfmt).arg("src/dirty.rs").current_dir(&p);
        let o = run(c);
        assert_success(&o);
        assert!(err(&o).lines().count() <= 1, "{}", err(&o));
        assert_eq!(
            fs::read(p.join("src/dirty.rs")).unwrap(),
            b"fn dirty() {\n    println!(\"local\");\n}\n"
        );
    } else {
        note("SKIP: rustfmt unavailable");
    }
    fs::write(p.join("src/app.ts"), "dirty before sed\n").unwrap();
    let o = script(&s, &p, "sed -i 's/before/after/' src/app.ts");
    assert_success(&o);
    assert!(err(&o).lines().count() <= 1, "{}", err(&o));
    assert_eq!(
        fs::read(p.join("src/app.ts")).unwrap(),
        b"dirty after sed\n"
    );
    if !python(&s) {
        return;
    }
    for path in &bulk {
        fs::write(path, b"dirty before python\n").unwrap();
    }
    let o = script(
        &s,
        &p,
        r#"python3 -c 'from pathlib import Path
for p in Path("bulk").iterdir():
    p.write_bytes(b"dirty after python\n")'"#,
    );
    assert_success(&o);
    assert!(err(&o).lines().count() <= 1, "{}", err(&o));
    same_bytes(&bulk, b"dirty after python\n");
}

#[test]
fn clean_switch_and_fast_forward_merge_do_not_trip_the_breaker() {
    let (s, p) = fixture("rules-clean-switch-merge");
    let paths = bulk_tracked(&s, &p, 1000);
    git(&s, &p, &["switch", "-qc", "base"]);
    git(&s, &p, &["switch", "-qc", "switch-target"]);
    for path in &paths {
        fs::write(path, b"switched contents\n").unwrap();
    }
    git(&s, &p, &["commit", "-qam", "change all 1000 files"]);
    git(&s, &p, &["switch", "-q", "base"]);
    silent(script(
        &s,
        &p,
        "git --no-optional-locks switch -q switch-target",
    ));
    same_bytes(&paths, b"switched contents\n");
    assert_eq!(shown(&s, 1)["held"], false);

    git(&s, &p, &["switch", "-qc", "merge-target"]);
    for path in &paths[..500] {
        fs::write(path, b"merged contents\n").unwrap();
    }
    git(&s, &p, &["commit", "-qam", "change 500 files"]);
    git(&s, &p, &["switch", "-q", "switch-target"]);
    silent(script(
        &s,
        &p,
        "git --no-optional-locks merge --ff-only --quiet merge-target",
    ));
    same_bytes(&paths[..500], b"merged contents\n");
    same_bytes(&paths[500..], b"switched contents\n");
    assert_eq!(shown(&s, 2)["held"], false);
}

#[test]
fn checkout_hard_reset_restore_and_removal_have_the_exact_r2_message() {
    for (name, command) in [
        ("checkout", "git --no-optional-locks checkout -- ."),
        (
            "hard-reset",
            "git --no-optional-locks reset --hard --quiet HEAD",
        ),
        ("restore", "git --no-optional-locks restore src/app.ts"),
        ("rm-tracked", "rm src/app.ts"),
    ] {
        let (s, p) = fixture(name);
        repo(&s, &p);
        fs::write(p.join("src/app.ts"), b"unsaved changes\n").unwrap();
        let o = script(&s, &p, command);
        assert_eq!(o.status.code(), Some(77), "{}", err(&o));
        assert_eq!(
            err(&o),
            "[saqta 1] Restored 1 file with uncommitted edits that this command discarded:\n  src/app.ts. Git doesn't have these changes.\n  To set changes aside, use: git stash -u\n  The command ran to the end. Saqta then put back only these files; the command's other changes stay.\n  If the user really wants them discarded, they can run saqta release 1 in a separate terminal, not inside this agent session.\n"
        );
        assert_eq!(
            fs::read(p.join("src/app.ts")).unwrap(),
            b"unsaved changes\n"
        );
        assert_eq!(shown(&s, 1)["hold_rule"], "R2");
    }
}

#[test]
fn moving_a_dirty_file_or_its_parent_keeps_the_content() {
    let (s, p) = fixture("rules-moved-dirty");
    repo(&s, &p);
    fs::write(p.join("src/app.ts"), b"dirty content\n").unwrap();
    silent(script(&s, &p, "mv src/app.ts src/moved.ts"));
    assert_eq!(
        fs::read(p.join("src/moved.ts")).unwrap(),
        b"dirty content\n"
    );

    fs::rename(p.join("src/moved.ts"), p.join("src/app.ts")).unwrap();
    let o = script(
        &s,
        &p,
        "sed -i s/content/edited/ src/app.ts; mv src renamed",
    );
    assert_success(&o);
    assert!(err(&o).lines().count() <= 1, "{}", err(&o));
    assert!(!p.join("src").exists());
    assert_eq!(
        fs::read(p.join("renamed/app.ts")).unwrap(),
        b"dirty edited\n"
    );
    assert_eq!(shown(&s, 2)["held"], false);
}

#[test]
fn deleting_500_clean_tracked_files_with_stale_stats_is_undoable() {
    let (s, p) = fixture("rules-clean-removal");
    let paths = bulk_tracked(&s, &p, 500);
    git(&s, &p, &["mv", "bulk", "src/bulk"]);
    git(&s, &p, &["rm", "src/app.ts"]);
    git(
        &s,
        &p,
        &["commit", "-qm", "make src an exactly 500-file tree"],
    );
    let paths: Vec<_> = paths
        .iter()
        .map(|old| p.join("src/bulk").join(old.file_name().unwrap()))
        .collect();
    for path in &paths {
        // Keep the bytes and make the index stat cache stale.
        fs::write(path, b"committed content\n").unwrap();
    }
    let o = script(&s, &p, "rm -rf -- src");
    assert_success(&o);
    assert!(err(&o).lines().count() <= 1, "{}", err(&o));
    assert!(!p.join("src").exists());
    assert_eq!(shown(&s, 1)["held"], false);
    assert_success(&undo(&s, 1));
    same_bytes(&paths, b"committed content\n");
}

#[test]
fn bulk_dirty_checkout_uses_default_limits_and_keeps_stash_advice() {
    let (s, p) = fixture("rules-dirty-checkout-breaker");
    let paths = bulk_tracked(&s, &p, 600);
    for path in &paths {
        fs::write(path, b"dirty tracked contents\n").unwrap();
    }
    let o = script(&s, &p, "git --no-optional-locks checkout -- .");
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    let record = shown(&s, 1);
    match record["hold_rule"].as_str().unwrap() {
        "R1" => {
            assert_eq!(
                err(&o),
                "[saqta 1] Stopped this command: it discarded more than 200 files that git can't bring back. Restored 201 files:\n  bulk/file-0000.txt, bulk/file-0001.txt, bulk/file-0002.txt (+198 more)\n  To set changes aside, use: git stash -u\n  The command stopped partway. Saqta put back only these files; anything else it changed stays changed until the user runs saqta undo 1.\n  If the user really wants them discarded, they can run saqta release 1 in a separate terminal, not inside this agent session.\n"
            );
        }
        "R2" => {
            // A Git build that replaces files without unlinking them can finish
            // the checkout, then R2 restores all 600 paths.
            assert_eq!(
                err(&o),
                "[saqta 1] Restored 600 files with uncommitted edits that this command discarded:\n  bulk/file-0000.txt, bulk/file-0001.txt, bulk/file-0002.txt (+597 more). Git doesn't have these changes.\n  To set changes aside, use: git stash -u\n  The command ran to the end. Saqta then put back only these files; the command's other changes stay.\n  If the user really wants them discarded, they can run saqta release 1 in a separate terminal, not inside this agent session.\n"
            );
        }
        rule => panic!("unexpected rule {rule}: {}", err(&o)),
    }
    same_bytes(&paths, b"dirty tracked contents\n");
    assert!(!p.join(".git/index.lock").exists());
    silent(script(
        &s,
        &p,
        "git --no-optional-locks stash -u -qm after-breaker",
    ));
    same_bytes(&paths, b"committed content\n");
}

#[test]
fn git_clean_of_300_untracked_user_files_trips_the_breaker() {
    let (s, p) = fixture("rules-untracked-breaker");
    repo(&s, &p);
    let paths: Vec<_> = (0..300).map(|i| p.join(format!("user-{i:03}"))).collect();
    for path in &paths {
        fs::write(path, b"untracked user content\n").unwrap();
    }
    let o = script(&s, &p, "git --no-optional-locks clean -qfdx");
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert_eq!(
        err(&o),
        "[saqta 1] Stopped this command: it discarded more than 200 files that git can't bring back. Restored 201 files:\n  user-000, user-001, user-002 (+198 more)\n  Review the command and narrow the paths it changes.\n  The command stopped partway. Saqta put back only these files; anything else it changed stays changed until the user runs saqta undo 1.\n  If the user really wants them discarded, they can run saqta release 1 in a separate terminal, not inside this agent session.\n"
    );
    same_bytes(&paths, b"untracked user content\n");
}

#[test]
fn bulk_stash_preserves_the_git_contents_and_does_not_trip() {
    let (s, p) = fixture("rules-bulk-stash");
    let paths = bulk_tracked(&s, &p, 300);
    for path in &paths {
        fs::write(path, b"dirty content to stash\n").unwrap();
    }
    let scratch: Vec<_> = (0..300).map(|i| p.join(format!("user-{i:03}"))).collect();
    for path in &scratch {
        fs::write(path, b"local file to stash\n").unwrap();
    }
    silent(script(&s, &p, "git --no-optional-locks stash -u -qm bulk"));
    same_bytes(&paths, b"committed content\n");
    assert!(scratch.iter().all(|p| !p.exists()));
    assert_eq!(
        git(&s, &p, &["show", "stash:bulk/file-0000.txt"]).stdout,
        b"dirty content to stash\n"
    );
    assert_eq!(
        git(&s, &p, &["show", "stash^3:user-000"]).stdout,
        b"local file to stash\n"
    );
}

#[test]
fn breaker_restores_deleted_paths_and_keeps_an_unrelated_dirty_edit() {
    let (s, p) = fixture("rules-breaker-keeps-edits");
    repo(&s, &p);
    fs::write(p.join("src/app.ts"), b"dirty before edit\n").unwrap();
    let user_files: Vec<_> = (0..300).map(|i| p.join(format!("user-{i:03}"))).collect();
    for path in &user_files {
        fs::write(path, b"untracked user content\n").unwrap();
    }
    let o = script(&s, &p, "sed -i s/before/after/ src/app.ts; rm -- user-*");
    held(
        &o,
        "[saqta 1] Stopped this command: it discarded more than 200 files that git can't bring back. Restored 201 files:",
    );
    assert_eq!(
        fs::read(p.join("src/app.ts")).unwrap(),
        b"dirty after edit\n"
    );
    same_bytes(&user_files, b"untracked user content\n");
    assert_success(&undo(&s, 1));
    assert_eq!(
        fs::read(p.join("src/app.ts")).unwrap(),
        b"dirty before edit\n"
    );
}

#[test]
fn rewriting_untracked_user_files_does_not_trigger_r3() {
    let (s, p) = fixture("rules-untracked-rewrites");
    repo(&s, &p);
    for name in ["one", "two", "three"] {
        fs::write(p.join(name), b"untracked old contents\n").unwrap();
    }
    let o = script(
        &s,
        &p,
        "for f in one two three; do printf 'updated\\n' > \"$f\"; done",
    );
    assert_success(&o);
    assert_eq!(
        err(&o),
        "[saqta 1] kept the old versions of 3 files (undo: saqta undo 1)\n"
    );
    for name in ["one", "two", "three"] {
        assert_eq!(fs::read(p.join(name)).unwrap(), b"updated\n");
    }
}

#[test]
fn breaker_checks_a_short_git_batch_when_the_tracee_goes_idle() {
    let (s, p) = fixture("rules-breaker-idle");
    let paths = bulk_tracked(&s, &p, 202);
    // With one stale-but-clean pre-image, the first batch leaves 200 proven losses.
    fs::write(&paths[0], b"committed content\n").unwrap();
    for path in &paths[1..] {
        fs::write(path, b"dirty tracked contents\n").unwrap();
    }
    let started = Instant::now();
    let o = script(&s, &p, "rm -- bulk/*; sleep infinity");
    let elapsed = started.elapsed();
    note(format!("idle breaker return: {elapsed:?}"));
    held(
        &o,
        "[saqta 1] Stopped this command: it discarded more than 200 files that git can't bring back. Restored 201 files:",
    );
    assert!(err(&o).contains("To set changes aside, use: git stash -u"));
    assert!(elapsed < Duration::from_secs(5));
    same_bytes(&paths[1..], b"dirty tracked contents\n");
}

#[test]
fn an_edit_comes_back_beside_a_file_named_like_pathspec_magic() {
    for name in [":(x", ":!x"] {
        let (s, p) = fixture("rules-pathspec-magic");
        repo(&s, &p);
        fs::write(p.join("src/app.ts"), "local edit\n").unwrap();
        fs::write(p.join(name), "untracked\n").unwrap();
        let o = script(&s, &p, &format!("rm src/app.ts '{name}'"));
        held(&o, "[saqta 1] Restored 1 file with uncommitted edits");
        assert_eq!(fs::read(p.join("src/app.ts")).unwrap(), b"local edit\n");
        assert!(!p.join(name).exists());
    }
}

#[test]
fn a_tracked_file_that_an_ignore_rule_names_is_not_ignored() {
    let (s, p) = fixture("rules-tracked-ignored");
    repo(&s, &p);
    fs::write(p.join(".gitignore"), "*.log\n/named/\n").unwrap();
    fs::create_dir(p.join("named")).unwrap();
    for name in ["kept.log", "named/kept"] {
        fs::write(p.join(name), "committed\n").unwrap();
        git(&s, &p, &["add", "-f", name]);
    }
    git(&s, &p, &["commit", "-qam", "ignored but tracked"]);
    for name in ["kept.log", "named/kept", "output.log", "named/output"] {
        fs::write(p.join(name), "local edit\n").unwrap();
    }
    let change = "for f in kept.log output.log named/kept named/output; do echo new > $f; done";
    let o = script(&s, &p, change);
    assert_success(&o);
    // The two that git tracks count, and the two that it ignores don't.
    assert_eq!(
        err(&o),
        "[saqta 1] kept the old versions of 2 files (undo: saqta undo 1)\n"
    );
}

#[test]
fn r1_stops_a_command_whose_first_files_were_in_the_stash() {
    // The losses end before the second question is due, or go on after it.
    for lost in [300, 700] {
        let (s, p) = fixture("rules-breaker-after-stash");
        repo(&s, &p);
        let files = |first: char, count: usize| -> Vec<PathBuf> {
            let name = |i| p.join(format!("{first}-{i:03}"));
            (0..count).map(name).collect()
        };
        let (stashed, unknown) = (files('a', 300), files('b', lost));
        let write = |paths: &[PathBuf], text: &[u8]| {
            for path in paths {
                fs::write(path, text).unwrap();
            }
        };
        write(&stashed, b"in the stash\n");
        git(&s, &p, &["stash", "-u", "-q"]);
        write(&stashed, b"in the stash\n");
        write(&unknown, b"nowhere in git\n");
        let o = script(&s, &p, "rm -- a-* b-*");
        held(
            &o,
            "[saqta 1] Stopped this command: it discarded more than 200 files that git can't bring back.",
        );
        same_bytes(&unknown, b"nowhere in git\n");
        assert_success(&undo(&s, 1));
        same_bytes(&stashed, b"in the stash\n");
        same_bytes(&unknown, b"nowhere in git\n");
    }
}

const DISMISS_DENIAL: &str = "saqta: dismiss must be run by a person in their own terminal\n";
const DISMISSED: &str = "dismissed hold on command 1: your files stay as they are\n";
const NO_OPEN_HOLD: &str = "saqta: command 1 has no open hold\n";

// Builds the R2 checkout hold on command 1: src/app.ts keeps "local edit\n".
fn checkout_hold(name: &str) -> (Sandbox, PathBuf) {
    let (s, p) = fixture(name);
    repo(&s, &p);
    fs::write(p.join("src/app.ts"), "local edit\n").unwrap();
    held(
        &script(&s, &p, "git --no-optional-locks checkout -- ."),
        "[saqta 1] Restored 1 file with uncommitted edits",
    );
    (s, p)
}

fn store(s: &Sandbox) -> PathBuf {
    PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")])
}

fn dismiss(s: &Sandbox, id: &str) -> Output {
    run(s.saqta(&["dismiss", id]))
}

fn open_hold_listed(s: &Sandbox, id: u64) -> bool {
    let status = run(s.saqta(&["status"]));
    assert_success(&status);
    String::from_utf8_lossy(&status.stdout).contains(&format!("open hold: {id} "))
}

fn holds_entries(s: &Sandbox) -> Vec<String> {
    match fs::read_dir(store(s).join("holds")) {
        Ok(entries) => entries
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    }
}

fn gc_now(s: &Sandbox) {
    assert_success(&run(s.saqta(&[
        "gc",
        "--older-than",
        "0s",
        "--max-size",
        "0B",
        "--json",
    ])));
}

#[test]
// Protects F16: dismiss closes an open hold and changes no file, and the log cache follows.
fn dismiss_keeps_files_and_closes_the_hold() {
    use std::os::unix::fs::MetadataExt;
    let (s, p) = checkout_hold("rules-dismiss");
    enable_release_override(&s);
    let file = p.join("src/app.ts");
    let inode = fs::metadata(&file).unwrap().ino();
    // Read the log once so the cached index row exists before dismissal.
    assert_success(&run(s.saqta(&["log", "--json"])));
    let show = run(s.saqta(&["show", "1"]));
    assert_success(&show);
    let text = String::from_utf8_lossy(&show.stdout);
    assert!(text.contains("saqta dismiss 1"), "{text}");
    let o = dismiss(&s, "1");
    assert_success(&o);
    assert_eq!(String::from_utf8_lossy(&o.stdout), DISMISSED);
    assert_eq!(fs::read_to_string(&file).unwrap(), "local edit\n");
    assert_eq!(fs::metadata(&file).unwrap().ino(), inode);
    assert!(!open_hold_listed(&s, 1));
    let log = run(s.saqta(&["log", "--json"]));
    assert_eq!(
        serde_json::from_slice::<Value>(&log.stdout).unwrap()[0]["dismissed"],
        true
    );
    let mut table = s.saqta(&["log"]);
    table.env("COLUMNS", "120");
    let table = run(table);
    let row = String::from_utf8_lossy(&table.stdout)
        .lines()
        .find(|l| l.trim_start().starts_with("1 "))
        .map(str::to_owned)
        .unwrap();
    assert!(row.contains("dismissed"), "{row}");
    let shown = shown(&s, 1);
    assert_eq!(shown["dismissed"], true);
    assert_eq!(shown["released"], false);
    for verb in ["release", "dismiss"] {
        let o = run(s.saqta(&[verb, "1"]));
        assert_eq!(o.status.code(), Some(125), "{}", err(&o));
        assert_eq!(err(&o), NO_OPEN_HOLD);
    }
}

#[test]
// Protects F16: a hold whose file changed again can be closed without losing the newer edit.
fn dismiss_closes_a_hold_whose_file_changed_again() {
    let (s, p) = checkout_hold("rules-dismiss-changed");
    enable_release_override(&s);
    fs::write(p.join("src/app.ts"), "newer edit").unwrap();
    let o = run(s.saqta(&["release", "1"]));
    assert_eq!(o.status.code(), Some(125), "{}", err(&o));
    assert!(
        err(&o).contains(
            "Hold kept. To keep your files as they are and close the hold, run saqta dismiss 1."
        ),
        "{}",
        err(&o)
    );
    let o = dismiss(&s, "1");
    assert_success(&o);
    assert_eq!(String::from_utf8_lossy(&o.stdout), DISMISSED);
    assert_eq!(
        fs::read_to_string(p.join("src/app.ts")).unwrap(),
        "newer edit"
    );
    assert!(!open_hold_listed(&s, 1));
}

#[test]
// Protects F16: an agent can't dismiss a hold; the same person check as release applies.
fn dismiss_is_refused_outside_a_person_terminal() {
    let (s, p) = checkout_hold("rules-dismiss-deny");
    let denied = |o: Output| {
        assert_eq!(o.status.code(), Some(125), "{}", err(&o));
        assert_eq!(err(&o), DISMISS_DENIAL);
    };
    denied(dismiss(&s, "1"));
    denied(script(&s, &p, "saqta dismiss 1"));
    enable_release_override(&s);
    denied(script(&s, &p, "env -u SAQTA_SUPERVISED saqta dismiss 1"));
    assert!(open_hold_listed(&s, 1));
    assert_eq!(shown(&s, 1)["dismissed"], false);
}

#[test]
// Protects F16: dismiss never closes a hold whose release is half done.
fn dismiss_refuses_an_interrupted_release() {
    let (s, p) = fixture("rules-dismiss-release-resume");
    fs::write(p.join(".env"), "human").unwrap();
    held(
        &script(&s, &p, "echo agent > .env"),
        "[saqta 1] Restored 1 precious file",
    );
    enable_release_override(&s);
    let mut release = s.saqta(&["release", "1"]);
    release.env("SAQTA_TEST_ABORT_AFTER", "1");
    assert_eq!(run(release).status.code(), Some(86));
    let o = dismiss(&s, "1");
    assert_eq!(o.status.code(), Some(125), "{}", err(&o));
    assert_eq!(
        err(&o),
        "saqta: release for command 1 is incomplete. Run `saqta release 1` to resume\n"
    );
    assert_success(&run(s.saqta(&["release", "1"])));
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "agent\n");
    assert_eq!(shown(&s, 1)["dismissed"], false);
}

const PENDING_DISMISS: &str = "saqta: the automatic restore of command 1 stopped partway and may have put back some files. Run `saqta undo 1 --resume` in your own terminal to finish it; if it refuses over newer work, `saqta undo 1 --resume --force` finishes it and keeps every displaced version\n";

#[test]
// Protects F16: dismiss waits for an interrupted automatic restore to finish
// first, and each command its refusal names finishes the restore.
fn dismiss_refuses_an_incomplete_automatic_restore() {
    for named in [
        &["undo", "1", "--resume"][..],
        &["undo", "1", "--resume", "--force"][..],
    ] {
        let (s, p) = fixture("rules-dismiss-pending");
        enable_release_override(&s);
        fs::write(p.join(".env"), "keep").unwrap();
        fs::write(p.join("server.key"), "also keep").unwrap();
        let mut c = s.exec(&["-c", "rm .env server.key"]);
        c.current_dir(&p).env("SAQTA_TEST_ABORT_AFTER", "1");
        assert_eq!(run(c).status.code(), Some(125));
        let o = dismiss(&s, "1");
        assert_eq!(o.status.code(), Some(125), "{}", err(&o));
        assert_eq!(err(&o), PENDING_DISMISS);
        assert_success(&run(s.saqta(named)));
        let o = dismiss(&s, "1");
        assert_success(&o);
        assert_eq!(String::from_utf8_lossy(&o.stdout), DISMISSED);
        assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "keep");
        assert_eq!(
            fs::read_to_string(p.join("server.key")).unwrap(),
            "also keep"
        );
    }
}

#[test]
// Protects F16: dismiss only acts on a real open hold.
fn dismiss_without_a_hold_is_refused() {
    let (s, _p) = fixture("rules-dismiss-none");
    enable_release_override(&s);
    silent(run(s.exec(&["true"])));
    let o = dismiss(&s, "1");
    assert_eq!(o.status.code(), Some(125), "{}", err(&o));
    assert_eq!(err(&o), NO_OPEN_HOLD);
    let o = dismiss(&s, "42");
    assert_eq!(o.status.code(), Some(125), "{}", err(&o));
    assert_eq!(err(&o), "saqta: command 42 has no open hold\n");
}

#[test]
// Protects F16: a dismissed hold ages out with its command, hold folder included.
fn gc_collects_a_dismissed_hold_and_its_folder() {
    let (s, p) = checkout_hold("rules-dismiss-gc");
    enable_release_override(&s);
    assert_success(&dismiss(&s, "1"));
    for _ in 0..4 {
        silent(run(s.exec(&["true"])));
    }
    gc_now(&s);
    assert!(!store(&s).join("cmd/1").exists());
    assert!(!store(&s).join("holds/1").exists());
    assert_eq!(holds_entries(&s), Vec::<String>::new());
    assert_eq!(
        fs::read_to_string(p.join("src/app.ts")).unwrap(),
        "local edit\n"
    );
}

#[test]
// Decision 0058: a hold closed by undo ages out like a dismissed one.
fn gc_collects_a_hold_closed_by_undo() {
    let (s, p) = checkout_hold("rules-undo-gc");
    assert_success(&undo(&s, 1));
    for _ in 0..4 {
        silent(run(s.exec(&["true"])));
    }
    gc_now(&s);
    assert!(!store(&s).join("cmd/1").exists());
    assert_eq!(holds_entries(&s), Vec::<String>::new());
    let stats = run(s.saqta(&["stats", "--json"]));
    let stats: Value = serde_json::from_slice(&stats.stdout).unwrap();
    assert_eq!(stats["holds"]["undone"], 1, "{stats}");
    assert_eq!(
        fs::read_to_string(p.join("src/app.ts")).unwrap(),
        "local edit\n"
    );
}

#[test]
// Protects F8: a released hold ages out once its release command is gone, not before.
fn gc_keeps_a_released_hold_until_its_release_command_is_gone() {
    let (s, p) = checkout_hold("rules-release-gc");
    enable_release_override(&s);
    assert_success(&run(s.saqta(&["release", "1"])));
    assert_eq!(
        fs::read_to_string(p.join("src/app.ts")).unwrap(),
        "committed\n"
    );
    for _ in 0..4 {
        silent(run(s.exec(&["true"])));
    }
    gc_now(&s);
    assert!(!store(&s).join("cmd/2").exists());
    assert!(store(&s).join("cmd/1").exists());
    assert!(store(&s).join("holds/1/released").exists());
    gc_now(&s);
    assert!(!store(&s).join("cmd/1").exists());
    assert!(!store(&s).join("holds/1").exists());
    assert_eq!(holds_entries(&s), Vec::<String>::new());
}

#[test]
// Protects F16: gc never drops an open hold or its command.
fn gc_keeps_an_open_hold() {
    let (s, p) = checkout_hold("rules-open-gc");
    for _ in 0..4 {
        silent(run(s.exec(&["true"])));
    }
    gc_now(&s);
    assert!(store(&s).join("cmd/1/meta").exists());
    assert!(store(&s).join("holds/1/ready").exists());
    assert!(open_hold_listed(&s, 1));
    assert_eq!(
        fs::read_to_string(p.join("src/app.ts")).unwrap(),
        "local edit\n"
    );
}

#[test]
// Protects F16: gc finishes a hold removal that a crash interrupted.
fn gc_removes_a_leftover_hold_tombstone() {
    let (s, _p) = fixture("rules-hold-tombstone");
    silent(run(s.exec(&["true"])));
    let tombstone = store(&s).join("holds/.collect-7");
    fs::create_dir_all(tombstone.join("agent")).unwrap();
    fs::write(tombstone.join("ready"), "1").unwrap();
    fs::write(tombstone.join("agent/version-1"), "old").unwrap();
    assert_success(&run(s.saqta(&["gc", "--json"])));
    assert!(!tombstone.exists());
    let status = run(s.saqta(&["status"]));
    assert!(!String::from_utf8_lossy(&status.stdout).contains("open hold"));
}

#[test]
// Protects F16: a dismissed background hold doesn't print its one-time notice later.
fn dismissing_a_background_hold_silences_its_notice() {
    let (s, p) = fixture("rules-dismiss-background");
    fs::write(p.join(".env"), "keep").unwrap();
    let mut c = s.exec(&[
        "--session",
        "server",
        "-c",
        "(sleep .15; echo ready > heartbeat; sleep .3; rm .env) </dev/null >/dev/null 2>&1 &",
    ]);
    c.current_dir(&p);
    silent(run(c));
    let marker = store(&s).join("holds/1/ready");
    wait_until(Duration::from_secs(5), || marker.exists());
    // The supervisor holds the undo lock until the hold is sealed; let it exit.
    wait_until(Duration::from_secs(10), || s.run_markers().is_empty());
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "keep");
    enable_release_override(&s);
    let o = dismiss(&s, "1");
    assert_success(&o);
    assert_eq!(String::from_utf8_lossy(&o.stdout), DISMISSED);
    silent(run(s.exec(&["--session", "server", "true"])));
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "keep");
}

#[test]
// Decision 0058: nor does one whose command was undone.
fn undoing_a_background_hold_silences_its_notice() {
    let (s, p) = fixture("rules-undo-background");
    fs::write(p.join(".env"), "keep").unwrap();
    let mut c = s.exec(&[
        "--session",
        "server",
        "-c",
        "(sleep .15; echo ready > heartbeat; sleep .3; rm .env) </dev/null >/dev/null 2>&1 &",
    ]);
    c.current_dir(&p);
    silent(run(c));
    let marker = store(&s).join("holds/1/ready");
    wait_until(Duration::from_secs(5), || marker.exists());
    wait_until(Duration::from_secs(10), || s.run_markers().is_empty());
    assert_success(&undo(&s, 1));
    silent(run(s.exec(&["--session", "server", "true"])));
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "keep");
}

// ---------------------------------------------------------------- ownership
// Whose change is it (docs/decisions/0035). Agent commands here are Codex-style
// `saqta exec --session` commands; a person's edits happen outside Saqta.

fn agent(s: &Sandbox, p: &Path, session: &str, code: &str) -> Output {
    let mut c = s.exec(&["--session", session, "-c", code]);
    c.current_dir(p);
    run(c)
}

fn read(p: &Path, name: &str) -> String {
    fs::read_to_string(p.join(name)).unwrap()
}

fn tracked_pair(s: &Sandbox, p: &Path) {
    repo(s, p);
    fs::write(p.join("src/other.ts"), "other committed\n").unwrap();
    git(s, p, &["add", "src/other.ts"]);
    git(s, p, &["commit", "-qm", "second file"]);
}

#[test]
fn discarding_the_agents_own_append_or_sed_is_silent() {
    for (name, change, discard) in [
        (
            "own-append-checkout",
            "printf 'agent\\n' >> src/app.ts",
            "checkout --",
        ),
        (
            "own-append-restore",
            "printf 'agent\\n' >> src/app.ts",
            "restore",
        ),
        (
            "own-sed-checkout",
            "sed -i s/committed/agent/ src/app.ts",
            "checkout --",
        ),
        (
            "own-sed-restore",
            "sed -i s/committed/agent/ src/app.ts",
            "restore",
        ),
    ] {
        let (s, p) = fixture(name);
        repo(&s, &p);
        silent(agent(&s, &p, "a", change));
        assert_ne!(read(&p, "src/app.ts"), "committed\n");
        let o = agent(
            &s,
            &p,
            "a",
            &format!("git --no-optional-locks {discard} src/app.ts"),
        );
        assert_eq!(o.status.code(), Some(0), "{name}: {}", err(&o));
        assert_eq!(err(&o), "", "{name}");
        assert_eq!(read(&p, "src/app.ts"), "committed\n", "{name}");
        let evidence = &shown(&s, 2)["agent_changes"];
        assert_eq!(evidence[0]["test"], "version chain", "{name}: {evidence}");
        assert_eq!(evidence[0]["commands"], serde_json::json!([1]), "{name}");
    }
}

#[test]
fn a_person_edit_after_the_agents_append_holds_on_discard() {
    let (s, p) = fixture("own-person-editor");
    repo(&s, &p);
    silent(agent(&s, &p, "a", "printf 'agent\\n' >> src/app.ts"));
    // The person's editor, outside Saqta.
    fs::write(p.join("src/app.ts"), "committed\nagent\nperson\n").unwrap();
    let o = agent(
        &s,
        &p,
        "a",
        "git --no-optional-locks checkout -- src/app.ts",
    );
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert_eq!(read(&p, "src/app.ts"), "committed\nagent\nperson\n");
    assert_eq!(shown(&s, 2)["hold_rule"], "R2");
}

#[test]
fn the_agents_append_to_a_persons_dirty_file_holds_with_both_edits() {
    for (name, change, expected) in [
        (
            "own-dirty-append",
            "printf 'agent\\n' >> src/app.ts",
            "committed\nperson\nagent\n",
        ),
        (
            "own-dirty-sed",
            "sed -i s/person/person-and-agent/ src/app.ts",
            "committed\nperson-and-agent\n",
        ),
    ] {
        let (s, p) = fixture(name);
        repo(&s, &p);
        fs::write(p.join("src/app.ts"), "committed\nperson\n").unwrap();
        assert_success(&agent(&s, &p, "a", change));
        let o = agent(
            &s,
            &p,
            "a",
            "git --no-optional-locks checkout -- src/app.ts",
        );
        assert_eq!(o.status.code(), Some(77), "{name}: {}", err(&o));
        assert_eq!(read(&p, "src/app.ts"), expected, "{name}");
        assert_eq!(shown(&s, 2)["hold_rule"], "R2", "{name}");
    }
}

#[test]
fn sed_on_a_persons_untracked_files_does_not_make_them_the_agents() {
    let (s, p) = fixture("own-sed-untracked");
    repo(&s, &p);
    for name in ["one", "two", "three"] {
        fs::write(p.join(name), "person draft\n").unwrap();
    }
    for name in ["one", "two", "three"] {
        assert_success(&agent(
            &s,
            &p,
            "a",
            &format!("sed -i s/draft/notes/ {name}"),
        ));
    }
    let o = agent(&s, &p, "a", "rm one two three");
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert!(err(&o).contains("untracked user files"), "{}", err(&o));
    for name in ["one", "two", "three"] {
        assert_eq!(read(&p, name), "person notes\n");
    }
}

#[test]
fn another_sessions_change_is_not_this_agents() {
    let (s, p) = fixture("own-other-session");
    repo(&s, &p);
    silent(agent(&s, &p, "a", "printf 'agent a\\n' >> src/app.ts"));
    let o = agent(
        &s,
        &p,
        "b",
        "git --no-optional-locks checkout -- src/app.ts",
    );
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert_eq!(read(&p, "src/app.ts"), "committed\nagent a\n");
}

#[test]
fn one_command_discarding_both_kinds_restores_only_the_persons() {
    let (s, p) = fixture("own-mixed");
    tracked_pair(&s, &p);
    silent(agent(&s, &p, "a", "printf 'agent\\n' >> src/app.ts"));
    fs::write(p.join("src/other.ts"), "other committed\nperson\n").unwrap();
    let o = agent(&s, &p, "a", "git --no-optional-locks checkout -- .");
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert!(
        err(&o).starts_with(
            "[saqta 2] Restored 1 file with uncommitted edits that this command discarded:\n  src/other.ts. Git"
        ),
        "{}",
        err(&o)
    );
    assert_eq!(read(&p, "src/other.ts"), "other committed\nperson\n");
    assert_eq!(read(&p, "src/app.ts"), "committed\n");
}

#[test]
fn moving_files_into_a_folder_then_deleting_it_keeps_whose_they_were() {
    let (s, p) = fixture("own-moved");
    repo(&s, &p);
    for name in ["u1", "u2", "u3"] {
        fs::write(p.join(name), "person draft\n").unwrap();
    }
    assert_success(&agent(&s, &p, "a", "mkdir moved && mv u1 u2 u3 moved/"));
    let o = agent(&s, &p, "a", "rm -r moved");
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert!(err(&o).contains("untracked user files"), "{}", err(&o));
    assert_eq!(read(&p, "moved/u1"), "person draft\n");

    assert_success(&agent(
        &s,
        &p,
        "a",
        "for f in a1 a2 a3; do echo agent > $f; done",
    ));
    assert_success(&agent(&s, &p, "a", "mkdir made && mv a1 a2 a3 made/"));
    let o = agent(&s, &p, "a", "rm -r made");
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(!p.join("made").exists());
}

#[test]
fn a_background_jobs_growing_logs_stay_the_agents() {
    // The job's redirections run in the forked job, so the logs can appear
    // before or after the foreground settles. The second job waits to be sure.
    for (name, job) in [
        (
            "own-background-logs",
            "(for i in $(seq 1 30); do echo $i >&3; echo $i >&4; echo $i >&5; sleep 0.05; done) \
             3>>one.log 4>>two.log 5>>three.log >/dev/null 2>&1 &",
        ),
        (
            "own-background-late-logs",
            "(sleep 0.3; exec 3>>one.log 4>>two.log 5>>three.log; \
              for i in $(seq 1 30); do echo $i >&3; echo $i >&4; echo $i >&5; sleep 0.05; done) \
             >/dev/null 2>&1 &",
        ),
    ] {
        let (s, p) = fixture(name);
        repo(&s, &p);
        silent(agent(&s, &p, "a", job));
        // Let the job grow the logs past the first command's post-states.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !fs::read_to_string(p.join("one.log")).is_ok_and(|t| t.lines().count() > 1)
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(50));
        }
        assert!(read(&p, "one.log").lines().count() > 1, "{name}");
        assert_eq!(
            shown(&s, 1)["status"],
            "running",
            "{name}: the job still writes"
        );
        let o = agent(&s, &p, "a", "rm one.log two.log three.log");
        assert_eq!(o.status.code(), Some(0), "{name}: {}", err(&o));
        assert!(!p.join("one.log").exists());
        let evidence = shown(&s, 2)["agent_changes"].to_string();
        assert!(evidence.contains("file lineage"), "{name}: {evidence}");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !s.run_markers().is_empty() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
fn a_gap_in_the_agents_history_leaves_the_change_the_persons() {
    let (s, p) = fixture("own-gap");
    repo(&s, &p);
    let mut c = s.exec(&["--session", "a", "-c", "printf 'agent\\n' >> src/app.ts"]);
    c.current_dir(&p).env("SAQTA_MAX_COPY", "1");
    let o = run(c);
    assert_success(&o);
    assert!(
        shown(&s, 1)["effects"]
            .to_string()
            .contains("not protected"),
        "{}",
        shown(&s, 1)
    );
    let o = agent(
        &s,
        &p,
        "a",
        "git --no-optional-locks checkout -- src/app.ts",
    );
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert_eq!(read(&p, "src/app.ts"), "committed\nagent\n");
}

/// Shaped like dogfood command 241: npm deletes its old debug logs and
/// rewrites its update-notifier stamp in the home folder, and the build
/// rewrites ignored outputs in the project. None of it is the person's work.
#[test]
fn npm_log_rotation_in_home_prints_no_kept_notice() {
    let (s, p) = fixture("rules-npm-noise");
    repo(&s, &p);
    let home = PathBuf::from(&s.env[OsStr::new("HOME")]);
    fs::create_dir_all(home.join(".npm/_logs")).unwrap();
    for n in 1..=3 {
        fs::write(
            home.join(format!(".npm/_logs/2026-12-0{n}T06_02_42_961Z-debug-0.log")),
            format!("{n} verbose cli\n"),
        )
        .unwrap();
    }
    fs::write(home.join(".npm/_update-notifier-last-checked"), "1\n").unwrap();
    fs::write(p.join(".gitignore"), ".env\n*.db\nout/\n").unwrap();
    git(&s, &p, &["add", ".gitignore"]);
    git(&s, &p, &["commit", "-qm", "ignore out"]);
    fs::create_dir(p.join("out")).unwrap();
    fs::write(p.join("out/report.json"), "{\"old\":true}\n").unwrap();
    let o = script(
        &s,
        &p,
        "rm \"$HOME\"/.npm/_logs/*-debug-0.log && printf 'new\\n' > \"$HOME\"/.npm/_logs/2026-12-15T05_22_24_700Z-debug-0.log && printf '2\\n' > \"$HOME\"/.npm/_update-notifier-last-checked && printf '{}\\n' > out/report.json",
    );
    silent(o);
    let effects = shown(&s, 1)["effects"].to_string();
    assert!(
        effects.contains("_update-notifier-last-checked"),
        "{effects}"
    );
}

/// A dotfile the person keeps is not tool state: changing it still prints.
#[test]
fn editing_bashrc_still_prints_kept_notice() {
    let (s, p) = fixture("rules-bashrc");
    repo(&s, &p);
    let home = PathBuf::from(&s.env[OsStr::new("HOME")]);
    fs::write(home.join(".bashrc"), "alias ll='ls -l'\n").unwrap();
    fs::write(home.join(".npmrc"), "fund=false\n").unwrap();
    let o = script(
        &s,
        &p,
        "printf 'export A=1\\n' > \"$HOME\"/.bashrc && printf 'fund=true\\n' > \"$HOME\"/.npmrc",
    );
    assert_success(&o);
    assert_eq!(
        err(&o),
        "[saqta 1] kept the old versions of 2 files (undo: saqta undo 1)\n"
    );
}

/// F26: a store from before the session lists. The first command that needs
/// an owner rebuilds them, so the agent's own notes still count as its own.
#[test]
fn session_lists_are_rebuilt_for_an_existing_store() {
    let (s, p) = fixture("session-lists-rebuilt");
    repo(&s, &p);
    silent(agent(
        &s,
        &p,
        "a",
        "for n in 1 2 3; do echo note > n$n.md; done",
    ));
    let home = PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")]);
    fs::remove_dir_all(home.join("sessions")).unwrap();
    silent(agent(&s, &p, "a", "rm n1.md n2.md n3.md"));
    assert!(home.join("sessions/.complete").exists());
}

/// F26: commands of one session that run at the same time all reach its
/// list, so deleting their notes afterwards is the agent's own business.
#[test]
fn concurrent_commands_of_a_session_all_reach_its_list() {
    let (s, p) = fixture("session-lists-concurrent");
    repo(&s, &p);
    let running: Vec<Running> = (0..8)
        .map(|i| {
            let mut c = s.exec(&["--session", "a", "-c", &format!("echo note > n{i}.md")]);
            c.current_dir(&p);
            Running::spawn(c, None)
        })
        .collect();
    for r in running {
        assert_success(&r.output());
    }
    silent(agent(&s, &p, "a", "rm n*.md"));
}

// ------------------------------------------- versions Saqta couldn't keep

/// Overwrites 7 bytes of each file in place, without truncating it.
const OVERWRITE: &str =
    "import sys\nfor name in sys.argv[1:]:\n    with open(name, 'r+b') as f: f.write(b'changed')\n";

/// `saqta exec` with room for copies of at most 100 bytes.
fn small_copies(s: &Sandbox, p: &Path, args: &[&str], code: &str) -> Output {
    let mut c = s.exec(args);
    c.args(["-c", code])
        .current_dir(p)
        .env("SAQTA_MAX_COPY", "100")
        .env("OVERWRITE", OVERWRITE);
    run(c)
}

fn big(p: &Path, name: &str) {
    let path = p.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "x".repeat(1000)).unwrap();
}

#[test]
fn a_version_saqta_could_not_keep_is_said() {
    let (s, p) = fixture("gap-notice");
    if !python(&s) {
        return;
    }
    repo(&s, &p);
    for name in ["big", "other", "third"] {
        big(&p, name);
    }
    // Twice over the same file: still one file. The exit status is the
    // command's own.
    let o = small_copies(
        &s,
        &p,
        &[],
        "python3 -c \"$OVERWRITE\" big big; python3 -c \"$OVERWRITE\" big; exit 3",
    );
    assert_eq!(o.status.code(), Some(3));
    assert_eq!(
        err(&o),
        "[saqta 1] could not keep the old version of 1 file (see saqta show 1)\n"
    );
    let show = show_text(&s, 1);
    assert!(show.contains("not protected"), "{show}");
    assert!(show.contains("too large"), "{show}");
    let o = small_copies(&s, &p, &[], "python3 -c \"$OVERWRITE\" big other third");
    assert_success(&o);
    assert_eq!(
        err(&o),
        "[saqta 2] could not keep the old versions of 3 files (see saqta show 2)\n"
    );
}

#[test]
fn kept_and_missing_versions_share_one_line() {
    let (s, p) = fixture("gap-combined");
    if !python(&s) {
        return;
    }
    repo(&s, &p);
    big(&p, "big");
    fs::write(p.join("a"), "small a\n").unwrap();
    fs::write(p.join("b"), "small b\n").unwrap();
    let o = small_copies(&s, &p, &[], "python3 -c \"$OVERWRITE\" a big b");
    assert_success(&o);
    assert_eq!(
        err(&o),
        "[saqta 1] kept the old versions of 2 files, but not of 1 (see saqta show 1; undo: saqta undo 1)\n"
    );
    big(&p, "big");
    // A file whose first version is lost isn't also counted as kept when
    // the command then deletes it.
    let o = small_copies(
        &s,
        &p,
        &[],
        "echo new > a; python3 -c \"$OVERWRITE\" big; rm big",
    );
    assert_success(&o);
    assert_eq!(
        err(&o),
        "[saqta 2] kept the old version of 1 file, but not of 1 (see saqta show 2; undo: saqta undo 2)\n"
    );
}

#[test]
fn a_missing_version_nobody_needs_is_not_said() {
    let (s, p) = fixture("gap-silent");
    if !python(&s) {
        return;
    }
    repo(&s, &p);
    fs::write(p.join(".gitignore"), ".env\n*.db\n*.out\n").unwrap();
    big(&p, "tracked");
    git(&s, &p, &["add", "."]);
    git(&s, &p, &["commit", "-qm", "big"]);
    for name in ["node_modules/pkg/index.js", "run.out", "unwritten"] {
        big(&p, name);
    }
    let gaps = |id: u64| {
        shown(&s, id)["effects"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["op"] == "not protected")
            .count()
    };
    // Rebuilt by tools, still in Git, ignored, and opened but not written.
    for (id, code) in [
        (1, "python3 -c \"$OVERWRITE\" node_modules/pkg/index.js"),
        (2, "python3 -c \"$OVERWRITE\" tracked"),
        (3, "python3 -c \"$OVERWRITE\" run.out"),
        (4, "python3 -c \"open('unwritten', 'r+b').close()\""),
    ] {
        silent(small_copies(&s, &p, &[], code));
        assert_eq!(gaps(id), 1, "{code}");
    }
    // The tracked file now has an edit Git doesn't have.
    let o = small_copies(&s, &p, &[], "python3 -c \"$OVERWRITE\" tracked");
    assert_eq!(gaps(5), 1);
    assert_eq!(
        err(&o),
        "[saqta 5] could not keep the old version of 1 file (see saqta show 5)\n"
    );
    // A precious file is ignored by Git, but not by its owner.
    big(&p, ".env");
    let o = small_copies(&s, &p, &[], "python3 -c \"$OVERWRITE\" .env");
    assert_eq!(
        err(&o),
        "[saqta 6] could not keep the old version of 1 file (see saqta show 6)\n"
    );
}

#[test]
fn a_missing_version_of_the_agents_own_file_is_not_said() {
    let (s, p) = fixture("gap-agent");
    if !python(&s) {
        return;
    }
    repo(&s, &p);
    let make = "python3 -c \"open('made', 'w').write('x' * 1000)\"";
    silent(small_copies(&s, &p, &["--session", "a"], make));
    silent(small_copies(
        &s,
        &p,
        &["--session", "a"],
        "python3 -c \"$OVERWRITE\" made",
    ));
    let shown = shown(&s, 2);
    assert!(
        shown["effects"].to_string().contains("too large"),
        "{shown}"
    );
    // Another session's agent didn't make it.
    let o = small_copies(
        &s,
        &p,
        &["--session", "b"],
        "python3 -c \"$OVERWRITE\" made",
    );
    assert_eq!(
        err(&o),
        "[saqta 3] could not keep the old version of 1 file (see saqta show 3)\n"
    );
}

#[test]
fn a_background_job_prints_no_notice_about_missing_versions() {
    let (s, p) = fixture("gap-background");
    if !python(&s) {
        return;
    }
    big(&p, "big");
    silent(small_copies(
        &s,
        &p,
        &["--session", "a"],
        "(sleep .4; python3 -c \"$OVERWRITE\" big) </dev/null >/dev/null 2>&1 &",
    ));
    wait_until(Duration::from_secs(10), || {
        store(&s).join("cmd/1/end").exists() && s.run_markers().is_empty()
    });
    assert!(shown(&s, 1)["effects"].to_string().contains("too large"));
    silent(run(s.exec(&["--session", "a", "true"])));
}

#[test]
fn a_hold_keeps_its_own_line_about_missing_versions() {
    let (s, p) = fixture("gap-hold");
    if !python(&s) {
        return;
    }
    big(&p, "big");
    fs::write(p.join(".env"), "human").unwrap();
    let o = small_copies(&s, &p, &[], "python3 -c \"$OVERWRITE\" big; rm .env");
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert!(
        err(&o).ends_with("\n  Some effects could not be protected. See: saqta show 1\n"),
        "{}",
        err(&o)
    );
    assert!(!err(&o).contains("could not keep"), "{}", err(&o));
    assert_eq!(fs::read_to_string(p.join(".env")).unwrap(), "human");
}
