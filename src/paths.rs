use std::{
    env,
    ffi::OsStr,
    fs::DirBuilder,
    io,
    os::unix::{ffi::OsStrExt, fs::DirBuilderExt},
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

/// The deny floor: paths no agent may change. Capture (R0) and the Claude Code
/// edit guard share this one predicate.
pub struct Protected {
    deny_roots: Vec<PathBuf>,
    settings_roots: Vec<PathBuf>,
    registry_unreadable: bool,
}
impl Protected {
    /// `home` is the canonical SAQTA_HOME. An unreadable install registry
    /// keeps protecting agent settings files everywhere.
    pub fn load(home: &Path) -> Self {
        let (projects, registry_unreadable) = match crate::install::registered_projects(home) {
            Ok(projects) => (projects, false),
            Err(_) => (Vec::new(), true),
        };
        let settings_roots = projects
            .into_iter()
            .chain(user_home())
            .flat_map(|root| {
                let canonical = std::fs::canonicalize(&root).ok().filter(|p| *p != root);
                std::iter::once(root).chain(canonical)
            })
            .collect();
        Self {
            deny_roots: std::iter::once(home.to_owned())
                .chain(protected_configs())
                .collect(),
            settings_roots,
            registry_unreadable,
        }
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
