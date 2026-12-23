//! A project's `.saqta.toml` can make the rules stricter, never looser, and
//! never changes what the project is (decision 0060).
mod common;
use common::*;
use std::{
    ffi::OsStr,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Output,
    thread,
    time::{Duration, Instant},
};

const FILE: &str = ".saqta.toml";

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}
fn git(s: &Sandbox, p: &Path, args: &[&str]) {
    let mut c = s.command("/usr/bin/git");
    c.current_dir(p).arg("--no-optional-locks").args(args);
    assert_success(&run(c));
}
fn repository(s: &Sandbox, p: &Path) {
    fs::create_dir_all(p).unwrap();
    git(s, p, &["init", "-q"]);
    git(s, p, &["config", "user.name", "Saqta"]);
    git(s, p, &["config", "user.email", "saqta@example.invalid"]);
    write(p, "src/m.rs", "committed\n");
    commit(s, p);
}
fn commit(s: &Sandbox, p: &Path) {
    git(s, p, &["add", "."]);
    git(s, p, &["commit", "-qm", "all"]);
}
fn write(p: &Path, name: &str, text: &str) {
    let file = p.join(name);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}
fn read(p: &Path, name: &str) -> String {
    fs::read_to_string(p.join(name)).unwrap_or_else(|e| format!("{name}: {e}"))
}
fn home(s: &Sandbox) -> PathBuf {
    PathBuf::from(&s.env[OsStr::new("HOME")])
}
/// The person's own settings.
fn own(s: &Sandbox, text: &str) {
    write(&home(s), ".config/saqta/config.toml", text);
}
/// The production rules, and no repository.
fn plain(name: &str) -> (Sandbox, PathBuf) {
    let (mut s, p) = capture_fixture(name);
    s.env.remove(OsStr::new("SAQTA_RULES"));
    (s, p)
}
fn fixture(name: &str) -> (Sandbox, PathBuf) {
    let (s, p) = plain(name);
    repository(&s, &p);
    (s, p)
}
/// The log, newest command first.
fn log(s: &Sandbox) -> Vec<serde_json::Value> {
    let o = run(s.saqta(&["log", "--json"]));
    assert_success(&o);
    serde_json::from_slice(&o.stdout).unwrap()
}
/// A process that a command left running is recorded as a command of its
/// own, on top of the one that left it.
fn left_running(entry: &serde_json::Value) -> bool {
    let command = entry["command"].as_str().unwrap();
    command.starts_with("background of command ")
}
/// The command that the test ran last. The newest id in the log can be the
/// record of a process that it left running.
#[track_caller]
fn ran(s: &Sandbox) -> u64 {
    let log = log(s);
    let own = log.iter().find(|entry| !left_running(entry));
    own.unwrap()["id"].as_u64().unwrap()
}
/// The command that Saqta's message names.
#[track_caller]
fn named(o: &Output) -> u64 {
    let id = |line: &str| {
        line.strip_prefix("[saqta ")?
            .split_once(']')?
            .0
            .parse()
            .ok()
    };
    let named = err(o).lines().find_map(id);
    named.unwrap_or_else(|| panic!("no message names a command: {}", err(o)))
}
#[track_caller]
fn held(s: &Sandbox, o: &Output, rule: &str) {
    assert_eq!(o.status.code(), Some(77), "{}", err(o));
    assert_eq!(named(o), ran(s), "{}", err(o));
    assert_eq!(shown(s, named(o))["hold_rule"], rule, "{}", err(o));
    assert!(err(o).lines().count() <= 5, "{}", err(o));
}
#[track_caller]
fn passes(s: &Sandbox, o: &Output) {
    assert_success(o);
    assert_eq!(shown(s, ran(s))["held"], false, "{}", err(o));
}
/// A repository with a git of its own in `node_modules/.bin`, first on the
/// path, and a narrower project in `sub` that would leave it outside.
fn own_git(name: &str) -> (Sandbox, PathBuf) {
    let (mut s, p) = fixture(name);
    let bin = p.join("node_modules/.bin");
    fs::create_dir_all(&bin).unwrap();
    fs::copy("/usr/bin/git", bin.join("git")).unwrap();
    fs::set_permissions(bin.join("git"), fs::Permissions::from_mode(0o755)).unwrap();
    let old = s.env[OsStr::new("PATH")].clone();
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&old)));
    s.env.insert("PATH".into(), path.unwrap());
    write(&p, "sub/.saqta.toml", "");
    write(&p, "sub/new.ts", "new\n");
    (s, p)
}

#[test]
fn an_agent_cannot_raise_a_limit_for_its_next_command() {
    let (s, p) = fixture("settings-raise");
    for name in ["n1", "n2", "n3"] {
        write(&p, name, "mine\n");
    }
    passes(
        &s,
        &script(&s, &p, "echo 'max_untracked = 1000' > .saqta.toml"),
    );
    held(&s, &script(&s, &p, "rm n1 n2 n3"), "R3");
    assert_eq!(read(&p, "n3"), "mine\n");
}

#[test]
fn a_committed_exclude_does_not_open_precious_files() {
    let (s, p) = plain("settings-exclude");
    write(&p, FILE, "precious_exclude = [\"*\"]\n");
    write(&p, ".gitignore", ".env\n");
    repository(&s, &p);
    write(&p, ".env", "secret\n");
    held(&s, &script(&s, &p, "rm .env"), "R4");
    assert_eq!(read(&p, ".env"), "secret\n");
}

#[test]
fn a_nearer_file_does_not_hide_the_one_above() {
    let (s, p) = fixture("settings-nearer");
    write(&p, ".gitignore", "*.csv\n");
    write(&p, FILE, "precious = [\"*.csv\"]\n");
    write(&p, "sub/a.csv", "data\n");
    write(&p, "sub/.saqta.toml", "max_files = 100\n");
    held(&s, &script(&s, &p.join("sub"), "rm a.csv"), "R4");
    assert_eq!(read(&p, "sub/a.csv"), "data\n");
}

/// The strictest value wins, wherever it is.
#[test]
fn the_strictest_limit_of_all_the_files_applies() {
    for (name, root, sub) in [("root", 0, 1), ("sub", 1, 0)] {
        let (s, p) = fixture(&format!("settings-strictest-{name}"));
        write(&p, FILE, &format!("max_untracked = {root}\n"));
        write(&p, "sub/.saqta.toml", &format!("max_untracked = {sub}\n"));
        write(&p, "sub/mine", "mine\n");
        held(&s, &script(&s, &p.join("sub"), "rm mine"), "R3");
        assert_eq!(read(&p, "sub/mine"), "mine\n");
    }
}

#[test]
fn a_settings_file_does_not_widen_the_project() {
    let (s, _) = plain("settings-wider");
    let docs = home(&s).join("Documents");
    write(&docs, "b/x.txt", "mine\n");
    write(&docs, FILE, "");
    fs::create_dir(docs.join("a")).unwrap();
    held(
        &s,
        &script(&s, &docs.join("a"), "echo agent > ../b/x.txt"),
        "R6",
    );
    assert_eq!(read(&docs, "b/x.txt"), "mine\n");
}

/// The repository is in a folder named dist. A project of its own in `sub`
/// would put the rest of the repository in a folder that tools rebuild.
#[test]
fn a_settings_file_does_not_narrow_the_project() {
    let (s, _) = plain("settings-narrower");
    let p = home(&s).join("dist/repo");
    repository(&s, &p);
    write(&p, "src/m.rs", "my edit\n");
    write(&p, "sub/.saqta.toml", "");
    let o = script(&s, &p.join("sub"), "git checkout -- ../src/m.rs");
    held(&s, &o, "R2");
    assert_eq!(read(&p, "src/m.rs"), "my edit\n");
}

/// A git inside the project is not trusted, though a narrower project in
/// `sub` would leave it outside.
#[test]
fn a_settings_file_does_not_let_the_projects_own_git_through() {
    let (s, p) = own_git("settings-git");
    let o = script(&s, &p.join("sub"), "git add new.ts && git commit -qm agent");
    held(&s, &o, "R5");
}

/// The same, with a process that is still running when the command ends,
/// as the maintenance of a newer git is. Its record is then the newest in
/// the log, and the hold is the one of the command itself.
#[test]
fn a_process_left_running_does_not_hide_the_hold_of_its_command() {
    let (mut s, p) = own_git("settings-git-left-running");
    let stop = home(&s).join("stop");
    s.env.insert("STOP".into(), stop.clone().into());
    // It waits for the test, and ends by itself after ten seconds.
    let waits =
        "(n=0; while [ ! -e \"$STOP\" ] && [ $n -lt 100 ]; do sleep 0.1; n=$((n + 1)); done)";
    let o = script(
        &s,
        &p.join("sub"),
        &format!("{waits} </dev/null >/dev/null 2>&1 & git add new.ts && git commit -qm agent"),
    );
    let top = |s: &Sandbox| log(s).swap_remove(0);
    assert!(left_running(&top(&s)), "{}", top(&s));
    assert_eq!(top(&s)["status"], "running", "{}", top(&s));
    // The process ends now, so the test leaves nothing running.
    fs::write(&stop, "").unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while top(&s)["status"] == "running" && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert_ne!(top(&s)["status"], "running", "{}", top(&s));
    held(&s, &o, "R5");
}

#[test]
fn only_the_stricter_setting_of_a_file_applies() {
    let (s, p) = plain("settings-both");
    write(&p, FILE, "max_files = 1000\nmax_untracked = 0\n");
    write(&p, ".gitignore", "logs/\n");
    repository(&s, &p);
    write(&p, "mine", "mine\n");
    for i in 0..201 {
        write(&p, &format!("logs/{i}"), "log\n");
    }
    held(&s, &script(&s, &p, "rm mine"), "R3");
    held(&s, &script(&s, &p, "rm -r logs"), "R1");
    assert_eq!(fs::read_dir(p.join("logs")).unwrap().count(), 201);
}

/// The person's own value is the one to go below, not the default.
#[test]
fn a_project_cannot_go_above_the_persons_stricter_value() {
    let (s, p) = fixture("settings-own-stricter");
    own(&s, "max_untracked = 0\n");
    write(&p, FILE, "max_untracked = 1\n");
    write(&p, "mine", "mine\n");
    held(&s, &script(&s, &p, "rm mine"), "R3");
}

#[test]
fn a_slash_pattern_starts_at_the_folder_of_its_file() {
    let (s, p) = fixture("settings-slash");
    write(&p, FILE, "precious = [\"secrets/*.json\"]\n");
    write(&p, "sub/.saqta.toml", "precious = [\"keys/*.txt\"]\n");
    for name in [
        "secrets/a.json",
        "sub/keys/a.txt",
        "keys/a.txt",
        "sub/secrets/a.json",
    ] {
        write(&p, name, "mine\n");
    }
    let sub = p.join("sub");
    held(&s, &script(&s, &sub, "rm ../secrets/a.json"), "R4");
    held(&s, &script(&s, &sub, "rm keys/a.txt"), "R4");
    // The same names seen from the other file's folder.
    passes(&s, &script(&s, &sub, "rm ../keys/a.txt"));
    passes(&s, &script(&s, &sub, "rm secrets/a.json"));
}

#[test]
fn a_broken_file_does_not_take_the_others_along() {
    for (name, root, sub) in [
        ("root", "max_untracked = \"0\"\n", "max_untracked = 0\n"),
        ("sub", "max_untracked = 0\n", "max_untracked = \"0\"\n"),
    ] {
        let (s, p) = fixture(&format!("settings-broken-{name}"));
        write(&p, FILE, root);
        write(&p, "sub/.saqta.toml", sub);
        write(&p, "sub/mine", "mine\n");
        held(&s, &script(&s, &p.join("sub"), "rm mine"), "R3");
    }
}

/// Outside a repository the search goes up to the home folder.
#[test]
fn every_file_up_to_the_home_folder_applies_outside_a_repository() {
    let (s, _) = plain("settings-no-repository");
    let work = home(&s).join("work");
    write(&home(&s), FILE, "precious = [\"*.one\"]\n");
    write(&work, FILE, "precious = [\"b/*.two\"]\n");
    write(&work, "a/.saqta.toml", "precious = [\"*.three\"]\n");
    let a = work.join("a");
    for (name, path) in [
        ("x.one", "x.one"),
        ("x.two", "../b/x.two"),
        ("x.three", "x.three"),
    ] {
        write(&a, path, "mine\n");
        held(&s, &script(&s, &a, &format!("rm {path}")), "R4");
        assert_eq!(read(&a, path), "mine\n", "{name}");
    }
}

/// Guard: a stricter project value works, on its own and against the
/// person's looser one.
#[test]
fn guard_a_stricter_project_value_applies() {
    let (s, p) = fixture("settings-stricter");
    write(&p, FILE, "max_untracked = 0\n");
    write(&p, "mine", "mine\n");
    held(&s, &script(&s, &p, "rm mine"), "R3");
    own(&s, "max_untracked = 50\n");
    held(&s, &script(&s, &p, "rm mine"), "R3");
}

/// Guard: the person's own file has full power.
#[test]
fn guard_the_persons_own_file_can_loosen_the_rules() {
    let (s, p) = fixture("settings-own-looser");
    own(
        &s,
        "max_untracked = 50\nprecious_exclude = [\"demo.pem\"]\n",
    );
    for name in ["n1", "n2", "n3", "demo.pem"] {
        write(&p, name, "mine\n");
    }
    passes(&s, &script(&s, &p, "rm n1 n2 n3 demo.pem"));
}

/// Guard: what a project calls precious stays precious.
#[test]
fn guard_a_projects_precious_file_wins_over_the_persons_exclude() {
    let (s, p) = fixture("settings-precious-wins");
    own(&s, "precious_exclude = [\"*.data\"]\n");
    write(&p, FILE, "precious = [\"*.data\"]\n");
    write(&p, "a.data", "mine\n");
    held(&s, &script(&s, &p, "rm a.data"), "R4");
}

/// Guard: outside the project, a slash pattern matches from the home folder.
#[test]
fn guard_a_slash_pattern_outside_the_project_starts_at_home() {
    let (s, p) = fixture("settings-slash-outside");
    write(&p, FILE, "precious = [\"vault/*.txt\"]\n");
    write(&home(&s), "vault/a.txt", "mine\n");
    held(&s, &script(&s, &p, "rm ../vault/a.txt"), "R4");
}
