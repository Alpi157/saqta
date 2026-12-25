// Each integration test binary uses a different subset of these helpers.
#![allow(dead_code)]
#[path = "../../src/sys/test_support.rs"]
mod test_support;
mod timeout;
pub mod undo_log;
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs,
    io::{Read, Write},
    os::fd::AsRawFd,
    os::unix::ffi::OsStrExt,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

pub const BIN: &str = env!("CARGO_BIN_EXE_saqta");
pub fn encoded_path(path: &Path) -> String {
    let mut name = String::new();
    for &byte in path.as_os_str().as_bytes() {
        if (b' '..=b'~').contains(&byte) && byte != b'%' {
            name.push(char::from(byte));
        } else {
            use std::fmt::Write;
            write!(name, "%{byte:02X}").unwrap();
        }
    }
    name
}
pub fn notification_counts(folder: &Path) -> std::io::Result<[u64; 5]> {
    timeout::notification_counts(folder)
}
const TIMEOUT: Duration = Duration::from_secs(10);
static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

pub struct Sandbox {
    pub dir: PathBuf,
    pub env: BTreeMap<OsString, OsString>,
    pub tag: String,
}
impl Sandbox {
    pub fn new(name: &str) -> Self {
        let tag = format!(
            "s-{:010x}",
            (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos() as u64
                ^ NEXT_ID.fetch_add(1, Ordering::Relaxed) as u64)
                & 0xffffffffff
        );
        let mut root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/saqta-tests");
        // A flake hunt can prune its own empty fixture directories between runs.
        if let Some(run_dir) = std::env::var_os("SAQTA_TEST_RUN_DIR").map(PathBuf::from) {
            assert_eq!(run_dir.parent(), Some(root.as_path()));
            assert!(
                run_dir
                    .file_name()
                    .is_some_and(|name| name.as_bytes().starts_with(b"r."))
            );
            root = run_dir;
        }
        let dir = root.join(name).join(&tag);
        fs::create_dir_all(dir.parent().unwrap()).unwrap();
        fs::create_dir(&dir).unwrap();
        let mut env: BTreeMap<_, _> = std::env::vars_os().collect();
        // Pass SAQTA_NO_SYNC_WAKE through for stress mode and both taskset CI steps.
        // The CI timeouts step runs all five tests with synchronous wakeups disabled.
        for key in [
            "SAQTA_SUPERVISED",
            "SAQTA_STRICT",
            "SAQTA_TEST_RUN_DIR",
            "SAQTA_DEBUG",
            "SAQTA_TEST_ABORT_AFTER",
            "SAQTA_TEST_ABORT_CLOSE",
            "SAQTA_TEST_STOP_UNDO",
            "SAQTA_TEST_ABORT_UNDO_FINALIZE",
            "SAQTA_TEST_ABORT_UNDO_MARKED",
            "SAQTA_TEST_ABORT_GC",
            "SAQTA_TEST_TEMP_ROOT",
            "SAQTA_TEST_SNAPSHOT_FAIL",
            "SAQTA_TEST_EFFECT_WRITE_FAIL",
            "SAQTA_TEST_FAIL_RESTORE_AFTER",
            "SAQTA_TEST_ABORT_FOLDERS",
            "SAQTA_TEST_FOREIGN_FOLDER",
            "SAQTA_TEST_HOLD_RACE",
            "SAQTA_TEST_HOLD_PAUSE",
            "SAQTA_TEST_OUTSIDE_CHANGE",
            "SAQTA_TEST_OUTSIDE_CONTENT",
            "SAQTA_TEST_OUTSIDE_DONE",
            "SAQTA_TEST_LINK_PAUSE",
            "SAQTA_TEST_LINK_PAUSE_DIR",
            "SAQTA_TEST_LINK_GONE",
            "SAQTA_TEST_HOLD_FLICKER",
            "SAQTA_TEST_ABORT_BEFORE_SIZES",
            "SAQTA_TEST_ABORT_WHOLE",
            "SAQTA_TEST_WHOLE_AFTER",
            "SAQTA_TEST_COUNT_SYNCS",
            "SAQTA_TEST_FAIL_SYNC",
            "SAQTA_TEST_BOOT_ID",
            "SAQTA_TEST_HIDE_SYSTEM_GIT",
            "SAQTA_TEST_OTHER_FILESYSTEM",
        ] {
            env.remove(OsStr::new(key));
        }
        // A suite started from inside Claude Code inherits CLAUDECODE and
        // CLAUDE_* variables. Tests set only the ones they need, as CI would.
        env.retain(|key, _| !key.as_bytes().starts_with(b"CLAUDE"));
        // Enable diagnostics for the whole fixture, including direct commands,
        // so tests of environment preservation still compare identical inputs.
        env.insert("SAQTA_DEBUG".into(), "1".into());
        // M1-M5 fixtures and the property harness exercise explicit undo.
        // The rules suite enables the production policy.
        env.insert("SAQTA_RULES".into(), "off".into());
        for key in [
            "HOME",
            "XDG_DATA_HOME",
            "XDG_CONFIG_HOME",
            "XDG_STATE_HOME",
            "SAQTA_HOME",
        ] {
            let path = dir.join(key);
            fs::create_dir(&path).unwrap();
            env.insert(key.into(), path.into_os_string());
        }
        let mut search = vec![Path::new(BIN).parent().unwrap().to_owned()];
        search.extend(std::env::split_paths(
            env.get(OsStr::new("PATH"))
                .unwrap_or(&OsString::from("/bin:/usr/bin")),
        ));
        env.insert("PATH".into(), std::env::join_paths(search).unwrap());
        let sandbox = Self { dir, env, tag };
        #[cfg(debug_assertions)]
        {
            static BUILD: OnceLock<Result<(), String>> = OnceLock::new();
            let verified = BUILD.get_or_init(|| {
                verify_build(
                    &run(sandbox.saqta(&["__harness", "--build-info"])),
                    Path::new(env!("CARGO_MANIFEST_DIR")),
                )
            });
            assert!(verified.is_ok(), "{}", verified.as_ref().unwrap_err());
        }
        sandbox
    }
    pub fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new(program);
        command.current_dir(&self.dir).env_clear().envs(&self.env);
        command
    }
    pub fn saqta(&self, args: &[&str]) -> Command {
        let mut command = self.command(BIN);
        command.args(args);
        command
    }
    pub fn exec(&self, args: &[&str]) -> Command {
        let mut command = self.saqta(&["exec"]);
        command.args(args);
        command
    }
    pub fn run(&self, args: &[&str]) -> Output {
        run(self.exec(args))
    }
    pub fn spawn(&self, script: &str) -> Running {
        Running::spawn(self.exec(&["-c", script]), None)
    }
    pub fn run_markers(&self) -> Vec<i32> {
        let home = self
            .env
            .get(OsStr::new("SAQTA_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                self.env
                    .get(OsStr::new("XDG_DATA_HOME"))
                    .map(|p| PathBuf::from(p).join("saqta"))
                    .unwrap_or_else(|| {
                        PathBuf::from(&self.env[OsStr::new("HOME")]).join(".local/share/saqta")
                    })
            });
        fs::read_dir(home.join("run"))
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
            .collect()
    }
    /// Wait until no saqta of this sandbox runs. That includes a background
    /// collector, and the wrapper: it starts the collector after its run
    /// marker is gone, and before it exits itself.
    pub fn wait_for_saqta(&self, limit: Duration) -> Result<(), String> {
        let deadline = Instant::now() + limit;
        let mut quiet = false;
        loop {
            let running: Vec<String> = fs::read_dir("/proc")
                .unwrap()
                .filter_map(|e| saqta_in(e.ok()?.file_name().to_str()?.parse().ok()?, &self.dir))
                .collect();
            // Twice: one look can pass the place of a new collector just
            // before its wrapper starts it and exits.
            if running.is_empty() && quiet {
                return Ok(());
            }
            quiet = running.is_empty();
            if !quiet && Instant::now() >= deadline {
                return Err(format!(
                    "saqta still runs {limit:?} after the test in {}, which stays: {running:?}",
                    self.dir.display()
                ));
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
    pub fn wait_file(&self, file: &str) {
        wait_until(Duration::from_secs(3), || {
            self.dir.join(file).metadata().is_ok_and(|m| m.len() > 0)
        });
    }
}

// Reject a foreign checkout's cached executable before any fault injection.
pub fn verify_build(output: &Output, expected: &Path) -> Result<(), String> {
    let repair = "use a separate Cargo target directory for each checkout; run `cargo clean -p saqta` here and rebuild";
    if !output.status.success() {
        return Err(format!(
            "Saqta test executable {BIN} cannot report its build provenance: {}; {repair}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let info: serde_json::Value = serde_json::from_slice(&output.stdout).map_err(|e| {
        format!("Saqta test executable {BIN} returned invalid build provenance: {e}; {repair}")
    })?;
    let manifest: Vec<u8> = serde_json::from_value(info["manifest_dir"].clone())
        .map_err(|e| format!("missing manifest path from {BIN}: {e}; {repair}"))?;
    if manifest != expected.as_os_str().as_bytes() || info["notification_observations"] != 1 {
        return Err(format!(
            "wrong Saqta test executable {BIN}: built in {:?}, expected {:?}, notification_observations={}; {repair}",
            OsStr::from_bytes(&manifest),
            expected,
            info["notification_observations"]
        ));
    }
    Ok(())
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        if thread::panicking() {
            return;
        }
        wait_until(Duration::from_secs(3), || self.run_markers().is_empty());
        // Some tests delay their collector by seconds.
        if let Err(running) = self.wait_for_saqta(Duration::from_secs(30)) {
            panic!("{running}");
        }
        if let Err(e) = fs::remove_dir_all(&self.dir) {
            panic!(
                "can't delete the sandbox {}: {e}; left: {:?}",
                self.dir.display(),
                files_under(&self.dir)
            );
        }
    }
}

/// The command line of `pid` when it is a saqta of the sandbox at `dir`. Every
/// process a test starts has the sandbox's paths in its environment, and a
/// background collector inherits them.
fn saqta_in(pid: i32, dir: &Path) -> Option<String> {
    let read = |file: &str| fs::read(format!("/proc/{pid}/{file}")).ok();
    // The name stays with a fork, and with a copy of the binary elsewhere.
    if !read("comm")?.starts_with(b"saqta") {
        return None;
    }
    let environment = read("environ")?;
    let dir = bytes(dir);
    if environment.is_empty() {
        // One that is just starting has none yet. A zombie never will.
        let stat = read("stat")?;
        let state = stat.iter().rposition(|&b| b == b')')? + 2;
        if stat.get(state) == Some(&b'Z') {
            return None;
        }
    } else if !environment.windows(dir.len()).any(|b| b == dir) {
        return None;
    }
    let command = String::from_utf8_lossy(&read("cmdline")?).replace('\0', " ");
    Some(format!("{pid} {}", command.trim_end()))
}
/// What is left in a folder that can't be deleted, however it changes.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = vec![dir.to_owned()];
    let mut next = 0;
    while let Some(p) = found.get(next) {
        let entries = fs::read_dir(p).into_iter().flatten().flatten();
        let entries: Vec<_> = entries.map(|e| e.path()).collect();
        found.extend(entries);
        next += 1;
    }
    found.split_off(1)
}

pub fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !predicate() {
        assert!(
            Instant::now() < deadline,
            "condition did not become true within {timeout:?}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}
pub fn find_processes(tag: &str) -> Vec<i32> {
    fs::read_dir("/proc")
        .unwrap()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let pid = entry.file_name().to_str()?.parse().ok()?;
            let cmdline = fs::read(entry.path().join("cmdline")).ok()?;
            cmdline
                .split(|&b| b == 0)
                .any(|arg| arg == tag.as_bytes())
                .then_some(pid)
        })
        .collect()
}
pub fn process_group(pid: i32) -> i32 {
    let stat = fs::read(format!("/proc/{pid}/stat")).unwrap();
    let end = stat.iter().rposition(|&b| b == b')').unwrap();
    std::str::from_utf8(&stat[end + 2..])
        .unwrap()
        .split_whitespace()
        .nth(2)
        .unwrap()
        .parse()
        .unwrap()
}
pub fn signal(pid: i32, sig: i32) {
    test_support::signal(pid, sig).unwrap();
}
fn reader(mut stream: impl Read + Send + 'static) -> Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).unwrap();
        let _ = tx.send(bytes);
    });
    rx
}
/// The end of a shell command whose supervisor a test kills. It writes `up`,
/// then it waits for the end of its input, a minute at most. It starts no
/// program after `up`: without its supervisor the command can't start any, so
/// a loop around `sleep` would be over in a moment.
pub const WAIT: &str = "timeout 60 sh -c 'echo $$ > up; read line'";

/// Run `c`, which ends with `WAIT`, and kill its supervisor once `up` is
/// there. What is left of the command lives until the returned input closes.
pub fn cut_off(s: &Sandbox, c: Command, up: &Path) -> std::process::ChildStdin {
    let mut running = Running::spawn_with_stdin(c);
    let input = running.child.stdin.take().unwrap();
    running.wait_ready("the command waits", || {
        s.run_markers().len() == 1 && fs::metadata(up).is_ok_and(|m| m.len() > 0)
    });
    signal(s.run_markers()[0], libc::SIGKILL);
    assert!(!running.output().status.success());
    input
}
// Drain both pipes concurrently, and bound both process wait and pipe EOF waits.
// On timeout diagnose first, then kill the entire owned tree, including orphans
// holding a pipe open. Ordinary commands retain the short ten-second deadline.
pub struct Running {
    pub child: Child,
    stdout: Receiver<Vec<u8>>,
    stderr: Receiver<Vec<u8>>,
    started: Instant,
    timeout_started: Instant,
    watch: timeout::Watch,
}
impl Running {
    pub fn pid(&self) -> i32 {
        self.child.id() as i32
    }
    pub fn spawn(command: Command, input: Option<&[u8]>) -> Self {
        let mut running = Self::launch(command, input.is_some());
        if let Some(input) = input {
            running
                .child
                .stdin
                .take()
                .unwrap()
                .write_all(input)
                .unwrap();
        }
        running
    }
    pub fn spawn_with_stdin(command: Command) -> Self {
        Self::launch(command, true)
    }
    fn launch(mut command: Command, piped_stdin: bool) -> Self {
        let started = Instant::now();
        // Freezing/killing a timeout's tree can orphan a stopped process group.
        // Keep any resulting job-control SIGHUP away from the test runner and
        // other tests. Saqta still shares its wrapper's group as in real use.
        command.process_group(0);
        command.stdin(if piped_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let pipes = [
            child.stdout.as_ref().unwrap().as_raw_fd(),
            child.stderr.as_ref().unwrap().as_raw_fd(),
        ]
        .into_iter()
        .filter_map(|fd| fs::read_link(format!("/proc/self/fd/{fd}")).ok())
        .collect();
        let watch = timeout::Watch::new(&command, child.id() as i32, pipes);
        let stdout = reader(child.stdout.take().unwrap());
        let stderr = reader(child.stderr.take().unwrap());
        Self {
            child,
            stdout,
            stderr,
            started,
            timeout_started: started,
            watch,
        }
    }
    pub fn output(self) -> Output {
        self.output_with_timeout(TIMEOUT)
    }
    pub fn wait_ready(&mut self, condition: &str, mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !ready() {
            if Instant::now() >= deadline {
                self.timed_out(TIMEOUT, &format!("setup: {condition}"));
            }
            thread::sleep(Duration::from_millis(2));
        }
    }
    // Fault injection measures its short deadline after an explicit handshake.
    // Keep the actual start time too, so diagnostics still report total elapsed.
    pub fn output_after_setup(mut self, timeout: Duration) -> Output {
        self.timeout_started = Instant::now();
        self.output_with_timeout(timeout)
    }
    pub fn output_with_timeout(mut self, timeout: Duration) -> Output {
        let deadline = self.timeout_started + timeout;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                self.timed_out(timeout, "process exit");
            }
            thread::sleep(Duration::from_millis(2));
        };
        let stdout = self
            .stdout
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|_| self.timed_out(timeout, "stdout EOF"));
        let stderr = self
            .stderr
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|_| self.timed_out(timeout, "stderr EOF"));
        Output {
            status,
            stdout,
            stderr,
        }
    }
    fn timed_out(&mut self, limit: Duration, phase: &str) -> ! {
        let elapsed = self.started.elapsed();
        self.watch.diagnose(
            elapsed,
            self.timeout_started.duration_since(self.started),
            limit,
            phase,
        );
        self.watch.kill_tree();
        self.reap_bounded();
        panic!(
            "command {} timed out after {elapsed:.3?} (limit {limit:?}; {phase}); diagnostics printed above",
            self.pid()
        );
    }
    fn reap_bounded(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(1);
        while self.child.try_wait().is_ok_and(|status| status.is_none())
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(2));
        }
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        if self.child.try_wait().is_ok_and(|status| status.is_none()) {
            self.watch.kill_tree();
            self.reap_bounded();
        }
    }
}
pub fn run(command: Command) -> Output {
    Running::spawn(command, None).output()
}
pub fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "status: {}; stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}
pub fn bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_bytes()
}

// Write directly so successful-test capture cannot hide skips or measurements.
pub fn note(message: impl std::fmt::Display) {
    writeln!(std::io::stdout(), "{message}").unwrap();
}

// Per-entry tree digests make mismatches name the exact byte path. Directory
// allocation sizes and mtimes are not part of the user-visible file snapshot.
pub fn tree_hash(root: &Path) -> BTreeMap<Vec<u8>, u64> {
    use std::{
        collections::hash_map::DefaultHasher,
        hash::{Hash, Hasher},
        os::unix::fs::MetadataExt,
    };
    fn visit(root: &Path, p: &Path, out: &mut BTreeMap<Vec<u8>, u64>) {
        let m = fs::symlink_metadata(p).unwrap();
        let mut hash = DefaultHasher::new();
        m.mode().hash(&mut hash);
        if !m.is_dir() {
            m.size().hash(&mut hash);
            m.mtime().hash(&mut hash);
            m.mtime_nsec().hash(&mut hash);
        }
        if m.is_file() {
            let mut file = fs::File::open(p).unwrap();
            let mut buf = [0u8; 8192];
            loop {
                let n = file.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                hash.write(&buf[..n]);
            }
        } else if m.file_type().is_symlink() {
            fs::read_link(p)
                .unwrap()
                .as_os_str()
                .as_bytes()
                .hash(&mut hash);
        }
        out.insert(
            p.strip_prefix(root)
                .unwrap()
                .as_os_str()
                .as_bytes()
                .to_vec(),
            hash.finish(),
        );
        if m.is_dir() {
            for e in fs::read_dir(p).unwrap() {
                visit(root, &e.unwrap().path(), out);
            }
        }
    }
    let mut out = BTreeMap::new();
    visit(root, root, &mut out);
    out
}
pub fn assert_tree(before: &BTreeMap<Vec<u8>, u64>, root: &Path) {
    let after = tree_hash(root);
    let different: Vec<_> = before
        .keys()
        .chain(after.keys())
        .filter(|p| before.get(*p) != after.get(*p))
        .map(|p| OsStr::from_bytes(p).to_string_lossy().into_owned())
        .collect();
    assert_eq!(*before, after, "different paths: {different:?}");
}
pub fn capture_fixture(name: &str) -> (Sandbox, PathBuf) {
    let s = Sandbox::new(name);
    let project = PathBuf::from(&s.env[OsStr::new("HOME")]).join("project");
    fs::create_dir(&project).unwrap();
    (s, project)
}
pub fn init_project(s: &Sandbox, project: &Path) {
    let mut git = s.command("git");
    git.current_dir(project)
        .args(["--no-optional-locks", "init", "-q"]);
    assert_success(&run(git));
    let mut init = s.saqta(&["init", "--codex"]);
    init.current_dir(project);
    assert_success(&run(init));
}
pub fn script(s: &Sandbox, project: &Path, text: &str) -> Output {
    let mut c = s.exec(&["-c", text]);
    c.current_dir(project);
    run(c)
}
pub fn last_id(s: &Sandbox) -> u64 {
    let o = run(s.saqta(&["log", "--json"]));
    assert_success(&o);
    let log: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    log[0]["id"].as_u64().unwrap()
}
pub fn undo(s: &Sandbox, id: u64) -> Output {
    run(s.saqta(&["undo", &id.to_string()]))
}
pub fn assert_recovery_data_only(s: &Sandbox) {
    let home = PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")]);
    fn check(name: &str, home: &Path) {
        let mut bytes = Vec::new();
        let mut input = name.as_bytes().iter().copied();
        while let Some(byte) = input.next() {
            if byte == b'%' {
                let hex = [input.next().unwrap(), input.next().unwrap()];
                bytes.push(u8::from_str_radix(std::str::from_utf8(&hex).unwrap(), 16).unwrap());
            } else {
                bytes.push(byte);
            }
        }
        use std::os::unix::ffi::OsStringExt;
        let path = PathBuf::from(OsString::from_vec(bytes));
        if !path.starts_with(home) {
            return;
        }
        let tail = path
            .strip_prefix(home.join("q/main"))
            .expect("repair entered bookkeeping outside quarantine");
        let mut parts = tail.components();
        assert!(
            parts
                .next()
                .unwrap()
                .as_os_str()
                .as_bytes()
                .starts_with(b"undo-")
        );
        let data = parts.next().expect("repair targeted the undo directory");
        let name = data.as_os_str().as_bytes();
        let number = name.strip_prefix(b"inode-").unwrap_or(name);
        assert!(
            !number.is_empty() && number.iter().all(u8::is_ascii_digit),
            "control file selected: {}",
            path.display()
        );
    }
    if let Ok(bytes) = fs::read(home.join("undo-aliases.json")) {
        let map: BTreeMap<String, serde_json::Value> = serde_json::from_slice(&bytes).unwrap();
        for name in map.keys() {
            check(name, &home);
        }
    }
    if let Ok(entries) = fs::read_dir(home.join("q/main")) {
        for entry in entries {
            let log = entry.unwrap().path().join("recovery.log");
            if let Ok(text) = fs::read_to_string(log) {
                for line in text.lines() {
                    check(line.split('\t').nth(1).unwrap(), &home);
                }
            }
        }
    }
}
pub fn shown(s: &Sandbox, id: u64) -> serde_json::Value {
    let o = run(s.saqta(&["show", &id.to_string(), "--json"]));
    assert_success(&o);
    serde_json::from_slice(&o.stdout).unwrap()
}
pub fn python(s: &Sandbox) -> bool {
    if s.command("python3")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
    {
        true
    } else {
        note("SKIP: python3 is missing for raw syscall test");
        false
    }
}
