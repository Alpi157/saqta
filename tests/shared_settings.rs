//! Git may update a project's shared agent settings (decision 0059). R0 still
//! refuses everyone else, and git too wherever Saqta's own setup is.
mod common;
use common::*;
use std::{
    ffi::OsStr,
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Output,
};

const SETTINGS: &str = ".claude/settings.json";
const LOCAL: &str = ".claude/settings.local.json";
const OLD: &str = "{\"model\": \"old\"}\n";
const NEW: &str = "{\"model\": \"new\"}\n";
const MINE: &str = "{\"model\": \"mine\"}\n";

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}
/// Git as the person runs it, in their own terminal.
fn git(s: &Sandbox, p: &Path, args: &[&str]) -> String {
    let mut c = s.command("/usr/bin/git");
    c.current_dir(p).args(args);
    let o = run(c);
    assert_success(&o);
    String::from_utf8(o.stdout).unwrap()
}
fn repository(s: &Sandbox, p: &Path) {
    git(s, p, &["init", "-q", "-b", "main"]);
    for (key, value) in [
        ("user.name", "Saqta"),
        ("user.email", "saqta@example.invalid"),
        ("advice.detachedHead", "false"),
    ] {
        git(s, p, &["config", key, value]);
    }
    commit(s, p, "f", "one\n", "base");
}
fn write(p: &Path, name: &str, text: &str) {
    let file = p.join(name);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}
fn read(p: &Path, name: &str) -> String {
    fs::read_to_string(p.join(name)).unwrap_or_else(|e| format!("{name}: {e}"))
}
fn commit(s: &Sandbox, p: &Path, name: &str, text: &str, message: &str) {
    write(p, name, text);
    git(s, p, &["add", "-f", name]);
    git(s, p, &["commit", "-qm", message]);
}
fn init(s: &Sandbox, p: &Path, agent: &str) {
    let mut c = s.saqta(&["init", agent]);
    c.current_dir(p);
    assert_success(&run(c));
}
/// A repository, with the production rules on.
fn plain(name: &str) -> (Sandbox, PathBuf) {
    let (mut s, p) = capture_fixture(name);
    s.env.remove(OsStr::new("SAQTA_RULES"));
    s.env.insert("GIT_EDITOR".into(), "true".into());
    repository(&s, &p);
    (s, p)
}
/// main has the settings file, the branch other changes it and f, and the
/// project is set up for Claude Code.
fn shared(name: &str) -> (Sandbox, PathBuf) {
    let (s, p) = plain(name);
    commit(&s, &p, SETTINGS, OLD, "settings");
    git(&s, &p, &["switch", "-qc", "other"]);
    commit(&s, &p, "f", "two\n", "f");
    commit(&s, &p, SETTINGS, NEW, "new settings");
    git(&s, &p, &["switch", "-q", "main"]);
    init(&s, &p, "--claude");
    (s, p)
}
/// The command worked, git sees nothing left over, and R0 refused nothing.
fn clean(s: &Sandbox, p: &Path, o: &Output) {
    assert_success(o);
    assert!(!err(o).contains("[saqta"), "{}", err(o));
    assert_eq!(git(s, p, &["status", "--short"]), "", "{}", err(o));
    assert_eq!(blocked(s), 0);
    assert!(read(p, LOCAL).contains("CLAUDE_CODE_SHELL_PREFIX"));
}
/// How many changes of the last command R0 refused.
fn blocked(s: &Sandbox) -> usize {
    let shown = shown(s, last_id(s));
    let effects = shown["effects"].as_array().unwrap();
    effects.iter().filter(|e| e["op"] == "blocked").count()
}
/// R0 refused the command's change, and `name` still holds `text`.
fn refused(s: &Sandbox, p: &Path, script_text: &str, name: &str, text: &str) -> Output {
    let o = script(s, p, script_text);
    assert_eq!(read(p, name), text, "{script_text}: {}", err(&o));
    assert_ne!(blocked(s), 0, "{script_text}: {}", err(&o));
    o
}

#[test]
fn pull_updates_the_shared_settings() {
    let (s, p) = shared("shared-pull");
    let up = p.with_file_name("up");
    git(&s, &p, &["clone", "-q", ".", up.to_str().unwrap()]);
    git(&s, &up, &["merge", "-q", "origin/other"]);
    git(&s, &p, &["remote", "add", "origin", up.to_str().unwrap()]);
    let o = script(&s, &p, "git pull -q --ff-only origin main");
    clean(&s, &p, &o);
    assert_eq!(
        (read(&p, SETTINGS), read(&p, "f")),
        (NEW.into(), "two\n".into())
    );
}

#[test]
fn merges_update_the_shared_settings() {
    for own_work in [false, true] {
        let (s, p) = shared("shared-merge");
        if own_work {
            commit(&s, &p, "g", "main\n", "work on main");
        }
        let o = script(&s, &p, "git merge -q --no-edit other");
        clean(&s, &p, &o);
        assert_eq!(
            (read(&p, SETTINGS), read(&p, "f")),
            (NEW.into(), "two\n".into())
        );
    }
}

#[test]
fn a_hard_reset_updates_the_shared_settings() {
    let (s, p) = shared("shared-reset");
    let o = script(&s, &p, "git reset -q --hard other");
    clean(&s, &p, &o);
    assert_eq!(
        (read(&p, SETTINGS), read(&p, "f")),
        (NEW.into(), "two\n".into())
    );
}

#[test]
fn checkouts_and_switches_update_the_shared_settings() {
    let (s, p) = shared("shared-checkout");
    let o = script(&s, &p, "git checkout -q other");
    clean(&s, &p, &o);
    assert_eq!(read(&p, SETTINGS), NEW);

    let (s, p) = plain("shared-checkout-adds");
    git(&s, &p, &["branch", "without"]);
    commit(&s, &p, SETTINGS, OLD, "settings");
    git(&s, &p, &["switch", "-q", "without"]);
    init(&s, &p, "--claude");
    let o = script(&s, &p, "git checkout -q main");
    clean(&s, &p, &o);
    assert_eq!(read(&p, SETTINGS), OLD);
    let o = script(&s, &p, "git switch -q without");
    clean(&s, &p, &o);
    assert!(!p.join(SETTINGS).exists());
}

#[test]
fn stash_takes_a_persons_edit_of_the_shared_settings() {
    let (s, p) = shared("shared-stash");
    write(&p, SETTINGS, MINE);
    let o = script(&s, &p, "git stash -q");
    clean(&s, &p, &o);
    assert_eq!(read(&p, SETTINGS), OLD);
    assert_eq!(
        git(&s, &p, &["show", "stash@{0}:.claude/settings.json"]),
        MINE
    );
}

#[test]
fn a_rebase_and_two_switches_in_one_command_work() {
    let (s, p) = plain("shared-rebase");
    git(&s, &p, &["branch", "without"]);
    git(&s, &p, &["switch", "-qc", "topic"]);
    commit(&s, &p, SETTINGS, OLD, "add settings");
    commit(&s, &p, SETTINGS, NEW, "change settings");
    git(&s, &p, &["switch", "-q", "main"]);
    commit(&s, &p, "g", "main\n", "work on main");
    git(&s, &p, &["switch", "-q", "topic"]);
    init(&s, &p, "--claude");
    let o = script(
        &s,
        &p,
        "git rebase -q main && git switch -q without && test ! -e .claude/settings.json && git switch -q topic",
    );
    clean(&s, &p, &o);
    assert_eq!(read(&p, SETTINGS), NEW);
    assert_eq!(
        git(&s, &p, &["log", "-3", "--format=%s"]),
        "change settings\nadd settings\nwork on main\n"
    );
}

#[test]
fn a_conflict_in_the_shared_settings_can_be_aborted_or_resolved_by_git() {
    let (s, p) = shared("shared-conflict");
    commit(&s, &p, SETTINGS, MINE, "main settings");
    let o = script(&s, &p, "git merge -q --no-edit other; git merge --abort");
    clean(&s, &p, &o);
    assert_eq!(
        (read(&p, SETTINGS), read(&p, "f")),
        (MINE.into(), "one\n".into())
    );

    let o = script(
        &s,
        &p,
        "git merge -q --no-edit other; git checkout -q --theirs .claude/settings.json && git add .claude/settings.json && git commit -qm merged",
    );
    clean(&s, &p, &o);
    assert_eq!(
        (read(&p, SETTINGS), read(&p, "f")),
        (NEW.into(), "two\n".into())
    );
}

#[test]
fn a_branch_brings_and_takes_a_missing_settings_folder() {
    let (s, p) = plain("shared-codex-folder");
    git(&s, &p, &["switch", "-qc", "codex"]);
    commit(&s, &p, ".codex/config.toml", "a = 1\n", "codex");
    commit(&s, &p, ".codex/hooks.json", "{}\n", "hooks");
    git(&s, &p, &["switch", "-q", "main"]);
    assert!(!p.join(".codex").exists());
    init(&s, &p, "--claude");
    let o = script(&s, &p, "git checkout -q codex");
    clean(&s, &p, &o);
    assert_eq!(read(&p, ".codex/config.toml"), "a = 1\n");
    assert!(p.join(".codex").symlink_metadata().unwrap().is_dir());
    let o = script(&s, &p, "git checkout -q main");
    clean(&s, &p, &o);
    assert!(!p.join(".codex").exists());

    let (s, p) = plain("shared-claude-folder");
    git(&s, &p, &["switch", "-qc", "claude"]);
    commit(&s, &p, SETTINGS, NEW, "claude");
    git(&s, &p, &["switch", "-q", "main"]);
    init(&s, &p, "--claude");
    fs::remove_dir_all(p.join(".claude")).unwrap();
    let o = script(&s, &p, "git checkout -q claude");
    assert_success(&o);
    assert_eq!(blocked(&s), 0, "{}", err(&o));
    assert_eq!(git(&s, &p, &["status", "--short"]), "");
    assert_eq!(read(&p, SETTINGS), NEW);
}

#[test]
fn undo_puts_the_old_shared_settings_back() {
    let (s, p) = shared("shared-undo");
    assert_success(&script(&s, &p, "git merge -q --no-edit other"));
    assert_eq!(read(&p, SETTINGS), NEW);
    assert_success(&undo(&s, last_id(&s)));
    assert_eq!(
        (read(&p, SETTINGS), read(&p, "f")),
        (OLD.into(), "one\n".into())
    );
    assert_eq!(git(&s, &p, &["status", "--short"]), "");
}

#[test]
fn discarding_a_persons_edit_of_the_shared_settings_is_held() {
    let (s, p) = shared("shared-held");
    write(&p, SETTINGS, MINE);
    let o = script(&s, &p, "git checkout -- .claude/settings.json");
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    assert!(err(&o).contains("uncommitted edits"), "{}", err(&o));
    assert!(err(&o).lines().count() <= 5, "{}", err(&o));
    assert_eq!(read(&p, SETTINGS), MINE);
}

/// The index that counts is the one at the time of the call, and a file git
/// made in this command stays git's.
#[test]
fn the_index_now_and_gits_own_files_decide() {
    let (s, p) = plain("shared-index-now");
    init(&s, &p, "--claude");
    write(&p, SETTINGS, MINE);
    let o = script(&s, &p, "git add .claude/settings.json && git stash -q");
    clean(&s, &p, &o);
    assert!(!p.join(SETTINGS).exists());

    let (s, p) = shared("shared-git-made");
    git(&s, &p, &["rm", "-q", SETTINGS]);
    git(&s, &p, &["commit", "-qm", "no settings"]);
    let o = script(
        &s,
        &p,
        "git checkout -q other -- .claude/settings.json && git rm -q --cached .claude/settings.json && git clean -fdq",
    );
    clean(&s, &p, &o);
    assert!(!p.join(SETTINGS).exists());
}

/// R0 also covers commands without the rules, so they need the same trust.
#[test]
#[cfg(debug_assertions)]
fn a_trusted_git_from_elsewhere_updates_them_without_the_rules_too() {
    let (mut s, p) = shared("shared-other-git");
    let folder = s.dir.join("brew/bin");
    fs::create_dir_all(&folder).unwrap();
    let mut cp = s.command("cp");
    cp.arg("/usr/bin/git").arg(folder.join("git"));
    assert_success(&run(cp));
    let old = s.env[OsStr::new("PATH")].clone();
    let path = std::iter::once(folder).chain(std::env::split_paths(&old));
    s.env
        .insert("PATH".into(), std::env::join_paths(path).unwrap());
    s.env
        .insert("SAQTA_TEST_HIDE_SYSTEM_GIT".into(), "1".into());
    s.env.insert("SAQTA_RULES".into(), "off".into());
    let o = script(&s, &p, "git merge -q --no-edit other");
    clean(&s, &p, &o);
    assert_eq!(read(&p, SETTINGS), NEW);
}

// Guards: what R0 refused before, it still refuses.

#[test]
fn guard_other_programs_still_cant_change_the_shared_settings() {
    let (s, p) = shared("shared-guard-shell");
    refused(&s, &p, "echo x > .claude/settings.json", SETTINGS, OLD);
    refused(&s, &p, "rm -f .claude/settings.json", SETTINGS, OLD);

    // A program named git that Saqta doesn't trust: it is in the project.
    let mut cp = s.command("cp");
    cp.args(["/usr/bin/git", "git"]).current_dir(&p);
    assert_success(&run(cp));
    refused(&s, &p, "./git checkout -q other", SETTINGS, OLD);
}

#[test]
fn guard_a_git_hook_still_cant_change_the_shared_settings() {
    let (s, p) = shared("shared-guard-hook");
    let hook = p.join(".git/hooks/post-checkout");
    fs::write(&hook, "#!/bin/sh\necho hook > .claude/settings.json\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    git(&s, &p, &["branch", "same"]);
    refused(&s, &p, "git checkout -q same", SETTINGS, OLD);
}

#[test]
fn guard_git_keeps_a_persons_untracked_settings() {
    let (s, p) = plain("shared-guard-untracked");
    init(&s, &p, "--claude");
    write(&p, SETTINGS, MINE);
    for command in ["git clean -fd", "git stash -u"] {
        let o = refused(&s, &p, command, SETTINGS, MINE);
        assert_eq!(o.status.code(), Some(1), "{}", err(&o));
        assert!(
            err(&o).contains("failed to remove .claude/settings.json: Operation not permitted"),
            "{}",
            err(&o)
        );
    }
    let o = refused(&s, &p, "git clean -fdx", SETTINGS, MINE);
    assert_eq!(o.status.code(), Some(1));
    assert!(read(&p, LOCAL).contains("CLAUDE_CODE_SHELL_PREFIX"));

    // Tracked when the command began, but not when git deletes it.
    git(&s, &p, &["add", SETTINGS]);
    git(&s, &p, &["commit", "-qm", "settings"]);
    let command = "git rm -q --cached .claude/settings.json && git clean -fd";
    refused(&s, &p, command, SETTINGS, MINE);
}

#[test]
fn guard_git_still_cant_move_the_settings_folder() {
    let (s, p) = shared("shared-guard-move");
    refused(&s, &p, "git mv .claude cfg", SETTINGS, OLD);
    assert!(!p.join("cfg").exists());
}

#[test]
fn guard_git_still_cant_change_saqtas_own_setup() {
    let (s, p) = plain("shared-guard-local");
    commit(&s, &p, LOCAL, "{}\n", "local settings");
    git(&s, &p, &["switch", "-qc", "other"]);
    commit(&s, &p, LOCAL, "{\"env\": {}}\n", "other local settings");
    git(&s, &p, &["switch", "-q", "main"]);
    init(&s, &p, "--claude");
    let setup = read(&p, LOCAL);
    refused(&s, &p, "git checkout -qf other", LOCAL, &setup);

    let (s, p) = plain("shared-guard-codex");
    commit(&s, &p, ".codex/config.toml", "a = 1\n", "codex");
    git(&s, &p, &["switch", "-qc", "other"]);
    commit(&s, &p, ".codex/config.toml", "a = 2\n", "other codex");
    git(&s, &p, &["switch", "-q", "main"]);
    init(&s, &p, "--claude");
    init(&s, &p, "--codex");
    let setup = read(&p, ".codex/config.toml");
    refused(
        &s,
        &p,
        "git checkout -qf other",
        ".codex/config.toml",
        &setup,
    );
}

#[test]
fn guard_git_still_cant_write_saqtas_setup_through_a_link() {
    let (s, p) = plain("shared-guard-link");
    fs::create_dir(p.join(".claude")).unwrap();
    symlink("settings.local.json", p.join(SETTINGS)).unwrap();
    git(&s, &p, &["add", SETTINGS]);
    git(&s, &p, &["commit", "-qm", "link"]);
    init(&s, &p, "--claude");
    let setup = read(&p, LOCAL);
    write(&p, "ours", &setup);
    write(&p, "theirs", "{}\n");
    let command = "git merge-file --theirs .claude/settings.json ours theirs";
    refused(&s, &p, command, LOCAL, &setup);
}

#[test]
fn guard_git_still_cant_change_the_home_folders_settings() {
    for set_up in [false, true] {
        let (s, _) = plain("shared-guard-home");
        let home = PathBuf::from(&s.env[OsStr::new("HOME")]);
        repository(&s, &home);
        commit(&s, &home, SETTINGS, OLD, "settings");
        git(&s, &home, &["switch", "-qc", "other"]);
        commit(&s, &home, SETTINGS, NEW, "new settings");
        git(&s, &home, &["switch", "-q", "main"]);
        if set_up {
            init(&s, &home, "--claude");
        }
        refused(&s, &home, "git checkout -q other", SETTINGS, OLD);
    }
}

#[test]
fn guard_an_unreadable_registry_still_refuses_git() {
    let (s, p) = shared("shared-guard-registry");
    let store = PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")]);
    let mut fifo = s.command("mkfifo");
    fifo.arg(store.join("codex-installs.json"));
    assert_success(&run(fifo));
    refused(&s, &p, "git checkout -q other", SETTINGS, OLD);
}
