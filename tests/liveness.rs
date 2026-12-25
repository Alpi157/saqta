//! Commands whose supervisor died: when they can no longer run, undo and gc
//! treat them like any other command (decision 0053).
mod common;
use common::*;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Output, Stdio},
    time::{Duration, Instant},
};

fn home(s: &Sandbox) -> PathBuf {
    PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")])
}
fn folder(s: &Sandbox, id: u64) -> PathBuf {
    home(s).join(format!("cmd/{id}"))
}
fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}
fn pad(s: &Sandbox, p: &Path) {
    for _ in 0..3 {
        assert_success(&script(s, p, "true"));
    }
}
/// `saqta gc --older-than 0s`: what it reports.
fn gc(s: &Sandbox) -> Value {
    let o = run(s.saqta(&["gc", "--older-than", "0s", "--json"]));
    assert_success(&o);
    serde_json::from_slice(&o.stdout).unwrap()
}
fn refused_as_running(o: &Output) {
    assert!(!o.status.success());
    assert!(err(o).contains("still running"), "{}", err(o));
}
fn start_time(pid: i32) -> u64 {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let fields = stat.rsplit_once(')').unwrap().1;
    fields.split_whitespace().nth(19).unwrap().parse().unwrap()
}
fn absent(pid: i32) -> bool {
    !Path::new(&format!("/proc/{pid}")).exists()
}

/// What is left of command 1: its processes, and its input. It goes on until
/// that closes.
struct Rest {
    pids: Vec<i32>,
    input: ChildStdin,
}
/// Start a command that deletes `old` and waits, and kill its supervisor. The
/// command is number 1 and its shell goes on.
fn cut(s: &Sandbox, p: &Path) -> Rest {
    fs::write(p.join("old"), b"before").unwrap();
    // Quiet, so nothing holds the test's pipes once the wrapper is gone.
    let mut c = s.exec(&["-c", &format!("exec >/dev/null 2>&1; rm old; {WAIT}")]);
    c.current_dir(p);
    let input = cut_off(s, c, &p.join("up"));
    let pids = recorded_pids(s);
    Rest { pids, input }
}
/// Let the rest of the command end, and wait until none of it is there.
fn release(rest: Rest) {
    drop(rest.input);
    wait_until(Duration::from_secs(5), || {
        rest.pids.iter().all(|&p| absent(p))
    });
}
/// A command cut short, with all of its processes gone.
fn dead(s: &Sandbox, p: &Path) {
    release(cut(s, p));
}
/// Every pid command 1 recorded: supervisor, child and effects.
fn recorded_pids(s: &Sandbox) -> Vec<i32> {
    let meta = meta(s);
    let child: i32 =
        serde_json::from_slice(&fs::read(folder(s, 1).join("child")).unwrap()).unwrap();
    let mut pids = BTreeSet::from([meta["supervisor"].as_i64().unwrap() as i32, child]);
    let log = fs::read_to_string(folder(s, 1).join("effects.log")).unwrap();
    pids.extend(
        log.lines()
            .map(|l| l.split('\t').nth(2).unwrap().parse::<i32>().unwrap()),
    );
    pids.into_iter().collect()
}
/// Every start time command 1 recorded: supervisor, child and effects.
fn recorded_starts(s: &Sandbox) -> Vec<u64> {
    let child = fs::read(folder(s, 1).join("child-start")).unwrap();
    let mut starts = vec![
        meta(s)["supervisor_start"].as_u64().unwrap(),
        serde_json::from_slice(&child).unwrap(),
    ];
    let log = fs::read_to_string(folder(s, 1).join("effects.log")).unwrap();
    starts.extend(log.lines().map(|l| {
        let note: Value = serde_json::from_str(l.split('\t').nth(8).unwrap()).unwrap();
        note["pid_start"].as_u64().unwrap()
    }));
    starts
}
fn meta(s: &Sandbox) -> Value {
    serde_json::from_slice(&fs::read(folder(s, 1).join("meta")).unwrap()).unwrap()
}
fn edit_meta(s: &Sandbox, edit: impl Fn(&mut Value)) {
    let mut m = meta(s);
    edit(&mut m);
    fs::write(folder(s, 1).join("meta"), serde_json::to_vec(&m).unwrap()).unwrap();
}
/// Rewrite the pid and the note of each recorded effect.
fn edit_effects(s: &Sandbox, edit: impl Fn(&mut String, &mut Value)) {
    let log = folder(s, 1).join("effects.log");
    let mut out = String::new();
    for line in fs::read_to_string(&log).unwrap().lines() {
        let mut fields: Vec<String> = line.split('\t').map(str::to_owned).collect();
        let mut note: Value = serde_json::from_str(&fields[8]).unwrap();
        edit(&mut fields[2], &mut note);
        fields[8] = serde_json::to_string(&note).unwrap();
        out.push_str(&fields.join("\t"));
        out.push('\n');
    }
    fs::write(log, out).unwrap();
}
/// Make the record look like one from before decision 0053.
fn strip_new_fields(s: &Sandbox) {
    edit_meta(s, |m| {
        let m = m.as_object_mut().unwrap();
        m.remove("place");
        m.remove("supervisor_start");
    });
    edit_effects(s, |_, note| {
        note.as_object_mut().unwrap().remove("pid_start");
    });
    let _ = fs::remove_file(folder(s, 1).join("child-start"));
}
/// A process that has nothing to do with the command.
struct Stranger(Child);
impl Stranger {
    fn new(s: &Sandbox) -> Self {
        Self(s.command("sleep").arg("60").spawn().unwrap())
    }
    /// One that started at a later clock tick than every process command 1
    /// recorded. Start times count ticks of 10 ms, and Saqta rightly takes an
    /// equal one for the recorded process.
    fn later(s: &Sandbox) -> Self {
        let recorded = recorded_starts(s).into_iter().max().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let stranger = Self::new(s);
            if start_time(stranger.pid()) > recorded {
                return stranger;
            }
            drop(stranger);
            assert!(Instant::now() < deadline, "no later tick than {recorded}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn pid(&self) -> i32 {
        self.0.id() as i32
    }
    /// Give the stranger the pid of the command's supervisor and of its
    /// effects, as when the kernel reuses them. `start` also copies its
    /// start time.
    fn takes_pids(&self, s: &Sandbox, start: bool) {
        let began = start_time(self.pid());
        edit_meta(s, |m| {
            m["supervisor"] = json!(self.pid());
            if start {
                m["supervisor_start"] = json!(began);
            }
        });
        edit_effects(s, |pid, note| {
            *pid = self.pid().to_string();
            if start {
                note["pid_start"] = json!(began);
            }
        });
        for marker in s.run_markers() {
            fs::remove_file(home(s).join(format!("run/{marker}"))).unwrap();
        }
        fs::write(home(s).join(format!("run/{}", self.pid())), b"").unwrap();
    }
}
impl Drop for Stranger {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
/// Remove the run marker a test made for a stranger.
fn forget(s: &Sandbox, stranger: Stranger) {
    let marker = home(s).join(format!("run/{}", stranger.pid()));
    drop(stranger);
    let _ = fs::remove_file(marker);
}

/// F3: while a background job outlives its supervisor, undo refuses and gc
/// keeps the command. Once the job ends, undo works and gc collects it.
#[test]
fn a_command_without_its_supervisor_ends_with_its_last_job() {
    let (s, p) = capture_fixture("live-background");
    fs::write(p.join("old"), b"before").unwrap();
    let before = tree_hash(&p);
    // The job writes before the supervisor dies, so it is a recorded process.
    let mut c = s.exec(&[
        "-c",
        &format!(
            "rm old; exec 3<&0; {WAIT} <&3 >/dev/null 2>&1 & while [ ! -s up ]; do sleep 0.01; done"
        ),
    ]);
    c.current_dir(&p);
    let mut command = Running::spawn_with_stdin(c);
    let input = command.child.stdin.take();
    assert_success(&command.output());
    let job: i32 = fs::read_to_string(p.join("up"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let markers = s.run_markers();
    assert_eq!(markers.len(), 1, "the supervisor waits for the job");
    signal(markers[0], libc::SIGKILL);
    wait_until(Duration::from_secs(5), || absent(markers[0]));
    pad(&s, &p);
    assert!(!absent(job), "the job outlives its supervisor");
    refused_as_running(&undo(&s, 1));
    assert_eq!(shown(&s, 1)["status"], "incomplete");
    gc(&s);
    assert!(folder(&s, 1).exists(), "a command that may run is kept");

    drop(input);
    wait_until(Duration::from_secs(5), || absent(job));
    assert_success(&undo(&s, 1));
    assert_tree(&before, &p);
    let report = gc(&s);
    assert!(!folder(&s, 1).exists(), "{report}");
    assert!(!home(&s).join("q/main/1").exists());
}

/// F3: gc collects a dead command that nobody undid, with its kept copies.
#[test]
fn gc_collects_a_dead_command_and_its_copies() {
    let (s, p) = capture_fixture("live-collect");
    dead(&s, &p);
    pad(&s, &p);
    let dry = run(s.saqta(&["gc", "--older-than", "0s", "--dry-run"]));
    assert!(
        String::from_utf8_lossy(&dry.stdout).contains("would collect command 1: age"),
        "{}",
        String::from_utf8_lossy(&dry.stdout)
    );
    assert!(folder(&s, 1).exists());
    assert!(!folder(&s, 1).join("end").exists(), "no end is made up");
    let report = gc(&s);
    assert_eq!(report["damaged"], json!([]), "{report}");
    assert!(!folder(&s, 1).exists(), "{report}");
    assert!(!home(&s).join("q/main/1").exists());
}

/// The supervisor can die in the middle of a journal line (decision 0012).
/// gc reads the complete lines, as show and undo do.
#[test]
fn gc_collects_a_dead_command_with_a_cut_last_line() {
    let (s, p) = capture_fixture("live-cut-line");
    dead(&s, &p);
    let mut log = fs::OpenOptions::new()
        .append(true)
        .open(folder(&s, 1).join("effects.log"))
        .unwrap();
    log.write_all(b"3\t17").unwrap();
    pad(&s, &p);
    let report = gc(&s);
    assert_eq!(report["damaged"], json!([]), "{report}");
    assert!(!folder(&s, 1).exists(), "{report}");
}

/// F3: nothing from an earlier boot still runs, whatever its pids say now.
#[test]
#[cfg(debug_assertions)]
fn an_earlier_boot_ends_a_command_whose_pids_are_taken() {
    let (mut s, p) = capture_fixture("live-boot");
    dead(&s, &p);
    let stranger = Stranger::new(&s);
    // Even the start time matches: only the boot can tell them apart.
    stranger.takes_pids(&s, true);
    pad(&s, &p);
    assert_eq!(shown(&s, 1)["status"], "running");
    refused_as_running(&undo(&s, 1));

    s.env
        .insert("SAQTA_TEST_BOOT_ID".into(), "a later boot".into());
    assert_eq!(shown(&s, 1)["status"], "incomplete");
    assert_success(&undo(&s, 1));
    assert_eq!(fs::read(p.join("old")).unwrap(), b"before");
    let report = gc(&s);
    assert!(!folder(&s, 1).exists(), "{report}");
    forget(&s, stranger);
}

/// F3: a process that started at another time isn't the recorded one.
#[test]
fn a_reused_pid_is_not_the_recorded_process() {
    let (s, p) = capture_fixture("live-reuse");
    dead(&s, &p);
    let stranger = Stranger::later(&s);
    stranger.takes_pids(&s, false);
    pad(&s, &p);
    assert_eq!(shown(&s, 1)["status"], "incomplete");
    assert_success(&undo(&s, 1));
    assert_eq!(fs::read(p.join("old")).unwrap(), b"before");
    let report = gc(&s);
    assert!(!folder(&s, 1).exists(), "{report}");
    forget(&s, stranger);
}

/// Guard: a rule ended the command while its background job goes on as the
/// next command. The command has an `end`, but its supervisor still runs, so
/// undo refuses and gc keeps it.
#[test]
fn a_finished_command_whose_job_lives_on_is_still_running() {
    let (mut s, p) = capture_fixture("live-split");
    s.env.remove(OsStr::new("SAQTA_RULES"));
    fs::write(p.join(".env"), b"secret").unwrap();
    let o = script(
        &s,
        &p,
        "cd ..; (i=0; while [ ! -e release ] && [ $i -lt 3000 ]; do i=$((i+1)); sleep 0.02; done) >/dev/null 2>&1 & rm project/.env",
    );
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    let supervisor = s.run_markers()[0];
    assert_eq!(shown(&s, 1)["status"], "finished");
    assert_eq!(shown(&s, 2)["status"], "running");
    pad(&s, &p);
    refused_as_running(&undo(&s, 1));
    gc(&s);
    assert!(folder(&s, 1).exists());
    fs::write(p.with_file_name("release"), b"").unwrap();
    wait_until(Duration::from_secs(5), || absent(supervisor));
    assert_success(&undo(&s, 1));
}

/// F3: a run marker left behind and a reused pid don't make a finished
/// command run again.
#[test]
fn a_reused_pid_does_not_block_a_finished_command() {
    let (s, p) = capture_fixture("live-finished");
    fs::write(p.join("old"), b"before").unwrap();
    assert_success(&script(&s, &p, "rm old"));
    let stranger = Stranger::later(&s);
    stranger.takes_pids(&s, false);
    pad(&s, &p);
    assert_success(&undo(&s, 1));
    assert_eq!(fs::read(p.join("old")).unwrap(), b"before");
    let report = gc(&s);
    assert!(!folder(&s, 1).exists(), "{report}");
    forget(&s, stranger);
}

/// Guard: the child outlives its supervisor, with its recorded start time.
#[test]
fn a_living_child_keeps_its_command() {
    let (s, p) = capture_fixture("live-child");
    let rest = cut(&s, &p);
    pad(&s, &p);
    // Only the child is left to tell: no effect names it.
    let child: i32 =
        serde_json::from_slice(&fs::read(folder(&s, 1).join("child")).unwrap()).unwrap();
    assert!(!absent(child));
    edit_effects(&s, |pid, _| *pid = i32::MAX.to_string());
    refused_as_running(&undo(&s, 1));
    gc(&s);
    assert!(folder(&s, 1).exists());
    release(rest);
}

/// Guard for `WAIT`: the shell really lives on without its supervisor. A loop
/// of 3,000 times `sleep 0.02` was over after about a second, as no `sleep`
/// could start.
#[test]
fn a_waiting_shell_outlives_its_supervisor() {
    let (s, p) = capture_fixture("live-waiting");
    let rest = cut(&s, &p);
    std::thread::sleep(Duration::from_secs(3));
    assert!(!rest.pids.iter().all(|&pid| absent(pid)));
    let shell: i32 =
        serde_json::from_slice(&fs::read(folder(&s, 1).join("child")).unwrap()).unwrap();
    assert!(!absent(shell));
    assert_eq!(shown(&s, 1)["status"], "incomplete");
    release(rest);
}

/// F3: records from before decision 0053 carry no start times, so any
/// process with a recorded pid still counts as the recorded one.
#[test]
fn an_older_record_goes_by_its_pids_alone() {
    let (s, p) = capture_fixture("live-older");
    dead(&s, &p);
    strip_new_fields(&s);
    let stranger = Stranger::new(&s);
    let log = folder(&s, 1).join("effects.log");
    let recorded = fs::read(&log).unwrap();
    edit_effects(&s, |pid, _| *pid = stranger.pid().to_string());
    pad(&s, &p);
    refused_as_running(&undo(&s, 1));
    gc(&s);
    assert!(folder(&s, 1).exists(), "one pid is alive: kept");
    fs::write(&log, recorded).unwrap();
    let report = gc(&s);
    assert!(!folder(&s, 1).exists(), "{report}");
}

// ------------------------------------------------------- PID namespaces

const PID_NAMESPACE: &[&str] = &[
    "--user",
    "--map-current-user",
    "--pid",
    "--fork",
    "--kill-child",
    "--mount-proc",
];
fn namespaces(s: &Sandbox) -> bool {
    let mut c = s.command("unshare");
    c.args(PID_NAMESPACE).arg("/bin/true");
    match c.output() {
        Ok(o) if o.status.success() => true,
        other => {
            note(format!("SKIP: unprivileged PID namespace: {other:?}"));
            false
        }
    }
}
/// Command 1, running in its own PID namespace as in Codex's sandbox, where
/// the namespace's PID 1 isn't Saqta.
fn sandboxed(s: &Sandbox, p: &Path) -> Child {
    fs::write(p.join("old"), b"before").unwrap();
    let mut c = s.command("unshare");
    c.current_dir(p).args(PID_NAMESPACE).args([
        "sh",
        "-c",
        &format!("{BIN} exec -- timeout 60 sh -c 'rm old; echo up > up; sleep 60'; true"),
    ]);
    let child = c.stdin(Stdio::null()).spawn().unwrap();
    wait_until(Duration::from_secs(5), || {
        fs::metadata(p.join("up")).is_ok_and(|m| m.len() > 0)
    });
    child
}
/// A pid means nothing in another PID namespace. From outside, a command in
/// a live one may run. When the namespace is gone, undo goes ahead and gc
/// waits for the next boot.
#[test]
#[cfg(debug_assertions)]
fn a_command_in_another_pid_namespace_is_judged_by_the_namespace() {
    let (mut s, p) = capture_fixture("live-namespace");
    if !namespaces(&s) {
        return;
    }
    let mut sandbox = sandboxed(&s, &p);
    pad(&s, &p);
    assert_eq!(shown(&s, 1)["status"], "running");
    refused_as_running(&undo(&s, 1));
    gc(&s);
    assert!(folder(&s, 1).exists(), "kept while its namespace lives");

    sandbox.kill().unwrap();
    sandbox.wait().unwrap();
    wait_until(Duration::from_secs(5), || {
        shown(&s, 1)["status"] == "incomplete"
    });
    gc(&s);
    assert!(folder(&s, 1).exists(), "the same boot: kept");
    assert_success(&undo(&s, 1));
    assert_eq!(fs::read(p.join("old")).unwrap(), b"before");
    s.env
        .insert("SAQTA_TEST_BOOT_ID".into(), "a later boot".into());
    let report = gc(&s);
    assert!(!folder(&s, 1).exists(), "{report}");
    assert_success(&run(s.saqta(&["status"])));
    for marker in s.run_markers() {
        let _ = fs::remove_file(home(&s).join(format!("run/{marker}")));
    }
}
/// Guard: a collector inside a sandbox can't see the host's processes, so it
/// keeps the host's running commands.
#[test]
fn a_collector_in_a_sandbox_keeps_the_hosts_commands() {
    let (s, p) = capture_fixture("live-from-inside");
    if !namespaces(&s) {
        return;
    }
    let rest = cut(&s, &p);
    pad(&s, &p);
    let mut c = s.command("unshare");
    c.args(PID_NAMESPACE)
        .args([BIN, "gc", "--older-than", "0s"]);
    assert_success(&run(c));
    assert!(folder(&s, 1).exists());
    release(rest);
    assert_eq!(shown(&s, 1)["status"], "incomplete");
}

// -------------------------------------------------- open Codex patches

/// Codex applies a patch after the hook that recorded it has exited, and may
/// wait for approval first. gc keeps an open patch until the next boot.
#[test]
#[cfg(debug_assertions)]
fn an_open_codex_patch_is_kept_until_the_next_boot() {
    let (mut s, p) = capture_fixture("live-patch");
    fs::write(p.join("file"), b"old").unwrap();
    let payload = json!({
        "session_id": "synthetic-session", "tool_use_id": "synthetic-call", "cwd": p,
        "hook_event_name": "PreToolUse", "tool_name": "apply_patch",
        "tool_input": {"command": "*** Begin Patch\n*** Delete File: file\n*** End Patch\n"},
    });
    let mut c = s.saqta(&["hook", "codex"]);
    c.current_dir(&p);
    assert_success(&Running::spawn(c, Some(&serde_json::to_vec(&payload).unwrap())).output());
    assert_eq!(shown(&s, 1)["status"], "incomplete");
    pad(&s, &p);
    gc(&s);
    assert!(folder(&s, 1).exists(), "Codex may still apply it");
    s.env
        .insert("SAQTA_TEST_BOOT_ID".into(), "a later boot".into());
    let report = gc(&s);
    assert!(!folder(&s, 1).exists(), "{report}");
}
