//! The files from before that a command gave another name (decision 0048).
//!
//! A hold that takes such a name away must not take the last name of the file.
//! The log doesn't say which file a new name is for: it is created like a new
//! file. What happens to the name later says it, or the state at the end. This
//! follows each thing through the command's renames until then.
use super::*;
use crate::finals::{Mark, Tree};
use std::os::unix::fs::DirEntryExt;

/// What the tree keeps at a name: the thing there, by its number.
#[derive(Default)]
struct There(Option<usize>);

impl Mark for There {
    fn land(_: Self, moved: Self) -> Self {
        moved
    }
}

/// A thing that the command named.
#[derive(Default)]
struct Thing {
    /// The effect that gave it a name, unless it had one before the command.
    made: Option<u64>,
    /// Which file it is. None as long as nothing says so, and for a folder.
    file: Option<State>,
}

#[derive(Default)]
struct Walk {
    tree: Tree<There>,
    things: Vec<Thing>,
}

impl Walk {
    fn put(&mut self, path: &Path, thing: Thing) -> usize {
        self.things.push(thing);
        let at = self.things.len() - 1;
        self.tree.at(path).0 = Some(at);
        at
    }

    /// The thing at `path` had the state `before` there.
    fn see(&mut self, path: &Path, before: Option<&State>) {
        let at = match self.tree.at(path).0 {
            Some(at) => at,
            None => self.put(path, Thing::default()),
        };
        let file = &mut self.things[at].file;
        if file.is_none() {
            *file = before.filter(|state| !state.directory()).cloned();
        }
    }

    fn step(&mut self, e: &Effect, path: &Path, second: Option<&Path>) {
        if e.op == "create" {
            let made = Some(e.seq);
            self.put(path, Thing { made, file: None });
            return;
        }
        self.see(path, e.note.before.as_ref());
        match (e.op.as_str(), second) {
            ("delete" | "rmdir", _) => self.tree.at(path).0 = None,
            ("rename" | "exchange", Some(second)) => {
                if e.note.before2.is_some() {
                    self.see(second, e.note.before2.as_ref());
                }
                self.tree.moved(path, second, e.op == "exchange");
            }
            _ => {}
        }
    }
}

/// What the command's names stand for.
#[derive(Default)]
pub(super) struct Followed {
    /// The effects that gave a file from before another name, each with the
    /// file. A file whose old names the command didn't touch isn't here: it
    /// keeps them.
    pub(super) links: HashMap<u64, State>,
    /// Where the other things are that the command made, by the effect that
    /// made each. Without those that are gone.
    pub(super) made: HashMap<u64, PathBuf>,
    /// The files from before that the command did something to.
    pub(super) older: Files<()>,
}

/// Follow every thing that the command named. `left` is what it left at its
/// names.
pub(super) fn follow(record: &Record, left: &Posts) -> Result<Followed> {
    let mut walk = Walk::default();
    for e in record.effects.iter().filter(|e| {
        e.op != "blocked" && !e.note.lookup_failed && record.outcomes.get(&e.seq) != Some(&false)
    }) {
        let second = match e.path2.as_str() {
            "" => None,
            name => Some(journal::path(name)?),
        };
        walk.step(e, &journal::path(&e.path)?, second.as_deref());
    }
    let mut things = walk.things;
    let mut places = HashMap::new();
    for (path, there) in walk.tree.into_marks() {
        let Some(thing) = there.0.and_then(|at| things.get_mut(at)) else {
            continue;
        };
        if thing.file.is_none() {
            let last = left.get(&journal::display(&path)).and_then(Option::as_ref);
            thing.file = last.filter(|state| !state.directory()).cloned();
        }
        if let Some(seq) = thing.made {
            places.insert(seq, path);
        }
    }
    let mut found = Followed::default();
    for thing in things.iter().filter(|thing| thing.made.is_none()) {
        if let Some(file) = &thing.file {
            found.older.add(file.clone(), ());
        }
    }
    for thing in things {
        if let (Some(seq), Some(file)) = (thing.made, thing.file)
            && found.older.find(&file).is_some()
        {
            places.remove(&seq);
            found.links.insert(seq, file);
        }
    }
    found.made = places;
    Ok(found)
}

/// The files whose content the `effects` changed in place.
pub(super) fn written(record: &Record, effects: &BTreeSet<u64>) -> Files<()> {
    let mut files = Files::default();
    for e in &record.effects {
        if effects.contains(&e.seq)
            && matches!(e.op.as_str(), "modify" | "size")
            && let Some(before) = &e.note.before
            && files.find(before).is_none()
        {
            files.add(before.clone(), ());
        }
    }
    files
}

/// The names beside `named`, those of the reversed `effects`, under which a
/// file still is whose content goes back in place, each with its state now.
/// The content changes there too (decision 0048). The log has a write under
/// one name of the file only. What is below a name in `named` goes with it,
/// and a name that holds another file by now, or can't be read, is none.
pub(super) fn other_names(
    root: i32,
    j: &Journal,
    project: &Path,
    record: &Record,
    effects: &BTreeSet<u64>,
    named: &BTreeSet<String>,
    left: &Posts,
) -> Result<Posts> {
    let files = written(record, effects);
    let numbers = files.numbers();
    if numbers.is_empty() {
        return Ok(Posts::new());
    }
    let named = named
        .iter()
        .map(|name| journal::path(name))
        .collect::<io::Result<BTreeSet<_>>>()?;
    let now_at = |path: &Path| restore::current_unfollowed(root, path).ok().flatten();
    let mut found = Posts::new();
    let mut names = Names::default();
    for (name, state) in left {
        if !state.as_ref().is_some_and(|s| files.find(s).is_some()) {
            continue;
        }
        let path = journal::path(name)?;
        let now = now_at(&path);
        if now == *state {
            names.count(&path);
            if !path.ancestors().any(|above| named.contains(above)) {
                found.insert(name.clone(), now);
            }
        }
    }
    for entry in fs::read_dir(&j.quarantine)?.flatten() {
        if numbers.contains(&entry.ino()) {
            names.count(&entry.path());
        }
    }
    for path in names.missing(project, &j.home) {
        let name = journal::display(&path);
        let now = now_at(&path);
        if !left.contains_key(&name)
            && !path.ancestors().any(|above| named.contains(above))
            && now.as_ref().is_some_and(|now| files.find(now).is_some())
        {
            found.insert(name, now);
        }
    }
    Ok(found)
}

/// How many names each file has, by device and inode number: those that were
/// counted, and all.
#[derive(Default)]
struct Names(HashMap<(u64, u64), (u64, u64)>);

impl Names {
    /// So many names it looks at for one that the record doesn't have. The
    /// project can be a whole home folder.
    const MOST: usize = 300_000;

    fn count(&mut self, path: &Path) {
        if let Ok(file) = fs::symlink_metadata(path) {
            let names = self.0.entry((file.dev(), file.ino())).or_default();
            *names = (names.0 + 1, file.nlink());
        }
    }

    /// The names in `project` of the files that have more names than were
    /// counted. The person or an earlier command made those, and this command
    /// never used them. A folder that can't be read has none.
    fn missing(self, project: &Path, store: &Path) -> Vec<PathBuf> {
        let files: BTreeSet<u64> = (self.0.iter())
            .filter(|(_, (counted, all))| all > counted)
            .map(|((_, ino), _)| *ino)
            .collect();
        let mut found = Vec::new();
        let mut open = Vec::new();
        if !files.is_empty() {
            open.push(project.to_owned());
        }
        let mut looked_at = 0;
        while let Some(folder) = open.pop() {
            for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
                looked_at += 1;
                if looked_at > Self::MOST {
                    return found;
                }
                if files.contains(&entry.ino()) {
                    found.push(entry.path());
                } else if entry.file_type().is_ok_and(|kind| kind.is_dir()) && entry.path() != store
                {
                    open.push(entry.path());
                }
            }
        }
        found
    }
}
