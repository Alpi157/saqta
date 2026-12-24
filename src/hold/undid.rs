//! What else a hold reversed to put its files back (decision 0069).
//!
//! A new folder that the command moved into place has to make room for the
//! old one, for example. The message says so, and `saqta show` lists every
//! such path. Both compare what the command left at each path with what
//! stood there after the restore.
use super::*;

/// The paths that the hold of `record`'s command changed beyond the files
/// that its message names anyway. A folder stands for everything in it.
/// Empty when the command has no ready hold.
pub fn undid(home: &Path, record: &Record) -> Result<BTreeSet<PathBuf>> {
    let folder = directory(home, record.meta.id);
    if !folder.join("ready").exists() {
        return Ok(BTreeSet::new());
    }
    let plan: Hold = read(&folder.join("plan"))?;
    let restored: Posts = read(&folder.join("restored-posts"))?;
    let told = plan.told()?;
    let mut changed = BTreeSet::new();
    let mut made = BTreeSet::new();
    for (name, now) in &restored {
        let path = journal::path(name)?;
        let left = match plan.posts.get(name) {
            Some(left) => left.as_ref(),
            // The plan lists everything in a folder that stood then. Such a
            // name is left out of the plan, or new since.
            None if stood(&plan.posts, &path) => continue,
            None => None,
        };
        if told.contains(&path) || same(left, now.as_ref()) {
            continue;
        }
        if left.is_none() && now.as_ref().is_some_and(State::directory) {
            made.insert(path);
        } else {
            changed.insert(path);
        }
    }
    let moved = moved(record, &plan.effects)?;
    let back: BTreeSet<PathBuf> = told
        .into_iter()
        .filter(|path| {
            let now = restored.get(&journal::display(path));
            now.is_some_and(Option::is_some)
        })
        .collect();
    // A folder that the hold made to put its files into is no news. One
    // with only other things in it is, and so is one that it moved back.
    for path in made {
        let news = moved.contains(&path) || folders::holds_one(&path, &changed);
        if news && !folders::holds_one(&path, &back) {
            changed.insert(path);
        }
    }
    Ok(topmost(changed))
}

impl Hold {
    /// The paths that the message speaks of already: the files that went
    /// back, their other names, and the files of their databases. A lock
    /// that a stopped git left behind is not worth a word.
    fn told(&self) -> Result<BTreeSet<PathBuf>> {
        let mut told = BTreeSet::new();
        for name in &self.names {
            let path = journal::path(name)?;
            let base = database::base(&path).map_or_else(|| path.clone(), |(base, _)| base);
            told.insert(path);
            told.extend(database::members(&base));
        }
        for name in self.also.iter().chain(&self.interrupted_locks) {
            told.insert(journal::path(name)?);
        }
        Ok(told)
    }
}

/// Whether the folder that `path` is in stood when the hold was planned.
fn stood(posts: &Posts, path: &Path) -> bool {
    path.parent()
        .and_then(|folder| posts.get(&journal::display(folder)))
        .is_some_and(|state| state.as_ref().is_some_and(State::directory))
}

/// The same thing stands at a path before and after. A folder's times and
/// size change with what is in it, so only its identity counts.
fn same(left: Option<&State>, now: Option<&State>) -> bool {
    match (left, now) {
        (Some(left), Some(now)) if left.directory() && now.directory() => {
            (left.dev, left.ino) == (now.dev, now.ino) && left.incarnation == now.incarnation
        }
        _ => left == now,
    }
}

/// The names that the reversed `effects` moved something from or to.
fn moved(record: &Record, effects: &BTreeSet<u64>) -> Result<BTreeSet<PathBuf>> {
    let moves = record
        .effects
        .iter()
        .filter(|e| effects.contains(&e.seq) && !e.path2.is_empty());
    let names = moves.flat_map(|e| [&e.path, &e.path2]);
    Ok(names
        .map(|name| journal::path(name))
        .collect::<io::Result<_>>()?)
}

/// `paths` without those that lie below another one of them.
fn topmost(paths: BTreeSet<PathBuf>) -> BTreeSet<PathBuf> {
    let mut top: BTreeSet<PathBuf> = BTreeSet::new();
    for path in paths {
        // A folder sorts right before everything that is in it.
        if !top.last().is_some_and(|last| path.starts_with(last)) {
            top.insert(path);
        }
    }
    top
}
