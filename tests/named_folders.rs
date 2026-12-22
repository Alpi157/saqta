//! A file that git tracks is not "rebuilt by tools" because of its folder's
//! name (decision 0061). Each command here touches nothing outside the named
//! folder unless the test says so: such a command used to go unassessed.
mod common;
use common::*;
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Output, Stdio},
};

const MINE: &str = "my edit\n";
const PIPELINE: &str = "build/ci/pipeline.yml";

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}
fn git(s: &Sandbox, p: &Path, args: &[&str]) {
    let mut c = s.command("/usr/bin/git");
    c.current_dir(p).arg("--no-optional-locks").args(args);
    assert_success(&run(c));
}
fn write(p: &Path, name: &str, text: &str) {
    let file = p.join(name);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}
fn read(p: &Path, name: &str) -> String {
    fs::read_to_string(p.join(name)).unwrap_or_else(|e| format!("{name}: {e}"))
}
fn commit(s: &Sandbox, p: &Path) {
    git(s, p, &["add", "-f", "."]);
    git(s, p, &["commit", "-qm", "all"]);
}
/// A repository with files that git tracks in build and dist, and the
/// production rules on.
fn fixture(name: &str) -> (Sandbox, PathBuf) {
    let (mut s, p) = capture_fixture(name);
    s.env.remove(OsStr::new("SAQTA_RULES"));
    git(&s, &p, &["init", "-q", "-b", "main"]);
    git(&s, &p, &["config", "user.name", "Saqta"]);
    git(&s, &p, &["config", "user.email", "saqta@example.invalid"]);
    for file in ["src/m.rs", PIPELINE, "dist/app.js"] {
        write(&p, file, "committed\n");
    }
    commit(&s, &p);
    (s, p)
}
/// The agent runs `text` in one session.
fn agent(s: &Sandbox, p: &Path, text: &str) -> Output {
    let mut c = s.saqta(&["exec", "--session", "one", "-c", text]);
    c.current_dir(p);
    run(c)
}
fn record(s: &Sandbox) -> Value {
    shown(s, last_id(s))
}
#[track_caller]
fn held(s: &Sandbox, o: &Output, rule: &str) {
    assert_eq!(o.status.code(), Some(77), "{}", err(o));
    assert_eq!(record(s)["hold_rule"], rule, "{}", err(o));
    assert!(err(o).lines().count() <= 5, "{}", err(o));
}
#[track_caller]
fn silent(o: &Output) {
    assert_success(o);
    assert_eq!(err(o), "");
}
fn store(s: &Sandbox) -> PathBuf {
    PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")])
}
/// What a cleanup collects once command `id` is `days` days old: the paths,
/// without the project folder.
fn collected(s: &Sandbox, p: &Path, id: u64, days: u64) -> Vec<String> {
    let file = store(s).join(format!("cmd/{id}/meta"));
    let mut meta: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    meta["start_ns"] = json!(now.as_nanos() as u64 - days * 86_400_000_000_000);
    fs::write(&file, serde_json::to_vec(&meta).unwrap()).unwrap();
    // The newest three commands are never collected.
    let mut plain = s.saqta(&["exec", "-c", "true"]);
    plain.current_dir(p);
    assert_success(&run(plain));
    for _ in 0..2 {
        assert_success(&agent(s, p, "true"));
    }
    let o = run(s.saqta(&["gc", "--json"]));
    assert_success(&o);
    let report: Value = serde_json::from_slice(&o.stdout).unwrap();
    let project = format!("{}/", encoded_path(p));
    let mut paths: Vec<String> = report["collections"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["id"] == id && c["kind"] == "regenerable")
        .flat_map(|c| c["paths"].as_array().unwrap())
        .map(|path| path.as_str().unwrap().replace(&project, ""))
        .collect();
    paths.sort();
    paths
}

#[test]
fn a_tracked_file_keeps_the_persons_edit() {
    let (s, p) = fixture("named-r2");
    write(&p, PIPELINE, MINE);
    held(
        &s,
        &agent(&s, &p, &format!("git checkout -- {PIPELINE}")),
        "R2",
    );
    assert_eq!(read(&p, PIPELINE), MINE);

    let (s, p) = fixture("named-r2-ignored");
    write(&p, ".gitignore", "build/\n");
    commit(&s, &p);
    write(&p, PIPELINE, MINE);
    held(
        &s,
        &agent(&s, &p, &format!("git checkout -- {PIPELINE}")),
        "R2",
    );
    assert_eq!(read(&p, PIPELINE), MINE);
}

/// A tracked file can have the name itself.
#[test]
fn a_tracked_script_named_build_keeps_the_persons_edit() {
    let (s, p) = fixture("named-script");
    write(&p, "bin/build", "#!/bin/sh\n");
    commit(&s, &p);
    write(&p, "bin/build", MINE);
    held(&s, &agent(&s, &p, "rm bin/build"), "R2");
    assert_eq!(read(&p, "bin/build"), MINE);
}

#[test]
fn a_tracked_precious_file_is_put_back() {
    let (s, p) = fixture("named-r4");
    write(&p, "dist/server.key", "committed\n");
    commit(&s, &p);
    // R2 speaks first for an edit that git doesn't have.
    write(&p, "dist/server.key", MINE);
    held(&s, &agent(&s, &p, "rm dist/server.key"), "R2");
    assert_eq!(read(&p, "dist/server.key"), MINE);
    // New content is no revert, so only R4 speaks for it.
    held(&s, &agent(&s, &p, "echo agent > dist/server.key"), "R4");
    assert_eq!(read(&p, "dist/server.key"), MINE);
}

#[test]
fn overwriting_the_persons_edit_is_announced() {
    let (mut s, p) = fixture("named-notice");
    write(&p, "dist/app.js", MINE);
    let o = agent(&s, &p, "echo agent > dist/app.js");
    assert_success(&o);
    assert_eq!(
        err(&o),
        "[saqta 1] kept the old version of 1 file (undo: saqta undo 1)\n"
    );
    // Saqta can't keep a copy of the next version, and says so.
    write(&p, "dist/app.js", MINE);
    s.env.insert("SAQTA_MAX_COPY".into(), "1".into());
    let o = agent(&s, &p, "echo agent > dist/app.js");
    assert_success(&o);
    assert!(err(&o).contains("not keep"), "{}", err(&o));
}

/// Git no longer tracks the file when the command deletes it.
#[test]
fn a_file_tracked_before_the_command_counts() {
    let (s, p) = fixture("named-index-first");
    write(&p, "dist/app.js", MINE);
    let o = agent(&s, &p, "git rm -q --cached dist/app.js && rm dist/app.js");
    held(&s, &o, "R2");
    assert_eq!(read(&p, "dist/app.js"), MINE);
}

/// A linked worktree's index is in the main repository's .git folder.
#[test]
fn a_linked_worktree_counts_too() {
    let (s, p) = fixture("named-worktree");
    git(&s, &p, &["worktree", "add", "-q", "../wt", "-b", "wt"]);
    let wt = p.parent().unwrap().join("wt");
    write(&wt, PIPELINE, MINE);
    held(&s, &agent(&s, &wt, &format!("rm {PIPELINE}")), "R2");
    assert_eq!(read(&wt, PIPELINE), MINE);
    write(&wt, "dist/app.js", MINE);
    // Committed too, so that not even HEAD has the file any more.
    let o = agent(
        &s,
        &wt,
        "git rm -q --cached dist/app.js && git commit -qm gone && rm dist/app.js",
    );
    held(&s, &o, "R2");
    assert_eq!(read(&wt, "dist/app.js"), MINE);
}

/// A repository inside a named folder has its own edits. The one around the
/// folder answers only for what it tracks itself.
#[test]
fn a_repository_inside_changes_nothing_around_it() {
    let (s, p) = fixture("named-inside");
    git(&s, &p, &["clone", "-q", ".", "target"]);
    git(&s, &p, &["clone", "-q", ".", "dist/lib"]);
    for file in ["target/src/m.rs", "dist/lib/src/m.rs", "dist/app.js"] {
        write(&p, file, MINE);
    }
    let o = agent(
        &s,
        &p,
        "rm target/src/m.rs; rm -rf dist/lib target; git checkout -- dist/app.js",
    );
    held(&s, &o, "R2");
    assert!(!p.join("target").exists() && !p.join("dist/lib").exists());
    assert_eq!(read(&p, "dist/app.js"), MINE);
}

/// A file keeps being the person's when the command renames it first.
#[test]
fn a_renamed_tracked_file_counts() {
    for (name, file, command) in [
        (
            "inside",
            "dist/app.js",
            "mv dist/app.js dist/b.js && rm dist/b.js",
        ),
        ("out", "dist/app.js", "mv dist/app.js old.js && rm old.js"),
        ("in", "src/m.rs", "mv src/m.rs build/m.rs && rm build/m.rs"),
        ("above", "web/dist/a.js", "mv web web2 && rm -r web2"),
        (
            "folder",
            PIPELINE,
            "mv build/ci build/old && rm -r build/old",
        ),
    ] {
        let (s, p) = fixture(&format!("named-renamed-{name}"));
        write(&p, "web/dist/a.js", "committed\n");
        commit(&s, &p);
        write(&p, file, MINE);
        held(&s, &agent(&s, &p, command), "R2");
        assert_eq!(read(&p, file), MINE, "{name}");
    }
}

#[test]
fn a_branch_file_below_git_is_gits_database() {
    let (s, p) = fixture("named-branch");
    git(&s, &p, &["branch", "build/x"]);
    let file = ".git/refs/heads/build/x";
    let before = read(&p, file);
    held(&s, &agent(&s, &p, &format!("rm {file}")), "R5");
    assert_eq!(read(&p, file), before);
}

/// R1 stops the command for the logs. What it puts back has the person's
/// edit in dist too, and not the clean file that git has.
#[test]
fn a_stopped_command_gets_the_edit_back_too() {
    let (s, p) = fixture("named-r1");
    write(&p, "dist/clean.js", "committed\n");
    commit(&s, &p);
    write(&p, "dist/app.js", MINE);
    for i in 0..201 {
        write(&p, &format!("logs/{i:03}"), "log\n");
    }
    let o = agent(&s, &p, "rm dist/app.js dist/clean.js; rm -r logs; sleep 5");
    held(&s, &o, "R1");
    assert_eq!(read(&p, "dist/app.js"), MINE);
    assert!(!p.join("dist/clean.js").exists());
    assert_eq!(fs::read_dir(p.join("logs")).unwrap().count(), 201);
}

#[test]
fn cleanup_keeps_the_tracked_copy_and_collects_the_untracked_one() {
    let (s, p) = fixture("named-gc");
    // The tag changes nothing for a tracked file in a named folder.
    write(
        &p,
        "dist/CACHEDIR.TAG",
        "Signature: 8a477f597d28d172789f06886806bc55\n",
    );
    write(&p, "dist/app.js", MINE);
    write(&p, "dist/untracked.js", "output\n");
    let o = agent(
        &s,
        &p,
        "echo agent > dist/app.js; echo agent > dist/untracked.js",
    );
    assert_success(&o);
    assert_eq!(collected(&s, &p, 1, 2), ["dist/untracked.js"]);
    assert_success(&undo(&s, 1));
    assert_eq!(read(&p, "dist/app.js"), MINE);
}

/// The person's own commands meet no rules, but their old versions stay as
/// long as any other.
#[test]
fn cleanup_keeps_the_copy_of_the_persons_own_command() {
    let (s, p) = fixture("named-gc-person");
    write(&p, "dist/x.js", "output\n");
    write(&p, "dist/app.js", MINE);
    // How Claude Code starts a `!` command.
    let mut c = s.saqta(&[
        "__claude-shell",
        "git rm -q --cached dist/app.js; echo new > dist/app.js; echo new > dist/x.js",
    ]);
    c.current_dir(&p).env("CLAUDE_CODE_SESSION_ID", "one");
    silent(&run(c));
    assert_eq!(record(&s)["meta"]["origin"], "person");
    assert_eq!(collected(&s, &p, 1, 2), ["dist/x.js"]);
}

/// The release's own record keeps the person's version as the hold did.
#[test]
fn cleanup_keeps_what_a_release_replaced() {
    let (mut s, p) = fixture("named-gc-release");
    write(&p, PIPELINE, MINE);
    held(&s, &agent(&s, &p, &format!("rm {PIPELINE}")), "R2");
    write(
        &PathBuf::from(&s.env[OsStr::new("HOME")]),
        ".config/saqta/config.toml",
        "release_without_terminal = true\n",
    );
    s.env.remove(OsStr::new("SAQTA_SUPERVISED"));
    assert_success(&run(s.saqta(&["release", "1"])));
    assert!(!p.join(PIPELINE).exists());
    assert!(collected(&s, &p, 2, 2).is_empty());
    assert_success(&undo(&s, 2));
    assert_eq!(read(&p, PIPELINE), MINE);
}

fn hook(s: &Sandbox, p: &Path, agent: &str, input: &Value) {
    let mut c = s.saqta(&["hook", agent]);
    c.current_dir(p)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c.spawn().unwrap();
    let bytes = serde_json::to_vec(input).unwrap();
    child.stdin.take().unwrap().write_all(&bytes).unwrap();
    let o = child.wait_with_output().unwrap();
    assert_success(&o);
    assert_eq!(o.stdout, b"", "{}", String::from_utf8_lossy(&o.stdout));
}

#[test]
fn cleanup_keeps_the_copy_of_a_claude_edit() {
    for (file, expected) in [("dist/app.js", vec![]), ("dist/x.js", vec!["dist/x.js"])] {
        let (s, p) = fixture("named-claude");
        write(&p, file, MINE);
        let event = |name: &str| {
            json!({
                "session_id": "one", "cwd": p, "hook_event_name": name, "tool_name": "Edit",
                "tool_use_id": "t1", "transcript_path": p.join("none.jsonl"),
                "tool_input": {"file_path": p.join(file), "old_string": "my", "new_string": "its"},
                "tool_response": {"filePath": p.join(file), "originalFile": MINE},
            })
        };
        hook(&s, &p, "claude", &event("PreToolUse"));
        write(&p, file, "its edit\n");
        hook(&s, &p, "claude", &event("PostToolUse"));
        assert_eq!(shown(&s, 1)["effects"].as_array().unwrap().len(), 1);
        assert_eq!(collected(&s, &p, 1, 2), expected);
    }
}

#[test]
fn cleanup_keeps_the_copy_of_a_codex_patch() {
    let (s, p) = fixture("named-codex");
    write(&p, "dist/app.js", MINE);
    write(&p, "dist/x.js", "output\n");
    let patch = "*** Begin Patch\n*** Update File: dist/app.js\n@@\n-my edit\n+its\n*** Update File: dist/x.js\n@@\n-output\n+its\n*** End Patch\n";
    let event = |name: &str| {
        json!({
            "session_id": "one", "cwd": p, "hook_event_name": name, "tool_name": "apply_patch",
            "tool_use_id": "t1", "tool_input": {"command": patch},
        })
    };
    hook(&s, &p, "codex", &event("PreToolUse"));
    write(&p, "dist/app.js", "its\n");
    write(&p, "dist/x.js", "its\n");
    hook(&s, &p, "codex", &event("PostToolUse"));
    assert_eq!(shown(&s, 1)["effects"].as_array().unwrap().len(), 2);
    assert_eq!(collected(&s, &p, 1, 2), ["dist/x.js"]);
}

/// The git processes that Saqta ran, by their subcommand and what follows.
fn queries(s: &Sandbox, p: &Path, text: &str) -> Vec<String> {
    let log = s.dir.join("git-trace");
    let home = PathBuf::from(&s.env[OsStr::new("HOME")]);
    fs::write(
        home.join(".gitconfig"),
        format!(
            "[trace2]\n\tnormalTarget = {}\n\tnormalBrief = true\n",
            log.display()
        ),
    )
    .unwrap();
    let _ = fs::remove_file(&log);
    silent(&agent(s, p, text));
    let log = fs::read_to_string(&log).unwrap_or_default();
    log.lines()
        .filter(|l| l.starts_with("start "))
        .map(|l| l.split_once("protocol.allow=never ").unwrap().1.to_owned())
        .collect()
}

/// One limited query, however many named folders the command touches. None
/// when it touches no such folder, and none beside a full look at the index.
#[test]
fn named_folders_cost_one_limited_query() {
    let (s, p) = fixture("named-queries");
    let fill = || {
        for i in 0..150 {
            write(&p, &format!("pkg{i}/__pycache__/m.pyc"), "x");
        }
        write(&p, "node_modules/a/index.js", "x");
        write(&p, "target/debug/out", "x");
    };
    fill();
    let limited = queries(&s, &p, "rm -rf pkg*/__pycache__ node_modules target");
    assert_eq!(limited.len(), 1, "{limited:?}");
    assert!(limited[0].starts_with("ls-files"), "{limited:?}");
    assert!(limited[0].contains("__pycache__"), "{limited:?}");

    assert_eq!(queries(&s, &p, "cat src/m.rs > /dev/null").len(), 0);

    // An ordinary file first: that loads the whole index anyway.
    let ordinary = queries(&s, &p, "touch new && rm new; rm src/m.rs");
    git(&s, &p, &["checkout", "--", "src/m.rs"]);
    fill();
    let both = queries(&s, &p, "rm src/m.rs; rm -rf node_modules target");
    assert_eq!(both.len(), ordinary.len(), "{both:?}");
    assert!(!both.iter().any(|q| q.contains("__pycache__")), "{both:?}");
}

/// Guard: the agent's own output in a tracked dist is the agent's.
#[test]
fn guard_the_agent_can_discard_its_own_output() {
    let (s, p) = fixture("named-own");
    silent(&agent(&s, &p, "echo agent > dist/app.js"));
    silent(&agent(&s, &p, "git checkout -- dist"));
    assert_eq!(read(&p, "dist/app.js"), "committed\n");
}

/// Guard: a new project has no .gitignore yet.
#[test]
fn guard_untracked_output_stays_silent() {
    let (s, p) = fixture("named-node-modules");
    for i in 0..300 {
        write(&p, &format!("node_modules/p{i}/index.js"), "x");
    }
    silent(&agent(&s, &p, "rm -rf node_modules"));
    assert!(!p.join("node_modules").exists());
}

/// Guard: CMake clones into build/_deps, pip into .venv/src. Such a clone
/// goes with the folder, with its own .git and whatever was changed in it.
#[test]
fn guard_a_clone_inside_a_named_folder_goes_with_it() {
    let (s, p) = fixture("named-clone");
    for (clone, edited) in [("build/_deps/lib", true), (".venv/src/lib", false)] {
        fs::create_dir_all(p.join(clone).parent().unwrap()).unwrap();
        git(&s, &p, &["clone", "-q", ".", clone]);
        if edited {
            write(&p, &format!("{clone}/src/m.rs"), "changed\n");
        }
    }
    silent(&agent(&s, &p, "rm -rf build/_deps .venv"));
    assert!(!p.join("build/_deps").exists() && !p.join(".venv").exists());
}

/// Guard: R1 doesn't count files in named folders, tracked or not.
#[test]
fn guard_a_committed_dist_can_be_rebuilt() {
    let (s, p) = fixture("named-dist");
    let build = |text: &str| {
        for i in 0..300 {
            write(&p, &format!("dist/f{i}.js"), text);
        }
    };
    build("committed\n");
    commit(&s, &p);
    silent(&agent(&s, &p, "rm -rf dist"));
    git(&s, &p, &["checkout", "--", "dist"]);
    // The person rebuilt it and didn't commit that.
    build("rebuilt\n");
    let o = agent(
        &s,
        &p,
        "rm -rf dist; mkdir dist; for i in $(seq 0 299); do echo new > dist/f$i.js; done",
    );
    assert_success(&o);
    assert_eq!(record(&s)["held"], false);
}

/// Guard: a folder that counts only because of its tag stays rebuildable,
/// whatever git tracks there.
#[test]
fn guard_a_tagged_folder_stays_rebuildable() {
    let (s, p) = fixture("named-tag");
    write(
        &p,
        "gen/CACHEDIR.TAG",
        "Signature: 8a477f597d28d172789f06886806bc55\n",
    );
    write(&p, "gen/a.js", "committed\n");
    commit(&s, &p);
    write(&p, "gen/a.js", MINE);
    silent(&agent(&s, &p, "rm gen/a.js"));
}

/// Guard: without the rules, cleanup goes by the name, as before.
#[test]
fn guard_a_command_without_rules_is_cleaned_up_by_name() {
    let (mut s, p) = fixture("named-gc-off");
    s.env.insert("SAQTA_RULES".into(), "off".into());
    write(&p, "dist/app.js", MINE);
    silent(&agent(&s, &p, "echo agent > dist/app.js"));
    assert_eq!(collected(&s, &p, 1, 2), ["dist/app.js"]);
}
