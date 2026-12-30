//! Policy, circuit-breaker accounting and bounded agent messages.
use crate::{
    classify::{Left, Skip, Skipped, Why},
    database, journal, paths,
    regenerable::{Rebuilt, Regenerable},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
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

/// The nearest folder with a `.git`.
fn repository<'a>(cwd: &'a Path, user_home: Option<&Path>) -> Option<&'a Path> {
    ancestors(cwd, user_home).find(|p| p.join(".git").exists())
}

/// A settings file never decides this: the project is what it would be
/// without any `.saqta.toml` (decision 0060).
fn project_of(cwd: &Path, user_home: Option<&Path>) -> PathBuf {
    repository(cwd, user_home).unwrap_or(cwd).to_owned()
}

/// The person's own settings file.
fn own_file() -> Option<PathBuf> {
    paths::user_config().map(|p| p.join("config.toml"))
}

/// The folders whose `.saqta.toml` applies to a command in `cwd`: from the
/// repository's root down to `cwd`. Outside a repository, from the home folder
/// or, when `cwd` isn't in it, from `/`.
fn settings_folders(cwd: &Path, user_home: Option<&Path>) -> Vec<PathBuf> {
    let root = repository(cwd, user_home);
    let mut folders: Vec<_> = ancestors(cwd, user_home)
        .take_while(|p| root.is_none_or(|root| p.starts_with(root)))
        .map(Path::to_owned)
        .collect();
    folders.reverse();
    folders
}

/// Doctor's check: which settings files are in effect for `cwd`, and what in
/// them isn't.
pub fn doctor(cwd: &Path, add: &mut dyn FnMut(&str, &str, String)) {
    let mut own = Policy::defaults(cwd);
    let folders = settings_folders(cwd, own.user_home.as_deref());
    let project_files = folders.into_iter().map(|p| (p.join(".saqta.toml"), true));
    let files = own_file().into_iter().map(|p| (p, false));
    let mut used = Vec::new();
    let mut ignored = Vec::new();
    let mut problems = Vec::new();
    for (path, in_project) in files.chain(project_files) {
        let name = journal::display(&path);
        let read = match document(&path) {
            Ok(None) => continue,
            Ok(Some(toml)) => settings(&toml).map(|s| (toml, s)),
            Err(e) => Err(e),
        };
        let (toml, settings) = match read {
            Ok(read) => read,
            Err(e) => {
                ignored.push((name, reason(&e)));
                continue;
            }
        };
        problems.extend(unknown_keys(&toml, &name));
        if in_project {
            problems.extend(own.without_effect(&toml, &settings, &name));
        } else {
            own.apply(settings);
        }
        used.push(name);
    }
    let still: Vec<_> = used.iter().map(String::as_str).collect();
    let still = list(&[&still[..], &["the defaults"]].concat());
    problems.splice(
        0..0,
        ignored.into_iter().map(|(name, reason)| {
            format!("Saqta ignores all of {name}: {reason}; {still} still apply")
        }),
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
        let used: Vec<_> = used.iter().map(String::as_str).collect();
        add("settings", "ok", format!("from {}", list(&used)));
    }
}

/// `a`, `a and b` or `a, b and c`.
fn list(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [only] => (*only).to_owned(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

fn unknown_keys(toml: &toml_edit::DocumentMut, name: &str) -> Option<String> {
    let unknown: Vec<_> = toml
        .iter()
        .map(|(key, _)| key)
        .filter(|key| !KEYS.contains(key))
        .map(|key| journal::display(Path::new(key)))
        .collect();
    let settings = match unknown.len() {
        0 => return None,
        1 => "a setting",
        _ => "settings",
    };
    Some(format!(
        "{name} has {settings} Saqta doesn't know: {}",
        unknown.join(", ")
    ))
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

/// A pattern for precious files, or for files that aren't.
#[derive(Clone)]
struct Pattern {
    text: String,
    precious: bool,
    /// The folder of the `.saqta.toml` it comes from.
    folder: Option<PathBuf>,
}

impl Pattern {
    fn all(
        texts: Vec<String>,
        precious: bool,
        folder: Option<&Path>,
    ) -> impl Iterator<Item = Self> {
        texts.into_iter().map(move |text| Self {
            text,
            precious,
            folder: folder.map(Path::to_owned),
        })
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
    precious: Vec<Pattern>,
}

impl Policy {
    /// The defaults, before any settings file.
    fn defaults(cwd: &Path) -> Self {
        let user_home = paths::user_home().map(|p| fs::canonicalize(&p).unwrap_or(p));
        let precious = [
            ".env*",
            "*.pem",
            "*.key",
            "id_*",
            "*.sqlite*",
            "*.db",
            "*.kdbx",
        ];
        Self {
            project: project_of(cwd, user_home.as_deref()),
            regenerable: Regenerable::load(user_home.clone()),
            user_home,
            max_files: 200,
            max_bytes: 1_000_000_000,
            max_irreplaceable: 20,
            max_untracked: 2,
            precious: Pattern::all(precious.map(str::to_owned).to_vec(), true, None).collect(),
        }
    }

    /// The person's own settings, then every `.saqta.toml` that applies in
    /// `cwd`. A file that can't be used is one of the errors, and the others
    /// still apply.
    pub fn load(cwd: &Path) -> (Self, Vec<io::Error>) {
        let mut policy = Self::defaults(cwd);
        let mut errors = Vec::new();
        match own_file().map(|p| read(&p)).transpose() {
            Ok(own) => policy.apply(own.unwrap_or_default()),
            Err(e) => errors.push(e),
        }
        for folder in settings_folders(cwd, policy.user_home.as_deref()) {
            match read(&folder.join(".saqta.toml")) {
                Ok(s) => policy.tighten(s, &folder),
                Err(e) => errors.push(e),
            }
        }
        (policy, errors)
    }

    /// The person's own file can make the rules looser or stricter.
    fn apply(&mut self, s: Settings) {
        self.max_files = s.max_files.unwrap_or(self.max_files);
        self.max_bytes = s.max_bytes.unwrap_or(self.max_bytes);
        self.max_irreplaceable = s.max_irreplaceable.unwrap_or(self.max_irreplaceable);
        self.max_untracked = s.max_untracked.unwrap_or(self.max_untracked);
        self.precious.extend(Pattern::all(s.precious, true, None));
        self.precious
            .extend(Pattern::all(s.precious_exclude, false, None));
    }

    /// An agent or a cloned repository can write a project's file, so it can
    /// only make the rules stricter (decision 0060). `without_effect` names
    /// what this skips.
    fn tighten(&mut self, s: Settings, folder: &Path) {
        let lower = |own: usize, set: Option<usize>| set.map_or(own, |n| n.min(own));
        self.max_files = lower(self.max_files, s.max_files);
        self.max_bytes = s
            .max_bytes
            .map_or(self.max_bytes, |n| n.min(self.max_bytes));
        self.max_irreplaceable = lower(self.max_irreplaceable, s.max_irreplaceable);
        self.max_untracked = lower(self.max_untracked, s.max_untracked);
        self.precious
            .extend(Pattern::all(s.precious, true, Some(folder)));
    }

    /// What `tighten` skips in the project's file `name`, as doctor says it.
    /// `self` has only the person's own settings.
    fn without_effect(
        &self,
        toml: &toml_edit::DocumentMut,
        s: &Settings,
        name: &str,
    ) -> Vec<String> {
        let count = |n: usize| n as u64;
        let mut skipped: Vec<_> = [
            ("max_files", s.max_files.map(count), count(self.max_files)),
            ("max_bytes", s.max_bytes, self.max_bytes),
            (
                "max_irreplaceable",
                s.max_irreplaceable.map(count),
                count(self.max_irreplaceable),
            ),
            (
                "max_untracked",
                s.max_untracked.map(count),
                count(self.max_untracked),
            ),
        ]
        .into_iter()
        .filter(|(_, set, own)| set.is_some_and(|n| n > *own))
        .map(|(key, _, own)| {
            format!(
                "{key} in {name} has no effect: a project's file can only lower a limit, and this one is already {own}; to raise it, set it in your own config.toml"
            )
        })
        .collect();
        if !s.precious_exclude.is_empty() {
            skipped.push(format!(
                "precious_exclude in {name} has no effect: a project's file can only add precious files; set it in your own config.toml"
            ));
        }
        if toml.contains_key("release_without_terminal") {
            skipped.push(format!(
                "release_without_terminal in {name} has no effect: only your own config.toml can set it"
            ));
        }
        skipped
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

    /// The shared definition in src/regenerable.rs, for this project, going
    /// by the path alone.
    pub fn regenerable(&self, path: &Path) -> bool {
        self.regenerable.contains(path, &self.project)
    }

    pub fn rebuilt(&self, path: &Path) -> Rebuilt {
        self.regenerable.rebuilt(path, &self.project)
    }

    /// The same, where `marked` says which folders are marked as a cache.
    pub fn rebuilt_where(&self, path: &Path, marked: impl Fn(&Path) -> bool) -> Rebuilt {
        self.regenerable.rebuilt_where(path, &self.project, marked)
    }

    /// The last pattern that matches decides. A pattern that matches a
    /// database also covers the files SQLite keeps beside it (decision 0065).
    pub fn precious(&self, path: &Path) -> bool {
        let database = database::base(path).map(|(base, _)| base);
        let files = [Some(path), database.as_deref()];
        self.precious
            .iter()
            .rev()
            .find(|pattern| {
                files.iter().flatten().any(|file| {
                    file.file_name()
                        .is_some_and(|name| self.matches(pattern, file, name))
                })
            })
            .is_some_and(|pattern| pattern.precious)
    }

    fn matches(&self, pattern: &Pattern, path: &Path, name: &OsStr) -> bool {
        let fits = |value: &OsStr| wildcard(pattern.text.as_bytes(), value.as_bytes());
        if !pattern.text.contains('/') {
            return fits(name);
        }
        let folder = pattern.folder.as_ref();
        let below = folder.and_then(|p| path.strip_prefix(p).ok());
        below.is_some_and(|p| fits(p.as_os_str()))
            || (folder.is_none() || !path.starts_with(&self.project))
                && fits(self.relative(path).as_os_str())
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

/// What a hold's message says beyond the files that a rule named.
#[derive(Default)]
pub struct Beyond {
    /// Other names of held files that the hold put back too (decision 0048).
    pub also: BTreeSet<String>,
    /// Those of them that went back because the hold took a copy away.
    pub copied: BTreeSet<String>,
    /// The other files of held databases. The hold returned them to their
    /// state before the command: put back, or removed when the command made
    /// them (decision 0065).
    pub rest: BTreeSet<String>,
    /// What else the hold reversed to put its files back (decision 0069).
    pub undid: BTreeSet<PathBuf>,
    /// What stays as the command left it, in sentences that start with a
    /// space. See `left_as_it_is`.
    pub left: String,
}

impl Rule {
    pub fn message(
        self,
        id: u64,
        names: &BTreeSet<PathBuf>,
        project: &Path,
        mixed: bool,
        breaker: &Breaker,
        beyond: &Beyond,
    ) -> String {
        let count = names.len();
        let undid = listed(&beyond.undid, project);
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
                    let restored = if count == 0 {
                        "Saqta found nothing to put back.".into()
                    } else {
                        format!("Restored {count} {files}:")
                    };
                    format!("Stopped this command: it discarded {limit}. {restored}")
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
        if count > 0 {
            listed.insert_str(0, "\n  ");
            if !beyond.rest.is_empty() {
                listed.push_str("; to keep each database whole, also put back or removed: ");
                listed.push_str(&listed_names(&beyond.rest, project));
            }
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
        let only = if beyond.also.is_empty() { "only " } else { "" };
        // R1 stops the command, so only the other rules let it run to the end.
        let ran: &str = match self {
            Self::R1 if count == 0 => &format!(
                "\n  The command stopped partway. Anything it changed stays changed until the user runs saqta undo {id}."
            ),
            Self::R1 if !undid.is_empty() => &format!(
                "\n  The command stopped partway. Saqta put back these files. To do that, it also undid the command's changes to: {undid}. Anything else it changed stays changed until the user runs saqta undo {id}."
            ),
            Self::R1 => &format!(
                "\n  The command stopped partway. Saqta put back {only}these files; anything else it changed stays changed until the user runs saqta undo {id}."
            ),
            _ if !undid.is_empty() => &format!(
                "\n  The command ran to the end. Saqta then put back these files. To do that, it also undid the command's changes to: {undid}. The command's other changes stay."
            ),
            _ => &format!(
                "\n  The command ran to the end. Saqta then put back {only}these files; the command's other changes stay."
            ),
        };
        // No line of its own: the message stays at five lines.
        let also = also_put_back(beyond, project);
        let left = &beyond.left;
        format!(
            "[saqta {id}] {title}{listed}{advice}{ran}{also}{left}\n  If the user really wants them discarded, they can run saqta release {id} in a separate terminal, not inside this agent session.\n"
        )
    }
}

/// The databases that a rule named and that stay as the command left them
/// (decision 0065), in sentences that each start with a space. Empty when
/// there are none.
pub fn left_as_it_is(id: u64, left: &[Left], project: &Path) -> String {
    let mut text = left_open(id, left, project);
    let incomplete: BTreeSet<PathBuf> = left
        .iter()
        .filter(|l| matches!(l.why, Why::Incomplete(_)))
        .map(|l| l.base.clone())
        .collect();
    if !incomplete.is_empty() {
        text.push_str(&format!(
            " Not put back: {}. Saqta can't put back every file of this database, so it left all of them as the command left them (see saqta show {id}).",
            listed(&incomplete, project)
        ));
    }
    text
}

/// The sentences of `left_as_it_is` for the databases that another program
/// has open.
pub fn left_open(id: u64, left: &[Left], project: &Path) -> String {
    let open: BTreeSet<PathBuf> = left
        .iter()
        .filter(|l| matches!(l.why, Why::Open))
        .map(|l| l.base.clone())
        .collect();
    if open.is_empty() {
        return String::new();
    }
    format!(
        " Not put back: {}. Another program has this database open. Once it is closed, the user can run saqta undo {id} to bring the old version back.",
        listed(&open, project)
    )
}

/// The paths that a hold left as they are, because it could not put them
/// back safely (decision 0066), in a sentence that starts with a space.
/// Empty when there are none. The files that a rule named are listed, and
/// the paths that have the reason themselves.
pub fn left_out(id: u64, skipped: &BTreeMap<PathBuf, Skipped>, project: &Path) -> String {
    if skipped.is_empty() {
        return String::new();
    }
    let names: BTreeSet<PathBuf> = skipped
        .iter()
        .filter(|(_, path)| path.named || !path.tied)
        .map(|(name, _)| name.clone())
        .collect();
    let reasons: BTreeSet<Skip> = skipped
        .values()
        .filter(|path| !path.tied)
        .map(|path| path.why)
        .collect();
    let why = match reasons.first() {
        Some(why) if reasons.len() == 1 => why.words(),
        _ => "not as the command left them",
    };
    let tied = if names.iter().any(|name| skipped[name].tied) {
        ", or tied to such a path"
    } else {
        ""
    };
    let advice = if reasons.iter().any(|why| why.nothing_to_put_back()) {
        format!("The user can run saqta undo {id} --force for the rest: it keeps every version.")
    } else {
        format!(
            "The user can run saqta undo {id} --force: it puts the old versions back too and keeps every newer one."
        )
    };
    format!(
        " Not put back: {}: {why}{tied}. {advice} Details: saqta show {id}.",
        listed(&names, project)
    )
}

/// The same for `saqta show`: every path with its reason.
pub fn left_out_details(id: u64, skipped: &BTreeMap<PathBuf, Skipped>) -> String {
    let paths: Vec<String> = skipped
        .iter()
        .map(|(name, path)| {
            let tied = if path.tied {
                "tied to a path where "
            } else {
                ""
            };
            format!(
                "{} ({tied}{})",
                crate::journal::display(name),
                path.why.words()
            )
        })
        .collect();
    let advice = if skipped.values().any(|path| path.why.nothing_to_put_back()) {
        "to undo the command's other changes; it keeps every version, and it leaves alone a path whose kept version is no use"
    } else {
        "to put the old versions back too; it keeps every newer version"
    };
    format!(
        "the automatic restore left {} path(s) as they are: {}. Run saqta undo {id} --force in your own terminal {advice}.",
        paths.len(),
        paths.join(", ")
    )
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

/// What the hold put back beyond the files that a rule named (decision 0048),
/// in sentences that each start with a space.
fn also_put_back(beyond: &Beyond, project: &Path) -> String {
    let others = beyond.also.difference(&beyond.copied).cloned().collect();
    let mut text = String::new();
    for (why, names) in [
        ("as other names of the same files", &others),
        ("because the restore took their copies away", &beyond.copied),
    ] {
        if !names.is_empty() {
            let listed = listed_names(names, project);
            text.push_str(&format!(" Also put back, {why}: {listed}."));
        }
    }
    text
}

/// Up to three recorded names relative to the project, then how many more.
fn listed_names(names: &BTreeSet<String>, project: &Path) -> String {
    let mut listed = names
        .iter()
        .take(3)
        .map(|name| {
            let p = Path::new(name);
            message_path(p.strip_prefix(project).unwrap_or(p))
        })
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > 3 {
        listed.push_str(&format!(" (+{} more)", names.len() - 3));
    }
    listed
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
    use super::{Beyond, Breaker, Limit, Policy, Rule, Settings};
    use std::path::Path;

    #[test]
    fn a_pattern_for_a_database_covers_its_companions() {
        let project = Path::new("/saqta-fixture");
        let mut policy = Policy::defaults(project);
        let precious = |policy: &Policy, name: &str| policy.precious(&project.join(name));
        for name in [
            "dev.db-wal",
            "dev.db-shm",
            "dev.db-journal",
            "a.sqlite3-wal",
            "id_rsa-journal",
        ] {
            assert!(precious(&policy, name), "{name}");
        }
        assert!(!precious(&policy, "notes-wal"));
        assert!(!precious(&policy, "dev.db-wal.txt"));
        policy.apply(Settings {
            precious: vec!["*.vault".into(), "data/store".into()],
            precious_exclude: vec!["*.db".into()],
            ..Settings::default()
        });
        for name in ["dev.db", "dev.db-wal", "dev.db-shm", "dev.db-journal"] {
            assert!(!precious(&policy, name), "{name}");
        }
        for name in ["a.sqlite3-wal", "x.vault-shm", "data/store-wal"] {
            assert!(precious(&policy, name), "{name}");
        }
        assert!(!precious(&policy, "other/store-wal"));
        // A project's pattern still wins over the person's exclusion.
        let stricter = Settings {
            precious: vec!["dev.db".into()],
            ..Settings::default()
        };
        policy.tighten(stricter, project);
        assert!(precious(&policy, "dev.db-wal"));
        assert!(!precious(&policy, "test.db-wal"));
    }

    #[test]
    fn r1_never_announces_an_empty_list() {
        let project = Path::new("/p");
        let (breaker, also) = (Breaker::default(), Beyond::default());
        let message = |names: &[&str]| {
            let names = names.iter().map(Into::into).collect();
            Rule::R1.message(1, &names, project, false, &breaker, &also)
        };
        let some = message(&["/p/a"]);
        assert!(some.contains("Restored 1 file:\n  a\n"), "{some}");
        let none = message(&[]);
        assert!(!none.contains("Restored"), "{none}");
        assert!(none.contains("nothing to put back.\n  Review"), "{none}");
        assert_eq!(none.lines().count(), 4, "{none}");
        assert!(none.lines().all(|l| !l.trim().is_empty()), "{none}");
    }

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
