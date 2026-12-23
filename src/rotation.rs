//! Temp rotation (docs/decisions/0040). A tool like pytest creates a tree
//! under the temp root in one run and deletes an older run's tree in a later
//! one. Saqta keeps every deleted file, so the store would grow by a run's
//! worth each time. After a command that created or kept temp files, a
//! detached collector expires early the kept copies of files that an earlier
//! agent command created there, in every command but the newest one that
//! touched the temp root. Everything else keeps the normal retention.
use crate::{
    journal::{self, Effect, Meta, State},
    paths,
    restore::dependencies::Keep,
    sys,
};
use anyhow::{Result, bail};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
};

/// In a command folder: the command created or kept files under the temp root.
const MARK: &str = "temp-root";
/// In a command folder: rotation has handled the command.
const SWEPT: &str = "temp-swept";
/// In the store: a command marked itself since the last sweep.
const PENDING: &str = "temp-rotation-pending";
/// In a command folder: quarantine names that rotation expired.
pub const EARLY: &str = "expired-early.json";
/// File times come from the coarse clock, which can trail the command's start.
pub(crate) const BIRTH_SLACK_NS: i128 = 20_000_000;

/// Called by capture the first time a command touches the temp root.
pub fn mark(home: &Path, folder: &Path) {
    for path in [folder.join(MARK), home.join(PENDING)] {
        let _ = journal::private_file(&path);
    }
}

pub fn pending(home: &Path) -> bool {
    home.join(PENDING).exists()
}

/// Quarantine names that rotation expired in this command.
pub fn early(folder: &Path) -> std::io::Result<BTreeSet<String>> {
    Ok(journal::read_json_optional(&folder.join(EARLY))?.unwrap_or_default())
}

struct Marked {
    id: u64,
    meta: Meta,
    folder: PathBuf,
    /// None while the command may still run. One whose supervisor died has no
    /// `end`: its last recorded effect stands in (decision 0053).
    end_ns: Option<u64>,
}

/// A file an agent command created under the temp root, as it left it.
struct Creation {
    id: u64,
    state: State,
    start_ns: u64,
    end_ns: u64,
}

/// Expire what rotation may expire. The caller holds gc.lock. Returns the
/// number of kept copies removed.
pub fn sweep(home: &Path) -> Result<usize> {
    let _ = fs::remove_file(home.join(PENDING));
    // What unfinished restores may read stays, as for gc (decision 0051).
    let mut keep: BTreeSet<u64> = BTreeSet::new();
    for u in crate::restore::dependencies::unfinished(home) {
        match &u.keep {
            Keep::Set(ids) => keep.extend(ids),
            Keep::Store(reason) => bail!(
                "{}: can't tell what it reads ({reason}); rotation waits until {} finishes it",
                u.describe(),
                u.exit()
            ),
        }
    }
    let marked = marked(home)?;
    let Some(newest) = marked.last().map(|c| c.id) else {
        return Ok(0);
    };
    let temp_root = paths::temp_root();
    let mut removed = 0;
    let mut errors = Vec::new();
    for c in &marked {
        if c.id >= newest
            || keep.contains(&c.id)
            || c.end_ns.is_none()
            || c.folder.join(SWEPT).exists()
            || c.folder.join("undone").exists()
            || c.folder.join("undo-in-progress").exists()
            || crate::hold::directory(home, c.id).exists()
            || journal::running(home, &c.meta)
        {
            continue;
        }
        // Undo takes the same lock. A busy command waits for the next sweep.
        let lock = journal::private_file(&c.folder.join("undo.lock"))?;
        if sys::flock_exclusive(lock.as_raw_fd(), true).is_err() {
            continue;
        }
        // One command's failure never stops the others.
        match expire(home, c, &marked, &temp_root) {
            Ok(n) => {
                removed += n;
                journal::private_file(&c.folder.join(SWEPT))?;
            }
            Err(e) => errors.push(format!("command {}: {e:#}", c.id)),
        }
    }
    if !errors.is_empty() {
        bail!("{}", errors.join("; "));
    }
    Ok(removed)
}

fn marked(home: &Path) -> Result<Vec<Marked>> {
    let mut rows = Vec::new();
    for entry in fs::read_dir(home.join("cmd"))? {
        let entry = entry?;
        let Some(id) = entry.file_name().to_str().and_then(|s| s.parse().ok()) else {
            continue;
        };
        let folder = entry.path();
        if folder.is_symlink() || !folder.join(MARK).exists() {
            continue;
        }
        let Ok(meta) = journal::read_json::<Meta>(&folder.join("meta")) else {
            continue;
        };
        if meta.id != id {
            continue;
        }
        let end_ns = journal::read_json_optional::<journal::End>(&folder.join("end"))
            .ok()
            .flatten()
            .map(|end| end.end_ns)
            .or_else(|| journal::over_at(home, &folder, &meta));
        rows.push(Marked {
            id,
            end_ns,
            meta,
            folder,
        });
    }
    rows.sort_by_key(|c| c.id);
    Ok(rows)
}

fn birth_ns(state: &State) -> Option<i128> {
    let (sec, nsec) = state.incarnation.birth?;
    Some(i128::from(sec) * 1_000_000_000 + i128::from(nsec))
}

/// Files that earlier finished agent commands created under the temp root at
/// `wanted` paths, by path. Only commands whose run contains one of `births`
/// are read, so a sweep reads a few journals, not the store.
fn creations(
    marked: &[Marked],
    before: u64,
    wanted: &BTreeSet<&str>,
    births: &[i128],
    temp_root: &Path,
) -> Result<HashMap<String, Vec<Creation>>> {
    let mut found: HashMap<String, Vec<Creation>> = HashMap::new();
    for c in marked {
        let Some(end_ns) = c.end_ns else {
            continue;
        };
        let window = i128::from(c.meta.start_ns) - BIRTH_SLACK_NS..=i128::from(end_ns);
        if c.id >= before
            || c.meta.origin.as_deref() == Some("person")
            || c.folder.join("undone").exists()
            || !births.iter().any(|b| window.contains(b))
        {
            continue;
        }
        // An unreadable record names no creation, so rotation keeps more.
        let Ok(effects) = journal::read_effects(&c.folder) else {
            continue;
        };
        let created: BTreeSet<String> = effects
            .into_iter()
            .filter(|e| e.op == "create" && wanted.contains(e.path.as_str()))
            .filter(|e| journal::path(&e.path).is_ok_and(|p| p.starts_with(temp_root)))
            .map(|e| e.path)
            .collect();
        if created.is_empty() {
            continue;
        }
        let Ok(posts) = journal::post_states(&c.folder) else {
            continue;
        };
        for (path, state) in posts.known {
            if let Some(state) = state
                && created.contains(&path)
            {
                found.entry(path).or_default().push(Creation {
                    id: c.id,
                    state,
                    start_ns: c.meta.start_ns,
                    end_ns,
                });
            }
        }
    }
    Ok(found)
}

/// The same file: device, inode and birth, and the generation when both
/// records have one.
fn same_file(a: &State, b: &State) -> bool {
    a.dev == b.dev
        && a.ino == b.ino
        && a.incarnation.birth.is_some()
        && a.incarnation.birth == b.incarnation.birth
        && a.incarnation
            .generation
            .zip(b.incarnation.generation)
            .is_none_or(|(x, y)| x == y)
}

/// The kept version at this effect is a file an earlier agent command created
/// at the same path, born while that command ran.
fn rotatable(
    e: &Effect,
    command: u64,
    creations: &HashMap<String, Vec<Creation>>,
    temp_root: &Path,
) -> bool {
    let Some(before) = e.note.before.as_ref() else {
        return false;
    };
    if !matches!(e.op.as_str(), "delete" | "modify")
        || !journal::path(&e.path).is_ok_and(|p| p.starts_with(temp_root))
    {
        return false;
    }
    let Some(birth) = birth_ns(before) else {
        return false;
    };
    creations.get(&e.path).into_iter().flatten().any(|p| {
        p.id < command
            && same_file(&p.state, before)
            && birth >= i128::from(p.start_ns) - BIRTH_SLACK_NS
            && birth <= i128::from(p.end_ns)
    })
}

fn expire(home: &Path, c: &Marked, marked: &[Marked], temp_root: &Path) -> Result<usize> {
    let effects = journal::read_effects(&c.folder)?;
    let candidates: Vec<&Effect> = effects
        .iter()
        .filter(|e| {
            !e.quarantine.is_empty()
                && matches!(e.op.as_str(), "delete" | "modify")
                && journal::path(&e.path).is_ok_and(|p| p.starts_with(temp_root))
        })
        .collect();
    if candidates.is_empty() {
        return Ok(0);
    }
    let wanted: BTreeSet<&str> = candidates.iter().map(|e| e.path.as_str()).collect();
    let mut births: Vec<i128> = candidates
        .iter()
        .filter_map(|e| e.note.before.as_ref().and_then(birth_ns))
        .collect();
    births.sort_unstable();
    births.dedup();
    let creations = creations(marked, c.id, &wanted, &births, temp_root)?;
    let creations = &creations;
    let mut groups: BTreeMap<&str, Vec<&Effect>> = BTreeMap::new();
    for e in effects.iter().filter(|e| !e.quarantine.is_empty()) {
        groups.entry(&e.quarantine).or_default().push(e);
    }
    let mut expired = crate::gc::expired(&c.folder)?;
    let mut early = early(&c.folder)?;
    let quarantine = home.join("q/main").join(c.id.to_string());
    let mut remove = Vec::new();
    for (name, refs) in groups {
        if expired.contains(name)
            || !refs
                .iter()
                .all(|e| e.fault.is_none() && rotatable(e, c.id, creations, temp_root))
        {
            continue;
        }
        // Quarantine names are single entries produced by capture. Refuse damaged logs.
        if Path::new(name).components().count() != 1 || name == "." || name == ".." {
            anyhow::bail!("invalid quarantine name");
        }
        let path = quarantine.join(name);
        if fs::symlink_metadata(&path).map_or(true, |m| m.is_dir()) {
            continue;
        }
        expired.insert(name.to_owned());
        early.insert(name.to_owned());
        remove.push(path);
    }
    if remove.is_empty() {
        return Ok(0);
    }
    journal::persist_pins(&c.folder, &effects)?;
    // Labels are durable before unlink: a crash leaves extra content, never an
    // unexplained gap.
    journal::synced_json_write(&c.folder.join(EARLY), &early)?;
    journal::synced_json_write(&c.folder.join("expired.json"), &expired)?;
    let mut removed = 0;
    for path in remove {
        match fs::remove_file(&path) {
            Ok(()) => removed += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(removed)
}
