//! The files from before that a command gave another name (decision 0048).
//!
//! A hold that takes such a name away must not take the last name of the file.
//! The log doesn't say which file a new name is for: it is created like a new
//! file. What happens to the name later says it, or the state at the end. This
//! follows each thing through the command's renames until then.
use super::*;
use crate::finals::{Mark, Tree};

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

/// The effects that gave a file from before another name, each with the file.
/// `left` is what the command left at its names. A file whose old names the
/// command didn't touch isn't here: it keeps them.
pub(super) fn to_older_files(record: &Record, left: &Posts) -> Result<HashMap<u64, State>> {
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
    for (path, there) in walk.tree.into_marks() {
        let Some(thing) = there.0.and_then(|at| things.get_mut(at)) else {
            continue;
        };
        if thing.file.is_none() {
            let last = left.get(&journal::display(&path)).and_then(Option::as_ref);
            thing.file = last.filter(|state| !state.directory()).cloned();
        }
    }
    let mut older = Files::default();
    for thing in things.iter().filter(|thing| thing.made.is_none()) {
        if let Some(file) = &thing.file {
            older.add(file.clone(), ());
        }
    }
    Ok(things
        .into_iter()
        .filter_map(|thing| Some((thing.made?, thing.file?)))
        .filter(|(_, file)| older.find(file).is_some())
        .collect())
}
