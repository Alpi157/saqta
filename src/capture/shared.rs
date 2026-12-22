//! Git's own updates of a project's shared agent settings (decision 0059).
//!
//! Teams commit `.claude/settings.json`, so a pull, a merge or a checkout has
//! to replace it. These questions are asked only about a call that R0 refuses.
//! A question without a clear answer leaves the call refused.
use super::*;
use crate::paths::Shared;

impl Capture {
    /// Whether a call that R0 refuses is the trusted git updating settings
    /// that hold none of Saqta's own setup.
    pub(super) fn git_updates_settings(
        &self,
        n: &sys::Notification,
        call: &Call,
        first: &Target,
        second: Option<&Target>,
    ) -> bool {
        let targets = std::iter::once(first).chain(second);
        let targets: Result<Vec<&Resolved>, _> = targets.map(Result::as_ref).collect();
        let Ok(targets) = targets else {
            return false;
        };
        let refused: Vec<_> = targets
            .into_iter()
            .filter(|p| self.denied(p, call.kind))
            .collect();
        let nr = n.data.nr as i64;
        refused.iter().all(|p| self.fits(call.kind, nr, p))
            && git::process(n.pid)
            && refused.iter().all(|p| self.free_or_gits(p))
    }

    /// The call is one that git needs, and every name it reaches the entry
    /// by, as text and resolved, is one that a project shares.
    fn fits(&self, kind: Kind, nr: i64, p: &Resolved) -> bool {
        let entry = p.stat.as_ref().map(|s| s.st_mode & libc::S_IFMT);
        let wanted = match entry {
            Some(libc::S_IFDIR) if kind == Kind::Rmdir => Shared::Folder,
            Some(libc::S_IFREG | libc::S_IFLNK) if kind.changes_a_file() => Shared::File,
            None if matches!(nr, libc::SYS_mkdir | libc::SYS_mkdirat) => Shared::Folder,
            None if matches!(nr, libc::SYS_symlink | libc::SYS_symlinkat) => Shared::File,
            None if kind.changes_a_file() => Shared::File,
            _ => return false,
        };
        names(p).all(|name| self.protected.shared(&name) == Some(wanted))
    }

    /// Nothing is there yet, git made the file in this command, or git's
    /// index names it now. A person's own untracked file is none of these.
    fn free_or_gits(&self, p: &Resolved) -> bool {
        // Only an empty folder can be removed.
        if p.stat
            .as_ref()
            .is_none_or(|s| s.st_mode & libc::S_IFMT == libc::S_IFDIR)
            && names(p).all(|name| name == p.path)
        {
            return true;
        }
        let made = |name: &PathBuf| {
            *name == p.path
                && self
                    .git_settings
                    .get(name)
                    .is_some_and(|made| p.state().is_some_and(|now| now.same_inode(made)))
        };
        names(p).all(|name| {
            made(&name) || classify::tracked_now(&name, &self.journal.folder).unwrap_or(false)
        })
    }
}

impl Kind {
    /// Git writes, replaces, deletes and renames files. It never swaps two or
    /// gives one a second name.
    fn changes_a_file(self) -> bool {
        matches!(
            self,
            Self::Open | Self::Truncate | Self::Delete | Self::Rename
        )
    }
}

/// The resolved path, then each other name on the way to it.
fn names(p: &Resolved) -> impl Iterator<Item = PathBuf> {
    let mut names = vec![p.path.clone()];
    for request in &p.requests {
        let name = crate::hook::normalize(request);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.into_iter()
}
