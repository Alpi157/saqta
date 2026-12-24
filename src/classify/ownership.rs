//! Whose change is it. A destroyed version is the agent's when one of two
//! tests proves it from the session's records (docs/decisions/0035).
//!
//! Test 1, the version chain: walk back from the destroyed version through
//! the agent commands that produced it, until a version Git already has or a
//! file that didn't exist. Test 2, file lineage (untracked files only): an
//! agent command created the file at a new path, and no person's command of
//! the session changed it since.
//!
//! The walk first follows the records only. A chain that reaches a missing
//! file proves ownership without Git. The other chains are then checked
//! against Git in one batch per repository: a chain also proves ownership when
//! Git has any version on it. That is what stopping at the first known version
//! would decide, since every version after it was the agent's change.
use super::{
    Attributes, Birth, GitView, HashBatch, git_attributes,
    history::{Command, History},
    index::Indexes,
    repository,
};
use crate::{
    capture::Moves,
    journal::{self, AgentChange, State},
    rules::Policy,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

/// btime comes from the coarse clock, which can trail the command's start.
const BIRTH_SLACK_NS: i128 = 20_000_000;
/// How soon after a recorded create call the file it made must be born.
const CREATE_WINDOW_NS: i128 = 1_000_000_000;
/// A history this tangled is unclear: stop and leave the change the person's.
const MAX_CHAINS: usize = 64;
const MAX_NODES: usize = 4096;

/// One change the classifier needs an owner for.
pub(super) struct Query<'a> {
    /// Where the destroyed version was when the current command started.
    pub(super) path: &'a Path,
    /// The destroyed version.
    pub(super) version: &'a State,
    /// Tracked files pass only the version chain.
    pub(super) tracked: bool,
}

/// What the current assessment can use besides the history.
pub(super) struct Context<'a> {
    pub(super) home: &'a Path,
    pub(super) session: Option<&'a str>,
    pub(super) current: u64,
    pub(super) policy: &'a Policy,
    pub(super) indexes: &'a Indexes,
    pub(super) moves: &'a Moves,
    pub(super) folder: &'a Path,
}

#[derive(Default, serde::Serialize)]
pub(super) struct Stats {
    pub(super) queries: usize,
    pub(super) commands_read: usize,
    pub(super) chains: usize,
    pub(super) versions_hashed: usize,
    pub(super) git_processes: usize,
}

/// Decide each query. Some(change) marks the agent's, with its evidence.
pub(super) fn decide(
    queries: &[Query<'_>],
    ctx: &Context<'_>,
    views: &mut BTreeMap<PathBuf, GitView>,
) -> (Vec<Option<AgentChange>>, Stats) {
    let mut stats = Stats {
        queries: queries.len(),
        ..Stats::default()
    };
    let mut verdicts = vec![None; queries.len()];
    let Some(session) = ctx.session else {
        return (verdicts, stats);
    };
    let history = History::load(ctx.home, session, ctx.current);
    stats.commands_read = history.commands_read;
    let evidence = Evidence::new(&history);
    let mut walks = Vec::with_capacity(queries.len());
    for (q, verdict) in queries.iter().zip(&mut verdicts) {
        let walk = Walk::run(&evidence, &journal::display(q.path), q.version);
        stats.chains += walk.chains.len();
        if walk.proven_without_git() {
            *verdict = Some(change(q, "version chain", walk.commands()));
        } else if !q.tracked
            && let Some(id) = lineage(&evidence, &journal::display(q.path), q.version)
        {
            *verdict = Some(change(q, "file lineage", vec![id]));
        }
        walks.push(walk);
    }
    let pending: Vec<usize> = (0..queries.len())
        .filter(|&i| verdicts[i].is_none() && !walks[i].chains.is_empty())
        .collect();
    let known = git_known(&walks, &pending, ctx, views, &mut stats);
    for i in pending {
        if walks[i].proven(&known[&i]) {
            verdicts[i] = Some(change(&queries[i], "version chain", walks[i].commands()));
        }
    }
    (verdicts, stats)
}

fn change(q: &Query<'_>, test: &str, commands: Vec<u64>) -> AgentChange {
    AgentChange {
        path: journal::display(q.path),
        test: test.into(),
        commands,
    }
}

// ------------------------------------------------------------- versions

/// The incarnation markers agree wherever both records have them.
fn markers_match(a: &State, b: &State) -> bool {
    let (a, b) = (&a.incarnation, &b.incarnation);
    a.birth.zip(b.birth).is_none_or(|(x, y)| x == y)
        && a.generation.zip(b.generation).is_none_or(|(x, y)| x == y)
}

/// The same file: device, inode and incarnation.
fn same_file(a: &State, b: &State) -> bool {
    a.dev == b.dev && a.ino == b.ino && markers_match(a, b)
}

/// The same version of the same file.
pub(super) fn same_version(a: &State, b: &State) -> bool {
    same_file(a, b)
        && a.mode & libc::S_IFMT == b.mode & libc::S_IFMT
        && (a.size, a.mtime, a.mtime_ns) == (b.size, b.mtime, b.mtime_ns)
}

fn birth_ns(state: &State) -> Option<i128> {
    let (sec, nsec) = state.incarnation.birth?;
    Some(i128::from(sec) * 1_000_000_000 + i128::from(nsec))
}

/// The file was born while the command ran.
fn born_during(c: &Command, file: &State) -> bool {
    let Some(birth) = birth_ns(file) else {
        return false;
    };
    let end = c.end_ns.unwrap_or_else(journal::now);
    birth >= i128::from(c.start_ns) - BIRTH_SLACK_NS && birth <= i128::from(end)
}

/// A path's state before a command first changed it.
#[derive(Clone)]
enum Start {
    Absent,
    Present(State, Option<PathBuf>),
    /// Recorded in a way the tests can't follow, such as a moved folder.
    Unknown,
    /// The command never changed the path.
    Untouched,
}

fn copy_of(c: &Command, i: usize) -> Option<PathBuf> {
    let e = &c.effects[i];
    (!e.quarantine.is_empty() && matches!(e.op.as_str(), "modify" | "delete"))
        .then(|| c.quarantine.join(&e.quarantine))
}

/// Folder moves and removals above `path`, by effect position.
fn above(c: &Command, path: &str) -> Vec<usize> {
    let Ok(decoded) = journal::path(path) else {
        return Vec::new();
    };
    decoded
        .ancestors()
        .skip(1)
        .flat_map(|a| c.touching(&journal::display(a)).iter().copied())
        .filter(|&i| matches!(c.effects[i].op.as_str(), "rename" | "exchange" | "rmdir"))
        .collect()
}

fn start_at(c: &Command, path: &str) -> Start {
    let direct = c.touching(path).first().copied();
    let moved = above(c, path).into_iter().min();
    let Some(i) = direct.into_iter().chain(moved).min() else {
        return Start::Untouched;
    };
    if Some(i) == moved {
        return Start::Unknown;
    }
    let e = &c.effects[i];
    let before = e.note.before.clone();
    match e.op.as_str() {
        "modify" | "size" | "delete" if e.path == path => {
            before.map_or(Start::Unknown, |s| Start::Present(s, copy_of(c, i)))
        }
        "rename" | "exchange" if e.path2 == path => match e.note.before2.clone() {
            Some(s) => Start::Present(s, None),
            None => Start::Absent,
        },
        "rename" | "exchange" => before.map_or(Start::Unknown, |s| Start::Present(s, None)),
        "create" => Start::Absent,
        _ => Start::Unknown,
    }
}

/// A "not protected" or failed-lookup record on any of these paths, or one
/// with no readable path.
fn unclear(c: &Command, route: &[String]) -> bool {
    route.iter().any(|name| c.unclear.about(name))
}

// ------------------------------------------------------------- the evidence

type Inode = (u64, u64);
/// What two states of one version have in common.
type Version = (Inode, i64, i64, i64);

fn inode(state: &State) -> Inode {
    (state.dev, state.ino)
}

fn version_key(state: &State) -> Version {
    (inode(state), state.size, state.mtime, state.mtime_ns)
}

/// The history by version and by file, so that a file's owner is found
/// without going through every command and every file of the session. The
/// commands are in the history's order.
struct Evidence<'h> {
    history: &'h History,
    /// The commands that left a version at a path.
    left: HashMap<(&'h str, Version), Vec<(&'h Command, &'h State)>>,
    /// The commands that made a file, and the names it had after each.
    births: HashMap<Inode, Vec<(&'h Command, &'h Birth)>>,
    names: HashMap<(u64, Inode), Vec<(&'h String, &'h State)>>,
    /// The running commands that made something at a path.
    running: HashMap<&'h str, Vec<&'h Command>>,
    person: HashMap<Inode, Vec<&'h State>>,
}

impl<'h> Evidence<'h> {
    fn new(history: &'h History) -> Self {
        let mut evidence = Self {
            history,
            left: HashMap::new(),
            births: HashMap::new(),
            names: HashMap::new(),
            running: HashMap::new(),
            person: HashMap::new(),
        };
        for c in &history.agents {
            evidence.add(c);
        }
        for file in &history.person_files {
            evidence.person.entry(inode(file)).or_default().push(file);
        }
        evidence
    }

    fn add(&mut self, c: &'h Command) {
        for (path, state) in &c.posts {
            let Some(state) = state else { continue };
            let left = self.left.entry((path, version_key(state))).or_default();
            left.push((c, state));
            let names = self.names.entry((c.id, inode(state))).or_default();
            names.push((path, state));
        }
        for birth in &c.births {
            let file = (birth.dev, birth.ino);
            self.births.entry(file).or_default().push((c, birth));
        }
        if c.end_ns.is_none() {
            for e in c.effects.iter().filter(|e| e.op == "create") {
                self.running.entry(&e.path).or_default().push(c);
            }
        }
    }

    /// Step 1: the agent command whose post-state at `path` is `version`.
    fn candidate(&self, path: &str, version: &State, used: &[u64]) -> Option<&'h Command> {
        self.left
            .get(&(path, version_key(version)))?
            .iter()
            .filter(|(c, state)| !used.contains(&c.id) && same_version(state, version))
            .map(|(c, _)| *c)
            .filter(
                |c| !matches!(start_at(c, path), Start::Present(s, _) if same_version(&s, version)),
            )
            .max_by_key(|c| c.id)
    }

    /// A person's command of the session changed the file.
    fn person_changed(&self, file: &State) -> bool {
        self.person
            .get(&inode(file))
            .is_some_and(|states| states.iter().any(|s| same_file(s, file)))
    }

    /// The agent commands that made `file`.
    fn makers(&self, file: &State) -> impl Iterator<Item = &'h Command> {
        let born = self.births.get(&inode(file)).into_iter().flatten();
        born.filter(|(_, birth)| birth.matches(file))
            .map(|(c, _)| *c)
            .filter(|c| born_during(c, file))
    }

    /// The names at which `c` left `file`.
    fn names(&self, c: &Command, file: &State) -> impl Iterator<Item = &'h String> {
        let names = self.names.get(&(c.id, inode(file))).into_iter().flatten();
        names
            .filter(|(_, state)| same_file(state, file))
            .map(|(name, _)| *name)
    }
}

// ------------------------------------------------------------- the walk

/// Where a command's version at a path came from.
enum Origin {
    /// The same file was at `name` when the command started, at `start`.
    Kept {
        name: String,
        start: State,
        copy: Option<PathBuf>,
    },
    /// The command created the file. Its content may derive from these.
    Born {
        sources: Vec<(String, Start)>,
    },
    Unclear,
}

/// Follow the file now at `path` back to the command's start.
fn origin(c: &Command, path: &str, file: &State) -> Origin {
    if c.tool {
        return tool_origin(c, path, file);
    }
    let mut name = path.to_owned();
    let mut route = vec![name.clone()];
    let mut replaced = Vec::new();
    let mut earliest: Option<(State, Option<PathBuf>)> = None;
    let mut below = c.effects.len();
    while let Some(i) = c
        .touching(&name)
        .iter()
        .copied()
        .chain(above(c, &name))
        .filter(|&i| i < below)
        .max()
    {
        below = i;
        let e = &c.effects[i];
        let same = |s: &Option<State>| s.as_ref().filter(|s| same_file(s, file)).cloned();
        match e.op.as_str() {
            "rename" | "exchange" if e.path2 == name => {
                let Some(s) = same(&e.note.before) else {
                    return Origin::Unclear;
                };
                if e.op == "rename" {
                    let start = e.note.before2.clone().map_or(Start::Absent, |s| {
                        // The delete record just before keeps the replaced file.
                        let copy = i
                            .checked_sub(1)
                            .filter(|&d| c.effects[d].op == "delete" && c.effects[d].path == name)
                            .and_then(|d| copy_of(c, d));
                        Start::Present(s, copy)
                    });
                    replaced.push((name.clone(), start));
                }
                earliest = Some((s, None));
                name = e.path.clone();
            }
            "exchange" if e.path == name => {
                let Some(s) = same(&e.note.before2) else {
                    return Origin::Unclear;
                };
                earliest = Some((s, None));
                name = e.path2.clone();
            }
            "rename" | "exchange" if e.path != name => {
                let Some(moved) = moved_back(&name, &e.path, &e.path2, e.op == "exchange") else {
                    return Origin::Unclear;
                };
                name = moved;
            }
            "create" if e.path == name => {
                if !born_during(c, file) || unclear(c, &route) {
                    return Origin::Unclear;
                }
                let mut sources = vec![(path.to_owned(), start_at(c, path))];
                for (name, start) in replaced {
                    if !sources.iter().any(|(known, _)| *known == name) {
                        sources.push((name, start));
                    }
                }
                return Origin::Born { sources };
            }
            "modify" | "size" if e.path == name => {
                let Some(s) = same(&e.note.before) else {
                    return Origin::Unclear;
                };
                earliest = Some((s, copy_of(c, i)));
            }
            _ => return Origin::Unclear,
        }
        route.push(name.clone());
    }
    if unclear(c, &route) {
        return Origin::Unclear;
    }
    match earliest {
        Some((start, copy)) => Origin::Kept { name, start, copy },
        // Only folder moves carried it here: they don't change a file's version.
        None if name != path => Origin::Kept {
            name,
            start: file.clone(),
            copy: None,
        },
        None => Origin::Unclear,
    }
}

/// The name the entry at `name` had before a folder move from `from` to `to`.
fn moved_back(name: &str, from: &str, to: &str, exchange: bool) -> Option<String> {
    let name = journal::path(name).ok()?;
    let (from, to) = (journal::path(from).ok()?, journal::path(to).ok()?);
    let tail = |base: &Path, other: &Path| {
        name.strip_prefix(base)
            .ok()
            .filter(|t| !t.as_os_str().is_empty())
            .map(|t| journal::display(&other.join(t)))
    };
    tail(&to, &from).or_else(|| exchange.then(|| tail(&from, &to)).flatten())
}

/// A file call or patch: a different inode than before counts as created.
fn tool_origin(c: &Command, path: &str, file: &State) -> Origin {
    if unclear(c, &[path.to_owned()]) {
        return Origin::Unclear;
    }
    // A Codex move writes the source's file to the destination, like mv
    // followed by an edit: its versions continue from the source's.
    if let Some(source) = c.moves.get(path) {
        if unclear(c, std::slice::from_ref(source)) {
            return Origin::Unclear;
        }
        let mut sources = vec![(source.clone(), start_at(c, source))];
        if let start @ Start::Present(..) = start_at(c, path) {
            sources.push((path.to_owned(), start));
        }
        return Origin::Born { sources };
    }
    match start_at(c, path) {
        Start::Present(start, copy) if same_file(&start, file) => Origin::Kept {
            name: path.to_owned(),
            start,
            copy,
        },
        start @ (Start::Present(..) | Start::Absent) => Origin::Born {
            sources: vec![(path.to_owned(), start)],
        },
        Start::Unknown | Start::Untouched => Origin::Unclear,
    }
}

/// A version on a chain, to check against Git.
struct Node {
    path: PathBuf,
    version: State,
    copy: Option<PathBuf>,
}

/// One line of evidence: the versions walked through, and whether it ended
/// at a file that didn't exist.
struct Chain {
    nodes: Vec<usize>,
    reached: bool,
}

struct Walk<'h> {
    evidence: &'h Evidence<'h>,
    nodes: Vec<Node>,
    chains: Vec<Chain>,
    used: BTreeSet<u64>,
}

impl<'h> Walk<'h> {
    fn run(evidence: &'h Evidence<'h>, path: &str, version: &State) -> Self {
        let mut walk = Self {
            evidence,
            nodes: Vec::new(),
            chains: Vec::new(),
            used: BTreeSet::new(),
        };
        walk.step(path, version, &[], Vec::new());
        walk
    }

    fn end(&mut self, nodes: Vec<usize>, reached: bool) {
        self.chains.push(Chain { nodes, reached });
    }

    fn step(&mut self, path: &str, version: &State, used: &[u64], prefix: Vec<usize>) {
        if self.chains.len() >= MAX_CHAINS || self.nodes.len() >= MAX_NODES {
            return self.end(prefix, false);
        }
        if self.evidence.history.open.contains(path) {
            return self.end(prefix, false);
        }
        let Some(c) = self.evidence.candidate(path, version, used) else {
            return self.end(prefix, false);
        };
        self.used.insert(c.id);
        let mut used = used.to_vec();
        used.push(c.id);
        match origin(c, path, version) {
            Origin::Unclear => self.end(prefix, false),
            Origin::Kept { name, start, copy } => {
                self.continue_from(&name, start, copy, &used, prefix);
            }
            Origin::Born { sources } => {
                for (name, start) in sources {
                    match start {
                        Start::Absent => self.end(prefix.clone(), true),
                        Start::Present(state, copy) => {
                            self.continue_from(&name, state, copy, &used, prefix.clone());
                        }
                        Start::Unknown | Start::Untouched => self.end(prefix.clone(), false),
                    }
                }
            }
        }
    }

    /// Step 3: a version to check against Git, then step 1 again from it.
    fn continue_from(
        &mut self,
        name: &str,
        version: State,
        copy: Option<PathBuf>,
        used: &[u64],
        mut prefix: Vec<usize>,
    ) {
        let Ok(path) = journal::path(name) else {
            return self.end(prefix, false);
        };
        prefix.push(self.nodes.len());
        self.nodes.push(Node {
            path,
            version: version.clone(),
            copy,
        });
        self.step(name, &version, used, prefix);
    }

    fn proven_without_git(&self) -> bool {
        !self.chains.is_empty() && self.chains.iter().all(|c| c.reached)
    }

    /// Every chain ends at a missing file or passes a version Git has.
    fn proven(&self, known: &[bool]) -> bool {
        !self.chains.is_empty()
            && self
                .chains
                .iter()
                .all(|c| c.reached || c.nodes.iter().any(|&n| known[n]))
    }

    fn commands(&self) -> Vec<u64> {
        self.used.iter().copied().collect()
    }
}

// ------------------------------------------------------------- Test 2

/// The agent command that created this file at a new path, if no person's
/// command of the session changed the file since.
fn lineage(evidence: &Evidence<'_>, path: &str, version: &State) -> Option<u64> {
    if evidence.history.person_unreadable
        || evidence.person_changed(version)
        || evidence.history.open.contains(path)
        || version.incarnation.birth.is_none()
    {
        return None;
    }
    evidence
        .makers(version)
        .find(|c| {
            evidence.names(c, version).any(|left| {
                !c.moves.contains_key(left)
                    && matches!(start_at(c, left), Start::Absent)
                    && !unclear(c, std::slice::from_ref(left))
            })
        })
        .or_else(|| {
            let running = evidence.running.get(path).into_iter().flatten().copied();
            running
                .into_iter()
                .find(|c| created_while_running(c, path, version))
        })
        .map(|c| c.id)
}

/// A background job created the file after its command's foreground ended,
/// as `server > dev.log &` does, so the command's births and post-states
/// don't list it. Its create call does, and the file must be born just after
/// that call and never touched by the command again.
fn created_while_running(c: &Command, path: &str, version: &State) -> bool {
    let Some(birth) = birth_ns(version) else {
        return false;
    };
    c.end_ns.is_none()
        && c.touching(path).last().is_some_and(|&i| {
            let e = &c.effects[i];
            e.op == "create"
                && e.path == path
                && e.note.before.is_none()
                && birth >= i128::from(e.time_ns) - BIRTH_SLACK_NS
                && birth <= i128::from(e.time_ns) + CREATE_WINDOW_NS
        })
        && !unclear(c, &[path.to_owned()])
}

// ------------------------------------------------------------- Git

/// For each pending query, which of its walk's versions Git already has.
/// Checks index stats first, then hashes the rest in one batch per repository.
fn git_known(
    walks: &[Walk<'_>],
    pending: &[usize],
    ctx: &Context<'_>,
    views: &mut BTreeMap<PathBuf, GitView>,
    stats: &mut Stats,
) -> HashMap<usize, Vec<bool>> {
    let mut known: HashMap<usize, Vec<bool>> = pending
        .iter()
        .map(|&i| (i, vec![false; walks[i].nodes.len()]))
        .collect();
    // Versions outside any repository: Git can't have them.
    let mut roots: HashMap<(usize, usize), PathBuf> = HashMap::new();
    for &i in pending {
        let walk = &walks[i];
        let flags = known.entry(i).or_default();
        for chain in walk.chains.iter().filter(|c| !c.reached) {
            for &n in &chain.nodes {
                let node = &walk.nodes[n];
                let Some(root) = repository(&node.path, ctx.policy, ctx.moves) else {
                    continue;
                };
                let Ok(name) = node.path.strip_prefix(&root) else {
                    continue;
                };
                flags[n] = ctx
                    .indexes
                    .get(&root)
                    .and_then(|index| index.entry(name.as_os_str().as_bytes()))
                    .is_some_and(|entry| entry.stat_matches(&node.version));
                roots.insert((i, n), root);
            }
        }
    }
    // Hash only the versions of chains that index stats didn't prove.
    let mut repositories: BTreeMap<PathBuf, Vec<(usize, usize)>> = BTreeMap::new();
    for &i in pending {
        let walk = &walks[i];
        for chain in walk.chains.iter().filter(|c| !c.reached) {
            if chain.nodes.iter().any(|&n| known[&i][n]) {
                continue;
            }
            for &n in &chain.nodes {
                if let Some(root) = roots.get(&(i, n))
                    && walk.nodes[n].copy.is_some()
                {
                    repositories.entry(root.clone()).or_default().push((i, n));
                }
            }
        }
    }
    for (root, mut entries) in repositories {
        entries.sort_unstable();
        entries.dedup();
        if entries.is_empty() {
            continue;
        }
        let nodes: Vec<&Node> = entries.iter().map(|&(i, n)| &walks[i].nodes[n]).collect();
        match hash_known(&root, &nodes, ctx, views, stats) {
            Ok(results) => {
                for ((i, n), yes) in entries.into_iter().zip(results) {
                    if yes {
                        known.entry(i).or_default()[n] = true;
                    }
                }
            }
            Err(error) => super::diagnose(ctx.folder, &error),
        }
    }
    known
}

/// Hash the kept copies of these versions and look the hashes up in Git.
fn hash_known(
    root: &Path,
    nodes: &[&Node],
    ctx: &Context<'_>,
    views: &mut BTreeMap<PathBuf, GitView>,
    stats: &mut Stats,
) -> anyhow::Result<Vec<bool>> {
    let place = &*ctx.moves.now(root);
    if !views.contains_key(root) {
        let (view, processes) = GitView::load(place, ctx.folder)?;
        stats.git_processes += processes;
        views.insert(root.to_owned(), view);
    }
    let view = &views[root];
    let names: Vec<&[u8]> = nodes
        .iter()
        .map(|n| n.path.strip_prefix(root).map(|p| p.as_os_str().as_bytes()))
        .collect::<Result<_, _>>()?;
    let stdin: Vec<u8> = names
        .iter()
        .flat_map(|p| p.iter().copied().chain([0]))
        .collect();
    let attributes: Vec<Attributes> = git_attributes(place, ctx.folder, &stdin, names.len())?;
    stats.git_processes += 2;
    let mut batch = HashBatch::new(ctx.folder);
    let mut queries = Vec::with_capacity(nodes.len());
    for (node, attrs) in nodes.iter().zip(&attributes) {
        // A missing or unreadable copy proves nothing.
        queries.push(
            node.copy
                .as_ref()
                .and_then(|copy| batch.add(copy, &node.version, attrs).ok()),
        );
    }
    stats.versions_hashed += queries.iter().flatten().count();
    let hashes = batch.run(place)?;
    stats.git_processes += 1;
    let initial = ctx.indexes.get(root);
    let blobs = view.blobs(initial);
    Ok(queries
        .iter()
        .zip(&names)
        .map(|(query, name)| {
            query.as_ref().is_some_and(|query| {
                query.hashes(&hashes).any(|hash| {
                    blobs.contains(hash) || initial.is_some_and(|i| i.has_at(name, hash))
                })
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{classify::history::Unclear, restore::random};
    use proptest::{collection::vec, prelude::*};
    use std::time::{Duration, SystemTime};

    /// Few names and few files, so that they meet. `a-b` sorts between `a`
    /// and `a/x`, and `%Z1` can't be decoded.
    fn name() -> impl Strategy<Value = String> {
        let names = ["/a", "/a/x", "/a/x/y", "/a-b", "/b", "/b/x", "/a%Z1"];
        prop::sample::select(names.to_vec()).prop_map(str::to_owned)
    }

    /// The number of an inode can be used again, and a birth can be unknown.
    fn file() -> impl Strategy<Value = State> {
        (1..4u64, 0..3u32, 0..2i64).prop_map(|(ino, birth, size)| State {
            size,
            incarnation: crate::sys::Incarnation {
                birth: (birth > 0).then_some((1, birth)),
                ..Default::default()
            },
            ..random::state(ino)
        })
    }

    fn effect() -> impl Strategy<Value = journal::Effect> {
        let before = || prop::option::of(file());
        (random::effect(), name(), name(), before(), before()).prop_map(
            |(mut e, path, path2, before, before2)| {
                e.path = path;
                if matches!(e.op.as_str(), "rename" | "exchange") {
                    e.path2 = path2;
                } else {
                    e.path2.clear();
                }
                e.time_ns = 1_000_000_000;
                e.note.before = before;
                e.note.before2 = before2;
                e
            },
        )
    }

    fn command() -> impl Strategy<Value = (Command, Vec<String>)> {
        let unclear = prop_oneof![5 => name(), 1 => Just(String::new())];
        (
            any::<bool>(),
            vec(effect(), 0..5),
            vec((name(), prop::option::weighted(0.9, file())), 0..5),
            vec(file(), 0..4),
            vec(unclear, 0..2),
            vec((name(), name()), 0..2),
        )
            .prop_map(|(running, effects, posts, births, names, moves)| {
                let births = births.iter().filter_map(|file| {
                    let (sec, nsec) = file.incarnation.birth?;
                    let since = Duration::new(u64::try_from(sec).ok()?, nsec);
                    Some(Birth {
                        dev: file.dev,
                        ino: file.ino,
                        created: SystemTime::UNIX_EPOCH + since,
                    })
                });
                let mut unclear = Unclear::default();
                for name in &names {
                    unclear.add(name.clone());
                }
                let command = Command {
                    id: 0,
                    tool: false,
                    start_ns: 0,
                    end_ns: (!running).then_some(2_000_000_000),
                    effects,
                    posts: posts.into_iter().collect(),
                    births: births.collect(),
                    quarantine: PathBuf::new(),
                    unclear,
                    moves: moves.into_iter().collect(),
                    by_path: Default::default(),
                };
                (command, names)
            })
    }

    fn plain_unclear(unclear: &[String], name: &str) -> bool {
        unclear.iter().any(|u| {
            u.is_empty()
                || name == u
                || journal::path(name)
                    .ok()
                    .zip(journal::path(u).ok())
                    .is_some_and(|(n, u)| n.starts_with(u))
        })
    }

    fn plain_candidate(
        history: &History,
        path: &str,
        version: &State,
        used: &[u64],
    ) -> Option<u64> {
        history
            .agents
            .iter()
            .filter(|c| !used.contains(&c.id))
            .filter(|c| {
                c.posts
                    .get(path)
                    .is_some_and(|post| post.as_ref().is_some_and(|s| same_version(s, version)))
            })
            .filter(
                |c| !matches!(start_at(c, path), Start::Present(s, _) if same_version(&s, version)),
            )
            .map(|c| c.id)
            .max()
    }

    fn plain_lineage(
        history: &History,
        unclear: &[Vec<String>],
        path: &str,
        version: &State,
    ) -> Option<u64> {
        if history.person_unreadable
            || history.person_files.iter().any(|s| same_file(s, version))
            || history.open.contains(path)
            || version.incarnation.birth.is_none()
        {
            return None;
        }
        let made = history.agents.iter().zip(unclear).find(|(c, unclear)| {
            c.births.iter().any(|b| b.matches(version))
                && born_during(c, version)
                && c.posts.iter().any(|(left, post)| {
                    !c.moves.contains_key(left)
                        && post.as_ref().is_some_and(|s| same_file(s, version))
                        && matches!(start_at(c, left), Start::Absent)
                        && !plain_unclear(unclear, left)
                })
        });
        let running = || {
            let mut agents = history.agents.iter();
            agents.find(|c| created_while_running(c, path, version))
        };
        made.map(|(c, _)| c).or_else(running).map(|c| c.id)
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2000))]
        #[test]
        fn owners_are_those_that_a_loop_finds(
            commands in vec(command(), 0..5),
            person_files in vec(file(), 0..2),
            open in prop::option::weighted(0.2, name()),
            used in vec(1..6u64, 0..2),
            asked in vec((name(), file()), 1..8),
        ) {
            let (mut agents, unclear): (Vec<_>, Vec<_>) = commands.into_iter().unzip();
            for (c, id) in agents.iter_mut().zip(1..) {
                c.id = id;
            }
            let history = History {
                agents,
                person_files,
                open: open.into_iter().collect(),
                ..History::default()
            };
            let evidence = Evidence::new(&history);
            for (path, version) in asked {
                for (c, unclear) in history.agents.iter().zip(&unclear) {
                    prop_assert_eq!(c.unclear.about(&path), plain_unclear(unclear, &path));
                }
                prop_assert_eq!(
                    evidence.candidate(&path, &version, &used).map(|c| c.id),
                    plain_candidate(&history, &path, &version, &used)
                );
                prop_assert_eq!(
                    lineage(&evidence, &path, &version),
                    plain_lineage(&history, &unclear, &path, &version)
                );
            }
        }
    }
}
