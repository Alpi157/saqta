mod common;
use common::*;
use serde_json::{Value, json};
use std::{
    fs,
    io::{ErrorKind, Write},
    os::unix::process::ExitStatusExt,
    path::Path,
    process::{Child, Command, Output, Stdio},
    time::Duration,
};

fn spawn_hook(s: &Sandbox, off: bool) -> Child {
    let mut c = s.saqta(&["hook", "codex"]);
    if off {
        c.env("SAQTA_OFF", "1");
    }
    c.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn write_hook_input(child: &mut Child, payload: &Value) {
    let result = child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(payload).unwrap());
    // Codex 0.169 ignores BrokenPipe here (codex-rs/hooks/src/engine/command_runner.rs:315-323).
    if let Err(err) = result
        && err.kind() != ErrorKind::BrokenPipe
    {
        panic!("failed to write hook stdin: {err}");
    }
}

fn hook(s: &Sandbox, payload: &Value, off: bool) -> Output {
    let mut child = spawn_hook(s, off);
    write_hook_input(&mut child, payload);
    child.wait_with_output().unwrap()
}
fn payload(tool: &str, event: &str, cwd: &Path, command: &str) -> Value {
    json!({"session_id":"synthetic-session","turn_id":"turn-1","transcript_path":"unused","cwd":cwd,"hook_event_name":event,"model":"synthetic","permission_mode":"default","tool_name":tool,"tool_use_id":"synthetic-call","tool_input":{"command":command}})
}
#[test]
fn hook_rewrite_and_fail_open() {
    let s = Sandbox::new("hooks");
    let v = payload(
        "Bash",
        "PreToolUse",
        &s.dir,
        "printf '%s\\n' 'a$b'\ncat <<'END'\nquote '\\ & ;\nEND\nexit 7",
    );
    let start = std::time::Instant::now();
    let o = hook(&s, &v, false);
    assert_success(&o);
    note(format!("Bash hook elapsed: {:?}", start.elapsed()));
    let result: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(result["hookSpecificOutput"]["permissionDecision"], "allow");
    let rewritten = result["hookSpecificOutput"]["updatedInput"]["command"]
        .as_str()
        .unwrap();
    let mut original = s.command("/bin/bash");
    original.args(["-lc", v["tool_input"]["command"].as_str().unwrap()]);
    let mut wrapped = s.command("/bin/bash");
    wrapped.args(["-lc", rewritten]);
    let a = run(original);
    let b = run(wrapped);
    assert_eq!(
        (a.stdout, a.stderr, a.status.code()),
        (b.stdout, b.stderr, b.status.code())
    );
    let again = payload("Bash", "PreToolUse", &s.dir, rewritten);
    assert!(hook(&s, &again, false).stdout.is_empty());
    assert!(hook(&s, &v, true).stdout.is_empty());
    assert!(
        hook(&s, &payload("unknown", "PreToolUse", &s.dir, "true"), false)
            .stdout
            .is_empty()
    );
    assert_success(&hook(&s, &json!("garbage"), false));
    let home = std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("SAQTA_HOME")]);
    assert!(
        fs::read_to_string(home.join("logs/hook.log"))
            .unwrap()
            .contains("unhandled")
    );
}
#[test]
fn hook_input_write_tolerates_an_early_exit_like_codex() {
    let s = Sandbox::new("hook-early-exit");
    let mut child = spawn_hook(&s, true);
    wait_until(Duration::from_secs(10), || {
        child.try_wait().unwrap().is_some()
    });
    write_hook_input(&mut child, &payload("Bash", "PreToolUse", &s.dir, "true"));
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
}

#[test]
fn patch_add_update_delete_move_and_undo() {
    let (s, p) = capture_fixture("patch");
    for (name, bytes) in [
        ("update", b"old update".as_slice()),
        ("delete", b"old delete"),
        ("move", b"old move"),
        ("destination", b"old destination"),
    ] {
        fs::write(p.join(name), bytes).unwrap();
    }
    let before = tree_hash(&p);
    let patch = "*** Begin Patch\n*** Add File: added\n+new\n*** Update File: update\n@@\n-old update\n+new update\n*** Delete File: delete\n*** Update File: move\n*** Move to: destination\n@@\n-old move\n+new move\n*** End Patch\n";
    let pre = payload("apply_patch", "PreToolUse", &p, patch);
    let o = hook(&s, &pre, false);
    assert_success(&o);
    assert!(o.stdout.is_empty());
    // Tiny applier for this fixture, independent of hook capture.
    for (name, bytes) in [
        ("added", "new"),
        ("update", "new update"),
        ("destination", "new move"),
    ] {
        fs::write(p.join(name), bytes).unwrap();
    }
    for name in ["delete", "move"] {
        fs::remove_file(p.join(name)).unwrap();
    }
    let mut post = pre;
    post["hook_event_name"] = json!("PostToolUse");
    assert_success(&hook(&s, &post, false));
    let id = last_id(&s);
    let shown = shown(&s, id);
    assert_eq!(shown["status"], "finished");
    assert_success(&undo(&s, id));
    assert_tree(&before, &p);
}
// A patch to the store is denied (ADR 0033). A patch whose PostToolUse never
// comes leaves an incomplete command.
#[test]
fn patch_deny_floor_and_missing_post() {
    let s = Sandbox::new("patch-deny");
    let home = std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("SAQTA_HOME")]);
    let path = home.join("keep");
    fs::write(&path, b"secret").unwrap();
    let patch = format!(
        "*** Begin Patch\n*** Delete File: {}\n*** End Patch\n",
        path.display()
    );
    let o = hook(
        &s,
        &payload("apply_patch", "PreToolUse", &s.dir, &patch),
        false,
    );
    assert_success(&o);
    assert_eq!(String::from_utf8(o.stdout).unwrap(), deny_output(&path));
    assert_eq!(commands(&s), 0);
    // A patch to an ordinary file with no PostToolUse stays incomplete.
    fs::write(s.dir.join("ordinary"), b"old").unwrap();
    let patch = "*** Begin Patch\n*** Delete File: ordinary\n*** End Patch\n";
    let o = hook(
        &s,
        &payload("apply_patch", "PreToolUse", &s.dir, patch),
        false,
    );
    assert_success(&o);
    assert!(o.stdout.is_empty());
    let r = shown(&s, last_id(&s));
    assert_eq!(r["status"], "incomplete");
    assert_eq!(r["effects"][0]["op"], "delete");
    assert_ne!(r["effects"][0]["quarantine"], "");
}
fn deny_output(path: &Path) -> String {
    let reason = format!(
        "Saqta protects {}. A person can change it from their own terminal, for example with saqta uninstall --codex.",
        path.to_str().unwrap()
    );
    serde_json::to_string(&json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":reason}})).unwrap()
}
fn commands(s: &Sandbox) -> usize {
    let o = run(s.saqta(&["log", "--json"]));
    assert_success(&o);
    serde_json::from_slice::<Vec<Value>>(&o.stdout)
        .unwrap()
        .len()
}
// ADR 0033: a patch that touches a protected path is denied before anything
// is journaled, whichever header names it.
#[test]
fn patch_to_protected_files_is_denied() {
    let (s, p) = capture_fixture("patch-guard");
    init_project(&s, &p);
    let home = std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("SAQTA_HOME")]);
    let user = std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("HOME")]);
    fs::write(p.join("ordinary"), b"old\n").unwrap();
    fs::write(home.join("keep"), b"secret").unwrap();
    let hooks = fs::read(p.join(".codex/hooks.json")).unwrap();
    let cases = [
        (
            "*** Update File: .codex/hooks.json\n@@\n-{\n+{}\n".to_owned(),
            p.join(".codex/hooks.json"),
        ),
        (
            "*** Update File: ordinary\n*** Move to: .codex/config.toml\n@@\n-old\n+new\n".to_owned(),
            p.join(".codex/config.toml"),
        ),
        (
            format!("*** Add File: {}\n+[features]\n", user.join(".codex/config.toml").display()),
            user.join(".codex/config.toml"),
        ),
        (
            format!("*** Delete File: {}\n", home.join("keep").display()),
            home.join("keep"),
        ),
        (
            "*** Update File: ordinary\n@@\n-old\n+new\n*** Update File: .codex/hooks.json\n@@\n-{\n+{}\n".to_owned(),
            p.join(".codex/hooks.json"),
        ),
    ];
    for (body, protected) in cases {
        let patch = format!("*** Begin Patch\n{body}*** End Patch\n");
        let o = hook(&s, &payload("apply_patch", "PreToolUse", &p, &patch), false);
        assert_success(&o);
        assert_eq!(
            String::from_utf8(o.stdout).unwrap(),
            deny_output(&protected),
            "{body}"
        );
        assert!(o.stderr.is_empty());
        assert_eq!(commands(&s), 0, "{body}");
    }
    assert_eq!(fs::read(p.join(".codex/hooks.json")).unwrap(), hooks);
    assert_eq!(fs::read(home.join("keep")).unwrap(), b"secret");
    let patch = "*** Begin Patch\n*** Update File: ordinary\n@@\n-old\n+new\n*** End Patch\n";
    let o = hook(&s, &payload("apply_patch", "PreToolUse", &p, patch), false);
    assert_success(&o);
    assert!(o.stdout.is_empty());
    assert_eq!(commands(&s), 1);
    assert_eq!(shown(&s, last_id(&s))["effects"][0]["op"], "modify");
}
// Codex's parser trims each line before it matches a header, and accepts CRLF
// line ends, blank lines around the patch and a `<<'EOF'` wrapper
// (codex-rs/apply-patch). Each of these is denied like an exact header.
#[test]
fn lenient_patches_to_protected_files_are_denied() {
    let (s, p) = capture_fixture("patch-guard-lenient");
    init_project(&s, &p);
    fs::write(p.join("ordinary"), b"old\n").unwrap();
    let hooks = p.join(".codex/hooks.json");
    let before = fs::read(&hooks).unwrap();
    let base = "*** Begin Patch\n*** Update File: .codex/hooks.json\n@@\n-{\n+{}\n*** End Patch\n";
    let cases = [
        (base.replace("*** Update", "  *** Update"), &hooks),
        (base.replace("*** Update", "\t*** Update"), &hooks),
        (base.replace("hooks.json\n", "hooks.json \n"), &hooks),
        (format!("\n{base}"), &hooks),
        (format!("<<'EOF'\n{base}EOF\n"), &hooks),
        (base.replace('\n', "\r\n"), &hooks),
        (
            "*** Begin Patch\n*** Update File: ordinary\n*** Move to: .codex/config.toml  \n@@\n-old\n+new\n*** End Patch\n".to_owned(),
            &p.join(".codex/config.toml"),
        ),
    ];
    for (patch, protected) in &cases {
        let o = hook(&s, &payload("apply_patch", "PreToolUse", &p, patch), false);
        assert_success(&o);
        assert_eq!(
            String::from_utf8(o.stdout).unwrap(),
            deny_output(protected),
            "{patch:?}"
        );
        assert_eq!(commands(&s), 0, "{patch:?}");
    }
    assert_eq!(fs::read(&hooks).unwrap(), before);
}
// A header Codex reads gets a copy, however it is padded. A path with a NUL
// can't exist, so it is skipped and the rest of the patch is still kept.
#[test]
fn padded_deletes_keep_their_copies() {
    let (s, p) = capture_fixture("patch-padded-delete");
    for name in ["one", "two", "three"] {
        fs::write(p.join(name), name).unwrap();
    }
    let before = tree_hash(&p);
    let patch = "*** Begin Patch\n*** Delete File: one \n  *** Delete File: two\r\n*** Delete File: three\n*** Delete File: bad\0name\n*** End Patch\n";
    let pre = payload("apply_patch", "PreToolUse", &p, patch);
    let o = hook(&s, &pre, false);
    assert_success(&o);
    assert!(o.stdout.is_empty());
    for name in ["one", "two", "three"] {
        fs::remove_file(p.join(name)).unwrap();
    }
    let mut post = pre;
    post["hook_event_name"] = json!("PostToolUse");
    assert_success(&hook(&s, &post, false));
    let id = last_id(&s);
    let shown = shown(&s, id);
    assert_eq!(shown["status"], "finished");
    let effects: Vec<(String, String)> = shown["effects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["op"].as_str().unwrap().to_owned(),
                e["path"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let canonical = fs::canonicalize(&p).unwrap();
    let expected: Vec<(String, String)> = ["one", "three", "two"]
        .iter()
        .map(|n| {
            (
                "delete".to_owned(),
                canonical.join(n).to_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(effects, expected);
    assert_success(&undo(&s, id));
    assert_tree(&before, &p);
}
// Saqta reads every trimmed line, so it can find a header Codex doesn't: here
// an indented one in an update's context lines. The extra copy is harmless:
// undo restores the update and leaves the other file as it was.
#[test]
fn header_text_in_context_lines_is_kept_and_undo_still_works() {
    let (s, p) = capture_fixture("patch-context-header");
    fs::write(p.join("notes.md"), "  *** Delete File: keep.txt\nold\n").unwrap();
    fs::write(p.join("keep.txt"), b"keep\n").unwrap();
    let before = tree_hash(&p);
    let patch = "*** Begin Patch\n*** Update File: notes.md\n@@\n   *** Delete File: keep.txt\n-old\n+new\n*** End Patch\n";
    let pre = payload("apply_patch", "PreToolUse", &p, patch);
    assert_success(&hook(&s, &pre, false));
    fs::write(p.join("notes.md"), "  *** Delete File: keep.txt\nnew\n").unwrap();
    let mut post = pre;
    post["hook_event_name"] = json!("PostToolUse");
    assert_success(&hook(&s, &post, false));
    let id = last_id(&s);
    let ops: Vec<String> = shown(&s, id)["effects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["op"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ops, ["delete", "modify"]);
    assert_success(&undo(&s, id));
    assert_tree(&before, &p);
}
// A path with `..` has two readings: by text, as current Codex joins it, and
// through the kernel, as an older Codex does (ADR 0033). Both files are kept,
// each once, and nothing is recorded for a path that neither reading names.
#[test]
fn dotdot_patch_paths_keep_both_readings() {
    let (s, p) = capture_fixture("patch-dotdot");
    let elsewhere = p.parent().unwrap().join("elsewhere");
    fs::create_dir_all(elsewhere.join("dir")).unwrap();
    fs::write(p.join("ordinary"), "A").unwrap();
    fs::write(elsewhere.join("ordinary"), "B").unwrap();
    std::os::unix::fs::symlink(elsewhere.join("dir"), p.join("link")).unwrap();
    let before = tree_hash(&p);
    let patch = "*** Begin Patch\n*** Delete File: missing/../ordinary\n*** Delete File: link/../ordinary\n*** End Patch\n";
    let pre = payload("apply_patch", "PreToolUse", &p, patch);
    let o = hook(&s, &pre, false);
    assert_success(&o);
    assert!(o.stdout.is_empty());
    // As Codex does, then PostToolUse.
    fs::remove_file(p.join("ordinary")).unwrap();
    let mut post = pre;
    post["hook_event_name"] = json!("PostToolUse");
    assert_success(&hook(&s, &post, false));
    let id = last_id(&s);
    let shown = shown(&s, id);
    assert_eq!(shown["status"], "finished");
    let mut effects: Vec<(String, String, bool)> = shown["effects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["op"].as_str().unwrap().to_owned(),
                e["path"].as_str().unwrap().to_owned(),
                !e["quarantine"].as_str().unwrap().is_empty(),
            )
        })
        .collect();
    effects.sort();
    let named = |path: &Path| {
        fs::canonicalize(path.parent().unwrap())
            .unwrap()
            .join("ordinary")
    };
    let mut expected: Vec<(String, String, bool)> = [
        named(&elsewhere.join("ordinary")),
        named(&p.join("ordinary")),
    ]
    .iter()
    .map(|path| ("delete".to_owned(), path.to_str().unwrap().to_owned(), true))
    .collect();
    expected.sort();
    assert_eq!(effects, expected);
    assert!(effects.iter().all(|e| !e.1.contains("missing")));
    assert_success(&undo(&s, id));
    assert_tree(&before, &p);
    assert_eq!(fs::read_to_string(elsewhere.join("ordinary")).unwrap(), "B");
}
// The guard checks both readings, and follows symlinks in each one.
#[test]
fn dotdot_patch_paths_to_protected_files_are_denied() {
    let (s, p) = capture_fixture("patch-dotdot-guard");
    init_project(&s, &p);
    let elsewhere = p.parent().unwrap().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::create_dir(p.join(".codex/inner")).unwrap();
    fs::write(p.join("ordinary"), b"old\n").unwrap();
    std::os::unix::fs::symlink(&elsewhere, p.join("link")).unwrap();
    std::os::unix::fs::symlink(".codex/hooks.json", p.join("alias")).unwrap();
    std::os::unix::fs::symlink(p.join(".codex/inner"), p.join("inlink")).unwrap();
    let hooks = fs::read(p.join(".codex/hooks.json")).unwrap();
    for name in [
        // By text this is `alias`, a symlink to the hooks file. The kernel goes
        // through `link` first and finds nothing.
        "link/../alias",
        // By text this is `hooks.json` in the project. Through the kernel it
        // is `.codex/hooks.json`.
        "inlink/../hooks.json",
        "missing/../.codex/hooks.json",
    ] {
        let patch =
            format!("*** Begin Patch\n*** Update File: {name}\n@@\n-{{\n+{{}}\n*** End Patch\n");
        let o = hook(&s, &payload("apply_patch", "PreToolUse", &p, &patch), false);
        assert_success(&o);
        assert_eq!(
            String::from_utf8(o.stdout).unwrap(),
            deny_output(&p.join(name)),
            "{name}"
        );
        assert!(o.stderr.is_empty());
        assert_eq!(commands(&s), 0, "{name}");
    }
    assert_eq!(fs::read(p.join(".codex/hooks.json")).unwrap(), hooks);
    // An ordinary file through the same folders is not denied.
    let patch =
        "*** Begin Patch\n*** Update File: link/../ordinary\n@@\n-old\n+new\n*** End Patch\n";
    let o = hook(&s, &payload("apply_patch", "PreToolUse", &p, patch), false);
    assert_success(&o);
    assert!(o.stdout.is_empty());
    assert_eq!(commands(&s), 1);
}
fn init(s: &Sandbox, project: &Path, remove: bool) -> Output {
    let mut c = s.saqta(&[if remove { "uninstall" } else { "init" }, "--codex"]);
    c.arg(project);
    run(c)
}
#[test]
fn cache_copy_succeeds_and_registered_project_settings_stay_protected() {
    let (s, p) = capture_fixture("registered-settings");
    init_project(&s, &p);
    fs::create_dir(p.join(".claude")).unwrap();
    fs::write(p.join(".claude/settings.local.json"), b"{}\n").unwrap();
    let hooks = fs::read(p.join(".codex/hooks.json")).unwrap();
    let copy = s.dir.join(".cache/uv/project-copy");
    fs::create_dir_all(copy.parent().unwrap()).unwrap();
    assert_success(&script(&s, &p, "cp -a . ../../.cache/uv/project-copy"));
    assert_eq!(fs::read(copy.join(".codex/hooks.json")).unwrap(), hooks);
    assert_eq!(
        fs::read(copy.join(".claude/settings.local.json")).unwrap(),
        b"{}\n"
    );
    assert_success(&script(
        &s,
        &copy,
        "echo cache > .codex/config.toml; rm .claude/settings.local.json",
    ));
    let blocked = script(
        &s,
        &copy,
        "printf disabled > ../../../HOME/project/.codex/hooks.json",
    );
    assert!(!blocked.status.success());
    assert_eq!(fs::read(p.join(".codex/hooks.json")).unwrap(), hooks);
    let blocked = script(&s, &p, "mv .codex disabled");
    assert!(!blocked.status.success());
    assert_eq!(fs::read(p.join(".codex/hooks.json")).unwrap(), hooks);
    assert_eq!(shown(&s, 3)["effects"][0]["op"], "blocked");
    assert_eq!(shown(&s, 4)["effects"][0]["op"], "blocked");
}

#[test]
fn nonregular_project_registry_keeps_the_deny_floor_without_blocking_supervision() {
    let (s, p) = capture_fixture("nonregular-registry");
    let home = std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("SAQTA_HOME")]);
    let mut fifo = s.command("mkfifo");
    fifo.arg(home.join("codex-installs.json"));
    assert_success(&run(fifo));
    fs::create_dir(p.join(".codex")).unwrap();
    let output = script(&s, &p, "echo disabled > .codex/hooks.json");
    assert!(!output.status.success());
    assert_eq!(shown(&s, 1)["effects"][0]["op"], "blocked");
    assert!(!p.join(".codex/hooks.json").exists());
}
#[test]
fn init_uninstall_exact_roundtrip_and_idempotence() {
    let (s, p) = capture_fixture("init");
    let mut git = s.command("git");
    git.args(["--no-optional-locks", "init", "-q"]).arg(&p);
    assert_success(&run(git));
    fs::create_dir(p.join(".codex")).unwrap();
    let h=b"{ \"custom\": 7, \"hooks\": { \"PreToolUse\": [{\"matcher\":\"other\",\"hooks\":[]}] } }\n";
    let c=b"# user's config\nmodel = 'custom'\n[sandbox_workspace_write]\n# keep comment\nwritable_roots = [ '/somewhere' ] # roots\n[other]\nflag = true\n";
    fs::write(p.join(".codex/hooks.json"), h).unwrap();
    fs::write(p.join(".codex/config.toml"), c).unwrap();
    let before = fs::read(p.join(".git/info/exclude")).unwrap();
    assert_success(&init(&s, &p, false));
    let once = tree_hash(&p);
    assert_success(&init(&s, &p, false));
    assert_tree(&once, &p);
    let mut status = s.saqta(&["status"]);
    status.current_dir(&p);
    let o = run(status);
    assert_success(&o);
    assert!(String::from_utf8_lossy(&o.stdout).contains("hooks 3/3"));
    assert_success(&init(&s, &p, true));
    assert_eq!(fs::read(p.join(".codex/hooks.json")).unwrap(), h);
    assert_eq!(fs::read(p.join(".codex/config.toml")).unwrap(), c);
    assert_eq!(fs::read(p.join(".git/info/exclude")).unwrap(), before);
}
#[test]
fn init_refuses_non_repo_and_saqta() {
    let s = Sandbox::new("refuse");
    assert!(!init(&s, &s.dir, false).status.success());
    assert!(
        !init(&s, Path::new(env!("CARGO_MANIFEST_DIR")), false)
            .status
            .success()
    );
}
// Probe only namespace setup. A protected-command failure must never turn into SKIP.
fn probe_namespace(mut command: Command, flags: &[&str]) -> Result<(), String> {
    let output = command.args(flags).arg("/bin/true").output();
    match output {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(format!(
            "{}: {}",
            o.status,
            String::from_utf8_lossy(&o.stderr).trim()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(format!("unshare is missing: {e}"))
        }
        Err(e) => panic!("could not start namespace probe: {e}"),
    }
}
fn namespace_available(s: &Sandbox, flags: &[&str], capability: &str) -> bool {
    match probe_namespace(s.command("unshare"), flags) {
        Ok(()) => true,
        Err(reason) => {
            note(format!("SKIP: {capability} unavailable: {reason}"));
            false
        }
    }
}
const PID_NAMESPACE: &[&str] = &[
    "--user",
    "--map-root-user",
    "--pid",
    "--fork",
    "--mount-proc",
];
const MOUNT_NAMESPACE: &[&str] = &["--user", "--map-root-user", "--mount"];
// util-linux 2.37.2 ignores INT and TERM before forking its namespace child.
const OLD_UNSHARE_SIGNALS: &str = "import os,signal,sys; signal.signal(signal.SIGINT,signal.SIG_IGN); signal.signal(signal.SIGTERM,signal.SIG_IGN); os.execvp(sys.argv[1],sys.argv[1:])";
// Establish the test's requested signal dispositions, then make W exactly PID 1.
const DEFAULT_SIGNALS: &str = "import os,signal,sys; signal.signal(signal.SIGINT,signal.SIG_DFL); signal.signal(signal.SIGTERM,signal.SIG_DFL); os.execv(sys.argv[1],sys.argv[1:])";
#[test]
fn pid_one_namespace_finishes_journal() {
    let mut s = Sandbox::new("pid-one");
    if !namespace_available(&s, PID_NAMESPACE, "unprivileged PID namespace") || !python(&s) {
        return;
    }
    for no_sync in [false, true] {
        s.env.insert(
            "SAQTA_NO_SYNC_WAKE".into(),
            if no_sync { "1" } else { "0" }.into(),
        );
        for old_unshare in [false, true] {
            for (script, code) in [
                ("printf foreground > file", 0),
                ("printf background > file; sleep 10 >/dev/null 2>&1 &", 0),
                ("printf signal > file; kill -TERM $$", 143),
            ] {
                let mut c = if old_unshare {
                    let mut c = s.command("python3");
                    c.args(["-c", OLD_UNSHARE_SIGNALS, "unshare"]);
                    c
                } else {
                    s.command("unshare")
                };
                c.args(PID_NAMESPACE).args([
                    "python3",
                    "-c",
                    DEFAULT_SIGNALS,
                    BIN,
                    "exec",
                    "--shell",
                    "/bin/bash",
                    "-c",
                    script,
                ]);
                let o = run(c);
                assert_eq!(
                    o.status.code(),
                    Some(code),
                    "no_sync={no_sync}, old_unshare={old_unshare}, script={script}, stderr={}",
                    String::from_utf8_lossy(&o.stderr)
                );
                let id = last_id(&s);
                let record = shown(&s, id);
                assert_eq!(record["status"], "finished");
                assert_eq!(record["exit_status"], code);
                note(format!(
                    "PID 1: no_sync={no_sync}, old_unshare={old_unshare}, exit={code}, journal finished"
                ));
            }
        }
    }
}
#[test]
fn inherited_ignored_term_is_preserved_without_namespaces() {
    let mut s = Sandbox::new("ignored-term");
    if !python(&s) {
        return;
    }
    for no_sync in [false, true] {
        s.env.insert(
            "SAQTA_NO_SYNC_WAKE".into(),
            if no_sync { "1" } else { "0" }.into(),
        );
        let script = "printf before; kill -TERM $$; printf after";
        let mut direct = s.command("python3");
        direct.args(["-c", OLD_UNSHARE_SIGNALS, "/bin/bash", "-c", script]);
        let a = run(direct);
        let mut wrapped = s.command("python3");
        wrapped.args([
            "-c",
            OLD_UNSHARE_SIGNALS,
            BIN,
            "exec",
            "--shell",
            "/bin/bash",
            "-c",
            script,
        ]);
        let b = run(wrapped);
        assert_eq!(a.status.code(), Some(0));
        assert_eq!(b.status.code(), Some(0));
        assert_eq!((a.stdout, a.stderr), (b.stdout, b.stderr));
        let record = shown(&s, last_id(&s));
        assert_eq!(record["status"], "finished");
        assert_eq!(record["exit_status"], 0);

        // The namespace fixture's repair must work even on hosts that block namespaces.
        let mut restored = s.command("python3");
        restored.args([
            "-c",
            OLD_UNSHARE_SIGNALS,
            "python3",
            "-c",
            DEFAULT_SIGNALS,
            BIN,
            "exec",
            "--shell",
            "/bin/bash",
            "-c",
            script,
        ]);
        let o = run(restored);
        assert_eq!(o.status.signal(), Some(libc::SIGTERM));
        assert_eq!(o.stdout, b"before");
        let record = shown(&s, last_id(&s));
        assert_eq!(record["status"], "finished");
        assert_eq!(record["exit_status"], 143);
    }
}
#[test]
fn namespace_probe_reports_uid_map_denial() {
    let s = Sandbox::new("namespace-denied");
    // Exercise Ubuntu 24.04's failure text on every machine, without creating a namespace.
    let mut denied = s.command("/bin/sh");
    denied.args(["-c", "printf '%s\\n' 'unshare: write failed /proc/self/uid_map: Operation not permitted' >&2; exit 1", "sh"]);
    let reason = probe_namespace(denied, MOUNT_NAMESPACE).unwrap_err();
    assert!(reason.contains("exit status: 1"), "{reason}");
    assert!(
        reason.contains("write failed /proc/self/uid_map: Operation not permitted"),
        "{reason}"
    );
    let mut unexpected = s.command("/bin/sh");
    unexpected.args(["-c", "exit 77", "sh"]);
    assert!(
        probe_namespace(unexpected, MOUNT_NAMESPACE)
            .unwrap_err()
            .contains("77")
    );
}
#[test]
fn cross_mount_pytest_symlink_replacement_restores_target_bytes() {
    let (s, p) = capture_fixture("cross-mount-symlink");
    if !namespace_available(&s, MOUNT_NAMESPACE, "unprivileged mount namespace") {
        return;
    }
    use std::os::unix::{ffi::OsStrExt, fs::symlink};
    let old = std::ffi::OsStr::from_bytes(b"pytest-previous\xff");
    symlink(old, p.join("pytest-current")).unwrap();
    let home = std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("SAQTA_HOME")]);
    let mut c = s.command("unshare");
    c.current_dir(&p)
        .args([
            "--user",
            "--map-root-user",
            "--mount",
            "/bin/sh",
            "-c",
            r#"mount --bind "$1" "$1" || exit 77
        "$2" exec -c 'unlink pytest-current && ln -s pytest-next pytest-current'"#,
            "sh",
        ])
        .arg(&home)
        .arg(BIN);
    let output = run(c);
    if output.status.code() == Some(77) {
        note(format!(
            "SKIP: bind mount unavailable: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
        return;
    }
    assert_success(&output);
    let r = shown(&s, 1);
    assert!(
        r["effects"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["op"] != "not protected"),
        "{r}"
    );
    assert_eq!(r["effects"][0]["op"], "delete");
    assert_eq!(r["effects"][0]["note"]["kept"], "copied (cross-mount)");
    assert_eq!(
        fs::read_link(p.join("pytest-current")).unwrap(),
        Path::new("pytest-next")
    );
    assert_success(&undo(&s, 1));
    assert_eq!(
        fs::read_link(p.join("pytest-current")).unwrap(),
        Path::new(old)
    );
}
#[test]
fn separate_bind_mount_five_thousand_deletes_restore() {
    // 5,000 cross-mount captures plus replayable undo checkpoints are a bulk-I/O
    // stress test. Two-core CI machines need more than the ordinary 10 seconds.
    const BULK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
    let fixture_started = std::time::Instant::now();
    let (mut s, p) = capture_fixture("bind-delete");
    let no_sync = std::env::var_os("SAQTA_NO_SYNC_WAKE").is_some_and(|v| v == "1");
    if no_sync {
        s.env.insert("SAQTA_NO_SYNC_WAKE".into(), "1".into());
    }
    note(format!(
        "bind-delete settings: no_sync={no_sync}; {}",
        fs::read_to_string("/proc/self/status")
            .unwrap()
            .lines()
            .find(|l| l.starts_with("Cpus_allowed_list:"))
            .unwrap()
    ));
    if !namespace_available(&s, MOUNT_NAMESPACE, "unprivileged mount namespace") {
        return;
    }
    let data = p.join("files");
    fs::create_dir(&data).unwrap();
    for i in 0..5000 {
        fs::write(data.join(format!("f{i}")), format!("content {i}\n")).unwrap();
    }
    let before = tree_hash(&data);
    let home = std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("SAQTA_HOME")]);
    let text = "mount --bind \"$1\" \"$1\" || exit 77; \"$2\" exec -- /bin/sh -c 'find \"$1\" -type f -delete' sh \"$3\"";
    let mut c = s.command("unshare");
    c.args([
        "--user",
        "--map-root-user",
        "--mount",
        "/bin/bash",
        "-c",
        text,
        "sh",
    ])
    .arg(&home)
    .arg(BIN)
    .arg(&data);
    let fixture_elapsed = fixture_started.elapsed();
    note(format!("bind-delete fixture: {fixture_elapsed:?}"));
    let start = std::time::Instant::now();
    let o = Running::spawn(c, None).output_with_timeout(BULK_TIMEOUT);
    if o.status.code() == Some(77) {
        note(format!(
            "SKIP: bind mount unavailable: {}",
            String::from_utf8_lossy(&o.stderr)
        ));
        return;
    }
    assert_success(&o);
    let delete_elapsed = start.elapsed();
    note(format!("bind-delete delete: {delete_elapsed:?}"));
    let inspect_started = std::time::Instant::now();
    let id = last_id(&s);
    let r = shown(&s, id);
    assert!(
        r["effects"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["op"] == "delete")
            .all(|e| e["note"]["kept"] == "copied (cross-mount)")
    );
    let inspect_elapsed = inspect_started.elapsed();
    let undo_started = std::time::Instant::now();
    assert_success(
        &Running::spawn(s.saqta(&["undo", &id.to_string()]), None)
            .output_with_timeout(BULK_TIMEOUT),
    );
    let undo_elapsed = undo_started.elapsed();
    note(format!("bind-delete undo: {undo_elapsed:?}"));
    let verify_started = std::time::Instant::now();
    assert_tree(&before, &data);
    note(format!(
        "BIND_DELETE_TIMING {}",
        json!({"fixture_s":fixture_elapsed.as_secs_f64(),"delete_s":delete_elapsed.as_secs_f64(),"inspect_s":inspect_elapsed.as_secs_f64(),"undo_s":undo_elapsed.as_secs_f64(),"verify_s":verify_started.elapsed().as_secs_f64(),"no_sync":no_sync})
    ));
    note(format!(
        "5000 cross-mount deletes and restore: {:?}",
        start.elapsed()
    ));
}

/// Runs `script` under `saqta exec` with the store mounted read-only, and
/// returns its output with the one line Saqta must print. None when this
/// machine can't make such a mount.
fn run_with_readonly_store(name: &str, strict: bool, script: &str) -> Option<(Output, String)> {
    let s = Sandbox::new(name);
    let home = std::path::PathBuf::from(&s.env[std::ffi::OsStr::new("SAQTA_HOME")]);
    if !namespace_available(
        &s,
        MOUNT_NAMESPACE,
        "unprivileged mount namespace for read-only bind",
    ) {
        return None;
    }
    let mut c = s.command("unshare");
    c.args(["--user","--map-root-user","--mount","/bin/bash","-c",r#"mount --bind "$1" "$1" && mount -o remount,bind,ro "$1" || exit 77; "$2" exec -- /bin/sh -c "$3""#,"sh"]).arg(&home).arg(BIN).arg(script);
    if strict {
        c.env("SAQTA_STRICT", "1");
    }
    let o = run(c);
    if o.status.code() == Some(77) {
        note(format!(
            "SKIP: read-only bind mount unavailable: {}",
            String::from_utf8_lossy(&o.stderr)
        ));
        return None;
    }
    let line = format!(
        "[saqta] not protected here: {} is read-only (inside Codex, run `saqta init --codex` in this project; elsewhere, make it writable)\n",
        home.display()
    );
    Some((o, line))
}

#[test]
fn readonly_home_has_one_line_and_runs_command() {
    let Some((o, line)) = run_with_readonly_store("readonly-home", false, "echo ran; exit 7")
    else {
        return;
    };
    assert_eq!(
        o.status.code(),
        Some(7),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(o.stdout, b"ran\n");
    assert_eq!(String::from_utf8_lossy(&o.stderr), line);
}

#[test]
fn strict_mode_refuses_a_readonly_store() {
    let Some((o, line)) = run_with_readonly_store("readonly-strict", true, "echo ran; exit 7")
    else {
        return;
    };
    assert_eq!(
        o.status.code(),
        Some(125),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(o.stdout.is_empty(), "the command must not run");
    assert_eq!(String::from_utf8_lossy(&o.stderr), line);
}
#[test]
fn real_hook_shell_cases() {
    let s = Sandbox::new("real-quoting");
    for text in [
        "printf '%s\\n' \"a\\\\b ' $HOME\"; exit 13",
        "cat <<'END'\n$quoted \\ ' \" λ\nEND\n",
        "printf hi; printf error >&2; (exit 0) & wait; exit 4",
    ] {
        let v = payload("Bash", "PreToolUse", &s.dir, text);
        let o = hook(&s, &v, false);
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        let rewritten = v["hookSpecificOutput"]["updatedInput"]["command"]
            .as_str()
            .unwrap();
        let mut a = s.command("/bin/bash");
        a.args(["-lc", text]);
        let mut b = s.command("/bin/bash");
        b.args(["-lc", rewritten]);
        let a = run(a);
        let b = run(b);
        assert_eq!(
            (a.stdout, a.stderr, a.status.code()),
            (b.stdout, b.stderr, b.status.code())
        );
    }
}
#[test]
fn uninstall_preserves_later_comments() {
    let (s, p) = capture_fixture("uninstall-edits");
    let mut g = s.command("git");
    g.args(["--no-optional-locks", "init", "-q"]).arg(&p);
    assert_success(&run(g));
    fs::create_dir(p.join(".codex")).unwrap();
    fs::write(
        p.join(".codex/config.toml"),
        b"# original\nmodel = 'custom'\n",
    )
    .unwrap();
    assert_success(&init(&s, &p, false));
    let config = p.join(".codex/config.toml");
    let mut b = fs::read(&config).unwrap();
    b.extend_from_slice(b"\n# later note\n");
    fs::write(&config, b).unwrap();
    assert_success(&init(&s, &p, true));
    assert_eq!(
        fs::read(config).unwrap(),
        b"# original\nmodel = 'custom'\n\n# later note\n"
    );
}

#[test]
fn doctor_inside_wrapped_command_checks_actual_capture() {
    let s = Sandbox::new("doctor-wrapped");
    let o = s.run(&["--", BIN, "doctor", "--json"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(
        v["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "inside Codex sandbox" && c["advice"] == "capture works"),
        "doctor omitted the actual capture check: {v}"
    );
    assert!(!s.dir.join(".saqta-doctor").exists());
}

#[test]
fn default_project_tracked_settings_and_closed_output() {
    let (s, p) = capture_fixture("tracked-init");
    let mut g = s.command("git");
    g.args(["--no-optional-locks", "init", "-q"]).arg(&p);
    assert_success(&run(g));
    fs::create_dir_all(p.join(".codex")).unwrap();
    fs::write(p.join(".codex/hooks.json"), b"{}\n").unwrap();
    let mut g = s.command("git");
    g.arg("--no-optional-locks")
        .arg("-C")
        .arg(&p)
        .args(["add", ".codex/hooks.json"]);
    assert_success(&run(g));
    let child = p.join("subdir");
    fs::create_dir(&child).unwrap();
    let mut c = s.saqta(&["init", "--codex"]);
    c.current_dir(&child);
    let o = run(c);
    assert_success(&o);
    assert!(String::from_utf8_lossy(&o.stdout).contains("is tracked; not excluded"));
    assert!(
        !fs::read_to_string(p.join(".git/info/exclude"))
            .unwrap()
            .lines()
            .any(|l| l == ".codex/hooks.json")
    );
    let mut c = s.saqta(&["uninstall", "--codex"]);
    c.current_dir(&child).stdout(Stdio::piped());
    let mut child = c.spawn().unwrap();
    drop(child.stdout.take());
    assert!(child.wait().unwrap().success());
    assert_eq!(fs::read(p.join(".codex/hooks.json")).unwrap(), b"{}\n");
    let mut c = s.saqta(&["init", "--codex"]);
    c.current_dir(&p).stdout(Stdio::piped());
    let mut child = c.spawn().unwrap();
    drop(child.stdout.take());
    assert!(child.wait().unwrap().success());
    assert_success(&init(&s, &p, true));
}
#[test]
fn raw_garbage_hook_is_silent_and_successful() {
    let s = Sandbox::new("garbage-hook");
    let mut child = s
        .saqta(&["hook", "codex"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"not json\xff")
        .unwrap();
    let o = child.wait_with_output().unwrap();
    assert_success(&o);
    assert!(o.stdout.is_empty());
    assert!(o.stderr.is_empty());
}

#[test]
fn uninstall_keeps_new_foreign_hook_bytes() {
    let (s, p) = capture_fixture("new-hook");
    let mut g = s.command("git");
    g.args(["--no-optional-locks", "init", "-q"]).arg(&p);
    assert_success(&run(g));
    assert_success(&init(&s, &p, false));
    let path = p.join(".codex/hooks.json");
    let mut v: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let foreign = json!({"matcher":"foreign","hooks":[{"type":"command","command":"true","extra":"preserve"}]});
    v["hooks"]["PreToolUse"]
        .as_array_mut()
        .unwrap()
        .insert(0, foreign.clone());
    let current = serde_json::to_vec_pretty(&v).unwrap();
    fs::write(&path, &current).unwrap();
    assert_success(&init(&s, &p, true));
    let after = fs::read(&path).unwrap();
    let v: Value = serde_json::from_slice(&after).unwrap();
    assert_eq!(v["hooks"]["PreToolUse"], json!([foreign]));
    let fragment = serde_json::to_string_pretty(&foreign).unwrap();
    assert!(fragment.contains("preserve"));
}

/// The person wrote these files again without Saqta's entries: not a byte
/// changes. A file that can't be parsed is refused, and named.
#[test]
fn uninstall_leaves_files_without_saqtas_entries_alone() {
    let (s, p) = capture_fixture("own-files");
    let mut g = s.command("git");
    g.args(["--no-optional-locks", "init", "-q"]).arg(&p);
    assert_success(&run(g));
    let (hooks, config) = (p.join(".codex/hooks.json"), p.join(".codex/config.toml"));
    for (h, c) in [
        ("", ""),
        ("{}", "model = 'x' # mine\n"),
        (
            "{ \"hooks\": {\"PreToolUse\":[ ]} }",
            "[sandbox_workspace_write]\nwritable_roots = [ '/somewhere' ]\n",
        ),
    ] {
        assert_success(&init(&s, &p, false));
        fs::write(&hooks, h).unwrap();
        fs::write(&config, c).unwrap();
        let o = init(&s, &p, true);
        assert_success(&o);
        let said = String::from_utf8_lossy(&o.stdout).into_owned();
        for f in [&hooks, &config] {
            let line = format!(
                "{} holds nothing of Saqta's, so it stays as it is",
                f.display()
            );
            assert!(said.lines().any(|l| l == line), "{said}");
        }
        assert_eq!(fs::read_to_string(&hooks).unwrap(), h);
        assert_eq!(fs::read_to_string(&config).unwrap(), c);
        fs::remove_file(&hooks).unwrap();
        fs::remove_file(&config).unwrap();
    }
    assert_success(&init(&s, &p, false));
    for (f, reason) in [
        (&hooks, "expected ident at line 1 column 2"),
        (&config, "TOML parse error at line 1, column 4"),
    ] {
        let kept = fs::read(f).unwrap();
        fs::write(f, "no such format").unwrap();
        let before = tree_hash(&p);
        let o = init(&s, &p, true);
        assert_eq!(o.status.code(), Some(125));
        assert_eq!(
            String::from_utf8_lossy(&o.stderr),
            format!(
                "saqta: {}: {reason}. Fix that file by hand, then run this command again.\n",
                f.display()
            )
        );
        assert_tree(&before, &p);
        fs::write(f, kept).unwrap();
    }
    assert_success(&init(&s, &p, true));
    assert!(!hooks.exists() && !config.exists());
}

#[test]
fn doctor_inside_systemd_named_namespace_checks_actual_capture() {
    let s = Sandbox::new("doctor-systemd");
    if !namespace_available(
        &s,
        PID_NAMESPACE,
        "PID namespace for systemd doctor reproduction",
    ) || !python(&s)
    {
        return;
    }
    // Model the VM's /proc/1/comm without altering the host's process name.
    let setup = "import ctypes,subprocess,sys; l=ctypes.CDLL(None,use_errno=True); assert l.prctl(15,ctypes.c_char_p(b'systemd'),0,0,0)==0; sys.exit(subprocess.run([sys.argv[1],'exec','--',sys.argv[1],'doctor','--json']).returncode)";
    let mut c = s.command("unshare");
    c.args(PID_NAMESPACE).args(["python3", "-c", setup, BIN]);
    let o = run(c);
    assert_success(&o);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(
        v["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "inside Codex sandbox" && c["advice"] == "capture works"),
        "doctor skipped capture on systemd host: {v}"
    );
    assert!(!s.dir.join(".saqta-doctor").exists());
}

// A Codex patch is an agent command of its session (docs/decisions/0035): the
// session's own Bash command may discard it without a hold. Another session's
// command may not.
#[test]
fn discarding_a_patch_of_the_same_session_is_silent() {
    for (session, held) in [("synthetic-session", false), ("other-session", true)] {
        let (mut s, p) = capture_fixture("patch-ownership");
        s.env.remove(std::ffi::OsStr::new("SAQTA_RULES"));
        let git = |args: &[&str]| {
            let mut c = s.command("git");
            c.current_dir(&p).arg("--no-optional-locks").args(args);
            assert_success(&run(c));
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Saqta"]);
        git(&["config", "user.email", "saqta@example.invalid"]);
        fs::write(p.join("app.ts"), "committed\n").unwrap();
        git(&["add", "app.ts"]);
        git(&["commit", "-qm", "initial"]);
        let patch =
            "*** Begin Patch\n*** Update File: app.ts\n@@\n-committed\n+patched\n*** End Patch\n";
        let pre = payload("apply_patch", "PreToolUse", &p, patch);
        assert_success(&hook(&s, &pre, false));
        // Codex writes the updated file in place.
        fs::write(p.join("app.ts"), "patched\n").unwrap();
        let mut post = pre;
        post["hook_event_name"] = json!("PostToolUse");
        assert_success(&hook(&s, &post, false));
        let mut c = s.exec(&[
            "--session",
            session,
            "-c",
            "git --no-optional-locks checkout -- app.ts",
        ]);
        c.current_dir(&p);
        let o = run(c);
        let stderr = String::from_utf8_lossy(&o.stderr);
        if held {
            assert_eq!(o.status.code(), Some(77), "{stderr}");
            assert_eq!(fs::read_to_string(p.join("app.ts")).unwrap(), "patched\n");
        } else {
            assert_eq!(o.status.code(), Some(0), "{stderr}");
            assert_eq!(stderr, "");
            assert_eq!(fs::read_to_string(p.join("app.ts")).unwrap(), "committed\n");
        }
    }
}

/// Three notes moved into a new folder by one Codex patch, then the folder
/// deleted by a Bash command of the same session. Returns that command.
fn move_notes_then_delete(
    name: &str,
    agent_created: bool,
) -> (Sandbox, Output, std::path::PathBuf) {
    let (mut s, p) = capture_fixture(name);
    s.env.remove(std::ffi::OsStr::new("SAQTA_RULES"));
    let git = |args: &[&str]| {
        let mut c = s.command("git");
        c.current_dir(&p).arg("--no-optional-locks").args(args);
        assert_success(&run(c));
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "Saqta"]);
    git(&["config", "user.email", "saqta@example.invalid"]);
    fs::write(p.join("app.ts"), "committed\n").unwrap();
    git(&["add", "app.ts"]);
    git(&["commit", "-qm", "initial"]);
    let bash = |text: &str| {
        let mut c = s.exec(&["--session", "synthetic-session", "-c", text]);
        c.current_dir(&p);
        run(c)
    };
    let notes = ["a", "b", "c"];
    if agent_created {
        assert_success(&bash(
            "for n in a b c; do printf 'old %s\\n' $n > $n.md; done",
        ));
    } else {
        for n in notes {
            fs::write(p.join(format!("{n}.md")), format!("old {n}\n")).unwrap();
        }
    }
    let mut patch = String::from("*** Begin Patch\n");
    for n in notes {
        patch.push_str(&format!(
            "*** Update File: {n}.md\n*** Move to: notes/{n}.md\n@@\n-old {n}\n+new {n}\n"
        ));
    }
    patch.push_str("*** End Patch\n");
    let pre = payload("apply_patch", "PreToolUse", &p, &patch);
    assert_success(&hook(&s, &pre, false));
    // Codex writes each destination, then removes its source.
    fs::create_dir(p.join("notes")).unwrap();
    for n in notes {
        fs::write(p.join(format!("notes/{n}.md")), format!("new {n}\n")).unwrap();
        fs::remove_file(p.join(format!("{n}.md"))).unwrap();
    }
    let mut post = pre;
    post["hook_event_name"] = json!("PostToolUse");
    assert_success(&hook(&s, &post, false));
    let o = bash("rm -rf notes");
    (s, o, p)
}

/// F23: the destination of a Codex move is the person's file, not one the
/// agent made, so deleting it holds under R3.
#[test]
fn codex_move_of_person_notes_then_delete_holds_r3() {
    let (_s, o, p) = move_notes_then_delete("patch-move-person", false);
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(77), "{stderr}");
    assert!(stderr.contains("untracked user files"), "{stderr}");
    for n in ["a", "b", "c"] {
        assert_eq!(
            fs::read_to_string(p.join(format!("notes/{n}.md"))).unwrap(),
            format!("new {n}\n")
        );
    }
}

/// The same with notes the agent created earlier in the session: no hold.
#[test]
fn codex_move_of_agent_notes_then_delete_is_silent() {
    let (_s, o, p) = move_notes_then_delete("patch-move-agent", true);
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{stderr}");
    assert_eq!(stderr, "");
    assert!(!p.join("notes").exists());
}
