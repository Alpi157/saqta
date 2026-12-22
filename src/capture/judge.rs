//! Which name a file is judged by (decision 0064): the one it had when the
//! command started, or its name now when the command made it. R1's count, the
//! other rules, the kept notice and cleanup all follow this one verdict.
use super::Capture;
use crate::{
    classify,
    journal::{self, Effect},
    regenerable::{self, Rebuilt},
    rules::Policy,
};
use std::path::{Path, PathBuf};

pub(super) struct Verdict {
    /// The name that counts.
    pub(super) name: PathBuf,
    /// Tools rebuild the file.
    rebuilt: bool,
    /// The file is in a folder named like those that tools rebuild, and git
    /// tracks it (decision 0061).
    pub(super) tracked: bool,
}

impl Capture {
    fn judge(&mut self, policy: &Policy, path: &Path) -> Verdict {
        let made = self.created.contains(path.as_os_str());
        let first = (!made).then(|| self.moves.first(path)).flatten();
        let moved = first.is_some();
        let name = first.unwrap_or_else(|| path.to_owned());
        let rebuilt = policy.rebuilt_where(&name, |folder| {
            let marked = |p: &Path| regenerable::cache_marker(p);
            self.cache_roots.contains(folder)
                || if moved {
                    marked(&self.moves.now(folder))
                } else {
                    marked(folder)
                }
        });
        let folder = &self.journal.folder;
        let tracked = matches!(&rebuilt, Rebuilt::Named(named)
            if self.indexes.tracks(&name, named, folder, policy, &self.moves));
        Verdict {
            name,
            rebuilt: rebuilt != Rebuilt::No && !tracked,
            tracked,
        }
    }

    /// Judge the file this effect replaces, and note the verdict: whether
    /// tools rebuild it, and whether this command created it. Earlier commands
    /// of the session are checked at assessment (classify::ownership). None
    /// without a policy.
    pub(super) fn note_origin(&mut self, e: &mut Effect) -> Option<Verdict> {
        let policy = self.policy.as_ref().or(self.retention.as_ref())?.clone();
        let (name, before) = e.replaced();
        let path = journal::path(name).ok()?;
        self.note_cache_root(&path);
        let verdict = self.judge(&policy, &path);
        let agent_created = self.policy.is_some()
            && !verdict.rebuilt
            && self.created.contains(path.as_os_str())
            && !before.is_some_and(|st| self.original_links.contains_key(&(st.dev, st.ino)));
        e.note.regenerable = verdict.rebuilt;
        e.note.ordinary = !verdict.rebuilt;
        e.note.agent_created = agent_created;
        Some(verdict)
    }

    /// The command is about to change the tag that marks a cache folder:
    /// remember the folder, by the name it is judged by.
    fn note_cache_root(&mut self, path: &Path) {
        if path.file_name().is_some_and(|n| n == "CACHEDIR.TAG")
            && let Some(folder) = path.parent().filter(|p| regenerable::cache_marker(p))
        {
            let first = self.moves.first(folder);
            self.cache_roots
                .insert(first.unwrap_or_else(|| folder.to_owned()));
        }
    }

    /// Remember the first version of a git index that `e` replaces.
    pub(super) fn note_index(&mut self, e: &Effect, path: &Path) {
        if path.ends_with("index") && !e.quarantine.is_empty() && classify::git_database(path) {
            let kept = self.journal.quarantine.join(&e.quarantine);
            self.indexes.replace(path, kept, &self.moves);
        }
    }
}
