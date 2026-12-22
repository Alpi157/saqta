// saqta init and uninstall as a person runs them: no flag, repair, refusals,
// and every project at once. tests/claude.rs and tests/codex.rs check what
// each integration writes.
mod common;
use common::*;
use serde_json::Value;
use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Output,
};

struct Setup {
    s: Sandbox,
    home: PathBuf,
    user: PathBuf,
}

impl Setup {
    fn new(name: &str) -> Self {
        let mut s = Sandbox::new(name);
        // The sandbox is inside Saqta's own repository.
        s.env
            .insert("GIT_CEILING_DIRECTORIES".into(), s.dir.clone().into());
        s.env.remove(OsStr::new("SAQTA_RULES"));
        let home = PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")]);
        let user = PathBuf::from(&s.env[OsStr::new("HOME")]);
        Self { s, home, user }
    }
    fn project(&self, name: &str) -> PathBuf {
        let p = self.user.join(name);
        fs::create_dir_all(&p).unwrap();
        let mut git = self.s.command("git");
        git.args(["--no-optional-locks", "init", "-q"]).arg(&p);
        assert_success(&run(git));
        p
    }
    /// A repository with one commit, so it can be cloned.
    fn repository(&self, name: &str) -> PathBuf {
        let p = self.project(name);
        fs::write(p.join("README"), "shop\n").unwrap();
        for args in [
            &["add", "README"][..],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "commit",
                "-qm",
                "first",
            ],
        ] {
            let mut git = self.s.command("git");
            git.arg("--no-optional-locks").args(args).current_dir(&p);
            assert_success(&run(git));
        }
        p
    }
    fn clone_to(&self, source: &Path, p: &Path) {
        let mut git = self.s.command("git");
        git.args(["--no-optional-locks", "clone", "-q"])
            .arg(source)
            .arg(p);
        assert_success(&run(git));
    }
    fn saqta(&self, project: &Path, args: &[&str]) -> Output {
        self.saqta_at(Path::new(BIN), project, args)
    }
    fn saqta_at(&self, binary: &Path, project: &Path, args: &[&str]) -> Output {
        let mut c = self.s.command(binary);
        c.args(args).current_dir(project);
        run(c)
    }
    fn script(&self) -> PathBuf {
        self.home.join("bin/claude-shell")
    }
    fn recorded(&self, registry: &str) -> Vec<String> {
        let bytes = fs::read(self.home.join(registry)).unwrap_or_else(|_| b"[]".to_vec());
        let rows: Value = serde_json::from_slice(&bytes).unwrap();
        rows.as_array()
            .unwrap()
            .iter()
            .map(|r| r["project"].as_str().unwrap().to_owned())
            .collect()
    }
    /// A copy of the binary somewhere else, as another install has it.
    fn binary(&self, folder: &str) -> PathBuf {
        let folder = self.s.dir.join(folder);
        fs::create_dir_all(&folder).unwrap();
        let p = folder.join("saqta");
        // cp, not fs::copy: a child that another test starts meanwhile would
        // hold this process's open copy, and running it fails as "busy".
        let mut cp = self.s.command("cp");
        cp.arg(BIN).arg(&p);
        assert_success(&run(cp));
        p
    }
}
fn settings(p: &Path) -> PathBuf {
    p.join(".claude/settings.local.json")
}
fn exclude(p: &Path) -> PathBuf {
    p.join(".git/info/exclude")
}
const LINE: &str = ".claude/settings.local.json";
/// What --all says when the shared script goes.
const MOVED: &str =
    "If you moved or copied a project after setting it up, run saqta uninstall inside it too.";
/// How many times info/exclude holds Saqta's line.
fn excluded(p: &Path) -> usize {
    let text = fs::read_to_string(exclude(p)).unwrap();
    text.lines().filter(|l| *l == LINE).count()
}
fn read_settings(p: &Path) -> Value {
    serde_json::from_slice(&fs::read(settings(p)).unwrap()).unwrap()
}
/// The refusal for settings that end in a comment line.
fn invalid_json(p: &Path, bytes: &[u8]) -> String {
    format!(
        "{}: trailing characters at line {} column 1. Fix that file by hand, then run this command again.",
        settings(p).display(),
        bytes.iter().filter(|b| **b == b'\n').count()
    )
}
fn assert_line(o: &Output, line: &str) {
    assert_eq!(
        out(o).lines().filter(|l| *l == line).count(),
        1,
        "{line}\n{}",
        out(o)
    );
}
fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}
fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}
fn hook_binaries(p: &Path) -> Vec<String> {
    let v: Value = serde_json::from_slice(&fs::read(settings(p)).unwrap()).unwrap();
    let mut found: Vec<String> = v["hooks"]
        .as_object()
        .unwrap()
        .values()
        .flat_map(|groups| groups.as_array().unwrap())
        .flat_map(|group| group["hooks"].as_array().unwrap())
        .map(|hook| hook["command"].as_str().unwrap().to_owned())
        .collect();
    found.sort();
    found.dedup();
    found
}

#[test]
fn init_without_a_flag_sets_up_claude_code() {
    let t = Setup::new("setup-default");
    let (plain, flagged) = (t.project("plain"), t.project("flagged"));
    let o = t.saqta(&plain, &["init"]);
    assert_success(&o);
    assert!(out(&o).contains("ask Claude to run `saqta doctor`"));
    assert_success(&t.saqta(&flagged, &["init", "--claude"]));
    // Same settings, byte for byte: nothing in them names the project.
    assert_eq!(
        fs::read(settings(&plain)).unwrap(),
        fs::read(settings(&flagged)).unwrap()
    );
    assert!(!plain.join(".codex").exists());
    assert_eq!(t.recorded("codex-installs.json").len(), 0);
    assert_eq!(t.recorded("claude-installs.json").len(), 2);
}

#[test]
fn uninstall_without_a_flag_removes_both_agents() {
    let t = Setup::new("setup-uninstall-both");
    let p = t.project("project");
    let exclude = fs::read(p.join(".git/info/exclude")).unwrap();
    fs::create_dir(p.join(".claude")).unwrap();
    fs::create_dir(p.join(".codex")).unwrap();
    fs::write(settings(&p), "{ \"model\" : \"x\" }\n").unwrap();
    fs::write(p.join(".codex/config.toml"), "model = 'x' # mine\n").unwrap();
    assert_success(&t.saqta(&p, &["init"]));
    assert_success(&t.saqta(&p, &["init", "--codex"]));
    let o = t.saqta(&p, &["uninstall"]);
    assert_success(&o);
    for agent in ["Claude Code", "Codex"] {
        let line = format!("Removed project {} ({agent})", p.display());
        assert!(out(&o).lines().any(|l| l == line), "{}", out(&o));
    }
    assert_eq!(
        fs::read_to_string(settings(&p)).unwrap(),
        "{ \"model\" : \"x\" }\n"
    );
    assert_eq!(
        fs::read_to_string(p.join(".codex/config.toml")).unwrap(),
        "model = 'x' # mine\n"
    );
    assert!(!p.join(".codex/hooks.json").exists());
    assert_eq!(fs::read(p.join(".git/info/exclude")).unwrap(), exclude);
    assert!(!t.script().exists());
    assert_eq!(fs::read(t.home.join("projects")).unwrap(), b"");
    // Nothing recorded: said, and no failure.
    let o = t.saqta(&p, &["uninstall"]);
    assert_success(&o);
    assert_eq!(
        out(&o),
        format!("No Saqta installation in {}\n", p.display())
    );
    // A flag takes only that one.
    assert_success(&t.saqta(&p, &["init"]));
    assert_success(&t.saqta(&p, &["init", "--codex"]));
    assert_success(&t.saqta(&p, &["uninstall", "--codex"]));
    assert_eq!(t.recorded("codex-installs.json").len(), 0);
    assert_eq!(t.recorded("claude-installs.json").len(), 1);
    assert!(t.script().exists());
}

/// One refusing project among others: the others are removed, the refused one
/// is named with its reason and stays exactly as it was.
#[test]
fn uninstall_all_continues_past_a_refusal() {
    let t = Setup::new("setup-uninstall-all");
    let projects = ["first", "refusing", "last"].map(|n| t.project(n));
    for p in &projects {
        assert_success(&t.saqta(p, &["init"]));
    }
    assert_success(&t.saqta(&projects[2], &["init", "--codex"]));
    let refusing = &projects[1];
    let mut bytes = fs::read(settings(refusing)).unwrap();
    bytes.extend_from_slice(b"// a comment\n");
    fs::write(settings(refusing), &bytes).unwrap();
    let before = tree_hash(refusing);

    // Not run from a project, and not from a repository.
    let o = t.saqta(&t.user, &["uninstall", "--all"]);
    assert_eq!(o.status.code(), Some(125), "{}", out(&o));
    assert_eq!(
        err(&o),
        "saqta: 1 of 4 installations refused; their settings are unchanged\n"
    );
    for (p, agent) in [
        (&projects[0], "Claude Code"),
        (&projects[2], "Claude Code"),
        (&projects[2], "Codex"),
    ] {
        let line = format!("Removed project {} ({agent})", p.display());
        assert!(out(&o).lines().any(|l| l == line), "{}", out(&o));
        assert!(!settings(p).exists());
    }
    let line = format!(
        "Refused {} (Claude Code): {}",
        refusing.display(),
        invalid_json(refusing, &bytes)
    );
    assert!(out(&o).lines().any(|l| l == line), "{}", out(&o));
    assert_tree(&before, refusing);
    assert_eq!(
        t.recorded("claude-installs.json"),
        [refusing.to_str().unwrap()]
    );
    assert!(t.script().exists(), "the refused project still uses it");

    // Settled by the person, and no longer a repository: nothing left.
    bytes.truncate(bytes.len() - b"// a comment\n".len());
    fs::write(settings(refusing), &bytes).unwrap();
    fs::rename(refusing.join(".git"), refusing.join("git-elsewhere")).unwrap();
    fs::create_dir_all(refusing.join(".git/info")).unwrap();
    fs::copy(
        refusing.join("git-elsewhere/info/exclude"),
        refusing.join(".git/info/exclude"),
    )
    .unwrap();
    assert_success(&t.saqta(&t.user, &["uninstall", "--all"]));
    assert!(!t.script().exists());
    let o = t.saqta(&t.user, &["uninstall", "--all"]);
    assert_success(&o);
    assert_eq!(out(&o), "No project has a Saqta installation\n");
    // --all means every project, so it takes no project and no agent.
    for args in [
        &["uninstall", "--all", "--claude"][..],
        &["uninstall", "--all", "."],
        &["init", "--all"],
    ] {
        assert_eq!(t.saqta(&t.user, args).status.code(), Some(2), "{args:?}");
    }
}

/// A person deletes test projects. `--all` forgets them and goes on, and the
/// shared script goes with the last one.
#[test]
fn uninstall_all_forgets_a_deleted_project() {
    let t = Setup::new("setup-deleted-project");
    let [first, deleted, last] = ["first", "deleted", "last"].map(|n| t.project(n));
    for p in [&first, &deleted, &last] {
        assert_success(&t.saqta(p, &["init"]));
    }
    assert_success(&t.saqta(&deleted, &["init", "--codex"]));
    fs::remove_dir_all(&deleted).unwrap();

    let o = t.saqta(&t.user, &["uninstall", "--all"]);
    assert_success(&o);
    for agent in ["Claude Code", "Codex"] {
        let line = format!(
            "Forgot project {} ({agent}): its folder no longer exists",
            deleted.display()
        );
        assert_eq!(out(&o).lines().filter(|l| *l == line).count(), 1, "{line}");
    }
    for p in [&first, &last] {
        let line = format!("Removed project {} (Claude Code)", p.display());
        assert!(out(&o).lines().any(|l| l == line), "{}", out(&o));
        assert!(!settings(p).exists());
    }
    assert!(!deleted.exists(), "uninstall writes nothing there");
    assert_eq!(t.recorded("claude-installs.json"), [""; 0]);
    assert_eq!(t.recorded("codex-installs.json"), [""; 0]);
    assert_eq!(fs::read(t.home.join("projects")).unwrap(), b"");
    assert!(!t.script().exists());

    // The deleted one alone: the script goes with it too.
    let only = t.project("only");
    assert_success(&t.saqta(&only, &["init"]));
    fs::remove_dir_all(&only).unwrap();
    let o = t.saqta(&t.user, &["uninstall", "--all"]);
    assert_success(&o);
    assert_eq!(
        out(&o),
        format!(
            "Forgot project {} (Claude Code): its folder no longer exists\nRemoved {}\n{MOVED}\n",
            only.display(),
            t.script().display()
        )
    );
}

/// The person deleted the settings file, and Saqta's part with it. The rest of
/// the project is cleaned up, and the file isn't made again.
#[test]
fn uninstall_leaves_a_deleted_settings_file_deleted() {
    for original in [None, Some(b"{ \"model\" : \"x\" }\n")] {
        let t = Setup::new("setup-deleted-settings");
        let p = t.project("project");
        let exclude = fs::read(p.join(".git/info/exclude")).unwrap();
        if let Some(bytes) = original {
            fs::create_dir(p.join(".claude")).unwrap();
            fs::write(settings(&p), bytes).unwrap();
        }
        assert_success(&t.saqta(&p, &["init"]));
        fs::remove_file(settings(&p)).unwrap();
        let o = t.saqta(&p, &["uninstall"]);
        assert_success(&o);
        assert_eq!(
            out(&o),
            format!(
                "{} no longer exists, and Saqta's part went with it\n\
                 Removed Saqta changes from {}\n\
                 Removed project {} (Claude Code)\n\
                 Removed {}\n",
                settings(&p).display(),
                p.join(".git/info/exclude").display(),
                p.display(),
                t.script().display()
            )
        );
        assert!(!settings(&p).exists());
        assert_eq!(fs::read(p.join(".git/info/exclude")).unwrap(), exclude);
        assert_eq!(t.recorded("claude-installs.json"), [""; 0]);
    }
    // A link whose target is missing isn't a deleted file: refused as before.
    let t = Setup::new("setup-dangling-settings");
    let p = t.project("project");
    assert_success(&t.saqta(&p, &["init"]));
    fs::remove_file(settings(&p)).unwrap();
    std::os::unix::fs::symlink("elsewhere", settings(&p)).unwrap();
    let (project, home) = (tree_hash(&p), tree_hash(&t.home));
    let o = t.saqta(&p, &["uninstall", "--claude"]);
    assert_eq!(o.status.code(), Some(125));
    assert!(err(&o).contains("No such file"), "{}", err(&o));
    assert_tree(&project, &p);
    assert_tree(&home, &t.home);
}

/// `saqta uninstall PATH` where PATH has no git root: a deleted folder, named
/// in each way a person may type it.
#[test]
fn uninstall_by_path_forgets_a_deleted_folder() {
    let t = Setup::new("setup-uninstall-path");
    let elsewhere = t.project("elsewhere");
    let link = t.s.dir.join("link");
    std::os::unix::fs::symlink(&t.user, &link).unwrap();
    let full = t.user.join("shop");
    let parent = t.user.join("work/shop");
    for (p, name, args) in [
        (&full, full.clone(), &["uninstall"][..]),
        (&full, PathBuf::from("../shop/"), &["uninstall", "--claude"]),
        (&full, link.join("shop"), &["uninstall"]),
        // Its parent folder is gone as well.
        (&parent, parent.clone(), &["uninstall"]),
    ] {
        let project = t.project(p.strip_prefix(&t.user).unwrap().to_str().unwrap());
        assert_success(&t.saqta(&project, &["init"]));
        fs::remove_dir_all(if p == &parent { p.parent().unwrap() } else { p }).unwrap();
        let args = [args, &[name.to_str().unwrap()]].concat();
        let o = t.saqta(&elsewhere, &args);
        assert_success(&o);
        let line = format!(
            "Forgot project {} (Claude Code): its folder no longer exists",
            p.display()
        );
        assert!(out(&o).lines().any(|l| l == line), "{args:?}: {}", out(&o));
        assert!(!p.exists());
        assert_eq!(t.recorded("claude-installs.json"), [""; 0]);
        // Nothing recorded there: refused, as for any path that isn't there.
        let o = t.saqta(&elsewhere, &args);
        assert_eq!(o.status.code(), Some(125));
        assert!(err(&o).contains("No such file"), "{}", err(&o));
    }
}

/// The folder is there, but no longer a repository.
#[test]
fn uninstall_works_in_a_folder_without_git() {
    let t = Setup::new("setup-uninstall-no-git");
    for by_path in [true, false] {
        let p = t.project("project");
        assert_success(&t.saqta(&p, &["init"]));
        fs::remove_dir_all(p.join(".git")).unwrap();
        // A folder in it was never recorded.
        fs::create_dir_all(p.join("src")).unwrap();
        let o = t.saqta(&p.join("src"), &["uninstall"]);
        assert_eq!(o.status.code(), Some(125));
        assert_eq!(
            err(&o),
            format!(
                "saqta: {} isn't in a git repository\n",
                p.join("src").display()
            )
        );
        let o = if by_path {
            t.saqta(&t.user, &["uninstall", p.to_str().unwrap()])
        } else {
            t.saqta(&p, &["uninstall"])
        };
        assert_success(&o);
        let gone = format!(
            "{} no longer exists, and Saqta's part went with it",
            p.join(".git/info/exclude").display()
        );
        assert!(out(&o).lines().any(|l| l == gone), "{}", out(&o));
        assert!(!settings(&p).exists());
        assert!(!p.join(".git").exists());
        assert_eq!(t.recorded("claude-installs.json"), [""; 0]);
        assert!(!t.script().exists());
    }
}

/// The binary moved: hooks and script name a path that is gone. init repairs
/// both, keeps a person's later edits, and uninstall still returns the bytes
/// from before the first install.
#[test]
fn init_repairs_a_setup_whose_binary_moved() {
    let t = Setup::new("setup-moved");
    let p = t.project("project");
    let other = t.project("other");
    fs::create_dir(p.join(".claude")).unwrap();
    let original = "{ \"model\" : \"x\" }\n";
    fs::write(settings(&p), original).unwrap();
    let exclude = fs::read(p.join(".git/info/exclude")).unwrap();
    let old = t.binary("old");
    for project in [&p, &other] {
        assert_success(&t.saqta_at(&old, project, &["init"]));
    }
    assert_eq!(hook_binaries(&p), [old.to_str().unwrap()]);
    let new = t.s.dir.join("new/saqta");
    fs::create_dir(new.parent().unwrap()).unwrap();
    fs::rename(&old, &new).unwrap();

    for project in [&p, &other] {
        let o = t.saqta_at(&new, project, &["init"]);
        assert_success(&o);
        assert!(
            out(&o).starts_with(&format!(
                "Repairing {}: out of date: {}hooks 0/10 (another saqta binary)\n",
                project.display(),
                // The first repair also wrote the shared script.
                if project == &p {
                    "script (another saqta binary), "
                } else {
                    ""
                }
            )),
            "{}",
            out(&o)
        );
        assert_eq!(hook_binaries(project), [new.to_str().unwrap()]);
        let again = t.saqta_at(&new, project, &["init"]);
        assert!(
            out(&again).starts_with("Already configured"),
            "{}",
            out(&again)
        );
    }
    let script = fs::read_to_string(t.script()).unwrap();
    assert!(
        script.contains(&format!("saqta='{}'\n", new.display())),
        "{script}"
    );
    let status = out(&t.saqta_at(&new, &p, &["status"]));
    assert_eq!(status.matches("hooks 10/10").count(), 2, "{status}");
    assert_eq!(t.recorded("claude-installs.json").len(), 2);

    // Moved again, after Claude Code rewrote the settings.
    let mut v: Value = serde_json::from_slice(&fs::read(settings(&p)).unwrap()).unwrap();
    v["permissions"]["allow"] = serde_json::json!(["Bash(npm test:*)"]);
    fs::write(settings(&p), v.to_string()).unwrap();
    assert_success(&t.saqta(&p, &["init"]));
    assert_eq!(hook_binaries(&p), [BIN]);
    let v: Value = serde_json::from_slice(&fs::read(settings(&p)).unwrap()).unwrap();
    assert_eq!(v["permissions"]["allow"][0], "Bash(npm test:*)");

    // The other project was repaired from its exact receipt.
    fs::remove_file(settings(&other)).unwrap();
    assert_success(&t.saqta(&other, &["init"]));
    assert_eq!(hook_binaries(&other), [BIN]);
    assert_success(&t.saqta(&p, &["uninstall"]));
    let left: Value = serde_json::from_slice(&fs::read(settings(&p)).unwrap()).unwrap();
    assert_eq!(
        left,
        serde_json::json!({"model":"x","permissions":{"allow":["Bash(npm test:*)"]}})
    );
    assert_eq!(fs::read(p.join(".git/info/exclude")).unwrap(), exclude);
}

/// Without edits in between, install, repair and uninstall are byte-exact.
#[test]
fn a_repair_keeps_uninstall_byte_exact() {
    let t = Setup::new("setup-repair-exact");
    let p = t.project("project");
    fs::create_dir(p.join(".claude")).unwrap();
    let original = "{ \"model\" : \"x\",\n\n\"env\": {} }";
    fs::write(settings(&p), original).unwrap();
    let exclude = fs::read(p.join(".git/info/exclude")).unwrap();
    assert_success(&t.saqta_at(&t.binary("old"), &p, &["init"]));
    assert_success(&t.saqta(&p, &["init"]));
    assert_eq!(hook_binaries(&p), [BIN]);
    assert_success(&t.saqta(&p, &["uninstall"]));
    assert_eq!(fs::read_to_string(settings(&p)).unwrap(), original);
    assert_eq!(fs::read(p.join(".git/info/exclude")).unwrap(), exclude);
    // The first backup beside the settings is kept, as after every uninstall.
    let backup = p.join(".claude/settings.local.json.saqta-backup");
    assert_eq!(fs::read_to_string(backup).unwrap(), original);
}

/// Only the script names another binary: a project set up later by another
/// install did that. This project's init takes it back.
#[test]
fn init_repairs_a_script_that_runs_another_binary() {
    let t = Setup::new("setup-script");
    let (p, other) = (t.project("project"), t.project("other"));
    assert_success(&t.saqta(&p, &["init"]));
    assert_success(&t.saqta_at(&t.binary("elsewhere"), &other, &["init"]));
    let o = t.saqta(&p, &["init"]);
    assert_success(&o);
    assert_line(
        &o,
        &format!(
            "Repairing {}: out of date: script (another saqta binary)",
            p.display()
        ),
    );
    let script = fs::read_to_string(t.script()).unwrap();
    assert!(script.contains(&format!("saqta='{BIN}'\n")), "{script}");
    // A script that is only missing is written again; settings stay.
    let before = tree_hash(&p);
    fs::remove_file(t.script()).unwrap();
    let o = t.saqta(&p, &["init"]);
    assert_success(&o);
    assert!(out(&o).contains("Wrote "), "{}", out(&o));
    assert!(out(&o).contains("Already configured"), "{}", out(&o));
    assert_tree(&before, &p);
}

fn config(t: &Setup) -> PathBuf {
    let folder = t.user.join(".config/saqta");
    fs::create_dir_all(&folder).unwrap();
    folder.join("config.toml")
}
/// Doctor's check of the project's Claude Code settings: status and advice.
fn settings_check(t: &Setup, p: &Path) -> (String, String) {
    let o = t.saqta(p, &["doctor", "--json"]);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let checks = v["checks"].as_array().unwrap();
    let check = checks
        .iter()
        .find(|c| c["name"] == "Claude Code settings")
        .unwrap();
    let text = |key: &str| check[key].as_str().unwrap().to_owned();
    (text("status"), text("advice"))
}
fn deny(p: &Path) -> Vec<String> {
    let rules = read_settings(p)["permissions"]["deny"].clone();
    serde_json::from_value(rules).unwrap()
}

/// The folder's deny rule covers a config.toml made after init.
#[test]
fn a_config_file_made_after_init_needs_no_new_rule() {
    let mut t = Setup::new("setup-config-later");
    // As most people have it: one configuration folder, so eight rules.
    t.s.env.remove(OsStr::new("XDG_CONFIG_HOME"));
    let p = t.project("project");
    assert_success(&t.saqta(&p, &["init"]));
    let before = fs::read(settings(&p)).unwrap();
    fs::write(config(&t), "max_files = 500\n").unwrap();
    let (status, advice) = settings_check(&t, &p);
    assert_eq!(status, "ok", "{advice}");
    assert!(advice.ends_with("deny rules 8/8"), "{advice}");
    let status = out(&t.saqta(&p, &["status"]));
    assert!(status.contains("deny rules 8/8"), "{status}");
    let o = t.saqta(&p, &["init"]);
    assert!(out(&o).starts_with("Already configured"), "{}", out(&o));
    assert_eq!(fs::read(settings(&p)).unwrap(), before);
}

/// A config.toml that links to a file no folder's rule covers needs its own.
#[test]
fn a_config_file_linked_from_elsewhere_gets_its_own_rule() {
    let mut t = Setup::new("setup-config-link");
    t.s.env.remove(OsStr::new("XDG_CONFIG_HOME"));
    let p = t.project("project");
    assert_success(&t.saqta(&p, &["init"]));
    let dotfiles = t.user.join("dotfiles.toml");
    fs::write(&dotfiles, "max_files = 500\n").unwrap();
    std::os::unix::fs::symlink(&dotfiles, config(&t)).unwrap();
    let (status, advice) = settings_check(&t, &p);
    assert_eq!(status, "fail");
    assert!(
        advice.ends_with("deny rules 8/9; run saqta init"),
        "{advice}"
    );
    let o = t.saqta(&p, &["init"]);
    assert_success(&o);
    assert_line(
        &o,
        &format!("Repairing {}: out of date: deny rules 8/9", p.display()),
    );
    let rule = format!("Edit(/{})", dotfiles.display());
    assert!(deny(&p).contains(&rule), "{:?}", deny(&p));
    let (status, advice) = settings_check(&t, &p);
    assert_eq!(status, "ok", "{advice}");
    assert!(advice.ends_with("deny rules 9/9"), "{advice}");
}

/// An older Saqta gave a config.toml in a covered folder a rule of its own.
/// Such an install is fine as it is, and uninstall takes the rule along,
/// with the receipt or, in a moved project, without one.
#[test]
fn the_old_rule_for_a_covered_config_file_is_accepted_and_removed() {
    for (name, edited, moved) in [
        ("exact", false, false),
        ("edited", true, false),
        ("moved", false, true),
    ] {
        let mut t = Setup::new(&format!("setup-config-old-{name}"));
        t.s.env.remove(OsStr::new("XDG_CONFIG_HOME"));
        let mut p = t.project("project");
        let config = config(&t);
        fs::write(&config, "max_files = 500\n").unwrap();
        assert_success(&t.saqta(&p, &["init"]));
        let rule = format!("Edit(/{})", config.display());
        assert!(!deny(&p).contains(&rule));
        // What the older Saqta wrote and recorded.
        let mut v = read_settings(&p);
        v["permissions"]["deny"]
            .as_array_mut()
            .unwrap()
            .push(rule.clone().into());
        let mut bytes = serde_json::to_vec_pretty(&v).unwrap();
        bytes.push(b'\n');
        fs::write(settings(&p), &bytes).unwrap();
        let registry = t.home.join("claude-installs.json");
        let mut rows: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
        rows[0]["changes"][0]["after"] = serde_json::json!(bytes);
        fs::write(&registry, rows.to_string()).unwrap();

        let (status, advice) = settings_check(&t, &p);
        assert_eq!(status, "ok", "{advice}");
        let o = t.saqta(&p, &["init"]);
        assert!(out(&o).starts_with("Already configured"), "{}", out(&o));
        assert!(deny(&p).contains(&rule));
        if edited {
            v["model"] = "x".into();
            fs::write(settings(&p), v.to_string()).unwrap();
        }
        if moved {
            let to = t.user.join("elsewhere");
            fs::rename(&p, &to).unwrap();
            p = to;
        }
        assert_success(&t.saqta(&p, &["uninstall"]));
        if edited {
            assert_eq!(read_settings(&p), serde_json::json!({"model": "x"}));
        } else {
            assert!(!settings(&p).exists(), "{name}");
        }
    }
}

#[test]
fn a_repair_that_is_refused_changes_nothing() {
    let t = Setup::new("setup-repair-refused");
    let p = t.project("project");
    assert_success(&t.saqta_at(&t.binary("old"), &p, &["init"]));
    let mut bytes = fs::read(settings(&p)).unwrap();
    bytes.extend_from_slice(b"// a comment\n");
    fs::write(settings(&p), &bytes).unwrap();
    let (project, home) = (tree_hash(&p), tree_hash(&t.home));
    let uninstall = t.saqta(&p, &["uninstall", "--claude"]);
    assert_eq!(uninstall.status.code(), Some(125));
    let init = t.saqta(&p, &["init"]);
    assert_eq!(init.status.code(), Some(125));
    let reason = format!("saqta: {}\n", invalid_json(&p, &bytes));
    assert!(err(&init).ends_with(&reason), "{}", err(&init));
    assert_eq!(err(&init), err(&uninstall));
    assert_tree(&project, &p);
    assert_tree(&home, &t.home);

    // What the install path would refuse is also found before anything goes.
    bytes.truncate(bytes.len() - b"// a comment\n".len());
    fs::write(settings(&p), &bytes).unwrap();
    fs::write(
        p.join(".claude/settings.json"),
        r#"{"env":{"CLAUDE_CODE_SHELL_PREFIX":"/opt/other"}}"#,
    )
    .unwrap();
    let project = tree_hash(&p);
    let init = t.saqta(&p, &["init"]);
    assert_eq!(init.status.code(), Some(125));
    assert!(err(&init).contains("never chains shell prefixes"));
    assert_tree(&project, &p);
    assert_tree(&home, &t.home);
}

/// init installs Saqta's part again. What else was in the deleted file isn't
/// brought back.
#[test]
fn init_repairs_a_deleted_settings_file() {
    let t = Setup::new("setup-init-deleted-settings");
    let (p, fresh) = (t.project("project"), t.project("fresh"));
    assert_success(&t.saqta(&fresh, &["init"]));
    let template = fs::read(exclude(&p)).unwrap();
    fs::create_dir(p.join(".claude")).unwrap();
    fs::write(settings(&p), "{ \"model\" : \"x\" }\n").unwrap();
    assert_success(&t.saqta(&p, &["init"]));
    fs::remove_file(settings(&p)).unwrap();

    let o = t.saqta(&p, &["init"]);
    assert_success(&o);
    assert_line(
        &o,
        &format!(
            "Repairing {}: its Claude Code settings file is gone",
            p.display()
        ),
    );
    assert_line(
        &o,
        &format!(
            "{} no longer exists, and Saqta's part went with it",
            settings(&p).display()
        ),
    );
    assert_eq!(
        fs::read(settings(&p)).unwrap(),
        fs::read(settings(&fresh)).unwrap()
    );
    assert_eq!(hook_binaries(&p), [BIN]);
    assert_eq!(excluded(&p), 1);
    assert!(out(&t.saqta(&p, &["init"])).starts_with("Already configured"));
    assert_success(&t.saqta(&p, &["uninstall"]));
    assert!(!settings(&p).exists());
    assert_eq!(fs::read(exclude(&p)).unwrap(), template);
}

/// Deleted and cloned again at the same path: git's fresh exclude file never
/// had Saqta's line, and the settings file is gone.
#[test]
fn a_project_cloned_again_is_repaired_or_uninstalled() {
    let t = Setup::new("setup-reclone");
    let p = t.user.join("shop");
    let source = t.repository("source");
    for (command, agents) in [
        ("init", &["--claude"][..]),
        ("uninstall", &["--claude"]),
        ("uninstall", &["--claude", "--codex"]),
    ] {
        t.clone_to(&source, &p);
        for agent in agents {
            assert_success(&t.saqta(&p, &["init", agent]));
        }
        fs::remove_dir_all(&p).unwrap();
        t.clone_to(&source, &p);
        let clone = tree_hash(&p);
        let template = fs::read(exclude(&p)).unwrap();

        let o = t.saqta(&p, &[command]);
        assert_success(&o);
        let untouched = format!(
            "{} holds nothing of Saqta's, so it stays as it is",
            exclude(&p).display()
        );
        assert_eq!(out(&o).matches(&untouched).count(), agents.len());
        if command == "init" {
            assert_eq!(hook_binaries(&p), [BIN]);
            assert_eq!(excluded(&p), 1);
            assert_eq!(t.recorded("claude-installs.json").len(), 1);
            assert_success(&t.saqta(&p, &["uninstall"]));
            assert!(!settings(&p).exists());
            assert_eq!(fs::read(exclude(&p)).unwrap(), template);
        } else {
            assert_tree(&clone, &p);
        }
        assert_eq!(t.recorded("claude-installs.json"), [""; 0]);
        assert_eq!(t.recorded("codex-installs.json"), [""; 0]);
        assert!(!t.script().exists());
        fs::remove_dir_all(&p).unwrap();
    }
}

/// The person wrote the settings file again. It holds none of Saqta's entries,
/// so not a byte changes, whatever else is in it.
#[test]
fn uninstall_leaves_settings_without_saqtas_entries_alone() {
    let t = Setup::new("setup-own-settings");
    for bytes in [
        "",
        "{}",
        "{ \"model\" : \"x\",\n\n \"env\": {}, \"permissions\": {\"deny\":[]},\"hooks\":{\"Stop\":[ ]} }",
        "{\"hooks\":{\"Stop\":[{\"hooks\":[]},{\"hooks\":[{\"type\":\"command\",\"command\":\"saqta hook claude\"}]}]}}",
    ] {
        let p = t.project("project");
        assert_success(&t.saqta(&p, &["init"]));
        fs::write(settings(&p), bytes).unwrap();
        let o = t.saqta(&p, &["uninstall"]);
        assert_success(&o);
        assert_line(
            &o,
            &format!(
                "{} holds nothing of Saqta's, so it stays as it is",
                settings(&p).display()
            ),
        );
        assert_eq!(fs::read_to_string(settings(&p)).unwrap(), bytes);
        assert_eq!(excluded(&p), 0);
        fs::remove_dir_all(&p).unwrap();
    }
}

#[test]
fn uninstall_removes_the_entries_that_are_left() {
    let t = Setup::new("setup-some-entries");
    let p = t.project("project");
    assert_success(&t.saqta(&p, &["init"]));
    // The person dropped the prefix, most hooks and most rules, and gave one
    // of Saqta's hooks a timeout.
    let all = read_settings(&p);
    let mut stop = all["hooks"]["Stop"][0]["hooks"][0].clone();
    stop["timeout"] = 5.into();
    let own = serde_json::json!({"type":"command","command":"echo stop"});
    let some = serde_json::json!({
        "env": {"FOO": "1"},
        "hooks": {"Stop": [{"hooks": [own, stop]}], "SessionEnd": all["hooks"]["SessionEnd"]},
        "permissions": {"deny": ["Read(./.env)", all["permissions"]["deny"][2]]}
    });
    fs::write(settings(&p), some.to_string()).unwrap();
    assert_success(&t.saqta(&p, &["uninstall"]));
    assert_eq!(
        read_settings(&p),
        serde_json::json!({
            "env": {"FOO": "1"},
            "hooks": {"Stop": [{"hooks": [own]}]},
            "permissions": {"deny": ["Read(./.env)"]}
        })
    );
    assert_eq!(excluded(&p), 0);
}

/// Which of the two lines is Saqta's can't be told. The message says what to
/// do, and doing it works.
#[test]
fn uninstall_refuses_an_exclude_line_that_is_there_twice() {
    let t = Setup::new("setup-exclude-twice");
    let p = t.project("project");
    assert_success(&t.saqta(&p, &["init"]));
    let once = fs::read_to_string(exclude(&p)).unwrap();
    // A longer path with the same end is another line.
    fs::write(exclude(&p), format!("{once}web/{LINE}\n{LINE}\n")).unwrap();
    let (project, home) = (tree_hash(&p), tree_hash(&t.home));
    let o = t.saqta(&p, &["uninstall", "--claude"]);
    assert_eq!(o.status.code(), Some(125));
    assert_eq!(
        err(&o),
        format!(
            "saqta: {} holds the line {LINE} more than once, and only one is Saqta's. Delete that line there by hand, then run this command again.\n",
            exclude(&p).display()
        )
    );
    assert_tree(&project, &p);
    assert_tree(&home, &t.home);

    let without = once.replace(&format!("{LINE}\n"), "");
    fs::write(exclude(&p), format!("{without}web/{LINE}\n")).unwrap();
    assert_success(&t.saqta(&p, &["uninstall"]));
    assert_eq!(
        fs::read_to_string(exclude(&p)).unwrap(),
        format!("{without}web/{LINE}\n")
    );
    assert!(!settings(&p).exists());
}

/// A moved project holds Saqta's entries, but its receipt names the old path.
/// init records them, so uninstall finds them.
#[test]
fn a_moved_project_is_recorded_with_what_it_holds() {
    let t = Setup::new("setup-moved-project");
    let edit = |p: &Path| {
        let mut v = read_settings(p);
        v["permissions"]["allow"] = serde_json::json!(["Bash(npm test:*)"]);
        v["env"]["FOO"] = "1".into();
        fs::write(settings(p), v.to_string()).unwrap();
    };
    for (edited, binary) in [
        (false, None),
        (true, None),
        // The hooks name a binary that is gone, and one that isn't.
        (false, Some("gone")),
        (true, Some("old")),
    ] {
        let p = t.project("project");
        let template = fs::read(exclude(&p)).unwrap();
        let older = binary.map(|folder| t.binary(folder));
        let first = older.as_deref().unwrap_or(Path::new(BIN));
        assert_success(&t.saqta_at(first, &p, &["init"]));
        if edited {
            edit(&p);
        }
        if binary == Some("gone") {
            fs::remove_file(first).unwrap();
        }
        let moved = t.user.join("moved");
        fs::rename(&p, &moved).unwrap();
        let before = fs::read(settings(&moved)).unwrap();

        let o = t.saqta(&moved, &["init"]);
        assert_success(&o);
        assert_line(
            &o,
            &format!(
                "{} already held Saqta's settings, as a moved or copied project does; they are recorded now",
                moved.display()
            ),
        );
        assert_line(&o, &format!("Recorded project {}", moved.display()));
        assert_eq!(hook_binaries(&moved), [BIN]);
        assert_eq!(excluded(&moved), 1);
        if binary.is_none() {
            assert_eq!(fs::read(settings(&moved)).unwrap(), before);
        }
        assert!(out(&t.saqta(&moved, &["init"])).starts_with("Already configured"));

        assert_success(&t.saqta(&moved, &["uninstall"]));
        if edited {
            assert_eq!(
                read_settings(&moved),
                serde_json::json!({
                    "env": {"FOO": "1"},
                    "permissions": {"allow": ["Bash(npm test:*)"]}
                })
            );
        } else {
            assert!(!settings(&moved).exists());
        }
        assert_eq!(fs::read(exclude(&moved)).unwrap(), template);
        // The old path is still recorded, so the script stays until it isn't.
        assert_eq!(t.recorded("claude-installs.json"), [p.to_str().unwrap()]);
        assert!(t.script().exists());
        assert_success(&t.saqta(&t.user, &["uninstall", "--all"]));
        assert!(!t.script().exists());
        fs::remove_dir_all(&moved).unwrap();
    }
}

/// Moved, and init never ran at the new place: uninstall finds Saqta's entries
/// without a receipt, also after --all took the script they name.
#[test]
fn uninstall_works_in_a_moved_project_without_a_receipt() {
    let t = Setup::new("setup-moved-uninstall");
    for (edited, all_first, args) in [
        (false, false, &["uninstall"][..]),
        (true, false, &["uninstall", "--claude"]),
        (false, true, &["uninstall", "--claude"]),
        (true, true, &["uninstall"]),
    ] {
        let p = t.project("project");
        let template = fs::read(exclude(&p)).unwrap();
        assert_success(&t.saqta(&p, &["init"]));
        let own = serde_json::json!({
            "hooks": {"Stop": [{"hooks": [{"type":"command","command":"echo stop"}]}]},
            "permissions": {"allow": ["Bash(npm test:*)"], "deny": ["Read(./.env)"]}
        });
        if edited {
            let mut v = read_settings(&p);
            v["permissions"]["allow"] = own["permissions"]["allow"].clone();
            let deny = v["permissions"]["deny"].as_array_mut().unwrap();
            deny.insert(1, "Read(./.env)".into());
            let stop = v["hooks"]["Stop"].as_array_mut().unwrap();
            stop.push(own["hooks"]["Stop"][0].clone());
            fs::write(settings(&p), v.to_string()).unwrap();
        }
        let moved = t.user.join("moved");
        fs::rename(&p, &moved).unwrap();
        if all_first {
            let o = t.saqta(&t.user, &["uninstall", "--all"]);
            assert_success(&o);
            assert_line(&o, MOVED);
            assert!(!t.script().exists());
        }

        let o = t.saqta(&moved, args);
        assert_success(&o);
        assert_eq!(
            out(&o),
            format!(
                "Found Saqta's settings in {0} without a receipt, as a moved or copied project has them\n\
                 Removed Saqta changes from {1}\n\
                 Removed Saqta changes from {2}\n\
                 Removed project {0} (Claude Code)\n",
                moved.display(),
                settings(&moved).display(),
                exclude(&moved).display()
            )
        );
        if edited {
            assert_eq!(read_settings(&moved), own);
        } else {
            assert!(!settings(&moved).exists());
        }
        assert_eq!(fs::read(exclude(&moved)).unwrap(), template);
        // The old path is another receipt's, and that one keeps the script.
        assert_eq!(t.script().exists(), !all_first);
        assert_eq!(
            t.recorded("claude-installs.json").len(),
            usize::from(!all_first)
        );
        let again = t.saqta(&moved, args);
        assert_success(&again);
        assert_eq!(
            out(&again),
            format!("No Saqta installation in {}\n", moved.display())
        );
        assert_success(&t.saqta(&t.user, &["uninstall", "--all"]));
        fs::remove_dir_all(&moved).unwrap();
    }
}

#[test]
fn uninstall_in_a_copy_leaves_the_original_alone() {
    let t = Setup::new("setup-copy-uninstall");
    let (p, copy) = (t.project("project"), t.user.join("copy"));
    assert_success(&t.saqta(&p, &["init"]));
    let mut cp = t.s.command("cp");
    cp.arg("-r").arg(&p).arg(&copy);
    assert_success(&run(cp));
    // Codex is recorded in the copy, Claude Code isn't: both go.
    assert_success(&t.saqta(&copy, &["init", "--codex"]));
    let registry = t.home.join("claude-installs.json");
    let (receipt, original) = (fs::read(&registry).unwrap(), tree_hash(&p));

    let o = t.saqta(&copy, &["uninstall"]);
    assert_success(&o);
    for agent in ["Claude Code", "Codex"] {
        assert_line(&o, &format!("Removed project {} ({agent})", copy.display()));
    }
    assert!(!settings(&copy).exists());
    assert_eq!(excluded(&copy), 0);
    assert_eq!(fs::read(&registry).unwrap(), receipt);
    assert_tree(&original, &p);
    assert!(t.script().exists());
    let status = out(&t.saqta(&p, &["status"]));
    assert!(status.contains("script current; hooks 10/10"), "{status}");
}

/// Nothing of Saqta's and no receipt. What is there may look related, or not
/// even be JSON.
#[test]
fn uninstall_writes_nothing_in_a_project_without_saqta() {
    let t = Setup::new("setup-never");
    let p = t.project("project");
    fs::create_dir(p.join(".claude")).unwrap();
    fs::write(exclude(&p), format!("{LINE}\n")).unwrap();
    for content in [
        None,
        Some("{}"),
        Some(
            "{ \"permissions\": {\"allow\": [\"Bash(saqta log)\"], \"deny\": [\"Edit(~/.claude/settings.json)\"]} }",
        ),
        Some("{\"model\": \"x\"} // mine\n"),
    ] {
        if let Some(content) = content {
            fs::write(settings(&p), content).unwrap();
        }
        let before = tree_hash(&p);
        for args in [&["uninstall"][..], &["uninstall", "--claude"]] {
            let o = t.saqta(&p, args);
            assert_success(&o);
            assert_eq!(
                out(&o),
                format!("No Saqta installation in {}\n", p.display())
            );
        }
        assert_tree(&before, &p);
        assert!(!t.home.join("claude-installs.json").exists());
    }
    // This one names Saqta and can't be parsed: whether there is something to
    // remove can't be told.
    fs::write(settings(&p), "{\"command\": \"/usr/bin/saqta\"}\n// mine\n").unwrap();
    let before = tree_hash(&p);
    let o = t.saqta(&p, &["uninstall", "--claude"]);
    assert_eq!(o.status.code(), Some(125));
    assert_eq!(
        err(&o),
        format!(
            "saqta: {}: trailing characters at line 2 column 1. Fix that file by hand, then run this command again.\n",
            settings(&p).display()
        )
    );
    assert_tree(&before, &p);
}

#[test]
fn uninstall_all_mentions_moved_projects_when_the_script_goes() {
    let t = Setup::new("setup-all-hint");
    let (p, refusing) = (t.project("project"), t.project("refusing"));
    let all = || t.saqta(&t.user, &["uninstall", "--all"]);
    // Nothing recorded, and Codex alone: there is no script to delete.
    assert!(!out(&all()).contains(MOVED));
    assert_success(&t.saqta(&p, &["init", "--codex"]));
    assert!(!out(&all()).contains(MOVED));

    for p in [&p, &refusing] {
        assert_success(&t.saqta(p, &["init"]));
    }
    let bytes = fs::read(settings(&refusing)).unwrap();
    fs::write(settings(&refusing), [&bytes[..], b"// mine\n"].concat()).unwrap();
    let o = all();
    assert_eq!(o.status.code(), Some(125));
    assert!(t.script().exists());
    assert!(!out(&o).contains(MOVED), "{}", out(&o));

    fs::write(settings(&refusing), &bytes).unwrap();
    let o = all();
    assert_success(&o);
    assert!(!t.script().exists());
    assert_eq!(out(&o).lines().last(), Some(MOVED));
    assert!(!out(&all()).contains(MOVED));
}

/// Before this, init in a moved project wrote a receipt without changes, or
/// one that calls the entries of an older binary the person's.
#[test]
fn uninstall_completes_a_receipt_from_an_older_saqta() {
    let t = Setup::new("setup-old-receipt");
    let registry = t.home.join("claude-installs.json");
    for mixed in [false, true] {
        let p = t.project("project");
        let template = fs::read(exclude(&p)).unwrap();
        let old = t.binary("old");
        assert_success(&t.saqta_at(&old, &p, &["init"]));
        let mut rows: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
        let changes = rows[0]["changes"].as_array_mut().unwrap();
        if mixed {
            let held = fs::read(settings(&p)).unwrap();
            let mut v = read_settings(&p);
            for groups in v["hooks"].as_object_mut().unwrap().values_mut() {
                let mut group = groups[0].clone();
                group["hooks"][0]["command"] = BIN.into();
                groups.as_array_mut().unwrap().push(group);
            }
            let both = v.to_string();
            fs::write(settings(&p), &both).unwrap();
            changes.truncate(1);
            changes[0]["before"] = held.into();
            changes[0]["after"] = both.into_bytes().into();
            rows[0]["command"] = BIN.into();
        } else {
            changes.clear();
        }
        fs::write(&registry, rows.to_string()).unwrap();
        assert_success(&t.saqta(&p, &["uninstall"]));
        assert!(!settings(&p).exists());
        assert_eq!(fs::read(exclude(&p)).unwrap(), template);
        assert_eq!(t.recorded("claude-installs.json"), [""; 0]);
        fs::remove_dir_all(&p).unwrap();
    }
}

#[test]
fn a_copied_project_is_uninstalled_on_its_own() {
    let t = Setup::new("setup-copied-project");
    for first in ["project", "copy"] {
        let (p, copy) = (t.project("project"), t.user.join("copy"));
        assert_success(&t.saqta(&p, &["init"]));
        let mut cp = t.s.command("cp");
        cp.arg("-r").arg(&p).arg(&copy);
        assert_success(&run(cp));
        assert_success(&t.saqta(&copy, &["init"]));
        let (gone, stays) = if first == "copy" {
            (&copy, &p)
        } else {
            (&p, &copy)
        };
        let working = tree_hash(stays);

        assert_success(&t.saqta(gone, &["uninstall"]));
        assert!(!settings(gone).exists());
        assert_eq!(excluded(gone), 0);
        assert_tree(&working, stays);
        assert_eq!(
            t.recorded("claude-installs.json"),
            [stays.to_str().unwrap()]
        );
        assert!(t.script().exists());
        let status = out(&t.saqta(stays, &["status"]));
        assert!(status.contains("script current; hooks 10/10"), "{status}");

        assert_success(&t.saqta(stays, &["uninstall"]));
        assert!(!settings(stays).exists());
        assert_eq!(excluded(stays), 0);
        assert!(!t.script().exists());
        for p in [&p, &copy] {
            fs::remove_dir_all(p).unwrap();
        }
    }
}

/// Worktrees share info/exclude. Claude Code copies the settings into one it
/// makes, and the line there belongs to the repository's own installation.
#[test]
fn a_worktree_leaves_the_shared_exclude_line() {
    let t = Setup::new("setup-worktree");
    let (p, tree) = (t.repository("project"), t.user.join("tree"));
    assert_success(&t.saqta(&p, &["init"]));
    let mut git = t.s.command("git");
    git.args(["--no-optional-locks", "worktree", "add", "-q", "--detach"]);
    git.arg(&tree).current_dir(&p);
    assert_success(&run(git));
    fs::create_dir(tree.join(".claude")).unwrap();
    fs::copy(settings(&p), settings(&tree)).unwrap();
    assert_success(&t.saqta(&tree, &["init"]));
    assert_success(&t.saqta(&tree, &["uninstall"]));
    assert!(!settings(&tree).exists());
    assert_eq!(excluded(&p), 1);
    assert_success(&t.saqta(&p, &["uninstall"]));
    assert_eq!(excluded(&p), 0);
}

/// A person may deny some of the same files. Without an entry that only Saqta
/// writes, those rules are theirs, and so is a line in info/exclude.
#[test]
fn a_persons_own_rules_and_line_are_not_adopted() {
    let t = Setup::new("setup-own-rules");
    let p = t.project("project");
    let original = "{\"permissions\": {\"deny\": [\"Edit(~/.claude/settings.json)\"]}}";
    fs::create_dir(p.join(".claude")).unwrap();
    fs::write(settings(&p), original).unwrap();
    fs::write(exclude(&p), format!("{LINE}\n")).unwrap();
    let o = t.saqta(&p, &["init"]);
    assert_success(&o);
    assert!(!out(&o).contains("already held"), "{}", out(&o));
    let kept = |p: &Path| {
        format!(
            "{} already has the line {LINE}; uninstall will leave it there",
            exclude(p).display()
        )
    };
    assert_line(&o, &kept(&p));
    assert_success(&t.saqta(&p, &["uninstall"]));
    assert_eq!(fs::read_to_string(settings(&p)).unwrap(), original);
    assert_eq!(excluded(&p), 1);

    // Moved, and its settings file is gone: whose line it is can't be told.
    let old = t.project("old");
    assert_success(&t.saqta(&old, &["init"]));
    let moved = t.user.join("moved");
    fs::rename(&old, &moved).unwrap();
    fs::remove_file(settings(&moved)).unwrap();
    let o = t.saqta(&moved, &["init"]);
    assert_success(&o);
    assert_line(&o, &kept(&moved));
    assert_success(&t.saqta(&moved, &["uninstall"]));
    assert!(!settings(&moved).exists());
    assert_eq!(excluded(&moved), 1);
}

#[test]
fn uninstall_all_handles_recloned_moved_and_normal_projects() {
    let t = Setup::new("setup-all-kinds");
    let source = t.repository("source");
    let recloned = t.user.join("recloned");
    t.clone_to(&source, &recloned);
    let (old, normal) = (t.project("old"), t.project("normal"));
    for p in [&recloned, &old, &normal] {
        assert_success(&t.saqta(p, &["init"]));
    }
    fs::remove_dir_all(&recloned).unwrap();
    t.clone_to(&source, &recloned);
    let clone = tree_hash(&recloned);
    let moved = t.user.join("moved");
    fs::rename(&old, &moved).unwrap();
    assert_success(&t.saqta(&moved, &["init"]));

    let o = t.saqta(&t.user, &["uninstall", "--all"]);
    assert_success(&o);
    for p in [&recloned, &moved, &normal] {
        assert_line(
            &o,
            &format!("Removed project {} (Claude Code)", p.display()),
        );
        assert!(!settings(p).exists());
        assert_eq!(excluded(p), 0);
    }
    assert_line(
        &o,
        &format!(
            "Forgot project {} (Claude Code): its folder no longer exists",
            old.display()
        ),
    );
    assert_tree(&clone, &recloned);
    assert_eq!(t.recorded("claude-installs.json"), [""; 0]);
    assert!(!t.script().exists());
}

#[test]
fn init_refuses_a_folder_without_a_git_repository() {
    let t = Setup::new("setup-no-git");
    let p = t.user.join("plain");
    fs::create_dir_all(&p).unwrap();
    for args in [&["init"][..], &["init", "--claude"], &["init", "--codex"]] {
        let o = t.saqta(&p, args);
        assert_eq!(o.status.code(), Some(125));
        assert_eq!(
            err(&o),
            format!(
                "saqta: {} isn't in a git repository. Run git init there first, then saqta init again.\n",
                p.display()
            )
        );
        assert!(o.stdout.is_empty());
        assert_eq!(fs::read_dir(&p).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&t.home).unwrap().count(), 0, "no store either");
    }
    // The advice works.
    t.project("plain");
    assert_success(&t.saqta(&p, &["init"]));
}

#[test]
fn init_refuses_a_project_on_another_filesystem() {
    let t = Setup::new("setup-filesystem");
    let p = t.project("project");
    let before = tree_hash(&p);
    for args in [&["init"][..], &["init", "--codex"]] {
        let mut c = t.s.saqta(args);
        c.current_dir(&p).env("SAQTA_TEST_OTHER_FILESYSTEM", &p);
        let o = run(c);
        assert_eq!(o.status.code(), Some(125));
        assert_eq!(
            err(&o),
            format!(
                "saqta: {} is on another filesystem than Saqta's store, {}. Undo across filesystems isn't safe yet: a file with two names can end up only in the store (planned for a later version). Keep projects under ~ (in WSL, not under /mnt/c).\n",
                p.display(),
                t.home.display()
            )
        );
        assert_tree(&before, &p);
        assert_eq!(fs::read_dir(&t.home).unwrap().count(), 0);
    }
    // Uninstall isn't in the way of leaving such a place.
    assert_success(&t.saqta(&p, &["init"]));
    let mut c = t.s.saqta(&["uninstall"]);
    c.current_dir(&p).env("SAQTA_TEST_OTHER_FILESYSTEM", &p);
    assert_success(&run(c));
    assert!(!settings(&p).exists());

    // A real second filesystem, only looked at: init refuses before it
    // writes anything.
    use std::os::unix::fs::MetadataExt;
    let device = |p: &Path| fs::metadata(p).map(|m| m.dev()).ok();
    let Some(shm) = device(Path::new("/dev/shm")).filter(|d| Some(*d) != device(&t.user)) else {
        println!("SKIP: /dev/shm isn't another filesystem");
        return;
    };
    assert_ne!(Some(shm), device(&t.user));
    let o = t.saqta(&p, &["init", "/dev/shm"]);
    assert_eq!(o.status.code(), Some(125));
    assert!(
        err(&o).starts_with("saqta: /dev/shm is on another filesystem than Saqta's store"),
        "{}",
        err(&o)
    );
}

/// Claude Code runs no hook where this is true.
const HOOKS: &str = "disableAllHooks";
const ORIGINAL: &str = "{ \"model\" : \"x\",\n\n\"env\": {} }";

fn write(file: &Path, text: &str) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}
fn shared(p: &Path) -> PathBuf {
    p.join(".claude/settings.json")
}
/// Make this binary's setup of `p` the one that alpha.1 and alpha.2 wrote:
/// the same without the setting that keeps hooks on, in the file and in the
/// receipt.
fn as_alpha_2(t: &Setup, p: &Path) {
    let mut v = read_settings(p);
    v.as_object_mut().unwrap().remove(HOOKS);
    let bytes = serde_json::to_vec_pretty(&v).unwrap();
    let bytes = [bytes, b"\n".to_vec()].concat();
    fs::write(settings(p), &bytes).unwrap();
    let registry = t.home.join("claude-installs.json");
    let mut rows: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
    let path = encoded_path(&settings(p));
    let changes = rows.as_array_mut().unwrap().iter_mut();
    let change = changes
        .flat_map(|row| row["changes"].as_array_mut().unwrap())
        .find(|change| change["path"] == path)
        .unwrap();
    change["after"] = serde_json::json!(bytes);
    fs::write(&registry, rows.to_string()).unwrap();
}
/// The refusal for a project whose own settings turn hooks off.
fn hooks_refusal(p: &Path) -> String {
    format!(
        "saqta: {} already sets disableAllHooks to true. Saqta needs hooks to tell Claude's commands from yours. Remove that setting, then run saqta init again\n",
        settings(p).display()
    )
}
/// Doctor's lines about Claude Code's env: status and advice.
fn env_checks(t: &Setup, p: &Path) -> Vec<(String, String)> {
    let o = t.saqta(p, &["doctor", "--json"]);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let text = |check: &Value, key: &str| check[key].as_str().unwrap().to_owned();
    v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["name"] == "Claude Code env")
        .map(|c| (text(c, "status"), text(c, "advice")))
        .collect()
}

/// The project's own file wins over the shared and the personal one, so false
/// there keeps hooks on. Uninstall returns the exact bytes.
#[test]
fn init_keeps_claude_codes_hooks_on() {
    for all in [false, true] {
        let t = Setup::new("setup-hooks-on");
        let (empty, other) = (t.project("empty"), t.project("other"));
        write(&settings(&other), ORIGINAL);
        for p in [&empty, &other] {
            let o = t.saqta(p, &["init"]);
            assert_success(&o);
            assert!(!out(&o).contains(HOOKS), "{}", out(&o));
            assert_eq!(read_settings(p)[HOOKS], false);
            assert_eq!(settings_check(&t, p).0, "ok");
            let again = out(&t.saqta(p, &["init"]));
            assert!(again.starts_with("Already configured"), "{again}");
        }
        assert_eq!(read_settings(&other)["model"], "x");
        if all {
            assert_success(&t.saqta(&t.user, &["uninstall", "--all"]));
        } else {
            for p in [&empty, &other] {
                assert_success(&t.saqta(p, &["uninstall"]));
            }
        }
        assert!(!settings(&empty).exists());
        assert_eq!(fs::read_to_string(settings(&other)).unwrap(), ORIGINAL);
    }
}

/// After an edit, uninstall takes out only what is Saqta's.
#[test]
fn uninstall_takes_the_hooks_setting_out_of_edited_settings() {
    let t = Setup::new("setup-hooks-edited");
    let p = t.project("project");
    assert_success(&t.saqta(&p, &["init"]));
    let mut v = read_settings(&p);
    assert_eq!(v[HOOKS], false);
    v["model"] = "y".into();
    fs::write(settings(&p), v.to_string()).unwrap();
    assert_success(&t.saqta(&p, &["uninstall"]));
    assert_eq!(read_settings(&p), serde_json::json!({"model": "y"}));
}

#[test]
fn init_refuses_settings_that_turn_hooks_off() {
    let t = Setup::new("setup-hooks-refused");
    let p = t.project("project");
    write(&settings(&p), "{\"disableAllHooks\": true}\n");
    let project = tree_hash(&p);
    let o = t.saqta(&p, &["init"]);
    assert_eq!(o.status.code(), Some(125));
    assert_eq!(err(&o), hooks_refusal(&p));
    assert_eq!(out(&o), "");
    assert_tree(&project, &p);
    assert!(!t.script().exists() && !t.home.join("claude-installs.json").exists());
}

/// The person may turn hooks off for all projects, or a team for this one.
/// Saqta's setting wins here, and init says what that means.
#[test]
fn init_says_when_it_overrides_a_file_that_turns_hooks_off() {
    let t = Setup::new("setup-hooks-overridden");
    let personal = t.user.join(".claude/settings.json");
    let (on, off) = (
        "{\"disableAllHooks\": false}\n",
        "{\"disableAllHooks\": true}\n",
    );
    // What each file says, and which of them had the say before.
    for (name, team, person, named) in [
        ("team", Some(off), None, Some("team")),
        ("person", None, Some(off), Some("person")),
        ("both", Some(off), Some(off), Some("team")),
        ("team-on", Some(on), Some(off), None),
    ] {
        let p = t.project(name);
        let _ = fs::remove_file(&personal);
        for (file, text) in [(shared(&p), team), (personal.clone(), person)] {
            if let Some(text) = text {
                write(&file, text);
            }
        }
        let o = t.saqta(&p, &["init"]);
        assert_success(&o);
        assert_eq!(read_settings(&p)[HOOKS], false);
        assert_eq!(settings_check(&t, &p).0, "ok");
        let file = match named {
            Some("team") => shared(&p),
            _ => personal.clone(),
        };
        let line = format!(
            "{} turns hooks off (disableAllHooks), but Saqta needs them: all hooks run in this project now, your own included.",
            file.display()
        );
        let lines: Vec<String> = out(&o).lines().map(str::to_owned).collect();
        let said: Vec<_> = lines.iter().filter(|l| l.contains(HOOKS)).collect();
        assert_eq!(said, named.map(|_| &line).into_iter().collect::<Vec<_>>());
        for (file, text) in [(shared(&p), team), (personal.clone(), person)] {
            assert_eq!(fs::read_to_string(file).ok().as_deref(), text, "{name}");
        }
    }
}

/// False that was there before Saqta is the person's.
#[test]
fn guard_uninstall_leaves_a_persons_own_hooks_setting() {
    let t = Setup::new("setup-hooks-own");
    let p = t.project("project");
    let original = "{ \"disableAllHooks\" : false }";
    write(&settings(&p), original);
    // Without Saqta's entries beside it, it isn't Saqta's.
    let o = t.saqta(&p, &["uninstall"]);
    assert!(out(&o).contains("No Saqta installation"), "{}", out(&o));
    assert_success(&t.saqta(&p, &["init"]));
    assert_success(&t.saqta(&p, &["uninstall"]));
    assert_eq!(fs::read_to_string(settings(&p)).unwrap(), original);
    // Nor after an edit, or when the person added it to an older setup.
    assert_success(&t.saqta(&p, &["init"]));
    let mut v = read_settings(&p);
    v["model"] = "y".into();
    fs::write(settings(&p), v.to_string()).unwrap();
    assert_success(&t.saqta(&p, &["uninstall"]));
    let left = serde_json::json!({"disableAllHooks": false, "model": "y"});
    assert_eq!(read_settings(&p), left);
    fs::remove_file(settings(&p)).unwrap();
    assert_success(&t.saqta(&p, &["init"]));
    as_alpha_2(&t, &p);
    let mut v = read_settings(&p);
    v[HOOKS] = false.into();
    fs::write(settings(&p), v.to_string()).unwrap();
    let o = t.saqta(&p, &["init"]);
    assert!(out(&o).starts_with("Already configured"), "{}", out(&o));
    assert_success(&t.saqta(&p, &["uninstall"]));
    assert_eq!(
        read_settings(&p),
        serde_json::json!({"disableAllHooks": false})
    );
}

/// How people on alpha.1 and alpha.2 get the setting: doctor fails, and init
/// repairs. Uninstall still returns the bytes from before the first init.
#[test]
fn init_adds_the_hooks_setting_to_an_older_setup() {
    let t = Setup::new("setup-hooks-older");
    let p = t.project("project");
    write(&settings(&p), ORIGINAL);
    assert_success(&t.saqta(&p, &["init"]));
    as_alpha_2(&t, &p);
    let (status, advice) = settings_check(&t, &p);
    assert_eq!(status, "fail");
    assert!(
        advice.ends_with("; disableAllHooks missing; run saqta init"),
        "{advice}"
    );
    let status = out(&t.saqta(&p, &["status"]));
    assert!(status.contains("; disableAllHooks missing\n"), "{status}");
    let o = t.saqta(&p, &["init"]);
    assert_success(&o);
    assert_line(
        &o,
        &format!(
            "Repairing {}: out of date: disableAllHooks missing",
            p.display()
        ),
    );
    assert_eq!(read_settings(&p)[HOOKS], false);
    assert_eq!(settings_check(&t, &p).0, "ok");
    assert_success(&t.saqta(&p, &["uninstall"]));
    assert_eq!(fs::read_to_string(settings(&p)).unwrap(), ORIGINAL);
}

/// Nobody has to repair a setup before removing it.
#[test]
fn guard_an_older_setup_is_removed_byte_for_byte() {
    for all in [false, true] {
        let t = Setup::new("setup-hooks-older-exact");
        let (p, empty) = (t.project("project"), t.project("empty"));
        write(&settings(&p), ORIGINAL);
        let lines = fs::read(exclude(&p)).unwrap();
        for project in [&p, &empty] {
            assert_success(&t.saqta(project, &["init"]));
            as_alpha_2(&t, project);
        }
        if all {
            assert_success(&t.saqta(&t.user, &["uninstall", "--all"]));
        } else {
            for project in [&p, &empty] {
                assert_success(&t.saqta(project, &["uninstall"]));
            }
        }
        assert_eq!(fs::read_to_string(settings(&p)).unwrap(), ORIGINAL);
        assert_eq!(fs::read(exclude(&p)).unwrap(), lines);
        assert!(!settings(&empty).exists());
    }
}

/// The person turned hooks off after init, in the file that wins.
#[test]
fn doctor_says_that_hooks_are_off() {
    let t = Setup::new("setup-hooks-off");
    let p = t.project("project");
    assert_success(&t.saqta(&p, &["init"]));
    let mut v = read_settings(&p);
    v[HOOKS] = true.into();
    fs::write(settings(&p), v.to_string()).unwrap();
    let (status, advice) = settings_check(&t, &p);
    assert_eq!(status, "fail");
    let end = format!(
        "; disableAllHooks is true, so Claude Code runs no hooks. Remove that setting from {}, then run saqta init",
        settings(&p).display()
    );
    assert!(advice.ends_with(&end), "{advice}");
    let before = tree_hash(&p);
    let o = t.saqta(&p, &["init"]);
    assert_eq!(err(&o), hooks_refusal(&p));
    assert_tree(&before, &p);
    // What the advice says works.
    v.as_object_mut().unwrap().remove(HOOKS);
    fs::write(settings(&p), v.to_string()).unwrap();
    assert_success(&t.saqta(&p, &["init"]));
    assert_eq!(settings_check(&t, &p).0, "ok");
    assert_success(&t.saqta(&p, &["uninstall"]));
    assert!(!settings(&p).exists());
}

/// A copy has the setting without a receipt, or an older setup without it.
#[test]
fn a_copied_project_keeps_hooks_on_and_gives_them_back() {
    let t = Setup::new("setup-hooks-copied");
    let p = t.project("project");
    write(&settings(&p), "{\"model\": \"x\"}\n");
    assert_success(&t.saqta(&p, &["init"]));
    let copy = |name: &str| {
        let to = t.user.join(name);
        let mut cp = t.s.command("cp");
        cp.arg("-a").arg(&p).arg(&to);
        assert_success(&run(cp));
        to
    };
    let [set_up, only_removed] = ["set-up", "only-removed"].map(&copy);
    as_alpha_2(&t, &p);
    let older = copy("older");
    let o = t.saqta(&set_up, &["init"]);
    assert_success(&o);
    assert!(!out(&o).contains("Repairing"), "{}", out(&o));
    let o = t.saqta(&older, &["init"]);
    assert_success(&o);
    assert_line(
        &o,
        &format!(
            "Repairing {}: out of date: disableAllHooks missing",
            older.display()
        ),
    );
    for project in [&set_up, &only_removed, &older] {
        assert_eq!(read_settings(project)[HOOKS], false);
        assert_success(&t.saqta(project, &["uninstall"]));
        assert_eq!(read_settings(project), serde_json::json!({"model": "x"}));
    }
}

/// Claude Code gives its commands the `env` of its settings files, so that can
/// turn Saqta off. Doctor names the file that has the say.
#[test]
fn doctor_warns_about_an_env_that_turns_saqta_off() {
    let t = Setup::new("setup-env");
    let p = t.project("project");
    let personal = t.user.join(".claude/settings.json");
    // Before init there is nothing to turn off.
    write(&personal, r#"{"env":{"SAQTA_OFF":"1"}}"#);
    assert_eq!(env_checks(&t, &p), []);
    assert_success(&t.saqta(&p, &["init"]));
    let local = fs::read(settings(&p)).unwrap();
    let off = |file: &Path| {
        let advice = format!(
            "SAQTA_OFF=1 in {}, so Saqta is off in Claude Code here: commands run without it and its hooks do nothing. To turn it on again, remove that setting",
            file.display()
        );
        ("warn".to_owned(), advice)
    };
    let rules = |file: &Path| {
        let advice = format!(
            "SAQTA_RULES=off in {}, so the rules R1 to R7 are off in Claude Code here: Saqta keeps old versions for undo, but stops nothing and puts nothing back. To turn it on again, remove that setting",
            file.display()
        );
        ("warn".to_owned(), advice)
    };
    assert_eq!(env_checks(&t, &p), [off(&personal)]);
    fs::remove_file(&personal).unwrap();
    for file in [&settings(&p), &shared(&p), &personal] {
        for (env, expected) in [
            (r#"{"SAQTA_OFF":"1"}"#, vec![off(file)]),
            (r#"{"SAQTA_OFF":1}"#, vec![off(file)]),
            (r#"{"SAQTA_RULES":"off"}"#, vec![rules(file)]),
            (
                r#"{"SAQTA_OFF":"1","SAQTA_RULES":"off"}"#,
                vec![off(file), rules(file)],
            ),
            // Saqta honors no other value.
            (r#"{"SAQTA_OFF":"yes","SAQTA_RULES":"0"}"#, vec![]),
        ] {
            let mut v: Value = if file == &settings(&p) {
                serde_json::from_slice(&local).unwrap()
            } else {
                serde_json::json!({"env": {}})
            };
            let env: Value = serde_json::from_str(env).unwrap();
            for (name, value) in env.as_object().unwrap() {
                v["env"][name] = value.clone();
            }
            write(file, &v.to_string());
            assert_eq!(env_checks(&t, &p), expected, "{v}");
            assert_eq!(settings_check(&t, &p).0, "ok", "{v}");
        }
        if file == &settings(&p) {
            fs::write(file, &local).unwrap();
        } else {
            fs::remove_file(file).unwrap();
        }
    }
    // The project's own file wins over the shared one, and that one over the
    // person's.
    write(&shared(&p), r#"{"env":{"SAQTA_OFF":"1"}}"#);
    write(
        &personal,
        r#"{"env":{"SAQTA_OFF":"0","SAQTA_RULES":"off"}}"#,
    );
    assert_eq!(env_checks(&t, &p), [off(&shared(&p)), rules(&personal)]);
    let mut v: Value = serde_json::from_slice(&local).unwrap();
    v["env"]["SAQTA_OFF"] = "0".into();
    fs::write(settings(&p), v.to_string()).unwrap();
    assert_eq!(env_checks(&t, &p), [rules(&personal)]);
    // A file that can't be read has no say, and is no failure of doctor's.
    fs::write(shared(&p), "not json\n").unwrap();
    fs::remove_file(&personal).unwrap();
    fs::create_dir(&personal).unwrap();
    assert_eq!(env_checks(&t, &p), []);
    assert_eq!(settings_check(&t, &p).0, "ok");
}
