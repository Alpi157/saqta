use std::{
    env,
    ffi::OsStr,
    fs::DirBuilder,
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt},
    },
    path::{Path, PathBuf},
};
pub fn home() -> io::Result<PathBuf> {
    let p = home_location()?;
    // The creation mode applies only to new directories. Never chmod an existing home.
    if !p.is_dir() {
        DirBuilder::new().recursive(true).mode(0o700).create(&p)?;
    }
    Ok(p)
}

/// `home` for log, show and status, which write nothing inside an agent's
/// command (decision 0062).
pub fn home_to_read() -> io::Result<PathBuf> {
    if crate::exec::is_supervised() {
        home_location()
    } else {
        home()
    }
}

/// Where the store is, without creating it.
pub fn home_location() -> io::Result<PathBuf> {
    let p = if let Some(p) = env::var_os("SAQTA_HOME") {
        PathBuf::from(p)
    } else if let Some(p) = env::var_os("XDG_DATA_HOME") {
        PathBuf::from(p).join("saqta")
    } else {
        PathBuf::from(env::var_os("HOME").ok_or_else(|| io::Error::other("HOME is unset"))?)
            .join(".local/share/saqta")
    };
    std::path::absolute(p)
}

/// Why init refuses a project on another filesystem than the store, and what
/// to do. Doctor says the same.
pub const OTHER_FILESYSTEM: &str = "Undo across filesystems isn't safe yet: a file with two names can end up only in the store (planned for a later version). Keep projects under ~ (in WSL, not under /mnt/c).";

/// Whether `project` is on the store's filesystem. The store may not exist
/// yet: then the nearest folder above it decides.
pub fn beside_store(project: &Path) -> io::Result<bool> {
    #[cfg(debug_assertions)]
    if env::var_os("SAQTA_TEST_OTHER_FILESYSTEM").is_some_and(|p| project.starts_with(p)) {
        return Ok(false);
    }
    let store = home_location()?;
    let mut error = None;
    for place in store.ancestors() {
        match std::fs::metadata(place) {
            Ok(m) => return Ok(m.dev() == std::fs::metadata(project)?.dev()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => error = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(error.unwrap_or_else(|| io::Error::other("no store path")))
}

/// The program a shell would run for `name`: the first one on PATH.
pub fn on_path(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    env::split_paths(&env::var_os("PATH")?)
        .map(|folder| folder.join(name))
        .find(|p| {
            std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

pub fn user_home() -> Option<PathBuf> {
    std::path::absolute(env::var_os("HOME")?).ok()
}
pub fn temp_root() -> PathBuf {
    let root = PathBuf::from("/tmp");
    #[cfg(debug_assertions)]
    let root = env::var_os("SAQTA_TEST_TEMP_ROOT").map_or(root, PathBuf::from);
    std::fs::canonicalize(&root).unwrap_or(root)
}
pub fn user_config() -> Option<PathBuf> {
    Some(user_home()?.join(".config/saqta"))
}
pub fn protected_configs() -> Vec<PathBuf> {
    let mut configs: Vec<_> = user_config().into_iter().collect();
    if let Some(p) = env::var_os("XDG_CONFIG_HOME").and_then(|p| std::path::absolute(p).ok()) {
        configs.push(p.join("saqta"));
    }
    configs.extend(
        configs
            .clone()
            .into_iter()
            .filter_map(|p| std::fs::canonicalize(p.join("config.toml")).ok()),
    );
    configs.extend(configs.clone().into_iter().filter_map(|p| {
        std::fs::canonicalize(&p).ok().or_else(|| {
            Some(
                std::fs::canonicalize(p.parent()?)
                    .ok()?
                    .join(p.file_name()?),
            )
        })
    }));
    configs
}

/// Agent settings files that enable or configure Saqta's hooks.
pub fn agent_setting(path: &Path) -> bool {
    let Some(name) = path.file_name().map(OsStr::as_bytes) else {
        return false;
    };
    match path.parent().and_then(Path::file_name).map(OsStr::as_bytes) {
        Some(b".codex") => matches!(name, b"config.toml" | b"hooks.json"),
        Some(b".claude") => name.starts_with(b"settings") && name.ends_with(b".json"),
        _ => false,
    }
}

/// A protected path that a team can share through git: agent settings that
/// don't hold Saqta's own setup (decision 0059).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shared {
    /// `.claude/settings*.json` but not settings.local.json, or a Codex
    /// settings file.
    File,
    /// `.claude` or `.codex` itself.
    Folder,
}

/// The deny floor: paths no agent may change. Capture (R0) and the Claude Code
/// edit guard share this one predicate.
pub struct Protected {
    deny_roots: Vec<PathBuf>,
    settings_roots: Vec<PathBuf>,
    /// The settings roots where git may not change Codex's settings: the
    /// projects set up for Codex.
    codex_roots: Vec<PathBuf>,
    /// The person's home folder: git may change no agent settings there.
    home_roots: Vec<PathBuf>,
    registry_unreadable: bool,
}

/// Each path, and its canonical form when that differs.
fn with_canonical(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    paths
        .into_iter()
        .flat_map(|root| {
            let canonical = std::fs::canonicalize(&root).ok().filter(|p| *p != root);
            std::iter::once(root).chain(canonical)
        })
        .collect()
}
impl Protected {
    /// `home` is the canonical SAQTA_HOME. An unreadable install registry
    /// keeps protecting agent settings files everywhere.
    pub fn load(home: &Path) -> Self {
        use crate::install::{CLAUDE, CODEX, projects_of};
        let registered = projects_of(home, &CODEX)
            .and_then(|codex| projects_of(home, &CLAUDE).map(|claude| (codex, claude)));
        let registry_unreadable = registered.is_err();
        let (codex, claude) = registered.unwrap_or_default();
        let codex_roots = with_canonical(codex);
        let home_roots = with_canonical(user_home());
        let settings_roots = codex_roots
            .iter()
            .cloned()
            .chain(with_canonical(claude))
            .chain(home_roots.iter().cloned())
            .collect();
        Self {
            deny_roots: std::iter::once(home.to_owned())
                .chain(protected_configs())
                .collect(),
            settings_roots,
            codex_roots,
            home_roots,
            registry_unreadable,
        }
    }
    /// What `path` is, when R0 protects it only as settings that a project
    /// can share through git. None for everything else R0 protects: Saqta's
    /// own setup, the home folder's settings and all of it while the registry
    /// can't be read.
    pub fn shared(&self, path: &Path) -> Option<Shared> {
        // A folder with a protected place below it is more than settings.
        let holds = |root: &PathBuf| path.starts_with(root) || root.starts_with(path);
        if self.registry_unreadable
            || self.deny_roots.iter().any(holds)
            || self.settings_roots.iter().any(|r| r.starts_with(path))
        {
            return None;
        }
        let parent = path.parent()?;
        let (kind, folder) = if agent_setting(path) {
            (Shared::File, parent)
        } else {
            (Shared::Folder, path)
        };
        let codex = match folder.file_name()?.as_bytes() {
            b".claude" => false,
            b".codex" => true,
            _ => return None,
        };
        let project = folder.parent()?;
        let is = |roots: &[PathBuf]| roots.iter().any(|root| root == project);
        let shared = is(&self.settings_roots)
            && !is(&self.home_roots)
            && !(codex && is(&self.codex_roots))
            && path.file_name() != Some(OsStr::new("settings.local.json"));
        shared.then_some(kind)
    }
    /// `moves_directory` is true when the operation would move or remove the
    /// directory at `path`, which also protects every root below it.
    pub fn denies(&self, path: &Path, moves_directory: bool) -> bool {
        if self
            .deny_roots
            .iter()
            .any(|root| path.starts_with(root) || (moves_directory && root.starts_with(path)))
        {
            return true;
        }
        if self.settings_roots.iter().any(|root| {
            if moves_directory && root.starts_with(path) {
                return true;
            }
            path.strip_prefix(root).is_ok_and(|p| {
                p == Path::new(".codex")
                    || p == Path::new(".claude")
                    || (p.components().count() == 2 && agent_setting(p))
            })
        }) {
            return true;
        }
        self.registry_unreadable && agent_setting(path)
    }
}
