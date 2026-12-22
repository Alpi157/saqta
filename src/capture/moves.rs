//! Where an entry was before the command renamed it, and where it is now.
use super::relocated;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    path::{Path, PathBuf},
};

/// The entries that the command moved, except the ones it made itself. Each
/// has one line in both maps.
#[derive(Default)]
pub(crate) struct Moves {
    /// The first name of each, by its name now.
    first: BTreeMap<PathBuf, PathBuf>,
    /// The name now of each, by its first name.
    now: BTreeMap<PathBuf, PathBuf>,
}

/// What an assessment knows about names: what the command moved, and the
/// names now of what it made itself.
#[derive(Clone, Copy)]
pub(crate) struct Names<'a> {
    pub(crate) moves: &'a Moves,
    pub(crate) made: &'a BTreeSet<OsString>,
}

impl Names<'_> {
    /// At `path` is a file from before the command whose first name isn't
    /// `first`: the command only moved it there.
    pub(crate) fn another(&self, path: &Path, first: &Path) -> bool {
        !self.made.contains(path.as_os_str())
            && self.moves.first(path).is_some_and(|name| name != first)
    }
}

/// `path`, with the nearest folder that `names` knows under its other name.
fn renamed(names: &BTreeMap<PathBuf, PathBuf>, path: &Path) -> Option<PathBuf> {
    if names.is_empty() {
        return None;
    }
    path.ancestors().find_map(|p| {
        let other = names.get(p)?;
        Some(relocated(other, path.strip_prefix(p).ok()?))
    })
}

impl Moves {
    pub(crate) fn is_empty(&self) -> bool {
        self.first.is_empty()
    }

    /// The first name of what is at `path` now. None when the command never
    /// moved it, nor a folder it was in.
    pub(crate) fn first(&self, path: &Path) -> Option<PathBuf> {
        renamed(&self.first, path)
    }

    /// Where the entry is that was at `first` when the command started.
    pub(crate) fn now<'a>(&self, first: &'a Path) -> Cow<'a, Path> {
        renamed(&self.now, first).map_or(Cow::Borrowed(first), Cow::Owned)
    }

    /// `made` when the command made the entry at `from` itself: then only
    /// what it moved below that entry has an earlier name.
    pub(crate) fn rename(&mut self, from: &Path, to: &Path, made: bool) {
        let first = self.first(from).unwrap_or_else(|| from.to_owned());
        let below = self.take(from);
        self.take(to);
        self.put(below, from, to);
        if !made {
            self.insert(to.to_owned(), first);
        }
    }

    /// `made` says for `a` and `b` whether the command made what is there.
    pub(super) fn exchange(&mut self, a: &Path, b: &Path, made: [bool; 2]) {
        let first = |p: &Path| self.first(p).unwrap_or_else(|| p.to_owned());
        let (first_a, first_b) = (first(a), first(b));
        let (below_a, below_b) = (self.take(a), self.take(b));
        self.put(below_a, a, b);
        self.put(below_b, b, a);
        if !made[0] {
            self.insert(b.to_owned(), first_a);
        }
        if !made[1] {
            self.insert(a.to_owned(), first_b);
        }
    }

    /// What was at `path` is gone.
    pub(super) fn remove(&mut self, path: &Path) {
        self.take(path);
    }

    fn insert(&mut self, name: PathBuf, first: PathBuf) {
        self.now.insert(first.clone(), name.clone());
        self.first.insert(name, first);
    }

    fn take(&mut self, folder: &Path) -> Vec<(PathBuf, PathBuf)> {
        let names: Vec<_> = self
            .first
            .range(folder.to_owned()..)
            .take_while(|(name, _)| name.starts_with(folder))
            .map(|(name, _)| name.clone())
            .collect();
        names
            .into_iter()
            .filter_map(|name| {
                let (name, first) = self.first.remove_entry(&name)?;
                self.now.remove(&first);
                Some((name, first))
            })
            .collect()
    }

    fn put(&mut self, entries: Vec<(PathBuf, PathBuf)>, from: &Path, to: &Path) {
        for (name, first) in entries {
            // The entry itself is the caller's to insert.
            if name != from
                && let Ok(tail) = name.strip_prefix(from)
            {
                self.insert(relocated(to, tail), first);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Moves;
    use std::path::{Path, PathBuf};

    fn first(moves: &Moves, p: &str) -> Option<PathBuf> {
        moves.first(Path::new(p))
    }
    fn is(p: &str) -> Option<PathBuf> {
        Some(PathBuf::from(p))
    }

    #[test]
    fn an_entry_keeps_its_first_name() {
        let mut moves = Moves::default();
        assert_eq!(first(&moves, "/p/a"), None);
        moves.rename(Path::new("/p/a"), Path::new("/p/b"), false);
        moves.rename(Path::new("/p/b"), Path::new("/p/c"), false);
        assert_eq!(first(&moves, "/p/c"), is("/p/a"));
        assert_eq!(first(&moves, "/p/b"), None);
        // Into a folder that the command made, which it then moves.
        moves.rename(Path::new("/p/c"), Path::new("/p/new/c"), false);
        moves.rename(Path::new("/p/new"), Path::new("/p/dist"), true);
        assert_eq!(first(&moves, "/p/dist/c"), is("/p/a"));
        assert_eq!(first(&moves, "/p/dist/d"), None);
        // A whole folder, then what replaced it.
        moves.rename(Path::new("/p/web"), Path::new("/p/old"), false);
        assert_eq!(first(&moves, "/p/old/x/y"), is("/p/web/x/y"));
        moves.exchange(Path::new("/p/old"), Path::new("/p/dist"), [false; 2]);
        assert_eq!(first(&moves, "/p/dist/x"), is("/p/web/x"));
        assert_eq!(first(&moves, "/p/old/c"), is("/p/a"));
        moves.rename(Path::new("/p/z"), Path::new("/p/old/c"), false);
        assert_eq!(first(&moves, "/p/old/c"), is("/p/z"));
    }

    #[test]
    fn a_first_name_leads_to_the_entry() {
        let mut moves = Moves::default();
        let now = |moves: &Moves, p: &str| moves.now(Path::new(p)).into_owned();
        moves.rename(Path::new("/p/web/lib"), Path::new("/p/lib"), false);
        moves.rename(Path::new("/p"), Path::new("/q"), false);
        assert_eq!(now(&moves, "/p/web/x"), Path::new("/q/web/x"));
        assert_eq!(now(&moves, "/p/web/lib/x"), Path::new("/q/lib/x"));
        assert_eq!(now(&moves, "/other"), Path::new("/other"));
        // A new folder takes the old name, then changes places with another.
        moves.exchange(Path::new("/p"), Path::new("/r"), [true, false]);
        assert_eq!(now(&moves, "/p/web"), Path::new("/q/web"));
        assert_eq!(now(&moves, "/r/x"), Path::new("/p/x"));
        assert_eq!(first(&moves, "/r/x"), None);
        // What is gone has no other name, and neither has what comes after it.
        moves.remove(Path::new("/q/lib"));
        moves.remove(Path::new("/q"));
        assert_eq!(first(&moves, "/q/web"), None);
        assert_eq!(now(&moves, "/p/web/x"), Path::new("/p/web/x"));
    }
}
