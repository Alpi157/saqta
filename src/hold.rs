//! Durable hold and release plans. Filesystem changes go through the M5 undo engine.
mod copies;
mod folders;
mod leave;
mod links;
mod taken;
mod undid;
use crate::{
    classify::{self, Decision, Skip},
    database,
    journal::{self, Detail, Effect, Journal, Record, State},
    lookup::{ByName, Files, Moving},
    notices::{self, Kind},
    paths,
    restore::{self, Apply},
    rules::{Beyond, Rule},
    sys,
};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ffi::{CString, OsString},
    fs::{self, OpenOptions},
    io::{self, IsTerminal},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
};

use folders::Folder;
pub use folders::{closed_folders, permissions_not_put_back};
pub use taken::Started;
pub use undid::undid;

type Posts = BTreeMap<String, Option<State>>;

#[derive(Serialize, Deserialize)]
struct Hold {
    rule: Rule,
    names: BTreeSet<String>,
    effects: BTreeSet<u64>,
    posts: Posts,
    agent: Vec<Effect>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    interrupted_locks: BTreeSet<String>,
    detached: bool,
    /// Other names of a held file the hold put back (decision 0048).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    also: BTreeSet<String>,
    /// Folders that the command made again, or another program did, and
    /// that the hold puts files into (decision 0069). `effects` has none of
    /// theirs. A plan of an older Saqta has none here, and reverses them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    folders: BTreeMap<String, Folder>,
}

pub(crate) fn directory(home: &Path, id: u64) -> PathBuf {
    home.join("holds").join(id.to_string())
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<T> {
    Ok(journal::read_json(path)?)
}

/// What a person can do about an automatic restore that stopped partway.
/// Its failed step may have done part of its work, so the text never says
/// how much changed.
pub fn pending_message(id: u64) -> String {
    format!(
        "the automatic restore of command {id} stopped partway and may have put back some files. Run `saqta undo {id} --resume` in your own terminal to finish it; if it refuses over newer work, `saqta undo {id} --resume --force` finishes it and keeps every displaced version"
    )
}

pub fn pending(home: &Path, id: u64) -> bool {
    let folder = directory(home, id);
    folder.join("plan").exists() && !folder.join("ready").exists()
}

/// Whether a hold still needs its command kept by gc. An open hold, a pending
/// restore and a release in progress keep it. A released hold keeps it while
/// the release command can still be undone. A hold that was dismissed, or
/// whose command was undone, does not.
pub fn keeps_command(home: &Path, id: u64) -> bool {
    let folder = directory(home, id);
    if !folder.join("plan").exists() {
        return false;
    }
    if !folder.join("ready").exists() {
        return true;
    }
    if folder.join("released").exists() {
        // Undoing the release checks that `released` exists, so keep the hold
        // while the release command is in the store. Unreadable means keep.
        return read::<u64>(&folder.join("released")).map_or(true, |release| {
            home.join("cmd").join(release.to_string()).exists()
        });
    }
    folder.join("release/id").exists()
        || !(folder.join("dismissed").exists() || closed_by_undo(home, id))
}

/// Whether undoing the command closed its hold (decision 0058). The command's
/// own `undone` is the record: it appears in one step when the undo finishes,
/// so no crash leaves the two apart. `holds/N/undone` is something else, the
/// mark of a finished automatic restore. A release that began stays in
/// charge of its hold.
pub fn closed_by_undo(home: &Path, id: u64) -> bool {
    let folder = directory(home, id);
    folder.join("ready").exists()
        && !folder.join("released").exists()
        && !folder.join("dismissed").exists()
        && !folder.join("release/id").exists()
        && home
            .join("cmd")
            .join(id.to_string())
            .join("undone")
            .exists()
}

fn closed(home: &Path, id: u64) -> bool {
    let folder = directory(home, id);
    folder.join("released").exists()
        || folder.join("dismissed").exists()
        || closed_by_undo(home, id)
}

/// Refuse to release or dismiss a hold that isn't open, or whose command has
/// an unfinished undo. The caller holds the command's undo lock, so no undo
/// is running.
fn require_open(home: &Path, id: u64) -> Result<()> {
    if pending(home, id) {
        bail!("{}", pending_message(id));
    }
    if closed_by_undo(home, id) {
        bail!("command {id} was undone, so its hold is closed");
    }
    if !directory(home, id).join("ready").exists() || closed(home, id) {
        bail!("command {id} has no open hold");
    }
    let original = home.join("cmd").join(id.to_string());
    if original.join("undo-in-progress").exists() && !original.join("undone").exists() {
        bail!(
            "an undo of command {id} stopped partway. Run `saqta undo {id} --resume` in your own terminal to finish it"
        );
    }
    Ok(())
}

pub fn rule_for(home: &Path, id: u64) -> Result<Option<Rule>> {
    let folder = directory(home, id);
    if folder.join("ready").exists() {
        return Ok(Some(read::<Hold>(&folder.join("plan"))?.rule));
    }
    Ok(None)
}

/// Paths a ready hold put back beyond the rule's names.
pub fn also_restored(home: &Path, id: u64) -> Result<BTreeSet<String>> {
    let folder = directory(home, id);
    if folder.join("ready").exists() {
        return Ok(read::<Hold>(&folder.join("plan"))?.also);
    }
    Ok(BTreeSet::new())
}

pub fn restored_sequences(home: &Path, id: u64) -> Result<BTreeSet<u64>> {
    let folder = directory(home, id);
    if folder.join("ready").exists() {
        return Ok(read::<Hold>(&folder.join("plan"))?.effects);
    }
    Ok(BTreeSet::new())
}

/// For a held command: the effects its automatic restore reversed, and the
/// states it left on their paths. None when the command has no ready hold.
pub fn restored(home: &Path, id: u64) -> Result<Option<(BTreeSet<u64>, Posts)>> {
    let folder = directory(home, id);
    if !folder.join("ready").exists() {
        return Ok(None);
    }
    let plan: Hold = read(&folder.join("plan"))?;
    let posts: Posts = read(&folder.join("restored-posts"))?;
    Ok(Some((plan.effects, posts)))
}

/// Whether the hold's files are where the command had them: it was released,
/// and nobody has undone that.
fn stays_released(home: &Path, id: u64) -> Result<bool> {
    let release: Option<u64> = journal::read_json_optional(&directory(home, id).join("released"))?;
    Ok(release.is_some_and(|id| {
        let release = home.join("cmd").join(id.to_string());
        !release.join("undone").exists()
    }))
}

/// Leave out what the command's hold took back. Returns what the hold left at
/// its names. `started` tells about an undo under way.
pub fn exclude_restored(
    home: &Path,
    record: &mut Record,
    posts: &mut Posts,
    started: impl FnOnce() -> Result<Started>,
) -> Result<Posts> {
    let folder = directory(home, record.meta.id);
    if folder.join("ready").exists() {
        let plan: Hold = read(&folder.join("plan"))?;
        let restored: Posts = read(&folder.join("restored-posts"))?;
        let released = stays_released(home, record.meta.id)?;
        let mut changes = taken::find(record, &plan.effects, &plan.posts, &restored, released)?;
        if changes.any() && started()?.by_older(record, &changes) {
            changes = taken::Changes::default();
        }
        // A folder that the command made again holds what the hold put into
        // it: nothing takes it away any more (decision 0069).
        let mut left_alone = plan.effects;
        let creates: BTreeSet<u64> = (record.effects.iter())
            .filter(|e| e.op == "create")
            .map(|e| e.seq)
            .collect();
        for folder in plan.folders.into_values() {
            if !folder.effects.is_disjoint(&creates) {
                left_alone.extend(folder.effects);
            }
        }
        left_alone.retain(|seq| !changes.again.contains(seq));
        left_alone.extend(changes.gone);
        record.effects.retain(|e| !left_alone.contains(&e.seq));
        record.effects.extend(changes.removed);
        for name in changes.emptied {
            posts.insert(name, None);
        }
        // A folder that the command removed and that was there again when
        // the hold put files back into it (decision 0066): it stands, so
        // nothing is left to undo for it.
        let mut stands = BTreeSet::new();
        let present: BTreeSet<PathBuf> = (restored.iter())
            .filter(|(_, state)| state.is_some())
            .filter_map(|(name, _)| journal::path(name).ok())
            .collect();
        for e in record.effects.iter().filter(|e| e.op == "rmdir") {
            let folder = journal::path(&e.path)?;
            if folders::holds_one(&folder, &present)
                && fs::symlink_metadata(&folder).is_ok_and(|now| now.is_dir())
            {
                stands.insert(e.seq);
            }
        }
        record.effects.retain(|e| !stands.contains(&e.seq));
        for recorded in record.effects.iter().flat_map(|e| [&e.path, &e.path2]) {
            if let Some(state) = restored.get(recorded) {
                posts.insert(recorded.clone(), state.clone());
            }
        }
        return Ok(restored);
    }
    Ok(Posts::new())
}

/// An automatic restore that could not finish: status lists it while it
/// needs an exit. A pending one is listed as unfinished, so only a
/// background phase records that kind. After a background phase the
/// session's next command also tells the agent once; a foreground agent
/// already had the message, so its notice starts out read.
pub fn failed_notice(home: &Path, id: u64, partway: bool, background: bool) {
    let folder = home.join("cmd").join(id.to_string());
    let read = !background && journal::json_write(&folder.join(NOTICE_READ), &true).is_ok();
    if !read {
        notices::expect(home, id, Kind::Failed);
    }
    let _ = journal::json_write(&folder.join(FAILED), &partway);
}
const FAILED: &str = "restore-failed";
const NOTICE_READ: &str = "restore-failed-read";
/// In the folder of a hold.
const HOLD_NOTICE_READ: &str = "notice-read";

/// The exit for an automatic restore that could not finish, while it still
/// needs one: `saqta undo N --resume` while pending, `saqta undo N` until
/// the command is undone.
pub fn failed_exit(home: &Path, id: u64) -> Option<String> {
    let folder = home.join("cmd").join(id.to_string());
    let partway: bool = journal::read_json_optional(&folder.join(FAILED)).ok()??;
    if partway && pending(home, id) {
        Some(format!("saqta undo {id} --resume"))
    } else if !partway && !folder.join("undone").exists() {
        Some(format!("saqta undo {id}"))
    } else {
        None
    }
}

/// The command has a failed restore that no command told the agent about.
pub fn has_failed_notice(home: &Path, id: u64) -> bool {
    let folder = home.join("cmd").join(id.to_string());
    folder.join(FAILED).exists() && !folder.join(NOTICE_READ).exists()
}

/// The command has a hold that nobody was told about.
pub fn has_held_notice(home: &Path, id: u64) -> bool {
    let folder = directory(home, id);
    folder.join("ready").exists() && !folder.join(HOLD_NOTICE_READ).exists()
}

/// Before a command of `session` runs: give each notice of the commands
/// before it, once.
pub fn notices(home: &Path, session: &str) {
    let Ok(waiting) = notices::waiting(home, session) else {
        return;
    };
    for (kind, id) in waiting {
        let given = match kind {
            Kind::Failed => give_failed_notice(home, id),
            Kind::Held => give_held_notice(home, id),
            Kind::Running => false,
        };
        if given {
            notices::settle(home, session, kind, id);
        }
    }
}

/// True when this notice is given, or can't come any more.
fn give_failed_notice(home: &Path, id: u64) -> bool {
    let folder = home.join("cmd").join(id.to_string());
    if !has_failed_notice(home, id) {
        return folder.join(NOTICE_READ).exists();
    }
    let Some(exit) = failed_exit(home, id) else {
        // Undone, or the restore was finished.
        return folder.join("undone").exists() || directory(home, id).join("ready").exists();
    };
    give(
        &folder.join(NOTICE_READ),
        &format!(
            "[saqta {id}] An automatic restore after a background job could not finish. The user can run {exit} in their own terminal (details: saqta show {id})\n"
        ),
    )
}

/// True when this notice is given, or can't come any more.
fn give_held_notice(home: &Path, id: u64) -> bool {
    let folder = directory(home, id);
    if !has_held_notice(home, id) {
        return folder.join(HOLD_NOTICE_READ).exists();
    }
    if closed_by_undo(home, id) {
        return true;
    }
    match read::<Hold>(&folder.join("plan")) {
        Ok(plan) if plan.detached => give(
            &folder.join(HOLD_NOTICE_READ),
            &format!(
                "[saqta {id}] Restored files discarded by a background job (details: saqta show {id})\n"
            ),
        ),
        // Its command said it.
        Ok(_) => true,
        Err(_) => false,
    }
}

/// Of the commands that start now, only the one that makes `read` speaks.
fn give(read: &Path, text: &str) -> bool {
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(read)
    {
        Ok(_) => {
            sys::write(2, text.as_bytes());
            true
        }
        Err(e) => e.kind() == io::ErrorKind::AlreadyExists,
    }
}

pub fn open_holds(home: &Path) -> Result<Vec<u64>> {
    let mut ids = Vec::new();
    match fs::read_dir(home.join("holds")) {
        Ok(entries) => {
            for entry in entries {
                let folder = entry?.path();
                if folder.join("ready").exists()
                    && let Some(id) = folder
                        .file_name()
                        .and_then(|n| n.to_str())
                        .and_then(|n| n.parse().ok())
                    && !closed(home, id)
                {
                    ids.push(id);
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    ids.sort_unstable();
    Ok(ids)
}

fn root() -> io::Result<std::os::fd::OwnedFd> {
    sys::open_at(libc::AT_FDCWD, c"/", libc::O_PATH | libc::O_DIRECTORY, 0)
}

fn open_dir(path: &Path) -> io::Result<std::os::fd::OwnedFd> {
    sys::open_at(
        libc::AT_FDCWD,
        &CString::new(path.as_os_str().as_bytes())?,
        libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        0,
    )
}

fn guarded_posts(root: i32, names: impl IntoIterator<Item = String>) -> Result<Posts> {
    let mut posts = Posts::new();
    let mut remaining: Vec<_> = names.into_iter().collect();
    while let Some(name) = remaining.pop() {
        if posts.contains_key(&name) {
            continue;
        }
        let path = journal::path(&name)?;
        let st = restore::current_unfollowed(root, &path)?;
        if st.as_ref().is_some_and(State::directory) {
            // Pin the directory while enumerating immediate entries. Every child
            // also gets its own no-symlink post-state check before restoration.
            let relative = CString::new(path.strip_prefix("/")?.as_os_str().as_bytes())?;
            let dir = sys::open_restore_parent(root, &relative)?;
            for entry in fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))? {
                remaining.push(journal::display(&path.join(entry?.file_name())));
            }
        }
        posts.insert(name, st);
    }
    Ok(posts)
}

/// What a restore left at the names of its `effects` and at the `others`.
pub fn seal_posts(
    root: i32,
    effects: &[Effect],
    others: &BTreeSet<String>,
    output: &Path,
) -> Result<()> {
    if !output.exists() {
        let names = effects
            .iter()
            .flat_map(|e| [&e.path, &e.path2])
            .filter(|p| !p.is_empty())
            .chain(others)
            .cloned();
        let posts = guarded_posts(root, names)?;
        journal::synced_json_write(output, &posts)?;
    }
    Ok(())
}

/// The effects that put copies of `base` back, and the folders in them.
fn snapshot_plan(
    root: i32,
    target: &Path,
    base: &BTreeSet<String>,
    posts: &Posts,
    in_place: &BTreeSet<String>,
) -> Result<(Vec<Effect>, Vec<restore::Copied>)> {
    let dir = open_dir(target)?;
    let mut ordered = base
        .iter()
        .map(|s| Ok((journal::path(s)?, s)))
        .collect::<Result<Vec<_>>>()?;
    ordered.sort_by(|(a, _), (b, _)| a.cmp(b));
    let mut parents = BTreeSet::new();
    let mut result = Vec::new();
    let mut copied = Vec::new();
    for (path, name) in ordered {
        if path.ancestors().skip(1).any(|p| parents.contains(p)) {
            continue;
        }
        let Some(expected) = posts.get(name) else {
            bail!("missing hold post-state for {name}");
        };
        if restore::current_secure(root, &path)? != *expected {
            return Err(restore::Changed {
                names: vec![name.clone()],
                kept: None,
            }
            .into());
        }
        let present = expected.is_some();
        let mut e = Effect {
            fault: None,
            seq: 0,
            time_ns: journal::now(),
            pid: sys::pid() as u32,
            op: if in_place.contains(name) {
                "modify"
            } else if present {
                "delete"
            } else {
                "create"
            }
            .into(),
            path: name.clone(),
            path2: String::new(),
            quarantine: String::new(),
            flags: 0,
            note: Detail {
                pid_start: crate::liveness::own_start(),
                ..Detail::default()
            },
        };
        if present {
            e.quarantine = format!("version-{}", result.len() + 1);
            copied.extend(restore::snapshot_entry(
                root,
                &path,
                dir.as_raw_fd(),
                &e.quarantine,
            )?);
            e.note.before = if in_place.contains(name) {
                expected.clone()
            } else {
                journal::state(&target.join(&e.quarantine))?
            };
            e.note.kept = "copy".into();
        }
        // A copied directory already contains every descendant. An absent
        // ancestor subsumes the descendants too.
        parents.insert(path);
        result.push(e);
    }
    result.reverse();
    for (i, e) in result.iter_mut().enumerate() {
        e.seq = i as u64 + 1;
    }
    Ok((result, copied))
}

/// The effects a hold reverses.
#[derive(Default)]
struct Selected {
    effects: BTreeSet<u64>,
    /// Those held only because they changed a held file through another name.
    by_file: BTreeSet<u64>,
    /// Those of a file that goes back because the hold takes a copy away.
    copied: BTreeSet<u64>,
}

/// What a hold reverses.
///
/// A folder that the command made goes away when its creation is reversed.
/// Then everything that the command did below it is reversed too: something
/// from before can have moved into it. Only the folders in `stay` don't go
/// (decision 0069). A name that the command had linked to a file from before
/// goes away the same way. Then the file gets its other names back, so it
/// never loses its last one (decision 0048). A file whose content was in a
/// copy that goes away goes back too, like a held one.
fn select(
    j: &Journal,
    record: &Record,
    decision: &Decision,
    after: u64,
    left: &Posts,
    stay: &BTreeSet<PathBuf>,
) -> Result<Selected> {
    let older_hold = as_an_older_hold();
    let all = decision.rule() == Some(Rule::R1);
    let mut paths = decision.names();
    // Every file of a held database goes back, or none (decision 0065).
    paths.extend(
        decision
            .sets
            .iter()
            .flat_map(|base| database::members(base)),
    );
    let mut selected = BTreeSet::new();
    let mut by_file = BTreeSet::new();
    let mut subtrees = BTreeSet::new();
    let effects = record
        .effects
        .iter()
        .filter(|e| (all || e.seq > after) && classify::applied(record, e))
        .map(|e| {
            Ok((
                e,
                journal::path(&e.path)?,
                (!e.path2.is_empty())
                    .then(|| journal::path(&e.path2))
                    .transpose()?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut files = held_files(&effects, &paths);
    let same_file = |e: &Effect, files: &Files<()>| {
        [e.note.before.as_ref(), e.note.before2.as_ref()]
            .into_iter()
            .flatten()
            .any(|state| files.find(state).is_some())
    };
    let followed = if older_hold {
        links::Followed::default()
    } else {
        links::follow(record, left)?
    };
    let root = root()?;
    let mut originals = copies::Originals::new(
        root.as_raw_fd(),
        &j.quarantine,
        &effects.iter().map(|(e, ..)| *e).collect::<Vec<_>>(),
        decision,
        left,
        followed.made,
        &followed.older,
    )?;
    // The files whose copies go away.
    let mut copied: Files<()> = Files::default();
    // The files that lose one of these links.
    let mut unlinked: Files<()> = Files::default();
    // Whether the effect took a name away from one of them.
    let took_a_name = |e: &Effect, unlinked: &Files<()>| {
        matches!(e.op.as_str(), "delete" | "rename" | "exchange")
            && [&e.note.before, &e.note.before2]
                .into_iter()
                .flatten()
                .any(|state| unlinked.find(state).is_some())
    };
    loop {
        let previous = selected.len();
        for (e, first, second) in &effects {
            if selected.contains(&e.seq) {
                continue;
            }
            // Each name was a directory or not on its own: an exchange can
            // swap a file with the directory that held a selected path.
            let first_directory = e.note.before.as_ref().is_some_and(State::directory);
            let second_directory = e.note.before2.as_ref().is_some_and(State::directory);
            let below = |p: &Path| p.ancestors().skip(1).any(|p| subtrees.contains(p));
            let overlaps = |p: &Path, directory: bool| {
                paths.contains(p)
                    || below(p)
                    || (directory
                        && paths
                            .range(p.to_owned()..)
                            .next()
                            .is_some_and(|child| child.starts_with(p)))
            };
            let named = (all && e.op == "rmdir")
                || overlaps(first, first_directory)
                || second
                    .as_ref()
                    .is_some_and(|p| overlaps(p, second_directory));
            if named || same_file(e, &files) || took_a_name(e, &unlinked) {
                if !named {
                    by_file.insert(e.seq);
                }
                selected.insert(e.seq);
                if let Some(file) = followed.links.get(&e.seq) {
                    unlinked.add(file.clone(), ());
                }
                for file in originals.of(e) {
                    if files.find(file).is_none() {
                        files.add(file.clone(), ());
                        copied.add(file.clone(), ());
                    }
                }
                if e.op == "create" && !older_hold && !stay.contains(first) {
                    subtrees.insert(first.clone());
                }
                paths.insert(first.clone());
                paths.extend(second.iter().cloned());
                if (first_directory || second_directory)
                    && matches!(e.op.as_str(), "rename" | "exchange")
                {
                    subtrees.insert(first.clone());
                    subtrees.extend(second.iter().cloned());
                }
            }
        }
        if previous == selected.len() {
            break;
        }
    }
    let of_a_copy = |(e, ..): &&(&Effect, PathBuf, Option<PathBuf>)| same_file(e, &copied);
    Ok(Selected {
        copied: effects
            .iter()
            .filter(of_a_copy)
            .map(|(e, ..)| e.seq)
            .collect(),
        effects: selected,
        by_file,
    })
}

/// For tests of old records: make the hold as a Saqta did that left what is
/// below a new folder out of it.
fn as_an_older_hold() -> bool {
    cfg!(debug_assertions) && std::env::var_os("SAQTA_TEST_OLDER_HOLD").is_some()
}

/// The files the held paths named before the command: the first state the
/// command recorded for each, at the held name or where the command's
/// renames and exchanges had moved it, when it was not a directory. A hold
/// puts back the whole file, so the command's changes to it through any of
/// its names are held too (decision 0048).
fn held_files(
    effects: &[(&Effect, PathBuf, Option<PathBuf>)],
    paths: &BTreeSet<PathBuf>,
) -> Files<()> {
    // Each held name not resolved yet, under its name at this point.
    let mut open = Moving::new(paths.iter().cloned());
    let mut files = Files::default();
    for (e, first, second) in effects {
        for (name, state) in [
            (Some(first), e.note.before.as_ref()),
            (second.as_ref(), e.note.before2.as_ref()),
        ] {
            if name.is_some_and(|name| open.take(name))
                && let Some(state) = state.filter(|s| !s.directory())
            {
                files.add(state.clone(), ());
            }
        }
        if let Some(second) = second
            && matches!(e.op.as_str(), "rename" | "exchange")
        {
            open.rename(first, second, e.op == "exchange");
        }
    }
    files
}

impl Hold {
    /// The names in `also` that no reversed effect names: there the file
    /// only changes with its other names.
    fn others(&self, record: &Record) -> BTreeSet<String> {
        let named = names(record, &self.effects);
        self.also.difference(&named).cloned().collect()
    }
}

fn names(record: &Record, effects: &BTreeSet<u64>) -> BTreeSet<String> {
    record
        .effects
        .iter()
        .filter(|e| effects.contains(&e.seq))
        .flat_map(|e| [&e.path, &e.path2])
        .filter(|p| !p.is_empty())
        .cloned()
        .collect()
}

/// How an automatic restore ended (decision 0050).
pub enum Outcome {
    /// The hold is open.
    Held(Beyond),
    /// Another program has every database open that a rule named. Nothing
    /// was put back, and there is no hold (decision 0065).
    Nothing,
    /// It stopped before changing any file and left no hold. The second
    /// part is set when no path was left to put back: why the first stays.
    FailedBefore(String, Option<Skip>),
    /// It stopped after changing files. The hold is pending, and
    /// `saqta undo N --resume` finishes it.
    FailedPartway(String),
}

/// How often a hold plans again because a path changed between its plan and
/// its first write (decision 0066).
const REPLANS: usize = 3;

/// Put back what the rules named. A database that another program has open
/// is taken out of `decision` and stays as the command left it. So does a
/// path that can't go back safely, with what belongs to it: one path never
/// costs the others (decision 0066).
pub fn start(
    j: &Journal,
    record: Record,
    decision: &mut Decision,
    detached: bool,
    after: u64,
) -> Result<Outcome> {
    if decision.rule().is_none() {
        return Ok(Outcome::Held(Beyond::default()));
    }
    let lock = journal::private_file(&j.folder.join("undo.lock"))?;
    sys::flock_exclusive(lock.as_raw_fd(), true)?;
    #[cfg(debug_assertions)]
    outside_change_for_test();
    // Once before the agent's versions are copied, then again as late as
    // possible: right before the first write.
    leave_open(j, &record, decision);
    // The paths that changed under a plan, each with the reason.
    let mut changed = BTreeMap::new();
    let mut replans = 0;
    let mut prepared = loop {
        if decision.rule().is_none() {
            return Ok(Outcome::Nothing);
        }
        let failed = match attempt(j, &record, decision, detached, after, &changed, replans) {
            Attempt::Held(prepared) => break prepared,
            Attempt::Partway(prepared, e) => {
                match go_on_without(j, &record, decision, prepared, e) {
                    Ok(prepared) => break prepared,
                    Err(e) => return Ok(Outcome::FailedPartway(format!("{e:#}"))),
                }
            }
            Attempt::Failed(e) => Some(e),
            // A program opened a database in the meantime. Plan again
            // without it.
            Attempt::OpenedLate => None,
        };
        if let Some(e) = failed {
            // A path changed under the plan: plan again without it, a few
            // times. Any other failure ends the restore, as before.
            match e.downcast_ref::<restore::Changed>() {
                Some(paths) if replans < REPLANS => {
                    replans += 1;
                    let why = paths.kept.map_or(Skip::Changed, leave::unfit);
                    for name in &paths.names {
                        changed.entry(name.clone()).or_insert(why);
                    }
                }
                _ => {
                    let why = e.downcast_ref::<NothingLeft>().map(|nothing| nothing.why);
                    return Ok(discard(&j.home, j.meta.id, format!("{e:#}"), why));
                }
            }
        }
        if directory(&j.home, j.meta.id).exists()
            && let Err(e) = crate::gc::remove_hold(&j.home, j.meta.id)
        {
            return Ok(Outcome::FailedPartway(format!(
                "a path changed under the plan, and the unapplied plan could not be removed ({e})"
            )));
        }
    };
    decision.skip(&prepared.left, &prepared.roots);
    // The files are back. A record that can't be read again only costs the
    // message this one sentence.
    prepared.beyond.undid = undid(&j.home, &record).unwrap_or_default();
    if let Ok(also) = also_restored(&j.home, j.meta.id) {
        prepared.beyond.also = also;
    }
    Ok(Outcome::Held(prepared.beyond))
}

/// One try at a hold.
enum Attempt {
    Held(Prepared),
    /// A program opened a database after the plan was made.
    OpenedLate,
    /// It failed before any file changed.
    Failed(anyhow::Error),
    /// It failed, and a file may have changed.
    Partway(Prepared, anyhow::Error),
}

/// Plan the hold and run it.
fn attempt(
    j: &Journal,
    record: &Record,
    decision: &mut Decision,
    detached: bool,
    after: u64,
    changed: &BTreeMap<String, Skip>,
    replans: usize,
) -> Attempt {
    #[cfg(debug_assertions)]
    flicker_for_test(false);
    let prepared = match prepare(j, record, decision, detached, after, changed) {
        Ok(prepared) => prepared,
        Err(e) => return Attempt::Failed(e),
    };
    #[cfg(debug_assertions)]
    flicker_for_test(true);
    #[cfg(debug_assertions)]
    open_late_for_test();
    if leave_open(j, record, decision) {
        return Attempt::OpenedLate;
    }
    #[cfg(debug_assertions)]
    race_for_test(&j.home, j.meta.id, replans);
    #[cfg(not(debug_assertions))]
    let _ = replans;
    match resume_tracked(&j.home, record.clone(), false) {
        (Ok(()), _) => Attempt::Held(prepared),
        (Err(e), true) => Attempt::Partway(prepared, e),
        (Err(e), false) => Attempt::Failed(e),
    }
}

/// A path changed while the files went back, before the restore did
/// anything for its effect. Leave that effect out, with what is tied to
/// it, and go on with the rest, a few times (decision 0068). The error
/// comes back when that can't be done: then the restore stopped partway.
fn go_on_without(
    j: &Journal,
    record: &Record,
    decision: &Decision,
    mut prepared: Prepared,
    mut error: anyhow::Error,
) -> Result<Prepared, anyhow::Error> {
    for _ in 0..REPLANS {
        match narrow(j, record, decision, &mut prepared, &error) {
            Ok(true) => {}
            Ok(false) | Err(_) => return Err(error),
        }
        match resume_tracked(&j.home, record.clone(), false) {
            (Ok(()), _) => return Ok(prepared),
            (Err(next), _) => error = next,
        }
    }
    Err(error)
}

/// Take the effect that `error` names out of the durable plan, with what
/// is tied to it. False when that is not safe: the error is another one,
/// something tied to the effect already went back, a folder that the hold
/// itself made holds the changed path, or nothing would be left.
fn narrow(
    j: &Journal,
    record: &Record,
    decision: &Decision,
    prepared: &mut Prepared,
    error: &anyhow::Error,
) -> Result<bool> {
    let Some(stopped) = error.downcast_ref::<restore::Unstarted>() else {
        return Ok(false);
    };
    let file = directory(&j.home, j.meta.id).join("plan");
    let mut plan: Hold = read(&file)?;
    let roots = stopped
        .names
        .iter()
        .map(|name| (name.clone(), Skip::Changed))
        .collect();
    let left = leave::tied(
        record,
        &plan.effects,
        &roots,
        &decision.sets,
        &decision.names(),
    )?;
    // The restore goes from the last effect to the first: what comes after
    // the stopped effect already went back.
    if !left.effects.contains(&stopped.seq) || left.effects.iter().any(|seq| *seq > stopped.seq) {
        return Ok(false);
    }
    // Release removes what the hold made. A folder among that must not
    // hold a path that stays as it is.
    let made: BTreeSet<PathBuf> = (plan.agent.iter())
        .filter_map(|agent| journal::path(&agent.path).ok())
        .collect();
    let made_by_hold = |name: &Path| name.ancestors().skip(1).any(|a| made.contains(a));
    if left.names.keys().any(|name| made_by_hold(name)) {
        return Ok(false);
    }
    let gone: BTreeSet<String> = left.names.keys().map(|p| journal::display(p)).collect();
    let others = plan.others(record);
    plan.effects.retain(|seq| !left.effects.contains(seq));
    plan.names.retain(|name| !gone.contains(name));
    if plan.effects.is_empty() || plan.names.is_empty() {
        return Ok(false);
    }
    let mut named = names(record, &plan.effects);
    let files = links::written(record, &plan.effects);
    named.extend(others.into_iter().filter(|name| {
        let state = plan.posts.get(name).and_then(Option::as_ref);
        state.is_some_and(|state| files.find(state).is_some())
    }));
    plan.posts.retain(|name, _| named.contains(name));
    plan.agent.retain(|agent| named.contains(&agent.path));
    plan.also.retain(|name| named.contains(name));
    plan.interrupted_locks
        .retain(|name| plan.posts.contains_key(name));
    journal::synced_json_write(&file, &plan)?;
    prepared.beyond.also.retain(|name| named.contains(name));
    prepared.beyond.copied.retain(|name| named.contains(name));
    prepared.beyond.rest.retain(|name| named.contains(name));
    prepared.roots.extend(left.roots);
    for (name, why) in left.names {
        prepared.left.entry(name).or_insert(why);
    }
    Ok(true)
}

/// Take out of `decision` the databases that a restore would have to change
/// while another program has them open (decision 0065). Says whether there
/// was one. Saqta never writes into, replaces or removes a file that a
/// program outside the command has open. A file that only gets its name
/// back doesn't count, and neither does one that the restore doesn't touch.
fn leave_open(j: &Journal, record: &Record, decision: &mut Decision) -> bool {
    if decision.sets.is_empty() {
        return false;
    }
    let effects = ByName::new(&record.effects);
    let files: Vec<(PathBuf, BTreeSet<database::File>)> = decision
        .sets
        .iter()
        .map(|base| (base.clone(), leave::touched(j, record, &effects, base)))
        .collect();
    let all = files.iter().flat_map(|(_, files)| files).copied().collect();
    let open = database::open_elsewhere(&all);
    let mut left = false;
    for (base, files) in files {
        if !files.is_disjoint(&open) {
            decision.leave(&base, classify::Why::Open);
            left = true;
        }
    }
    left
}

/// Fault injection: a program outside the command changes a path between
/// the end of the command and the restore. `SAQTA_TEST_OUTSIDE_CHANGE` is
/// `save:PATH` for a new file renamed over the path, in a folder that is
/// made again when it is gone, `append:PATH` for a line more in the file,
/// or `delete:PATH`. The new content is `SAQTA_TEST_OUTSIDE_CONTENT`, or
/// one line when that is not set. Afterwards the file that
/// `SAQTA_TEST_OUTSIDE_DONE` names is made.
#[cfg(debug_assertions)]
fn outside_change_for_test() {
    let Some(change) = std::env::var_os("SAQTA_TEST_OUTSIDE_CHANGE") else {
        return;
    };
    let change = change.as_bytes();
    let Some(colon) = change.iter().position(|byte| *byte == b':') else {
        return;
    };
    let path = PathBuf::from(std::ffi::OsStr::from_bytes(&change[colon + 1..]));
    let content = std::env::var_os("SAQTA_TEST_OUTSIDE_CONTENT");
    let content = content.as_deref().map_or(&b"newer\n"[..], |c| c.as_bytes());
    match &change[..colon] {
        b"save" => {
            if let Some(folder) = path.parent() {
                let _ = fs::create_dir_all(folder);
            }
            let new = path.with_file_name(".saqta-test-outside");
            if fs::write(&new, content).is_err() || fs::rename(&new, &path).is_err() {
                let _ = fs::remove_file(&new);
            }
        }
        b"append" => {
            let _ = OpenOptions::new()
                .append(true)
                .create(true)
                .open(path)
                .and_then(|mut f| std::io::Write::write_all(&mut f, content));
        }
        b"delete" => {
            let _ = fs::remove_file(&path).or_else(|_| fs::remove_dir(&path));
        }
        _ => {}
    }
    if let Some(done) = std::env::var_os("SAQTA_TEST_OUTSIDE_DONE") {
        let _ = fs::write(done, b"");
    }
}

/// Fault injection: a program opens a database after the hold's first look
/// and before its restore. The test names a file to make when the hold is
/// planned, and one to wait for.
#[cfg(debug_assertions)]
fn open_late_for_test() {
    let Some(prefix) = std::env::var_os("SAQTA_TEST_HOLD_PAUSE") else {
        return;
    };
    let file = |suffix: &str| {
        let mut name = prefix.clone();
        name.push(suffix);
        PathBuf::from(name)
    };
    if fs::write(file(".planned"), b"").is_err() {
        return;
    }
    for _ in 0..3000 {
        if file(".go").exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// A restore that changed no file leaves no hold: the command ends as an
/// ordinary one, and its undo puts the files back.
fn discard(home: &Path, id: u64, reason: String, why: Option<Skip>) -> Outcome {
    if !directory(home, id).exists() {
        return Outcome::FailedBefore(reason, why);
    }
    match crate::gc::remove_hold(home, id) {
        Ok(()) => Outcome::FailedBefore(reason, why),
        // The plan stays, unapplied: `saqta undo N --resume` applies it.
        Err(e) => Outcome::FailedPartway(format!(
            "{reason}; the unapplied plan could not be removed ({e})"
        )),
    }
}

/// Fault injection: another process changes a held path between the
/// hold's post-state check and its restore. `1` does it under the first
/// plan, `always` under every plan.
#[cfg(debug_assertions)]
fn race_for_test(home: &Path, id: u64, replans: usize) {
    match std::env::var("SAQTA_TEST_HOLD_RACE").as_deref() {
        Ok("1") if replans == 0 => {}
        Ok("always") => {}
        _ => return,
    }
    let Ok(plan) = read::<Hold>(&directory(home, id).join("plan")) else {
        return;
    };
    let absent = plan
        .names
        .iter()
        .find(|n| plan.posts.get(*n) == Some(&None));
    if let Some(name) = absent.or_else(|| plan.names.iter().next())
        && let Ok(path) = journal::path(name)
    {
        let _ = OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)
            .and_then(|mut f| std::io::Write::write_all(&mut f, b"newer\n"));
    }
}

/// Fault injection: a file that another program makes and removes again
/// and again, at the path `SAQTA_TEST_HOLD_FLICKER`. It is gone whenever
/// the hold plans, and there whenever the restore looks.
#[cfg(debug_assertions)]
fn flicker_for_test(there: bool) {
    let Some(path) = std::env::var_os("SAQTA_TEST_HOLD_FLICKER") else {
        return;
    };
    let _ = if there {
        fs::write(&path, "newer\n")
    } else {
        fs::remove_file(&path)
    };
}

/// No path is left that a hold could put back.
#[derive(Debug)]
struct NothingLeft {
    reason: String,
    /// Why the first path stays as it is.
    why: Skip,
}
impl std::fmt::Display for NothingLeft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}
impl std::error::Error for NothingLeft {}

/// A durable plan, and what it leaves out.
#[derive(Default)]
struct Prepared {
    beyond: Beyond,
    /// The paths that stay as they are, each with the reason.
    left: BTreeMap<PathBuf, Skip>,
    /// Those among them that have the reason themselves.
    roots: BTreeSet<PathBuf>,
}

/// Everything up to the durable plan. No file outside the store changes.
/// `changed` are paths that changed under an earlier plan.
fn prepare(
    j: &Journal,
    record: &Record,
    decision: &Decision,
    detached: bool,
    after: u64,
    changed: &BTreeMap<String, Skip>,
) -> Result<Prepared> {
    let Some(rule) = decision.rule() else {
        return Ok(Prepared::default());
    };
    let observed = journal::post_states(&j.folder)?;
    let root = root()?;
    let stay = folders::staying(root.as_raw_fd(), record, &observed)?;
    let Selected {
        effects: selected,
        by_file,
        copied,
    } = select(j, record, decision, after, &observed.known, &stay)?;
    // the index. The undo engine keeps the locks in the recovery directory.
    let interrupted_locks = names(record, &decision.interrupted_locks);
    let all: BTreeSet<u64> = selected
        .union(&decision.interrupted_locks)
        .copied()
        .collect();
    // What can't go back safely stays, with what belongs to it. Leaving a
    // path out changes which names the plan looks at, so look until nothing
    // new turns up.
    let mut roots = changed.clone();
    let removed = folders::removed(record, &all)?;
    let mut standing = BTreeMap::new();
    let mut effects = all.clone();
    let (mut posts, left) = loop {
        // A folder that stands needs nothing but its permissions. Its own
        // effects are no part of the hold (decision 0069).
        standing.extend(folders::standing(root.as_raw_fd(), &removed, &observed)?);
        let mut wanted = all.clone();
        for seq in standing.values().flat_map(|folder| &folder.effects) {
            wanted.remove(seq);
        }
        effects.retain(|seq| wanted.contains(seq));
        let posts = guarded_posts(root.as_raw_fd(), names(record, &effects))?;
        let found = leave::troubles(record, &j.quarantine, &effects, &posts, &observed)?;
        let known = roots.len();
        for (name, why) in found {
            roots.entry(name).or_insert(why);
        }
        let left = leave::tied(record, &wanted, &roots, &decision.sets, &decision.names())?;
        let rest: BTreeSet<u64> = wanted.difference(&left.effects).copied().collect();
        // `posts` must be those of the plan's own effects. A path that an
        // earlier plan found changed can look unchanged at this moment: it
        // stays out, and so does its state.
        let settled = rest == effects;
        effects = rest;
        if settled && known == roots.len() {
            break (posts, left);
        }
    };
    let held: BTreeSet<u64> = selected.intersection(&effects).copied().collect();
    let mut agent_names = names(record, &held);
    let ruled: BTreeSet<String> = decision
        .names()
        .iter()
        .filter(|path| !left.names.contains_key(*path))
        .map(|p| journal::display(p))
        .collect();
    if !roots.is_empty() && (held.is_empty() || ruled.is_empty()) {
        // Nothing is left to put back.
        return Err(NothingLeft {
            reason: leave::reason(&roots, &observed),
            why: roots.values().next().copied().unwrap_or(Skip::Changed),
        }
        .into());
    }
    let others: Posts = if as_an_older_hold() {
        Posts::new()
    } else {
        let left = &observed.known;
        links::other_names(
            root.as_raw_fd(),
            j,
            &decision.policy.project,
            record,
            &held,
            &agent_names,
            left,
        )?
    };
    agent_names.extend(others.keys().cloned());
    let mut also = names(record, &by_file.intersection(&held).copied().collect());
    also.extend(others.keys().cloned());
    let also: BTreeSet<String> = also.difference(&ruled).cloned().collect();
    let copied = names(record, &copied.intersection(&held).copied().collect());
    let members = decision
        .sets
        .iter()
        .flat_map(|base| database::members(base));
    let rest: BTreeSet<String> = members
        .map(|member| journal::display(&member))
        .filter(|name| agent_names.contains(name) && !ruled.contains(name))
        .collect();
    let dir = directory(&j.home, j.meta.id);
    journal::private_dir(&j.home.join("holds"))?;
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let agent_dir = dir.join("agent");
    journal::private_dir(&agent_dir)?;
    let mut in_place = BTreeSet::new();
    let mut replaced = BTreeSet::new();
    for e in record.effects.iter().filter(|e| effects.contains(&e.seq)) {
        if matches!(e.op.as_str(), "modify" | "size")
            && e.note
                .before
                .as_ref()
                .zip(posts.get(&e.path).and_then(Option::as_ref))
                .is_some_and(|(before, post)| {
                    post.same_inode(before) && post.mode & libc::S_IFMT == libc::S_IFREG
                })
        {
            in_place.insert(e.path.clone());
        } else {
            replaced.insert(e.path.clone());
            replaced.insert(e.path2.clone());
        }
    }
    in_place.retain(|name| !replaced.contains(name));
    in_place.extend(others.keys().cloned());
    posts.extend(others);
    let (agent, _) = snapshot_plan(
        root.as_raw_fd(),
        &agent_dir,
        &agent_names,
        &posts,
        &in_place,
    )?;
    let interrupted_locks = interrupted_locks
        .into_iter()
        .filter(|name| posts.contains_key(name))
        .collect();
    let touched = names(record, &effects)
        .iter()
        .map(|name| journal::path(name))
        .collect::<io::Result<BTreeSet<_>>>()?;
    let folders = standing
        .into_iter()
        .filter(|(path, _)| folders::holds_one(path, &touched))
        .map(|(path, folder)| (journal::display(&path), folder))
        .collect();
    journal::synced_json_write(
        &dir.join("plan"),
        &Hold {
            rule,
            names: ruled,
            effects,
            posts,
            agent,
            interrupted_locks,
            detached,
            also: also.clone(),
            folders,
        },
    )?;
    Ok(Prepared {
        beyond: Beyond {
            copied: also.intersection(&copied).cloned().collect(),
            also,
            rest,
            undid: BTreeSet::new(),
            left: String::new(),
        },
        left: left.names,
        roots: left.roots,
    })
}

/// Finish a pending automatic restore. With `force`, a newer version on a
/// path it still has to restore goes to holds/N/restore first.
pub fn resume(home: &Path, record: Record, force: bool) -> Result<()> {
    resume_tracked(home, record, force).0
}

fn resume_tracked(home: &Path, mut record: Record, force: bool) -> (Result<()>, bool) {
    let id = record.meta.id;
    let dir = directory(home, id);
    // While all effects are there.
    let again = folders::made_again(&record);
    let mut had = restore::Versions::new(&record.effects);
    let mut plan: Hold = match read(&dir.join("plan")) {
        Ok(plan) => plan,
        Err(e) => return (Err(e), false),
    };
    had.add(plan.posts.values().flatten());
    record.effects.retain(|e| plan.effects.contains(&e.seq));
    let others = plan.others(&record);
    let folders = plan.permissions();
    let (result, began) = restore::apply_tracked(
        record,
        Apply {
            home,
            folder: &dir,
            backup_path: dir.join("restore"),
            qpath: home.join("q/main").join(id.to_string()),
            posts: plan.posts.clone(),
            unknown: BTreeSet::new(),
            dry_run: false,
            force,
            verbose: false,
            resume: true,
            automatic: true,
            seal: Some((&dir.join("restored-posts"), &plan.also)),
            folders: folders.clone(),
            ended: restore::newer::Ended::default(),
            had,
        },
    );
    let result = result.and_then(|_| {
        // For `saqta show`: permissions that Saqta may not change, and only
        // names that changed. A name keeps its content when its file went
        // back as a copy, from a store on another file system.
        let refused = restore::folders::close(&folders)?;
        let restored: Posts = read(&dir.join("restored-posts"))?;
        let kept =
            |name: &String| others.contains(name) && plan.posts.get(name) == restored.get(name);
        let same: Vec<String> = plan
            .also
            .iter()
            .filter(|name| kept(name))
            .cloned()
            .collect();
        if !refused.is_empty() || !same.is_empty() {
            for (name, mode) in refused {
                if let Some(folder) = plan.folders.get_mut(&name) {
                    folder.refused = Some(mode);
                }
            }
            plan.also.retain(|name| !same.contains(name));
            journal::synced_json_write(&dir.join("plan"), &plan)?;
        }
        plan.note_standing(home, id, &again);
        if plan.detached {
            notices::expect(home, id, Kind::Held);
        }
        journal::synced_json_write(&dir.join("ready"), &journal::now())?;
        Ok(())
    });
    (result, began)
}

/// Holds are the person's decision: refuse inside supervision or without a terminal.
fn require_person(verb: &str) -> Result<()> {
    if std::env::var_os("SAQTA_SUPERVISED").is_some()
        || crate::supervisor::in_ancestry().unwrap_or(true)
        || (!io::stdin().is_terminal() && !crate::rules::release_without_terminal()?)
    {
        let mut message = format!("{verb} must be run by a person in their own terminal");
        // Claude Code sets CLAUDECODE for every command it starts, ! commands included.
        if std::env::var_os("CLAUDECODE").is_some() {
            message.push_str(
                ". In Claude Code, a ! command runs inside the agent session, so use a separate terminal.",
            );
        }
        bail!(message);
    }
    Ok(())
}

/// Closes an open hold and leaves every file as it is. Changes no files and
/// starts no journal entry. The held versions go when gc collects the command.
pub fn dismiss(id: u64) -> Result<i32> {
    require_person("dismiss")?;
    let home = paths::home()?;
    let folder = directory(&home, id);
    let original = home.join("cmd").join(id.to_string());
    if !original.join("meta").exists() {
        bail!("command {id} has no open hold");
    }
    let lock = journal::private_file(&original.join("undo.lock"))?;
    sys::flock_exclusive(lock.as_raw_fd(), true).context("another restore is in progress")?;
    require_open(&home, id)?;
    if folder.join("release/id").exists() {
        bail!("release for command {id} is incomplete. Run `saqta release {id}` to resume");
    }
    // A background hold's one-time notice must not appear after the person closed it.
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(folder.join(HOLD_NOTICE_READ))
    {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e).context("could not mark the hold notice as read"),
    }
    journal::synced_json_write(&folder.join("dismissed"), &journal::now())?;
    crate::output::Progress::new(io::stdout()).line(format_args!(
        "dismissed hold on command {id}: your files stay as they are"
    ));
    Ok(0)
}

pub fn release(id: u64) -> Result<i32> {
    require_person("release")?;
    let home = paths::home()?;
    let original = home.join("cmd").join(id.to_string());
    let lock = journal::private_file(&original.join("undo.lock"))?;
    sys::flock_exclusive(lock.as_raw_fd(), true).context("another restore is in progress")?;
    require_open(&home, id)?;
    // The checks look into the folders too, so open them first.
    let folders = closed_folders(&home, id)?;
    let opened = restore::folders::open(&folders)?;
    let released = release_open(&home, id, folders);
    if released.is_err() {
        opened.put_back();
    }
    let release_id = released?;
    crate::output::Progress::new(io::stdout()).line(format_args!(
        "released command {id} (undo: saqta undo {release_id})"
    ));
    Ok(0)
}

/// Release the hold of command `id`, whose undo lock the caller has.
/// `folders` are those that the hold put files into, opened for the owner.
/// Returns the command that is the release.
fn release_open(home: &Path, id: u64, folders: restore::folders::Folders) -> Result<u64> {
    let folder = directory(home, id);
    let plan: Hold = read(&folder.join("plan"))?;
    let mut restored: Posts = read(&folder.join("restored-posts"))?;
    restored.retain(|name, _| !plan.interrupted_locks.contains(name));
    let mut record = journal::load(home, id)?;
    let names = plan.agent.iter().map(|e| e.path.clone()).collect();
    let root = root()?;
    let release = folder.join("release");
    journal::private_dir(&release)?;
    let release_id: u64 = if release.join("id").exists() {
        read(&release.join("id"))?
    } else {
        let sealed = restored.clone();
        // Behind a link that stands where a folder was, nothing is at a name.
        let now = |name: &str| restore::current_unfollowed(root.as_raw_fd(), &journal::path(name)?);
        // Files that a running program changed since the restore, and that
        // are still the files the hold put back (decision 0066).
        let mut moved_on = BTreeMap::new();
        let effects = ByName::new(&record.effects);
        let seen = leave::Seen::new(&record.effects);
        for (name, state) in &sealed {
            let current = now(name)?;
            // Release can't work behind such a link, also where the hold
            // left nothing.
            let behind_link = restore::behind_link(root.as_raw_fd(), &journal::path(name)?);
            if current == *state && !behind_link {
                continue;
            }
            if behind_link || !leave::moved_on(&effects, &seen, &plan.effects, &sealed, name, &now)?
            {
                bail!(
                    "changed after automatic restore: {name}. Hold kept. To keep your files as they are and close the hold, run saqta dismiss {id}."
                );
            }
            if let Some(file) = &current {
                moved_on.insert((file.dev, file.ino), name.clone());
            }
            restored.insert(name.clone(), current);
        }
        // Release would take the file away from a program that writes to it.
        let open = database::open_elsewhere(&moved_on.keys().copied().collect());
        if let Some(name) = open.iter().find_map(|file| moved_on.get(file)) {
            bail!(
                "changed after automatic restore: {name}, and a program still has it open. Hold kept. Close that program and run saqta release {id} again, or run saqta dismiss {id} to keep your files as they are and close the hold."
            );
        }
        let args = [OsString::from("saqta release"), id.to_string().into()];
        let mut j = Journal::start(home.to_owned(), &args, &std::env::current_dir()?, -1)?;
        // What tools don't rebuild stays so in the release's own record. The
        // hold put it back at its first name (decisions 0061 and 0064).
        let renames = classify::Renames::new(
            record
                .effects
                .iter()
                .filter(|e| classify::applied(&record, e)),
        );
        let ordinary: BTreeSet<String> = record
            .effects
            .iter()
            .filter(|e| e.note.ordinary)
            .filter_map(|e| Some(journal::display(&renames.trace(e, &e.path).ok()?.0)))
            .collect();
        let in_place = plan
            .agent
            .iter()
            .filter(|e| e.op == "modify")
            .map(|e| e.path.clone())
            .collect();
        let (effects, copied) = snapshot_plan(
            root.as_raw_fd(),
            &j.quarantine,
            &names,
            &restored,
            &in_place,
        )?;
        // Without the note a later plain undo refuses, and nothing is lost.
        let tops: Vec<_> = effects
            .iter()
            .filter(|e| !e.quarantine.is_empty())
            .map(|e| j.quarantine.join(&e.quarantine))
            .collect();
        if let Err(e) = restore::copies::note(home, id, &tops, &copied) {
            journal::warn_at(&j.folder, &format!("folder record: {e:#}"));
        }
        for mut e in effects {
            e.note.ordinary = ordinary.contains(&e.path);
            j.append(e)?;
        }
        journal::synced_json_write(&j.folder.join("release-from"), &id)?;
        journal::synced_json_write(&release.join("id"), &j.meta.id)?;
        j.meta.id
    };
    let j = Journal::reopen(home.to_owned(), release_id)?;
    let mut had = restore::Versions::new(&record.effects);
    had.add(restore::Versions::states(&plan.agent));
    had.add(plan.posts.values().chain(restored.values()).flatten());
    record.effects = plan.agent;
    record.outcomes.clear();
    restore::apply(
        record,
        Apply {
            home,
            folder: &release,
            backup_path: release.join("recovery"),
            qpath: folder.join("agent"),
            posts: restored,
            unknown: BTreeSet::new(),
            dry_run: false,
            force: false,
            verbose: false,
            resume: true,
            automatic: true,
            seal: Some((&release.join("released-posts"), &BTreeSet::new())),
            folders,
            ended: restore::newer::Ended::default(),
            had,
        },
    )?;
    let posts: Posts = read(&release.join("released-posts"))?;
    let posts: Vec<_> = posts
        .into_iter()
        .map(|(path, state)| journal::Post {
            path,
            state,
            unknown: None,
        })
        .collect();
    journal::synced_json_write(&j.folder.join("recovered-post.json"), &posts)?;
    j.end(0)?;
    journal::synced_json_write(&folder.join("released"), &release_id)?;
    Ok(release_id)
}
