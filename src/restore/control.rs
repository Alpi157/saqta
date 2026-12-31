//! The files in which git names objects: refs, reflogs, `packed-refs`, `HEAD`
//! and the index, of a repository, its worktrees and its submodules.
use super::*;

/// What a file at such a name would be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Place {
    /// The folder with the objects.
    pub(super) repository: PathBuf,
    /// The folder with this `HEAD` and index.
    pub(super) folder: PathBuf,
    kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Ref,
    Log,
    Packed,
    Index,
}

fn kind(below: &Path) -> Option<Kind> {
    let mut parts = below.iter().map(OsStr::as_bytes);
    let first = parts.next()?;
    let more = parts.next().is_some();
    if below.as_os_str().as_bytes().ends_with(b".lock") {
        return None;
    }
    match (first, more) {
        (b"HEAD", false) => Some(Kind::Ref),
        (b"index", false) => Some(Kind::Index),
        (b"packed-refs", false) => Some(Kind::Packed),
        (b"refs", true) => Some(Kind::Ref),
        (b"logs", true) => Some(Kind::Log),
        _ => None,
    }
}

/// What the file at `path` can be. The name of a submodule can have several
/// parts, so there can be more than one answer. Only one of them is in a
/// folder that is a repository.
pub(super) fn places(path: &Path) -> Vec<Place> {
    let mut found = Vec::new();
    let mut open: Vec<&Path> = (path.ancestors().skip(1))
        .filter(|above| above.file_name() == Some(OsStr::new(".git")))
        .collect();
    while let Some(repository) = open.pop() {
        let Ok(below) = path.strip_prefix(repository) else {
            continue;
        };
        found.extend(kind(below).map(|kind| Place {
            repository: repository.to_owned(),
            folder: repository.to_owned(),
            kind,
        }));
        let mut parts = below.iter();
        match parts.next().map(OsStr::as_bytes) {
            Some(b"worktrees") => {
                let Some(name) = parts.next() else {
                    continue;
                };
                found.extend(kind(parts.as_path()).map(|kind| Place {
                    repository: repository.to_owned(),
                    folder: repository.join("worktrees").join(name),
                    kind,
                }));
            }
            Some(b"modules") => {
                let modules = repository.join("modules");
                let inside = (path.ancestors().skip(1))
                    .take_while(|above| *above != modules && above.starts_with(&modules));
                // The one with the shortest name first.
                open.extend(inside);
            }
            _ => {}
        }
    }
    found
}

/// What such a file says.
pub(super) enum Content {
    /// The object of a ref.
    Object(String),
    /// The ref that this one stands for.
    Branch(PathBuf),
    Log(Vec<u8>),
    Packed(Vec<u8>),
    Index(BTreeSet<String>),
    /// Nothing that names an object.
    Other,
}

fn is_name(word: &[u8]) -> bool {
    matches!(word.len(), 40 | 64)
        && word.iter().all(u8::is_ascii_hexdigit)
        && word.iter().any(|&b| b != b'0')
}

fn name(word: &[u8]) -> Option<String> {
    is_name(word).then(|| String::from_utf8_lossy(word).to_ascii_lowercase())
}

fn lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes.split(|&b| b == b'\n')
}

impl Place {
    pub(super) fn content(&self, bytes: Vec<u8>) -> Content {
        match self.kind {
            Kind::Log => Content::Log(bytes),
            Kind::Packed => Content::Packed(bytes),
            Kind::Index => Content::Index(index_names(&bytes)),
            Kind::Ref => {
                let line = lines(&bytes).next().unwrap_or_default().trim_ascii();
                match (line.strip_prefix(b"ref:"), name(line)) {
                    (Some(branch), _) => {
                        Content::Branch(OsStr::from_bytes(branch.trim_ascii()).into())
                    }
                    (None, Some(name)) => Content::Object(name),
                    (None, None) => Content::Other,
                }
            }
        }
    }
}

impl Content {
    /// The objects that it names.
    pub(super) fn names(&self) -> BTreeSet<String> {
        match self {
            Self::Object(name) => BTreeSet::from([name.clone()]),
            // `<old> <new> <who> <when>`
            Self::Log(bytes) => lines(bytes)
                .flat_map(|line| line.split(|&b| b == b' ').take(2))
                .filter_map(name)
                .collect(),
            // `<object> <ref>`, and `^<object>` for what a tag stands for.
            Self::Packed(bytes) => lines(bytes)
                .filter_map(|line| line.split(|&b| b == b' ').next())
                .filter_map(|word| name(word.strip_prefix(b"^").unwrap_or(word)))
                .collect(),
            Self::Index(names) => names.clone(),
            Self::Branch(_) | Self::Other => BTreeSet::new(),
        }
    }

    /// Whether these are the packed refs, and `branch` is one of them.
    pub(super) fn has_ref(&self, branch: &Path) -> bool {
        let Self::Packed(bytes) = self else {
            return false;
        };
        lines(bytes).any(|line| {
            let mut words = line.splitn(2, |&b| b == b' ');
            words.next().is_some_and(is_name) && words.next() == Some(branch.as_os_str().as_bytes())
        })
    }
}

/// Reads the fields of a binary file, one after the other.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, length: usize) -> Option<&'a [u8]> {
        let (field, rest) = self.0.split_at_checked(length)?;
        self.0 = rest;
        Some(field)
    }
    fn number(&mut self, length: usize) -> Option<u32> {
        let bytes = self.take(length)?.iter();
        Some(bytes.fold(0, |number, &b| number << 8 | u32::from(b)))
    }
    /// Up to `end`, which is taken too.
    fn until(&mut self, end: u8) -> Option<&'a [u8]> {
        let length = self.0.iter().position(|&b| b == end)?;
        let field = self.take(length)?;
        self.take(1)?;
        Some(field)
    }
    fn object(&mut self, hash: usize, names: &mut BTreeSet<String>) -> Option<()> {
        let bytes = self.take(hash)?;
        if bytes.iter().any(|&b| b != 0) {
            names.insert(hex(bytes));
        }
        Some(())
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The objects that an index names. None of them when it can't be read: git
/// may know a newer form of it.
fn index_names(bytes: &[u8]) -> BTreeSet<String> {
    // Nothing in the file says how long the names of objects are, but only
    // one length fits all of it.
    [20, 32]
        .into_iter()
        .find_map(|hash| read_index(bytes, hash))
        .unwrap_or_default()
}

fn read_index(bytes: &[u8], hash: usize) -> Option<BTreeSet<String>> {
    // The last field is the hash of all the others.
    let (bytes, _) = bytes.split_at_checked(bytes.len().checked_sub(hash)?)?;
    let mut fields = Fields(bytes);
    let mut names = BTreeSet::new();
    if fields.take(4)? != b"DIRC" {
        return None;
    }
    let version = fields.number(4)?;
    if !(2..=4).contains(&version) {
        return None;
    }
    for _ in 0..fields.number(4)? {
        read_entry(&mut fields, version, hash, &mut names)?;
    }
    while !fields.0.is_empty() {
        let extension = fields.take(4)?;
        let length = fields.number(4)? as usize;
        let mut fields = Fields(fields.take(length)?);
        match extension {
            b"TREE" => read_trees(&mut fields, hash, &mut names)?,
            b"REUC" => read_resolved(&mut fields, hash, &mut names)?,
            _ => {}
        }
    }
    Some(names)
}

fn read_entry(
    fields: &mut Fields<'_>,
    version: u32,
    hash: usize,
    names: &mut BTreeSet<String>,
) -> Option<()> {
    const EXTENDED: u32 = 0x4000;
    let start = fields.0.len();
    // Times, device and inode come before the mode; owner and size after it.
    fields.take(24)?;
    let mode = fields.number(4)?;
    fields.take(12)?;
    let mut object = BTreeSet::new();
    fields.object(hash, &mut object)?;
    if fields.number(2)? & EXTENDED != 0 {
        fields.take(2)?;
    }
    if version == 4 {
        // How much of the name before stays, as a number of variable length.
        while fields.number(1)? & 0x80 != 0 {}
        fields.until(0)?;
    } else {
        fields.until(0)?;
        // Up to 7 more zeros fill it up.
        let fill = (8 - (start - fields.0.len()) % 8) % 8;
        if fields.take(fill)?.iter().any(|&b| b != 0) {
            return None;
        }
    }
    match mode & 0o170000 {
        // The commit of a submodule is in another repository.
        0o160000 => {}
        0o100000 | 0o120000 | 0o040000 => names.extend(object),
        _ => return None,
    }
    Some(())
}

/// The trees that git has already written for the folders of an index.
fn read_trees(fields: &mut Fields<'_>, hash: usize, names: &mut BTreeSet<String>) -> Option<()> {
    while !fields.0.is_empty() {
        fields.until(0)?;
        let entries = fields.until(b' ')?;
        fields.until(b'\n')?;
        // A folder that changed since has no tree.
        if !entries.starts_with(b"-") {
            fields.object(hash, names)?;
        }
    }
    Some(())
}

/// The versions of the files whose conflicts were resolved.
fn read_resolved(fields: &mut Fields<'_>, hash: usize, names: &mut BTreeSet<String>) -> Option<()> {
    while !fields.0.is_empty() {
        fields.until(0)?;
        let modes = [fields.until(0)?, fields.until(0)?, fields.until(0)?];
        for _ in modes.iter().filter(|mode| **mode != b"0") {
            fields.object(hash, names)?;
        }
    }
    Some(())
}

/// Whether the index of a pack has the object `name`.
pub(super) fn in_pack(index: &[u8], name: &str) -> bool {
    let find = || -> Option<bool> {
        let hash = name.len() / 2;
        let wanted: Vec<u8> = (0..hash)
            .map(|at| u8::from_str_radix(name.get(2 * at..2 * at + 2)?, 16).ok())
            .collect::<Option<_>>()?;
        let mut fields = Fields(index);
        // The first version has no such start. Git has not written it since
        // 2007.
        if fields.take(8)? != [0xff, b't', b'O', b'c', 0, 0, 0, 2] {
            return None;
        }
        // How many objects start with a byte up to this one.
        let counts = Fields(fields.take(256 * 4)?);
        let until = |byte: usize| Some(Fields(counts.0.get(4 * byte..)?).number(4)? as usize);
        let first = usize::from(wanted[0]);
        let start = if first == 0 { 0 } else { until(first - 1)? };
        let names = fields.take(until(255)?.checked_mul(hash)?)?;
        let same = names.get(start * hash..until(first)? * hash)?;
        Some(same.chunks_exact(hash).any(|found| found == wanted))
    };
    find().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(path: &str) -> Vec<(String, String, Kind)> {
        let short = |path: PathBuf| path.to_string_lossy().into_owned();
        places(Path::new(path))
            .into_iter()
            .map(|place| (short(place.repository), short(place.folder), place.kind))
            .collect()
    }

    #[test]
    fn places_of_a_repository_its_worktrees_and_submodules() {
        let one = |path: &str, repository: &str, folder: &str, kind| {
            assert_eq!(
                found(path),
                [(repository.to_owned(), folder.to_owned(), kind)],
                "{path}"
            );
        };
        for (name, kind) in [
            ("HEAD", Kind::Ref),
            ("refs/stash", Kind::Ref),
            ("refs/heads/a/HEAD", Kind::Ref),
            ("logs/HEAD", Kind::Log),
            ("logs/refs/heads/index", Kind::Log),
            ("packed-refs", Kind::Packed),
            ("index", Kind::Index),
        ] {
            one(&format!("/p/.git/{name}"), "/p/.git", "/p/.git", kind);
            let worktree = "/p/.git/worktrees/w";
            one(&format!("{worktree}/{name}"), "/p/.git", worktree, kind);
            let module = "/p/.git/modules/m";
            let places = found(&format!("{module}/{name}"));
            assert!(
                places.contains(&(module.into(), module.into(), kind)),
                "{places:?}"
            );
        }
        let deep = found("/p/.git/modules/a/b/worktrees/w/HEAD");
        let of = ("/p/.git/modules/a/b", "/p/.git/modules/a/b/worktrees/w");
        assert!(
            deep.contains(&(of.0.into(), of.1.into(), Kind::Ref)),
            "{deep:?}"
        );
        for path in [
            "/p/.git/index.lock",
            "/p/.git/refs/heads/x.lock",
            "/p/.git/refs",
            "/p/.git/ORIG_HEAD",
            "/p/.git/objects/info/HEAD",
            "/p/HEAD",
            "/p/git/refs/heads/x",
        ] {
            assert_eq!(found(path), [], "{path}");
        }
    }

    #[test]
    fn names_in_text() {
        let [a, b] = ["a", "b"].map(|digit| digit.repeat(40));
        let zero = "0".repeat(40);
        let log = format!("{zero} {a} n <n> 1 +0000\tx {b}\n{a} {b} n <n> 1 +0000\ty\n");
        let both = BTreeSet::from([a.clone(), b.clone()]);
        assert_eq!(Content::Log(log.into_bytes()).names(), both);
        let packed = format!("# pack-refs with: peeled\n{a} refs/tags/t\n^{b}\n");
        let packed = Content::Packed(packed.into_bytes());
        assert_eq!(packed.names(), both);
        assert!(packed.has_ref(Path::new("refs/tags/t")));
        assert!(!packed.has_ref(Path::new("refs/tags")));
    }

    #[test]
    fn an_index_that_can_not_be_read_names_nothing() {
        for bytes in [&b""[..], b"DIRC", &[0; 200], b"DIRC\0\0\0\x05\0\0\0\0"] {
            assert_eq!(index_names(bytes), BTreeSet::new());
        }
    }
}
