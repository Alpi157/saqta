//! What is newer below a folder that a release put in place (decision 0074).
//!
//! A release moves whole folders, and its effects name only the folder. Its
//! record has a state for each thing that it left below. When a record has
//! none, the time of the last change says what is newer.
use super::{newer::Check, *};
use std::os::unix::fs::MetadataExt;

/// One entry of a folder.
pub(super) struct Entry {
    pub(super) path: PathBuf,
    pub(super) now: State,
    /// When its content or its names last changed.
    ctime: (i64, i64),
}

pub(super) fn entries(root: i32, folder: &Path) -> io::Result<Vec<Entry>> {
    let open = journal::open_folder(root, folder)?;
    let mut entries = Vec::new();
    for entry in fs::read_dir(format!("/proc/self/fd/{}", open.as_raw_fd()))? {
        let entry = entry?;
        let name = entry.file_name();
        // One that went away meanwhile is not there.
        let Some(now) = journal::state_at(open.as_raw_fd(), &cstr(&name)?)? else {
            continue;
        };
        let meta = entry.metadata()?;
        entries.push(Entry {
            path: folder.join(name),
            now,
            ctime: (meta.ctime(), meta.ctime_nsec()),
        });
    }
    Ok(entries)
}

impl Undo {
    /// The folders of a hold whose release is undone here, that are again as
    /// the hold left them, for `save_directory_observations`. The release kept
    /// copies: each has to stand for the very folder that the hold saw, and
    /// look like it (decisions 0015 and 0074). Without them a later plain undo
    /// refuses, and nothing is lost. So a failure never stops the undo.
    pub(super) fn seen_by_the_hold(&self, held: u64) -> Vec<PathBuf> {
        let seen = || -> Result<Vec<PathBuf>> {
            let restored = crate::hold::restored(&self.home, held)?;
            let stands = stands::Stands::read(&self.home)?;
            let mut seen = Vec::new();
            for (name, left) in restored.into_iter().flat_map(|(_, posts)| posts) {
                let Some(left) = left.filter(State::directory) else {
                    continue;
                };
                let path = journal::path(&name)?;
                if let Ok(Some(now)) = self.closed_folder(&path)
                    && newer::same_version(&left, &now)
                    && stands.leads(&now, &left)
                {
                    seen.push(path);
                }
            }
            Ok(seen)
        };
        seen().unwrap_or_else(|e| {
            let folder = self.home.join("cmd").join(self.id.to_string());
            journal::warn_at(&folder, &format!("folder record: {e:#}"));
            Vec::new()
        })
    }
}

impl Check<'_> {
    /// Add the names of what is newer below `folder`, whose state in the
    /// record has the name `recorded`. `as_left`: nothing was added to the
    /// folder itself or taken out of it.
    pub(super) fn below(
        &self,
        recorded: &str,
        folder: &Path,
        as_left: bool,
        newer: &mut Vec<String>,
    ) {
        let left = self.left_below(recorded);
        if left.is_empty() {
            return self.later_below(folder, as_left, newer);
        }
        let mut seen = HashSet::new();
        let mut listed = HashSet::new();
        let mut open = vec![folder.to_owned()];
        while let Some(at) = open.pop() {
            // What can't be read may hold anything.
            let Ok(entries) = entries(self.root, &at) else {
                newer.push(journal::display(&at));
                continue;
            };
            for Entry { path, now, .. } in entries {
                let below = path.strip_prefix(folder).unwrap_or(&path).to_owned();
                let Some(was) = left.get(&below) else {
                    if !self.left(&path) {
                        newer.push(journal::display(&path));
                    }
                    continue;
                };
                seen.insert(below);
                let name = journal::display(&path);
                if self.same_folder(Some(was), Some(&now)) {
                    open.push(path);
                } else if was.directory() || !self.unchanged(&name, Some(was), Some(&now)) {
                    newer.push(name);
                }
            }
            listed.insert(at.strip_prefix(folder).unwrap_or(&at).to_owned());
        }
        // Of a folder that is missing with all that was in it, only itself.
        let missing = left.keys().filter(|below| {
            !seen.contains(*below) && below.parent().is_some_and(|at| listed.contains(at))
        });
        newer.extend(missing.map(|below| journal::display(&folder.join(below))));
    }

    /// The recorded states below a name, by the path from there.
    fn left_below(&self, recorded: &str) -> BTreeMap<PathBuf, &State> {
        let prefix = format!("{recorded}/");
        self.posts
            .range(prefix.clone()..)
            .take_while(|(name, _)| name.starts_with(&prefix))
            .filter_map(|(name, state)| {
                let path = journal::path(name).ok()?;
                let below = path.strip_prefix(journal::path(recorded).ok()?).ok()?;
                Some((below.to_owned(), state.as_ref()?))
            })
            .collect()
    }

    /// The same without recorded states. The time of a folder says nothing:
    /// what is in it decides.
    fn later_below(&self, folder: &Path, as_left: bool, newer: &mut Vec<String>) {
        let mut open = vec![folder.to_owned()];
        while let Some(at) = open.pop() {
            let Ok(entries) = entries(self.root, &at) else {
                newer.push(journal::display(&at));
                continue;
            };
            for Entry { path, now, ctime } in entries {
                // An older file that someone moved into the folder.
                let moved_in = at == folder && !as_left && !now.directory() && self.after(ctime);
                if self.came_later(&now) || moved_in {
                    if !self.left(&path) {
                        newer.push(journal::display(&path));
                    }
                } else if now.directory() {
                    open.push(path);
                }
            }
        }
    }
}
