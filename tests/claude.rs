// Claude Code integration. Fixtures come from a real Claude Code 2.1.337 probe
// (tests/fixtures/claude-code/). Sandbox removes every inherited CLAUDE*
// variable; tests set CLAUDE_CODE_SESSION_ID only where a session matters.
mod common;
use common::*;
use serde_json::{Value, json};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::Write,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::PermissionsExt,
        process::ExitStatusExt,
    },
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

const SESSION: &str = "5e55107e-0000-4000-8000-00000000c1a0";
// The call rejected in the live run, as transcript-rejected.jsonl records it.
const REJECTED_ID: &str = "toolu_01BVYfRtcFnxQvYQrEYbVNgF";
const FIXTURE_COMMAND: &str = r#"printf '%s|' "a b" 'c$d' "e'f" && echo"#;
const FIXTURE_CWD_FILE: &str = "/tmp/claude-f1a7-cwd";
const DENY: &str = r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"Saqta protects this file. A person can change it from their own terminal, for example with saqta uninstall --claude."}}"#;
const RELEASE_LINE: &str = "  If the user really wants them discarded, they can run saqta release 1 in a separate terminal, not inside this agent session.\n";
const UNCLAIMED: &str = r#"{"systemMessage":"[saqta] The last command didn't run under Saqta as Claude's command. Run saqta doctor in your own terminal."}"#;

fn fixture(name: &str) -> Vec<u8> {
    fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/claude-code")
            .join(name),
    )
    .unwrap()
}
fn payload(name: &str) -> Value {
    serde_json::from_slice(&fixture(name)).unwrap()
}

// Claude Code's quoting, written independently of src/claude.rs.
fn claude_quote(command: &[u8]) -> Vec<u8> {
    let mut out = b"'".to_vec();
    for &b in command {
        if b == b'\'' {
            out.extend_from_slice(b"'\"'\"'");
        } else {
            out.push(b);
        }
    }
    out.push(b'\'');
    out
}
fn eval_segment(command: &[u8]) -> Vec<u8> {
    let mut out = b"eval ".to_vec();
    out.extend(claude_quote(command));
    out.extend_from_slice(b" < /dev/null");
    out
}
fn replace_once(haystack: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let positions: Vec<_> = haystack
        .windows(from.len())
        .enumerate()
        .filter(|(_, w)| *w == from)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(positions.len(), 1, "{:?}", String::from_utf8_lossy(from));
    let i = positions[0];
    let mut out = haystack[..i].to_vec();
    out.extend_from_slice(to);
    out.extend_from_slice(&haystack[i + from.len()..]);
    out
}

// Claude Code's cwd file, /tmp/claude-<hex>-cwd, unique to one test. It is
// removed when created and when dropped, so no test leaves it behind.
struct CwdFile {
    path: PathBuf,
}
impl CwdFile {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let clock = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let unique = (u64::from(std::process::id()) << 40)
            ^ (clock & 0xff_ffff_ffff)
            ^ (NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) << 32);
        let file = Self {
            path: PathBuf::from(format!("/tmp/claude-{unique:x}-cwd")),
        };
        file.remove();
        file
    }
    fn remove(&self) {
        if fs::symlink_metadata(&self.path).is_ok() {
            fs::remove_file(&self.path).unwrap();
        }
    }
    fn text(&self) -> &str {
        self.path.to_str().unwrap()
    }
}
impl Drop for CwdFile {
    fn drop(&mut self) {
        self.remove();
    }
}

fn tmp_is_tmpfs() -> bool {
    Command::new("stat")
        .args(["-f", "-c", "%T", "/tmp"])
        .output()
        .map_or(true, |o| {
            String::from_utf8_lossy(&o.stdout).trim() == "tmpfs"
        })
}

// The live run's records around a rejected call, renamed to `id`: its
// tool_use, the rejection, the interrupt note and the person's ! command.
fn rejected_records(id: &str) -> Vec<String> {
    String::from_utf8(fixture("transcript-rejected.jsonl"))
        .unwrap()
        .lines()
        .map(|line| line.replace(REJECTED_ID, id))
        .collect()
}

fn append(path: &Path, text: &str) {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    file.write_all(text.as_bytes()).unwrap();
}

struct Claude {
    s: Sandbox,
    project: PathBuf,
    home: PathBuf,
    user: PathBuf,
}

fn git(s: &Sandbox, p: &Path, args: &[&str]) {
    let mut c = s.command("git");
    c.current_dir(p).arg("--no-optional-locks").args(args);
    assert_success(&run(c));
}

fn setup(name: &str) -> Claude {
    let (mut s, project) = capture_fixture(name);
    // These tests use the production rules, as a real installation does.
    s.env.remove(OsStr::new("SAQTA_RULES"));
    s.env.insert("SHELL".into(), "/bin/bash".into());
    git(&s, &project, &["init", "-q"]);
    git(&s, &project, &["config", "user.name", "Saqta"]);
    git(
        &s,
        &project,
        &["config", "user.email", "saqta@example.invalid"],
    );
    fs::create_dir(project.join("src")).unwrap();
    fs::write(project.join("src/app.ts"), "committed\n").unwrap();
    git(&s, &project, &["add", "."]);
    git(&s, &project, &["commit", "-qm", "initial"]);
    let home = PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")]);
    let user = PathBuf::from(&s.env[OsStr::new("HOME")]);
    Claude {
        s,
        project,
        home,
        user,
    }
}

impl Claude {
    fn saqta(&self, args: &[&str]) -> Output {
        let mut c = self.s.saqta(args);
        c.current_dir(&self.project);
        run(c)
    }
    fn init(&self) -> Output {
        let mut c = self.s.saqta(&["init", "--claude"]);
        c.arg(&self.project);
        run(c)
    }
    fn uninstall(&self) -> Output {
        let mut c = self.s.saqta(&["uninstall", "--claude"]);
        c.arg(&self.project);
        run(c)
    }
    fn script(&self) -> PathBuf {
        self.home.join("bin/claude-shell")
    }
    fn settings(&self) -> PathBuf {
        self.project.join(".claude/settings.local.json")
    }
    fn invocation(&self, command: &[u8]) -> OsString {
        self.invocation_with(command, &self.s.dir.join("cwd-file"))
    }
    fn invocation_with(&self, command: &[u8], cwd: &Path) -> OsString {
        let base = fixture("bash-invocation.txt");
        let base = replace_once(
            &base,
            &eval_segment(FIXTURE_COMMAND.as_bytes()),
            &eval_segment(command),
        );
        OsString::from_vec(replace_once(
            &base,
            FIXTURE_CWD_FILE.as_bytes(),
            cwd.as_os_str().as_encoded_bytes(),
        ))
    }
    // Claude Code starts Bash tool calls directly: the parent is this test.
    fn tool_command(&self, command: &[u8]) -> Command {
        let mut c = self.s.command(self.script());
        c.arg(self.invocation(command))
            .current_dir(&self.project)
            .env("CLAUDE_CODE_SESSION_ID", SESSION);
        c
    }
    fn tool(&self, command: &str) -> Output {
        run(self.tool_command(command.as_bytes()))
    }
    // A tool command with Claude Code's real tail, writing `cwd.path`.
    fn tool_with_tail(&self, command: &str, cwd: &CwdFile) -> Output {
        let mut c = self.s.command(self.script());
        c.arg(self.invocation_with(command.as_bytes(), &cwd.path))
            .current_dir(&self.project)
            .env("CLAUDE_CODE_SESSION_ID", SESSION);
        run(c)
    }
    // A one-word command as Claude Code sends it: no quotes around the word.
    // Built from the live run's `ls`.
    fn tool_bare(&self, word: &str, cwd: &CwdFile) -> Output {
        assert!(
            !word.is_empty()
                && !word.contains(|c: char| c.is_ascii_whitespace() || c == '\'' || c == '"'),
            "Claude Code never sends {word:?} bare"
        );
        let base = fixture("bash-invocation-bare.txt");
        let base = replace_once(
            &base,
            b"&& eval ls < /dev/null",
            format!("&& eval {word} < /dev/null").as_bytes(),
        );
        let invocation = replace_once(&base, b"/tmp/claude-a6cb-cwd", cwd.text().as_bytes());
        let mut c = self.s.command(self.script());
        c.arg(OsString::from_vec(invocation))
            .current_dir(&self.project)
            .env("CLAUDE_CODE_SESSION_ID", SESSION);
        run(c)
    }
    // A command with its own input, as Claude Code sends it: quoted, with no
    // ` < /dev/null`. Built from the live run's heredoc and redirect.
    fn tool_own_input(&self, command: &str, cwd: &CwdFile) -> Output {
        assert!(
            command.contains('<'),
            "Claude Code adds < /dev/null to {command:?}"
        );
        let (name, original, original_cwd) = if command.contains("<<") {
            (
                "bash-invocation-heredoc.txt",
                "cat <<'EOF' > heredoc.txt\nhello\nEOF",
                "/tmp/claude-0e59-cwd",
            )
        } else {
            (
                "bash-invocation-redirect.txt",
                "wc -l < story.txt",
                "/tmp/claude-74af-cwd",
            )
        };
        let segment = |command: &str| {
            let mut out = b"&& eval ".to_vec();
            out.extend(claude_quote(command.as_bytes()));
            out.extend_from_slice(b" && pwd");
            out
        };
        let base = replace_once(&fixture(name), &segment(original), &segment(command));
        let invocation = replace_once(&base, original_cwd.as_bytes(), cwd.text().as_bytes());
        let mut c = self.s.command(self.script());
        c.arg(OsString::from_vec(invocation))
            .current_dir(&self.project)
            .env("CLAUDE_CODE_SESSION_ID", SESSION);
        run(c)
    }
    fn hook(&self, payload: &Value) -> Output {
        self.hook_bytes(&serde_json::to_vec(payload).unwrap())
    }
    fn hook_bytes(&self, input: &[u8]) -> Output {
        let mut c = self.s.saqta(&["hook", "claude"]);
        c.current_dir(&self.project)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = c.spawn().unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let o = child.wait_with_output().unwrap();
        assert_success(&o);
        assert!(
            o.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&o.stderr)
        );
        o
    }
    fn mark(&self, command: &str, tool_use_id: &str) {
        let mut p = payload("pre-bash.json");
        p["tool_input"]["command"] = json!(command);
        p["tool_use_id"] = json!(tool_use_id);
        p["cwd"] = json!(self.project);
        assert!(self.hook(&p).stdout.is_empty());
    }
    // PreToolUse for a Bash call that names `transcript` as its session record.
    fn mark_in(&self, command: &str, tool_use_id: &str, transcript: &Path, background: bool) {
        let mut p = payload("pre-bash.json");
        p["tool_input"]["command"] = json!(command);
        if background {
            p["tool_input"]["run_in_background"] = json!(true);
        }
        p["tool_use_id"] = json!(tool_use_id);
        p["transcript_path"] = json!(transcript);
        p["cwd"] = json!(self.project);
        assert!(self.hook(&p).stdout.is_empty());
    }
    // A transcript holding the call, then its PreToolUse.
    fn start_call(&self, command: &str, tool_use_id: &str, background: bool) -> PathBuf {
        let transcript = self.s.dir.join("transcript.jsonl");
        append(
            &transcript,
            &format!("{}\n", rejected_records(tool_use_id)[0]),
        );
        self.mark_in(command, tool_use_id, &transcript, background);
        transcript
    }
    fn markers(&self, kind: &str) -> Vec<String> {
        let mut names: Vec<String> =
            fs::read_dir(self.home.join("claude").join(kind).join(SESSION))
                .into_iter()
                .flatten()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
        names.sort();
        names
    }
    fn log(&self) -> Value {
        let o = self.saqta(&["log", "--json"]);
        assert_success(&o);
        serde_json::from_slice(&o.stdout).unwrap()
    }
    fn settings_json(&self) -> Value {
        serde_json::from_slice(&fs::read(self.settings()).unwrap()).unwrap()
    }
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn expected_rules(c: &Claude) -> Vec<String> {
    let home = fs::canonicalize(&c.home).unwrap();
    vec![
        "Edit(/.claude/settings.json)".into(),
        "Edit(/.claude/settings.local.json)".into(),
        format!("Edit(/{}/**)", home.display()),
        "Edit(~/.claude/settings.json)".into(),
        "Edit(~/.claude/settings.local.json)".into(),
        "Edit(~/.codex/config.toml)".into(),
        "Edit(~/.codex/hooks.json)".into(),
        format!("Edit(/{}/.config/saqta/**)", c.user.display()),
        format!(
            "Edit(/{}/saqta/**)",
            Path::new(&c.s.env[OsStr::new("XDG_CONFIG_HOME")]).display()
        ),
    ]
}

fn our_hook(binary: &str) -> Value {
    json!({"type":"command","command":binary,"args":["hook","claude"]})
}

#[test]
fn init_writes_script_settings_and_registration() {
    let c = setup("claude-init");
    let o = c.init();
    assert_success(&o);
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("Restart Claude Code in this project"), "{out}");
    assert!(out.contains("ask Claude to run `saqta doctor`"), "{out}");
    assert!(out.contains("protects no other project"), "{out}");

    let script = fs::read_to_string(c.script()).unwrap();
    assert_eq!(
        fs::metadata(c.script()).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert!(script.starts_with("#!/bin/sh\n# Written by saqta init --claude."));
    assert!(script.contains(&format!("saqta='{BIN}'\n")), "{script}");
    assert!(script.contains("exec \"$saqta\" __claude-shell \"$@\""));
    assert!(script.ends_with("exec /bin/bash -c \"$1\"\n"));

    let v = c.settings_json();
    assert_eq!(
        v["env"]["CLAUDE_CODE_SHELL_PREFIX"],
        json!(c.script().to_str().unwrap())
    );
    let hook = our_hook(BIN);
    for event in ["PreToolUse", "PostToolUse", "PostToolUseFailure"] {
        assert_eq!(
            v["hooks"][event],
            json!([{"matcher":"Bash|Edit|MultiEdit|Write|NotebookEdit","hooks":[hook.clone()]}]),
            "{event}"
        );
    }
    for event in [
        "PostToolBatch",
        "UserPromptSubmit",
        "Stop",
        "StopFailure",
        "SubagentStop",
        "SessionStart",
        "SessionEnd",
    ] {
        assert_eq!(
            v["hooks"][event],
            json!([{"hooks":[hook.clone()]}]),
            "{event}"
        );
    }
    assert_eq!(v["hooks"].as_object().unwrap().len(), 10);
    assert_eq!(v["permissions"]["deny"], json!(expected_rules(&c)));

    let exclude = fs::read_to_string(c.project.join(".git/info/exclude")).unwrap();
    assert!(exclude.lines().any(|l| l == ".claude/settings.local.json"));
    let registry: Value =
        serde_json::from_slice(&fs::read(c.home.join("claude-installs.json")).unwrap()).unwrap();
    assert_eq!(registry[0]["project"], json!(c.project.to_str().unwrap()));
    let projects = fs::read_to_string(c.home.join("projects")).unwrap();
    assert!(projects.lines().any(|l| Path::new(l) == c.project));

    let status = c.saqta(&["status"]);
    assert_success(&status);
    let status = String::from_utf8_lossy(&status.stdout);
    assert!(
        status.contains("Claude Code shell prefix set; script current; hooks 10/10"),
        "{status}"
    );
}

#[test]
fn init_merges_existing_settings_and_hooks() {
    let c = setup("claude-merge");
    fs::create_dir(c.project.join(".claude")).unwrap();
    let existing = json!({
        "model": "custom",
        "env": {"FOO": "1"},
        "permissions": {"allow": ["Bash(ls:*)"], "deny": ["Read(./.env)"]},
        "hooks": {
            "PreToolUse": [{"matcher":"Bash","hooks":[{"type":"command","command":"echo pre"}]}],
            "Stop": [{"hooks":[{"type":"command","command":"echo stop"}]}]
        }
    });
    fs::write(c.settings(), serde_json::to_vec(&existing).unwrap()).unwrap();
    assert_success(&c.init());
    let v = c.settings_json();
    assert_eq!(v["model"], "custom");
    assert_eq!(v["env"]["FOO"], "1");
    assert_eq!(v["permissions"]["allow"], json!(["Bash(ls:*)"]));
    assert_eq!(v["permissions"]["deny"][0], "Read(./.env)");
    assert_eq!(
        v["permissions"]["deny"].as_array().unwrap().len(),
        1 + expected_rules(&c).len()
    );
    // Saqta's own Stop hook follows the existing one.
    assert_eq!(v["hooks"]["Stop"][0], existing["hooks"]["Stop"][0]);
    assert_eq!(v["hooks"]["Stop"].as_array().unwrap().len(), 2);
    assert_eq!(
        v["hooks"]["PreToolUse"][0],
        existing["hooks"]["PreToolUse"][0]
    );
    assert_eq!(v["hooks"]["PreToolUse"].as_array().unwrap().len(), 2);
    assert!(
        c.project
            .join(".claude/settings.local.json.saqta-backup")
            .exists()
    );
    let project = tree_hash(&c.project);
    let home = tree_hash(&c.home);
    let again = c.init();
    assert_success(&again);
    assert!(String::from_utf8_lossy(&again.stdout).contains("Already configured"));
    assert_tree(&project, &c.project);
    assert_tree(&home, &c.home);
}

#[test]
fn init_refuses_foreign_prefix() {
    let c = setup("claude-foreign");
    fs::create_dir(c.project.join(".claude")).unwrap();
    let shared = c.project.join(".claude/settings.json");
    fs::write(
        &shared,
        r#"{"env":{"CLAUDE_CODE_SHELL_PREFIX":"/usr/local/bin/other-wrapper"}}"#,
    )
    .unwrap();
    let o = c.init();
    assert!(!o.status.success());
    assert!(
        stderr(&o).contains("never chains shell prefixes"),
        "{}",
        stderr(&o)
    );
    assert!(!c.settings().exists());
    assert!(!c.script().exists());
    assert!(!c.home.join("claude-installs.json").exists());

    // The same check covers the user's own Claude Code settings.
    fs::remove_file(&shared).unwrap();
    fs::create_dir(c.user.join(".claude")).unwrap();
    let user = c.user.join(".claude/settings.json");
    fs::write(
        &user,
        r#"{"env":{"CLAUDE_CODE_SHELL_PREFIX":"/opt/another"}}"#,
    )
    .unwrap();
    let o = c.init();
    assert!(!o.status.success());
    assert!(
        stderr(&o).contains(user.to_str().unwrap()),
        "{}",
        stderr(&o)
    );
    assert!(!c.settings().exists());

    // A prefix that already names Saqta's script is not foreign.
    fs::write(
        &user,
        json!({"env":{"CLAUDE_CODE_SHELL_PREFIX":c.script()}}).to_string(),
    )
    .unwrap();
    assert_success(&c.init());
}

#[test]
fn init_refuses_saqta_repo() {
    let c = setup("claude-saqta-repo");
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    let settings = repo.join(".claude/settings.local.json");
    let before = fs::read(&settings).ok();
    let mut cmd = c.s.saqta(&["init", "--claude"]);
    cmd.arg(repo);
    let o = run(cmd);
    assert!(!o.status.success());
    assert!(
        stderr(&o).contains("cannot init the Saqta repository"),
        "{}",
        stderr(&o)
    );
    assert_eq!(fs::read(&settings).ok(), before);
    assert!(!c.script().exists());
    // --codex and --claude exclude each other. Without either, init means
    // Claude Code (tests/setup.rs).
    let both = c.saqta(&["init", "--codex", "--claude"]);
    assert_eq!(both.status.code(), Some(2));
}

#[test]
fn uninstall_restores_exact_bytes() {
    let c = setup("claude-uninstall-exact");
    fs::create_dir(c.project.join(".claude")).unwrap();
    let original =
        b"{ \"model\" : \"x\",\n\n  \"permissions\": {\"deny\": [\"Read(./secret)\"]} }\n";
    fs::write(c.settings(), original).unwrap();
    let exclude = fs::read(c.project.join(".git/info/exclude")).unwrap();
    let before = tree_hash(&c.project.join("src"));
    assert_success(&c.init());
    assert_success(&c.uninstall());
    assert_eq!(fs::read(c.settings()).unwrap(), original);
    assert_eq!(
        fs::read(c.project.join(".git/info/exclude")).unwrap(),
        exclude
    );
    assert_tree(&before, &c.project.join("src"));
    assert!(!c.script().exists());
    let registry: Value =
        serde_json::from_slice(&fs::read(c.home.join("claude-installs.json")).unwrap()).unwrap();
    assert_eq!(registry, json!([]));
    assert_eq!(fs::read(c.home.join("projects")).unwrap(), b"");

    // A settings file that init created is removed again.
    fs::remove_file(c.settings()).unwrap();
    assert_success(&c.init());
    assert_success(&c.uninstall());
    assert!(!c.settings().exists());

    // The shared script stays while another project still uses it.
    let other = c.user.join("other");
    fs::create_dir(&other).unwrap();
    git(&c.s, &other, &["init", "-q"]);
    let mut init_other = c.s.saqta(&["init", "--claude"]);
    init_other.arg(&other);
    assert_success(&run(init_other));
    assert_success(&c.init());
    assert_success(&c.uninstall());
    assert!(c.script().exists());
    let mut remove_other = c.s.saqta(&["uninstall", "--claude"]);
    remove_other.arg(&other);
    assert_success(&run(remove_other));
    assert!(!c.script().exists());
}

#[test]
fn uninstall_keeps_later_edits() {
    let c = setup("claude-uninstall-edits");
    assert_success(&c.init());
    // Claude Code rewrites settings.local.json when a person allows a command.
    let mut v = c.settings_json();
    v["permissions"]["allow"] = json!(["Bash(npm test:*)"]);
    v["env"]["FOO"] = json!("1");
    v["hooks"]["Stop"] = json!([{"hooks":[{"type":"command","command":"echo stop"}]}]);
    v["hooks"]["PreToolUse"]
        .as_array_mut()
        .unwrap()
        .push(json!({"matcher":"Read","hooks":[{"type":"command","command":"echo read"}]}));
    fs::write(c.settings(), serde_json::to_vec(&v).unwrap()).unwrap();
    let exclude = fs::read(c.project.join(".git/info/exclude")).unwrap();
    assert_success(&c.uninstall());
    assert_eq!(
        c.settings_json(),
        json!({
            "env": {"FOO": "1"},
            "permissions": {"allow": ["Bash(npm test:*)"]},
            "hooks": {
                "PreToolUse": [{"matcher":"Read","hooks":[{"type":"command","command":"echo read"}]}],
                "Stop": [{"hooks":[{"type":"command","command":"echo stop"}]}]
            }
        })
    );
    let after = String::from_utf8(fs::read(c.project.join(".git/info/exclude")).unwrap()).unwrap();
    assert!(!after.contains(".claude/settings.local.json"));
    assert!(exclude.len() > after.len());
    assert!(!c.script().exists());
}

#[test]
fn uninstall_refuses_ambiguity() {
    let c = setup("claude-uninstall-ambiguous");
    assert_success(&c.init());
    let mut bytes = fs::read(c.settings()).unwrap();
    bytes.extend_from_slice(b"// a comment Claude Code can't parse\n");
    fs::write(c.settings(), &bytes).unwrap();
    let exclude = fs::read(c.project.join(".git/info/exclude")).unwrap();
    let registry = fs::read(c.home.join("claude-installs.json")).unwrap();
    let o = c.uninstall();
    assert!(!o.status.success());
    assert!(
        stderr(&o).ends_with("Fix that file by hand, then run this command again.\n"),
        "{}",
        stderr(&o)
    );
    assert_eq!(fs::read(c.settings()).unwrap(), bytes);
    assert_eq!(
        fs::read(c.project.join(".git/info/exclude")).unwrap(),
        exclude
    );
    assert_eq!(
        fs::read(c.home.join("claude-installs.json")).unwrap(),
        registry
    );
    assert!(c.script().exists());
}

#[test]
fn registered_settings_are_denied_to_supervised_commands() {
    let c = setup("claude-r0");
    assert_success(&c.init());
    let before = fs::read(c.settings()).unwrap();
    let o = c.tool("printf disabled > .claude/settings.local.json");
    assert!(!o.status.success());
    assert!(
        stderr(&o).contains("Operation not permitted"),
        "{}",
        stderr(&o)
    );
    assert_eq!(fs::read(c.settings()).unwrap(), before);
    let id = last_id(&c.s);
    let shown = shown(&c.s, id);
    assert!(
        shown["effects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["op"] == "blocked"
                && e["path"]
                    .as_str()
                    .unwrap()
                    .ends_with(".claude/settings.local.json")),
        "{shown}"
    );
}

#[test]
fn tool_command_runs_supervised() {
    let c = setup("claude-tool");
    assert_success(&c.init());
    let bytes = b"dirty\0edit\xff\n";
    fs::write(c.project.join("src/app.ts"), bytes).unwrap();
    let o = c.tool("rm -- src/app.ts");
    assert_success(&o);
    assert!(!c.project.join("src/app.ts").exists());
    let id = last_id(&c.s);
    let shown = shown(&c.s, id);
    assert_eq!(shown["meta"]["session"], SESSION);
    assert!(
        shown["effects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["op"] == "delete" && e["path"].as_str().unwrap().ends_with("src/app.ts")),
        "{shown}"
    );
    assert_success(&undo(&c.s, id));
    assert_eq!(fs::read(c.project.join("src/app.ts")).unwrap(), bytes);
}

#[test]
fn hook_and_status_line_pass_through() {
    let c = setup("claude-pass-through");
    assert_success(&c.init());
    fs::write(c.project.join("victim"), "bytes").unwrap();
    // Claude Code runs shell-form hooks and the status line as
    // sh -c "<prefix> '<command>'". Keep sh alive as the parent.
    let raw = fixture("hook-invocation.txt");
    assert!(raw.starts_with(b"/home/user/"));
    let mut sh = c.s.command("/bin/sh");
    sh.current_dir(&c.project)
        .args(["-c", "\"$0\" \"$1\"; status=$?; exit $status"])
        .arg(c.script())
        .arg("rm victim && echo status-line")
        .env("CLAUDE_PROJECT_DIR", &c.project);
    let o = run(sh);
    assert_success(&o);
    assert_eq!(o.stdout, b"status-line\n");
    assert!(o.stderr.is_empty(), "{}", stderr(&o));
    assert!(!c.project.join("victim").exists());
    assert_eq!(c.log(), json!([]));

    // Pass-through uses sh, as Claude Code does without a prefix, even when
    // SHELL names bash. `; true` keeps dash from exec'ing readlink.
    assert_eq!(c.s.env[OsStr::new("SHELL")], "/bin/bash");
    let mut sh = c.s.command("/bin/sh");
    sh.current_dir(&c.project)
        .args(["-c", "\"$0\" \"$1\"; status=$?; exit $status"])
        .arg(c.script())
        .arg("readlink /proc/$$/exe; true");
    let o = run(sh);
    assert_success(&o);
    let exe = String::from_utf8(o.stdout).unwrap();
    assert_eq!(
        Path::new(exe.trim_end()),
        fs::canonicalize("/bin/sh").unwrap(),
        "{exe}"
    );
}

#[test]
fn agent_marker_claims_and_rules_apply() {
    let c = setup("claude-agent");
    assert_success(&c.init());
    fs::write(c.project.join("src/app.ts"), "local edit\n").unwrap();
    let command = "git --no-optional-locks checkout -- .";
    c.mark(command, "toolu_01AgentCheckout");
    assert_eq!(c.markers("pending").len(), 1);
    let o = c.tool(command);
    assert_eq!(o.status.code(), Some(77), "{}", stderr(&o));
    assert!(
        stderr(&o).starts_with("[saqta 1] Restored 1 file with uncommitted edits"),
        "{}",
        stderr(&o)
    );
    assert!(stderr(&o).ends_with(RELEASE_LINE), "{}", stderr(&o));
    assert_eq!(
        fs::read_to_string(c.project.join("src/app.ts")).unwrap(),
        "local edit\n"
    );
    assert!(c.markers("pending").is_empty());
    assert_eq!(c.markers("claimed").len(), 1);
    let log = c.log();
    assert_eq!(log[0]["command"], command);
    assert_eq!(log[0]["held"], true);
    let meta = &shown(&c.s, 1)["meta"];
    assert_eq!(meta["origin"], "claude");
    assert_eq!(meta["tool_use_id"], "toolu_01AgentCheckout");
    assert_eq!(meta["session"], SESSION);
    let text = c.saqta(&["log"]);
    assert!(!String::from_utf8_lossy(&text.stdout).contains("source "));
}

#[test]
fn person_command_is_kept_never_held() {
    let c = setup("claude-person");
    assert_success(&c.init());
    fs::write(c.project.join("src/app.ts"), "local edit\n").unwrap();
    let command = "git --no-optional-locks checkout -- .";
    let o = c.tool(command);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(o.stderr.is_empty(), "{}", stderr(&o));
    assert_eq!(
        fs::read_to_string(c.project.join("src/app.ts")).unwrap(),
        "committed\n"
    );
    let log = c.log();
    assert_eq!(log[0]["command"], format!("! {command}"));
    assert_eq!(log[0]["held"], false);
    assert_eq!(shown(&c.s, 1)["meta"]["origin"], "person");
    assert_success(&undo(&c.s, 1));
    assert_eq!(
        fs::read_to_string(c.project.join("src/app.ts")).unwrap(),
        "local edit\n"
    );
    let status = String::from_utf8_lossy(&c.saqta(&["status"]).stdout).into_owned();
    assert!(!status.contains("open hold"), "{status}");
}

#[test]
fn marker_needs_exact_quoted_match() {
    let c = setup("claude-match");
    assert_success(&c.init());
    c.mark("echo one", "toolu_01OneChar");
    let o = c.tool("echo onf");
    assert_success(&o);
    assert_eq!(o.stdout, b"onf\n");
    assert_eq!(c.markers("pending").len(), 1);
    assert_eq!(shown(&c.s, 1)["meta"]["origin"], "person");

    // The probe's command with single quotes, inside double quotes too.
    c.mark(FIXTURE_COMMAND, "toolu_01Quotes");
    let o = c.tool(FIXTURE_COMMAND);
    assert_success(&o);
    assert_eq!(o.stdout, b"a b|c$d|e'f|\n");
    let meta = &shown(&c.s, 2)["meta"];
    assert_eq!(meta["origin"], "claude");
    assert_eq!(
        meta["command"],
        encoded_path(Path::new(FIXTURE_COMMAND)),
        "meta.command is percent-encoded like every journal command"
    );
    assert_eq!(
        meta["command"],
        r#"printf '%25s|' "a b" 'c$d' "e'f" && echo"#
    );
    assert_eq!(meta["tool_use_id"], "toolu_01Quotes");

    // A subagent's call carries agent_id.
    let sub = payload("pre-bash-subagent.json");
    assert_eq!(sub["session_id"], SESSION);
    assert!(c.hook(&sub).stdout.is_empty());
    let o = c.tool(sub["tool_input"]["command"].as_str().unwrap());
    assert_success(&o);
    assert_eq!(o.stdout, b"from-subagent\n");
    let meta = &shown(&c.s, 3)["meta"];
    assert_eq!(meta["origin"], "claude");
    assert_eq!(meta["agent_id"], sub["agent_id"]);
    assert_eq!(meta["tool_use_id"], sub["tool_use_id"]);
    // Only the mismatched marker is still pending.
    assert_eq!(c.markers("pending").len(), 1);
    assert!(c.markers("pending")[0].ends_with("-toolu_01OneChar.json"));
}

fn post_failure(post: &Value) -> Value {
    // Built from the probe's PostToolUse payload. PostToolUseFailure carries
    // an error instead of tool_response.
    let mut v = post.clone();
    v["hook_event_name"] = json!("PostToolUseFailure");
    let object = v.as_object_mut().unwrap();
    object.remove("tool_response");
    object.insert("error".into(), json!("Exit code 1"));
    v
}

#[test]
fn unclaimed_marker_warns() {
    let c = setup("claude-unclaimed");
    assert_success(&c.init());
    let mut post = payload("post-bash.json");

    c.mark("echo never ran", "toolu_01Pending");
    post["tool_use_id"] = json!("toolu_01Pending");
    assert_eq!(c.hook(&post).stdout, UNCLAIMED.as_bytes());
    assert!(c.markers("pending").is_empty());
    let log = fs::read_to_string(c.home.join("logs/hook.log")).unwrap();
    assert!(log.contains("unclaimed marker"), "{log}");

    c.mark("echo failed unclaimed", "toolu_01Failure");
    post["tool_use_id"] = json!("toolu_01Failure");
    assert_eq!(c.hook(&post_failure(&post)).stdout, UNCLAIMED.as_bytes());
    assert!(c.markers("pending").is_empty());
}

#[test]
fn batch_alone_never_warns() {
    // A call that a permission rule, the classifier or the person denies fires
    // PreToolUse, never runs, and still appears in PostToolBatch.
    let c = setup("claude-batch-denied");
    assert_success(&c.init());
    c.mark("rm -rf build", "toolu_01Denied");
    let mut batch = payload("post-batch.json");
    batch["tool_calls"][0]["tool_use_id"] = json!("toolu_01Denied");
    batch["tool_calls"][0]["tool_response"] = json!("Permission to use Bash has been denied.");
    assert!(c.hook(&batch).stdout.is_empty());
    // A marker left here could claim the person's own identical command later.
    assert!(c.markers("pending").is_empty());
}

// Protects the rules for one-word commands, which arrive without quotes.
#[test]
fn one_word_agent_command_gets_the_rules() {
    let c = setup("claude-one-word-agent");
    assert_success(&c.init());
    let wipe = c.project.join("wipe.sh");
    fs::write(
        &wipe,
        "#!/bin/sh\ngit --no-optional-locks checkout -- src/app.ts\n",
    )
    .unwrap();
    fs::set_permissions(&wipe, fs::Permissions::from_mode(0o755)).unwrap();
    git(&c.s, &c.project, &["add", "wipe.sh"]);
    git(&c.s, &c.project, &["commit", "-qm", "wipe"]);
    fs::write(c.project.join("src/app.ts"), "local edit\n").unwrap();
    c.mark("./wipe.sh", "toolu_01Wipe");
    let cwd = CwdFile::new();
    let o = c.tool_bare("./wipe.sh", &cwd);
    assert_eq!(o.status.code(), Some(77), "{}", stderr(&o));
    assert_eq!(
        fs::read_to_string(c.project.join("src/app.ts")).unwrap(),
        "local edit\n"
    );
    assert_eq!(c.log()[0]["command"], "./wipe.sh");
    let meta = &shown(&c.s, 1)["meta"];
    assert_eq!(meta["origin"], "claude");
    assert_eq!(meta["tool_use_id"], "toolu_01Wipe");
    let mut post = payload("post-bash.json");
    post["tool_use_id"] = json!("toolu_01Wipe");
    assert!(c.hook(&post).stdout.is_empty());
}

// Protects the log: a person's one-word command shows as itself.
#[test]
fn one_word_person_command_shows_its_command() {
    let c = setup("claude-one-word-person");
    assert_success(&c.init());
    let cwd = CwdFile::new();
    let o = c.tool_bare("pwd", &cwd);
    assert_success(&o);
    assert_eq!(shown(&c.s, 1)["meta"]["origin"], "person");
    assert_eq!(c.log()[0]["command"], "! pwd");
}

// Protects each marker: text inside a quoted command can't claim another one.
#[test]
fn bare_form_cannot_claim_another_commands_marker() {
    let c = setup("claude-bare-spoof");
    assert_success(&c.init());
    c.mark("ls", "toolu_ls");
    let spoof = "echo x && eval ls < /dev/null";
    c.mark(spoof, "toolu_spoof");
    let cwd = CwdFile::new();
    assert_success(&c.tool_with_tail(spoof, &cwd));
    assert_eq!(shown(&c.s, 1)["meta"]["tool_use_id"], "toolu_spoof");
    assert_eq!(c.markers("pending").len(), 1);
    assert!(c.markers("pending")[0].ends_with("-toolu_ls.json"));
    let cwd = CwdFile::new();
    assert_success(&c.tool_bare("ls", &cwd));
    let meta = &shown(&c.s, 2)["meta"];
    assert_eq!(meta["origin"], "claude");
    assert_eq!(meta["tool_use_id"], "toolu_ls");
    assert!(c.markers("pending").is_empty());
}

// Protects the person's own command after Claude was denied the same one.
#[test]
fn denied_call_cannot_make_a_person_command_held() {
    let c = setup("claude-denied-then-person");
    assert_success(&c.init());
    fs::write(c.project.join("src/app.ts"), "local edit\n").unwrap();
    let command = "git checkout -- src/app.ts";
    c.mark(command, "toolu_denied");
    let mut batch = payload("post-batch.json");
    batch["tool_calls"][0]["tool_use_id"] = json!("toolu_denied");
    batch["tool_calls"][0]["tool_input"] = json!({ "command": command });
    batch["tool_calls"][0]["tool_response"] = json!(
        "Permission for this action was denied by the Claude Code auto mode classifier. Reason: [Destructive or Unwanted Actions]."
    );
    assert!(c.hook(&batch).stdout.is_empty());
    // Checked after the run, so a stale marker shows what it does to the person.
    let left = c.markers("pending");
    let o = c.tool(command);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(c.log()[0]["command"], format!("! {command}"));
    assert_eq!(shown(&c.s, 1)["meta"]["origin"], "person");
    assert_eq!(
        fs::read_to_string(c.project.join("src/app.ts")).unwrap(),
        "committed\n"
    );
    assert_success(&undo(&c.s, 1));
    assert_eq!(
        fs::read_to_string(c.project.join("src/app.ts")).unwrap(),
        "local edit\n"
    );
}

// Protects a background command whose prefix starts after its batch ended.
#[test]
fn background_marker_survives_the_batch() {
    let c = setup("claude-background-batch");
    assert_success(&c.init());
    let command = "echo late background";
    c.mark(command, "toolu_01LateBackground");
    let mut batch = payload("post-batch.json");
    batch["tool_calls"][0]["tool_use_id"] = json!("toolu_01LateBackground");
    batch["tool_calls"][0]["tool_input"] = json!({"command": command, "run_in_background": true});
    batch["tool_calls"][0]["tool_response"] = json!("Command running in background with ID: b1");
    assert!(c.hook(&batch).stdout.is_empty());
    assert_eq!(c.markers("pending").len(), 1);
    assert_success(&c.tool(command));
    let meta = &shown(&c.s, 1)["meta"];
    assert_eq!(meta["origin"], "claude");
    assert_eq!(meta["tool_use_id"], "toolu_01LateBackground");
}

// Protects the rules for heredoc commands, which arrive without < /dev/null.
#[test]
fn heredoc_agent_command_gets_the_rules() {
    let c = setup("claude-heredoc-agent");
    assert_success(&c.init());
    fs::write(c.project.join("src/app.ts"), "local edit\n").unwrap();
    let command = "cat <<'EOF' >/dev/null\nreset\nEOF\ngit checkout -- src/app.ts";
    c.mark(command, "toolu_01Heredoc");
    let cwd = CwdFile::new();
    let o = c.tool_own_input(command, &cwd);
    assert_eq!(o.status.code(), Some(77), "{}", stderr(&o));
    assert_eq!(
        fs::read_to_string(c.project.join("src/app.ts")).unwrap(),
        "local edit\n"
    );
    let meta = &shown(&c.s, 1)["meta"];
    assert_eq!(meta["origin"], "claude");
    assert_eq!(meta["tool_use_id"], "toolu_01Heredoc");
    let mut post = payload("post-bash.json");
    post["tool_use_id"] = json!("toolu_01Heredoc");
    assert!(c.hook(&post).stdout.is_empty());
}

// Protects redirect commands: claimed, and their cwd file is not recorded.
#[test]
fn redirect_agent_command_is_claimed() {
    let c = setup("claude-redirect-agent");
    assert_success(&c.init());
    let command = "wc -l < src/app.ts";
    c.mark(command, "toolu_01Redirect");
    let cwd = CwdFile::new();
    let o = c.tool_own_input(command, &cwd);
    assert_success(&o);
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "1");
    assert_eq!(shown(&c.s, 1)["meta"]["origin"], "claude");
    assert_eq!(c.log()[0]["counts"]["created"], 0);
}

// Protects the person's heredoc: shown as typed, and undo doesn't refuse.
#[test]
fn heredoc_person_command_displays_and_undoes() {
    let c = setup("claude-heredoc-person");
    assert_success(&c.init());
    let command = "cat <<'EOF' > note.txt\nhello\nEOF";
    let cwd = CwdFile::new();
    assert_success(&c.tool_own_input(command, &cwd));
    assert_eq!(
        fs::read_to_string(c.project.join("note.txt")).unwrap(),
        "hello\n"
    );
    // Claude Code reads the file, then removes it.
    cwd.remove();
    assert_eq!(
        c.log()[0]["command"],
        encoded_path(Path::new(&format!("! {command}")))
    );
    let o = undo(&c.s, 1);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(!c.project.join("note.txt").exists());
}

// A rejected call ends the turn with no PostToolBatch. The person then types
// the same command, which must stay theirs.
fn person_runs_after_rejection(c: &Claude) {
    let command = "git checkout -- src/app.ts";
    let o = c.tool(command);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(c.log()[0]["command"], format!("! {command}"));
    assert_eq!(shown(&c.s, 1)["meta"]["origin"], "person");
    assert!(c.markers("pending").is_empty());
    assert_eq!(
        fs::read_to_string(c.project.join("src/app.ts")).unwrap(),
        "committed\n"
    );
    assert_success(&undo(&c.s, 1));
    assert_eq!(
        fs::read_to_string(c.project.join("src/app.ts")).unwrap(),
        "local edit\n"
    );
    let log = fs::read_to_string(c.home.join("logs/hook.log")).unwrap();
    assert!(log.contains("already has a result"), "{log}");
}

// Protects the person's own command after they rejected the same one.
#[test]
fn rejected_call_cannot_make_a_person_command_held() {
    let c = setup("claude-rejected");
    assert_success(&c.init());
    fs::write(c.project.join("src/app.ts"), "local edit\n").unwrap();
    let transcript = c.start_call("git checkout -- src/app.ts", "toolu_rejected", false);
    for record in &rejected_records("toolu_rejected")[1..] {
        append(&transcript, &format!("{record}\n"));
    }
    person_runs_after_rejection(&c);
}

// Protects the same when the hook read the transcript in the middle of a write.
#[test]
fn partial_transcript_line_does_not_hide_a_rejection() {
    let c = setup("claude-rejected-partial");
    assert_success(&c.init());
    fs::write(c.project.join("src/app.ts"), "local edit\n").unwrap();
    let records = rejected_records("toolu_partial");
    let (written, rest) = records[0].split_at(records[0].find("toolu_partial").unwrap());
    let transcript = c.s.dir.join("transcript.jsonl");
    append(&transcript, written);
    c.mark_in(
        "git checkout -- src/app.ts",
        "toolu_partial",
        &transcript,
        false,
    );
    append(&transcript, &format!("{rest}\n{}\n", records[1]));
    person_runs_after_rejection(&c);
}

// Protects the rules for an approved call, which has no result while it runs.
#[test]
fn approved_call_with_a_transcript_is_claimed() {
    let c = setup("claude-approved");
    assert_success(&c.init());
    fs::write(c.project.join("src/app.ts"), "local edit\n").unwrap();
    let command = "git checkout -- src/app.ts";
    c.start_call(command, "toolu_approved", false);
    let o = c.tool(command);
    assert_eq!(o.status.code(), Some(77), "{}", stderr(&o));
    let meta = &shown(&c.s, 1)["meta"];
    assert_eq!(meta["origin"], "claude");
    assert_eq!(meta["tool_use_id"], "toolu_approved");
}

// Protects a background command: its first result only says it started.
#[test]
fn background_call_with_its_running_result_is_claimed() {
    let c = setup("claude-background-running");
    assert_success(&c.init());
    let command = "echo started late";
    let transcript = c.start_call(command, "toolu_running", true);
    let mut record: Value = serde_json::from_str(&rejected_records("toolu_running")[1]).unwrap();
    for denial in ["toolUseResult", "toolDenialKind", "toolDenialBeforeRun"] {
        record.as_object_mut().unwrap().remove(denial);
    }
    let result = &mut record["message"]["content"][0];
    result["is_error"] = json!(false);
    result["content"] = json!("Command running in background with ID: b1");
    append(&transcript, &format!("{record}\n"));
    assert_success(&c.tool(command));
    let meta = &shown(&c.s, 1)["meta"];
    assert_eq!(meta["origin"], "claude");
    assert_eq!(meta["tool_use_id"], "toolu_running");
}

// Protects the person's command after a background call was rejected.
#[test]
fn rejected_background_call_cannot_make_a_person_command_held() {
    let c = setup("claude-background-rejected");
    assert_success(&c.init());
    let command = "echo never started";
    let transcript = c.start_call(command, "toolu_bg_rejected", true);
    append(
        &transcript,
        &format!("{}\n", rejected_records("toolu_bg_rejected")[1]),
    );
    assert_success(&c.tool(command));
    assert_eq!(shown(&c.s, 1)["meta"]["origin"], "person");
    assert!(c.markers("pending").is_empty());
}

// Protects the rules when the transcript can't be read: claim as before.
#[test]
fn missing_transcript_claims_as_before() {
    let c = setup("claude-no-transcript");
    assert_success(&c.init());
    let command = "echo no transcript";
    c.mark_in(
        command,
        "toolu_no_file",
        &c.s.dir.join("no-such.jsonl"),
        false,
    );
    assert_success(&c.tool(command));
    assert_eq!(shown(&c.s, 1)["meta"]["tool_use_id"], "toolu_no_file");
}

#[test]
fn background_call_keeps_its_marker() {
    let c = setup("claude-background");
    assert_success(&c.init());
    let command = "sleep 0.1; echo background done";
    c.mark(command, "toolu_01Background");
    let mut post = payload("post-bash.json");
    post["tool_use_id"] = json!("toolu_01Background");
    post["tool_input"] = json!({"command": command, "run_in_background": true});
    assert!(c.hook(&post).stdout.is_empty());
    assert!(c.hook(&post_failure(&post)).stdout.is_empty());
    assert_eq!(c.markers("pending").len(), 1);
    let o = c.tool(command);
    assert_success(&o);
    assert_eq!(o.stdout, b"background done\n");
    let meta = &shown(&c.s, 1)["meta"];
    assert_eq!(meta["origin"], "claude");
    assert_eq!(meta["tool_use_id"], "toolu_01Background");
    assert!(c.markers("pending").is_empty());
}

#[test]
fn claimed_markers_are_cleaned_up() {
    let c = setup("claude-claimed-cleanup");
    assert_success(&c.init());
    let mut post = payload("post-bash.json");
    c.mark("echo ran", "toolu_01Claimed");
    assert_success(&c.tool("echo ran"));
    assert_eq!(c.markers("claimed").len(), 1);
    post["tool_use_id"] = json!("toolu_01Claimed");
    assert!(c.hook(&post).stdout.is_empty());
    assert!(c.markers("claimed").is_empty());

    c.mark("echo batch claimed", "toolu_01BatchClaimed");
    assert_success(&c.tool("echo batch claimed"));
    assert_eq!(c.markers("claimed").len(), 1);
    let mut batch = payload("post-batch.json");
    batch["tool_calls"][0]["tool_use_id"] = json!("toolu_01BatchClaimed");
    assert!(c.hook(&batch).stdout.is_empty());
    assert!(c.markers("claimed").is_empty());

    // Markers older than an hour go on any hook call.
    for kind in ["pending", "claimed"] {
        let dir = c.home.join("claude").join(kind).join(SESSION);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("00000000000000000001-toolu_01Old.json"),
            r#"{"tool_use_id":"toolu_01Old","command":"x"}"#,
        )
        .unwrap();
    }
    c.mark("echo fresh", "toolu_01Fresh");
    assert_eq!(c.markers("pending").len(), 1);
    assert!(c.markers("pending")[0].ends_with("-toolu_01Fresh.json"));
    assert!(c.markers("claimed").is_empty());
}

fn log_text(c: &Claude) -> String {
    let mut cmd = c.s.saqta(&["log"]);
    cmd.current_dir(&c.project).env("COLUMNS", "240");
    let o = run(cmd);
    assert_success(&o);
    String::from_utf8(o.stdout).unwrap()
}

#[test]
fn percent_tab_and_heredoc_commands_display_and_encode() {
    let c = setup("claude-percent");
    assert_success(&c.init());
    let printf = "printf '%s|%s\\n' \"50%\" \"a\tb\"";
    let heredoc = "cat <<'EOF'\n100% sure\nEOF";
    let mut expected = Vec::new();
    for (i, command) in [printf, heredoc, heredoc, printf].into_iter().enumerate() {
        let agent = i < 2;
        if agent {
            c.mark(command, &format!("toolu_01Percent{i}"));
        }
        // Claude Code sends a heredoc without ` < /dev/null`.
        let o = if command == heredoc {
            c.tool_own_input(command, &CwdFile::new())
        } else {
            c.tool(command)
        };
        assert_success(&o);
        let text = if agent {
            command.to_owned()
        } else {
            format!("! {command}")
        };
        expected.push(text);
    }
    assert_eq!(c.markers("pending").len(), 0);
    let log = c.log();
    let plain = log_text(&c);
    for (i, text) in expected.iter().enumerate() {
        let id = i + 1;
        let row = &log[expected.len() - 1 - i];
        assert_eq!(row["id"], id);
        assert_eq!(row["command"], encoded_path(Path::new(text)), "{row}");
        let line: String = text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        assert!(
            plain.lines().any(|l| l.ends_with(&line)),
            "{line:?}\n{plain}"
        );
        let show = c.saqta(&["show", &id.to_string()]);
        assert_success(&show);
        assert!(
            String::from_utf8_lossy(&show.stdout)
                .starts_with(&format!("{id}: {}", &line[..line.len().min(57)])),
            "{}",
            String::from_utf8_lossy(&show.stdout)
        );
        assert_eq!(shown(&c.s, id as u64)["meta"]["command"], row["command"]);
    }
    assert!(
        plain.contains("printf '%s|%s\\n' \"50%\" \"a b\""),
        "{plain}"
    );
    assert!(plain.contains("! cat <<'EOF' 100% sure EOF"), "{plain}");
    let status = c.saqta(&["status"]);
    assert_success(&status);
    assert!(String::from_utf8_lossy(&status.stdout).contains("printf '%s|%s"));
}

fn capped(text: &[u8]) -> String {
    let mut kept = text[..4096].to_vec();
    kept.extend_from_slice(format!(" ... ({} bytes)", text.len()).as_bytes());
    encoded_path(Path::new(OsStr::from_bytes(&kept)))
}

#[test]
fn large_commands_run_like_bash() {
    let c = setup("claude-large");
    assert_success(&c.init());
    let mut command = ":\n".repeat(60_000);
    command.push_str("printf 'done %s\\n' \"$((6 * 7))\"; echo err >&2; exit 3");
    assert!(c.invocation(command.as_bytes()).len() > 120_000);
    assert!(c.invocation(command.as_bytes()).len() < 128 * 1024);
    for agent in [true, false] {
        if agent {
            c.mark(&command, "toolu_01Large");
        }
        let mut direct = c.s.command("/bin/bash");
        direct
            .arg("-c")
            .arg(c.invocation(command.as_bytes()))
            .current_dir(&c.project);
        let a = run(direct);
        let b = c.tool(&command);
        assert_eq!(a.stdout, b"done 42\n");
        assert_eq!(
            (a.stdout, a.stderr, a.status.code()),
            (b.stdout, b.stderr, b.status.code())
        );
        let text = if agent {
            command.clone().into_bytes()
        } else {
            format!("! {command}").into_bytes()
        };
        let row = &c.log()[0];
        assert_eq!(row["command"], capped(&text));
    }
    assert_eq!(shown(&c.s, 1)["meta"]["origin"], "claude");
    assert_eq!(shown(&c.s, 2)["meta"]["origin"], "person");

    // The command reads its supervisor's argv: the origin argument stays small.
    let probe = format!("{}cat /proc/$PPID/cmdline > argv", ":\n".repeat(60_000));
    for agent in [true, false] {
        if agent {
            c.mark(&probe, "toolu_01Argv");
        }
        assert_success(&c.tool(&probe));
        let argv = fs::read(c.project.join("argv")).unwrap();
        let args: Vec<&[u8]> = argv.split(|&b| b == 0).collect();
        assert_eq!(args[1], b"__supervisor");
        let origin: Value = serde_json::from_slice(args[9]).unwrap();
        assert_eq!(origin["origin"], if agent { "claude" } else { "person" });
        assert!(args[9].len() < 32 * 1024, "{}", args[9].len());
        note(format!("origin argument: {} bytes", args[9].len()));
    }
}

#[test]
fn guard_denies_protected_file_edits() {
    let c = setup("claude-guard");
    assert_success(&c.init());
    fs::create_dir(c.user.join(".claude")).unwrap();
    std::os::unix::fs::symlink(
        c.project.join(".claude/settings.local.json"),
        c.project.join("link.json"),
    )
    .unwrap();
    std::os::unix::fs::symlink(c.project.join(".claude"), c.project.join("cfg")).unwrap();
    // The kernel goes through `dirlink` before it applies `..`, so it never
    // reaches the settings. By text, `dirlink/..` is the project itself.
    let elsewhere = c.s.dir.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, c.project.join("dirlink")).unwrap();
    let edit = |tool: &str, key: &str, path: &str| {
        let mut p = payload(if tool == "Write" {
            "pre-write.json"
        } else {
            "pre-edit.json"
        });
        p["tool_name"] = json!(tool);
        p["cwd"] = json!(c.project);
        p["tool_input"] = json!({ key: path, "old_string": "a", "new_string": "b" });
        c.hook(&p).stdout
    };
    let settings = c.settings();
    let in_store = c.home.join("claude/pending/forged.json");
    let user_settings = c.user.join(".claude/settings.json");
    for (tool, key, path) in [
        ("Edit", "file_path", settings.to_str().unwrap()),
        ("Write", "file_path", in_store.to_str().unwrap()),
        (
            "NotebookEdit",
            "notebook_path",
            user_settings.to_str().unwrap(),
        ),
        ("MultiEdit", "file_path", ".claude/settings.json"),
        ("Edit", "file_path", "link.json"),
        ("Write", "file_path", "cfg/settings.local.json"),
        ("Edit", "file_path", "src/../.claude/settings.local.json"),
        ("Edit", "file_path", "dirlink/../link.json"),
        ("Write", "file_path", "dirlink/../cfg/settings.local.json"),
    ] {
        assert_eq!(
            String::from_utf8(edit(tool, key, path)).unwrap(),
            DENY,
            "{tool} {path}"
        );
    }
    for path in ["src/app.ts", ".claude/commands/review.md", "README.md"] {
        assert!(edit("Edit", "file_path", path).is_empty(), "{path}");
        assert!(edit("Write", "file_path", path).is_empty(), "{path}");
    }
    assert!(c.hook_bytes(b"not json").stdout.is_empty());
    let mut missing = payload("pre-edit.json");
    missing["tool_input"] = json!({});
    assert!(c.hook(&missing).stdout.is_empty());
    let log = fs::read_to_string(c.home.join("logs/hook.log")).unwrap();
    assert!(log.contains("claude hook: expected"), "{log}");
    assert!(log.contains("claude hook: missing file_path"), "{log}");
}

#[test]
fn shell_form_hook_cannot_write_the_store() {
    let c = setup("claude-shell-form");
    fs::write(c.s.dir.join("payload.json"), fixture("pre-bash.json")).unwrap();
    let mut cmd =
        c.s.exec(&["-c", "saqta hook claude < ../../payload.json; echo exit=$?"]);
    cmd.current_dir(&c.project);
    let o = run(cmd);
    assert_success(&o);
    assert_eq!(o.stdout, b"exit=0\n");
    assert!(c.markers("pending").is_empty());
    let id = last_id(&c.s);
    let shown = shown(&c.s, id);
    assert!(
        shown["effects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["op"] == "blocked"),
        "{shown}"
    );
}

#[test]
fn group_sigterm_leaves_nothing() {
    let c = setup("claude-sigterm");
    assert_success(&c.init());
    if c.s
        .command("setsid")
        .arg("--help")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_err()
    {
        note("SKIP: setsid is not installed");
        return;
    }
    let seed =
        c.s.tag
            .bytes()
            .fold(0u64, |n, b| n.wrapping_mul(31).wrapping_add(b as u64));
    let a = format!("317.{seed}");
    let b = format!("318.{seed}");
    let command = format!(
        "sh -c 'trap \"\" TERM; sleep {a}; true' & setsid sleep {b} & echo started > started; wait"
    );
    let invocation = c.invocation(command.as_bytes());
    let mut setsid = c.s.command("setsid");
    setsid
        .arg("-w")
        .arg(c.script())
        .arg(&invocation)
        .current_dir(&c.project)
        .env("CLAUDE_CODE_SESSION_ID", SESSION);
    let running = Running::spawn(setsid, None);
    wait_until(Duration::from_secs(5), || {
        !find_processes(&a).is_empty() && !find_processes(&b).is_empty()
    });
    let invocation = invocation.into_string().unwrap();
    let leader = find_processes(&invocation)
        .into_iter()
        .find(|&pid| {
            fs::read(format!("/proc/{pid}/cmdline"))
                .is_ok_and(|c| c.split(|&b| b == 0).nth(1) == Some(b"__claude-shell"))
        })
        .expect("the wrapper is running");
    assert_eq!(
        process_group(leader),
        leader,
        "the wrapper leads its session"
    );
    let start = Instant::now();
    signal(-leader, libc::SIGTERM);
    wait_until(Duration::from_secs(5), || {
        find_processes(&a).is_empty()
            && find_processes(&b).is_empty()
            && find_processes(&invocation).is_empty()
    });
    note(format!("tree gone after SIGTERM: {:?}", start.elapsed()));
    let o = running.output();
    assert!(
        o.status.code().is_some() || o.status.signal().is_some(),
        "{:?}",
        o.status
    );
    wait_until(Duration::from_secs(3), || c.s.run_markers().is_empty());
}

#[test]
fn release_refuses_from_tool_commands() {
    let c = setup("claude-release");
    assert_success(&c.init());
    let config = c.user.join(".config/saqta");
    fs::create_dir_all(&config).unwrap();
    // Relax only the terminal check. Supervisor ancestry still refuses.
    fs::write(
        config.join("config.toml"),
        "release_without_terminal = true\n",
    )
    .unwrap();
    let person = c.tool("env -u SAQTA_SUPERVISED saqta release 1");
    c.mark("env -u SAQTA_SUPERVISED saqta release 1", "toolu_01Release");
    let agent = c.tool("env -u SAQTA_SUPERVISED saqta release 1");
    for o in [person, agent] {
        assert_eq!(o.status.code(), Some(125), "{}", stderr(&o));
        assert!(
            stderr(&o).contains("release must be run by a person in their own terminal"),
            "{}",
            stderr(&o)
        );
    }
    assert_eq!(shown(&c.s, 2)["meta"]["origin"], "claude");
}

fn effects(c: &Claude, id: u64) -> Vec<Value> {
    shown(&c.s, id)["effects"].as_array().unwrap().clone()
}

// Protects undo of every Claude Code command: the cwd file Claude Code writes
// and then removes must not make undo refuse.
#[test]
fn undo_works_after_claude_code_removes_its_cwd_file() {
    let c = setup("claude-cwd-undo");
    assert_success(&c.init());
    let command = "printf 'agent\\n' >> src/app.ts";
    for agent in [true, false] {
        let cwd = CwdFile::new();
        if agent {
            c.mark(command, "toolu_01CwdFile");
        }
        let o = c.tool_with_tail(command, &cwd);
        assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
        assert_eq!(
            fs::read_to_string(c.project.join("src/app.ts")).unwrap(),
            "committed\nagent\n"
        );
        // Claude Code reads the file, then removes it.
        assert_eq!(
            fs::read_to_string(&cwd.path).unwrap().trim_end(),
            c.project.to_str().unwrap()
        );
        cwd.remove();
        let id = last_id(&c.s);
        let undone = undo(&c.s, id);
        assert_eq!(undone.status.code(), Some(0), "{}", stderr(&undone));
        assert_eq!(
            fs::read_to_string(c.project.join("src/app.ts")).unwrap(),
            "committed\n"
        );
        assert!(
            !effects(&c, id).iter().any(|e| e["path"] == cwd.text()),
            "{:?}",
            effects(&c, id)
        );
        let row = c
            .log()
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .unwrap()
            .clone();
        assert_eq!(row["counts"]["created"], 0, "{row}");
        let meta = &shown(&c.s, id)["meta"];
        assert_eq!(meta["cwd_file"], cwd.text());
        assert_eq!(meta["origin"], if agent { "claude" } else { "person" });
    }
}

// Protects existing data at the cwd file path: only a new file is skipped.
#[test]
fn claude_code_cwd_file_never_hides_existing_data() {
    let c = setup("claude-cwd-existing");
    assert_success(&c.init());

    // (a) A regular file: its old version is kept.
    if tmp_is_tmpfs() {
        note("SKIP: /tmp is tmpfs, which Saqta never captures; case (a) needs a disk /tmp");
    } else {
        let cwd = CwdFile::new();
        fs::write(&cwd.path, "precious").unwrap();
        assert_success(&c.tool_with_tail("true", &cwd));
        let id = last_id(&c.s);
        assert!(
            effects(&c, id).iter().any(|e| e["op"] == "modify"
                && e["path"] == cwd.text()
                && e["quarantine"].as_str().is_some_and(|q| !q.is_empty())),
            "{:?}",
            effects(&c, id)
        );
        assert_success(&undo(&c.s, id));
        assert_eq!(fs::read_to_string(&cwd.path).unwrap(), "precious");
    }

    // (b) A symlink to a project file: the target is captured.
    let cwd = CwdFile::new();
    let notes = c.project.join("notes.txt");
    fs::write(&notes, "my notes").unwrap();
    std::os::unix::fs::symlink(&notes, &cwd.path).unwrap();
    assert_success(&c.tool_with_tail("true", &cwd));
    assert_eq!(
        fs::read_to_string(&notes).unwrap().trim_end(),
        c.project.to_str().unwrap()
    );
    let id = last_id(&c.s);
    assert!(
        effects(&c, id).iter().any(|e| e["op"] == "modify"
            && e["path"] == notes.to_str().unwrap()
            && e["quarantine"].as_str().is_some_and(|q| !q.is_empty())),
        "{:?}",
        effects(&c, id)
    );
    assert_success(&undo(&c.s, id));
    assert_eq!(fs::read_to_string(&notes).unwrap(), "my notes");
    drop(cwd);

    // (c) A dangling symlink to a new project file: the creation is recorded.
    let cwd = CwdFile::new();
    let fresh = c.project.join("new.txt");
    std::os::unix::fs::symlink(&fresh, &cwd.path).unwrap();
    assert_success(&c.tool_with_tail("true", &cwd));
    assert!(fresh.exists());
    let id = last_id(&c.s);
    assert!(
        effects(&c, id)
            .iter()
            .any(|e| e["op"] == "create" && e["path"] == fresh.to_str().unwrap()),
        "{:?}",
        effects(&c, id)
    );
    assert_success(&undo(&c.s, id));
    assert!(!fresh.exists());
}

// Protects the hold advice: it names a place where release works, and a !
// command through Claude Code is still refused.
#[test]
fn person_release_through_claude_code_is_refused() {
    let c = setup("claude-release-person");
    assert_success(&c.init());
    fs::write(c.project.join("src/app.ts"), "local edit\n").unwrap();
    let command = "git --no-optional-locks checkout -- .";
    c.mark(command, "toolu_01HoldForRelease");
    let o = c.tool(command);
    assert_eq!(o.status.code(), Some(77), "{}", stderr(&o));
    assert!(stderr(&o).ends_with(RELEASE_LINE), "{}", stderr(&o));
    let mut release = c.tool_command(b"saqta release 1");
    release.env("CLAUDECODE", "1");
    let o = run(release);
    assert_eq!(o.status.code(), Some(125), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("release must be run by a person in their own terminal"),
        "{}",
        stderr(&o)
    );
    assert!(stderr(&o).contains("separate terminal"), "{}", stderr(&o));
    assert_eq!(
        fs::read_to_string(c.project.join("src/app.ts")).unwrap(),
        "local edit\n"
    );
    let status = c.saqta(&["status"]);
    assert!(
        String::from_utf8_lossy(&status.stdout).contains("open hold: 1"),
        "{}",
        String::from_utf8_lossy(&status.stdout)
    );
}

#[test]
// Protects F16: a ! dismiss runs inside the Claude Code session and is refused with the hint.
fn person_dismiss_through_claude_code_is_refused() {
    let c = setup("claude-dismiss-person");
    assert_success(&c.init());
    fs::write(c.project.join("src/app.ts"), "local edit\n").unwrap();
    let command = "git --no-optional-locks checkout -- .";
    c.mark(command, "toolu_01HoldForDismiss");
    let o = c.tool(command);
    assert_eq!(o.status.code(), Some(77), "{}", stderr(&o));
    assert!(stderr(&o).ends_with(RELEASE_LINE), "{}", stderr(&o));
    let mut dismiss = c.tool_command(b"saqta dismiss 1");
    dismiss.env("CLAUDECODE", "1");
    let o = run(dismiss);
    assert_eq!(o.status.code(), Some(125), "{}", stderr(&o));
    assert!(
        stderr(&o).contains(
            "saqta: dismiss must be run by a person in their own terminal. In Claude Code, a ! command runs inside the agent session, so use a separate terminal.\n"
        ),
        "{}",
        stderr(&o)
    );
    assert_eq!(
        fs::read_to_string(c.project.join("src/app.ts")).unwrap(),
        "local edit\n"
    );
    let status = c.saqta(&["status"]);
    assert!(
        String::from_utf8_lossy(&status.stdout).contains("open hold: 1"),
        "{}",
        String::from_utf8_lossy(&status.stdout)
    );
}

// ---------------------------------------------------------------- ownership
// Whose change is it (docs/decisions/0035), with Claude Code's own origins.

impl Claude {
    // An agent Bash call: its PreToolUse marker, then the call.
    fn agent(&self, command: &str, tool_use_id: &str) -> Output {
        self.mark(command, tool_use_id);
        if command.contains('<') {
            self.tool_own_input(command, &CwdFile::new())
        } else {
            self.tool(command)
        }
    }
    // A file call as Claude Code runs it: PreToolUse, the file replaced
    // through a temp file in the same folder (a new inode, as Step 0 of
    // dogfood2-fixes measured for Write and Edit), then PostToolUse unless
    // the call stays open.
    fn file_call(
        &self,
        tool: &str,
        tool_use_id: &str,
        name: &str,
        bytes: Option<&[u8]>,
        close: bool,
    ) {
        let path = self.project.join(name);
        let mut pre = payload(if tool == "Write" {
            "pre-write.json"
        } else {
            "pre-edit.json"
        });
        pre["tool_use_id"] = json!(tool_use_id);
        pre["cwd"] = json!(self.project);
        pre["transcript_path"] = json!(self.s.dir.join("transcript.jsonl"));
        pre["tool_input"]["file_path"] = json!(path);
        assert!(self.hook(&pre).stdout.is_empty());
        if let Some(bytes) = bytes {
            let file = path.file_name().unwrap().to_str().unwrap();
            let temp = path.with_file_name(format!(".{file}.tmp.claude"));
            fs::write(&temp, bytes).unwrap();
            fs::rename(&temp, &path).unwrap();
        }
        if close {
            let mut post = pre;
            post["hook_event_name"] = json!("PostToolUse");
            post["tool_response"] = json!({"filePath": path});
            assert!(self.hook(&post).stdout.is_empty());
        }
    }
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.project.join(name)).unwrap()
    }
}

// Dogfood session 2, command 214: the agent appended to a committed file with
// `cat >>`, then discarded its own change with git restore. No hold, no notice.
#[test]
fn discarding_the_agents_own_append_after_a_write_and_commit_is_silent() {
    let c = setup("claude-own-214");
    assert_success(&c.init());
    let helpers = "export function load(file: string) {\n    return file;\n}\n";
    c.file_call(
        "Write",
        "toolu_01OwnWrite",
        "src/helpers.ts",
        Some(helpers.as_bytes()),
        true,
    );
    assert_success(&c.agent(
        "git --no-optional-locks add src/helpers.ts && git --no-optional-locks commit -q -m 'Share helpers'",
        "toolu_01OwnCommit",
    ));
    let append = "cd src && cat >> helpers.ts <<'EOF'\n\n/** EXPERIMENT: cached loader. */\nexport const cache = new Map<string, string>();\nEOF\necho \"// scratch experiment\" > experiment.ts";
    assert_success(&c.agent(append, "toolu_01OwnAppend"));
    assert_ne!(c.read("src/helpers.ts"), helpers);
    let discard = "git --no-optional-locks restore src/helpers.ts && git --no-optional-locks clean -n && git --no-optional-locks clean -f src/experiment.ts && git --no-optional-locks status --short | wc -l && tail -3 src/helpers.ts";
    let o = c.agent(discard, "toolu_01OwnRestore");
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(stderr(&o), "");
    assert_eq!(c.read("src/helpers.ts"), helpers);
    assert!(!c.project.join("src/experiment.ts").exists());
    let shown = shown(&c.s, 4);
    assert_eq!(shown["held"], false);
    assert_eq!(shown["meta"]["origin"], "claude");
    assert_eq!(shown["meta"]["session"], SESSION);
    assert!(
        shown["agent_changes"].to_string().contains("helpers.ts"),
        "{shown}"
    );
}

#[test]
fn a_persons_bang_command_between_append_and_discard_holds() {
    let c = setup("claude-own-person-between");
    assert_success(&c.init());
    assert_success(&c.agent("printf 'agent\\n' >> src/app.ts", "toolu_01OwnAgentAppend"));
    let o = c.tool("printf 'person\\n' >> src/app.ts");
    assert_success(&o);
    assert_eq!(shown(&c.s, 2)["meta"]["origin"], "person");
    let o = c.agent(
        "git --no-optional-locks checkout -- src/app.ts",
        "toolu_01OwnDiscard",
    );
    assert_eq!(o.status.code(), Some(77), "{}", stderr(&o));
    assert_eq!(c.read("src/app.ts"), "committed\nagent\nperson\n");
}

#[test]
fn a_precious_file_the_agent_wrote_and_edited_is_its_own() {
    let c = setup("claude-own-precious");
    assert_success(&c.init());
    c.file_call(
        "Write",
        "toolu_01OwnDb",
        "data.sqlite",
        Some(b"agent rows v1\0"),
        true,
    );
    let before = fs::metadata(c.project.join("data.sqlite")).unwrap();
    c.file_call(
        "Edit",
        "toolu_01OwnDbEdit",
        "data.sqlite",
        Some(b"agent rows v2\0"),
        true,
    );
    use std::os::unix::fs::MetadataExt;
    assert_ne!(
        fs::metadata(c.project.join("data.sqlite")).unwrap().ino(),
        before.ino(),
        "the Edit replaces the inode, like Claude Code"
    );
    let o = c.agent("rm data.sqlite", "toolu_01OwnDbRm");
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(!c.project.join("data.sqlite").exists());

    // The person's own precious files: made outside Saqta, and with `!`.
    fs::write(c.project.join("person.sqlite"), b"person rows\0").unwrap();
    let o = c.agent("rm person.sqlite", "toolu_01OwnPersonRm");
    assert_eq!(o.status.code(), Some(77), "{}", stderr(&o));
    assert_eq!(
        fs::read(c.project.join("person.sqlite")).unwrap(),
        b"person rows\0"
    );
    assert_success(&c.tool("printf 'bang rows' > bang.sqlite"));
    let o = c.agent("rm bang.sqlite", "toolu_01OwnBangRm");
    assert_eq!(o.status.code(), Some(77), "{}", stderr(&o));
    assert_eq!(c.read("bang.sqlite"), "bang rows");
}

#[test]
fn an_open_file_call_on_the_path_leaves_the_change_the_persons() {
    let c = setup("claude-own-open-call");
    assert_success(&c.init());
    assert_success(&c.agent("printf 'agent\\n' >> src/app.ts", "toolu_01OwnOpenAppend"));
    // An Edit that Claude Code hasn't reported finished, and that could still write.
    c.file_call("Edit", "toolu_01OwnOpenEdit", "src/app.ts", None, false);
    let o = c.agent(
        "git --no-optional-locks checkout -- src/app.ts",
        "toolu_01OwnOpenDiscard",
    );
    assert_eq!(o.status.code(), Some(77), "{}", stderr(&o));
    assert_eq!(c.read("src/app.ts"), "committed\nagent\n");
}

mod quoting {
    use super::*;
    use proptest::prelude::*;

    fn hook_quote(bytes: &[u8]) -> Vec<u8> {
        let mut out = b"'".to_vec();
        for &b in bytes {
            if b == b'\'' {
                out.extend_from_slice(b"'\\''");
            } else {
                out.push(b);
            }
        }
        out.push(b'\'');
        out
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]
        #[test]
        fn claude_shell_quoting_matches_bash(bytes in prop::collection::vec(1u8..=255, 0..256), variant in 0usize..4) {
            let c = setup("claude-quoting");
            assert_success(&c.init());
            let mut command = b"printf '%s' ".to_vec();
            command.extend(hook_quote(&bytes));
            command.extend_from_slice(match variant {
                0 => b"; printf 'stderr\\n' >&2; exit 9".as_slice(),
                1 => b"\ncat <<'EOF_SAQTA'\n$hello `literal` \\ ' \" & ; unicode: \xce\xbb\nEOF_SAQTA\n",
                2 => b"; x='a$b'; printf '%s' \"$x\"; true & wait",
                _ => b"; printf '%s' 'quote '\\'' backslash \\'; exit 0",
            });
            let invocation = c.invocation(&command);
            let mut direct = c.s.command("/bin/bash");
            direct.arg("-c").arg(&invocation).current_dir(&c.project);
            let a = run(direct);
            let b = run(c.tool_command(&command));
            prop_assert_eq!((a.stdout, a.stderr, a.status.code()), (b.stdout, b.stderr, b.status.code()));
            let log = c.log();
            prop_assert_eq!(log.as_array().unwrap().len(), 1);
            let mut expected = b"! ".to_vec();
            expected.extend_from_slice(&command);
            prop_assert_eq!(
                common::encoded_path(Path::new(OsStr::from_bytes(&expected))),
                log[0]["command"].as_str().unwrap()
            );
        }
    }
}

#[test]
fn doctor_reports_the_claude_code_installation() {
    let c = setup("claude-doctor");
    let checks = |o: Output| -> Vec<(String, String)> {
        let v: Value = serde_json::from_slice(&o.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&o.stdout)));
        v["checks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["name"].as_str().unwrap().starts_with("Claude Code"))
            .map(|c| {
                (
                    c["name"].as_str().unwrap().to_owned(),
                    c["status"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    };
    assert!(checks(c.saqta(&["doctor", "--json"])).is_empty());
    assert_success(&c.init());
    let pair = |n: &str, s: &str| (n.to_owned(), s.to_owned());
    assert_eq!(
        checks(c.tool("saqta doctor --json")),
        [
            pair("Claude Code script", "ok"),
            pair("Claude Code settings", "ok"),
            pair("Claude Code shell", "ok"),
        ]
    );
    assert_eq!(
        checks(c.saqta(&["doctor", "--json"])),
        [
            pair("Claude Code script", "ok"),
            pair("Claude Code settings", "ok"),
            pair("Claude Code shell", "info"),
        ]
    );
    let mut inside = c.s.saqta(&["doctor", "--json"]);
    inside
        .current_dir(&c.project)
        .env("CLAUDE_CODE_SHELL_PREFIX", c.script());
    assert_eq!(checks(run(inside))[2], pair("Claude Code shell", "fail"));

    // Inside Claude Code in a Saqta checkout, doctor explains instead of
    // suggesting init.
    let repo = c.user.join("saqta-checkout");
    fs::create_dir(&repo).unwrap();
    git(&c.s, &repo, &["init", "-q"]);
    fs::write(repo.join("Cargo.toml"), "[package]\nname = \"saqta\"\n").unwrap();
    let mut own = c.s.saqta(&["doctor", "--json"]);
    own.current_dir(&repo).env("CLAUDECODE", "1");
    let o = run(own);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let check = v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "Claude Code")
        .unwrap()
        .clone();
    assert_eq!(check["status"], "info", "{check}");
    assert!(
        check["advice"]
            .as_str()
            .unwrap()
            .contains("can't protect its own repository"),
        "{check}"
    );
}

// What the M7a binary wrote: four hook groups, with PostToolUse and
// PostToolUseFailure for Bash only. Built from this binary's install by M7a's
// rule and serializer, with the registry's recorded bytes to match, as if the
// M7a binary had run init.
fn make_m7a_install(c: &Claude) {
    assert_success(&c.init());
    let mut v = c.settings_json();
    let hook = our_hook(BIN);
    v["hooks"] = json!({
        "PreToolUse": [{"matcher":"Bash|Edit|MultiEdit|Write|NotebookEdit","hooks":[hook.clone()]}],
        "PostToolUse": [{"matcher":"Bash","hooks":[hook.clone()]}],
        "PostToolUseFailure": [{"matcher":"Bash","hooks":[hook.clone()]}],
        "PostToolBatch": [{"hooks":[hook]}],
    });
    let mut bytes = serde_json::to_vec_pretty(&v).unwrap();
    bytes.push(b'\n');
    fs::write(c.settings(), &bytes).unwrap();
    let registry_path = c.home.join("claude-installs.json");
    let mut registry: Value = serde_json::from_slice(&fs::read(&registry_path).unwrap()).unwrap();
    let changes = registry[0]["changes"].as_array_mut().unwrap();
    let change = changes
        .iter_mut()
        .find(|ch| {
            ch["path"]
                .as_str()
                .unwrap()
                .ends_with(".claude/settings.local.json")
        })
        .unwrap();
    change["after"] = json!(bytes);
    fs::write(&registry_path, serde_json::to_vec(&registry).unwrap()).unwrap();
}

#[test]
fn uninstall_removes_an_m7a_install() {
    let c = setup("claude-uninstall-m7a");
    // Unchanged since the M7a install: the exact original bytes return.
    fs::create_dir(c.project.join(".claude")).unwrap();
    let original = b"{ \"model\" : \"x\" }\n";
    fs::write(c.settings(), original).unwrap();
    make_m7a_install(&c);
    assert_success(&c.uninstall());
    assert_eq!(fs::read(c.settings()).unwrap(), original);
    assert!(!c.script().exists());

    // Edited since: only Saqta's own entries go.
    fs::remove_file(c.settings()).unwrap();
    make_m7a_install(&c);
    let mut v = c.settings_json();
    v["permissions"]["allow"] = json!(["Bash(npm test:*)"]);
    fs::write(c.settings(), serde_json::to_vec(&v).unwrap()).unwrap();
    assert_success(&c.uninstall());
    assert_eq!(
        c.settings_json(),
        json!({"permissions": {"allow": ["Bash(npm test:*)"]}})
    );
    assert!(!c.script().exists());
}

#[test]
fn init_repairs_an_old_install() {
    let c = setup("claude-old-install");
    fs::create_dir(c.project.join(".claude")).unwrap();
    let original = b"{ \"model\" : \"x\" }\n";
    fs::write(c.settings(), original).unwrap();
    make_m7a_install(&c);
    let settings = fs::read(c.settings()).unwrap();
    let status = String::from_utf8_lossy(&c.saqta(&["status"]).stdout).into_owned();
    assert!(status.contains("hooks 2/10"), "{status}");
    let doctor: Value = serde_json::from_slice(&c.saqta(&["doctor", "--json"]).stdout).unwrap();
    let check = doctor["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "Claude Code settings")
        .unwrap()
        .clone();
    assert_eq!(check["status"], "fail");
    assert!(
        check["advice"]
            .as_str()
            .unwrap()
            .ends_with("exec-form hooks 2/10; deny rules 9/9; run saqta init"),
        "{check}"
    );
    // Status and doctor change nothing. Init removes the old setup, then
    // installs this one.
    assert_eq!(fs::read(c.settings()).unwrap(), settings);
    let o = c.init();
    assert_success(&o);
    let out = String::from_utf8_lossy(&o.stdout);
    let repairing = format!(
        "Repairing {}: its Claude Code settings are from another saqta binary or an older version",
        c.project.display()
    );
    assert!(out.lines().any(|l| l == repairing), "{out}");
    assert!(out.contains("Restart Claude Code in this project"), "{out}");
    let status = String::from_utf8_lossy(&c.saqta(&["status"]).stdout).into_owned();
    assert!(status.contains("hooks 10/10"), "{status}");
    // A second init finds nothing to repair.
    let again = String::from_utf8_lossy(&c.init().stdout).into_owned();
    assert!(again.contains("Already configured"), "{again}");
    assert!(!again.contains("Repairing"), "{again}");
    // Uninstall still returns the exact bytes from before the old install.
    assert_success(&c.uninstall());
    assert_eq!(fs::read(c.settings()).unwrap(), original);
}

// A subagent's rejected call is recorded in its own transcript. Its marker must
// still never claim the person's identical `!` command.
#[test]
fn subagent_rejected_bash_call_is_never_claimed() {
    let c = setup("claude-subagent-rejected");
    assert_success(&c.init());
    fs::write(c.project.join("src/app.ts"), "local edit\n").unwrap();
    let transcript = c.s.dir.join("session.jsonl");
    fs::write(&transcript, "").unwrap();
    let mut p = payload("pre-bash-subagent.json");
    p["tool_input"]["command"] = json!("git checkout -- src/app.ts");
    p["tool_use_id"] = json!("toolu_subagent_rejected");
    p["transcript_path"] = json!(transcript);
    p["cwd"] = json!(c.project);
    assert!(c.hook(&p).stdout.is_empty());
    let agent =
        c.s.dir
            .join("session/subagents/agent-a0fixture0subagent.jsonl");
    fs::create_dir_all(agent.parent().unwrap()).unwrap();
    append(
        &agent,
        &format!("{}\n", rejected_records("toolu_subagent_rejected")[1]),
    );
    person_runs_after_rejection(&c);
}

#[test]
fn subagent_stop_clears_its_markers() {
    let c = setup("claude-subagent-stop");
    assert_success(&c.init());
    let mark = |id: &str, agent: Option<&str>, background: bool| {
        let mut p = payload("pre-bash-subagent.json");
        p["tool_use_id"] = json!(id);
        p["cwd"] = json!(c.project);
        p["transcript_path"] = json!(c.s.dir.join("session.jsonl"));
        match agent {
            Some(agent) => p["agent_id"] = json!(agent),
            None => {
                p.as_object_mut().unwrap().remove("agent_id");
            }
        }
        if background {
            p["tool_input"]["run_in_background"] = json!(true);
        }
        assert!(c.hook(&p).stdout.is_empty());
    };
    mark("toolu_fore", Some("a0fixture0subagent"), false);
    mark("toolu_back", Some("a0fixture0subagent"), true);
    mark("toolu_other", Some("a0other"), false);
    mark("toolu_main", None, false);
    let stop = json!({
        "session_id": SESSION,
        "transcript_path": c.s.dir.join("session.jsonl"),
        "cwd": c.project,
        "hook_event_name": "SubagentStop",
        "agent_id": "a0fixture0subagent",
        "agent_type": "general-purpose",
        "agent_transcript_path": c.s.dir.join("session/subagents/agent-a0fixture0subagent.jsonl"),
        "stop_hook_active": false,
    });
    assert!(c.hook(&stop).stdout.is_empty());
    let left: Vec<String> = c
        .markers("pending")
        .iter()
        .map(|n| n[21..n.len() - 5].to_owned())
        .collect();
    let mut left = left;
    left.sort();
    assert_eq!(left, ["toolu_back", "toolu_main", "toolu_other"]);
    let log = fs::read_to_string(c.home.join("logs/hook.log")).unwrap();
    assert_eq!(
        log.matches("cleared marker of a subagent that stopped")
            .count(),
        1,
        "{log}"
    );
}
