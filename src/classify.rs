//! Compare retained versions with the command's post-state and Git's reachable copies.
mod history;
mod index;
mod ownership;
mod renames;
mod sets;
use crate::{
    capture::{Moves, Names},
    database,
    journal::{self, AgentChange, Effect, Record},
    lookup::ByName,
    rules::{Breaker, Policy, Rule},
};
use anyhow::{Result, bail};
use index::Index;
pub use index::Indexes;
pub use renames::Renames;
use serde::{Deserialize, Serialize};
pub use sets::{Left, Skip, Skipped, Why};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::{self, File},
    io::{self, Read, Seek, Write},
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime},
};

pub fn git_database(path: &Path) -> bool {
    path.iter().any(|p| p == ".git")
}

/// The repository of the file that was at `path` when the command started,
/// by the name that its folder had then.
fn repository(path: &Path, policy: &Policy, moves: &Moves) -> Option<PathBuf> {
    repository_below(path, policy.user_home.as_deref(), moves)
}

/// The nearest folder above `path` with a `.git`, no higher than the home
/// folder when the path is in it.
fn repository_below(path: &Path, user_home: Option<&Path>, moves: &Moves) -> Option<PathBuf> {
    path.parent()
        .into_iter()
        .flat_map(|p| crate::rules::ancestors(p, user_home))
        .find(|p| moves.now(p).join(".git").exists())
        .map(Path::to_owned)
}

/// Whether git's index names `path` at this moment. An error means that git
/// couldn't say.
pub fn tracked_now(path: &Path, folder: &Path) -> Result<bool> {
    let user_home = crate::paths::user_home().map(|p| fs::canonicalize(&p).unwrap_or(p));
    let Some(root) = repository_below(path, user_home.as_deref(), &Moves::default()) else {
        return Ok(false);
    };
    let name = path
        .strip_prefix(&root)?
        .to_str()
        .ok_or_else(|| io::Error::other("a name that isn't UTF-8"))?;
    let args = ["--literal-pathspecs", "ls-files", "-z", "--", name];
    let (code, listed) = git(&root, folder, &args, b"")?;
    if code != 0 {
        bail!("git index query failed");
    }
    Ok(listed.split(|&b| b == 0).any(|n| n == name.as_bytes()))
}

#[cfg_attr(test, derive(Debug))]
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct Birth {
    dev: u64,
    ino: u64,
    created: SystemTime,
}

impl Birth {
    pub fn read(path: &Path) -> Option<Self> {
        let st = fs::symlink_metadata(path).ok()?;
        Some(Self {
            dev: st.dev(),
            ino: st.ino(),
            created: st.created().ok()?,
        })
    }

    /// The same file as a recorded state with a birth time.
    pub fn matches(&self, state: &journal::State) -> bool {
        let Some((sec, nsec)) = state.incarnation.birth else {
            return false;
        };
        let Ok(sec) = u64::try_from(sec) else {
            return false;
        };
        self.dev == state.dev
            && self.ino == state.ino
            && self.created == SystemTime::UNIX_EPOCH + Duration::new(sec, nsec)
    }
}

struct Change<'a> {
    path: PathBuf,
    effect: &'a Effect,
    /// Saqta kept the old version, in `retained`. Without one the change can
    /// only be counted: no rule can put the file back.
    kept: bool,
    retained: PathBuf,
    removed: bool,
    replaced: bool,
    current: Option<(PathBuf, journal::State)>,
    git_post_matches: bool,
    agent: bool,
    tracked: bool,
    /// Git answered for this path's repository.
    classified: bool,
    ignored: bool,
    clean: bool,
    git_has: Option<bool>,
    in_stash: bool,
}

impl Change<'_> {
    /// The change is to an old version that a person may miss: not the
    /// agent's own, or one Git still has.
    fn matters(&self, policy: &Policy) -> bool {
        // An ignored file is usually output. Without a kept version no rule
        // can speak for a precious one, so the notice does.
        let wanted = !self.ignored
            || policy.config_file(&self.path)
            || (!self.kept && policy.precious(&self.path));
        !self.agent && !self.in_stash && !git_database(&self.path) && !self.clean && wanted
    }
}

pub struct Decision {
    pub policy: Policy,
    pub groups: BTreeMap<Rule, BTreeSet<PathBuf>>,
    pub valuable: usize,
    /// Files like the `valuable` ones, but whose old version Saqta couldn't
    /// keep.
    pub not_kept: usize,
    pub interrupted_locks: BTreeSet<u64>,
    /// Changes exempted as the agent's, with the test that decided each.
    pub agent_changes: Vec<AgentChange>,
    /// Changes the rules could not check, with the reason: never held,
    /// counted in the kept notice (decision 0050).
    pub unclassified: Vec<(String, String)>,
    /// The databases that the named files belong to. A hold puts back every
    /// file of each, or none (decision 0065).
    pub sets: BTreeSet<PathBuf>,
    /// The databases that a rule named and that stay as the command left
    /// them.
    pub left: Vec<Left>,
    /// The paths that the hold left as they are, because it could not put
    /// them back safely or they belong to such a path (decision 0066).
    pub skipped: BTreeMap<PathBuf, Skipped>,
}

impl Decision {
    pub fn rule(&self) -> Option<Rule> {
        self.groups.keys().next().copied()
    }
    pub fn names(&self) -> BTreeSet<PathBuf> {
        self.groups.values().flatten().cloned().collect()
    }

    /// Whether the file that `e` took away or changed at `path` is one that
    /// the rules could hold. Tools rebuild the others, and one file of a git
    /// repository alone would change the repository.
    pub fn could_hold(&self, e: &Effect, path: &Path) -> bool {
        !rebuilt(e, path, &self.policy) && !git_database(path)
    }

    /// Take the database `base` out of the hold: no rule names a file of it
    /// any more. R1 stopped the command, so its group stays, even empty.
    pub fn leave(&mut self, base: &Path, why: Why) {
        let members = database::members(base);
        let mut names = BTreeSet::new();
        for group in self.groups.values_mut() {
            names.extend(members.iter().filter_map(|member| group.take(member)));
        }
        self.groups
            .retain(|rule, names| *rule == Rule::R1 || !names.is_empty());
        self.sets.remove(base);
        self.left.push(Left {
            base: base.to_owned(),
            names,
            why,
        });
    }

    /// Take `paths` out of the hold: they stay as they are, each for its
    /// reason (decision 0066). The `roots` have the reason themselves, and
    /// the others belong to one of them. No rule names the paths any more,
    /// and a database with a file among them is no set of the hold. R1
    /// stopped the command, so its group stays, even empty.
    pub fn skip(&mut self, paths: &BTreeMap<PathBuf, Skip>, roots: &BTreeSet<PathBuf>) {
        let named = self.names();
        for group in self.groups.values_mut() {
            group.retain(|name| !paths.contains_key(name));
        }
        self.groups
            .retain(|rule, names| *rule == Rule::R1 || !names.is_empty());
        self.sets.retain(|base| {
            !database::members(base)
                .iter()
                .any(|member| paths.contains_key(member))
        });
        for (path, why) in paths {
            let skipped = Skipped {
                why: *why,
                named: named.contains(path),
                tied: !roots.contains(path),
            };
            self.skipped.insert(path.clone(), skipped);
        }
    }
}

/// Tools rebuild the file that `e` changed, so no rule looks at it. `path` is
/// the name it is judged by.
fn rebuilt(e: &Effect, path: &Path, policy: &Policy) -> bool {
    !e.note.ordinary && (e.note.regenerable || policy.regenerable(path))
}

pub fn applied(record: &Record, e: &Effect) -> bool {
    record.outcomes.get(&e.seq) == Some(&true)
        && !matches!(e.op.as_str(), "blocked" | "not protected" | "expired")
}

/// What is where the command left a file.
struct Ends<'a> {
    posts: &'a journal::PostStates,
    names: Names<'a>,
    root: std::os::fd::OwnedFd,
}

impl Ends<'_> {
    fn state(&self, path: &Path) -> Result<Option<journal::State>, String> {
        let name = journal::display(path);
        if let Some(reason) = self.posts.unknown.get(&name) {
            return Err(format!("post-state unknown: {reason}"));
        }
        match self.posts.known.get(&name) {
            Some(state) => Ok(state.clone()),
            None => crate::restore::current_secure(self.root.as_raw_fd(), path)
                .map_err(|error| format!("cannot read {name}: {error}")),
        }
    }

    /// What the file judged by `original` is now, and where; None when the
    /// command deleted it (decision 0064). `current` is its last name: there
    /// it can be the file itself, or what the command made in its place. If it
    /// is gone from there, what the command made at its first name replaced
    /// it. Another file from before the command that was only moved to either
    /// name is no replacement, unless the command never moved this one.
    fn of(
        &self,
        original: &Path,
        current: PathBuf,
    ) -> Result<Option<(PathBuf, journal::State)>, String> {
        if current == original {
            return Ok(self.state(original)?.map(|s| (current, s)));
        }
        for name in [current.as_path(), original] {
            if !self.names.another(name, original)
                && let Some(state) = self.state(name)?
            {
                return Ok(Some((name.to_owned(), state)));
            }
        }
        Ok(None)
    }
}

fn open_regular(path: &Path) -> io::Result<File> {
    let fd = crate::sys::open_at(
        libc::AT_FDCWD,
        &std::ffi::CString::new(path.as_os_str().as_bytes())?,
        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        0,
    )?;
    let file = File::from(fd);
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("expected a regular file"));
    }
    Ok(file)
}

fn same_prefix(saved: &Path, current: &Path, old: &journal::State, new: &journal::State) -> bool {
    if old.mode & libc::S_IFMT != new.mode & libc::S_IFMT || old.size > new.size {
        return false;
    }
    if old.same_inode(new) && old == new {
        return true;
    }
    match old.mode & libc::S_IFMT {
        libc::S_IFLNK => fs::read_link(saved)
            .ok()
            .zip(fs::read_link(current).ok())
            .is_some_and(|(a, b)| a == b),
        libc::S_IFREG => {
            let (Ok(mut a), Ok(mut b)) = (open_regular(saved), open_regular(current)) else {
                return false;
            };
            let (mut aa, mut bb) = ([0; 32768], [0; 32768]);
            let mut remaining = old.size.max(0) as usize;
            while remaining > 0 {
                let n = remaining.min(aa.len());
                if a.read_exact(&mut aa[..n]).is_err()
                    || b.read_exact(&mut bb[..n]).is_err()
                    || aa[..n] != bb[..n]
                {
                    return false;
                }
                remaining -= n;
            }
            true
        }
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn evaluate(
    home: &Path,
    record: &Record,
    folder: &Path,
    quarantine: &Path,
    policy: &Policy,
    indexes: &Indexes,
    names: Names<'_>,
    breaker: Option<&Breaker>,
    after: u64,
) -> Result<Decision> {
    let posts = journal::post_states(folder)?;
    let effects: Vec<_> = record
        .effects
        .iter()
        .filter(|e| applied(record, e))
        .collect();
    let renames = Renames::new(effects.iter().copied());
    let ends = Ends {
        posts: &posts,
        names,
        root: crate::sys::open_at(libc::AT_FDCWD, c"/", libc::O_PATH | libc::O_DIRECTORY, 0)?,
    };
    // Each file's first kept version, by effect number. A file that the
    // command made can have the first name of one that it moved away.
    let mut seen: BTreeMap<(bool, PathBuf), u64> = BTreeMap::new();
    let mut unclassified: Vec<(String, String, &Effect)> = Vec::new();
    let mut changes = Vec::new();
    for e in &effects {
        let Some(before) = &e.note.before else {
            continue;
        };
        if before.directory()
            || e.quarantine.is_empty()
            || !matches!(e.op.as_str(), "delete" | "modify")
        {
            continue;
        }
        // One change Saqta can't check never costs the others: it is not
        // held, and the kept notice counts it (decision 0050).
        let (original, current) = match renames.trace(e, &e.path) {
            Ok(names) => names,
            Err(error) => {
                if e.seq > after || breaker.is_some() {
                    unclassified.push((e.path.clone(), error.to_string(), *e));
                }
                continue;
            }
        };
        let file = (e.note.agent_created, original.clone());
        if e.seq <= after && breaker.is_none() || seen.contains_key(&file) {
            continue;
        }
        // What tools rebuild is skipped below each time it changes.
        if !e.note.regenerable {
            seen.insert(file, e.seq);
        }
        let retained = quarantine.join(&e.quarantine);
        let new = match ends.of(&original, current) {
            Ok(new) => new,
            Err(reason) => {
                unclassified.push((journal::display(&original), reason, *e));
                continue;
            }
        };
        // A kept version that is gone or is another file shows nothing.
        let prefix = e.fault.is_none()
            && new
                .as_ref()
                .is_some_and(|(at, st)| same_prefix(&retained, at, before, st));
        if prefix
            && new
                .as_ref()
                .is_some_and(|(_, st)| st.mode == before.mode && st.size == before.size)
        {
            continue;
        }
        if rebuilt(e, &original, policy) {
            continue;
        }
        changes.push(Change {
            path: original,
            effect: e,
            kept: true,
            retained,
            removed: new.is_none(),
            current: new,
            replaced: !prefix,
            git_post_matches: false,
            agent: e.note.agent_created && e.fault.is_none(),
            tracked: false,
            classified: false,
            ignored: false,
            clean: false,
            git_has: None,
            in_stash: false,
        });
    }
    // Versions Saqta couldn't keep. A hold's message has its own line for
    // them, so a stopped command needs no count.
    let gaps = record.effects.iter().filter(|e| {
        breaker.is_none()
            && e.seq > after
            && e.op == "not protected"
            && record.outcomes.get(&e.seq) != Some(&false)
    });
    let mut not_kept = BTreeSet::new();
    for e in gaps {
        let (name, Some(before)) = e.replaced() else {
            continue;
        };
        if before.directory() {
            continue;
        }
        let Ok((original, current)) = renames.trace(e, name) else {
            continue;
        };
        // The version from before the command is what counts: a later one
        // that Saqta missed changes nothing about undo.
        let file = (e.note.agent_created, original.clone());
        if seen.get(&file).is_some_and(|&first| first < e.seq) || !not_kept.insert(file) {
            continue;
        }
        let new = ends.of(&original, current).unwrap_or(None);
        // Opened for writing, but not written.
        if new
            .as_ref()
            .is_some_and(|(_, new)| ownership::same_version(before, new) && before.mode == new.mode)
        {
            continue;
        }
        if rebuilt(e, &original, policy) {
            continue;
        }
        changes.push(Change {
            path: original,
            effect: e,
            kept: false,
            retained: PathBuf::new(),
            removed: new.is_none(),
            current: new,
            replaced: true,
            git_post_matches: false,
            agent: e.note.agent_created,
            tracked: false,
            classified: false,
            ignored: false,
            clean: false,
            git_has: None,
            in_stash: false,
        });
    }
    sets::drop_no_loss(&mut changes, &ends);
    let mut decision = Decision {
        policy: policy.clone(),
        groups: BTreeMap::new(),
        valuable: 0,
        not_kept: 0,
        interrupted_locks: BTreeSet::new(),
        agent_changes: Vec::new(),
        unclassified: Vec::new(),
        sets: BTreeSet::new(),
        left: Vec::new(),
        skipped: BTreeMap::new(),
    };
    for (name, reason, e) in unclassified {
        let skipped = journal::path(&name).map_or(e.note.regenerable, |p| {
            rebuilt(e, &p, policy) || git_database(&p)
        });
        if !skipped && !e.note.agent_created {
            decision.valuable += 1;
        }
        decision.unclassified.push((name, reason));
    }
    if breaker.is_some() {
        decision.groups.insert(Rule::R1, BTreeSet::new());
    }

    let mut repositories: BTreeMap<PathBuf, Vec<usize>> = BTreeMap::new();
    for (i, c) in changes.iter().enumerate() {
        if !git_database(&c.path)
            && let Some(root) = repository(&c.path, policy, names.moves)
        {
            repositories.entry(root).or_default().push(i);
        }
    }
    let mut views = BTreeMap::new();
    for (root, entries) in repositories {
        let initial = indexes.first(&root);
        match git_classify(&root, names.moves, folder, &mut changes, &entries, initial) {
            Ok(view) => {
                for &i in &entries {
                    changes[i].classified = true;
                }
                views.insert(root, view);
            }
            Err(error) => diagnose(folder, &error),
        }
    }
    let context = ownership::Context {
        home,
        session: record.meta.session.as_deref(),
        current: record.meta.id,
        policy,
        indexes,
        moves: names.moves,
        folder,
    };
    decision.agent_changes = assign_owners(&mut changes, &context, &mut views, breaker.is_some());

    let untracked = changes
        .iter()
        .filter(|c| {
            c.kept && c.git_has == Some(false) && !c.tracked && !c.ignored && c.removed && !c.agent
        })
        .count();
    let not_kept: BTreeSet<PathBuf> = changes
        .iter()
        .filter(|c| !c.kept && c.matters(policy))
        .map(|c| c.path.clone())
        .collect();
    decision.not_kept = not_kept.len();
    for c in changes.iter().filter(|c| c.kept) {
        let database = git_database(&c.path);
        let candidates = [
            (
                Rule::R2,
                c.tracked
                    && c.git_has == Some(false)
                    && (c.removed || c.git_post_matches)
                    && !c.agent,
            ),
            (
                Rule::R3,
                c.git_has == Some(false)
                    && !c.tracked
                    && !c.ignored
                    && c.removed
                    && !c.agent
                    && untracked > policy.max_untracked,
            ),
            (
                Rule::R4,
                (c.replaced
                    || c.effect.op == "delete"
                    || c.effect.flags & libc::O_TRUNC as u64 != 0)
                    && !c.agent
                    && !c.in_stash
                    && policy.precious(&c.path),
            ),
            (Rule::R5, c.replaced && database && !c.effect.note.git),
            (Rule::R6, c.replaced && policy.irreplaceable(&c.path)),
        ];
        let rule = candidates
            .into_iter()
            .find_map(|(rule, applies)| applies.then_some(rule));
        if let Some(breaker) = breaker {
            if (c.removed && !c.agent && c.git_has != Some(true))
                || breaker.counted(&c.path)
                || rule.is_some()
            {
                let group = decision.groups.entry(Rule::R1).or_default();
                group.insert(c.path.clone());
            }
        } else if let Some(rule) = rule {
            let group = decision.groups.entry(rule).or_default();
            group.insert(c.path.clone());
        } else if c.matters(policy) && !not_kept.contains(&c.path) {
            decision.valuable += 1;
        }
    }
    let names = decision.names();
    if names.is_empty() {
        return Ok(decision);
    }
    let effects = ByName::new(&record.effects);
    decision.sets = sets::named(&names, &changes, &ends, &effects);
    // An earlier assessment covered the effects up to `after`, unless R1 puts
    // back everything.
    let since = if breaker.is_some() { 0 } else { after };
    for base in decision.sets.clone() {
        if let Some(reason) = sets::incomplete(&base, record, &effects, &posts, quarantine, since) {
            decision.leave(&base, Why::Incomplete(reason));
        }
    }
    Ok(decision)
}

/// Whether a change needs to know if it is the agent's: a rule or the kept
/// notice would treat the agent's change differently from the person's.
fn needs_owner(c: &Change<'_>, policy: &Policy, breaker: bool) -> bool {
    if c.agent || git_database(&c.path) {
        return false;
    }
    let r1 = breaker && c.removed && c.git_has != Some(true);
    let r2 = c.tracked && c.git_has == Some(false) && (c.removed || c.git_post_matches);
    let r3 = c.git_has == Some(false) && !c.tracked && !c.ignored && c.removed;
    let r4 = (c.replaced || c.effect.op == "delete" || c.effect.flags & libc::O_TRUNC as u64 != 0)
        && !c.in_stash
        && policy.precious(&c.path);
    let kept = !breaker && !c.in_stash && !c.clean && (!c.ignored || policy.config_file(&c.path));
    r1 || r2 || r3 || r4 || kept
}

/// The changes that need an owner, each with the version it destroyed. A
/// change without a recorded version is skipped alone: it stays the person's.
fn to_decide<'a>(
    changes: &[Change<'a>],
    policy: &Policy,
    breaker: bool,
) -> Vec<(usize, &'a journal::State)> {
    changes
        .iter()
        .enumerate()
        .filter(|(_, c)| needs_owner(c, policy, breaker))
        // An entry whose kept version is gone or is another file never
        // proves that a file is the agent's (decision 0067).
        .filter(|(_, c)| c.effect.fault.is_none())
        .filter_map(|(i, c)| {
            let effect: &'a Effect = c.effect;
            effect.note.before.as_ref().map(|v| (i, v))
        })
        .collect()
}

/// Decide who made each change that needs it, and mark the agent's.
fn assign_owners(
    changes: &mut [Change<'_>],
    context: &ownership::Context<'_>,
    views: &mut BTreeMap<PathBuf, GitView>,
    breaker: bool,
) -> Vec<AgentChange> {
    let mut owned: Vec<AgentChange> = changes
        .iter()
        .filter(|c| c.agent)
        .map(|c| AgentChange {
            path: journal::display(&c.path),
            test: "created by this command".into(),
            commands: Vec::new(),
        })
        .collect();
    let (needed, versions): (Vec<usize>, Vec<&journal::State>) =
        to_decide(changes, context.policy, breaker)
            .into_iter()
            .unzip();
    // An assessment with nothing to decide reads no earlier command.
    if needed.is_empty() {
        return owned;
    }
    let queries: Vec<ownership::Query<'_>> = needed
        .iter()
        .zip(versions)
        .map(|(&i, version)| ownership::Query {
            path: &changes[i].path,
            version,
            // Without Git's answer, only the stricter test applies.
            tracked: changes[i].tracked
                || (!changes[i].classified
                    && repository(&changes[i].path, context.policy, context.moves).is_some()),
        })
        .collect();
    let started = Instant::now();
    let (verdicts, mut stats) = ownership::decide(&queries, context, views);
    let elapsed = started.elapsed().as_micros();
    for (&i, verdict) in needed.iter().zip(verdicts) {
        if let Some(change) = verdict {
            changes[i].agent = true;
            owned.push(change);
        }
    }
    stats.queries = needed.len();
    let _ = journal::json_write(
        &context.folder.join("ownership-stats.json"),
        &serde_json::json!({"stats": stats, "micros": elapsed}),
    );
    owned
}

fn diagnose(folder: &Path, error: &anyhow::Error) {
    if let Ok(mut log) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(folder.join("rules-diagnostics"))
    {
        let _ = writeln!(log, "{error:#}");
    }
}

/// Git's view of one repository at assessment time: the blobs in its index,
/// HEAD and stash. Kept from the classification for the ownership tests.
struct GitView {
    /// None when the index hasn't changed since the command's first look.
    index: Option<Vec<u8>>,
    head: Vec<u8>,
    stash: Vec<u8>,
}

impl GitView {
    /// Query a repository the classification didn't. Returns the number of
    /// git processes too.
    fn load(root: &Path, folder: &Path) -> Result<(Self, usize)> {
        let (code, index) = git(root, folder, &["ls-files", "-sz"], b"")?;
        if code != 0 {
            bail!("git index query failed");
        }
        let view = Self {
            index: Some(index),
            head: head_tree(root, folder)?,
            stash: stash_objects(root, folder)?,
        };
        Ok((view, 3))
    }

    fn blobs<'a>(&'a self, initial: Option<&'a Index>) -> HashSet<&'a [u8]> {
        let mut blobs: HashSet<&[u8]> = match &self.index {
            Some(index) => git_entries(index).into_values().flatten().collect(),
            None => initial.map(Index::blobs).into_iter().flatten().collect(),
        };
        blobs.extend(git_entries(&self.head).into_values().flatten());
        blobs.extend(self.stash.split(|&b| b == b'\n').filter(|h| !h.is_empty()));
        blobs
    }
}

fn git(root: &Path, folder: &Path, args: &[&str], input: &[u8]) -> Result<(i32, Vec<u8>)> {
    git_with(root, folder, None, args, input)
}

/// Ask git about the repository in `git_dir`, wherever its work tree is.
pub(crate) fn ask_repository(
    git_dir: &Path,
    folder: &Path,
    args: &[&str],
    input: &[u8],
) -> Result<(i32, Vec<u8>)> {
    let args: Vec<&str> = ["--git-dir=."].iter().chain(args).copied().collect();
    let answer = git(git_dir, folder, &args, input);
    if answer.is_err() {
        for name in ["git-query", "git-result"] {
            let _ = fs::remove_file(folder.join(name));
        }
    }
    answer
}

/// How long git may take to answer.
fn query_limit() -> Duration {
    #[cfg(debug_assertions)]
    if std::env::var_os("SAQTA_TEST_SLOW_GIT").is_some_and(|s| s == "1") {
        return Duration::ZERO;
    }
    Duration::from_secs(5)
}

/// Ask git, with another file as its index when `index` names one.
fn git_with(
    root: &Path,
    folder: &Path,
    index: Option<&Path>,
    args: &[&str],
    input: &[u8],
) -> Result<(i32, Vec<u8>)> {
    let binary =
        crate::git::binary().ok_or_else(|| io::Error::other("system git is unavailable"))?;
    let scratch = folder.join("git-query");
    let mut data = journal::private_file(&scratch)?;
    data.set_len(0)?;
    data.write_all(input)?;
    data.rewind()?;
    let result = folder.join("git-result");
    let output = journal::private_file(&result)?;
    output.set_len(0)?;
    let mut command = Command::new(binary);
    for (key, _) in std::env::vars_os() {
        if key.as_bytes().starts_with(b"GIT_") {
            command.env_remove(key);
        }
    }
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    let mut cmd = command
        .args([
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "protocol.allow=never",
        ])
        .args(args)
        .current_dir(root)
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::from(data))
        .stdout(Stdio::from(output))
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + query_limit();
    let code = loop {
        if let Some(status) = cmd.try_wait()? {
            break status.code().unwrap_or(125);
        }
        if Instant::now() >= deadline || fs::metadata(&result)?.len() > 64 * 1024 * 1024 {
            let _ = cmd.kill();
            cmd.wait()?;
            bail!("git query exceeded its time or output limit");
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    let mut output = Vec::new();
    File::open(&result)?
        .take(64 * 1024 * 1024 + 1)
        .read_to_end(&mut output)?;
    fs::remove_file(&scratch)?;
    fs::remove_file(&result)?;
    if output.len() > 64 * 1024 * 1024 {
        bail!("git query exceeded its output limit");
    }
    Ok((code, output))
}

/// `root` is the repository's name from when the command started.
fn git_classify(
    root: &Path,
    moves: &Moves,
    folder: &Path,
    changes: &mut [Change<'_>],
    entries: &[usize],
    initial: Option<&Index>,
) -> Result<GitView> {
    let names: Vec<_> = entries
        .iter()
        .map(|&i| {
            changes[i]
                .path
                .strip_prefix(root)
                .map(|p| p.as_os_str().as_bytes())
        })
        .collect::<Result<_, _>>()?;
    let root = &*moves.now(root);
    let mut final_index = None;
    let index = if let Some(current) = initial.and_then(|index| index.current_hashes(root)) {
        current
    } else {
        let (code, data) = git(root, folder, &["ls-files", "-sz"], b"")?;
        if code != 0 {
            bail!("git index query failed");
        }
        git_entries(final_index.insert(data))
    };
    let index_blobs: HashSet<_> = index.values().flatten().copied().collect();
    let head_tree = head_tree(root, folder)?;
    let head = git_entries(&head_tree);
    let head_blobs: HashSet<_> = head.values().flatten().copied().collect();
    let stdin: Vec<_> = names
        .iter()
        .flat_map(|p| p.iter().copied().chain([0]))
        .collect();
    let ignored = git_ignored(root, folder, &names)?;
    let stash_objects = stash_objects(root, folder)?;
    let stash_blobs: HashSet<_> = stash_objects.split(|&b| b == b'\n').collect();
    let attributes = git_attributes(root, folder, &stdin, names.len())?;
    let mut batch = HashBatch::new(folder);
    let mut queries = Vec::with_capacity(entries.len());
    for (position, &i) in entries.iter().enumerate() {
        let c = &changes[i];
        let before = c
            .effect
            .note
            .before
            .as_ref()
            .ok_or_else(|| io::Error::other("missing Git pre-image state"))?;
        let attributes = &attributes[position];
        let name = names[position];
        // A kept version that is gone or is another file has no bytes to
        // ask Git about, and its entry proves nothing: Git doesn't have it.
        let faulty = c.effect.fault.is_some();
        let stat_match = initial
            .and_then(|v| v.entry(name))
            .filter(|v| !faulty && v.stat_matches(before));
        let matched = stat_match.is_some();
        let old = if matched || !c.kept || faulty {
            None
        } else {
            Some(batch.add(&c.retained, before, attributes)?)
        };
        let tracked = initial.is_some_and(|v| v.entry(name).is_some())
            || index.contains_key(name)
            || head.contains_key(name);
        let new = c
            .current
            .as_ref()
            .filter(|(_, s)| {
                tracked
                    && !matched
                    && c.kept
                    && matches!(s.mode & libc::S_IFMT, libc::S_IFREG | libc::S_IFLNK)
            })
            .map(|(p, s)| batch.add(p, s, attributes))
            .transpose()?;
        queries.push((matched, old, new));
    }
    let hashes = batch.run(root)?;
    let names: Vec<_> = names.into_iter().map(<[u8]>::to_vec).collect();
    for ((&i, name), (matched, old, new)) in entries.iter().zip(names).zip(queries) {
        let name = name.as_slice();
        let head = head.get(name);
        let indexed = index.get(name);
        let previous = initial.and_then(|index| index.entry(name));
        let current = &mut changes[i];
        current.tracked = previous.is_some() || indexed.is_some() || head.is_some();
        let mut old_hashes = old
            .iter()
            .flat_map(|query| query.hashes(&hashes))
            .chain(previous.filter(|_| matched).map(|v| v.hash.as_slice()));
        let previous_clean = old_hashes
            .clone()
            .any(|hash| initial.is_some_and(|v| v.has_at(name, hash)));
        let index_changed = previous
            .is_some_and(|entry| indexed.is_none_or(|v| !v.contains(&entry.hash.as_slice())));
        current.clean = (previous_clean && index_changed)
            || old_hashes.clone().any(|hash| {
                head.is_some_and(|v| v.contains(&hash))
                    && indexed.is_some_and(|v| v.len() == 1 && v.contains(&hash))
            });
        current.ignored = ignored.contains(name) && !in_index(&index, name);
        current.in_stash = old_hashes.clone().any(|hash| stash_blobs.contains(hash));
        let known = previous_clean
            || old_hashes.any(|hash| index_blobs.contains(hash) || head_blobs.contains(hash))
            || current.in_stash;
        current.git_has = (known || !old.as_ref().is_some_and(|v| v.uncertain)).then_some(known);
        current.git_post_matches = new.is_some_and(|query| {
            query.hashes(&hashes).any(|hash| {
                indexed.is_some_and(|v| v.contains(&hash))
                    || head.is_some_and(|v| v.contains(&hash))
            })
        });
    }
    drop(index);
    Ok(GitView {
        index: final_index,
        head: head_tree,
        stash: stash_objects,
    })
}

/// Which of `names` git's ignore rules match, whatever its index says: git
/// compares each name with the whole index, and `in_index` looks it up.
fn git_ignored(root: &Path, folder: &Path, names: &[&[u8]]) -> Result<HashSet<Vec<u8>>> {
    // A name that starts with a colon would be pathspec magic.
    const PLAIN: &[u8] = b"./";
    let input: Vec<u8> = names
        .iter()
        .flat_map(|name| [PLAIN, name, b"\0"].concat())
        .collect();
    let args = ["check-ignore", "-z", "--no-index", "--stdin"];
    let (code, ignored) = git(root, folder, &args, &input)?;
    if code > 1 {
        bail!("git ignore query failed");
    }
    Ok(ignored
        .split(|&b| b == 0)
        .filter_map(|name| Some(name.strip_prefix(PLAIN)?.to_vec()))
        .collect())
}

/// Git's index has `name`, as a file or as a folder of files.
fn in_index<T>(index: &BTreeMap<&[u8], T>, name: &[u8]) -> bool {
    // `a-b` sorts between `a` and `a/x`, so these are two lookups.
    let below = [name, b"/"].concat();
    index.contains_key(name)
        || index
            .range(below.as_slice()..)
            .next()
            .is_some_and(|(next, _)| next.starts_with(&below))
}

/// A deletion whose index stat could not prove that Git has the retained bytes.
pub struct GitDeletion {
    pub root: PathBuf,
    pub path: PathBuf,
    pub before: journal::State,
    pub retained: PathBuf,
    pub tracked: bool,
}

pub fn confirm_deletions(
    deletes: Vec<GitDeletion>,
    indexes: &Indexes,
    moves: &Moves,
    folder: &Path,
) -> Vec<GitDeletion> {
    let mut repos: BTreeMap<PathBuf, Vec<GitDeletion>> = BTreeMap::new();
    for deletion in deletes {
        repos
            .entry(deletion.root.clone())
            .or_default()
            .push(deletion);
    }
    let mut confirmed = Vec::new();
    for (root, candidates) in repos {
        let result = (|| -> Result<Vec<bool>> {
            let index = indexes
                .get(&root)
                .ok_or_else(|| io::Error::other("missing initial Git index"))?;
            let names = candidates
                .iter()
                .map(|c| c.path.strip_prefix(&root).map(|p| p.as_os_str().as_bytes()))
                .collect::<Result<Vec<_>, _>>()?;
            let root = &*moves.now(&root);
            let input = names
                .iter()
                .flat_map(|p| p.iter().copied().chain([0]))
                .collect::<Vec<_>>();
            let attrs = git_attributes(root, folder, &input, names.len())?;
            let mut batch = HashBatch::new(folder);
            let queries = candidates
                .iter()
                .zip(&attrs)
                .map(|(c, attrs)| batch.add(&c.retained, &c.before, attrs))
                .collect::<Result<Vec<_>>>()?;
            let hashes = batch.run(root)?;
            let objects = stash_objects(root, folder)?;
            let stash: HashSet<_> = objects.split(|&b| b == b'\n').collect();
            let head = if candidates.iter().any(|c| c.tracked) {
                head_tree(root, folder)?
            } else {
                Vec::new()
            };
            let head = git_entries(&head);
            let head_blobs: HashSet<_> = head.values().flatten().copied().collect();
            Ok(queries
                .iter()
                .zip(names)
                .zip(&candidates)
                .map(|((query, name), c)| {
                    !query.uncertain
                        && !query.hashes(&hashes).any(|hash| {
                            (c.tracked && (index.has_at(name, hash) || head_blobs.contains(hash)))
                                || stash.contains(hash)
                        })
                })
                .collect())
        })();
        match result {
            Ok(removed) => confirmed.extend(
                candidates
                    .into_iter()
                    .zip(removed)
                    .filter_map(|(deletion, removed)| removed.then_some(deletion)),
            ),
            Err(error) => {
                if let Ok(mut log) = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(folder.join("rules-diagnostics"))
                {
                    let _ = writeln!(log, "{error:#}");
                }
            }
        }
    }
    confirmed
}

fn head_tree(root: &Path, folder: &Path) -> Result<Vec<u8>> {
    let (code, head) = git(root, folder, &["ls-tree", "-rz", "HEAD"], b"")?;
    if code != 0
        && git(
            root,
            folder,
            &["rev-parse", "--verify", "--quiet", "HEAD"],
            b"",
        )?
        .0 != 1
    {
        bail!("git HEAD query failed");
    }
    Ok(head)
}

fn stash_objects(root: &Path, folder: &Path) -> Result<Vec<u8>> {
    let (code, stashes) = git(
        root,
        folder,
        &["reflog", "show", "--format=%H %P", "refs/stash"],
        b"",
    )?;
    if code != 0
        && git(
            root,
            folder,
            &["show-ref", "--verify", "--quiet", "refs/stash"],
            b"",
        )?
        .0 != 1
    {
        bail!("git stash reflog query failed");
    }
    let mut trees = Vec::new();
    for stash in stashes.split(|&b| b == b'\n').filter(|row| !row.is_empty()) {
        // Parents 2 and 3 retain the index and untracked files. The first is
        // the old base commit, which isn't itself a stash snapshot.
        for hash in stash
            .split(|&b| b == b' ')
            .enumerate()
            .filter_map(|(i, h)| (i != 1).then_some(h))
        {
            if !matches!(hash.len(), 40 | 64) || !hash.iter().all(u8::is_ascii_hexdigit) {
                bail!("invalid git stash reflog output");
            }
            trees.extend(hash);
            trees.extend_from_slice(b"^{tree}\n");
        }
    }
    if trees.is_empty() {
        Ok(Vec::new())
    } else {
        let (code, objects) = git(
            root,
            folder,
            &["rev-list", "--objects", "--no-object-names", "--stdin"],
            &trees,
        )?;
        if code != 0 {
            bail!("git stash tree query failed");
        }
        Ok(objects)
    }
}
struct HashQuery {
    raw: usize,
    normalized: Option<usize>,
    uncertain: bool,
}

impl HashQuery {
    fn hashes<'a>(&self, values: &'a [Vec<u8>]) -> impl Iterator<Item = &'a [u8]> + Clone {
        std::iter::once(values[self.raw].as_slice())
            .chain(self.normalized.map(|i| values[i].as_slice()))
    }
}

struct HashBatch<'a> {
    folder: &'a Path,
    input: Vec<u8>,
    staged: Vec<PathBuf>,
    next: usize,
}

impl<'a> HashBatch<'a> {
    fn new(folder: &'a Path) -> Self {
        Self {
            folder,
            input: Vec::new(),
            staged: Vec::new(),
            next: 0,
        }
    }
    fn add(
        &mut self,
        path: &Path,
        state: &journal::State,
        attrs: &Attributes,
    ) -> Result<HashQuery> {
        let symlink = state.mode & libc::S_IFMT == libc::S_IFLNK;
        let source = if symlink {
            stage_hash(
                self.folder,
                &mut self.staged,
                fs::read_link(path)?.as_os_str().as_bytes(),
            )?
        } else {
            open_regular(path)?;
            path.to_owned()
        };
        let raw = self.next;
        self.next += 1;
        hash_path(&mut self.input, &source)?;
        let mut uncertain = !symlink && attrs.external;
        let mut normalized = None;
        if !symlink && attrs.crlf {
            if state.size <= 16 * 1024 * 1024 {
                let mut bytes = Vec::new();
                open_regular(&source)?
                    .take(16 * 1024 * 1024 + 1)
                    .read_to_end(&mut bytes)?;
                if bytes.len() > 16 * 1024 * 1024 {
                    uncertain = true;
                } else if bytes.windows(2).any(|w| w == b"\r\n") && !bytes.contains(&0) {
                    let unix = bytes
                        .iter()
                        .enumerate()
                        .filter_map(|(i, &b)| {
                            (b != b'\r' || bytes.get(i + 1) != Some(&b'\n')).then_some(b)
                        })
                        .collect::<Vec<_>>();
                    let source = stage_hash(self.folder, &mut self.staged, &unix)?;
                    hash_path(&mut self.input, &source)?;
                    normalized = Some(self.next);
                    self.next += 1;
                }
            } else {
                uncertain = true;
            }
        }
        Ok(HashQuery {
            raw,
            normalized,
            uncertain,
        })
    }
    fn run(self, root: &Path) -> Result<Vec<Vec<u8>>> {
        if self.input.is_empty() {
            return Ok(Vec::new());
        }
        let (code, hashes) = git(
            root,
            self.folder,
            &["hash-object", "--no-filters", "--stdin-paths"],
            &self.input,
        )?;
        if code != 0 {
            bail!("git blob hash query failed");
        }
        let hashes = hashes
            .split(|&b| b == b'\n')
            .filter(|s| !s.is_empty())
            .map(<[u8]>::to_vec)
            .collect::<Vec<_>>();
        if hashes.len() != self.next {
            bail!("git returned incomplete classification");
        }
        Ok(hashes)
    }
}

impl Drop for HashBatch<'_> {
    fn drop(&mut self) {
        for file in &self.staged {
            let _ = fs::remove_file(file);
        }
    }
}

// Both Git outputs are NUL-terminated and put the pathname after the first tab.
fn git_entries(input: &[u8]) -> BTreeMap<&[u8], Vec<&[u8]>> {
    let mut entries: BTreeMap<&[u8], Vec<&[u8]>> = BTreeMap::new();
    for entry in input.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        if let Some(tab) = entry.iter().position(|&b| b == b'\t')
            && let Some(hash) = entry[..tab].split(|&b| b == b' ').find(|word| {
                matches!(word.len(), 40 | 64) && word.iter().all(u8::is_ascii_hexdigit)
            })
        {
            entries.entry(&entry[tab + 1..]).or_default().push(hash);
        }
    }
    entries
}

struct Attributes {
    crlf: bool,
    external: bool,
}

fn git_attributes(
    root: &Path,
    folder: &Path,
    stdin: &[u8],
    count: usize,
) -> Result<Vec<Attributes>> {
    let (code, config) = git(root, folder, &["config", "--get", "core.autocrlf"], b"")?;
    if code > 1 {
        bail!("git line-ending config query failed");
    }
    let autocrlf = matches!(
        config.trim_ascii(),
        b"true" | b"yes" | b"on" | b"1" | b"input"
    );
    let attrs = ["text", "eol", "filter", "working-tree-encoding", "ident"];
    let mut args = vec!["check-attr", "-z", "--stdin"];
    args.extend(attrs);
    let (code, res) = git(root, folder, &args, stdin)?;
    let Some(res) = res.strip_suffix(b"\0") else {
        bail!("git attributes query failed");
    };
    let fields: Vec<_> = res.split(|&b| b == 0).collect();
    if code != 0 || fields.len() != count * attrs.len() * 3 {
        bail!("git returned incomplete worktree attributes");
    }
    let enabled = |value: &[u8]| !matches!(value, b"unspecified" | b"unset");
    Ok(fields
        .as_chunks::<15>()
        .0
        .iter()
        .map(|row| Attributes {
            crlf: row[2] != b"unset" && (enabled(row[2]) || enabled(row[5]) || autocrlf),
            external: [row[8], row[11], row[14]].into_iter().any(enabled),
        })
        .collect())
}

fn stage_hash(folder: &Path, staged: &mut Vec<PathBuf>, bytes: &[u8]) -> io::Result<PathBuf> {
    let path = folder.join(format!("git-hash-{}-{}", staged.len(), journal::now()));
    let mut file = journal::private_file(&path)?;
    file.write_all(bytes)?;
    staged.push(path.clone());
    Ok(path)
}

fn hash_path(input: &mut Vec<u8>, path: &Path) -> io::Result<()> {
    // hash-object accepts Git's C-quoted filenames, including newlines and non-UTF-8 bytes.
    input.push(b'"');
    for b in path.as_os_str().as_bytes() {
        write!(input, "\\{b:03o}")?;
    }
    input.extend_from_slice(b"\"\n");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::ffi::OsStr;

    fn indexed() -> impl Strategy<Value = Vec<u8>> {
        let part = prop::sample::select(vec!["a", "a-b", "a.", "a0", "b"]);
        proptest::collection::vec(part, 1..4).prop_map(|parts| parts.join("/").into_bytes())
    }

    proptest! {
        #[test]
        fn a_name_is_in_the_index_like_in_a_plain_list(
            names in proptest::collection::vec(indexed(), 0..12),
            asked in proptest::collection::vec(indexed(), 1..12),
        ) {
            let index: BTreeMap<&[u8], ()> = names.iter().map(|n| (n.as_slice(), ())).collect();
            for name in &asked {
                let plain = names.iter().any(|known| {
                    Path::new(OsStr::from_bytes(known)).starts_with(OsStr::from_bytes(name))
                });
                prop_assert_eq!(in_index(&index, name), plain);
            }
        }
    }

    fn effect(path: &str, before: Option<journal::State>) -> Effect {
        Effect {
            fault: None,
            seq: 1,
            time_ns: 0,
            pid: 1,
            op: "delete".into(),
            path: path.into(),
            path2: String::new(),
            quarantine: "1-1".into(),
            flags: 0,
            note: journal::Detail {
                before,
                ..Default::default()
            },
        }
    }

    fn change<'a>(path: &str, effect: &'a Effect) -> Change<'a> {
        Change {
            path: PathBuf::from(path),
            effect,
            kept: true,
            retained: PathBuf::new(),
            removed: true,
            replaced: true,
            current: None,
            git_post_matches: false,
            agent: false,
            tracked: false,
            classified: true,
            ignored: false,
            clean: false,
            git_has: Some(false),
            in_stash: false,
        }
    }

    /// F21: a change with no recorded version doesn't stop the others from
    /// getting an owner.
    #[test]
    fn a_change_without_a_version_is_skipped_alone() {
        let project = std::env::temp_dir().join("saqta-no-project");
        let (policy, _) = Policy::load(&project);
        let version = journal::State {
            mode: libc::S_IFREG | 0o644,
            dev: 1,
            ino: 2,
            size: 3,
            mtime: 4,
            mtime_ns: 5,
            incarnation: Default::default(),
        };
        let a = effect("/saqta-fixture/a", None);
        let b = effect("/saqta-fixture/b", Some(version.clone()));
        let changes = [
            change("/saqta-fixture/a", &a),
            change("/saqta-fixture/b", &b),
        ];
        let decided = to_decide(&changes, &policy, false);
        assert_eq!(decided.len(), 1);
        assert_eq!(decided[0].0, 1);
        assert_eq!(decided[0].1, &version);
    }
}
