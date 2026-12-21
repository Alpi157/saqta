//! Which git Saqta trusts (decision 0054).
//!
//! A trusted git may change a repository's database without a rule firing, and
//! it answers the rules' questions about tracked files. The system's git is
//! trusted at its fixed paths. Another git is trusted when the person's own
//! PATH, as the supervisor inherited it, finds it. Nothing inside the agent's
//! command line takes part.
use crate::{journal, sys};
use serde::{Deserialize, Serialize};
use std::{
    env,
    ffi::OsString,
    fs,
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{MetadataExt, PermissionsExt},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::OnceLock,
    time::{Duration, Instant},
};

const FIXED: [&str; 4] = [
    "/usr/bin/git",
    "/bin/git",
    "/usr/lib/git-core/git",
    "/usr/libexec/git-core/git",
];
/// In the store: what each git on a PATH turned out to run.
const CACHE: &str = "git-trust.json";
const CACHED: usize = 8;
/// How long asking a git may take, and how long a failed answer stands.
const PROBE_LIMIT: Duration = Duration::from_secs(5);
const RETRY_NS: u64 = 3_600_000_000_000;

type Reason = String;

#[derive(Default)]
struct Trust {
    /// The git on PATH that led to `binary`.
    entry: Option<PathBuf>,
    /// The real program: no symlink, no version manager's script.
    binary: Option<PathBuf>,
    /// Device and inode of `binary` and of `git` in its exec-path.
    identities: Vec<(u64, u64)>,
    /// What PATH offers first but Saqta doesn't trust, and why.
    refused: Vec<(PathBuf, Reason)>,
}
static TRUST: OnceLock<Trust> = OnceLock::new();

/// Settle once which git this process trusts. A normal start takes the
/// answer from the store and never runs git.
pub fn settle(home: &Path, project: &Path) {
    TRUST.get_or_init(|| search(home, project, false));
}

/// The git that answers Saqta's own questions.
pub fn binary() -> Option<PathBuf> {
    TRUST
        .get()
        .and_then(|trust| trust.binary.clone())
        .or_else(system)
}

/// Whether a running process is a trusted git.
pub fn process(pid: u32) -> bool {
    let Some(actual) = identity(&PathBuf::from(format!("/proc/{pid}/exe"))) else {
        return false;
    };
    is_fixed(actual)
        || TRUST
            .get()
            .is_some_and(|trust| trust.identities.contains(&actual))
}

fn fixed() -> &'static [&'static str] {
    #[cfg(debug_assertions)]
    if env::var_os("SAQTA_TEST_HIDE_SYSTEM_GIT").is_some() {
        return &[];
    }
    &FIXED
}
fn system() -> Option<PathBuf> {
    // The two in a bin folder; the others are exec-paths.
    fixed()
        .iter()
        .take(2)
        .map(PathBuf::from)
        .find(|p| p.is_file())
}
fn is_fixed(actual: (u64, u64)) -> bool {
    fixed()
        .iter()
        .any(|p| identity(Path::new(p)) == Some(actual))
}
fn identity(p: &Path) -> Option<(u64, u64)> {
    fs::metadata(p).ok().map(|m| (m.dev(), m.ino()))
}

/// Walk this process's PATH as a shell would. A git that isn't fit is passed
/// over, so one bad entry doesn't leave the rules without any git.
fn search(home: &Path, project: &Path, fresh: bool) -> Trust {
    let mut trust = Trust::default();
    let places = Places::new(home, project);
    let path = env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into());
    // A relative entry depends on the current folder, which is the agent's.
    for folder in env::split_paths(&path).filter(|p| p.is_absolute()) {
        let entry = folder.join("git");
        let Ok(meta) = fs::metadata(&entry) else {
            continue;
        };
        if !runnable(&meta) || trust.refused.iter().any(|(p, _)| *p == entry) {
            continue;
        }
        if is_fixed((meta.dev(), meta.ino())) {
            trust.binary = system().or_else(|| Some(entry.clone()));
            trust.entry = Some(entry);
            return trust;
        }
        let found = places
            .fit(&entry)
            .and_then(|_| lookup(home, &entry, fresh))
            .and_then(|found| places.fit(&found.binary).map(|_| found));
        match found {
            Ok(found) => {
                trust.identities.extend(identity(&found.binary));
                if let Some(companion) = found.companion {
                    match places.fit(&companion) {
                        Ok(()) => trust.identities.extend(identity(&companion)),
                        Err(reason) => trust.refused.push((companion, reason)),
                    }
                }
                trust.entry = Some(entry);
                trust.binary = Some(found.binary);
                return trust;
            }
            Err(reason) => trust.refused.push((entry, reason)),
        }
    }
    trust
}

fn runnable(meta: &fs::Metadata) -> bool {
    meta.is_file() && meta.permissions().mode() & 0o111 != 0
}

/// Folders an agent works in or Saqta owns: no git in them is trusted.
struct Places {
    home: PathBuf,
    project: PathBuf,
}
impl Places {
    fn new(home: &Path, project: &Path) -> Self {
        let canonical = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_owned());
        Self {
            home: canonical(home),
            project: canonical(project),
        }
    }
    fn fit(&self, p: &Path) -> Result<(), Reason> {
        let meta = fs::metadata(p).map_err(|e| format!("{}: {e}", journal::display(p)))?;
        if !runnable(&meta) {
            return Err(format!("{} isn't a program", journal::display(p)));
        }
        let canonical = fs::canonicalize(p).map_err(|e| format!("{}: {e}", journal::display(p)))?;
        if meta.permissions().mode() & 0o022 != 0 {
            return Err(format!(
                "group or others can change it (fix: chmod go-w {})",
                journal::display(&canonical)
            ));
        }
        if canonical.starts_with(&self.project) {
            return Err(format!(
                "it is inside the project {}",
                journal::display(&self.project)
            ));
        }
        if canonical.starts_with(&self.home) {
            return Err("it is inside Saqta's store".into());
        }
        Ok(())
    }
}

/// What tells a file apart from the one Saqta looked at before.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: i64,
    mtime_ns: i64,
}
impl Stamp {
    fn read(p: &Path) -> Option<Self> {
        let m = fs::metadata(p).ok()?;
        Some(Self {
            dev: m.dev(),
            ino: m.ino(),
            size: m.size(),
            mtime: m.mtime(),
            mtime_ns: m.mtime_nsec(),
        })
    }
}
/// What a git on PATH runs.
struct Found {
    binary: PathBuf,
    companion: Option<PathBuf>,
}
#[derive(Serialize, Deserialize)]
struct Known {
    entry: Stamp,
    answer: Answer,
}
#[derive(Serialize, Deserialize)]
enum Answer {
    Runs {
        binary: String,
        stamp: Stamp,
        companion: Option<String>,
    },
    Fails {
        reason: Reason,
        at_ns: u64,
    },
}
impl Answer {
    /// None when it has to be asked again.
    fn standing(&self) -> Option<Result<Found, Reason>> {
        match self {
            Self::Runs {
                binary,
                stamp,
                companion,
            } => {
                let binary = journal::path(binary).ok()?;
                let companion = companion.as_deref().map(journal::path).transpose().ok()?;
                (Stamp::read(&binary)? == *stamp).then_some(Ok(Found { binary, companion }))
            }
            Self::Fails { reason, at_ns } => journal::now()
                .checked_sub(*at_ns)
                .is_some_and(|age| age < RETRY_NS)
                .then(|| Err(reason.clone())),
        }
    }
}

/// What `entry` runs, from the store when the answer still stands.
fn lookup(home: &Path, entry: &Path, fresh: bool) -> Result<Found, Reason> {
    let cache = home.join(CACHE);
    let stamp = Stamp::read(entry).ok_or("it disappeared")?;
    let mut known: Vec<Known> = journal::read_json_optional(&cache)
        .ok()
        .flatten()
        .unwrap_or_default();
    if !fresh
        && let Some(answer) = known
            .iter()
            .find(|k| k.entry == stamp)
            .and_then(|k| k.answer.standing())
    {
        return answer;
    }
    let found = probe(entry);
    let answer = match &found {
        Ok(found) => Stamp::read(&found.binary).map(|stamp| Answer::Runs {
            binary: journal::display(&found.binary),
            stamp,
            companion: found.companion.as_deref().map(journal::display),
        }),
        Err(reason) => Some(Answer::Fails {
            reason: reason.clone(),
            at_ns: journal::now(),
        }),
    };
    if let Some(answer) = answer
        && !crate::exec::is_supervised()
    {
        known.retain(|k| k.entry != stamp);
        known.insert(
            0,
            Known {
                entry: stamp,
                answer,
            },
        );
        known.truncate(CACHED);
        // Without the cache the next start asks again.
        let _ = journal::json_write(&cache, &known);
    }
    found
}

/// Run `entry` twice, away from any repository. While it waits for a second
/// name to hash, /proc shows the program behind symlinks and scripts.
fn probe(entry: &Path) -> Result<Found, Reason> {
    let deadline = Instant::now() + PROBE_LIMIT;
    let hash = ["hash-object", "--no-filters", "--stdin-paths"];
    let binary = ask(entry, &hash, deadline, |child, line| {
        if !matches!(line.len(), 40 | 64) || !line.iter().all(u8::is_ascii_hexdigit) {
            return Err("it doesn't answer like git".into());
        }
        fs::read_link(format!("/proc/{}/exe", child.id())).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                "it ended before Saqta could see which program it runs".into()
            }
            _ => e.to_string(),
        })
    })?;
    if binary.file_name().is_none_or(|name| name != "git") {
        return Err(format!(
            "it runs {}, which isn't named git",
            journal::display(&binary)
        ));
    }
    let exec_path = ask(entry, &["--exec-path"], deadline, |_, line| {
        Ok(PathBuf::from(OsString::from_vec(line.to_vec())))
    })?;
    Ok(Found {
        binary,
        companion: fs::canonicalize(exec_path.join("git"))
            .ok()
            .filter(|p| p.file_name().is_some_and(|name| name == "git")),
    })
}

/// The first line `program --version` prints, or why there is none. It never
/// waits longer than the limit.
pub fn version_line(program: &Path) -> Result<String, Reason> {
    ask(
        program,
        &["--version"],
        Instant::now() + PROBE_LIMIT,
        |_, line| Ok(String::from_utf8_lossy(line).into_owned()),
    )
}

/// Start a git, give it one path to read, and pass its first line of output
/// to `look` while the process still exists. The path is in the pipe before
/// the process starts: Saqta itself holds the reading end then, so a program
/// that exits or closes its input early can't raise SIGPIPE here.
fn ask<T>(
    git: &Path,
    args: &[&str],
    deadline: Instant,
    look: impl FnOnce(&Child, &[u8]) -> Result<T, Reason>,
) -> Result<T, Reason> {
    let mut command = Command::new(git);
    for (key, _) in env::vars_os() {
        if key.as_bytes().starts_with(b"GIT_") {
            command.env_remove(key);
        }
    }
    let no_start = |e: std::io::Error| format!("it doesn't start: {e}");
    let (input, mut more) = std::io::pipe().map_err(no_start)?;
    more.write_all(b"/dev/null\n").map_err(no_start)?;
    let mut child = command
        .args(args)
        .current_dir("/")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(input)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(no_start)?;
    let answer = first_line(&mut child, deadline).and_then(|line| look(&child, &line));
    // Until here git waits for another path.
    drop(more);
    finish(child, deadline);
    answer
}

fn first_line(child: &mut Child, deadline: Instant) -> Result<Vec<u8>, Reason> {
    let Some(mut stdout) = child.stdout.take() else {
        return Err("it has no output".into());
    };
    let mut output = Vec::new();
    loop {
        if let Some(end) = output.iter().position(|&b| b == b'\n') {
            output.truncate(end);
            return Ok(output);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let mut ready = [libc::pollfd {
            fd: stdout.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        if left.is_zero() || output.len() > 64 * 1024 {
            return Err("it doesn't answer in time".into());
        }
        if sys::poll(&mut ready, left.as_millis().min(1000) as i32) <= 0 {
            continue;
        }
        let mut chunk = [0; 4096];
        match stdout.read(&mut chunk) {
            Ok(0) => return Err("it doesn't answer".into()),
            Ok(n) => output.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// Reap the process. Past the deadline, its whole group is killed first.
fn finish(mut child: Child, deadline: Instant) {
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(None) => std::thread::sleep(Duration::from_millis(1)),
            _ => return,
        }
    }
    sys::kill(-(child.id() as i32), libc::SIGKILL);
    let _ = child.wait();
}

/// `saqta doctor`: which git Saqta trusts and its version, or why none. The
/// answer holds for the project doctor runs in, so it names that folder. Asks
/// afresh, so it also corrects an answer that a version manager outdated.
pub fn doctor(add: &mut dyn FnMut(&str, &str, String)) {
    if crate::exec::is_supervised() {
        // This PATH can be the agent's.
        add(
            "git",
            "info",
            "run saqta doctor in your own terminal to see which git Saqta trusts".into(),
        );
        return;
    }
    let (Ok(home), Ok(cwd)) = (crate::paths::home(), env::current_dir()) else {
        return;
    };
    let (policy, _) = crate::rules::Policy::load(&cwd);
    let trust = search(&home, &policy.project, true);
    let folder = journal::display(&policy.project);
    let refused = trust
        .refused
        .iter()
        .map(|(p, reason)| format!("{}: {reason}", journal::display(p)))
        .collect::<Vec<_>>()
        .join("; ");
    let Some(binary) = trust.binary.or_else(system) else {
        let reason = if refused.is_empty() {
            "there is none on your PATH".into()
        } else {
            refused
        };
        let effect = "the rules can't tell which files git still has";
        add(
            "git",
            "warn",
            format!("Saqta trusts no git for commands in {folder}, so {effect}: {reason}"),
        );
        return;
    };
    let version =
        version_line(&binary).unwrap_or_else(|reason| format!("version unknown: {reason}"));
    let mut advice = format!("trusts {} ({version})", journal::display(&binary));
    if let Some(entry) = trust.entry.filter(|entry| *entry != binary) {
        advice.push_str(&format!(", which {} runs,", journal::display(&entry)));
    }
    advice.push_str(&format!(" for commands in {folder}"));
    if refused.is_empty() {
        add("git", "ok", advice);
    } else {
        add(
            "git",
            "warn",
            format!("{advice}, but not {refused}. The rules can hold what that git does"),
        );
    }
}
