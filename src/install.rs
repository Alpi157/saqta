//! `saqta init` and `saqta uninstall`: the refusals and installation receipts
//! that the Claude Code and Codex integrations share.
//!
//! Every settings change is recorded with its exact bytes before and after, and
//! the receipt is saved before any settings file changes. Uninstall restores the
//! original bytes when a file still matches its receipt, and otherwise removes
//! only what it can prove Saqta added. A file that holds none of it is left
//! alone.
use crate::{journal, output::Progress, paths};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, BufReader, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::OpenOptionsExt,
        },
    },
    path::{Path, PathBuf},
    process::Command,
};

/// One integration: its receipt file in SAQTA_HOME, and how it is set up in
/// and removed from the project at a canonical git root.
pub struct Registry {
    pub file: &'static str,
    agent: &'static str,
    init: fn(&Path, &Path, &mut Out) -> Result<()>,
    remove: fn(&Path, &str, &mut Out) -> Result<()>,
}
pub const CODEX: Registry = Registry {
    file: "codex-installs.json",
    agent: "Codex",
    init: crate::codex::init,
    remove: crate::codex::remove,
};
pub const CLAUDE: Registry = Registry {
    file: "claude-installs.json",
    agent: "Claude Code",
    init: crate::claude::install::init,
    remove: crate::claude::install::remove,
};
const ALL: [&Registry; 2] = [&CODEX, &CLAUDE];

#[derive(Serialize, Deserialize)]
pub struct Change {
    pub path: String,
    pub before: Option<Vec<u8>>,
    pub after: Vec<u8>,
}
#[derive(Serialize, Deserialize)]
pub struct Install {
    pub project: String,
    pub changes: Vec<Change>,
    pub command: String,
}

pub type Out = Progress<io::Stdout>;

/// `saqta init`. What refuses every agent comes first, before the store exists.
pub fn init(registry: &Registry, project: Option<&PathBuf>) -> Result<i32> {
    let project = protectable(project)?;
    let home = paths::home()?;
    let _lock = lock(&home)?;
    (registry.init)(&home, &project, &mut Progress::new(io::stdout()))?;
    Ok(0)
}

/// `saqta uninstall` for one project: `registry`, or all that are recorded.
pub fn uninstall_project(registry: Option<&Registry>, project: Option<&PathBuf>) -> Result<i32> {
    let key = recorded_key(project)?;
    let home = paths::home()?;
    let _lock = lock(&home)?;
    let mut out = Progress::new(io::stdout());
    if let Some(registry) = registry {
        (registry.remove)(&home, &key, &mut out)?;
        return Ok(0);
    }
    let mut recorded = recorded(&home)?;
    recorded.retain(|(_, project)| *project == key);
    // A moved or copied project. When that can't be told, removing says why.
    if crate::claude::install::holds_unrecorded(&home, &key).unwrap_or(true) {
        recorded.push((&CLAUDE, key.clone()));
    }
    if recorded.is_empty() {
        nothing_installed(&key, &mut out);
    }
    remove_each(&home, &recorded, &mut out)
}

/// `saqta uninstall --all`. It works from the receipts, so a project that is
/// no longer a git repository is no obstacle. One without a receipt can't be
/// found, and may still name the shared script.
pub fn uninstall_all() -> Result<i32> {
    let home = paths::home()?;
    let _lock = lock(&home)?;
    let mut out = Progress::new(io::stdout());
    let recorded = recorded(&home)?;
    if recorded.is_empty() {
        out.line(format_args!("No project has a Saqta installation"));
    }
    let script = crate::claude::install::script_path(&home);
    let had_script = !missing(&script);
    let result = remove_each(&home, &recorded, &mut out);
    if had_script && missing(&script) {
        out.line(format_args!(
            "If you moved or copied a project after setting it up, run saqta uninstall inside it too."
        ));
    }
    result
}

/// The key of the project that uninstall means: its git root, as init recorded
/// it. A folder that is gone, or no longer in a repository, has none, so there
/// PROJECT itself must be a recorded project.
fn recorded_key(project: Option<&PathBuf>) -> Result<String> {
    let error = match root(project) {
        Ok(root) => return Ok(journal::display(&root)),
        Err(e) => e,
    };
    let names = match project {
        Some(p) if missing(p) => names_of_missing(p)?,
        _ if error.is::<NotARepository>() => vec![folder(project)?],
        _ => return Err(error),
    };
    let names: Vec<_> = names.iter().map(|p| journal::display(p)).collect();
    let recorded = recorded(&paths::home_location()?)?;
    let mut keys = recorded.into_iter().map(|(_, key)| key);
    keys.find(|key| names.contains(key)).ok_or(error)
}

/// What a path that doesn't exist may have been recorded as: its own text, and
/// its place in the folder that held it.
fn names_of_missing(p: &Path) -> io::Result<Vec<PathBuf>> {
    // components() drops a slash at the end.
    let mut names = vec![std::path::absolute(p)?.components().collect::<PathBuf>()];
    if let (Some(parent), Some(name)) = (names[0].parent(), names[0].file_name())
        && let Ok(parent) = fs::canonicalize(parent)
    {
        names.push(parent.join(name));
    }
    Ok(names)
}

fn recorded(home: &Path) -> Result<Vec<(&'static Registry, String)>> {
    let mut found = Vec::new();
    for registry in ALL {
        let rows = read(home, registry)?;
        found.extend(rows.into_iter().map(|row| (registry, row.project)));
    }
    Ok(found)
}

/// Remove each installation, and go on past one that must be refused.
fn remove_each(home: &Path, recorded: &[(&Registry, String)], out: &mut Out) -> Result<i32> {
    let mut refused = 0;
    for (registry, key) in recorded {
        if let Err(e) = (registry.remove)(home, key, out) {
            refused += 1;
            out.line(format_args!("Refused {key} ({}): {e:#}", registry.agent));
        }
    }
    if refused > 0 {
        bail!(
            "{refused} of {} installations refused; their settings are unchanged",
            recorded.len()
        );
    }
    Ok(0)
}

pub fn read(home: &Path, registry: &Registry) -> Result<Vec<Install>> {
    Ok(journal::read_json_optional(&home.join(registry.file))?.unwrap_or_default())
}

/// Serialize installs and uninstalls of every integration. Hold the file.
pub fn lock(home: &Path) -> Result<File> {
    let lock = journal::private_file(&home.join("install.lock"))?;
    crate::sys::flock_exclusive(lock.as_raw_fd(), false)?;
    Ok(lock)
}

/// Every project registered by any integration. Fails when a registry exists
/// but cannot be read, so callers can fail closed.
pub fn registered_projects(home: &Path) -> io::Result<Vec<PathBuf>> {
    let mut projects = Vec::new();
    for registry in ALL {
        projects.extend(projects_of(home, registry)?);
    }
    Ok(projects)
}

/// The projects one integration is set up in. Fails like `registered_projects`.
pub fn projects_of(home: &Path, registry: &Registry) -> io::Result<Vec<PathBuf>> {
    projects_in(&home.join(registry.file))
}

fn projects_in(file: &Path) -> io::Result<Vec<PathBuf>> {
    #[derive(Deserialize)]
    struct Project {
        project: String,
    }
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(file)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("install registry must be a regular file"));
    }
    let rows: Vec<Project> =
        serde_json::from_reader(BufReader::new(file)).map_err(io::Error::other)?;
    rows.into_iter()
        .map(|row| journal::path(&row.project))
        .collect()
}

/// Save one registry and rewrite the plain `projects` list from all of them.
pub fn save(home: &Path, registry: &Registry, rows: &[Install]) -> Result<()> {
    journal::json_write(&home.join(registry.file), &rows)?;
    let mut list = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for project in registered_projects(home)? {
        if seen.insert(project.clone()) {
            list.extend_from_slice(project.as_os_str().as_bytes());
            list.push(b'\n');
        }
    }
    let temporary = home.join(format!("projects.tmp-{}", std::process::id()));
    let mut file = journal::private_file(&temporary)?;
    file.set_len(0)?;
    file.write_all(&list)?;
    fs::rename(temporary, home.join("projects"))?;
    Ok(())
}

pub fn git(project: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let o = Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(project)
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .context("can't run git")?;
    if !o.status.success() {
        let error = String::from_utf8_lossy(&o.stderr);
        if error.contains("not a git repository") {
            return Err(NotARepository(journal::display(project)).into());
        }
        let first = error.lines().next().unwrap_or("it gave no reason");
        bail!(
            "git can't read {}: {}",
            journal::display(project),
            first.trim_start_matches("fatal: ")
        );
    }
    Ok(o.stdout.strip_suffix(b"\n").unwrap_or(&o.stdout).to_vec())
}

#[derive(Debug)]
struct NotARepository(String);
impl std::fmt::Display for NotARepository {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} isn't in a git repository", self.0)
    }
}
impl std::error::Error for NotARepository {}

/// PROJECT as a canonical path, or the current directory.
fn folder(project: Option<&PathBuf>) -> Result<PathBuf> {
    match project {
        Some(p) => fs::canonicalize(p).with_context(|| journal::display(p)),
        None => Ok(std::env::current_dir()?),
    }
}

/// The canonical git root of PROJECT, or of the current directory.
pub fn root(project: Option<&PathBuf>) -> Result<PathBuf> {
    toplevel(&folder(project)?)
}
fn toplevel(folder: &Path) -> Result<PathBuf> {
    let p = PathBuf::from(std::ffi::OsString::from_vec(git(
        folder,
        &["rev-parse", "--show-toplevel"],
    )?));
    Ok(fs::canonicalize(p)?)
}

/// The git root that init may set up. The filesystem comes first: on /mnt/c,
/// git's own refusal would hide the real reason.
fn protectable(project: Option<&PathBuf>) -> Result<PathBuf> {
    let folder = folder(project)?;
    refuse_other_filesystem(&folder)?;
    let root = toplevel(&folder).map_err(|e| {
        if e.is::<NotARepository>() {
            anyhow::anyhow!("{e}. Run git init there first, then saqta init again.")
        } else {
            e
        }
    })?;
    refuse_other_filesystem(&root)?;
    refuse_saqta_repository(&root)?;
    Ok(root)
}

fn refuse_other_filesystem(project: &Path) -> Result<()> {
    if !paths::beside_store(project)? {
        bail!(
            "{} is on another filesystem than Saqta's store, {}. {}",
            journal::display(project),
            journal::display(&paths::home_location()?),
            paths::OTHER_FILESYSTEM
        );
    }
    Ok(())
}

pub fn refuse_saqta_repository(project: &Path) -> Result<()> {
    if let Ok(cargo) = fs::read_to_string(project.join("Cargo.toml")) {
        let doc = cargo.parse::<toml_edit::DocumentMut>()?;
        if doc
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(toml_edit::Item::as_str)
            == Some("saqta")
        {
            bail!(
                "cannot init the Saqta repository: its test suite runs its own supervisors, and the kernel allows one per process chain"
            );
        }
    }
    Ok(())
}

pub fn refuse_symlinks(paths: &[&Path], what: &str) -> Result<()> {
    for p in paths {
        if fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) {
            bail!(
                "refusing symlinked {what} settings: {}",
                journal::display(p)
            );
        }
    }
    Ok(())
}

pub fn read_or_empty(p: &Path) -> Result<Vec<u8>> {
    match fs::read(p) {
        Ok(b) => Ok(b),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

/// Plan writing `after` to `path`: keep the first backup of an existing file and
/// add a receipt row. Nothing changes when the bytes are already equal.
pub fn record(
    path: PathBuf,
    after: Vec<u8>,
    changes: &mut Vec<Change>,
    out: &mut Out,
) -> Result<()> {
    let before = match fs::read(&path) {
        Ok(b) => Some(b),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    if before.as_ref() == Some(&after) {
        return Ok(());
    }
    if let Some(ref b) = before {
        let backup = path.with_file_name(format!(
            "{}.saqta-backup",
            path.file_name().context("filename")?.to_string_lossy()
        ));
        // Preserve the first backup across repeated installs.
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&backup)
        {
            Ok(mut f) => {
                f.write_all(b)?;
                out.line(format_args!("Backed up {}", journal::display(&backup)));
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    changes.push(Change {
        path: journal::display(&path),
        before,
        after,
    });
    Ok(())
}

fn exclude_file(project: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(std::ffi::OsString::from_vec(git(
        project,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "info/exclude",
        ],
    )?)))
}

/// A receipt row for Saqta's `line` in info/exclude, for a project whose
/// settings hold Saqta's entries without one. None when the line isn't there,
/// or belongs to another project: git worktrees share this file.
pub fn adopt_line(project: &Path, line: &str, rows: &[Install]) -> Result<Option<Change>> {
    let file = match exclude_file(project) {
        Err(e) if e.is::<NotARepository>() => return Ok(None),
        file => file?,
    };
    let path = journal::display(&file);
    let owned = rows.iter().any(|r| {
        r.changes.iter().any(|c| c.path == path)
            && journal::path(&r.project).is_ok_and(|p| !missing(&p))
    });
    if owned {
        return Ok(None);
    }
    let mut change = Change {
        path,
        before: None,
        after: format!("{line}\n").into_bytes(),
    };
    let current = read_or_empty(&file)?;
    let Part::Restore(before) = remove_lines(&change, &current)? else {
        return Ok(None);
    };
    change.before = (!before.is_empty()).then_some(before);
    change.after = current;
    Ok(Some(change))
}

/// Plan adding untracked `names` to the repository's info/exclude file.
pub fn exclude(
    project: &Path,
    names: &[&str],
    changes: &mut Vec<Change>,
    out: &mut Out,
) -> Result<()> {
    let exclude = exclude_file(project)?;
    let mut bytes = read_or_empty(&exclude)?;
    for name in names {
        if !git(project, &["ls-files", "--", name])?.is_empty() {
            out.line(format_args!("Warning: {name} is tracked; not excluded"));
            continue;
        }
        if !bytes
            .split(|b| *b == b'\n')
            .any(|line| line == name.as_bytes())
        {
            if !bytes.is_empty() && !bytes.ends_with(b"\n") {
                bytes.push(b'\n');
            }
            bytes.extend_from_slice(name.as_bytes());
            bytes.push(b'\n');
        } else {
            out.line(format_args!(
                "{} already has the line {name}; uninstall will leave it there",
                journal::display(&exclude)
            ));
        }
    }
    record(exclude, bytes, changes, out)
}

/// Persist ownership before changing settings, so a partial failure remains
/// reviewable and uninstallable. Then write every planned file.
pub fn commit(
    home: &Path,
    registry: &Registry,
    rows: &mut Vec<Install>,
    install: Install,
    out: &mut Out,
) -> Result<()> {
    rows.push(install);
    save(home, registry, rows)?;
    if let Some(row) = rows.last() {
        for c in &row.changes {
            fs::write(journal::path(&c.path)?, &c.after)?;
            out.line(format_args!("Updated {}", c.path));
        }
    }
    Ok(())
}

/// What uninstalling one project will do. Nothing has changed yet.
pub struct Removal {
    index: usize,
    /// None when the project's folder is gone: only the receipt is left.
    files: Option<Vec<(PathBuf, Part)>>,
}
/// What becomes of one settings file.
pub enum Part {
    /// Write these bytes: the file without Saqta's part.
    Restore(Vec<u8>),
    Delete,
    /// The file is there and holds nothing of Saqta's. It isn't written.
    Clean,
    /// The person deleted the file, and Saqta's part with it.
    Gone,
}

fn read_recorded(p: &Path) -> Result<Vec<u8>> {
    fs::read(p).map_err(|e| unreadable(p, &e))
}
pub fn unreadable(p: &Path, e: &io::Error) -> anyhow::Error {
    anyhow::anyhow!(
        "can't read {}: {e}. Make it a readable file, then run this command again.",
        journal::display(p)
    )
}
pub fn missing(p: &Path) -> bool {
    fs::symlink_metadata(p).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

/// Plan undoing one project's recorded changes. `owned` takes Saqta's part out
/// of a file that changed after install, or fails when it can't tell what is
/// Saqta's. So every file is checked before any changes. None when the project
/// has no installation.
pub fn plan_removal(
    rows: &[Install],
    key: &str,
    owned: impl Fn(&Change, &[u8], &str) -> Result<Part>,
) -> Result<Option<Removal>> {
    let Some(index) = rows.iter().position(|r| r.project == key) else {
        return Ok(None);
    };
    let row = &rows[index];
    if missing(&journal::path(&row.project)?) {
        return Ok(Some(Removal { index, files: None }));
    }
    let mut files = Vec::new();
    for c in &row.changes {
        let p = journal::path(&c.path)?;
        if missing(&p) {
            files.push((p, Part::Gone));
            continue;
        }
        let current = read_recorded(&p)?;
        let part = if current == c.after {
            c.before.clone().map_or(Part::Delete, Part::Restore)
        } else {
            owned(c, &current, &row.command)?
        };
        files.push((p, part));
    }
    Ok(Some(Removal {
        index,
        files: Some(files),
    }))
}

/// Carry out a planned removal and drop its receipt.
pub fn remove(
    home: &Path,
    registry: &Registry,
    rows: &mut Vec<Install>,
    plan: Removal,
    out: &mut Out,
) -> Result<()> {
    for (p, part) in plan.files.iter().flatten() {
        match part {
            Part::Restore(bytes) => overwrite(p, bytes)?,
            Part::Delete => fs::remove_file(p)?,
            Part::Clean => {
                out.line(format_args!(
                    "{} holds nothing of Saqta's, so it stays as it is",
                    journal::display(p)
                ));
                continue;
            }
            Part::Gone => {
                out.line(format_args!(
                    "{} no longer exists, and Saqta's part went with it",
                    journal::display(p)
                ));
                continue;
            }
        }
        out.line(format_args!(
            "Removed Saqta changes from {}",
            journal::display(p)
        ));
    }
    let row = rows.remove(plan.index);
    save(home, registry, rows)?;
    let (project, agent) = (row.project, registry.agent);
    if plan.files.is_some() {
        out.line(format_args!("Removed project {project} ({agent})"));
    } else {
        out.line(format_args!(
            "Forgot project {project} ({agent}): its folder no longer exists"
        ));
    }
    Ok(())
}

/// Never makes the file: one the person deleted stays deleted.
fn overwrite(p: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(p)
        .with_context(|| format!("write {}", journal::display(p)))?;
    Ok(file.write_all(bytes)?)
}

/// Say that a project has nothing to remove.
pub fn nothing_installed(key: &str, out: &mut Out) {
    out.line(format_args!("No Saqta installation in {key}"));
}

/// Undo the exact changed span when surrounding bytes have been edited. Returns
/// None when the added span is empty or does not occur exactly once.
pub fn remove_span(c: &Change, current: &[u8]) -> Option<Vec<u8>> {
    let old = c.before.as_deref().unwrap_or_default();
    let prefix = old.iter().zip(&c.after).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(c.after[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let added = &c.after[prefix..c.after.len() - suffix];
    if added.is_empty() {
        return None;
    }
    let mut matches = current
        .windows(added.len())
        .enumerate()
        .filter(|(_, b)| *b == added)
        .map(|(i, _)| i);
    let i = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let mut out = current[..i].to_vec();
    out.extend_from_slice(&old[prefix..old.len() - suffix]);
    out.extend_from_slice(&current[i + added.len()..]);
    Some(out)
}

/// Take the lines init added out of info/exclude. A line that is there more
/// than once is refused: the person may have written the other.
pub fn remove_lines(c: &Change, current: &[u8]) -> Result<Part> {
    let before = c.before.as_deref().unwrap_or_default();
    let mut left = current.to_vec();
    for line in lines(&c.after) {
        if lines(before).any(|l| l == line) {
            continue;
        }
        match lines(&left).filter(|l| *l == line).count() {
            0 => {}
            1 => left = without_line(&left, line),
            _ => bail!(
                "{} holds the line {} more than once, and only one is Saqta's. Delete that line there by hand, then run this command again.",
                c.path,
                String::from_utf8_lossy(line)
            ),
        }
    }
    Ok(if left == current {
        Part::Clean
    } else {
        Part::Restore(left)
    })
}
fn lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split_inclusive(|b| *b == b'\n')
        .map(|l| l.strip_suffix(b"\n").unwrap_or(l))
}
fn without_line(bytes: &[u8], line: &[u8]) -> Vec<u8> {
    bytes
        .split_inclusive(|b| *b == b'\n')
        .filter(|l| l.strip_suffix(b"\n").unwrap_or(l) != line)
        .flatten()
        .copied()
        .collect()
}

/// A refusal that a person settles: `problem` names the file and what is wrong.
pub fn fix_by_hand(problem: impl std::fmt::Display) -> anyhow::Error {
    anyhow::anyhow!("{problem}. Fix that file by hand, then run this command again.")
}
