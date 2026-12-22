//! Policy, circuit-breaker accounting and bounded agent messages.
use crate::{journal, paths, regenerable::Regenerable};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read},
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
};

#[derive(Default, Deserialize)]
#[serde(default)]
struct Settings {
    max_files: Option<usize>,
    max_bytes: Option<u64>,
    max_irreplaceable: Option<usize>,
    max_untracked: Option<usize>,
    precious: Vec<String>,
    precious_exclude: Vec<String>,
    release_without_terminal: bool,
}

const KEYS: [&str; 7] = [
    "max_files",
    "max_bytes",
    "max_irreplaceable",
    "max_untracked",
    "precious",
    "precious_exclude",
    "release_without_terminal",
];

/// The settings in one file. A file that isn't there sets nothing.
fn read(path: &Path) -> io::Result<Settings> {
    match document(path)? {
        Some(toml) => settings(&toml),
        None => Ok(Settings::default()),
    }
}

fn document(path: &Path) -> io::Result<Option<toml_edit::DocumentMut>> {
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other(
            "Saqta configuration must be a regular file",
        ));
    }
    let mut input = String::new();
    file.take(65537).read_to_string(&mut input)?;
    if input.len() > 65536 {
        return Err(io::Error::other("Saqta configuration exceeds 64 KiB"));
    }
    input.parse().map(Some).map_err(io::Error::other)
}

fn settings(toml: &toml_edit::DocumentMut) -> io::Result<Settings> {
    use toml_edit::Item;
    let invalid = |key| io::Error::other(format!("invalid Saqta setting {key}"));
    let number = |key| {
        toml.get(key)
            .map(|v| {
                v.as_integer()
                    .and_then(|n| u64::try_from(n).ok())
                    .ok_or_else(|| invalid(key))
            })
            .transpose()
    };
    let patterns = |key| {
        toml.get(key)
            .map(|v: &Item| {
                v.as_array()
                    .ok_or_else(|| invalid(key))?
                    .iter()
                    .map(|p| p.as_str().map(str::to_owned).ok_or_else(|| invalid(key)))
                    .collect::<io::Result<Vec<_>>>()
            })
            .transpose()
            .map(|p| p.unwrap_or_default())
    };
    Ok(Settings {
        max_files: number("max_files")?.map(|n| n as usize),
        max_bytes: number("max_bytes")?,
        max_irreplaceable: number("max_irreplaceable")?.map(|n| n as usize),
        max_untracked: number("max_untracked")?.map(|n| n as usize),
        precious: patterns("precious")?,
        precious_exclude: patterns("precious_exclude")?,
        release_without_terminal: toml
            .get("release_without_terminal")
            .map(|v| {
                v.as_bool()
                    .ok_or_else(|| invalid("release_without_terminal"))
            })
            .transpose()?
            .unwrap_or(false),
    })
}

pub fn release_without_terminal() -> io::Result<bool> {
    Ok(match paths::user_config() {
        Some(p) => read(&p.join("config.toml"))?.release_without_terminal,
        None => false,
    })
}

/// The project a command in `cwd` works in.
pub fn project(cwd: &Path) -> PathBuf {
    let user_home = paths::user_home().map(|p| fs::canonicalize(&p).unwrap_or(p));
    project_of(cwd, user_home.as_deref())
}

fn project_of(cwd: &Path, user_home: Option<&Path>) -> PathBuf {
    ancestors(cwd, user_home)
        .find(|p| p.join(".git").exists() || p.join(".saqta.toml").is_file())
        .unwrap_or(cwd)
        .to_owned()
}

/// The person's own settings, then the project's, which win.
fn settings_files(project: &Path) -> Vec<PathBuf> {
    paths::user_config()
        .map(|p| p.join("config.toml"))
        .into_iter()
        .chain([project.join(".saqta.toml")])
        .collect()
}

/// Doctor's check: which settings files are in effect for `cwd`, and what in
/// them isn't.
pub fn doctor(cwd: &Path, add: &mut dyn FnMut(&str, &str, String)) {
    let user_home = paths::user_home().map(|p| fs::canonicalize(&p).unwrap_or(p));
    let project = project_of(cwd, user_home.as_deref());
    let mut used = Vec::new();
    let mut ignored = Vec::new();
    let mut problems = Vec::new();
    for path in settings_files(&project) {
        let name = journal::display(&path);
        let toml = match document(&path) {
            Ok(None) => continue,
            Ok(Some(toml)) => settings(&toml).map(|_| toml),
            Err(e) => Err(e),
        };
        let toml = match toml {
            Ok(toml) => toml,
            Err(e) => {
                ignored.push((name, reason(&e)));
                continue;
            }
        };
        let unknown: Vec<_> = toml
            .iter()
            .map(|(key, _)| key)
            .filter(|key| !KEYS.contains(key))
            .map(|key| journal::display(Path::new(key)))
            .collect();
        if !unknown.is_empty() {
            problems.push(format!(
                "{name} has {} Saqta doesn't know: {}",
                if unknown.len() == 1 {
                    "a setting"
                } else {
                    "settings"
                },
                unknown.join(", ")
            ));
        }
        if path.ends_with(".saqta.toml") && toml.contains_key("release_without_terminal") {
            problems.push(format!(
                "release_without_terminal in {name} has no effect: only your own config.toml can set it"
            ));
        }
        used.push(name);
    }
    let still = match used.first() {
        Some(other) => format!("{other} and the defaults still apply"),
        None => "the defaults still apply".into(),
    };
    problems.splice(
        0..0,
        ignored
            .into_iter()
            .map(|(name, reason)| format!("Saqta ignores all of {name}: {reason}; {still}")),
    );
    if !problems.is_empty() {
        add("settings", "warn", problems.join(". "));
    } else if used.is_empty() {
        add(
            "settings",
            "ok",
            "no settings files; the defaults apply".into(),
        );
    } else {
        add("settings", "ok", format!("from {}", used.join(" and ")));
    }
}

/// An error on one line. A TOML error has a picture of the place between its
/// position and its cause.
fn reason(e: &io::Error) -> String {
    let text = e.to_string();
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next().unwrap_or("it can't be read");
    match lines.next_back() {
        Some(last) => format!("{first}: {last}"),
        None => first.to_owned(),
    }
}

#[derive(Clone)]
pub struct Policy {
    pub project: PathBuf,
    pub user_home: Option<PathBuf>,
    regenerable: Regenerable,
    max_files: usize,
    max_bytes: u64,
    max_irreplaceable: usize,
    pub max_untracked: usize,
    precious: Vec<(String, bool)>,
}

impl Policy {
    pub fn load(cwd: &Path) -> (Self, Vec<io::Error>) {
        let user_home = paths::user_home().map(|p| fs::canonicalize(&p).unwrap_or(p));
        let project = project_of(cwd, user_home.as_deref());
        let mut policy = Self {
            project,
            user_home: user_home.clone(),
            regenerable: Regenerable::load(user_home.clone()),
            max_files: 200,
            max_bytes: 1_000_000_000,
            max_irreplaceable: 20,
            max_untracked: 2,
            precious: [
                ".env*",
                "*.pem",
                "*.key",
                "id_*",
                "*.sqlite*",
                "*.db",
                "*.kdbx",
            ]
            .into_iter()
            .map(|s| (s.into(), true))
            .collect(),
        };
        let mut errors = Vec::new();
        for path in settings_files(&policy.project) {
            match read(&path) {
                Ok(s) => policy.apply(s),
                Err(e) => errors.push(e),
            }
        }
        (policy, errors)
    }

    fn apply(&mut self, s: Settings) {
        self.max_files = s.max_files.unwrap_or(self.max_files);
        self.max_bytes = s.max_bytes.unwrap_or(self.max_bytes);
        self.max_irreplaceable = s.max_irreplaceable.unwrap_or(self.max_irreplaceable);
        self.max_untracked = s.max_untracked.unwrap_or(self.max_untracked);
        self.precious
            .extend(s.precious.into_iter().map(|s| (s, true)));
        self.precious
            .extend(s.precious_exclude.into_iter().map(|s| (s, false)));
    }

    pub fn relative<'a>(&self, path: &'a Path) -> &'a Path {
        path.strip_prefix(&self.project)
            .or_else(|_| {
                self.user_home
                    .as_ref()
                    .map_or(Ok(path), |p| path.strip_prefix(p))
            })
            .unwrap_or(path)
    }

    /// The shared definition in src/regenerable.rs, for this project.
    pub fn regenerable(&self, path: &Path) -> bool {
        self.regenerable.contains(path, &self.project)
    }

    pub fn precious(&self, path: &Path) -> bool {
        let Some(name) = path.file_name() else {
            return false;
        };
        self.precious
            .iter()
            .rev()
            .find(|(pattern, _)| {
                let value = if pattern.contains('/') {
                    self.relative(path).as_os_str()
                } else {
                    name
                };
                wildcard(pattern.as_bytes(), value.as_bytes())
            })
            .is_some_and(|(_, precious)| *precious)
    }

    pub fn irreplaceable(&self, path: &Path) -> bool {
        if path.starts_with(&self.project) {
            return false;
        }
        let user = self
            .user_home
            .as_ref()
            .and_then(|p| path.strip_prefix(p).ok());
        if let Some(p) = user
            && p.iter().next().is_some_and(|part| {
                matches!(
                    part.as_bytes(),
                    b"Documents"
                        | b"Desktop"
                        | b"Downloads"
                        | b"Pictures"
                        | b"Music"
                        | b"Videos"
                        | b"Dropbox"
                        | b"OneDrive"
                        | b"Google Drive"
                        | b"GoogleDrive"
                ) || part.as_bytes().starts_with(b"OneDrive - ")
            })
        {
            return true;
        }
        path.strip_prefix("/mnt/c/Users")
            .ok()
            .and_then(|p| p.iter().nth(1))
            .is_some_and(|part| {
                matches!(
                    part.as_bytes(),
                    b"Documents" | b"Desktop" | b"Downloads" | b"Pictures"
                )
            })
    }

    pub fn config_file(&self, path: &Path) -> bool {
        !path.starts_with(&self.project)
            && self
                .user_home
                .as_ref()
                .and_then(|p| path.strip_prefix(p).ok())
                .and_then(|p| p.iter().next())
                .is_some_and(|p| p.as_bytes().starts_with(b"."))
    }
}

pub fn ancestors<'a>(path: &'a Path, home: Option<&Path>) -> impl Iterator<Item = &'a Path> {
    let boundary = home.filter(|p| path.starts_with(p)).map(Path::to_owned);
    path.ancestors()
        .take_while(move |p| boundary.as_ref().is_none_or(|home| p.starts_with(home)))
}

fn wildcard(mut pattern: &[u8], mut value: &[u8]) -> bool {
    let mut retry = None;
    while let Some((&first, tail)) = value.split_first() {
        match pattern.split_first() {
            Some((&b'*', rest)) => {
                pattern = rest;
                retry = Some((rest, value));
            }
            Some((&p, rest)) if p == first || p == b'?' => {
                pattern = rest;
                value = tail;
            }
            _ => match retry {
                Some((rest, [_, next @ ..])) => {
                    pattern = rest;
                    value = next;
                    retry = Some((rest, next));
                }
                _ => return false,
            },
        }
    }
    pattern.iter().all(|&b| b == b'*')
}

/// A limit of the circuit breaker (R1), with its configured value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    Files(usize),
    Bytes(u64),
    Irreplaceable(usize),
}

impl std::fmt::Display for Limit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let files = |n: usize| if n == 1 { "file" } else { "files" };
        match *self {
            Self::Files(n) => write!(f, "{n} {} that git can't bring back", files(n)),
            Self::Bytes(n) => write!(f, "{} that git can't bring back", round_size(n)),
            Self::Irreplaceable(n) => write!(f, "{n} {} in personal folders", files(n)),
        }
    }
}

/// `1 GB`, or exact bytes when no decimal unit divides the value.
fn round_size(bytes: u64) -> String {
    let units = [(1_000_000_000, "GB"), (1_000_000, "MB"), (1000, "KB")];
    match units
        .into_iter()
        .find(|(unit, _)| bytes >= *unit && bytes.is_multiple_of(*unit))
    {
        Some((unit, name)) => format!("{} {name}", bytes / unit),
        None if bytes == 1 => "1 byte".into(),
        None => format!("{bytes} bytes"),
    }
}

#[derive(Default)]
pub struct Breaker {
    // Keep file counts by pathname and avoid counting a shared inode's bytes twice.
    files: BTreeSet<PathBuf>,
    bytes: BTreeMap<(u64, u64), u64>,
    total: u64,
    irreplaceable: usize,
    dirty: usize,
    /// The limit that fired first.
    limit: Option<Limit>,
}

impl Breaker {
    pub fn observe(&mut self, policy: &Policy, path: &Path, state: &journal::State, dirty: bool) {
        if self.files.insert(path.to_owned()) {
            self.irreplaceable += usize::from(policy.irreplaceable(path));
            self.dirty += usize::from(dirty);
        }
        let size = state.size.max(0) as u64;
        let counted = self.bytes.entry((state.dev, state.ino)).or_default();
        self.total = self.total.saturating_add(size.saturating_sub(*counted));
        *counted = (*counted).max(size);
        self.limit = self.limit.or_else(|| self.over(policy, 0, 0, 0));
    }

    pub fn fired(&self) -> bool {
        self.limit.is_some()
    }

    /// The limit that stopped the command.
    pub fn limit(&self) -> Option<Limit> {
        self.limit
    }

    /// The limit that this much more would go past.
    pub fn over(
        &self,
        policy: &Policy,
        files: usize,
        bytes: u64,
        irreplaceable: usize,
    ) -> Option<Limit> {
        if self.files.len().saturating_add(files) > policy.max_files {
            Some(Limit::Files(policy.max_files))
        } else if self.total.saturating_add(bytes) > policy.max_bytes {
            Some(Limit::Bytes(policy.max_bytes))
        } else if self.irreplaceable.saturating_add(irreplaceable) > policy.max_irreplaceable {
            Some(Limit::Irreplaceable(policy.max_irreplaceable))
        } else {
            None
        }
    }

    pub fn counted(&self, path: &Path) -> bool {
        self.files.contains(path)
    }

    pub fn mostly_dirty(&self) -> bool {
        self.dirty > self.files.len() / 2
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialOrd, Ord, PartialEq, Eq)]
pub enum Rule {
    R1,
    R2,
    R3,
    R4,
    R5,
    R6,
}

impl Rule {
    pub fn message(
        self,
        id: u64,
        names: &BTreeSet<PathBuf>,
        project: &Path,
        mixed: bool,
        breaker: &Breaker,
        also: &BTreeSet<String>,
    ) -> String {
        let count = names.len();
        let files = if count == 1 { "file" } else { "files" };
        let title = if mixed {
            format!("Restored {count} {files} that this command discarded:")
        } else {
            match self {
                Self::R1 => {
                    let limit = breaker.limit().map_or_else(
                        || "more than its limits allow".into(),
                        |limit| format!("more than {limit}"),
                    );
                    format!("Stopped this command: it discarded {limit}. Restored {count} {files}:")
                }
                Self::R2 => format!(
                    "Restored {count} {files} with uncommitted edits that this command discarded:"
                ),
                Self::R3 => {
                    format!("Restored {count} untracked user {files} that this command discarded:")
                }
                Self::R4 => {
                    format!("Restored {count} precious {files} that this command discarded:")
                }
                Self::R5 => format!(
                    "Restored {count} repository database {files} that a non-git process discarded:"
                ),
                Self::R6 => format!(
                    "Restored {count} {files} in personal folders that this command discarded:"
                ),
            }
        };
        let mut listed = names
            .iter()
            .take(3)
            .map(|p| message_path(p.strip_prefix(project).unwrap_or(p)))
            .collect::<Vec<_>>()
            .join(", ");
        if count > 3 {
            listed.push_str(&format!(" (+{} more)", count - 3));
        }
        let advice: &str = match self {
            Self::R1 if breaker.mostly_dirty() => "\n  To set changes aside, use: git stash -u",
            Self::R1 => "\n  Review the command and narrow the paths it changes.",
            Self::R2 => {
                ". Git doesn't have these changes.\n  To set changes aside, use: git stash -u"
            }
            Self::R3 => "\n  Move the files aside or ask the user before discarding them.",
            Self::R4 => "\n  Ask the user before replacing or deleting these files.",
            // Git itself lands here when Saqta doesn't trust it (decision 0054).
            // Doctor answers for the folder it runs in, so name the folder.
            Self::R5 => &format!(
                "\n  Use git to change the repository database. If you used git, ask the user to run saqta doctor in {} in a separate terminal.",
                message_path(project)
            ),
            Self::R6 => "\n  Ask the user before changing files in these folders.",
        };
        // R1 stops the command, so only the other rules let it run to the end.
        let ran = match self {
            Self::R1 => &format!(
                "\n  The command stopped partway. Saqta put back only these files; anything else it changed stays changed until the user runs saqta undo {id}."
            ),
            _ => {
                "\n  The command ran to the end. Saqta then put back only these files; the command's other changes stay."
            }
        };
        let also = also_put_back(also, project);
        format!(
            "[saqta {id}] {title}\n  {listed}{advice}{ran}\n{also}  If the user really wants them discarded, they can run saqta release {id} in a separate terminal, not inside this agent session.\n"
        )
    }
}

/// Up to three names relative to the project, then how many more.
pub fn listed(names: &BTreeSet<PathBuf>, project: &Path) -> String {
    let mut listed = names
        .iter()
        .take(3)
        .map(|p| message_path(p.strip_prefix(project).unwrap_or(p)))
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > 3 {
        listed.push_str(&format!(" (+{} more)", names.len() - 3));
    }
    listed
}

/// The hold message's line for other names of a held file that the hold
/// put back (decision 0048).
fn also_put_back(also: &BTreeSet<String>, project: &Path) -> String {
    if also.is_empty() {
        return String::new();
    }
    let mut listed = also
        .iter()
        .take(3)
        .map(|name| {
            let p = Path::new(name);
            message_path(p.strip_prefix(project).unwrap_or(p))
        })
        .collect::<Vec<_>>()
        .join(", ");
    if also.len() > 3 {
        listed.push_str(&format!(" (+{} more)", also.len() - 3));
    }
    format!("  Also put back, as other names of the same files: {listed}\n")
}

fn message_path(path: &Path) -> String {
    let visible: String = path.to_string_lossy().chars()
        .filter(|c| !c.is_control() && !matches!(*c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'))
        .collect();
    let mut chars = visible.chars();
    let mut shortened: String = chars.by_ref().take(77).collect();
    if chars.next().is_some() {
        shortened.push_str("...");
    }
    if !shortened.is_empty()
        && shortened
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
    {
        shortened
    } else {
        format!("'{}'", shortened.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::Limit;

    #[test]
    fn limits_read_as_a_person_would_write_them() {
        for (limit, text) in [
            (Limit::Files(200), "200 files that git can't bring back"),
            (Limit::Files(1), "1 file that git can't bring back"),
            (
                Limit::Bytes(1_000_000_000),
                "1 GB that git can't bring back",
            ),
            (
                Limit::Bytes(1_500_000_000),
                "1500 MB that git can't bring back",
            ),
            (
                Limit::Bytes(1_234_567),
                "1234567 bytes that git can't bring back",
            ),
            (Limit::Bytes(1), "1 byte that git can't bring back"),
            (Limit::Bytes(0), "0 bytes that git can't bring back"),
            (Limit::Irreplaceable(20), "20 files in personal folders"),
        ] {
            assert_eq!(limit.to_string(), text);
        }
    }
}
