//! What an undo leaves as it is (decision 0075).
//!
//! Git never deletes an object when a commit is dropped, because anything may
//! need it. So an undo leaves the objects that its command added to a
//! repository. It also has nothing to do for a file that the command made and
//! deleted again: that one needs no kept copy.
//!
//! All of this is decided from the record alone. So a resumed undo decides
//! the same, whatever is on the disk by then.
use super::{newer::is_git_object, *};
use crate::finals::{Mark, Side, Tree};
use std::mem;

type Posts = BTreeMap<String, Option<State>>;

/// A name inside the objects of a repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// An object, or a file of a pack.
    Object,
    /// A two-digit folder.
    Folder,
    /// Another name in a two-digit folder.
    Inside,
    /// The folder of the packs.
    Packs,
}

fn place(path: &Path) -> Option<Place> {
    if !path.iter().any(|part| part == ".git") {
        return None;
    }
    let two_digits = |path: &Path| {
        let name = path.file_name().map(OsStr::as_bytes).unwrap_or_default();
        name.len() == 2 && name.iter().all(u8::is_ascii_hexdigit) && in_objects(path)
    };
    if is_git_object(path) {
        Some(Place::Object)
    } else if two_digits(path) {
        Some(Place::Folder)
    } else if path.parent().is_some_and(two_digits) {
        Some(Place::Inside)
    } else if path.file_name() == Some(OsStr::new("pack")) && in_objects(path) {
        Some(Place::Packs)
    } else {
        None
    }
}

fn in_objects(path: &Path) -> bool {
    path.parent().and_then(Path::file_name) == Some(OsStr::new("objects"))
}

/// Whether the repository of this name inside its objects is there.
pub(super) fn has_repository(root: i32, path: &Path) -> bool {
    place(path)
        .and_then(|place| objects_folder(path, place))
        .is_some_and(|objects| {
            current_secure(root, objects).is_ok_and(|now| now.is_some_and(|now| now.directory()))
        })
}

/// Whether `path` is a git object in a repository with a `.git` folder.
pub(super) fn is_object(path: &Path) -> bool {
    place(path) == Some(Place::Object)
}

/// What an undo does otherwise than reversing each effect.
#[derive(Default)]
pub(super) struct Leave {
    /// Effects that are not reversed. For one that a later step of the same
    /// file took back or moved on: the state that this file had then.
    skipped: HashMap<u64, Option<State>>,
    /// Names, as effects have them, that are not compared with the disk.
    free: HashSet<Side>,
    /// The same for the names that things have when the command is over.
    quiet: HashSet<String>,
    /// Renames that took an object of the command away from its name. What
    /// is at the new name goes away, and nothing goes back.
    dropped: HashSet<u64>,
    /// Renames that made an object from a file that was there before.
    copied: HashSet<u64>,
    /// Renames of what the command made, by the side that it came from.
    own: HashSet<Side>,
    /// The files that are new objects.
    files: HashSet<Inode>,
    /// The new objects, each with the name that the command added it under
    /// and the one that it has when the command is over.
    objects: Vec<(PathBuf, PathBuf)>,
    /// What the command made and left, by its last name.
    made: HashMap<PathBuf, Made>,
}

/// Something that the command made.
pub(super) struct Made {
    /// The effects on it.
    pub(super) effects: Vec<u64>,
    /// Only this command had to do with it: a new file, and no effect on it
    /// is one on something else too.
    pub(super) alone: bool,
    /// Its content changed. That of a link can be the content of a file from
    /// before the command.
    pub(super) written: bool,
}

/// What the tree keeps at a name: the thing there, by its number.
#[derive(Default)]
struct There(Option<usize>);

impl Mark for There {
    fn land(_: Self, moved: Self) -> Self {
        moved
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Did {
    /// It got a name: it was made there, or renamed to it.
    Named,
    Exchanged,
    Removed,
    /// Its content changed, or Saqta could not say what happened.
    Other,
}

struct Step<'r> {
    seq: u64,
    did: Did,
    /// The state of the thing before this step.
    before: Option<&'r State>,
    /// It got the name of an object or a two-digit folder.
    placed: bool,
    /// Whether the call may not have happened.
    unsure: bool,
}

/// One file or folder that the command made, moved or removed.
#[derive(Default)]
struct Thing<'r> {
    made: bool,
    /// The call that made it can only have made a new file. A link is made
    /// like a folder, and its file can be from before the command.
    new: bool,
    /// Under this name the command added it.
    added: PathBuf,
    steps: Vec<Step<'r>>,
    gone: bool,
}

struct Walk<'r, 'p> {
    posts: &'p Posts,
    unsure: HashSet<u64>,
    tree: Tree<There>,
    things: Vec<Thing<'r>>,
    leave: Leave,
}

impl Leave {
    /// For the undo of a command with the effects and states of `r`.
    pub(super) fn of(r: &journal::Record, posts: &Posts) -> Self {
        let unsure = if r.status == "incomplete" {
            unsure(&r.effects, &r.outcomes)
        } else {
            HashSet::new()
        };
        Self::from(newer::happened(r), unsure, posts)
    }

    fn from<'r>(
        effects: impl Iterator<Item = &'r Effect>,
        unsure: HashSet<u64>,
        posts: &Posts,
    ) -> Self {
        let mut walk = Walk {
            posts,
            unsure,
            tree: Tree::default(),
            things: Vec::new(),
            leave: Self::default(),
        };
        for e in effects {
            if let (Ok(path), Ok(path2)) = (journal::path(&e.path), journal::path(&e.path2)) {
                walk.step(e, &path, &path2);
            }
        }
        walk.finish()
    }

    /// Whether what this effect moved away from its name on this side is
    /// something that the command made.
    pub(super) fn moved_own(&self, side: Side) -> bool {
        self.own.contains(&side)
    }

    /// What the command made and left at this name.
    pub(super) fn made(&self, path: &Path) -> Option<&Made> {
        self.made.get(path)
    }

    /// Whether the undo leaves the effect with this number out.
    pub(super) fn skips(&self, seq: u64) -> bool {
        self.skipped.contains_key(&seq)
    }
    /// Whether this effect is about something that the undo leaves there.
    pub(super) fn stays(&self, seq: u64) -> bool {
        self.skips(seq)
            && [false, true]
                .iter()
                .any(|&second| self.is_free((seq, second)))
    }
    /// Whether this name of an effect is not compared with the disk.
    pub(super) fn is_free(&self, side: Side) -> bool {
        self.free.contains(&side)
    }
    /// Whether a thing with this last name is not compared.
    pub(super) fn is_quiet(&self, name: &str) -> bool {
        self.quiet.contains(name)
    }
    pub(super) fn files(&self) -> &HashSet<Inode> {
        &self.files
    }
    pub(super) fn drops(&self, seq: u64) -> bool {
        self.dropped.contains(&seq)
    }
    pub(super) fn copies(&self, seq: u64) -> bool {
        self.copied.contains(&seq)
    }

    /// For a resume: the file of the skipped effect `e` is at the name that
    /// `e` gave it. Only an undo of an older Saqta puts it there. It reversed
    /// the later steps of this file, so this one goes on with the others.
    pub(super) fn returned(&self, e: &Effect, state: &dyn Fn(&Path) -> Option<State>) -> bool {
        let name = name_after(e);
        let file = self.skipped.get(&e.seq).and_then(Option::as_ref);
        file.is_some_and(|file| {
            journal::path(name)
                .ok()
                .and_then(|path| state(&path))
                .is_some_and(|now| now.same_inode(file))
        })
    }

    /// How many of the objects that the command added are there.
    pub(super) fn count(&self, there: &dyn Fn(&Path) -> bool) -> usize {
        self.objects
            .iter()
            .filter(|(added, last)| there(last) || added != last && there(added))
            .count()
    }

    /// What an undo says about them.
    pub(super) fn message(count: usize, dry_run: bool) -> Option<String> {
        let left = if dry_run { "would leave" } else { "left" };
        match count {
            0 => None,
            1 => Some(format!(
                "{left} 1 new git object in place: a commit may need it"
            )),
            _ => Some(format!(
                "{left} {count} new git objects in place: a commit may need them"
            )),
        }
    }
}

/// The name that the thing of `e` had after it.
pub(super) fn name_after(e: &Effect) -> &String {
    if e.op == "rename" { &e.path2 } else { &e.path }
}

/// The names that undos of commands after `id` left in repositories. They
/// are nobody's newer work.
pub(super) fn left_by_later_undos(home: &Path, id: u64) -> HashSet<PathBuf> {
    let mut names = HashSet::new();
    let Ok(entries) = fs::read_dir(home.join("cmd")) else {
        return names;
    };
    for later in entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u64>().ok())
        .filter(|&later| later > id)
    {
        let folder = home.join("cmd").join(later.to_string());
        if !folder.join("undone").exists() {
            continue;
        }
        let (Ok(other), Ok(posts)) = (others::read(home, later), journal::post_states(&folder))
        else {
            continue;
        };
        let effects = other.applied.iter().filter(|e| !e.note.lookup_failed);
        let leave = Leave::from(effects, HashSet::new(), &posts.known);
        names.extend(leave.quiet.iter().filter_map(|name| {
            let path = journal::path(name).ok()?;
            place(&path).map(|_| path)
        }));
    }
    names
}

/// The calls of a command that never ended whose outcome nobody saw: the last
/// one of each process. The others were seen when the process made its next.
fn unsure(effects: &[Effect], outcomes: &BTreeMap<u64, bool>) -> HashSet<u64> {
    let mut last: HashMap<u32, (u64, Option<u64>)> = HashMap::new();
    let mut previous: Option<&Effect> = None;
    for e in effects {
        // A call that replaces a file has two effects.
        let replaced = previous
            .filter(|before| e.op == "rename" && before.pid == e.pid && before.path == e.path2);
        last.insert(e.pid, (e.seq, replaced.map(|before| before.seq)));
        previous = Some(e);
    }
    last.into_values()
        .flat_map(|(seq, replaced)| std::iter::once(seq).chain(replaced))
        .filter(|seq| !outcomes.contains_key(seq))
        .collect()
}

/// The folder `objects` that `path`, a name inside it, is in.
fn objects_folder(path: &Path, place: Place) -> Option<&Path> {
    let folder = path.parent()?;
    match place {
        Place::Object | Place::Inside => folder.parent(),
        Place::Folder | Place::Packs => Some(folder),
    }
}

impl<'r> Walk<'r, '_> {
    /// The place at `path`, unless the command made the repository. The
    /// nearest folder that it made or moved says so: a repository from
    /// before stays one in a new folder.
    fn place(&self, path: &Path) -> Option<Place> {
        let place = place(path)?;
        let objects = objects_folder(path, place)?;
        let folder = self
            .tree
            .above(&objects.join("name"))
            .find_map(|there| there.0);
        folder
            .is_none_or(|folder| !self.things[folder].made)
            .then_some(place)
    }

    /// The thing at `path`, which is one from before when nothing says that
    /// the command made it.
    fn thing(&mut self, path: &Path) -> usize {
        if let Some(thing) = self.tree.at(path).0 {
            return thing;
        }
        self.things.push(Thing {
            added: path.to_owned(),
            ..Thing::default()
        });
        self.things.len() - 1
    }

    /// Nothing is at `path` any more, or something else.
    fn gone(&mut self, path: &Path) {
        if let Some(thing) = self.tree.at(path).0.take() {
            self.things[thing].gone = true;
        }
    }

    /// Whether the states after the command show that this call happened.
    fn shown(&self, e: &Effect) -> bool {
        let there = |name: &String| self.posts.get(name).map(Option::as_ref);
        match e.op.as_str() {
            "create" => matches!(there(&e.path), Some(Some(_))),
            "delete" | "rmdir" => matches!(there(&e.path), Some(None)),
            "rename" => there(&e.path2)
                .flatten()
                .zip(e.note.before.as_ref())
                .is_some_and(|(now, moved)| (now.dev, now.ino) == (moved.dev, moved.ino)),
            _ => false,
        }
    }

    fn step(&mut self, e: &'r Effect, path: &Path, path2: &Path) {
        let (here, there) = (self.place(path), self.place(path2));
        let named = |place| matches!(place, Some(Place::Object | Place::Folder));
        let inside = |place| named(place) || place == Some(Place::Inside);
        let (first, second) = ((e.seq, false), (e.seq, true));
        let before = e.note.before.as_ref();
        let unsure = self.unsure.contains(&e.seq) && !self.shown(e);
        let step = |did, placed, before| Step {
            seq: e.seq,
            did,
            before,
            placed,
            unsure,
        };
        match e.op.as_str() {
            "create" => {
                let step = step(Did::Named, named(here), None);
                if inside(here) {
                    self.leave.free.insert(first);
                }
                self.gone(path);
                self.things.push(Thing {
                    made: true,
                    new: e.flags & libc::O_CREAT as u64 != 0,
                    added: path.to_owned(),
                    steps: vec![step],
                    gone: false,
                });
                self.tree.at(path).0 = Some(self.things.len() - 1);
            }
            "delete" | "rmdir" => {
                let step = step(Did::Removed, false, before);
                if inside(here) {
                    self.leave.free.insert(first);
                }
                if let Some(thing) = self.tree.at(path).0 {
                    self.things[thing].steps.push(step);
                }
                self.gone(path);
            }
            "rename" if !path.starts_with(path2) && !path2.starts_with(path) => {
                let mut step = step(Did::Named, named(there), before);
                let thing = self.thing(path);
                let made = self.things[thing].made;
                step.placed &= made;
                if inside(here) {
                    self.leave.free.insert(first);
                }
                if made {
                    self.leave.own.insert(first);
                    if inside(there) {
                        self.leave.free.insert(second);
                    }
                    if step.placed {
                        self.things[thing].added = path2.to_owned();
                    }
                } else if there == Some(Place::Object)
                    && before.is_some_and(|before| !before.directory())
                {
                    self.leave.copied.insert(e.seq);
                }
                self.things[thing].steps.push(step);
                self.gone(path2);
                self.tree.moved(path, path2, false);
                self.tree.at(path).0 = None;
                self.tree.at(path2).0 = Some(thing);
            }
            "exchange" if !path.starts_with(path2) && !path2.starts_with(path) => {
                let steps = [before, e.note.before2.as_ref()]
                    .map(|before| step(Did::Exchanged, false, before));
                let things = [self.thing(path), self.thing(path2)];
                for ((thing, step), side) in things.into_iter().zip(steps).zip([first, second]) {
                    if self.things[thing].made {
                        self.leave.own.insert(side);
                    }
                    self.things[thing].steps.push(step);
                }
                self.tree.moved(path, path2, true);
                self.tree.at(path).0 = Some(things[1]);
                self.tree.at(path2).0 = Some(things[0]);
            }
            _ => {
                for path in [path, path2] {
                    if path.as_os_str().is_empty() {
                        continue;
                    }
                    if let Some(thing) = self.tree.at(path).0 {
                        let mut step = step(Did::Other, false, before);
                        // A rename that Saqta could not follow.
                        step.unsure |= !path2.as_os_str().is_empty();
                        self.things[thing].steps.push(step);
                    }
                }
            }
        }
    }

    fn finish(mut self) -> Leave {
        let last: HashMap<PathBuf, usize> = mem::take(&mut self.tree)
            .into_marks()
            .into_iter()
            .map(|(path, there)| (path, there.0.unwrap_or(usize::MAX)))
            .collect();
        for (path, &thing) in &last {
            // An expired entry doesn't say any more that it was a deletion.
            if matches!(self.posts.get(&journal::display(path)), Some(None))
                && let Some(thing) = self.things.get_mut(thing)
            {
                thing.gone = true;
            }
        }
        self.at_the_end(&last);
        let files = NewFiles::of(&self.things, &last, self.posts);
        for thing in self.things.iter().filter(|thing| thing.made) {
            self.leave.decide(thing, &files);
        }
        for (path, thing) in last {
            let thing = self.things.get(thing);
            // Where nobody saw what a call did, everything is compared.
            if let Some(thing) = thing.filter(|thing| {
                thing.made && !thing.gone && !thing.steps.iter().any(|step| step.unsure)
            }) {
                let did = |did| thing.steps.iter().any(|step| step.did == did);
                let made = Made {
                    effects: thing.steps.iter().map(|step| step.seq).collect(),
                    alone: files.has(thing) && !did(Did::Exchanged),
                    written: did(Did::Other),
                };
                self.leave.made.insert(path, made);
            }
        }
        self.leave
    }

    /// The names inside the objects of repositories from before.
    fn at_the_end(&mut self, last: &HashMap<PathBuf, usize>) {
        let mut packs = HashSet::new();
        let mut folders = Vec::new();
        for (path, &at) in last {
            let Some(place) = place(path) else {
                continue;
            };
            let made = |path: &Path| {
                let thing = self.things.get(*last.get(path)?);
                thing.map(|thing| thing.made)
            };
            let repository = objects_folder(path, place)
                .into_iter()
                .flat_map(Path::ancestors)
                .find_map(made);
            if repository == Some(true) {
                continue;
            }
            let thing = self.things.get(at);
            if place == Place::Packs {
                folders.push((path, at));
                continue;
            }
            if thing.is_none_or(|thing| thing.made) {
                self.leave.quiet.insert(journal::display(path));
            }
            if let Some(thing) = thing.filter(|thing| {
                place == Place::Object
                    && !thing.gone
                    && (thing.made
                        || (thing.steps.last())
                            .is_some_and(|step| self.leave.copied.contains(&step.seq)))
            }) {
                packs.extend(path.parent());
                let state = self.posts.get(&journal::display(path));
                self.leave
                    .files
                    .extend(state.into_iter().flatten().map(names::inode));
                self.leave.objects.push((thing.added.clone(), path.clone()));
            }
        }
        // The folder of the packs stays when a new pack is in it.
        for (path, at) in folders {
            if let Some(thing) = self.things.get_mut(at)
                && thing.made
                && packs.contains(path.as_path())
            {
                self.leave.quiet.insert(journal::display(path));
                for step in &mut thing.steps {
                    step.placed = step.did == Did::Named;
                }
            }
        }
    }
}

/// The files that the command certainly made itself, by their inodes.
struct NewFiles<'a>(HashMap<Inode, Vec<&'a State>>);

impl<'a> NewFiles<'a> {
    fn of(things: &[Thing<'a>], last: &HashMap<PathBuf, usize>, posts: &'a Posts) -> Self {
        let mut found = Self(HashMap::new());
        let new = things.iter().filter(|thing| thing.new);
        let seen = new.flat_map(|thing| thing.steps.iter().filter_map(|step| step.before));
        let left = last
            .iter()
            .filter(|(_, thing)| things.get(**thing).is_some_and(|thing| thing.new))
            .filter_map(|(path, _)| posts.get(&journal::display(path))?.as_ref());
        for state in seen.chain(left) {
            found.0.entry(names::inode(state)).or_default().push(state);
        }
        found
    }

    /// Whether this is a file, and its content is not that of a file from
    /// before the command, which can have another name.
    fn has(&self, thing: &Thing<'_>) -> bool {
        let kind = |state: &State| state.mode & libc::S_IFMT;
        let mut seen = thing.steps.iter().filter_map(|step| step.before);
        thing.new
            || seen.any(|state| match kind(state) {
                libc::S_IFDIR => false,
                libc::S_IFREG => self
                    .0
                    .get(&names::inode(state))
                    .is_some_and(|files| files.iter().any(|file| file.same_inode(state))),
                _ => true,
            })
    }
}

impl Leave {
    /// Decide about one thing that the command made.
    fn decide(&mut self, thing: &Thing<'_>, files: &NewFiles<'_>) {
        let steps = &thing.steps;
        let passed = thing.gone && !steps.iter().any(|step| step.unsure) && files.has(thing);
        if passed {
            self.skip(steps, |_, _| true);
            return;
        }
        let Some(placed) = steps.iter().rposition(|step| step.placed && !step.unsure) else {
            // Nobody saw whether it got the name of an object. What is
            // there is one, whoever put it there.
            self.skip(steps, |_, step| step.placed);
            return;
        };
        let content = |step: &Step<'_>| step.did == Did::Other;
        let next = steps[placed + 1..].iter().find(|step| !content(step));
        match next.map(|step| step.did) {
            // Another name of a file from before, which was changed through
            // this one: its kept versions repair that file.
            Some(Did::Removed) if steps.iter().any(content) => return,
            Some(Did::Removed) => {
                self.skip(steps, |_, step| !step.unsure);
                return;
            }
            Some(Did::Named) => self.dropped.extend(next.map(|step| step.seq)),
            Some(_) | None => {}
        }
        let stays = next.is_none();
        self.skip(steps, |at, step| {
            at <= placed || step.placed || stays && content(step)
        });
    }

    fn skip(&mut self, steps: &[Step<'_>], which: impl Fn(usize, &Step<'_>) -> bool) {
        // Backwards, with the state before the step that comes after.
        let mut after: Option<&State> = None;
        for (at, step) in steps.iter().enumerate().rev() {
            if step.did != Did::Exchanged && which(at, step) {
                self.skipped.insert(step.seq, after.cloned());
            }
            if step.did != Did::Other {
                after = step.before;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use names::tests::{effect_named, state};

    const X: &str = "/p/.git/objects/01/23456789abcdef0123456789abcdef01234567";
    const TEMP: &str = "/p/.git/objects/01/tmp_obj_a";

    fn file(n: u64) -> State {
        let mut file = state(n);
        file.incarnation.birth = Some((1, 1));
        file
    }

    /// `(op, path, path2, the file)`. An `open` is a create that can only
    /// have made a new file.
    type Call<'a> = (&'a str, &'a str, &'a str, u64);

    fn effects(calls: &[Call<'_>]) -> Vec<Effect> {
        let numbered = calls.iter().zip(1..);
        numbered
            .map(|(&(op, path, path2, n), seq)| {
                let made = if op == "open" { "create" } else { op };
                let mut e = effect_named(made, path, path2);
                e.seq = seq;
                e.flags = if op == "open" {
                    libc::O_CREAT as u64
                } else {
                    0
                };
                if made != "create" {
                    e.note.before = Some(file(n));
                }
                e
            })
            .collect()
    }

    fn skipped(effects: &[Effect], unsure: &[u64], posts: &Posts) -> Vec<u64> {
        let leave = Leave::from(effects.iter(), unsure.iter().copied().collect(), posts);
        let mut skipped: Vec<u64> = leave.skipped.into_keys().collect();
        skipped.sort_unstable();
        skipped
    }

    #[test]
    fn places_need_a_git_folder() {
        for (name, expected) in [
            (X, Some(Place::Object)),
            (TEMP, Some(Place::Inside)),
            ("/p/.git/objects/01", Some(Place::Folder)),
            ("/p/.git/modules/m/objects/fe", Some(Place::Folder)),
            ("/p/.git/objects/pack", Some(Place::Packs)),
            ("/p/.git/objects/info", None),
            ("/p/.git/objects/pack/multi-pack-index", None),
            ("/p/.git/refs/01", None),
            (&X.replace(".git", "bare.git"), None),
        ] {
            assert_eq!(place(Path::new(name)), expected, "{name}");
        }
    }

    #[test]
    fn an_object_stays_and_its_temporary_name_needs_nothing() {
        let add: [Call<'_>; 4] = [
            ("create", "/p/.git/objects/01", "", 0),
            ("open", TEMP, "", 0),
            ("create", X, "", 0),
            ("delete", TEMP, "", 7),
        ];
        assert_eq!(skipped(&effects(&add), &[], &Posts::new()), [1, 2, 3, 4]);
        // In a repository that the command made, only the temporary name.
        let mut made = vec![("create", "/p/.git/objects", "", 0)];
        made.extend(add);
        assert_eq!(skipped(&effects(&made), &[], &Posts::new()), [3, 5]);
        // One from before in a new folder.
        let mut moved = vec![("create", "/p", "", 0), ("rename", "/q", "/p/.git", 1)];
        moved.extend(add);
        assert_eq!(skipped(&effects(&moved), &[], &Posts::new()), [3, 4, 5, 6]);
    }

    #[test]
    fn the_steps_before_a_rename_to_an_object_stay_too() {
        let calls = [
            ("open", "/p/.git/a", "", 0),
            ("modify", "/p/.git/a", "", 7),
            ("rename", "/p/.git/a", "/p/.git/b", 7),
            ("rename", "/p/.git/b", X, 7),
        ];
        assert_eq!(skipped(&effects(&calls), &[], &Posts::new()), [1, 2, 3, 4]);
        // Nobody saw the last call. The states say whether it happened.
        let not_there = Posts::from([(X.to_owned(), None)]);
        assert_eq!(skipped(&effects(&calls), &[4], &not_there), [4]);
        let there = Posts::from([(X.to_owned(), Some(file(7)))]);
        assert_eq!(skipped(&effects(&calls), &[4], &there), [1, 2, 3, 4]);
        // A file from before gets its name back.
        assert_eq!(skipped(&effects(&calls[3..]), &[], &there), [0; 0]);
    }

    #[test]
    fn a_file_that_can_be_from_before_keeps_its_steps() {
        let link: [Call<'_>; 3] = [
            ("create", "/p/a", "", 0),
            ("modify", "/p/a", "", 7),
            ("delete", "/p/a", "", 7),
        ];
        assert_eq!(skipped(&effects(&link), &[], &Posts::new()), [0; 0]);
        // Another name of a file that the command made.
        let mut both = vec![("open", "/p/b", "", 0), ("modify", "/p/b", "", 7)];
        both.extend(link);
        assert_eq!(skipped(&effects(&both), &[], &Posts::new()), [3, 4, 5]);
        // A deletion that nobody saw can have failed.
        let new = [("open", "/p/b", "", 0), ("delete", "/p/b", "", 7)];
        assert_eq!(skipped(&effects(&new), &[2], &Posts::new()), [0; 0]);
        assert_eq!(skipped(&effects(&new), &[], &Posts::new()), [1, 2]);
    }

    #[test]
    fn only_the_last_call_of_a_process_is_unsure() {
        let mut effects = effects(&[
            ("open", "/p/a", "", 0),
            ("open", "/p/t", "", 0),
            ("delete", "/p/a", "", 1),
            ("rename", "/p/t", "/p/a", 2),
            ("open", "/p/c", "", 0),
        ]);
        effects[4].pid = 5;
        let found = unsure(&effects, &BTreeMap::new());
        assert_eq!(found, HashSet::from([3, 4, 5]));
        let found = unsure(&effects, &BTreeMap::from([(5, true)]));
        assert_eq!(found, HashSet::from([3, 4]));
    }
}
