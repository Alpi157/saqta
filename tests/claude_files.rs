// Claude Code's file tools (Edit, Write, MultiEdit, NotebookEdit) as Saqta
// commands. The payloads are the real ones Claude Code 2.1.339 sent in two
// probes (tests/fixtures/claude-code/file-tools/README.md). Between events a
// test does what Claude Code did to the file: replace it, or write in place.
mod common;
use common::*;
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

const S1: &str = "00000000-0000-4000-8000-000000000001";
const S2: &str = "00000000-0000-4000-8000-000000000002";
const AGENT: &str = "a0000000000000001";
const NOTEBOOK: &str = "{\"cells\":[{\"cell_type\":\"code\",\"execution_count\":null,\"id\":\"c1\",\"metadata\":{},\"outputs\":[],\"source\":[\"print(1)\"]}],\"metadata\":{},\"nbformat\":4,\"nbformat_minor\":5}\n";
const DENY: &str = r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"Saqta protects this file. A person can change it from their own terminal, for example with saqta uninstall --claude."}}"#;
const TOO_LARGE: &str = r#"{"systemMessage":"[saqta] This tool call is too large for Saqta to read. If it changes files, saqta undo can't reverse it."}"#;
const PENDING: &str = "is a Claude Code file edit that is still open; Saqta records it when Claude Code reports the call finished";

fn fixture(name: &str) -> String {
    fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/claude-code/file-tools")
            .join(name),
    )
    .unwrap()
}

// What Claude Code does for an approved edit: a temp file in the same folder
// with the target's mode, renamed over the target.
fn replace_like_claude(path: &Path, bytes: &[u8]) {
    let mode = fs::metadata(path).map_or(0o644, |m| m.permissions().mode() & 0o7777);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let temp = path.with_file_name(format!(
        ".{}.claude-tmp",
        path.file_name().unwrap().to_str().unwrap()
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&temp)
        .unwrap();
    file.write_all(bytes).unwrap();
    drop(file);
    fs::set_permissions(&temp, fs::Permissions::from_mode(mode)).unwrap();
    fs::rename(&temp, path).unwrap();
}

// Claude Code's fallback in a folder it can't write: the same inode.
fn write_in_place(path: &Path, bytes: &[u8]) {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(path)
        .unwrap();
    file.write_all(bytes).unwrap();
}

fn write_mode(path: &Path, bytes: &[u8], mode: u32) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

struct Probe {
    s: Sandbox,
    project: PathBuf,
    home: PathBuf,
    user: PathBuf,
    transcripts: PathBuf,
    claude_tmp: PathBuf,
}

// One project holding both probes' files. Their names don't overlap.
fn setup(name: &str) -> Probe {
    let (s, project) = capture_fixture(name);
    let home = PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")]);
    let user = PathBuf::from(&s.env[OsStr::new("HOME")]);
    let transcripts = s.dir.join("transcripts");
    let claude_tmp = s.dir.join("claude-tmp");
    fs::create_dir(&transcripts).unwrap();
    fs::create_dir(&claude_tmp).unwrap();
    let p = &project;
    write_mode(&p.join("edit-me.txt"), b"one\ntwo\nthree\n", 0o644);
    write_mode(&p.join("target.txt"), b"alpha\n", 0o644);
    std::os::unix::fs::symlink("target.txt", p.join("link.txt")).unwrap();
    write_mode(&p.join("readonly.txt"), b"keep\n", 0o444);
    write_mode(&p.join("nb.ipynb"), NOTEBOOK.as_bytes(), 0o644);
    write_mode(&p.join("hard.txt"), b"a\n", 0o644);
    fs::hard_link(p.join("hard.txt"), p.join("hard2.txt")).unwrap();
    fs::create_dir(p.join("ro-dir")).unwrap();
    write_mode(&p.join("ro-dir/f.txt"), b"a\n", 0o644);
    write_mode(&p.join("busy.txt"), b"a\n", 0o644);
    write_mode(&p.join("sub.txt"), b"a\nb\n", 0o644);
    let probe = Probe {
        s,
        project,
        home,
        user,
        transcripts,
        claude_tmp,
    };
    // The main transcripts exist before any PreToolUse names them, so each
    // call records an offset.
    for session in [S1, S2] {
        fs::write(probe.transcript(session), b"").unwrap();
    }
    probe
}

impl Probe {
    fn fill(&self, text: &str) -> String {
        text.replace("{project}", self.project.to_str().unwrap())
            .replace("{transcripts}", self.transcripts.to_str().unwrap())
            .replace("{home}", self.user.to_str().unwrap())
            .replace("{claude_tmp}", self.claude_tmp.to_str().unwrap())
    }
    // Every recorded payload, in order, with sandbox paths and no `probe` field.
    fn payloads(&self) -> Vec<Value> {
        fixture("file-tool-hooks.jsonl")
            .lines()
            .map(|line| {
                let mut v: Value = serde_json::from_str(&self.fill(line)).unwrap();
                v.as_object_mut().unwrap().remove("probe");
                v
            })
            .collect()
    }
    fn find(&self, pick: impl Fn(&Value) -> bool) -> Value {
        self.payloads().into_iter().find(pick).unwrap()
    }
    fn payload(&self, event: &str, tool_use_id: &str) -> Value {
        self.find(|v| v["hook_event_name"] == event && v["tool_use_id"] == tool_use_id)
    }
    fn pre(&self, id: &str) -> Value {
        self.payload("PreToolUse", id)
    }
    fn post(&self, id: &str) -> Value {
        self.payload("PostToolUse", id)
    }
    fn batch(&self, id: &str) -> Value {
        self.find(|v| {
            v["hook_event_name"] == "PostToolBatch"
                && v["tool_calls"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|c| c["tool_use_id"] == id)
        })
    }
    fn event(&self, event: &str) -> Value {
        self.find(|v| v["hook_event_name"] == event)
    }
    // A probe 2 event moved to another session, with that session's transcript.
    fn in_session(&self, mut v: Value, session: &str) -> Value {
        v["session_id"] = json!(session);
        v["transcript_path"] = json!(self.transcript(session));
        v
    }
    fn transcript(&self, session: &str) -> PathBuf {
        self.transcripts.join(format!("{session}.jsonl"))
    }
    fn agent_transcript(&self, session: &str, agent: &str) -> PathBuf {
        self.transcripts
            .join(session)
            .join("subagents")
            .join(format!("agent-{agent}.jsonl"))
    }
    fn hook_output(&self, v: &Value, env: &[(&str, &str)]) -> Output {
        let mut c = self.s.saqta(&["hook", "claude"]);
        c.current_dir(&self.project)
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = c.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(&serde_json::to_vec(v).unwrap())
            .unwrap();
        child.wait_with_output().unwrap()
    }
    // Run `saqta hook claude` as Claude Code does. Returns its stdout.
    fn hook(&self, v: &Value) -> String {
        self.hook_bytes(&serde_json::to_vec(v).unwrap())
    }
    fn hook_bytes(&self, input: &[u8]) -> String {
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
        String::from_utf8(o.stdout).unwrap()
    }
    fn quiet(&self, v: &Value) {
        assert_eq!(self.hook(v), "", "{}", v["hook_event_name"]);
    }
    fn saqta(&self, args: &[&str]) -> Output {
        let mut c = self.s.saqta(args);
        c.current_dir(&self.project);
        run(c)
    }
    fn exec(&self, session: &str, code: &str) -> Output {
        let mut c = self.s.exec(&["--session", session, "-c", code]);
        c.current_dir(&self.project);
        run(c)
    }
    fn log(&self) -> Vec<Value> {
        let o = self.saqta(&["log", "--json"]);
        assert_success(&o);
        serde_json::from_slice(&o.stdout).unwrap()
    }
    fn show(&self, id: u64) -> Value {
        shown(&self.s, id)
    }
    fn ops(&self, id: u64) -> Vec<String> {
        self.show(id)["effects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["op"].as_str().unwrap().to_owned())
            .collect()
    }
    fn status(&self, id: u64) -> String {
        self.show(id)["status"].as_str().unwrap().to_owned()
    }
    fn undo(&self, id: u64) -> Output {
        self.saqta(&["undo", &id.to_string()])
    }
    // The command a tool call opened, found through its meta.
    fn id_of(&self, tool_use_id: &str) -> u64 {
        self.log()
            .iter()
            .map(|v| v["id"].as_u64().unwrap())
            .find(|id| self.show(*id)["meta"]["tool_use_id"] == tool_use_id)
            .unwrap_or_else(|| panic!("no command for {tool_use_id}"))
    }
    fn index(&self, session: &str, tool_use_id: &str) -> PathBuf {
        self.home
            .join("claude/calls")
            .join(session)
            .join(tool_use_id)
    }
    fn folder(&self, id: u64) -> PathBuf {
        self.home.join("cmd").join(id.to_string())
    }
    fn quarantine(&self, id: u64) -> PathBuf {
        self.home.join("q/main").join(id.to_string())
    }
    fn call(&self, id: u64) -> Value {
        serde_json::from_slice(&fs::read(self.folder(id).join("claude-call.json")).unwrap())
            .unwrap()
    }
    fn set_call(&self, id: u64, edit: impl FnOnce(&mut Value)) {
        let mut call = self.call(id);
        edit(&mut call);
        fs::write(
            self.folder(id).join("claude-call.json"),
            serde_json::to_vec(&call).unwrap(),
        )
        .unwrap();
    }
    fn commands(&self) -> usize {
        fs::read_dir(self.home.join("cmd"))
            .map(|d| d.count())
            .unwrap_or(0)
    }
    fn copies(&self, id: u64) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.quarantine(id))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
    fn canonical(&self, name: &str) -> String {
        fs::canonicalize(&self.project)
            .unwrap()
            .join(name)
            .to_str()
            .unwrap()
            .to_owned()
    }
    // A probe payload sent for another call: a new tool_use_id and target.
    fn retarget(&self, mut v: Value, tool_use_id: &str, file: &str) -> Value {
        v["tool_use_id"] = json!(tool_use_id);
        let key = if v["tool_name"] == "NotebookEdit" {
            "notebook_path"
        } else {
            "file_path"
        };
        v["tool_input"][key] = json!(self.project.join(file));
        if v["tool_response"].is_object() {
            v["tool_response"]["filePath"] = json!(self.project.join(file));
        }
        v
    }
}

fn read(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap()
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}

// An approved Edit of edit-me.txt, as fixture02 recorded it.
fn approved_edit(p: &Probe) -> u64 {
    assert_eq!(p.hook(&p.pre("toolu_fixture02")), "");
    replace_like_claude(&p.project.join("edit-me.txt"), b"one\nTWO\nthree\n");
    assert_eq!(p.hook(&p.post("toolu_fixture02")), "");
    p.quiet(&p.batch("toolu_fixture02"));
    p.id_of("toolu_fixture02")
}

#[test]
fn edit_is_journaled_and_undone() {
    let p = setup("files-edit");
    let file = p.project.join("edit-me.txt");
    let id = approved_edit(&p);
    let log = p.log();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0]["command"], "Edit edit-me.txt");
    assert_eq!(log[0]["status"], "finished");
    assert_eq!(log[0]["exit_status"], 0);
    let shown = p.show(id);
    assert_eq!(shown["meta"]["origin"], "claude");
    assert_eq!(shown["meta"]["tool_use_id"], "toolu_fixture02");
    assert_eq!(shown["meta"]["session"], S1);
    assert_eq!(p.ops(id), ["delete", "create"]);
    let delete = &shown["effects"][0];
    assert_eq!(delete["path"], p.canonical("edit-me.txt"));
    assert_eq!(delete["note"]["kept"], "copy");
    let copy = p
        .quarantine(id)
        .join(delete["quarantine"].as_str().unwrap());
    assert_eq!(read(&copy), b"one\ntwo\nthree\n");
    assert!(!p.index(S1, "toolu_fixture02").exists());
    assert_success(&p.undo(id));
    assert_eq!(read(&file), b"one\ntwo\nthree\n");
    assert_eq!(mode(&file), 0o644);
}

#[test]
fn readonly_file_keeps_its_mode() {
    let p = setup("files-readonly");
    let file = p.project.join("readonly.txt");
    assert_eq!(p.hook(&p.pre("toolu_fixture09")), "");
    replace_like_claude(&file, b"KEPT\n");
    assert_eq!(mode(&file), 0o444);
    assert_eq!(p.hook(&p.post("toolu_fixture09")), "");
    let id = p.id_of("toolu_fixture09");
    assert_eq!(p.ops(id), ["delete", "create"]);
    assert_success(&p.undo(id));
    assert_eq!(read(&file), b"keep\n");
    assert_eq!(mode(&file), 0o444);
}

#[test]
fn in_place_write_is_a_modify() {
    let p = setup("files-in-place");
    let dir = p.project.join("ro-dir");
    let file = dir.join("f.txt");
    let inode = fs::metadata(&file).unwrap().ino();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
    let _writable = Writable(dir.clone());
    assert_eq!(p.hook(&p.pre("toolu_fixture16")), "");
    write_in_place(&file, b"A\n");
    assert_eq!(p.hook(&p.post("toolu_fixture16")), "");
    let id = p.id_of("toolu_fixture16");
    assert_eq!(p.ops(id), ["modify"]);
    if folder_refuses_writes(&dir) {
        // Undo moves the file through its undo folder, which a mode 555 folder
        // refuses. It stops before changing anything; the person makes the
        // folder writable and resumes.
        let o = p.undo(id);
        assert!(!o.status.success());
        assert!(
            String::from_utf8_lossy(&o.stderr).contains("Permission denied"),
            "{}",
            String::from_utf8_lossy(&o.stderr)
        );
        assert_eq!(read(&file), b"A\n");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert_success(&p.saqta(&["undo", &id.to_string(), "--resume"]));
    } else {
        note(
            "SKIP: a mode 555 folder does not stop this user (root or CAP_DAC_OVERRIDE); checking a plain undo",
        );
        assert_success(&p.undo(id));
    }
    assert_eq!(read(&file), b"a\n");
    assert_eq!(fs::metadata(&file).unwrap().ino(), inode);
}

// True when a mode 555 folder refuses a new entry for this process.
fn folder_refuses_writes(dir: &Path) -> bool {
    let probe = dir.join(".permission-probe");
    match fs::File::create(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            false
        }
        Err(e) => e.kind() == std::io::ErrorKind::PermissionDenied,
    }
}

// Gives a mode 555 folder its write bit back, so the sandbox can be removed
// even when the test fails.
struct Writable(PathBuf);
impl Drop for Writable {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
    }
}

fn births(p: &Probe, id: u64) -> Vec<Value> {
    match fs::read(p.folder(id).join("created")) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap(),
        Err(_) => Vec::new(),
    }
}

#[test]
fn write_in_new_folders_creates_and_undoes() {
    let p = setup("files-new-folders");
    // fixture04: Claude Code created new-dir/ for the file.
    assert_eq!(p.hook(&p.pre("toolu_fixture04")), "");
    let file = p.project.join("new-dir/fresh.txt");
    replace_like_claude(&file, b"hello");
    assert_eq!(p.hook(&p.post("toolu_fixture04")), "");
    let id = p.id_of("toolu_fixture04");
    let shown = p.show(id);
    let paths: Vec<_> = shown["effects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["op"].clone(), e["path"].clone()))
        .collect();
    assert_eq!(
        paths,
        [
            (json!("create"), json!(p.canonical("new-dir"))),
            (json!("create"), json!(p.canonical("new-dir/fresh.txt"))),
        ]
    );
    let birth = births(&p, id);
    assert_eq!(birth.len(), 1);
    assert_eq!(birth[0]["ino"], fs::metadata(&file).unwrap().ino());
    assert_success(&p.undo(id));
    assert!(!p.project.join("new-dir").exists());

    // Two missing folders.
    let pre = p.retarget(p.pre("toolu_fixture04"), "toolu_two", "a/b/fresh.txt");
    assert_eq!(p.hook(&pre), "");
    assert_eq!(
        p.call(p.id_of("toolu_two"))["paths"][0]["missing"],
        json!([p.canonical("a"), p.canonical("a/b")])
    );
    replace_like_claude(&p.project.join("a/b/fresh.txt"), b"hello");
    let post = p.retarget(p.post("toolu_fixture04"), "toolu_two", "a/b/fresh.txt");
    assert_eq!(p.hook(&post), "");
    let id = p.id_of("toolu_two");
    assert_eq!(p.ops(id), ["create", "create", "create"]);
    let shown = p.show(id);
    for (effect, name) in
        shown["effects"]
            .as_array()
            .unwrap()
            .iter()
            .zip(["a", "a/b", "a/b/fresh.txt"])
    {
        assert_eq!(effect["path"], p.canonical(name));
    }
    assert_eq!(births(&p, id).len(), 1);
    assert_success(&p.undo(id));
    assert!(!p.project.join("a").exists());
    birth_is_seen_by_later_session_commands(p);
}

// A later supervised command in the same session sees the Write's birth: R4
// doesn't restore a precious file the agent created itself.
fn birth_is_seen_by_later_session_commands(mut p: Probe) {
    p.s.env.remove(OsStr::new("SAQTA_RULES"));
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.name", "Saqta"],
        vec!["config", "user.email", "saqta@example.invalid"],
        vec!["add", "edit-me.txt"],
        vec!["commit", "-qm", "initial"],
    ] {
        let mut git = p.s.command("git");
        git.current_dir(&p.project)
            .arg("--no-optional-locks")
            .args(args);
        assert_success(&run(git));
    }
    let pre = p.retarget(p.pre("toolu_fixture04"), "toolu_env", ".env.local");
    assert_eq!(p.hook(&pre), "");
    replace_like_claude(&p.project.join(".env.local"), b"TOKEN=agent\n");
    let post = p.retarget(p.post("toolu_fixture04"), "toolu_env", ".env.local");
    assert_eq!(p.hook(&post), "");
    assert_eq!(births(&p, p.id_of("toolu_env")).len(), 1);
    let o = p.exec(S1, "rm .env.local");
    assert_success(&o);
    assert_eq!(String::from_utf8_lossy(&o.stderr), "");
    assert!(!p.project.join(".env.local").exists());
    // The same deletion of the person's own precious file is restored.
    fs::write(p.project.join(".env.prod"), b"TOKEN=person\n").unwrap();
    let o = p.exec(S1, "rm .env.prod");
    assert_eq!(
        o.status.code(),
        Some(77),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(read(&p.project.join(".env.prod")), b"TOKEN=person\n");
    // So is a new file at the path of a Write that nobody reported.
    let pre = p.retarget(p.pre("toolu_fixture04"), "toolu_gone", ".env.dev");
    assert_eq!(p.hook(&pre), "");
    p.set_call(p.id_of("toolu_gone"), |c| {
        c["claude_pid"] = json!(reaped_pid())
    });
    fs::write(p.project.join(".env.dev"), b"TOKEN=person\n").unwrap();
    p.quiet(&p.event("SessionStart"));
    let o = p.exec(S1, "rm .env.dev");
    assert_eq!(o.status.code(), Some(77));
    assert_eq!(read(&p.project.join(".env.dev")), b"TOKEN=person\n");
}

// fixture05 ran after fixture02 in the probe: its originalFile is
// `one\nTWO\nthree\n`. Replay both, in that order.
#[test]
fn write_over_existing_file() {
    let p = setup("files-write-over");
    let file = p.project.join("edit-me.txt");
    let edit = approved_edit(&p);
    assert_eq!(p.hook(&p.pre("toolu_fixture05")), "");
    replace_like_claude(&file, b"replaced");
    assert_eq!(p.hook(&p.post("toolu_fixture05")), "");
    let id = p.id_of("toolu_fixture05");
    assert_eq!(p.ops(id), ["delete", "create"]);
    assert!(!p.folder(id).join("created").exists());
    assert_eq!(p.copies(id).len(), 1, "no replaced-* file");
    assert_success(&p.undo(id));
    assert_eq!(read(&file), b"one\nTWO\nthree\n");
    assert_success(&p.undo(edit));
    assert_eq!(read(&file), b"one\ntwo\nthree\n");
}

#[test]
fn notebook_edit_is_journaled() {
    let p = setup("files-notebook");
    let file = p.project.join("nb.ipynb");
    assert_eq!(p.hook(&p.pre("toolu_fixture12")), "");
    let post = p.post("toolu_fixture12");
    let updated = post["tool_response"]["updated_file"].as_str().unwrap();
    replace_like_claude(&file, updated.as_bytes());
    assert_eq!(p.hook(&post), "");
    let id = p.id_of("toolu_fixture12");
    assert_eq!(p.log()[0]["command"], "NotebookEdit nb.ipynb");
    assert_eq!(p.ops(id), ["delete", "create"]);
    assert_success(&p.undo(id));
    assert_eq!(read(&file), NOTEBOOK.as_bytes());
}

// The probe's UserPromptSubmit, for the session that holds fixture03.
fn prompt_in_s1(p: &Probe) -> Value {
    p.in_session(p.event("UserPromptSubmit"), S1)
}

#[test]
fn rejected_call_closes_on_next_prompt() {
    let p = setup("files-rejected");
    assert_eq!(p.hook(&p.pre("toolu_fixture03")), "");
    let id = p.id_of("toolu_fixture03");
    assert_eq!(p.log()[0]["status"], "pending");
    let o = p.undo(id);
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains(&format!("command {id} {PENDING}")), "{err}");
    for _ in 0..3 {
        assert_success(&p.exec(S1, "true"));
    }
    assert_success(&p.saqta(&["gc", "--older-than", "0s"]));
    assert_eq!(p.status(id), "pending");
    assert_eq!(p.copies(id).len(), 1);
    let record = p.fill(&fixture("transcript-file-rejected.jsonl"));
    fs::write(p.transcript(S1), record).unwrap();
    p.quiet(&prompt_in_s1(&p));
    let shown = p.show(id);
    assert_eq!(shown["status"], "finished");
    assert_eq!(shown["exit_status"], 1);
    assert_eq!(p.ops(id), Vec::<String>::new());
    assert_eq!(p.copies(id), Vec::<String>::new());
    assert!(!p.index(S1, "toolu_fixture03").exists());
    assert_eq!(read(&p.project.join("edit-me.txt")), b"one\ntwo\nthree\n");
}

#[test]
fn rejected_call_without_a_result_stays_open() {
    let p = setup("files-no-result");
    assert_eq!(p.hook(&p.pre("toolu_fixture03")), "");
    let id = p.id_of("toolu_fixture03");
    p.quiet(&prompt_in_s1(&p));
    assert_eq!(p.status(id), "pending");
    // The call was only waiting for approval. It runs, and closes late.
    replace_like_claude(&p.project.join("edit-me.txt"), b"ONE\ntwo\nthree\n");
    let mut post = p.post("toolu_fixture02");
    post["tool_use_id"] = json!("toolu_fixture03");
    post["tool_response"]["originalFile"] = json!("one\ntwo\nthree\n");
    assert_eq!(p.hook(&post), "");
    assert_eq!(p.ops(id), ["delete", "create"]);
    assert_success(&p.undo(id));
    assert_eq!(read(&p.project.join("edit-me.txt")), b"one\ntwo\nthree\n");
}

#[test]
fn symlink_refusal_changes_nothing() {
    let p = setup("files-symlink");
    assert_eq!(p.hook(&p.pre("toolu_fixture07")), "");
    let id = p.id_of("toolu_fixture07");
    let call = p.call(id);
    let watched: Vec<_> = call["paths"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| (w["role"].clone(), w["path"].clone()))
        .collect();
    assert_eq!(
        watched,
        [
            (json!("target"), json!(p.canonical("link.txt"))),
            (json!("link target"), json!(p.canonical("target.txt"))),
        ]
    );
    p.quiet(&p.batch("toolu_fixture07"));
    assert_eq!(p.status(id), "finished");
    assert_eq!(p.ops(id), Vec::<String>::new());
    assert_eq!(p.copies(id), Vec::<String>::new());
    assert_eq!(
        fs::read_link(p.project.join("link.txt")).unwrap(),
        Path::new("target.txt")
    );
    assert_eq!(read(&p.project.join("target.txt")), b"alpha\n");
}

#[test]
fn identical_bytes_are_not_a_change() {
    let p = setup("files-identical");
    let file = p.project.join("edit-me.txt");
    let inode = fs::metadata(&file).unwrap().ino();
    let mut pre = p.pre("toolu_fixture05");
    pre["tool_input"]["content"] = json!("one\ntwo\nthree\n");
    assert_eq!(p.hook(&pre), "");
    replace_like_claude(&file, b"one\ntwo\nthree\n");
    assert_ne!(fs::metadata(&file).unwrap().ino(), inode);
    assert_eq!(p.hook(&p.post("toolu_fixture05")), "");
    let id = p.id_of("toolu_fixture05");
    assert_eq!(p.ops(id), Vec::<String>::new());
    assert_eq!(p.copies(id), Vec::<String>::new());
}

fn stale_message(id: u64) -> String {
    json!({"systemMessage": format!("[saqta] busy.txt changed while Claude's edit waited for approval. saqta undo {id} would also remove that change; details: saqta show {id}")}).to_string()
}

#[test]
fn stale_edit_keeps_both_versions() {
    let p = setup("files-stale");
    let file = p.project.join("busy.txt");
    assert_eq!(p.hook(&p.pre("toolu_fixture19")), "");
    let id = p.id_of("toolu_fixture19");
    write_in_place(&file, b"a\nperson\n");
    replace_like_claude(&file, b"A\nperson\n");
    assert_eq!(p.hook(&p.post("toolu_fixture19")), stale_message(id));
    assert_eq!(p.ops(id), ["delete", "create"]);
    let shown = p.show(id);
    let delete = &shown["effects"][0];
    let copy = p
        .quarantine(id)
        .join(delete["quarantine"].as_str().unwrap());
    assert_eq!(read(&copy), b"a\n");
    let replaced = fs::canonicalize(p.quarantine(id).join("replaced-1")).unwrap();
    assert_eq!(read(&replaced), b"a\nperson\n");
    assert_eq!(
        delete["note"]["message"],
        format!(
            "changed while the edit waited for approval; undo restores the version from before that change. Claude Code's copy of the text it replaced: {}",
            replaced.display()
        )
    );
    assert_eq!(shown["effects"][1]["note"]["message"], "");
    assert_success(&p.undo(id));
    assert_eq!(read(&file), b"a\n");
}

#[test]
fn crlf_and_bom_are_not_stale() {
    let p = setup("files-crlf");
    let check = |name: &str, before: &[u8], original: &str| {
        let file = p.project.join(name);
        fs::write(&file, before).unwrap();
        let id = format!("toolu_{}", name.replace('.', "_"));
        assert_eq!(p.hook(&p.retarget(p.pre("toolu_fixture02"), &id, name)), "");
        replace_like_claude(&file, b"changed\n");
        let mut post = p.retarget(p.post("toolu_fixture02"), &id, name);
        post["tool_response"]["originalFile"] = json!(original);
        assert_eq!(p.hook(&post), "", "{name}");
        let command = p.id_of(&id);
        assert_eq!(p.ops(command), ["delete", "create"]);
        assert_eq!(p.copies(command).len(), 1, "{name}: no replaced-* file");
        let shown = p.show(command);
        for effect in shown["effects"].as_array().unwrap() {
            assert_eq!(effect["note"]["message"], "", "{name}");
        }
    };
    check("crlf.txt", "\u{feff}a\r\nb\r\n".as_bytes(), "a\nb\n");
    // Invalid UTF-8: no reliable comparison, so no check at all.
    check("binary.dat", b"\xff\xfe\x00bin\n", "something else");
}

#[test]
fn hard_link_other_name_untouched() {
    let p = setup("files-hard-link");
    let (file, other) = (p.project.join("hard.txt"), p.project.join("hard2.txt"));
    let inode = fs::metadata(&other).unwrap().ino();
    assert_eq!(p.hook(&p.pre("toolu_fixture14")), "");
    replace_like_claude(&file, b"A\n");
    assert_eq!(p.hook(&p.post("toolu_fixture14")), "");
    let id = p.id_of("toolu_fixture14");
    assert_eq!(p.ops(id), ["delete", "create"]);
    assert_eq!(read(&other), b"a\n");
    assert_success(&p.undo(id));
    assert_eq!(read(&file), b"a\n");
    assert_eq!(read(&other), b"a\n");
    assert_eq!(fs::metadata(&other).unwrap().ino(), inode);
}

#[test]
fn subagent_rejection_closes_from_the_agent_transcript() {
    let p = setup("files-subagent");
    let file = p.project.join("sub.txt");
    assert_eq!(p.hook(&p.pre("toolu_fixture23")), "");
    let approved = p.id_of("toolu_fixture23");
    assert_eq!(p.show(approved)["meta"]["agent_id"], AGENT);
    replace_like_claude(&file, b"A\nb\n");
    assert_eq!(p.hook(&p.post("toolu_fixture23")), "");
    assert_eq!(p.ops(approved), ["delete", "create"]);

    assert_eq!(p.hook(&p.pre("toolu_fixture24")), "");
    let rejected = p.id_of("toolu_fixture24");
    assert_eq!(
        p.call(rejected)["agent_transcript"],
        json!(p.agent_transcript(S2, AGENT))
    );
    // The main transcript alone would not close it.
    let prompt = p.event("UserPromptSubmit");
    p.quiet(&prompt);
    assert_eq!(p.status(rejected), "pending");
    let agent = p.agent_transcript(S2, AGENT);
    fs::create_dir_all(agent.parent().unwrap()).unwrap();
    fs::write(
        &agent,
        p.fill(&fixture("transcript-subagent-rejected.jsonl")),
    )
    .unwrap();
    p.quiet(&prompt);
    assert_eq!(p.status(rejected), "finished");
    assert_eq!(p.show(rejected)["exit_status"], 1);
    assert_eq!(p.ops(rejected), Vec::<String>::new());
    assert_eq!(read(&file), b"A\nb\n");
}

fn subagent_stop(p: &Probe, agent: &str) -> Value {
    p.find(|v| v["hook_event_name"] == "SubagentStop" && v["agent_id"] == agent)
}

#[test]
fn subagent_stop_closes_only_its_agent() {
    let p = setup("files-subagent-stop");
    assert_eq!(p.hook(&p.pre("toolu_fixture23")), "");
    let mut other = p.retarget(p.pre("toolu_fixture24"), "toolu_other", "busy.txt");
    other["agent_id"] = json!("a0000000000000005");
    assert_eq!(p.hook(&other), "");
    let (first, second) = (p.id_of("toolu_fixture23"), p.id_of("toolu_other"));
    p.quiet(&subagent_stop(&p, "a0000000000000002"));
    assert_eq!(p.status(first), "pending");
    assert_eq!(p.status(second), "pending");
    p.quiet(&subagent_stop(&p, AGENT));
    assert_eq!(p.status(first), "finished");
    assert_eq!(p.status(second), "pending");
}

#[test]
fn stop_closes_main_thread_calls_only() {
    let p = setup("files-stop");
    assert_eq!(p.hook(&p.pre("toolu_fixture23")), "");
    let subagent = p.id_of("toolu_fixture23");
    for (event, id) in [
        ("Stop", "toolu_fixture19"),
        ("StopFailure", "toolu_fixture14"),
    ] {
        assert_eq!(p.hook(&p.pre(id)), "");
        let main = p.id_of(id);
        let mut stop = p.event("Stop");
        stop["hook_event_name"] = json!(event);
        p.quiet(&stop);
        assert_eq!(p.status(main), "finished", "{event}");
        assert_eq!(p.show(main)["exit_status"], 1);
        assert_eq!(p.status(subagent), "pending", "{event}");
    }
}

#[test]
fn session_end_closes_the_session_only() {
    let p = setup("files-session-end");
    assert_eq!(p.hook(&p.pre("toolu_fixture02")), "");
    assert_eq!(p.hook(&p.pre("toolu_fixture14")), "");
    let (one, two) = (p.id_of("toolu_fixture02"), p.id_of("toolu_fixture14"));
    p.quiet(&p.event("SessionEnd"));
    assert_eq!(p.status(one), "pending");
    assert_eq!(p.status(two), "finished");
    assert!(!p.index(S2, "toolu_fixture14").exists());
    assert!(p.index(S1, "toolu_fixture02").exists());
}

fn reaped_pid() -> i64 {
    let mut child = Command::new("true").spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    i64::from(pid)
}

#[test]
fn gone_claude_process_is_closed_by_session_start_and_gc() {
    let p = setup("files-gone");
    let open = |id: &str| {
        assert_eq!(p.hook(&p.pre(id)), "");
        p.id_of(id)
    };
    let gone = open("toolu_fixture02");
    let alive = open("toolu_fixture14");
    assert_eq!(p.call(alive)["claude_pid"], std::process::id());
    p.set_call(gone, |c| c["claude_pid"] = json!(reaped_pid()));
    p.quiet(&p.event("SessionStart"));
    assert_eq!(p.status(gone), "finished");
    assert_eq!(p.show(gone)["exit_status"], 1);
    assert_eq!(p.status(alive), "pending");

    let by_gc = open("toolu_fixture05");
    p.set_call(by_gc, |c| c["claude_pid"] = json!(reaped_pid()));
    assert_success(&p.saqta(&["gc"]));
    assert_eq!(p.status(by_gc), "finished");
    assert_eq!(p.status(alive), "pending");

    let by_undo = open("toolu_fixture09");
    p.set_call(by_undo, |c| c["claude_pid"] = json!(reaped_pid()));
    assert_success(&p.undo(by_undo));
    assert_eq!(p.status(by_undo), "finished");

    // A process that started at another time is another process.
    let restarted = open("toolu_fixture12");
    p.set_call(restarted, |c| {
        c["claude_start"] = json!(c["claude_start"].as_u64().unwrap() + 1)
    });
    // Unknown never closes a call.
    let unknown = open("toolu_fixture16");
    p.set_call(unknown, |c| {
        c["claude_pid"] = json!(reaped_pid());
        c["claude_start"] = Value::Null;
    });
    p.quiet(&p.event("SessionStart"));
    assert_eq!(p.status(restarted), "finished");
    assert_eq!(p.status(unknown), "pending");
    assert_eq!(p.status(alive), "pending");
}

// Replays the counterexample of docs/models/ClaudeFileCalls-decide-by-event.cfg:
// a write with no PostToolUse is still recorded, whichever event closes it.
#[test]
fn write_without_post_tool_use_is_recorded() {
    let p = setup("files-no-post");
    // SessionEnd arrives before PostToolUse.
    let file = p.project.join("edit-me.txt");
    assert_eq!(p.hook(&p.pre("toolu_fixture02")), "");
    let ended = p.id_of("toolu_fixture02");
    replace_like_claude(&file, b"one\nTWO\nthree\n");
    p.quiet(&p.in_session(p.event("SessionEnd"), S1));
    // Claude Code crashes after the write; the next session closes the call.
    let hard = p.project.join("hard.txt");
    assert_eq!(p.hook(&p.pre("toolu_fixture14")), "");
    let crashed = p.id_of("toolu_fixture14");
    replace_like_claude(&hard, b"A\n");
    p.set_call(crashed, |c| c["claude_pid"] = json!(reaped_pid()));
    p.quiet(&p.event("SessionStart"));
    for (id, path, before) in [
        (ended, &file, b"one\ntwo\nthree\n".as_slice()),
        (crashed, &hard, b"a\n".as_slice()),
    ] {
        let shown = p.show(id);
        assert_eq!(shown["status"], "finished");
        assert_eq!(shown["exit_status"], 1);
        assert_eq!(p.ops(id), ["delete", "create"]);
        let copy = p
            .quarantine(id)
            .join(shown["effects"][0]["quarantine"].as_str().unwrap());
        assert_eq!(read(&copy), before);
        // Nobody reported the write, so it can be the person's.
        undo_of_an_unreported_edit(&p, id, path, Some(before));
    }
}

// The files with these bytes in undo's recovery folder of a command.
fn recovered(p: &Probe, id: u64, bytes: &[u8]) -> usize {
    let mut found = 0;
    let mut stack: Vec<PathBuf> = fs::read_dir(p.home.join("q/main"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|path| {
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            name.starts_with(&format!("undo-{id}-"))
        })
        .collect();
    while let Some(path) = stack.pop() {
        if path.is_dir() {
            stack.extend(fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
        } else if fs::read(&path).is_ok_and(|b| b == bytes) {
            found += 1;
        }
    }
    found
}

// Plain undo changes nothing and says why. --force puts the old version back
// and keeps the one that was there.
fn undo_of_an_unreported_edit(p: &Probe, id: u64, path: &Path, before: Option<&[u8]>) {
    let current = read(path);
    let shown = p.show(id);
    let folder = p
        .home
        .join("q/main")
        .join(format!("undo-{id}-{}", shown["meta"]["start_ns"]));
    let refusal = format!(
        "Claude Code never reported this edit, so the file may hold your own change:\n{}\nRun `saqta undo {id} --force` to put the old version back. The current file is moved to {} first.",
        fs::canonicalize(path).unwrap().display(),
        fs::canonicalize(&p.home)
            .unwrap()
            .join(folder.strip_prefix(&p.home).unwrap())
            .display(),
    );
    let o = p.saqta(&["undo", &id.to_string(), "--dry-run"]);
    assert_success(&o);
    let said = String::from_utf8_lossy(&o.stdout);
    assert!(said.contains(&refusal), "{said}");
    let o = p.undo(id);
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(125), "{err}");
    assert!(err.trim_end().ends_with(&refusal), "{err}\n{refusal}");
    assert!(err.trim_end().lines().count() <= 5, "{err}");
    assert_eq!(read(path), current);
    assert_eq!(recovered(p, id, &current), 0);

    assert_success(&p.saqta(&["undo", &id.to_string(), "--force"]));
    match before {
        Some(before) => assert_eq!(read(path), before),
        None => assert!(!path.exists()),
    }
    assert_eq!(recovered(p, id, &current), 1);
}

const BEFORE: &[u8] = b"one\ntwo\nthree\n";
const WRITTEN: &[u8] = b"one\nTWO\nthree\n";
const YOURS: &[u8] = b"one\nTWO\nthree\nyours\n";

#[test]
fn an_edit_after_claude_code_died_is_yours() {
    for (name, wrote, sweep) in [
        ("files-died-after", true, true),
        ("files-died-before", false, true),
        // Undo itself finds the call open.
        ("files-died-undo", true, false),
    ] {
        let p = setup(name);
        let file = p.project.join("edit-me.txt");
        assert_eq!(p.hook(&p.pre("toolu_fixture02")), "");
        let id = p.id_of("toolu_fixture02");
        if wrote {
            replace_like_claude(&file, WRITTEN);
        }
        p.set_call(id, |c| c["claude_pid"] = json!(reaped_pid()));
        write_in_place(&file, YOURS);
        if sweep {
            p.quiet(&p.event("SessionStart"));
            assert_eq!(p.status(id), "finished");
        } else {
            let o = p.undo(id);
            assert_eq!(o.status.code(), Some(125));
            assert_eq!(read(&file), YOURS);
        }
        undo_of_an_unreported_edit(&p, id, &file, Some(BEFORE));
    }
}

// Replays docs/models/ClaudeFileCalls-any-close-reports.cfg.
#[test]
fn a_session_that_ended_during_the_approval() {
    let p = setup("files-ended-asking");
    let file = p.project.join("edit-me.txt");
    // The person edits after the session ended: that is no part of the call.
    assert_eq!(p.hook(&p.pre("toolu_fixture02")), "");
    let id = p.id_of("toolu_fixture02");
    p.quiet(&p.in_session(p.event("SessionEnd"), S1));
    write_in_place(&file, YOURS);
    assert_eq!(p.ops(id), Vec::<String>::new());
    assert_success(&p.undo(id));
    assert_eq!(read(&file), YOURS);
    // The person edits while Claude Code still asks.
    let busy = p.project.join("busy.txt");
    assert_eq!(p.hook(&p.pre("toolu_fixture19")), "");
    let id = p.id_of("toolu_fixture19");
    write_in_place(&busy, b"a\nyours\n");
    p.quiet(&p.event("SessionEnd"));
    undo_of_an_unreported_edit(&p, id, &busy, Some(b"a\n"));
}

// Replays docs/models/ClaudeFileCalls-transcript-reports.cfg. Saqta reads
// the file only when a later event closes the call.
#[test]
fn a_result_in_the_transcript_closes_a_call_but_reports_nothing() {
    for event in ["UserPromptSubmit", "Stop"] {
        late_result(event);
    }
}

fn late_result(event: &str) {
    let p = setup("files-transcript-late");
    let file = p.project.join("edit-me.txt");
    assert_eq!(p.hook(&p.pre("toolu_fixture02")), "");
    let id = p.id_of("toolu_fixture02");
    replace_like_claude(&file, WRITTEN);
    // PostToolUse and the batch are lost. The result says that it worked.
    let record = p.fill(&fixture("transcript-file-rejected.jsonl"));
    let mut record: Value = serde_json::from_str(record.trim()).unwrap();
    let text = format!(
        "The file {} has been updated successfully.",
        file.to_str().unwrap()
    );
    record["toolUseResult"] = json!({"filePath": file});
    let result = &mut record["message"]["content"][0];
    result["tool_use_id"] = json!("toolu_fixture02");
    result["content"] = json!(text);
    result.as_object_mut().unwrap().remove("is_error");
    fs::write(p.transcript(S1), format!("{record}\n")).unwrap();
    write_in_place(&file, YOURS);
    assert_eq!(p.status(id), "pending");
    p.quiet(&p.in_session(p.event(event), S1));
    assert_eq!(p.status(id), "finished");
    undo_of_an_unreported_edit(&p, id, &file, Some(BEFORE));
}

// Replays docs/models/ClaudeFileCalls-any-batch-reports.cfg.
#[test]
fn a_batch_reports_only_the_calls_that_worked() {
    // The recorded text of each call that worked, without its PostToolUse.
    for (id, file, now) in [
        ("toolu_fixture02", "edit-me.txt", WRITTEN),
        ("toolu_fixture04", "new-dir/fresh.txt", b"hello".as_slice()),
        ("toolu_fixture05", "edit-me.txt", b"replaced"),
        ("toolu_fixture12", "nb.ipynb", b"{}"),
        ("toolu_fixture19", "busy.txt", b"A\n"),
    ] {
        let p = setup("files-batch-worked");
        let file = p.project.join(file);
        let before = fs::read(&file).ok();
        assert_eq!(p.hook(&p.pre(id)), "");
        let command = p.id_of(id);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, now).unwrap();
        p.quiet(&p.batch(id));
        assert_eq!(p.show(command)["exit_status"], 0, "{id}");
        assert_success(&p.undo(command));
        assert_eq!(fs::read(&file).ok(), before, "{id}");
    }
    // The recorded text of each call that didn't, and an unknown one.
    let answer = |p: &Probe, id: &str| p.batch(id)["tool_calls"][0]["tool_response"].clone();
    for pick in 0..5 {
        let p = setup("files-batch-refused");
        let file = p.project.join("edit-me.txt");
        assert_eq!(p.hook(&p.pre("toolu_fixture02")), "");
        let id = p.id_of("toolu_fixture02");
        write_in_place(&file, YOURS);
        let mut batch = p.batch("toolu_fixture02");
        batch["tool_calls"][0]["tool_response"] = match pick {
            0 => answer(&p, "toolu_fixture07"),
            1 => answer(&p, "toolu_fixture17"),
            2 => answer(&p, "toolu_fixture24"),
            // The text of another file's call.
            3 => answer(&p, "toolu_fixture19"),
            _ => json!("Done."),
        };
        p.quiet(&batch);
        assert_eq!(p.show(id)["exit_status"], 1);
        undo_of_an_unreported_edit(&p, id, &file, Some(BEFORE));
    }
}

#[test]
fn a_failed_call_reports_nothing() {
    let p = setup("files-failure");
    let file = p.project.join("edit-me.txt");
    assert_eq!(p.hook(&p.pre("toolu_fixture02")), "");
    let id = p.id_of("toolu_fixture02");
    write_in_place(&file, YOURS);
    let mut failure = p.post("toolu_fixture02");
    failure["hook_event_name"] = json!("PostToolUseFailure");
    failure.as_object_mut().unwrap().remove("tool_response");
    p.quiet(&failure);
    undo_of_an_unreported_edit(&p, id, &file, Some(BEFORE));
}

#[test]
fn an_unreported_new_file_can_be_yours() {
    let p = setup("files-unreported-new");
    let file = p.project.join("new-dir/fresh.txt");
    assert_eq!(p.hook(&p.pre("toolu_fixture04")), "");
    let id = p.id_of("toolu_fixture04");
    fs::create_dir(file.parent().unwrap()).unwrap();
    fs::write(&file, YOURS).unwrap();
    p.quiet(&p.in_session(p.event("SessionEnd"), S1));
    assert_eq!(p.ops(id), ["create", "create"]);
    undo_of_an_unreported_edit(&p, id, &file, None);
    assert!(!file.parent().unwrap().exists());
}

// An older Saqta wrote the same record for every call without a PostToolUse,
// also when a batch reported it.
#[test]
fn an_edit_that_an_older_saqta_closed_without_a_report() {
    let p = setup("files-older-close");
    let id = approved_edit(&p);
    let end = p.folder(id).join("end");
    let mut record: Value = serde_json::from_slice(&fs::read(&end).unwrap()).unwrap();
    assert_eq!(record["status"], 0);
    record["status"] = json!(1 << 8);
    fs::write(&end, serde_json::to_vec(&record).unwrap()).unwrap();
    undo_of_an_unreported_edit(&p, id, &p.project.join("edit-me.txt"), Some(BEFORE));
}

// Undo has no old version to put back here, so there is nothing to refuse.
#[test]
fn an_unreported_edit_without_a_kept_version_changes_nothing() {
    let mut p = setup("files-unreported-gap");
    p.s.env.insert("SAQTA_MAX_COPY".into(), "1".into());
    let file = p.project.join("edit-me.txt");
    assert!(p.hook(&p.pre("toolu_fixture02")).contains("too large"));
    let id = p.id_of("toolu_fixture02");
    replace_like_claude(&file, WRITTEN);
    p.quiet(&p.in_session(p.event("SessionEnd"), S1));
    assert_eq!(p.ops(id), ["not protected"]);
    p.undo(id);
    assert_eq!(read(&file), WRITTEN);
}

// Replays the counterexample of docs/models/ClaudeFileCalls-prompt-closes-all.cfg:
// a subagent's call still waiting for approval keeps its copy through Stop and
// the next prompt.
#[test]
fn waiting_subagent_call_survives_stop_and_prompt() {
    let p = setup("files-subagent-waits");
    let file = p.project.join("sub.txt");
    assert_eq!(p.hook(&p.pre("toolu_fixture23")), "");
    let id = p.id_of("toolu_fixture23");
    p.quiet(&p.event("Stop"));
    p.quiet(&p.event("UserPromptSubmit"));
    assert_eq!(p.status(id), "pending");
    let copies = p.copies(id);
    assert_eq!(copies.len(), 1);
    assert_eq!(read(&p.quarantine(id).join(&copies[0])), b"a\nb\n");
    // Approved after the prompt: the write is recorded.
    replace_like_claude(&file, b"A\nb\n");
    assert_eq!(p.hook(&p.post("toolu_fixture23")), "");
    assert_eq!(p.status(id), "finished");
    assert_eq!(p.show(id)["exit_status"], 0);
    assert_eq!(p.ops(id), ["delete", "create"]);
    assert_success(&p.undo(id));
    assert_eq!(read(&file), b"a\nb\n");
}

// A dry run changes nothing, not even to record a call whose process is gone.
#[test]
fn dry_run_never_closes_a_pending_call() {
    const EXITED: &str = "Claude Code has exited";
    let p = setup("files-dry-run");
    assert_eq!(p.hook(&p.pre("toolu_fixture02")), "");
    let id = p.id_of("toolu_fixture02");
    p.set_call(id, |c| c["claude_pid"] = json!(reaped_pid()));
    let copies = p.copies(id);
    assert_eq!(copies.len(), 1);
    let o = p.saqta(&["undo", &id.to_string(), "--dry-run"]);
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains(&format!("command {id} {PENDING}")), "{err}");
    assert!(
        err.contains(&format!(
            "{EXITED}, so `saqta undo {id}` without --dry-run records it first"
        )),
        "{err}"
    );
    assert_eq!(p.status(id), "pending");
    assert!(!p.folder(id).join("end").exists());
    assert_eq!(p.copies(id), copies);
    assert_success(&p.undo(id));
    assert_eq!(p.status(id), "finished");
    assert_eq!(p.ops(id), Vec::<String>::new());
    assert_eq!(read(&p.project.join("edit-me.txt")), b"one\ntwo\nthree\n");

    // Claude Code still running: no hint.
    assert_eq!(p.hook(&p.pre("toolu_fixture14")), "");
    let alive = p.id_of("toolu_fixture14");
    let o = p.saqta(&["undo", &alive.to_string(), "--dry-run"]);
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains(&format!("command {alive} {PENDING}")), "{err}");
    assert!(!err.contains(EXITED), "{err}");
    assert_eq!(p.status(alive), "pending");
}

#[test]
fn concurrent_closers_journal_once() {
    let p = setup("files-concurrent");
    assert_eq!(p.hook(&p.pre("toolu_fixture02")), "");
    let id = p.id_of("toolu_fixture02");
    replace_like_claude(&p.project.join("edit-me.txt"), b"one\nTWO\nthree\n");
    let input = serde_json::to_vec(&p.post("toolu_fixture02")).unwrap();
    let mut children: Vec<_> = (0..4)
        .map(|_| {
            let mut c = p.s.saqta(&["hook", "claude"]);
            c.current_dir(&p.project)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            c.spawn().unwrap()
        })
        .collect();
    for child in &mut children {
        child.stdin.take().unwrap().write_all(&input).unwrap();
    }
    for child in children {
        let o = child.wait_with_output().unwrap();
        assert_success(&o);
        assert!(o.stdout.is_empty() && o.stderr.is_empty());
    }
    let effects = fs::read_to_string(p.folder(id).join("effects.log")).unwrap();
    assert_eq!(effects.lines().count(), 2, "{effects}");
    assert_eq!(p.ops(id), ["delete", "create"]);
    assert!(p.folder(id).join("end").exists());
    let log = fs::read_to_string(p.home.join("logs/hook.log")).unwrap_or_default();
    for line in log.lines() {
        assert!(line.contains("lock wait"), "{line}");
    }
}

#[test]
fn crash_after_append_finishes_without_duplicates() {
    let p = setup("files-crash");
    assert_eq!(p.hook(&p.pre("toolu_fixture02")), "");
    let id = p.id_of("toolu_fixture02");
    replace_like_claude(&p.project.join("edit-me.txt"), b"one\nTWO\nthree\n");
    let o = p.hook_output(
        &p.post("toolu_fixture02"),
        &[("SAQTA_TEST_ABORT_CLOSE", "1")],
    );
    assert_eq!(o.status.code(), Some(86));
    assert!(!p.folder(id).join("end").exists());
    let effects = fs::read_to_string(p.folder(id).join("effects.log")).unwrap();
    assert_eq!(effects.lines().count(), 2);
    assert_eq!(p.status(id), "pending");
    p.quiet(&p.batch("toolu_fixture02"));
    assert_eq!(p.status(id), "finished");
    assert_eq!(
        fs::read_to_string(p.folder(id).join("effects.log")).unwrap(),
        effects
    );
    assert_success(&p.undo(id));
    assert_eq!(read(&p.project.join("edit-me.txt")), b"one\ntwo\nthree\n");
}

#[test]
fn copy_failure_warns_and_records_a_gap() {
    let mut p = setup("files-copy-failure");
    p.s.env.insert("SAQTA_MAX_COPY".into(), "1".into());
    p.s.env.insert("COLUMNS".into(), "200".into());
    assert_eq!(
        p.hook(&p.pre("toolu_fixture02")),
        r#"{"systemMessage":"[saqta] Saqta couldn't keep the current version of edit-me.txt: too large. If this edit goes ahead, saqta undo can't reverse it."}"#
    );
    replace_like_claude(&p.project.join("edit-me.txt"), b"one\nTWO\nthree\n");
    assert_eq!(p.hook(&p.post("toolu_fixture02")), "");
    let id = p.id_of("toolu_fixture02");
    assert_eq!(p.ops(id), ["not protected"]);
    assert_eq!(p.show(id)["effects"][0]["note"]["message"], "too large");
    let o = p.saqta(&["log"]);
    assert_success(&o);
    let text = String::from_utf8(o.stdout).unwrap();
    let row = text
        .lines()
        .find(|l| l.ends_with("Edit edit-me.txt"))
        .unwrap();
    let columns: Vec<_> = row.split_whitespace().collect();
    assert!(text.lines().next().unwrap().contains("GAPS"), "{text}");
    assert_eq!(columns[11], "1", "{row}");
    // Claude Code can't write a directory: no warning.
    fs::create_dir(p.project.join("folder")).unwrap();
    let pre = p.retarget(p.pre("toolu_fixture02"), "toolu_folder", "folder");
    assert_eq!(p.hook(&pre), "");
}

#[test]
fn guard_still_denies_and_opens_nothing() {
    let p = setup("files-guard");
    fs::create_dir(p.user.join(".claude")).unwrap();
    let store = p.home.join("claude/pending/forged.json");
    let settings = p.user.join(".claude/settings.json");
    for (id, path) in [("toolu_fixture05", &store), ("toolu_fixture02", &settings)] {
        let mut pre = p.pre(id);
        pre["tool_input"]["file_path"] = json!(path);
        assert_eq!(p.hook(&pre), DENY, "{}", path.display());
    }
    // The guard needs no cwd for an absolute path.
    let mut no_cwd = p.pre("toolu_fixture02");
    no_cwd["tool_input"]["file_path"] = json!(settings);
    no_cwd.as_object_mut().unwrap().remove("cwd");
    assert_eq!(p.hook(&no_cwd), DENY);
    let mut notebook = p.pre("toolu_fixture12");
    notebook["tool_input"]["notebook_path"] = json!(settings);
    assert_eq!(p.hook(&notebook), DENY);
    assert_eq!(p.commands(), 0);
    assert!(!p.home.join("claude/calls").exists());
}

#[test]
fn quiet_events_print_nothing() {
    let p = setup("files-quiet");
    let mut failure = p.post("toolu_fixture14");
    failure["hook_event_name"] = json!("PostToolUseFailure");
    failure.as_object_mut().unwrap().remove("tool_response");
    failure["error"] = json!("failed");
    let mut stop_failure = p.event("Stop");
    stop_failure["hook_event_name"] = json!("StopFailure");
    let events = [
        p.event("UserPromptSubmit"),
        p.event("Stop"),
        stop_failure,
        subagent_stop(&p, AGENT),
        p.event("SessionStart"),
        failure,
        p.batch("toolu_fixture14"),
        p.batch("toolu_fixture17"),
        p.event("SessionEnd"),
    ];
    for v in &events {
        p.quiet(v);
    }
    // With open calls: a main-thread call and a subagent's.
    for id in ["toolu_fixture14", "toolu_fixture23", "toolu_fixture19"] {
        assert_eq!(p.hook(&p.pre(id)), "");
    }
    for v in &events {
        p.quiet(v);
    }
    assert!(p.log().iter().all(|c| c["status"] == "finished"));
    // Malformed input.
    for v in &events {
        let mut broken = v.clone();
        broken.as_object_mut().unwrap().remove("session_id");
        p.quiet(&broken);
        let mut wrong = v.clone();
        wrong["session_id"] = json!(5);
        wrong["tool_calls"] = json!("none");
        wrong["agent_id"] = json!([]);
        p.quiet(&wrong);
        let text = serde_json::to_string(v).unwrap();
        assert_eq!(p.hook_bytes(&text.as_bytes()[..text.len() / 2]), "");
    }
}

#[test]
fn oversized_input_fails_open_with_a_message() {
    let p = setup("files-oversized");
    let content = "a".repeat(64 * 1024 * 1024 + 1);
    let mut pre = p.pre("toolu_fixture05");
    pre["tool_input"]["content"] = json!(content);
    let input = serde_json::to_vec(&pre).unwrap();
    assert!(input.len() > 64 * 1024 * 1024);
    assert_eq!(p.hook_bytes(&input), TOO_LARGE);
    assert_eq!(p.commands(), 0);
    let mut batch = p.batch("toolu_fixture05");
    batch["tool_calls"][0]["tool_input"]["content"] = json!(content);
    assert_eq!(p.hook_bytes(&serde_json::to_vec(&batch).unwrap()), "");
    let log = fs::read_to_string(p.home.join("logs/hook.log")).unwrap();
    assert_eq!(log.matches("larger than 64 MiB").count(), 2, "{log}");
}

#[test]
fn edited_file_conflict_needs_force() {
    let p = setup("files-conflict");
    let file = p.project.join("edit-me.txt");
    let id = approved_edit(&p);
    write_in_place(&file, b"changed by hand\n");
    let o = p.undo(id);
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains(&format!(
            "paths changed after command {id}; refusing to overwrite newer work"
        )),
        "{err}"
    );
    assert_eq!(read(&file), b"changed by hand\n");
    assert_success(&p.saqta(&["undo", &id.to_string(), "--force"]));
    assert_eq!(read(&file), b"one\ntwo\nthree\n");
    let mut kept = Vec::new();
    let mut stack: Vec<PathBuf> = fs::read_dir(p.home.join("q/main"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("undo-")
        })
        .collect();
    while let Some(path) = stack.pop() {
        if path.is_dir() {
            stack.extend(fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
        } else if fs::read(&path).is_ok_and(|b| b == b"changed by hand\n") {
            kept.push(path);
        }
    }
    assert_eq!(
        kept.len(),
        1,
        "the newer version is kept in the undo folder"
    );
}

#[test]
fn edit_then_supervised_command_undo_chain() {
    let p = setup("files-chain");
    let file = p.project.join("edit-me.txt");
    let edit = approved_edit(&p);
    assert_success(&p.exec(S1, "printf 'rewritten\\n' > edit-me.txt"));
    let later = p.log()[0]["id"].as_u64().unwrap();
    assert!(later > edit);
    assert_eq!(read(&file), b"rewritten\n");
    assert_success(&p.undo(later));
    assert_eq!(read(&file), b"one\nTWO\nthree\n");
    assert_success(&p.undo(edit));
    assert_eq!(read(&file), b"one\ntwo\nthree\n");
}

#[test]
fn duplicate_pre_tool_use_opens_one_call() {
    let p = setup("files-duplicate");
    assert_eq!(p.hook(&p.pre("toolu_fixture02")), "");
    assert_eq!(p.hook(&p.pre("toolu_fixture02")), "");
    assert_eq!(p.commands(), 1);
    assert_eq!(p.log().len(), 1);
}

// Section 9.3: probe 2 replayed in the order Claude Code sent it, with the
// file changes Claude Code and the person made between events.
#[test]
fn probe_two_replays_in_order() {
    let p = setup("files-replay");
    let payloads: Vec<Value> = p
        .payloads()
        .into_iter()
        .filter(|v| v["session_id"] == S2)
        .collect();
    assert_eq!(payloads.len(), 35);
    let mut stale = None;
    for v in &payloads {
        let event = v["hook_event_name"].as_str().unwrap();
        let id = v["tool_use_id"].as_str().unwrap_or_default();
        let out = p.hook(v);
        if event == "PostToolUse" && id == "toolu_fixture19" {
            stale = Some(out);
        } else {
            assert_eq!(out, "", "{event} {id}");
        }
        match (event, id) {
            ("PreToolUse", "toolu_fixture14") => {
                replace_like_claude(&p.project.join("hard.txt"), b"A\n")
            }
            ("PreToolUse", "toolu_fixture16") => {
                write_in_place(&p.project.join("ro-dir/f.txt"), b"A\n")
            }
            ("PreToolUse", "toolu_fixture19") => {
                let file = p.project.join("busy.txt");
                write_in_place(&file, b"a\nperson\n");
                replace_like_claude(&file, b"A\nperson\n");
            }
            ("PreToolUse", "toolu_fixture23") => {
                replace_like_claude(&p.project.join("sub.txt"), b"A\nb\n")
            }
            ("PreToolUse", "toolu_fixture24") => {
                let agent = p.agent_transcript(S2, AGENT);
                fs::create_dir_all(agent.parent().unwrap()).unwrap();
                fs::write(
                    &agent,
                    p.fill(&fixture("transcript-subagent-rejected.jsonl")),
                )
                .unwrap();
            }
            _ => {}
        }
    }
    let ops = |id: &str| p.ops(p.id_of(id));
    assert_eq!(ops("toolu_fixture14"), ["delete", "create"]);
    assert_eq!(ops("toolu_fixture16"), ["modify"]);
    assert_eq!(ops("toolu_fixture19"), ["delete", "create"]);
    assert_eq!(ops("toolu_fixture23"), ["delete", "create"]);
    assert_eq!(ops("toolu_fixture24"), Vec::<String>::new());
    assert_eq!(stale, Some(stale_message(p.id_of("toolu_fixture19"))));
    let log = p.log();
    assert_eq!(log.len(), 5);
    for command in &log {
        assert_eq!(command["status"], "finished", "{command}");
    }
    let exits: Vec<_> = log.iter().rev().map(|c| c["exit_status"].clone()).collect();
    assert_eq!(exits, [json!(0), json!(0), json!(0), json!(0), json!(1)]);
    assert_eq!(
        p.show(p.id_of("toolu_fixture24"))["meta"]["agent_id"],
        AGENT
    );
    assert!(
        fs::read_dir(p.home.join("claude/calls"))
            .unwrap()
            .next()
            .is_none()
    );
}
