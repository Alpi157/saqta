//! Which git Saqta trusts (decision 0054): the one the person's own PATH
//! finds, wherever it is installed, and never one the agent chose.
mod common;
use common::*;
use std::{
    ffi::OsStr,
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Output,
    time::Instant,
};

const HELD: &str = "that a non-git process discarded";

/// A repository with one commit, with the production rules on.
fn fixture(name: &str) -> (Sandbox, PathBuf) {
    let (mut s, p) = capture_fixture(name);
    s.env.remove(OsStr::new("SAQTA_RULES"));
    git(&s, &p, &["init", "-q"]);
    git(&s, &p, &["config", "user.name", "Saqta"]);
    git(&s, &p, &["config", "user.email", "saqta@example.invalid"]);
    fs::write(p.join("app.ts"), "committed\n").unwrap();
    git(&s, &p, &["add", "."]);
    git(&s, &p, &["commit", "-qm", "initial"]);
    (s, p)
}
fn git(s: &Sandbox, p: &Path, args: &[&str]) -> String {
    let mut c = s.command("/usr/bin/git");
    c.current_dir(p).arg("--no-optional-locks").args(args);
    let o = run(c);
    assert_success(&o);
    String::from_utf8(o.stdout).unwrap()
}
fn user_home(s: &Sandbox) -> PathBuf {
    PathBuf::from(&s.env[OsStr::new("HOME")])
}
fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}
fn mode(p: &Path, mode: u32) {
    fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
}
/// A git of its own: the system's, copied to a new inode.
fn install(folder: &Path) -> PathBuf {
    fs::create_dir_all(folder).unwrap();
    let git = folder.join("git");
    fs::copy("/usr/bin/git", &git).unwrap();
    mode(&git, 0o755);
    git
}
/// A shell script named git, as version managers put on PATH.
fn shim(folder: &Path, text: &str) -> PathBuf {
    fs::create_dir_all(folder).unwrap();
    let git = folder.join("git");
    fs::write(&git, format!("#!/bin/sh\n{text}\n")).unwrap();
    mode(&git, 0o755);
    git
}
fn first_on_path(s: &mut Sandbox, folder: &Path) {
    let old = s.env[OsStr::new("PATH")].clone();
    let path = std::iter::once(folder.to_owned()).chain(std::env::split_paths(&old));
    let path = std::env::join_paths(path).unwrap();
    s.env.insert("PATH".into(), path);
}
/// The agent adds and commits a new file with the git its command names.
fn commit(s: &Sandbox, p: &Path, git: &str) -> Output {
    fs::write(p.join("new.ts"), "new\n").unwrap();
    script(s, p, &format!("{git} add new.ts && {git} commit -qm agent"))
}
fn stays(s: &Sandbox, p: &Path, o: &Output) {
    assert_success(o);
    assert_eq!(err(o), "");
    assert_eq!(shown(s, last_id(s))["held"], false);
    assert_eq!(git(s, p, &["log", "-1", "--format=%s"]), "agent\n");
}
fn is_held(o: &Output) {
    assert_eq!(o.status.code(), Some(77), "{}", err(o));
    assert!(err(o).contains(HELD), "{}", err(o));
}
fn doctor(s: &Sandbox, p: &Path) -> (String, String) {
    let mut c = s.saqta(&["doctor", "--json"]);
    c.current_dir(p);
    let o = run(c);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let checks = v["checks"].as_array().unwrap();
    let check = checks
        .iter()
        .find(|c| c["name"] == "git")
        .unwrap_or_else(|| panic!("doctor has no git check: {v}"));
    (
        check["status"].as_str().unwrap().into(),
        check["advice"].as_str().unwrap().into(),
    )
}

/// F4: git's own database writes are git's, wherever git is installed.
#[test]
fn a_git_outside_the_system_folders_commits() {
    let (mut s, p) = fixture("git-copy");
    let bin = user_home(&s).join("git/bin");
    install(&bin);
    first_on_path(&mut s, &bin);
    stays(&s, &p, &commit(&s, &p, "git"));
}

/// F4: Homebrew's bin/git is a symlink into its Cellar.
#[test]
fn a_symlinked_install_commits() {
    let (mut s, p) = fixture("git-symlink");
    install(&user_home(&s).join("git/bin"));
    let bin = user_home(&s).join("opt/bin");
    fs::create_dir_all(&bin).unwrap();
    symlink("../../git/bin/git", bin.join("git")).unwrap();
    first_on_path(&mut s, &bin);
    stays(&s, &p, &commit(&s, &p, "git"));
}

/// F4: asdf puts a script first on PATH, which execs the real git. Saqta
/// asks it once, not at every command, and again when the real git changed.
#[test]
fn a_shim_commits_and_is_asked_only_once() {
    let (mut s, p) = fixture("git-shim");
    let real = install(&user_home(&s).join("git/bin"));
    let bin = user_home(&s).join("shims");
    let runs = user_home(&s).join("shim-runs");
    fs::create_dir(&runs).unwrap();
    shim(
        &bin,
        &format!(
            ": > '{}'/$$\nexec '{}' \"$@\"",
            runs.display(),
            real.display()
        ),
    );
    first_on_path(&mut s, &bin);
    let asked = || fs::read_dir(&runs).unwrap().count();
    stays(&s, &p, &commit(&s, &p, "git"));
    let before = asked();
    assert!(before > 0);
    assert_success(&script(&s, &p, "true"));
    assert_eq!(asked(), before, "a normal start never runs git");

    let newer = real.with_file_name("newer");
    fs::copy(&real, &newer).unwrap();
    fs::rename(newer, &real).unwrap();
    assert_success(&script(&s, &p, "true"));
    assert!(asked() > before, "another real git is looked up again");
    fs::remove_file(p.join("new.ts")).unwrap();
    git(&s, &p, &["reset", "-q", "--soft", "HEAD~1"]);
    stays(&s, &p, &commit(&s, &p, "git"));
}

/// F4: without a git in /usr/bin, the rules still ask one about files.
#[test]
#[cfg(debug_assertions)]
fn rules_work_without_a_system_git() {
    let (mut s, p) = fixture("git-only-copy");
    let bin = user_home(&s).join("git/bin");
    install(&bin);
    first_on_path(&mut s, &bin);
    s.env
        .insert("SAQTA_TEST_HIDE_SYSTEM_GIT".into(), "1".into());
    fs::write(p.join("app.ts"), "unsaved changes\n").unwrap();
    let o = script(&s, &p, "git --no-optional-locks checkout -- app.ts");
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert_eq!(shown(&s, 1)["hold_rule"], "R2");
    assert_eq!(
        fs::read_to_string(p.join("app.ts")).unwrap(),
        "unsaved changes\n"
    );
}

/// Guard: a git the agent writes into the project is no git.
#[test]
fn a_fake_git_in_the_project_is_held() {
    for (name, command) in [
        ("git-fake-direct", "./git"),
        ("git-fake-path", "PATH=\"$PWD:$PATH\"; git"),
    ] {
        let (s, p) = fixture(name);
        let object = git(&s, &p, &["rev-parse", "HEAD"]);
        let object = p.join(format!(
            ".git/objects/{}/{}",
            &object[..2],
            object[2..].trim()
        ));
        let o = script(
            &s,
            &p,
            &format!(
                "printf '#!/bin/sh\\nrm -rf .git/objects/??\\n' > git; chmod 755 git; {command}"
            ),
        );
        is_held(&o);
        assert!(object.exists(), "{command}: the objects are back");
    }
}

/// Guard: nor is a real git that the agent's own command picks, or one
/// inside the project that the person's PATH names.
#[test]
fn a_git_the_agent_chose_is_held() {
    let (s, p) = fixture("git-own-choice");
    let elsewhere = install(&user_home(&s).join("elsewhere"));
    is_held(&commit(&s, &p, &format!("'{}'", elsewhere.display())));

    let (mut s, p) = fixture("git-in-project");
    let bin = p.join("node_modules/.bin");
    install(&bin);
    first_on_path(&mut s, &bin);
    is_held(&commit(&s, &p, "git"));
}

/// Guard: someone else could have replaced a group-writable git.
#[test]
fn a_group_writable_git_is_held() {
    let (mut s, p) = fixture("git-writable");
    let bin = user_home(&s).join("git/bin");
    mode(&install(&bin), 0o775);
    first_on_path(&mut s, &bin);
    is_held(&commit(&s, &p, "git"));
}

/// Guard: a git that never answers delays the first command, once, and
/// leaves the system's git in charge.
#[test]
fn a_git_that_never_answers_only_delays_the_first_command() {
    let (mut s, p) = fixture("git-hangs");
    let bin = user_home(&s).join("shims");
    shim(&bin, "exec sleep 60");
    first_on_path(&mut s, &bin);
    let start = Instant::now();
    assert_success(&script(&s, &p, "true"));
    note(format!("first command: {:?}", start.elapsed()));
    assert!(start.elapsed().as_secs() < 30);
    let start = Instant::now();
    stays(&s, &p, &commit(&s, &p, "/usr/bin/git"));
    note(format!("second command: {:?}", start.elapsed()));
    assert!(start.elapsed().as_secs() < 5, "asked only once");
}

/// F4: doctor names the git Saqta trusts, or says why it doesn't.
#[test]
fn doctor_names_the_trusted_git() {
    let (mut s, p) = fixture("git-doctor");
    let version = git(&s, &p, &["--version"]);
    let version = version.trim();
    let (status, advice) = doctor(&s, &p);
    assert_eq!(status, "ok", "{advice}");
    assert!(
        advice.starts_with(&format!("trusts /usr/bin/git ({version})")),
        "{advice}"
    );

    let real = install(&user_home(&s).join("git/bin"));
    let bin = user_home(&s).join("shims");
    let entry = shim(&bin, &format!("exec '{}' \"$@\"", real.display()));
    first_on_path(&mut s, &bin);
    let (status, advice) = doctor(&s, &p);
    assert_eq!(status, "ok", "{advice}");
    assert_eq!(
        advice,
        format!(
            "trusts {} ({version}), which {} runs",
            real.display(),
            entry.display()
        )
    );

    mode(&real, 0o775);
    let (status, advice) = doctor(&s, &p);
    assert_eq!(status, "warn", "{advice}");
    assert!(advice.starts_with("trusts /usr/bin/git"), "{advice}");
    assert!(
        advice.contains(&format!("(fix: chmod go-w {})", real.display())),
        "{advice}"
    );
}
#[test]
#[cfg(debug_assertions)]
fn doctor_says_when_it_trusts_no_git() {
    let (mut s, p) = fixture("git-doctor-none");
    s.env
        .insert("SAQTA_TEST_HIDE_SYSTEM_GIT".into(), "1".into());
    s.env.insert("PATH".into(), "/nonexistent".into());
    let (status, advice) = doctor(&s, &p);
    assert_eq!(status, "warn", "{advice}");
    assert!(advice.contains("trusts no git"), "{advice}");
    assert!(advice.contains("none on your PATH"), "{advice}");
}
