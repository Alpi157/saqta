//! What an unfinished restore can still read in the store (decision 0051).
//!
//! An undo, an automatic restore or a release that stopped partway resumes
//! from its recovery folder. It reads its own command's kept copies, the
//! recovery folders that its checkpoints and the store's alias records
//! name (data handles of earlier undos), and, while it still has to stage
//! the original prefix of a grown file, later commands' kept copies and
//! every recovery folder (`later_prefix`, `displaced_copy`,
//! `rewritten_since`). gc and temp rotation keep exactly those commands.
use super::*;

/// Which kind of restore stopped partway.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Undo,
    Hold,
    Release,
}

/// The commands an unfinished restore can depend on.
pub enum Keep {
    Set(BTreeSet<u64>),
    /// Saqta can't tell: keep the whole store, and say why.
    Store(String),
}

pub struct Unfinished {
    pub id: u64,
    pub kind: Kind,
    pub keep: Keep,
}

impl Unfinished {
    pub fn describe(&self) -> String {
        let id = self.id;
        match self.kind {
            Kind::Undo => format!("undo in progress for command {id}"),
            Kind::Hold => format!("automatic restore of command {id} stopped partway"),
            Kind::Release => format!("release of command {id} is incomplete"),
        }
    }
    /// The command a person runs to finish it.
    pub fn exit(&self) -> String {
        let id = self.id;
        match self.kind {
            Kind::Undo | Kind::Hold => format!("saqta undo {id} --resume"),
            Kind::Release => format!("saqta release {id}"),
        }
    }
}

fn numbered(name: &OsStr) -> Option<u64> {
    name.to_str()?.parse().ok()
}

/// Every unfinished restore in the store, by command.
pub fn unfinished(home: &Path) -> Vec<Unfinished> {
    let mut found = Vec::new();
    for entry in fs::read_dir(home.join("cmd"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let Some(id) = numbered(&entry.file_name()) else {
            continue;
        };
        let marker = entry.path().join("undo-in-progress");
        if !marker.exists() {
            continue;
        }
        let keep = match journal::read_json::<String>(&marker).and_then(|s| journal::path(&s)) {
            Ok(backup) => dependencies(home, id, &[id], &backup, true),
            Err(e) => Keep::Store(e.to_string()),
        };
        found.push(Unfinished {
            id,
            kind: Kind::Undo,
            keep,
        });
    }
    for entry in fs::read_dir(home.join("holds"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let Some(id) = numbered(&entry.file_name()) else {
            continue;
        };
        let folder = entry.path();
        if crate::hold::pending(home, id) {
            found.push(Unfinished {
                id,
                kind: Kind::Hold,
                keep: dependencies(home, id, &[id], &folder.join("restore"), true),
            });
        }
        let release = folder.join("release");
        if release.join("id").exists() && !folder.join("released").exists() {
            let keep = match journal::read_json::<u64>(&release.join("id")) {
                // The release journal names only the hold's own copies, so
                // no grown-file prefix is ever staged from another command.
                Ok(rid) => dependencies(home, id, &[id, rid], &release.join("recovery"), false),
                Err(e) => Keep::Store(e.to_string()),
            };
            found.push(Unfinished {
                id,
                kind: Kind::Release,
                keep,
            });
        }
    }
    found.sort_by_key(|u| u.id);
    found
}

/// The commands the restore of `id` with recovery folder `backup` can read.
fn dependencies(home: &Path, id: u64, own: &[u64], backup: &Path, sizes: bool) -> Keep {
    match named_commands(home, backup) {
        Ok(mut keep) => {
            keep.extend(own);
            if sizes {
                match unstaged_sizes(home, id, backup) {
                    Ok(false) => {}
                    Ok(true) => keep.extend(later_and_recovery_owners(home, id)),
                    Err(e) => return Keep::Store(format!("{e:#}")),
                }
            }
            Keep::Set(keep)
        }
        Err(e) => Keep::Store(format!("{e:#}")),
    }
}

/// Commands whose store folders the restore's records name: its
/// checkpoints (every complete state.log frame, as `checkpoints::load`
/// reads them), its alias observations, and the store's alias and data
/// handle records.
fn named_commands(home: &Path, backup: &Path) -> io::Result<BTreeSet<u64>> {
    let mut documents = Vec::new();
    for file in [
        backup.join("state.json"),
        backup.join("alias-observations.json"),
        home.join("undo-data-handles.json"),
        home.join("undo-aliases.json"),
    ] {
        if let Some(value) = journal::read_json_optional::<serde_json::Value>(&file)? {
            documents.push(value);
        }
    }
    match fs::read(backup.join("state.log")) {
        Ok(bytes) => {
            // An incomplete final frame never authorized a mutation.
            if let Some(end) = bytes.iter().rposition(|&b| b == b'\n') {
                for line in bytes[..end].split(|&b| b == b'\n') {
                    documents.push(journal::parse_json(
                        &backup.join("state.log"),
                        checkpoints::json(line),
                    )?);
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut owners = BTreeSet::new();
    for document in &documents {
        strings(document, &mut |text| {
            if let Some(owner) = owner(home, text) {
                owners.insert(owner);
            }
        });
    }
    Ok(owners)
}

fn strings(value: &serde_json::Value, found: &mut impl FnMut(&str)) {
    match value {
        serde_json::Value::String(text) => found(text),
        serde_json::Value::Array(items) => {
            for item in items {
                strings(item, found);
            }
        }
        serde_json::Value::Object(map) => {
            for (key, item) in map {
                found(key);
                strings(item, found);
            }
        }
        _ => {}
    }
}

/// The command a store path belongs to: `q/main/ID/...`,
/// `q/main/undo-ID-START/...` or `holds/ID/...`.
fn owner(home: &Path, text: &str) -> Option<u64> {
    let path = journal::path(text).ok()?;
    let tail = path.strip_prefix(home).ok()?;
    let mut parts = tail.iter();
    match parts.next()?.as_bytes() {
        b"q" => {
            if parts.next()?.as_bytes() != b"main" {
                return None;
            }
            let folder = parts.next()?.to_str()?;
            match folder.strip_prefix("undo-") {
                Some(rest) => rest.split('-').next()?.parse().ok(),
                None => folder.parse().ok(),
            }
        }
        b"holds" => numbered(parts.next()?),
        _ => None,
    }
}

/// Whether a grown file of command `id` has no staged original prefix in
/// the recovery folder yet: its resume would look for one in later
/// commands and other recovery folders.
fn unstaged_sizes(home: &Path, id: u64, backup: &Path) -> Result<bool> {
    let r = journal::load(home, id)?;
    // The same selection as `Undo::prepare_sizes`.
    Ok(r.effects.iter().any(|e| {
        e.op == "size"
            && r.outcomes.get(&e.seq) != Some(&false)
            && !backup.join(format!("size-{}", e.seq)).exists()
    }))
}

/// Every command after `id`, and every command with a recovery folder.
fn later_and_recovery_owners(home: &Path, id: u64) -> BTreeSet<u64> {
    let mut keep: BTreeSet<u64> = fs::read_dir(home.join("cmd"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| numbered(&entry.file_name()))
        .filter(|&later| later > id)
        .collect();
    for entry in fs::read_dir(home.join("q/main"))
        .into_iter()
        .flatten()
        .flatten()
    {
        if entry.file_name().as_bytes().starts_with(b"undo-")
            && let Some(owner) = owner(home, &journal::display(&entry.path()))
        {
            keep.insert(owner);
        }
    }
    for entry in fs::read_dir(home.join("holds"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let folder = entry.path();
        if let Some(owner) = numbered(&entry.file_name())
            && (folder.join("restore").exists() || folder.join("release/recovery").exists())
        {
            keep.insert(owner);
        }
    }
    keep
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_forms_of_a_log_line_name_their_commands() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/saqta-tests")
            .join(format!("dependencies-{}-{}", sys::pid(), journal::now()));
        let (home, backup) = (dir.join("home"), dir.join("home/q/main/undo-2-1"));
        fs::create_dir_all(&backup).unwrap();
        let handle = |id: u64| journal::display(&home.join(format!("q/main/undo-{id}-1/inode-3")));
        fs::write(
            backup.join("state.log"),
            format!(
                "+{{\"origins\":{{\"put\":{{\"{}\":[]}}}}}}\n{{\"data_handles\":{{\"{}\":0}}}}\n+{{\"cut",
                handle(7),
                handle(8)
            ),
        )
        .unwrap();
        assert_eq!(
            named_commands(&home, &backup).unwrap(),
            BTreeSet::from([7, 8])
        );
        fs::write(backup.join("state.log"), "-{}\n").unwrap();
        assert!(named_commands(&home, &backup).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn store_paths_name_their_commands() {
        let home = Path::new("/private/saqta");
        for (path, owner) in [
            ("q/main/12/version", Some(12)),
            ("q/main/undo-7-1234/inode-3", Some(7)),
            ("q/main/undo-7-1234", Some(7)),
            ("holds/5/restore/1", Some(5)),
            ("holds/.collect-5/plan", None),
            ("cmd/4/meta", None),
            ("q/other/4", None),
        ] {
            let text = journal::display(&home.join(path));
            assert_eq!(super::owner(home, &text), owner, "{path}");
        }
        assert_eq!(super::owner(home, "/elsewhere/q/main/3/x"), None);
    }
}
