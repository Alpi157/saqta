//! What Saqta treats as regenerable, in one place for capture, the rules and
//! gc (docs/decisions/0038). A regenerable change is kept for undo, skipped by
//! R1 to R7 and the kept notice, and collected in gc's first pass.
use crate::{paths, sys};
use std::{
    io::Read,
    path::{Path, PathBuf},
};

/// Folder names that hold build output or caches wherever they appear in a
/// project or under the home folder.
const COMPONENTS: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    ".venv",
    "venv",
    "__pycache__",
    ".cache",
    ".pytest_cache",
];

/// Tool caches, logs and downloads under the person's home folder, matched by
/// whole components from the home folder down. Each tool rebuilds these on
/// demand. Folders that hold installed tools or binaries (`.cargo/bin`,
/// pnpm's PNPM_HOME, uv's tools) are not here: they stay the person's.
const HOME_TOOL_STATE: &[&str] = &[
    // npm's cache folder: _cacache, _logs, _npx and the update notifier stamp.
    ".npm",
    // pnpm's content-addressable store, in its old and its XDG location.
    ".pnpm-store",
    ".local/share/pnpm/store",
    // Yarn Berry's global cache.
    ".yarn/berry/cache",
    // Cargo's downloaded crates and git checkouts.
    ".cargo/registry",
    ".cargo/git",
    // Rustup's toolchains and downloads. settings.toml stays the person's.
    ".rustup/toolchains",
    ".rustup/downloads",
    ".rustup/tmp",
    ".rustup/update-hashes",
    // Pythons that uv installs and reinstalls on demand.
    ".local/share/uv/python",
    // Bun's package cache.
    ".bun/install/cache",
    // Go's module cache.
    "go/pkg/mod",
    // Gradle and Maven download caches and Gradle daemon logs.
    ".gradle/caches",
    ".gradle/wrapper/dists",
    ".gradle/daemon",
    ".m2/repository",
    // node-gyp's downloaded Node headers.
    ".node-gyp",
];

/// Folders under the home folder that hold globally installed tools and their
/// binaries. Named folders inside them (a global package's node_modules) stay
/// the person's too.
const HOME_INSTALLED_TOOLS: &[&str] = &[
    ".cargo/bin",
    ".local/bin",
    ".local/share/pnpm",
    ".local/share/uv/tools",
    ".npm-global",
    ".bun/bin",
    "go/bin",
];

const CACHEDIR_SIGNATURE: &[u8; 43] = b"Signature: 8a477f597d28d172789f06886806bc55";

/// The definition, with the folders it depends on resolved once.
#[derive(Clone)]
pub struct Regenerable {
    user_home: Option<PathBuf>,
    temp_root: PathBuf,
    cache_home: Option<PathBuf>,
    /// The deny floor's own folders and agent settings: never regenerable.
    never: Vec<PathBuf>,
}

impl Regenerable {
    /// `user_home` should be canonical, as `Policy` keeps it.
    pub fn load(user_home: Option<PathBuf>) -> Self {
        let mut never: Vec<PathBuf> = paths::home_location()
            .into_iter()
            .flat_map(|p| {
                let canonical = std::fs::canonicalize(&p).ok();
                std::iter::once(p).chain(canonical)
            })
            .chain(paths::protected_configs())
            .collect();
        if let Some(home) = &user_home {
            never.push(home.join(".claude"));
            never.push(home.join(".codex"));
        }
        let cache_home = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
            .filter(|p| user_home.as_ref().is_none_or(|home| p != home) && p != Path::new("/"));
        Self {
            user_home,
            temp_root: paths::temp_root(),
            cache_home,
            never,
        }
    }

    /// Whether a change at `path` is regenerable. `project` is the root of the
    /// project the command ran in. Named folders count below the project
    /// root, or below the home folder outside the project.
    pub fn contains(&self, path: &Path, project: &Path) -> bool {
        if self.never.iter().any(|root| path.starts_with(root)) {
            return false;
        }
        if path.starts_with(&self.temp_root)
            || self.tool_state(path)
            || self
                .cache_home
                .as_ref()
                .is_some_and(|c| path.starts_with(c))
        {
            return true;
        }
        if self.installed_tools(path) {
            return false;
        }
        let local = path
            .strip_prefix(project)
            .or_else(|_| {
                self.user_home
                    .as_ref()
                    .map_or(Ok(path), |home| path.strip_prefix(home))
            })
            .unwrap_or(path);
        named_component(local)
            || path.file_name().is_some_and(|p| p == "CACHEDIR.TAG")
            || path
                .ancestors()
                .skip(1)
                .take(local.components().count())
                .any(cache_marker)
    }

    /// Tool state under the home folder, by whole components.
    fn tool_state(&self, path: &Path) -> bool {
        self.below_home(path, HOME_TOOL_STATE)
    }

    fn installed_tools(&self, path: &Path) -> bool {
        self.below_home(path, HOME_INSTALLED_TOOLS)
    }

    fn below_home(&self, path: &Path, entries: &[&str]) -> bool {
        self.user_home
            .as_ref()
            .and_then(|home| path.strip_prefix(home).ok())
            .is_some_and(|local| entries.iter().any(|entry| local.starts_with(entry)))
    }
}

/// A path component names a build or cache folder.
pub fn named_component(p: &Path) -> bool {
    p.components()
        .any(|c| COMPONENTS.iter().any(|name| c.as_os_str() == *name))
}

/// A folder marked by a valid CACHEDIR.TAG.
pub fn cache_marker(dir: &Path) -> bool {
    let Ok(name) = std::ffi::CString::new(dir.join("CACHEDIR.TAG").as_os_str().as_encoded_bytes())
    else {
        return false;
    };
    let Ok(fd) = sys::open_at(
        libc::AT_FDCWD,
        &name,
        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        0,
    ) else {
        return false;
    };
    let mut bytes = [0; 43];
    std::fs::File::from(fd).read_exact(&mut bytes).is_ok() && bytes == *CACHEDIR_SIGNATURE
}

/// Kept bytes that start a valid CACHEDIR.TAG.
pub fn cache_signature(bytes: &[u8]) -> bool {
    bytes.starts_with(CACHEDIR_SIGNATURE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn definition(home: &Path) -> Regenerable {
        Regenerable {
            user_home: Some(home.to_owned()),
            temp_root: PathBuf::from("/tmp"),
            cache_home: None,
            never: vec![
                home.join(".claude"),
                home.join(".codex"),
                home.join(".local/share/saqta"),
                home.join(".config/saqta"),
            ],
        }
    }

    #[test]
    fn tool_state_in_home_is_regenerable() {
        let home = Path::new("/home/u");
        let r = definition(home);
        let project = Path::new("/home/u/project");
        for p in [
            ".npm/_logs/2026-12-09T06_02_42_961Z-debug-0.log",
            ".npm/_update-notifier-last-checked",
            ".npm/_cacache/index-v5/aa/bb",
            ".local/share/pnpm/store/v3/files/00/abc",
            ".pnpm-store/v3/files/00/abc",
            ".cargo/registry/cache/index.crates.io/x.crate",
            ".cargo/git/checkouts/x/y",
            ".rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin/rustc",
            ".local/share/uv/python/cpython-3.12/bin/python3",
            ".cache/uv/sdists-v9/.git",
            "go/pkg/mod/cache/download/x",
        ] {
            assert!(r.contains(&home.join(p), project), "{p}");
        }
    }

    #[test]
    fn npmrc_and_global_pnpm_binary_stay_the_persons() {
        let home = Path::new("/home/u");
        let r = definition(home);
        let project = Path::new("/home/u/project");
        for p in [
            ".npmrc",
            ".npm-global/bin/tool",
            ".local/share/pnpm/tool",
            ".local/share/pnpm/global/5/node_modules/.bin/tool",
            ".local/share/uv/tools/ruff/bin/ruff",
            ".cargo/bin/cargo",
            ".cargo/config.toml",
            ".cargo/credentials.toml",
            ".rustup/settings.toml",
            ".bashrc",
            ".gitconfig",
            ".ssh/id_ed25519",
            ".config/app/settings.json",
            "go/src/mine/main.go",
            "Documents/npm/notes.txt",
        ] {
            assert!(!r.contains(&home.join(p), project), "{p}");
        }
    }

    #[test]
    fn agent_settings_and_saqta_store_are_never_regenerable() {
        let home = Path::new("/home/u");
        let r = definition(home);
        let project = Path::new("/home/u/project");
        for p in [
            ".claude/.cache/x",
            ".claude/projects/build/x",
            ".codex/cache/node_modules/x",
            ".local/share/saqta/q/main/1/x",
            ".config/saqta/config.toml",
        ] {
            assert!(!r.contains(&home.join(p), project), "{p}");
        }
    }

    #[test]
    fn named_folders_count_below_the_project_root_only() {
        let home = Path::new("/home/u");
        let r = definition(home);
        let project = Path::new("/home/u/build/project");
        assert!(!r.contains(Path::new("/home/u/build/project/src/a.rs"), project));
        assert!(r.contains(Path::new("/home/u/build/project/target/a"), project));
        assert!(r.contains(Path::new("/tmp/pytest-of-u/pytest-1/x"), project));
    }
}
