//! Where an entry was before the command renamed it.
use super::relocated;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// The first name of each entry that the command moved, by its name now.
#[derive(Default)]
pub(super) struct Moves(BTreeMap<PathBuf, PathBuf>);

impl Moves {
    /// The first name of what is at `path` now. None when the command never
    /// moved it, nor a folder it was in.
    pub(super) fn first(&self, path: &Path) -> Option<PathBuf> {
        if self.0.is_empty() {
            return None;
        }
        path.ancestors().find_map(|p| {
            let first = self.0.get(p)?;
            Some(relocated(first, path.strip_prefix(p).ok()?))
        })
    }

    /// `created` when the command made the entry at `from` itself: then only
    /// what it moved below that entry has an earlier name.
    pub(super) fn rename(&mut self, from: &Path, to: &Path, created: bool) {
        let first = self.first(from).unwrap_or_else(|| from.to_owned());
        let below = self.take(from);
        self.take(to);
        self.put(below, from, to);
        if !created {
            self.0.insert(to.to_owned(), first);
        }
    }

    pub(super) fn exchange(&mut self, a: &Path, b: &Path) {
        let first = |p: &Path| self.first(p).unwrap_or_else(|| p.to_owned());
        let (first_a, first_b) = (first(a), first(b));
        let (below_a, below_b) = (self.take(a), self.take(b));
        self.put(below_a, a, b);
        self.put(below_b, b, a);
        self.0.insert(b.to_owned(), first_a);
        self.0.insert(a.to_owned(), first_b);
    }

    fn take(&mut self, folder: &Path) -> Vec<(PathBuf, PathBuf)> {
        let names: Vec<_> = self
            .0
            .range(folder.to_owned()..)
            .take_while(|(name, _)| name.starts_with(folder))
            .map(|(name, _)| name.clone())
            .collect();
        names
            .into_iter()
            .filter_map(|name| self.0.remove_entry(&name))
            .collect()
    }

    fn put(&mut self, entries: Vec<(PathBuf, PathBuf)>, from: &Path, to: &Path) {
        for (name, first) in entries {
            if let Ok(tail) = name.strip_prefix(from) {
                self.0.insert(relocated(to, tail), first);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Moves;
    use std::path::{Path, PathBuf};

    #[test]
    fn an_entry_keeps_its_first_name() {
        let mut moves = Moves::default();
        let first = |moves: &Moves, p: &str| moves.first(Path::new(p));
        let is = |p: &str| Some(PathBuf::from(p));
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
        moves.exchange(Path::new("/p/old"), Path::new("/p/dist"));
        assert_eq!(first(&moves, "/p/dist/x"), is("/p/web/x"));
        assert_eq!(first(&moves, "/p/old/c"), is("/p/a"));
        moves.rename(Path::new("/p/z"), Path::new("/p/old/c"), false);
        assert_eq!(first(&moves, "/p/old/c"), is("/p/z"));
    }
}
