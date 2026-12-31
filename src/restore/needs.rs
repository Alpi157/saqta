//! The files of git that can't come back (decision 0075).
//!
//! Git deletes objects that nothing names. A command can take the last name
//! away, and then `git prune` or `git gc` the object. An undo that brought the
//! name back would break the repository. So before it changes anything it reads
//! the refs, reflogs and indexes that it is about to bring back, and asks git
//! once for the objects that they name and their present versions don't.
use super::{control::Content, objects::Leave, *};
use crate::finals::{Mark, Tree};
use std::mem;

/// Where the file at a name comes from, once the undo is over.
#[derive(Clone, Default, PartialEq)]
enum Source {
    /// It moves with the folder around it, or stays.
    #[default]
    Around,
    /// Nothing is there, or a folder that the undo makes again.
    Nothing,
    /// The kept version with this name.
    Kept(String),
    /// What is at this name now.
    Here(PathBuf),
}

/// What the tree keeps at a name.
#[derive(Clone, Default)]
struct Back {
    from: Source,
    /// The file is cut to this size: it only grew.
    size: Option<u64>,
    /// The files that this one was renamed to or from, by their number.
    group: Option<usize>,
}

impl Mark for Back {
    /// Something moved to a name that was free then.
    fn land(_: Self, moved: Self) -> Self {
        moved
    }
}

/// The effects that belong together: whoever leaves one of them out has to
/// leave them all out.
#[derive(Default)]
struct Group {
    /// The group that this one is a part of now.
    into: Option<usize>,
    effects: Vec<u64>,
    /// One of them made something at the name.
    makes: bool,
}

/// What stands at the names of the command once its undo is over.
struct After {
    names: HashMap<PathBuf, Back>,
    groups: Vec<Group>,
}

/// The effects are gone through backwards, as the undo does it.
#[derive(Default)]
struct Walk {
    tree: Tree<Back>,
    groups: Vec<Group>,
}

impl Walk {
    fn whole(&self, mut group: usize) -> usize {
        while let Some(into) = self.groups[group].into {
            group = into;
        }
        group
    }

    fn group(&mut self, path: &Path) -> usize {
        if let Some(group) = self.tree.at(path).group {
            return self.whole(group);
        }
        self.groups.push(Group::default());
        let group = self.groups.len() - 1;
        self.tree.at(path).group = Some(group);
        group
    }

    fn join(&mut self, a: usize, b: usize) -> usize {
        if a == b {
            return a;
        }
        // The smaller one moves, so that many renames stay cheap.
        let (a, b) = if self.groups[a].effects.len() < self.groups[b].effects.len() {
            (b, a)
        } else {
            (a, b)
        };
        let part = mem::take(&mut self.groups[b]);
        self.groups[b].into = Some(a);
        self.groups[a].effects.extend(part.effects);
        self.groups[a].makes |= part.makes;
        a
    }

    /// What is at `path` at this point.
    fn now(&self, path: &Path) -> Source {
        let found = self
            .tree
            .nearest(path, |back| back.from != Source::Around)
            .map(|(below, back)| (below, &back.from));
        resolved(path, found)
    }

    fn step(&mut self, e: &Effect, path: &Path, path2: &Path, leave: &Leave, lost: bool) {
        let mut group = self.group(path);
        let rename = matches!(e.op.as_str(), "rename" | "exchange");
        if rename {
            let other = self.group(path2);
            group = self.join(group, other);
        }
        self.groups[group].effects.push(e.seq);
        let set = |back: &mut Back, from: Source, size: Option<u64>| {
            *back = Back {
                from,
                size,
                group: Some(group),
            }
        };
        let kept = || match e.quarantine.is_empty() || lost {
            true => Source::Nothing,
            false => Source::Kept(e.quarantine.clone()),
        };
        match e.op.as_str() {
            "create" => {
                self.groups[group].makes = true;
                set(self.tree.at(path), Source::Nothing, None);
            }
            "delete" | "rmdir" => set(self.tree.at(path), kept(), None),
            "modify" if kept() != Source::Nothing => set(self.tree.at(path), kept(), None),
            "size" => {
                let from = self.now(path);
                let before = e.note.before.as_ref();
                let size = before.and_then(|before| u64::try_from(before.size).ok());
                let back = self.tree.at(path);
                let cut = back.size.into_iter().chain(size).min();
                set(back, from, cut);
            }
            "rename" | "exchange" => {
                let exchange = e.op == "exchange";
                let mut side = |name: &Path| {
                    let size = self.tree.at(name).size;
                    (self.now(name), size)
                };
                let (first, second) = (side(path), side(path2));
                self.tree.moved(path2, path, exchange);
                let (from, size) = match leave.drops(e.seq) {
                    true => (Source::Nothing, None),
                    false => second,
                };
                set(self.tree.at(path), from, size);
                let (from, size) = match exchange {
                    true => first,
                    false => (Source::Nothing, None),
                };
                set(self.tree.at(path2), from, size);
            }
            _ => {}
        }
    }
}

/// What is at `path`, by the nearest name above it that says so.
fn resolved(path: &Path, found: Option<(PathBuf, &Source)>) -> Source {
    match found {
        None => Source::Here(path.to_owned()),
        Some((below, Source::Here(at))) => Source::Here(under(at, &below)),
        Some((below, from)) if below.as_os_str().is_empty() => from.clone(),
        Some(_) => Source::Nothing,
    }
}

impl After {
    /// `lost` are the effects whose kept version doesn't go back.
    fn of(r: &journal::Record, leave: &Leave, lost: &BTreeSet<u64>) -> Self {
        let mut walk = Walk::default();
        for e in applied_effects(r).rev().filter(|e| !leave.skips(e.seq)) {
            if let (Ok(path), Ok(path2)) = (journal::path(&e.path), journal::path(&e.path2)) {
                walk.step(e, &path, &path2, leave, lost.contains(&e.seq));
            }
        }
        let names = mem::take(&mut walk.tree).into_marks().into_iter().collect();
        Self {
            names,
            groups: walk.groups,
        }
    }

    /// What will be at `path`.
    fn at(&self, path: &Path) -> Source {
        let found = path.ancestors().find_map(|above| {
            let back = self.names.get(above)?;
            let below = path.strip_prefix(above).ok()?.to_owned();
            (back.from != Source::Around).then_some((below, &back.from))
        });
        resolved(path, found)
    }

    /// Where the thing that will be at `path` is now.
    fn now(&self, path: &Path) -> Option<PathBuf> {
        match self.at(path) {
            Source::Here(at) => Some(at),
            _ => None,
        }
    }

    fn group(&self, path: &Path) -> Option<usize> {
        let mut group = self.names.get(path)?.group?;
        while let Some(into) = self.groups[group].into {
            group = into;
        }
        Some(group)
    }
}

/// A repository, by its names once the undo is over and where it is now.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Repository {
    after: PathBuf,
    now: PathBuf,
    /// A partial clone. Another repository has promised the files that it
    /// doesn't have, and git fetches them when it needs them.
    partial: bool,
}

/// A file of git that the undo brings back.
struct Returning {
    /// Its name once the undo is over, and its name now.
    path: PathBuf,
    now: PathBuf,
    /// Its own folder of git: that of a worktree differs from the repository.
    folder: PathBuf,
    repository: Repository,
    content: Content,
    /// The objects that it names and its present version doesn't.
    names: BTreeSet<String>,
}

/// What an undo leaves as it is, because git has deleted objects.
#[derive(Default)]
pub(super) struct Lost {
    /// The files, by their names now.
    pub(super) files: Vec<String>,
    /// Every effect on them.
    pub(super) effects: BTreeSet<u64>,
}

pub(super) struct Look<'a> {
    pub(super) root: i32,
    pub(super) home: &'a Path,
    /// The folder of the command, for what git reads and writes.
    pub(super) folder: &'a Path,
    pub(super) qpath: &'a Path,
}

impl Look<'_> {
    /// The files of git that the undo of `r` can't bring back. Whenever git
    /// can't say what it has, there are none.
    pub(super) fn lost(&self, r: &journal::Record, leave: &Leave, unfit: &BTreeSet<u64>) -> Lost {
        let inside = |name: &String| name.contains("/.git/");
        if !(r.effects.iter()).any(|e| inside(&e.path) || inside(&e.path2)) {
            return Lost::default();
        }
        let after = After::of(r, leave, unfit);
        let files = self.files(&after);
        let mut asked: BTreeMap<&Repository, BTreeSet<&String>> = BTreeMap::new();
        for file in files.iter().filter(|file| !file.names.is_empty()) {
            (asked.entry(&file.repository).or_default()).extend(&file.names);
        }
        let missing: HashMap<&Repository, HashSet<String>> = asked
            .into_iter()
            .filter_map(|(repository, names)| {
                let missing = self.missing(repository, &names, &after)?;
                Some((repository, missing))
            })
            .collect();
        let mut left: BTreeSet<usize> = BTreeSet::new();
        for (at, file) in files.iter().enumerate() {
            if let Some(missing) = missing.get(&file.repository)
                && file.names.iter().any(|name| missing.contains(name))
            {
                left.insert(at);
            }
        }
        if left.is_empty() {
            return Lost::default();
        }
        self.with_what_depends(&after, &files, left)
    }

    /// The files of git that the undo brings back from somewhere else.
    fn files(&self, after: &After) -> Vec<Returning> {
        let mut repositories = HashMap::new();
        let mut found = Vec::new();
        for (path, back) in &after.names {
            let source = match &back.from {
                Source::Kept(name) => self.qpath.join(name),
                // One that is a file of git now has its names there now.
                Source::Here(at) if at != path && control::places(at).is_empty() => at.clone(),
                _ => continue,
            };
            let place = control::places(path).into_iter().find_map(|place| {
                let repository = repositories
                    .entry(place.repository.clone())
                    .or_insert_with(|| self.repository(after, &place.repository));
                Some((repository.clone()?, place))
            });
            let Some((repository, place)) = place else {
                continue;
            };
            let read = |path: &Path, size| self.read(path, size).map(|bytes| place.content(bytes));
            let Some(content) = read(&source, back.size) else {
                continue;
            };
            // One that isn't there now would be inside the repository.
            let folder = after.now(&place.folder).unwrap_or_else(|| {
                let below = place.folder.strip_prefix(&repository.after);
                under(&repository.now, below.unwrap_or(Path::new("")))
            });
            let below = path.strip_prefix(&place.folder).unwrap_or(path);
            let now = under(&folder, below);
            let mut names = match content {
                Content::Index(_) if repository.partial => BTreeSet::new(),
                _ => content.names(),
            };
            if let Some(present) = read(&now, None).filter(|_| !names.is_empty()) {
                for name in present.names() {
                    names.remove(&name);
                }
            }
            found.push(Returning {
                path: path.clone(),
                now,
                folder: place.folder,
                repository,
                content,
                names,
            });
        }
        found.sort_by(|a, b| a.path.cmp(&b.path));
        found
    }

    fn repository(&self, after: &After, path: &Path) -> Option<Repository> {
        let now = after.now(path)?;
        let objects = current_secure(self.root, &now.join("objects")).ok()??;
        if !objects.directory() {
            return None;
        }
        let packs = journal::open_folder(self.root, &now.join("objects/pack"));
        let partial = packs
            .and_then(|packs| fs::read_dir(format!("/proc/self/fd/{}", packs.as_raw_fd())))
            .is_ok_and(|packs| {
                (packs.flatten()).any(|pack| {
                    Path::new(&pack.file_name()).extension() == Some(OsStr::new("promisor"))
                })
            });
        Some(Repository {
            after: path.to_owned(),
            now,
            partial,
        })
    }

    /// The content of a regular file, or of its first `size` bytes.
    fn read(&self, path: &Path, size: Option<u64>) -> Option<Vec<u8>> {
        use std::io::Read;
        let folder = journal::open_folder(self.root, path.parent()?).ok()?;
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK;
        let file = sys::open_at(folder.as_raw_fd(), &cstr(path.file_name()?).ok()?, flags, 0);
        let file = File::from(file.ok()?);
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(size.unwrap_or(u64::MAX))
            .read_to_end(&mut bytes)
            .ok()?;
        Some(bytes)
    }

    /// Which of `names` a repository doesn't have, and won't have after the
    /// undo either. None when git doesn't say.
    fn missing(
        &self,
        repository: &Repository,
        names: &BTreeSet<&String>,
        after: &After,
    ) -> Option<HashSet<String>> {
        // The git that a person's own PATH finds, as everywhere.
        let project = repository.now.parent().unwrap_or(&repository.now);
        crate::git::settle(self.home, project);
        let mut input = Vec::new();
        for name in names {
            input.extend_from_slice(name.as_bytes());
            input.push(b'\n');
        }
        let ask = ["cat-file", "--buffer", "--batch-check=%(objectname)"];
        let (code, output) =
            crate::classify::ask_repository(&repository.now, self.folder, &ask, &input).ok()?;
        let lines: Vec<&[u8]> = output.split(|&b| b == b'\n').collect();
        if code != 0 || lines.len() != names.len() + 1 {
            return None;
        }
        let mut missing: HashSet<String> = lines
            .iter()
            .filter_map(|line| line.strip_suffix(b" missing"))
            .filter_map(|name| String::from_utf8(name.to_vec()).ok())
            .collect();
        if !missing.is_empty() {
            self.keep_what_comes_back(repository, after, &mut missing);
        }
        Some(missing)
    }

    /// Take out the objects that this undo brings back itself.
    fn keep_what_comes_back(
        &self,
        repository: &Repository,
        after: &After,
        missing: &mut HashSet<String>,
    ) {
        let objects = repository.after.join("objects");
        // The file that will be at a name, if it isn't there already.
        let source = |path: &Path| match after.at(path) {
            Source::Kept(name) => Some(self.qpath.join(name)),
            Source::Here(at) => Some(at),
            _ => None,
        };
        let there = |path: &Path| matches!(current_secure(self.root, path), Ok(Some(_)));
        missing.retain(|name| {
            let (folder, rest) = name.split_at(2);
            !source(&objects.join(folder).join(rest)).is_some_and(|path| there(&path))
        });
        let packs = objects.join("pack");
        let mut indexes = after.names.keys().filter(|path| {
            path.extension() == Some(OsStr::new("idx")) && path.parent() == Some(&packs)
        });
        while !missing.is_empty()
            && let Some(index) = indexes.next()
        {
            let pack = source(&index.with_extension("pack"));
            if let Some(index) = source(index)
                && pack.is_some_and(|pack| there(&pack))
                && let Some(bytes) = self.read(&index, None)
            {
                missing.retain(|name| !control::in_pack(&bytes, name));
            }
        }
    }

    /// `left` can't come back. Then neither can what only makes sense with
    /// them, or shares an effect with them.
    fn with_what_depends(
        &self,
        after: &After,
        files: &[Returning],
        mut left: BTreeSet<usize>,
    ) -> Lost {
        let mut groups: BTreeSet<usize> = BTreeSet::new();
        loop {
            let before = (left.len(), groups.len());
            for &at in &left {
                groups.extend(after.group(&files[at].path));
            }
            for &at in &left {
                groups.extend(self.around(after, &files[at]));
            }
            for (at, file) in files.iter().enumerate() {
                if after
                    .group(&file.path)
                    .is_some_and(|group| groups.contains(&group))
                    || self.points_at_a_lost_branch(after, files, &left, file)
                {
                    left.insert(at);
                }
            }
            if before == (left.len(), groups.len()) {
                break;
            }
        }
        let mut names: Vec<String> = left
            .iter()
            .map(|&at| journal::display(&files[at].now))
            .collect();
        names.sort();
        names.dedup();
        Lost {
            files: names,
            effects: groups
                .iter()
                .flat_map(|&group| &after.groups[group].effects)
                .copied()
                .collect(),
        }
    }

    fn is_there(&self, path: &Path) -> bool {
        matches!(current_secure(self.root, path), Ok(Some(_)))
    }

    /// The groups of names around a file that stays as it is.
    fn around(&self, after: &After, file: &Returning) -> Vec<usize> {
        let mut found = Vec::new();
        if self.is_there(&file.now) {
            // Undo would take the folder that the command made away, with the
            // file in it.
            let above = file.path.ancestors().skip(1);
            found.extend(
                above
                    .filter_map(|path| after.group(path))
                    .filter(|&group| after.groups[group].makes),
            );
        } else if file.path == file.folder.join("HEAD") {
            // Git takes a folder without a HEAD for a broken one.
            let below = after
                .names
                .keys()
                .filter(|path| path.starts_with(&file.folder));
            found.extend(below.filter_map(|path| after.group(path)));
        }
        found
    }

    /// Whether `file` names a branch that isn't there now and can't come back.
    fn points_at_a_lost_branch(
        &self,
        after: &After,
        files: &[Returning],
        left: &BTreeSet<usize>,
        file: &Returning,
    ) -> bool {
        let Content::Branch(branch) = &file.content else {
            return false;
        };
        let path = file.repository.after.join(branch);
        let packed = file.repository.after.join("packed-refs");
        let lost = left.iter().map(|&at| &files[at]).any(|lost| {
            lost.path == path
                || lost.path == packed
                    && lost.content.has_ref(branch)
                    && !matches!(after.at(&path), Source::Kept(_))
        });
        lost && !self.is_there(&file.repository.now.join(branch))
            && !self
                .read(&file.repository.now.join("packed-refs"), None)
                .is_some_and(|bytes| Content::Packed(bytes).has_ref(branch))
    }
}

/// Why a plain undo changes nothing, or what it leaves with `--force`.
pub(super) fn refusal(id: u64, files: &[String], backup: &Path) -> String {
    format!(
        "git has deleted objects (git prune or git gc) that these files need, so undo can't bring them back; nothing changed:\n{}\nRun `{}` to undo the rest. It leaves these files as they are now, and moves every newer version that it replaces to {} first.",
        listed(files),
        undo_command(id, false, true),
        journal::display(backup)
    )
}

pub(super) fn left(files: &[String], dry_run: bool) -> String {
    format!(
        "{} as they are now, because git has deleted objects that their old versions need: {}",
        if dry_run { "would leave" } else { "left" },
        listed(files)
    )
}

fn listed(files: &[String]) -> String {
    const MOST: usize = 10;
    let more = files.len().saturating_sub(MOST);
    let mut line = files[..files.len() - more].join(", ");
    if more > 0 {
        line.push_str(&format!(" +{more} more"));
    }
    line
}
