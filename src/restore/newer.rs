//! What is newer than a command (decision 0074): everything that a person,
//! another program or a later command that is not undone did after it ended.
//! A plain undo refuses over it before it changes anything.
//!
//! Each thing that the command touched is looked at under the name that it
//! has when the command is over (`finals`). It counts as unchanged when it is
//! as the command left it, or for a folder, as an undo or a hold left that
//! same folder since. A folder that the command made may hold nothing else
//! than what the command put there. A release puts whole folders in place:
//! everything below them is compared (`below`).
use super::{objects::Leave, stands::Stands, *};
use crate::finals::{self, Left, Side};

type Posts = BTreeMap<String, Option<State>>;

/// What the record of a command says beyond its effects and states.
#[derive(Default)]
pub struct Ended {
    /// Paths of a command that never ended whose state was only read later:
    /// someone may have changed them before that.
    pub late: BTreeSet<String>,
    /// Other names that are the command's own.
    pub own: HashSet<PathBuf>,
    /// The held command, when this one is its release.
    pub release: Option<u64>,
    /// Files of a Claude Code edit that nobody reported.
    pub unreported: Vec<String>,
}

/// Something that the command touched, or a name that it left empty.
pub(super) struct Thing {
    /// Where it was when the command ended, as in the records.
    pub(super) name: String,
    path: PathBuf,
    left: Kind,
    /// Its state before the command moved or removed it.
    was: Option<State>,
    /// The last effect that named it.
    last: Side,
    /// Something from before the command had this name.
    older: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// It was there and stayed.
    Kept,
    Made,
    Moved,
    /// Nothing is there.
    Gone,
}

/// The effects that did something, or may have.
pub(super) fn happened(r: &journal::Record) -> impl DoubleEndedIterator<Item = &Effect> {
    r.effects.iter().filter(|e| {
        e.op != "blocked" && !e.note.lookup_failed && r.outcomes.get(&e.seq) != Some(&false)
    })
}

/// Where the things that the command touched are when it is over.
pub(super) fn things(r: &journal::Record) -> Vec<Thing> {
    finals::ends(happened(r))
        .into_iter()
        .map(|(path, end)| {
            let (left, was) = match end.left {
                Left::Unknown => (Kind::Kept, None),
                Left::Made => (Kind::Made, None),
                Left::Moved(was) => (Kind::Moved, was),
                Left::Empty(was) => (Kind::Gone, was),
            };
            Thing {
                name: journal::display(&path),
                path,
                left,
                was: was.cloned(),
                last: end.last,
                older: end.older != Some(false),
            }
        })
        .collect()
}

/// What the command made at names that were free before it, and that someone
/// has removed since. Nobody's work is at such a name, and the undo would have
/// emptied it.
#[derive(Default)]
pub(super) struct Gone {
    /// The names, as they are now.
    names: HashSet<PathBuf>,
    /// The folders that the command made and that such a name is in.
    folders: HashSet<PathBuf>,
    /// The effects on these things: nothing is left for them to do.
    pub(super) effects: BTreeSet<u64>,
    /// Those that the undo leaves out. It goes through the others: something
    /// that is still there can have come through a folder that is gone.
    pub(super) left_out: BTreeSet<u64>,
}

impl Gone {
    pub(super) fn of(
        root: i32,
        things: &[Thing],
        places: &BTreeMap<String, String>,
        leave: &Leave,
    ) -> Self {
        let place = |thing: &Thing| match places.get(&thing.name) {
            Some(place) => journal::path(place).unwrap_or_else(|_| thing.path.clone()),
            None => thing.path.clone(),
        };
        let mut gone = Self::default();
        for thing in things.iter().filter(|thing| {
            thing.left == Kind::Made && !thing.older && !leave.is_quiet(&thing.name)
        }) {
            let (Some(made), path) = (leave.made(&thing.path), place(thing)) else {
                continue;
            };
            // What was written through a link has to go back to the file.
            if !made.alone && made.written || !matches!(current_secure(root, &path), Ok(None)) {
                continue;
            }
            gone.effects.extend(&made.effects);
            if made.alone {
                gone.left_out.extend(&made.effects);
            }
            gone.names.insert(path);
        }
        let around: HashSet<&Path> = gone.names.iter().filter_map(|path| path.parent()).collect();
        gone.folders = (things.iter())
            .filter(|thing| thing.left == Kind::Made)
            .map(place)
            .filter(|path| around.contains(path.as_path()))
            .collect();
        gone
    }

    pub(super) fn has(&self, path: &Path) -> bool {
        self.names.contains(path)
    }

    /// Whether something is missing in this folder, which the command made.
    /// What else is in it says whether someone worked there.
    pub(super) fn is_from(&self, path: &Path) -> bool {
        self.folders.contains(path)
    }
}

/// The folders that an undo puts something back into and that are gone,
/// each by the name that it should have now. Undo brings a folder back that
/// the command removed or moved away, also when the command then put something
/// else there. It doesn't bring back one that someone else removed.
pub(super) fn missing_folders(
    root: i32,
    things: &[Thing],
    places: &BTreeMap<String, String>,
    leave: &Leave,
    gone: &Gone,
) -> Vec<String> {
    let emptied: HashSet<&Path> = (things.iter())
        .filter(|thing| thing.left == Kind::Gone)
        .map(|thing| thing.path.as_path())
        .collect();
    let place = |thing: &Thing| match places.get(&thing.name).map(|place| journal::path(place)) {
        Some(Ok(place)) => place,
        _ => thing.path.clone(),
    };
    let put: HashSet<PathBuf> = (things.iter())
        .filter(|thing| matches!(thing.left, Kind::Made | Kind::Moved))
        .map(place)
        .collect();
    let mut looked = HashSet::new();
    let mut missing = HashSet::new();
    for thing in things.iter().filter(|thing| thing.left == Kind::Gone) {
        let left = leave.skips(thing.last.0) || leave.is_free(thing.last);
        if left || (thing.path.ancestors().skip(1)).any(|above| emptied.contains(above)) {
            continue;
        }
        let path = place(thing);
        let Some(folder) = path.parent().map(Path::to_owned) else {
            continue;
        };
        if looked.insert(folder.clone()) && parent_missing(root, &path) {
            // With several, the one that all the others were in.
            let top = (folder.ancestors())
                .take_while(|folder| parent_missing(root, folder))
                .last()
                .and_then(Path::parent)
                .unwrap_or(&folder);
            // `Check::newer` compares what the command put there.
            let there = || matches!(current_unfollowed(root, top), Ok(Some(_)));
            // The undo makes such a folder again, for what came through it.
            if !gone.has(top) && !(put.contains(top) && there()) {
                missing.insert(journal::display(top));
            }
        }
    }
    missing.into_iter().collect()
}

/// Every name that something of the command's own had.
pub(super) fn made_names(r: &journal::Record) -> HashSet<PathBuf> {
    let mut names = HashSet::new();
    for e in applied_effects(r) {
        let (Ok(path), Ok(path2)) = (journal::path(&e.path), journal::path(&e.path2)) else {
            continue;
        };
        match e.op.as_str() {
            "create" => {
                names.insert(path);
            }
            "rename" if names.contains(&path) => {
                names.insert(path2);
            }
            _ => {}
        }
    }
    names
}

/// The names of these things.
pub(super) fn own_names(r: &journal::Record) -> HashSet<PathBuf> {
    things(r).into_iter().map(|thing| thing.path).collect()
}

/// The last name of each effect's thing.
pub(super) fn last_names(r: &journal::Record) -> HashMap<Side, String> {
    finals::ends(happened(r))
        .into_iter()
        .map(|(path, end)| (end.last, journal::display(&path)))
        .collect()
}

/// `r` is a command without the effects that its hold took back. Those that
/// are left can have moved things that a taken back rename moved again. The
/// states were recorded at the names of then (`last`): find each one, unless
/// the hold recorded the thing itself.
pub(super) fn after_hold(
    r: &journal::Record,
    last: &HashMap<Side, String>,
    restored: &Posts,
    posts: &mut Posts,
) {
    let mut found = Vec::new();
    for (path, end) in finals::ends(happened(r)) {
        let name = journal::display(&path);
        if let Some(state) = restored.get(&name) {
            found.push((name, state.clone()));
        } else if let Some(state) = last
            .get(&end.last)
            .filter(|then| **then != name)
            .and_then(|then| posts.get(then))
        {
            found.push((name, state.clone()));
        }
    }
    posts.extend(found);
}

/// Parents of the names that the command's things had before it ran, which
/// are the names that they have after its undo.
pub(super) fn parents_after_undo(r: &journal::Record, parents: &mut HashSet<PathBuf>) {
    for path in finals::before(applied_effects(r)) {
        add_folders(path.parent(), parents);
    }
}

/// Add `folder` and all above it.
pub(super) fn add_folders(folder: Option<&Path>, folders: &mut HashSet<PathBuf>) {
    for folder in folder.into_iter().flat_map(Path::ancestors) {
        if !folders.insert(folder.to_owned()) {
            break;
        }
    }
}

/// The same version, whatever file or folder it is.
pub(super) fn same_version(a: &State, b: &State) -> bool {
    (a.mode, a.size, a.mtime, a.mtime_ns) == (b.mode, b.size, b.mtime, b.mtime_ns)
}

/// A file that git names by its content, and never writes again. It only sets
/// its time, also through a hard link: a clone shares these files.
pub(super) fn is_git_object(path: &Path) -> bool {
    let hex = |text: &str, lengths: [usize; 2]| {
        lengths.contains(&text.len()) && text.bytes().all(|b| b.is_ascii_hexdigit())
    };
    let mut names = path.iter().rev().map(std::ffi::OsStr::to_str);
    let (Some(Some(name)), Some(Some(folder)), Some(Some("objects"))) =
        (names.next(), names.next(), names.next())
    else {
        return false;
    };
    let pack = |name: &str| {
        let hash = name.strip_prefix("pack-")?.split_once('.')?.0;
        Some(hex(hash, [40, 64]))
    };
    hex(folder, [2, 2]) && hex(name, [38, 62]) || folder == "pack" && pack(name) == Some(true)
}

/// Whether only the time of a file changed.
fn same_object(left: Option<&State>, now: Option<&State>) -> bool {
    left.zip(now).is_some_and(|(left, now)| {
        left.same_inode(now) && (left.mode, left.size) == (now.mode, now.size)
    })
}

/// The last effect of a command: its end, as far as the record of one that
/// never ended can say.
pub(super) fn last_ns(r: &journal::Record) -> u64 {
    let last = r.effects.iter().map(|e| e.time_ns).max();
    last.unwrap_or(r.meta.start_ns)
}

/// Whether a time is later than `end_ns`, with the slack of decision 0045:
/// file times come from a coarse clock.
fn later(sec: i64, ns: i128, end_ns: u64) -> bool {
    i128::from(sec) * 1_000_000_000 + ns > i128::from(end_ns) + crate::rotation::BIRTH_SLACK_NS
}

/// Whether the last change of `state` is later than `end_ns`.
pub(super) fn changed_after(state: &State, end_ns: u64) -> bool {
    later(state.mtime, i128::from(state.mtime_ns), end_ns)
}

/// What the check asks beyond the states that the command left.
pub(super) struct Store<'a> {
    pub(super) home: &'a Path,
    /// What earlier undos and holds left at a name.
    pub(super) observations: &'a Posts,
    pub(super) stands: &'a Stands,
    /// What this undo leaves as it is, so nobody has to compare it.
    pub(super) leave: &'a Leave,
}

/// What a plain undo compares the project with.
pub(super) struct Check<'a> {
    pub(super) root: i32,
    pub(super) posts: &'a Posts,
    late: &'a BTreeSet<String>,
    store: Store<'a>,
    /// Changes after this are newer where no state is recorded: the end of
    /// the command, or its last effect when it never ended.
    end_ns: u64,
    /// The names that the command's things have now.
    own: HashSet<PathBuf>,
    id: u64,
    release: bool,
    /// What the undos of later commands left. Read when it is first needed.
    left: std::cell::OnceCell<HashSet<PathBuf>>,
}

impl<'a> Check<'a> {
    pub(super) fn new(
        root: i32,
        r: &journal::Record,
        posts: &'a Posts,
        ended: &'a Ended,
        store: Store<'a>,
    ) -> Self {
        Self {
            root,
            posts,
            late: &ended.late,
            store,
            end_ns: r.end_ns.unwrap_or_else(|| last_ns(r)),
            own: ended.own.clone(),
            id: r.meta.id,
            release: ended.release.is_some(),
            left: std::cell::OnceCell::new(),
        }
    }

    /// Whether what is at `name` now is what the command left there.
    pub(super) fn unchanged(&self, name: &str, left: Option<&State>, now: Option<&State>) -> bool {
        match (left, now) {
            (Some(left), Some(now)) if left.directory() && now.directory() => {
                // An observation says nothing about a folder from before it,
                // and nothing at all about another folder at the name.
                // What is below a folder of a release decides (`below`).
                self.release && self.same_folder(Some(left), Some(now))
                    || self.as_left(name, left, now)
            }
            _ if same_post(left, now) => true,
            // Only these need a look at the name.
            _ => journal::path(name).is_ok_and(|path| {
                objects::is_object(&path)
                    && (same_object(left, now)
                        || left.is_some() && now.is_some() && self.left(&path))
            }),
        }
    }

    /// Whether nothing was added to a folder or taken out of it.
    fn as_left(&self, name: &str, left: &State, now: &State) -> bool {
        self.store.stands.leads(now, left)
            && (same_version(left, now)
                || self.store.observations.get(name).and_then(Option::as_ref) == Some(now))
    }

    /// Whether the undo of a later command left this name in a repository.
    pub(super) fn left(&self, path: &Path) -> bool {
        self.left
            .get_or_init(|| objects::left_by_later_undos(self.store.home, self.id))
            .contains(path)
    }

    /// Whether only the time of a folder changed. What is in it decides: a
    /// folder that the command made is listed, and any other one takes what
    /// is in it along.
    pub(super) fn same_folder(&self, left: Option<&State>, now: Option<&State>) -> bool {
        left.zip(now).is_some_and(|(left, now)| {
            left.directory() && left.mode == now.mode && self.store.stands.leads(now, left)
        })
    }

    /// The names of what is newer than the command, among `things` and in
    /// the folders that the command made. `compared` says which names the
    /// caller compares with the recorded state itself.
    pub(super) fn newer(
        mut self,
        things: &[Thing],
        places: &BTreeMap<String, String>,
        gone: &Gone,
        compared: &dyn Fn(&str) -> bool,
    ) -> Vec<String> {
        let now_at = |thing: &Thing| match places.get(&thing.name) {
            Some(place) => journal::path(place).unwrap_or_else(|_| thing.path.clone()),
            None => thing.path.clone(),
        };
        let paths: Vec<PathBuf> = things.iter().map(now_at).collect();
        self.own.extend(paths.iter().cloned());
        let mut newer = Vec::new();
        for (thing, path) in things.iter().zip(&paths) {
            if self.store.leave.is_quiet(&thing.name) || gone.has(path) {
                continue;
            }
            let name = journal::display(path);
            let recorded = self.posts.get(&name);
            let proven = recorded.is_some() && !self.late.contains(&name);
            if self.release
                && let Some(left) = recorded.and_then(Option::as_ref)
                && let Ok(Some(now)) = current_unfollowed(self.root, path)
                && self.same_folder(Some(left), Some(&now))
            {
                let as_left = self.as_left(&name, left, &now);
                self.below(&thing.name, path, as_left, &mut newer);
                continue;
            }
            // The caller has compared a file already, and that is all.
            if proven && thing.left != Kind::Made && compared(&name) {
                continue;
            }
            let Ok(now) = current_unfollowed(self.root, path) else {
                // The caller says what to do when it can't read its names.
                if !compared(&name) {
                    newer.push(name);
                }
                continue;
            };
            let changed = recorded.is_some_and(|left| {
                let (left, now) = (left.as_ref(), now.as_ref());
                !compared(&name)
                    && !self.unchanged(&name, left, now)
                    && !self.same_folder(left, now)
                    && !(is_git_object(path) && same_object(left, now))
            });
            if changed || !proven && now.as_ref().is_some_and(|now| self.is_later(thing, now)) {
                newer.push(name.clone());
            }
            let Some(now) = now.filter(State::directory) else {
                continue;
            };
            let exact = proven
                && recorded.into_iter().flatten().any(|left| {
                    same_version(left, &now) && stands::Folder::of(left) == stands::Folder::of(&now)
                });
            if thing.left == Kind::Made && !exact {
                self.foreign(path, &mut newer);
            }
        }
        newer
    }

    /// For a thing whose state at the end of the command nobody recorded:
    /// whether what is there now is newer.
    fn is_later(&self, thing: &Thing, now: &State) -> bool {
        let changed = changed_after(now, self.end_ns);
        if thing.left == Kind::Gone {
            // The call may not have happened: then it is still there.
            let still_there = thing.was.as_ref().is_some_and(|was| {
                was.directory() == now.directory() && self.store.stands.leads(now, was)
            });
            return !still_there || changed && !now.directory();
        }
        if !now.directory() {
            return changed;
        }
        self.came_later(now)
            || thing.left == Kind::Moved
                && thing
                    .was
                    .as_ref()
                    .is_some_and(|was| !self.store.stands.leads(now, was))
    }

    /// Whether a file changed after the command ended, or a folder was made
    /// that stands for no older one.
    pub(super) fn came_later(&self, now: &State) -> bool {
        if !now.directory() {
            return changed_after(now, self.end_ns);
        }
        let born = now.incarnation.birth;
        born.is_some_and(|(sec, ns)| later(sec, i128::from(ns), self.end_ns))
            && !self.store.stands.has(now)
    }
    /// Whether a time is later than the end of the command.
    pub(super) fn after(&self, (sec, ns): (i64, i64)) -> bool {
        later(sec, i128::from(ns), self.end_ns)
    }

    /// The names in a folder that the command made and did not put there.
    fn foreign(&self, folder: &Path, newer: &mut Vec<String>) {
        let list = || -> io::Result<Vec<PathBuf>> {
            let open = journal::open_folder(self.root, folder)?;
            fs::read_dir(format!("/proc/self/fd/{}", open.as_raw_fd()))?
                .map(|entry| Ok(folder.join(entry?.file_name())))
                .collect()
        };
        let found = list();
        match found {
            Ok(found) => newer.extend(
                found
                    .iter()
                    .filter(|path| !self.own.contains(*path) && !self.left(path))
                    .map(|path| journal::display(path)),
            ),
            // What can't be read may hold anything.
            Err(_) => newer.push(journal::display(folder)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_objects_are_told_by_their_whole_name() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        let object = |folder: &str, name: &str| {
            is_git_object(Path::new(&format!("/p/.git/{folder}/{name}")))
        };
        assert!(object("objects/01", &hash[2..]));
        assert!(object("objects/pack", &format!("pack-{hash}.idx")));
        for (folder, name) in [
            ("objects/01", hash),
            ("objects/zz", &hash[2..]),
            ("object/01", &hash[2..]),
            ("objects/pack", hash),
            ("objects/pack", "pack-mine.idx"),
            ("objects/info", "packs"),
        ] {
            assert!(!object(folder, name), "{folder}/{name}");
        }
    }
}
