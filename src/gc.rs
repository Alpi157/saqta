//! Retention only removes explicitly eligible command content, under the undo lock.
use crate::{
    journal::{self, Meta},
    output::Progress,
    paths,
    restore::dependencies::{self, Keep},
    rules::Policy,
    stats::ledger,
    sys,
};
use anyhow::{Result, bail};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs, io,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
const DAY: u64 = 86_400_000_000_000;
/// Whether a kept copy is regenerable: capture's own verdict, or the shared
/// definition for the project the command ran in (journals from before the
/// verdict was recorded, and commands run with rules off). `tagged` are the
/// folders whose CACHEDIR.TAG the command changed.
fn cached(e: &journal::Effect, p: &Path, policy: &Policy, tagged: &[PathBuf]) -> bool {
    !e.note.ordinary
        && (e.note.regenerable
            || policy.regenerable(p)
            || tagged.iter().any(|dir| p.starts_with(dir)))
}
pub fn quantity(s: &str, age: bool) -> Result<u64> {
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let n = s[..split].parse::<u64>()?;
    let suffix = s[split..].trim().to_ascii_lowercase();
    let factor = if age {
        match suffix.as_str() {
            "s" => 1_000_000_000,
            "m" => 60_000_000_000,
            "h" => 3_600_000_000_000,
            "d" | "" => DAY,
            "w" => 7 * DAY,
            _ => bail!("use s, m, h, d or w for duration"),
        }
    } else {
        match suffix.as_str() {
            "" | "b" => 1,
            "kb" | "k" => 1000,
            "mb" | "m" => 1_000_000,
            "gb" | "g" => 1_000_000_000,
            "kib" => 1 << 10,
            "mib" => 1 << 20,
            "gib" => 1 << 30,
            _ => bail!("use B, KB, MB, GB, KiB, MiB or GiB for size"),
        }
    };
    n.checked_mul(factor)
        .ok_or_else(|| anyhow::anyhow!("quantity is too large"))
}
/// What the store takes. `saqta stats` asks while gc may be deleting, so
/// anything that goes away at any point of the walk counts as nothing.
pub fn store_size(home: &Path) -> io::Result<u64> {
    fn walk(p: &Path, seen: &mut HashSet<(u64, u64)>) -> io::Result<u64> {
        match measure(p, seen) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
            size => size,
        }
    }
    fn measure(p: &Path, seen: &mut HashSet<(u64, u64)>) -> io::Result<u64> {
        let m = fs::symlink_metadata(p)?;
        if m.is_dir() {
            let mut size = 0u64;
            for e in fs::read_dir(p)? {
                size = size.saturating_add(walk(&e?.path(), seen)?);
            }
            Ok(size)
        } else if seen.insert((m.dev(), m.ino())) {
            Ok(m.len())
        } else {
            Ok(0)
        }
    }
    let mut seen = HashSet::new();
    Ok(walk(&home.join("cmd"), &mut seen)?
        .saturating_add(walk(&home.join("q"), &mut seen)?)
        .saturating_add(walk(&home.join("holds"), &mut seen)?))
}
#[derive(Serialize)]
struct Collection {
    id: u64,
    kind: &'static str,
    paths: Vec<String>,
    bytes: u64,
}
#[derive(Serialize)]
struct Report {
    dry_run: bool,
    before_bytes: u64,
    after_bytes: u64,
    collections: Vec<Collection>,
    /// Unfinished restores and what they kept (decision 0051).
    deferred: Option<String>,
    /// Commands kept because a retained pre-image changed.
    kept: Option<String>,
    /// Records gc could not read. They are kept, never collected.
    damaged: Vec<Damaged>,
    /// Commands whose collection failed. The others were collected.
    errors: Vec<String>,
    /// An unfinished restore kept the whole store: nothing was collected.
    #[serde(skip)]
    store_deferred: bool,
}
#[derive(Serialize)]
struct Damaged {
    id: u64,
    reason: String,
}
struct Candidate {
    meta: Meta,
    folder: PathBuf,
}
fn candidates(home: &Path, damaged: &mut Vec<Damaged>) -> Result<Vec<Candidate>> {
    let mut rows = Vec::new();
    if !home.join("cmd").exists() {
        return Ok(rows);
    }
    for entry in fs::read_dir(home.join("cmd"))? {
        let entry = entry?;
        let Some(id) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u64>().ok())
        else {
            continue;
        };
        let folder = entry.path();
        if folder.is_symlink() {
            continue;
        }
        let meta = match journal::read_json::<Meta>(&folder.join("meta")) {
            Ok(meta) if meta.id == id => meta,
            Ok(meta) => {
                damaged.push(Damaged {
                    id,
                    reason: format!(
                        "{}: command id {} disagrees with folder",
                        journal::display(&folder.join("meta")),
                        meta.id
                    ),
                });
                continue;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                damaged.push(Damaged {
                    id,
                    reason: e.to_string(),
                });
                continue;
            }
        };
        rows.push(Candidate { meta, folder });
    }
    rows.sort_by_key(|c| c.meta.id);
    Ok(rows)
}
impl Candidate {
    /// Finished, or without `end` and provably over (decision 0053).
    fn ended(&self) -> bool {
        self.folder.join("end").exists() || journal::over(&self.folder, &self.meta)
    }
}
fn protected(home: &Path, c: &Candidate, newest: &BTreeSet<u64>) -> bool {
    newest.contains(&c.meta.id)
        || crate::hold::keeps_command(home, c.meta.id)
        || c.folder.join("undo-in-progress").exists()
        || journal::running(home, &c.meta)
        || !c.ended()
}
fn qpath(home: &Path, id: u64) -> PathBuf {
    home.join("q/main").join(id.to_string())
}
pub fn expired(folder: &Path) -> Result<BTreeSet<String>> {
    Ok(journal::read_json_optional(&folder.join("expired.json"))?.unwrap_or_default())
}
fn collect_content(home: &Path, c: &Candidate, dry: bool) -> Result<Collection> {
    let effects = journal::settled_effects(&c.folder)?;
    let (policy, _) = Policy::load(&journal::path(&c.meta.cwd)?);
    let mut groups: BTreeMap<String, Vec<&journal::Effect>> = BTreeMap::new();
    for e in effects.iter().filter(|e| !e.quarantine.is_empty()) {
        groups.entry(e.quarantine.clone()).or_default().push(e);
    }
    let tagged: Vec<_> = effects
        .iter()
        .filter(|e| !e.quarantine.is_empty())
        .filter_map(|e| {
            let p = journal::path(&e.path).ok()?;
            (p.file_name() == Some(std::ffi::OsStr::new("CACHEDIR.TAG"))
                && fs::read(qpath(home, c.meta.id).join(&e.quarantine))
                    .is_ok_and(|b| crate::regenerable::cache_signature(&b)))
            .then(|| p.parent().map(Path::to_owned))
            .flatten()
        })
        .collect();
    let mut expired = expired(&c.folder)?;
    let mut paths = Vec::new();
    let mut bytes = 0;
    let mut remove = Vec::new();
    for (q, refs) in groups {
        if expired.contains(&q)
            || !refs
                .iter()
                .all(|e| journal::path(&e.path).is_ok_and(|p| cached(e, &p, &policy, &tagged)))
        {
            continue;
        }
        // Quarantine names are single entries produced by capture. Refuse damaged logs.
        if Path::new(&q).components().count() != 1 || q == "." || q == ".." {
            bail!("invalid quarantine name");
        }
        let path = qpath(home, c.meta.id).join(&q);
        if let Ok(m) = fs::symlink_metadata(&path) {
            if m.is_dir() {
                continue;
            }
            bytes += m.len();
            paths.extend(refs.iter().map(|e| e.path.clone()));
            expired.insert(q);
            remove.push(path);
        }
    }
    if !dry && !remove.is_empty() {
        journal::persist_pins(&c.folder, &effects)?;
        // Expiry is durable before unlink. A crash can leave extra content, never an unlabelled gap.
        journal::synced_json_write(&c.folder.join("expired.json"), &expired)?;
        for p in remove {
            fs::remove_file(p)?;
        }
    }
    Ok(Collection {
        id: c.meta.id,
        kind: "regenerable",
        paths,
        bytes,
    })
}
fn whole_paths(home: &Path, c: &Candidate) -> Result<Vec<PathBuf>> {
    let mut paths = vec![
        c.folder.clone(),
        qpath(home, c.meta.id),
        crate::hold::directory(home, c.meta.id),
    ];
    if home.join("q/main").exists() {
        for e in fs::read_dir(home.join("q/main"))? {
            let e = e?;
            if e.file_name()
                .to_str()
                .is_some_and(|s| s.starts_with(&format!("undo-{}-", c.meta.id)))
            {
                paths.push(e.path());
            }
        }
    }
    Ok(paths)
}
fn path_size(p: &Path) -> io::Result<u64> {
    let m = match fs::symlink_metadata(p) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    if !m.is_dir() {
        return Ok(m.len());
    }
    let mut n = 0;
    for e in fs::read_dir(p)? {
        n += path_size(&e?.path())?;
    }
    Ok(n)
}
fn tombstone(home: &Path, id: u64) -> PathBuf {
    home.join("holds").join(format!(".collect-{id}"))
}
/// Renames the hold folder out of the way before deleting it, so a crash never
/// leaves a half-deleted holds/<id> (ready without plan would break loading).
pub(crate) fn remove_hold(home: &Path, id: u64) -> io::Result<()> {
    let tombstone = tombstone(home, id);
    if fs::symlink_metadata(&tombstone).is_ok() {
        fs::remove_dir_all(&tombstone)?;
    }
    fs::rename(crate::hold::directory(home, id), &tombstone)?;
    fs::File::open(home.join("holds"))?.sync_all()?;
    fs::remove_dir_all(tombstone)
}
/// Finishes hold removals a crash interrupted.
fn remove_tombstones(home: &Path) -> io::Result<()> {
    let entries = match fs::read_dir(home.join("holds")) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        if entry
            .file_name()
            .as_encoded_bytes()
            .starts_with(b".collect-")
        {
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
    }
    Ok(())
}
/// Fault injection: a collection that is killed at a step of deleting whole
/// commands.
fn abort_for_test(_step: &str) {
    #[cfg(debug_assertions)]
    if std::env::var_os("SAQTA_TEST_ABORT_GC").is_some_and(|s| s == _step) {
        sys::exit(86);
    }
}
/// What a collection tells `saqta stats` (decision 0056). It never decides
/// what goes: a command whose counts can't be read or saved is deleted all the
/// same, and its counts are lost.
#[derive(Default)]
struct Counts {
    /// Commands whose counts couldn't be read, and why the first couldn't.
    unread: BTreeSet<u64>,
    reason: Option<String>,
    /// Counts the ledger couldn't take yet.
    unsaved: ledger::Leaving,
}
impl Counts {
    /// Make the commands' counts durable before anything of theirs goes.
    fn save(&mut self, home: &Path, commands: &[&Candidate]) {
        for c in commands {
            let id = c.meta.id;
            let command = ledger::Command::read(home, id)
                .and_then(|c| c.ok_or_else(|| anyhow::anyhow!("its meta is gone")));
            if let Err(e) = &command {
                self.unread.insert(id);
                self.reason
                    .get_or_insert_with(|| format!("command {id}: {e:#}"));
            }
            self.unsaved.insert(id, command.ok());
        }
        abort_for_test("counting");
        if ledger::leave(home, &self.unsaved).is_ok() {
            self.unsaved.clear();
        }
        abort_for_test("counted");
    }
    /// After the last deletion: tidy the ledger. Until then, and if that
    /// fails, what it holds is counted all the same. Returns one line when
    /// counts are lost.
    fn settle(mut self, home: &Path) -> Option<String> {
        abort_for_test("deleted");
        if let Err(e) = ledger::settle(home, &self.unsaved) {
            self.unread.extend(self.unsaved.keys());
            self.reason
                .get_or_insert_with(|| format!("can't write stats.json: {e}"));
        }
        // One that couldn't be deleted can still be counted later.
        let gone = |id: &&u64| !home.join("cmd").join(id.to_string()).exists();
        let lost = self.unread.iter().filter(gone).count();
        (lost > 0).then(|| {
            format!(
                "the counts of {lost} collected command{} are lost to saqta stats: {}",
                if lost == 1 { "" } else { "s" },
                self.reason.unwrap_or_default()
            )
        })
    }
}
fn collect_whole(home: &Path, c: &Candidate, dry: bool, kind: &'static str) -> Result<Collection> {
    let mut paths = whole_paths(home, c)?;
    paths.sort_by_key(|p| p == &c.folder);
    if !dry {
        let names: BTreeSet<_> = journal::settled_effects(&c.folder)?
            .into_iter()
            .filter_map(|e| (!e.quarantine.is_empty()).then_some(e.quarantine))
            .collect();
        journal::synced_json_write(&c.folder.join("expired.json"), &names)?;
        journal::drop_stale_marker(home, &c.meta);
    }
    let hold = crate::hold::directory(home, c.meta.id);
    let mut bytes = 0;
    for p in paths {
        bytes += path_size(&p)?;
        if dry || !p.exists() {
            continue;
        }
        if p == c.folder {
            abort_for_test("half");
        }
        if p == hold {
            remove_hold(home, c.meta.id)?;
        } else {
            fs::remove_dir_all(p)?;
        }
    }
    Ok(Collection {
        id: c.meta.id,
        kind,
        paths: vec![],
        bytes,
    })
}
/// Commands whose kept copies no longer match their records, and every
/// command that keeps a copy of the same inode. gc keeps the whole group until
/// all of it reaches the whole-command age (docs/decisions/0041).
#[derive(Default)]
struct Changed {
    commands: BTreeSet<u64>,
    reasons: Vec<String>,
}

impl Changed {
    fn message(&self) -> Option<String> {
        if self.commands.is_empty() {
            return None;
        }
        let ids: Vec<_> = self.commands.iter().map(u64::to_string).collect();
        Some(format!(
            "kept commands {} because a retained pre-image changed ({}); they go together at the normal age, or undo newer commands first",
            ids.join(", "),
            self.reasons.join("; ")
        ))
    }
}

fn validate_preimages(home: &Path, rows: &[Candidate], damaged: &mut Vec<Damaged>) -> Changed {
    let mut changed = Changed::default();
    let mut owners: BTreeMap<(u64, u64), BTreeSet<u64>> = BTreeMap::new();
    let mut stale_inodes = BTreeSet::new();
    for c in rows {
        if !c.ended()
            || c.folder.join("undone").exists()
            || c.folder.join("undo-in-progress").exists()
        {
            continue;
        }
        if let Err(e) = validate_command(home, c, &mut changed, &mut owners, &mut stale_inodes) {
            damaged.push(Damaged {
                id: c.meta.id,
                reason: format!("{e:#}"),
            });
        }
    }
    for inode in stale_inodes {
        changed
            .commands
            .extend(owners.get(&inode).into_iter().flatten());
    }
    changed
}
fn validate_command(
    home: &Path,
    c: &Candidate,
    changed: &mut Changed,
    owners: &mut BTreeMap<(u64, u64), BTreeSet<u64>>,
    stale_inodes: &mut BTreeSet<(u64, u64)>,
) -> Result<()> {
    let expired = expired(&c.folder)?;
    let restored = crate::hold::restored_sequences(home, c.meta.id)?;
    for e in journal::settled_effects(&c.folder)? {
        if e.quarantine.is_empty() || expired.contains(&e.quarantine) || restored.contains(&e.seq) {
            continue;
        }
        let Some(saved) = journal::state(&qpath(home, c.meta.id).join(&e.quarantine))? else {
            if changed.commands.insert(c.meta.id) {
                changed
                    .reasons
                    .push(format!("missing pre-image in command {}", c.meta.id));
            }
            continue;
        };
        // A copy is linked to the file it came from by the recorded
        // identity, a hard link by its own inode as well.
        let identities: Vec<_> = std::iter::once((saved.dev, saved.ino))
            .chain(e.note.before.as_ref().map(|b| (b.dev, b.ino)))
            .collect();
        for identity in &identities {
            owners.entry(*identity).or_default().insert(c.meta.id);
        }
        // A kept file that is not the one its entry describes counts like
        // one that changed (decision 0067).
        if let Some(expected) = e.note.before
            && (e.fault.is_some()
                || saved.mode != expected.mode
                || saved.size != expected.size
                || saved.mtime != expected.mtime
                || saved.mtime_ns != expected.mtime_ns)
        {
            stale_inodes.extend(identities);
            if changed.commands.insert(c.meta.id) {
                changed
                    .reasons
                    .push(format!("pre-image changed in command {}", c.meta.id));
            }
        }
    }
    Ok(())
}

/// What unfinished restores keep. `Err` names a restore that keeps the
/// whole store; `Ok` the commands they may read, and a note on each.
fn unfinished_restores(
    home: &Path,
) -> std::result::Result<(BTreeSet<u64>, Option<String>), String> {
    let mut keep = BTreeSet::new();
    let mut notes = Vec::new();
    let mut whole = Vec::new();
    for u in dependencies::unfinished(home) {
        match &u.keep {
            Keep::Set(ids) => {
                keep.extend(ids);
                let ids: Vec<_> = ids.iter().map(u64::to_string).collect();
                notes.push(format!(
                    "{}: collection deferred for commands {} it may read; finish it with {}",
                    u.describe(),
                    ids.join(", "),
                    u.exit()
                ));
            }
            Keep::Store(reason) => whole.push(format!(
                "{}: can't tell what it reads ({reason}); finish it with {}",
                u.describe(),
                u.exit()
            )),
        }
    }
    if !whole.is_empty() {
        return Err(format!(
            "{}; collection deferred for the whole store",
            whole.join("; ")
        ));
    }
    Ok((keep, (!notes.is_empty()).then(|| notes.join("; "))))
}
fn collect(home: &Path, dry: bool, age: u64, max: u64) -> Result<Report> {
    let mut damaged = Vec::new();
    let rows = candidates(home, &mut damaged)?;
    let (keep, deferred) = match unfinished_restores(home) {
        Ok(found) => found,
        Err(reason) => {
            let bytes = store_size(home)?;
            return Ok(Report {
                dry_run: dry,
                before_bytes: bytes,
                after_bytes: bytes,
                collections: vec![],
                deferred: Some(reason),
                kept: None,
                damaged,
                errors: vec![],
                store_deferred: true,
            });
        }
    };
    if !dry {
        remove_tombstones(home)?;
    }
    let changed = validate_preimages(home, &rows, &mut damaged);
    let mut newest: BTreeSet<u64> = rows.iter().rev().take(3).map(|c| c.meta.id).collect();
    // Kept like the newest: what unfinished restores read, and damaged records.
    newest.extend(&keep);
    newest.extend(damaged.iter().map(|d| d.id));
    let mut errors = Vec::new();
    let before = store_size(home)?;
    let now = journal::now();
    let mut collections = Vec::new();
    // Hold every eligible command lock throughout all three passes. Undo uses the same lock.
    let mut locks = Vec::new();
    let mut eligible = Vec::new();
    for c in &rows {
        if protected(home, c, &newest) {
            continue;
        }
        if !dry {
            let f = journal::private_file(&c.folder.join("undo.lock"))?;
            if sys::flock_exclusive(f.as_raw_fd(), true).is_err() {
                continue;
            }
            if protected(home, c, &newest) {
                continue;
            }
            locks.push(f);
        }
        eligible.push(c);
    }
    let old = |c: &Candidate| now.saturating_sub(c.meta.start_ns) > age;
    // The changed group goes only as a whole, once all of it is old enough.
    let group_ages_out = changed.commands.iter().all(|id| {
        eligible
            .iter()
            .any(|c: &&Candidate| c.meta.id == *id && old(c))
    });
    let held_back = |c: &Candidate| changed.commands.contains(&c.meta.id);
    for c in &eligible {
        if held_back(c) {
            continue;
        }
        if now.saturating_sub(c.meta.start_ns) > DAY {
            match collect_content(home, c, dry) {
                Ok(item) if !item.paths.is_empty() => collections.push(item),
                Ok(_) => {}
                Err(e) => errors.push(format!("command {}: {e:#}", c.meta.id)),
            }
        }
    }
    let content_bytes: BTreeMap<_, _> = collections
        .iter()
        .map(|item| (item.id, item.bytes))
        .collect();
    let aged = eligible.iter().copied();
    let aged: Vec<_> = aged
        .filter(|c| old(c) && (!held_back(c) || group_ages_out))
        .collect();
    // Tried once: the size pass below doesn't try them again.
    let removed: BTreeSet<_> = aged.iter().map(|c| c.meta.id).collect();
    let mut counts = Counts::default();
    if !dry {
        counts.save(home, &aged);
    }
    for c in aged {
        let mut item = match collect_whole(home, c, dry, "age") {
            Ok(item) => item,
            Err(e) => {
                errors.push(format!("command {}: {e:#}", c.meta.id));
                continue;
            }
        };
        if dry {
            item.bytes = item
                .bytes
                .saturating_sub(*content_bytes.get(&c.meta.id).unwrap_or(&0));
        }
        collections.push(item);
    }
    let mut after = if dry {
        before.saturating_sub(collections.iter().map(|c| c.bytes).sum())
    } else {
        store_size(home)?
    };
    for c in &eligible {
        if after <= max {
            break;
        }
        if removed.contains(&c.meta.id) || held_back(c) {
            continue;
        }
        if !dry {
            counts.save(home, &[c]);
        }
        let mut item = match collect_whole(home, c, dry, "size") {
            Ok(item) => item,
            Err(e) => {
                errors.push(format!("command {}: {e:#}", c.meta.id));
                continue;
            }
        };
        if dry {
            item.bytes = item
                .bytes
                .saturating_sub(*content_bytes.get(&c.meta.id).unwrap_or(&0));
        }
        after = if dry {
            after.saturating_sub(item.bytes)
        } else {
            store_size(home)?
        };
        collections.push(item);
    }
    if !dry {
        errors.extend(counts.settle(home));
    }
    drop(locks);
    Ok(Report {
        dry_run: dry,
        before_bytes: before,
        after_bytes: after,
        collections,
        deferred,
        kept: if group_ages_out && !changed.commands.is_empty() {
            None
        } else {
            changed.message()
        },
        damaged,
        errors,
        store_deferred: false,
    })
}
pub fn run(dry: bool, age: &str, max: &str, json: bool) -> Result<i32> {
    if crate::exec::is_supervised() {
        bail!("run gc in your own terminal");
    }
    let age = quantity(age, true)?;
    let max = quantity(max, false)?;
    let home = paths::home()?;
    let _lock = if dry {
        None
    } else {
        let f = journal::private_file(&home.join("gc.lock"))?;
        sys::flock_exclusive(f.as_raw_fd(), true)?;
        Some(f)
    };
    if !dry {
        // A Claude Code call whose process is gone can't write any more.
        // Record it, so its journal ends and its unused copy goes.
        crate::claude::calls::close_gone(&home, None);
    }
    let report = if dry {
        collect(&home, dry, age, max)?
    } else {
        let result = collect(&home, dry, age, max);
        let error = result.as_ref().err().map(|e| format!("{e:#}"));
        let report = finish(&home, result);
        let _ = crate::sessions::prune(&home);
        let _ = crate::notices::prune(&home);
        let _ = crate::restore::stands::prune(&home);
        rotate(&home);
        match report {
            Some(report) => report,
            None => bail!("{}", error.unwrap_or_default()),
        }
    };
    let mut out = Progress::new(io::stdout());
    if json {
        out.line(format_args!("{}", serde_json::to_string_pretty(&report)?));
    } else {
        if let Some(reason) = &report.deferred {
            out.line(format_args!("{reason}"));
        }
        if let Some(kept) = &report.kept {
            out.line(format_args!("{kept}"));
        }
        for d in &report.damaged {
            out.line(format_args!(
                "damaged record kept, not collected: command {}: {}",
                d.id, d.reason
            ));
        }
        for e in &report.errors {
            out.line(format_args!("error: {e}"));
        }
        for c in &report.collections {
            out.line(format_args!(
                "{}command {}: {} ({} bytes)",
                if dry { "would collect " } else { "collected " },
                c.id,
                c.kind,
                c.bytes
            ));
        }
        out.line(format_args!(
            "store size: {} bytes -> {} bytes{}",
            report.before_bytes,
            report.after_bytes,
            if dry { " (dry run)" } else { "" }
        ));
    }
    Ok(0)
}
/// After `log`, `show`, `status` or `undo`: start the daily collection when
/// it is due.
pub fn maybe_gc() {
    if crate::exec::is_supervised() {
        return;
    }
    let Ok(home) = paths::home() else {
        return;
    };
    if reserve_day(&home) {
        spawn_collector(true);
    }
}

/// After a supervised command ends, in the wrapper (docs/decisions/0039):
/// start a detached collector for the daily collection or a temp rotation.
/// When neither is due this costs one stat and one small read.
pub fn after_command() {
    if crate::exec::is_supervised() {
        return;
    }
    let Ok(home) = paths::home_location() else {
        return;
    };
    let rotate = crate::rotation::pending(&home);
    let daily = reserve_day(&home);
    if rotate || daily {
        spawn_collector(daily);
    }
}

fn attempted(home: &Path) -> u64 {
    fs::read(home.join("gc-attempt"))
        .ok()
        .and_then(|b| journal::parse_json::<u64>(&home.join("gc-attempt"), &b).ok())
        .unwrap_or(0)
}

/// Reserve today's collection under the collector lock. True when this
/// caller should start it.
fn reserve_day(home: &Path) -> bool {
    if journal::now().saturating_sub(attempted(home)) < DAY {
        return false;
    }
    let Ok(lock) = journal::private_file(&home.join("gc.lock")) else {
        return false;
    };
    if sys::flock_exclusive(lock.as_raw_fd(), true).is_err() {
        return false;
    }
    if journal::now().saturating_sub(attempted(home)) < DAY {
        return false;
    }
    // Reserve the day before spawning. This is bounded work on the interactive path.
    journal::json_write(&home.join("gc-attempt"), &journal::now()).is_ok()
}

/// A collector in its own process group, with no standard streams of the
/// caller, so a signal to the agent command's group doesn't reach it and it
/// holds no pipe the agent waits on. Killing it is safe: expiry is durable
/// before any unlink.
fn spawn_collector(daily: bool) {
    use std::os::unix::process::CommandExt;
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut command = Command::new(exe);
    command.args(["gc", "--auto"]);
    if daily {
        command.arg("--daily");
    }
    let _ = command
        .env_remove("SAQTA_SUPERVISED")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
}

/// `saqta gc --auto`: the detached collector. It runs the daily collection
/// when `daily` (already reserved), then a temp rotation when one is pending.
pub fn auto(daily: bool) -> Result<i32> {
    if crate::exec::is_supervised() {
        return Ok(0);
    }
    // The wrapper blocks SIGTERM and SIGHUP, and the mask survives exec. The
    // collector takes signals normally: its own process group keeps it out of
    // the agent command's.
    sys::clear_mask();
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var("SAQTA_TEST_GC_DELAY_MS")
        .ok()
        .and_then(|s| s.parse().ok())
    {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
    let home = paths::home()?;
    let lock = journal::private_file(&home.join("gc.lock"))?;
    // Wait for a running collector: the work it leaves is still due.
    sys::flock_exclusive(lock.as_raw_fd(), false)?;
    if daily {
        crate::claude::calls::close_gone(&home, None);
        finish(&home, collect(&home, false, 7 * DAY, 5_000_000_000));
        let _ = crate::sessions::prune(&home);
        let _ = crate::notices::prune(&home);
        let _ = crate::restore::stands::prune(&home);
        rotate(&home);
    }
    // Commands that marked the store while this one waited or swept.
    for _ in 0..3 {
        if !crate::rotation::pending(&home) {
            break;
        }
        rotate(&home);
    }
    Ok(0)
}

/// Record a collection's outcome where `status` reads it.
fn finish(home: &Path, result: Result<Report>) -> Option<Report> {
    if result.is_ok() {
        let _ = journal::json_write(&home.join("gc-attempt"), &journal::now());
    }
    match result {
        Ok(report) if report.store_deferred => {
            // Not a collection: last-gc keeps the last real one.
            let since = journal::read_json_optional::<Deferral>(&home.join(DEFERRED))
                .ok()
                .flatten()
                .map_or_else(journal::now, |d| d.since);
            let reason = report.deferred.clone().unwrap_or_default();
            let _ = journal::json_write(&home.join(DEFERRED), &Deferral { since, reason });
            Some(report)
        }
        Ok(report) => {
            let _ = fs::remove_file(home.join(DEFERRED));
            match report.errors.is_empty() {
                true => {
                    let _ = fs::remove_file(home.join(FAILURE));
                }
                false => {
                    let _ = journal::json_write(&home.join(FAILURE), &report.errors.join("; "));
                }
            }
            // A kept group is reported until it ages out, like an error.
            match &report.kept {
                Some(kept) => {
                    let _ = journal::json_write(&home.join("last-gc-error"), kept);
                }
                None => {
                    let _ = fs::remove_file(home.join("last-gc-error"));
                }
            }
            let _ = journal::json_write(&home.join(LAST), &journal::now());
            Some(report)
        }
        Err(e) => {
            let _ = journal::json_write(&home.join(FAILURE), &format!("{e:#}"));
            None
        }
    }
}
/// When the last collection finished.
pub const LAST: &str = "last-gc";
/// A whole-store deferral, kept for `status` until a real collection.
const DEFERRED: &str = "last-gc-deferred";
/// The last gc's errors. `last-gc-error` keeps its old meaning: the kept
/// group's text.
const FAILURE: &str = "last-gc-failure";
#[derive(Serialize, serde::Deserialize)]
struct Deferral {
    since: u64,
    reason: String,
}

/// Commands whose automatic restore could not finish.
fn restore_failures(home: &Path) -> Vec<u64> {
    let mut ids: Vec<u64> = fs::read_dir(home.join("cmd"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().join("restore-failed").exists())
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .collect();
    ids.sort_unstable();
    ids
}

/// Temp rotation, with its last error kept for `status`.
fn rotate(home: &Path) {
    match crate::rotation::sweep(home) {
        Ok(_) => {
            let _ = fs::remove_file(home.join("last-rotation-error"));
        }
        Err(e) => {
            let _ = journal::json_write(&home.join("last-rotation-error"), &format!("{e:#}"));
        }
    }
}
pub fn status(home: &Path) -> Result<()> {
    let last = journal::read_json_optional::<u64>(&home.join(LAST))?
        .map(sys::local_time)
        .transpose()?
        .unwrap_or_else(|| "never".into());
    for id in crate::hold::open_holds(home)? {
        println!("open hold: {id} (saqta show {id})");
    }
    for u in dependencies::unfinished(home) {
        println!(
            "unfinished: {} (run {} in your own terminal)",
            u.describe(),
            u.exit()
        );
    }
    for (id, reason) in journal::damaged(&journal::list(home, usize::MAX)?) {
        println!("damaged record, kept: command {id}: {reason}");
    }
    for id in restore_failures(home) {
        if crate::hold::pending(home, id) {
            continue;
        }
        if let Some(exit) = crate::hold::failed_exit(home, id) {
            println!(
                "automatic restore could not finish: command {id} (run {exit} in your own terminal)"
            );
        }
    }
    println!("store size: {} bytes; last gc: {last}", store_size(home)?);
    if let Some(d) = journal::read_json_optional::<Deferral>(&home.join(DEFERRED))? {
        println!(
            "gc deferred since {}: {}",
            sys::local_time(d.since)?,
            d.reason
        );
    }
    if let Some(error) = journal::read_json_optional::<String>(&home.join(FAILURE))? {
        println!("error: last gc failed: {error}");
    }
    if let Some(error) = journal::read_json_optional::<String>(&home.join("last-gc-error"))? {
        println!("last gc kept retained versions: {error}");
    }
    if let Some(error) = journal::read_json_optional::<String>(&home.join("last-rotation-error"))? {
        println!("last temp rotation stopped: {error}");
    }
    Ok(())
}
