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
        fs::copy(BIN, &p).unwrap();
        p
    }
}
fn settings(p: &Path) -> PathBuf {
    p.join(".claude/settings.local.json")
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
        "Refused {} (Claude Code): {} changed ambiguously; retained all versions; review before uninstall",
        refusing.display(),
        settings(refusing).display()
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
            out(&o).starts_with(&format!("Repairing {}: ", project.display())),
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
    let o = t.saqta(&other, &["init"]);
    assert_eq!(o.status.code(), Some(125), "a missing file is refused");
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
    assert!(out(&o).starts_with("Repairing "), "{}", out(&o));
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
    let reason = format!(
        "saqta: {} changed ambiguously; retained all versions; review before uninstall\n",
        settings(&p).display()
    );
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
