//! A command removes a folder and makes it again (decision 0069).
//!
//! The hold leaves the folder that stands there where it is, puts its files
//! into it and gives it its old permissions. What the command wrote into the
//! folder stays, and so does what another program wrote. Undo, release and
//! dismiss follow the same rule, so every test of a hold here goes on with
//! one of them.
//!
//! Where a hold still has to reverse more than its files, the message and
//! `saqta show` say so.
mod common;
use common::*;
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Output,
};

fn err(o: &Output) -> &str {
    std::str::from_utf8(&o.stderr).unwrap()
}
fn home(s: &Sandbox) -> PathBuf {
    PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")])
}
fn git(s: &Sandbox, p: &Path, args: &[&str]) {
    let mut c = s.command("git");
    c.current_dir(p).arg("--no-optional-locks").args(args);
    assert_success(&run(c));
}
fn mode(p: &Path) -> u32 {
    fs::metadata(p).unwrap().permissions().mode() & 0o7777
}
fn chmod(p: &Path, mode: u32) {
    fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
}
fn root_user(p: &Path) -> bool {
    let root = fs::metadata(p).unwrap().uid() == 0;
    if root {
        note("SKIP: running as root, which ignores folder permissions");
    }
    root
}

/// A git project with Saqta's rules on.
fn fixture(name: &str) -> (Sandbox, PathBuf) {
    let (mut s, p) = capture_fixture(name);
    s.env.remove(OsStr::new("SAQTA_RULES"));
    git(&s, &p, &["init", "-q"]);
    git(&s, &p, &["config", "user.name", "Saqta"]);
    git(&s, &p, &["config", "user.email", "saqta@example.invalid"]);
    fs::write(p.join("README"), "committed\n").unwrap();
    git(&s, &p, &["add", "."]);
    git(&s, &p, &["commit", "-qm", "initial"]);
    let config = PathBuf::from(&s.env[OsStr::new("HOME")]).join(".config/saqta");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        "release_without_terminal = true\n",
    )
    .unwrap();
    (s, p)
}

/// `folder` with mode 750 and the person's files n1.md to nN.md in it.
fn notes(p: &Path, folder: &str, count: usize) {
    let folder = p.join(folder);
    fs::create_dir_all(&folder).unwrap();
    for i in 1..=count {
        fs::write(folder.join(format!("n{i}.md")), format!("person {i}\n")).unwrap();
    }
    chmod(&folder, 0o750);
}

/// The permissions and the content of everything in the project but .git.
type Listing = BTreeMap<PathBuf, (u32, Vec<u8>)>;
fn listing(p: &Path) -> Listing {
    fn walk(root: &Path, folder: &Path, out: &mut Listing) {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(root).unwrap().to_path_buf();
            if name == Path::new(".git") {
                continue;
            }
            let m = fs::symlink_metadata(&path).unwrap();
            let content = if m.is_file() {
                fs::read(&path).unwrap()
            } else {
                Vec::new()
            };
            out.insert(name, (m.permissions().mode(), content));
            if m.is_dir() {
                walk(root, &path, out);
            }
        }
    }
    let mut out = Listing::new();
    walk(p, p, &mut out);
    out
}

fn agent(s: &Sandbox, p: &Path, code: &str, env: &[(&str, &OsStr)]) -> Output {
    let mut c = s.exec(&["-c", code]);
    c.current_dir(p);
    for (key, value) in env {
        c.env(key, value);
    }
    run(c)
}
fn saqta(s: &Sandbox, args: &[&str]) -> Output {
    run(s.saqta(args))
}
fn saqta_stopped(s: &Sandbox, args: &[&str], stop: (&str, usize)) -> Output {
    let mut c = s.saqta(args);
    c.env(stop.0, stop.1.to_string());
    run(c)
}
fn held(o: &Output) {
    assert_eq!(o.status.code(), Some(77), "{}", err(o));
    assert!(err(o).contains(" Restored "), "{}", err(o));
    assert!(err(o).lines().count() <= 5, "{}", err(o));
}
fn is(p: &Path, name: &str, content: &str) {
    assert_eq!(
        fs::read_to_string(p.join(name)).unwrap_or_else(|e| format!("{name}: {e}")),
        content,
        "{name}"
    );
}
/// The person's files with these numbers are in `folder`.
fn notes_back(p: &Path, folder: &str, which: std::ops::RangeInclusive<usize>) {
    for i in which {
        is(p, &format!("{folder}/n{i}.md"), &format!("person {i}\n"));
    }
}
/// Plain undo of command 1 gives the exact tree from before it: contents,
/// times and every permission.
fn undo_is_exact(s: &Sandbox, p: &Path, before: &BTreeMap<Vec<u8>, u64>) {
    assert_success(&undo(s, 1));
    assert_tree(before, p);
}
/// A file with `content` is in the folder of an undo or a hold's restore.
fn recovered(s: &Sandbox, content: &str) -> bool {
    fn holds(folder: &Path, content: &[u8]) -> bool {
        fs::read_dir(folder).into_iter().flatten().any(|entry| {
            let path = entry.unwrap().path();
            let m = fs::symlink_metadata(&path).unwrap();
            m.is_dir() && holds(&path, content)
                || m.is_file() && fs::read(&path).unwrap() == content
        })
    }
    fs::read_dir(home(s).join("q/main")).unwrap().any(|entry| {
        let entry = entry.unwrap();
        entry.file_name().to_string_lossy().starts_with("undo-")
            && holds(&entry.path(), content.as_bytes())
    })
}

// ---------------------------------------------- What the command wrote stays

const REWRITE: &str =
    "rm -rf data && mkdir data && echo agent > data/n1.md && echo r > data/readme";

/// After a hold of `REWRITE`, or of a command with the same result.
fn rewritten(p: &Path, folder: &str) {
    notes_back(p, folder, 2..=5);
    is(p, &format!("{folder}/n1.md"), "agent\n");
    is(p, &format!("{folder}/readme"), "r\n");
    assert_eq!(mode(&p.join(folder)), 0o750);
}

#[test]
fn files_that_the_command_wrote_into_the_new_folder_stay() {
    let (s, p) = fixture("folders-rewrite");
    notes(&p, "data", 5);
    let before = tree_hash(&p);
    held(&agent(&s, &p, REWRITE, &[]));
    rewritten(&p, "data");
    undo_is_exact(&s, &p, &before);
}

#[test]
fn tracked_files_with_edits_go_back_beside_what_the_command_wrote() {
    let (s, p) = fixture("folders-tracked");
    notes(&p, "data", 5);
    git(&s, &p, &["add", "."]);
    git(&s, &p, &["commit", "-qm", "data"]);
    for i in 1..=5 {
        fs::write(p.join(format!("data/n{i}.md")), format!("edit {i}\n")).unwrap();
    }
    let before = tree_hash(&p);
    held(&agent(&s, &p, REWRITE, &[]));
    for i in 2..=5 {
        is(&p, &format!("data/n{i}.md"), &format!("edit {i}\n"));
    }
    is(&p, "data/n1.md", "agent\n");
    is(&p, "data/readme", "r\n");
    assert_eq!(mode(&p.join("data")), 0o750);
    undo_is_exact(&s, &p, &before);
}

#[test]
fn a_template_copied_over_a_removed_folder_stays() {
    let (s, p) = fixture("folders-template");
    notes(&p, "src", 5);
    fs::create_dir(p.join("template")).unwrap();
    fs::write(p.join("template/n1.md"), "agent\n").unwrap();
    fs::write(p.join("template/readme"), "r\n").unwrap();
    let before = tree_hash(&p);
    held(&agent(&s, &p, "rm -rf src && cp -r template src", &[]));
    rewritten(&p, "src");
    undo_is_exact(&s, &p, &before);
}

#[test]
fn a_folder_that_python_made_again_stays() {
    let (s, p) = fixture("folders-python");
    if !python(&s) {
        note("SKIP: python3 unavailable");
        return;
    }
    notes(&p, "data", 5);
    let before = tree_hash(&p);
    let code = r#"python3 -c '
import os, shutil
shutil.rmtree("data")
os.makedirs("data")
open("data/n1.md", "w").write("agent\n")
open("data/readme", "w").write("r\n")'"#;
    held(&agent(&s, &p, code, &[]));
    rewritten(&p, "data");
    undo_is_exact(&s, &p, &before);
}

/// R1 stops the command in the third folder.
#[test]
fn a_stopped_command_keeps_its_new_files_in_the_folders_it_made_again() {
    let (s, p) = fixture("folders-r1");
    for folder in ["a", "b", "c"] {
        notes(&p, folder, 100);
    }
    let before = tree_hash(&p);
    let o = agent(
        &s,
        &p,
        "for d in a b c; do rm -rf $d; mkdir $d; echo new > $d/new; done",
        &[],
    );
    held(&o);
    assert!(err(&o).contains("Stopped this command"), "{}", err(&o));
    for folder in ["a", "b"] {
        notes_back(&p, folder, 1..=100);
        is(&p, &format!("{folder}/new"), "new\n");
        assert_eq!(mode(&p.join(folder)), 0o750);
    }
    notes_back(&p, "c", 1..=100);
    undo_is_exact(&s, &p, &before);
}

#[test]
fn a_folder_removed_and_made_again_twice_stays() {
    let (s, p) = fixture("folders-twice");
    notes(&p, "data", 5);
    let before = tree_hash(&p);
    // The folder in between had other permissions: the first ones count.
    let code = "rm -rf data && mkdir -m 700 data && echo between > data/n1.md && rm -rf data \
                && mkdir data && echo agent > data/n1.md && echo r > data/readme";
    held(&agent(&s, &p, code, &[]));
    rewritten(&p, "data");
    undo_is_exact(&s, &p, &before);
}

/// The hold makes the inner folder again, and leaves the outer one.
#[test]
fn only_the_upper_one_of_two_folders_is_made_again() {
    let (s, p) = fixture("folders-upper");
    notes(&p, "data", 2);
    notes(&p, "data/deep", 3);
    chmod(&p.join("data/deep"), 0o700);
    let before = tree_hash(&p);
    held(&agent(
        &s,
        &p,
        "rm -rf data && mkdir data && echo r > data/readme",
        &[],
    ));
    notes_back(&p, "data", 1..=2);
    notes_back(&p, "data/deep", 1..=3);
    is(&p, "data/readme", "r\n");
    assert_eq!(mode(&p.join("data")), 0o750);
    assert_eq!(mode(&p.join("data/deep")), 0o700);
    undo_is_exact(&s, &p, &before);
}

#[test]
fn two_folders_one_in_the_other_are_both_made_again() {
    let (s, p) = fixture("folders-both");
    notes(&p, "data", 2);
    notes(&p, "data/deep", 3);
    chmod(&p.join("data/deep"), 0o700);
    let before = tree_hash(&p);
    let code =
        "rm -rf data && mkdir -p data/deep && echo r > data/readme && echo d > data/deep/readme";
    held(&agent(&s, &p, code, &[]));
    notes_back(&p, "data", 1..=2);
    notes_back(&p, "data/deep", 1..=3);
    is(&p, "data/readme", "r\n");
    is(&p, "data/deep/readme", "d\n");
    assert_eq!(mode(&p.join("data")), 0o750);
    assert_eq!(mode(&p.join("data/deep")), 0o700);
    undo_is_exact(&s, &p, &before);
}

/// The command wrote its own .env where a precious one was. The person's
/// stands at the name, and the agent's is in the hold.
#[test]
fn a_precious_file_rewritten_in_a_new_folder_goes_back_to_its_name() {
    let (s, p) = fixture("folders-precious");
    notes(&p, "data", 1);
    fs::write(p.join("data/.env"), "person\n").unwrap();
    let before = tree_hash(&p);
    let code = "rm -rf data && mkdir data && echo agent > data/.env && echo r > data/readme";
    held(&agent(&s, &p, code, &[]));
    is(&p, "data/.env", "person\n");
    is(&p, "data/readme", "r\n");
    // No rule names one deleted note.
    assert!(!p.join("data/n1.md").exists());
    assert_success(&saqta(&s, &["release", "1"]));
    is(&p, "data/.env", "agent\n");
    is(&p, "data/readme", "r\n");
    assert_eq!(mode(&p.join("data")), 0o750);
    assert_success(&undo(&s, 2));
    is(&p, "data/.env", "person\n");
    undo_is_exact(&s, &p, &before);
}

// ------------------------------------------------------ Release and dismiss

#[test]
fn release_takes_back_only_what_the_hold_put_into_the_folder() {
    let (s, p) = fixture("folders-release");
    notes(&p, "data", 5);
    let before = tree_hash(&p);
    held(&agent(&s, &p, REWRITE, &[]));
    let hold = listing(&p);
    let folder = fs::metadata(p.join("data")).unwrap().ino();
    // Another program adds a file after the hold.
    fs::write(p.join("data/server.log"), "line\n").unwrap();
    assert_success(&saqta(&s, &["release", "1"]));
    let names: Vec<PathBuf> = listing(&p).into_keys().collect();
    assert_eq!(
        names,
        [
            "README",
            "data",
            "data/n1.md",
            "data/readme",
            "data/server.log"
        ]
        .map(PathBuf::from)
    );
    is(&p, "data/n1.md", "agent\n");
    let released = fs::metadata(p.join("data")).unwrap();
    assert_eq!(released.ino(), folder, "the folder itself stays");
    assert_eq!(released.permissions().mode() & 0o7777, 0o750);
    fs::remove_file(p.join("data/server.log")).unwrap();
    assert_success(&undo(&s, 2));
    assert_eq!(listing(&p), hold);
    undo_is_exact(&s, &p, &before);
}

#[test]
fn undo_after_a_dismissed_hold_is_exact() {
    let (s, p) = fixture("folders-dismiss");
    notes(&p, "data", 5);
    let before = tree_hash(&p);
    held(&agent(&s, &p, REWRITE, &[]));
    let hold = tree_hash(&p);
    assert_success(&saqta(&s, &["dismiss", "1"]));
    assert_tree(&hold, &p);
    undo_is_exact(&s, &p, &before);
}

/// Plain undo refuses over a file that changed after the hold, and names
/// only that one. A file that another program added is no reason to refuse,
/// and undo leaves it where it is.
#[test]
fn undo_after_a_hold_refuses_only_over_what_changed_since() {
    let (s, p) = fixture("folders-changed-since");
    notes(&p, "data", 5);
    let before = tree_hash(&p);
    held(&agent(&s, &p, REWRITE, &[]));
    fs::write(p.join("data/server.log"), "line\n").unwrap();
    fs::write(p.join("data/readme"), "my own words\n").unwrap();
    let o = undo(&s, 1);
    assert_eq!(o.status.code(), Some(125), "{}", err(&o));
    let named: Vec<&str> = err(&o).lines().filter(|l| l.starts_with('/')).collect();
    assert_eq!(named, [p.join("data/readme").to_str().unwrap()]);
    notes_back(&p, "data", 2..=5);
    assert_success(&saqta(&s, &["undo", "1", "--force"]));
    is(&p, "data/server.log", "line\n");
    assert!(recovered(&s, "my own words\n"));
    fs::remove_file(p.join("data/server.log")).unwrap();
    assert_tree(&before, &p);
}

// ---------------------------------------------------------- Another program

/// Another program saves a new name into the folder before the restore.
/// That is no change to any path of the command.
#[cfg(debug_assertions)]
#[test]
fn a_new_file_of_another_program_costs_nothing_and_stays() {
    for (i, code) in [
        "rm -rf data && mkdir data",
        "rm -rf data && mkdir data && echo r > data/readme",
    ]
    .into_iter()
    .enumerate()
    {
        let (s, p) = fixture(&format!("folders-outside-new-{i}"));
        notes(&p, "data", 5);
        let before = tree_hash(&p);
        let mut change = std::ffi::OsString::from("save:");
        change.push(p.join("data/server.log"));
        held(&agent(
            &s,
            &p,
            code,
            &[("SAQTA_TEST_OUTSIDE_CHANGE", &change)],
        ));
        notes_back(&p, "data", 1..=5);
        is(&p, "data/server.log", "newer\n");
        assert_eq!(mode(&p.join("data")), 0o750);
        assert_success(&undo(&s, 1));
        is(&p, "data/server.log", "newer\n");
        fs::remove_file(p.join("data/server.log")).unwrap();
        assert_tree(&before, &p);
    }
}

/// Another program saves over a name that the command deleted. Only that
/// file is left out.
#[cfg(debug_assertions)]
#[test]
fn a_file_that_another_program_saved_is_the_only_one_left_out() {
    let (s, p) = fixture("folders-outside-over");
    notes(&p, "data", 5);
    let before = tree_hash(&p);
    let mut change = std::ffi::OsString::from("save:");
    change.push(p.join("data/n1.md"));
    let o = agent(
        &s,
        &p,
        "rm -rf data && mkdir data && echo r > data/readme",
        &[("SAQTA_TEST_OUTSIDE_CHANGE", &change)],
    );
    held(&o);
    assert!(
        err(&o).contains(" Not put back: data/n1.md: changed after the command."),
        "{}",
        err(&o)
    );
    notes_back(&p, "data", 2..=5);
    is(&p, "data/n1.md", "newer\n");
    is(&p, "data/readme", "r\n");
    let o = undo(&s, 1);
    assert_eq!(o.status.code(), Some(125), "{}", err(&o));
    let named: Vec<&str> = err(&o).lines().filter(|l| l.starts_with('/')).collect();
    assert_eq!(named, [p.join("data/n1.md").to_str().unwrap()]);
    is(&p, "data/n1.md", "newer\n");
    assert_success(&saqta(&s, &["undo", "1", "--force"]));
    assert_tree(&before, &p);
    assert!(recovered(&s, "newer\n"));
}

// -------------------------------------------------------------- Permissions

#[test]
fn a_private_folder_is_private_again_when_the_command_made_it_anew() {
    let (s, p) = fixture("folders-private");
    notes(&p, "data", 5);
    chmod(&p.join("data"), 0o700);
    let before = tree_hash(&p);
    held(&agent(
        &s,
        &p,
        "rm -rf data && mkdir -m 777 data && echo r > data/readme",
        &[],
    ));
    assert_eq!(mode(&p.join("data")), 0o700);
    notes_back(&p, "data", 1..=5);
    undo_is_exact(&s, &p, &before);
}

/// The command only removed the folder. Another program made it again.
#[cfg(debug_assertions)]
#[test]
fn a_private_folder_is_private_again_when_another_program_made_it_anew() {
    let (s, p) = fixture("folders-private-outside");
    notes(&p, "data", 5);
    chmod(&p.join("data"), 0o700);
    let before = tree_hash(&p);
    let mut change = std::ffi::OsString::from("save:");
    change.push(p.join("data/server.log"));
    held(&agent(
        &s,
        &p,
        "rm -rf data",
        &[("SAQTA_TEST_OUTSIDE_CHANGE", &change)],
    ));
    assert_eq!(mode(&p.join("data")), 0o700);
    notes_back(&p, "data", 1..=5);
    assert_success(&undo(&s, 1));
    is(&p, "data/server.log", "newer\n");
    fs::remove_file(p.join("data/server.log")).unwrap();
    assert_tree(&before, &p);
}

#[test]
fn a_new_folder_that_nobody_may_write_into_gets_its_files_back() {
    let (s, p) = fixture("folders-555");
    if root_user(&p) {
        return;
    }
    notes(&p, "data", 5);
    let before = tree_hash(&p);
    held(&agent(&s, &p, "rm -rf data && mkdir -m 555 data", &[]));
    notes_back(&p, "data", 1..=5);
    assert_eq!(mode(&p.join("data")), 0o750);
    undo_is_exact(&s, &p, &before);
}

/// The folder was closed to its own owner when the command removed it.
/// Its bits go on last, after the hold, the release, the undo of the
/// release and the undo of the command.
#[test]
fn an_old_folder_that_nobody_may_write_into_is_closed_again_each_time() {
    let (s, p) = fixture("folders-old-555");
    if root_user(&p) {
        return;
    }
    notes(&p, "data", 5);
    let mut before = listing(&p);
    let code = "rm data/* && chmod 555 data && rmdir data && mkdir data && echo r > data/readme";
    held(&agent(&s, &p, code, &[]));
    let hold = listing(&p);
    assert_eq!(mode(&p.join("data")), 0o555);
    notes_back(&p, "data", 1..=5);
    is(&p, "data/readme", "r\n");
    assert_success(&saqta(&s, &["release", "1"]));
    assert_eq!(mode(&p.join("data")), 0o555);
    assert_eq!(listing(&p).len(), 3, "README, data and data/readme");
    assert_success(&undo(&s, 2));
    assert_eq!(listing(&p), hold);
    assert_success(&undo(&s, 1));
    // Saqta doesn't record chmod. The folder has the permissions that it
    // had when the command removed it.
    before.get_mut(Path::new("data")).unwrap().0 = libc::S_IFDIR | 0o555;
    let after = listing(&p);
    // The sandbox can be deleted again.
    chmod(&p.join("data"), 0o755);
    assert_eq!(after, before);
}

/// The folder belongs to another user, so Saqta may not change its
/// permissions. The files go back, and `saqta show` says what stayed.
#[cfg(debug_assertions)]
#[test]
fn permissions_that_saqta_may_not_change_stop_nothing_and_are_named() {
    let (s, p) = fixture("folders-foreign");
    notes(&p, "data", 5);
    chmod(&p.join("data"), 0o700);
    let folder = p.join("data");
    let o = agent(
        &s,
        &p,
        "rm -rf data && mkdir -m 755 data",
        &[("SAQTA_TEST_FOREIGN_FOLDER", folder.as_os_str())],
    );
    held(&o);
    notes_back(&p, "data", 1..=5);
    assert_eq!(mode(&folder), 0o755);
    let shown = saqta(&s, &["show", "1"]);
    let shown = String::from_utf8_lossy(&shown.stdout).into_owned();
    let line = format!(
        "permissions not put back, because the folder belongs to another user: {} (now 755, before the command 700)",
        folder.display()
    );
    assert!(shown.lines().any(|l| l == line), "{shown}");
    assert_success(&undo(&s, 1));
    notes_back(&p, "data", 1..=5);
}

// ------------------------------------------------------------- Interruption

/// No file of the person is in a folder that is more open to others than
/// the old one was.
#[cfg(debug_assertions)]
fn nothing_is_exposed(p: &Path, folder: &str, old: u32) {
    let path = p.join(folder);
    let Ok(m) = fs::metadata(&path) else { return };
    let exposed = m.permissions().mode() & 0o077 & !old != 0;
    if exposed {
        for entry in fs::read_dir(&path).unwrap() {
            let name = entry.unwrap().path();
            let content = fs::read_to_string(&name).unwrap_or_default();
            assert!(!content.starts_with("person"), "{name:?} is exposed");
        }
    }
}

/// The restores that the next tests stop: a folder that the command left
/// more open, one that nobody may write into, and an old one that nobody
/// could write into. Each with the folder's permissions after the hold.
#[cfg(debug_assertions)]
const STOPPED: [(&str, u32, u32); 3] = [
    (
        "rm -rf data && mkdir -m 777 data && echo agent > data/n1.md && echo r > data/readme",
        0o700,
        0o700,
    ),
    ("rm -rf data && mkdir -m 555 data", 0o750, 0o750),
    (
        "rm data/* && chmod 550 data && rmdir data && mkdir data && echo r > data/readme",
        0o750,
        0o550,
    ),
];

/// Stop the hold's restore at each point that `stop` counts, then resume.
/// Everything ends as without the stop, and undo gives what it gives
/// without one. Returns how many points there were.
#[cfg(debug_assertions)]
fn stop_the_hold_everywhere(label: &str, stop: &str) -> usize {
    let mut points = 0;
    for (case, (code, old, last)) in STOPPED.into_iter().enumerate() {
        let start = |name: &str| {
            let (s, p) = fixture(name);
            notes(&p, "data", 5);
            chmod(&p.join("data"), old);
            (s, p)
        };
        let (s, p) = start(&format!("folders-{label}-{case}"));
        if root_user(&p) {
            return usize::MAX;
        }
        held(&agent(&s, &p, code, &[]));
        let hold = listing(&p);
        assert_eq!(mode(&p.join("data")), last);
        assert_success(&undo(&s, 1));
        let undone = listing(&p);
        chmod(&p.join("data"), 0o755);
        for k in 1.. {
            let (s, p) = start(&format!("folders-{label}-{case}-{k}"));
            let o = agent(&s, &p, code, &[(stop, OsStr::new(&k.to_string()))]);
            if o.status.code() == Some(77) && err(&o).contains(" Restored ") {
                assert_eq!(listing(&p), hold);
                chmod(&p.join("data"), 0o755);
                break;
            }
            points += 1;
            nothing_is_exposed(&p, "data", old);
            assert_success(&saqta(&s, &["undo", "1", "--resume"]));
            assert_eq!(listing(&p), hold, "case {case}, stopped at {k}");
            assert_success(&undo(&s, 1));
            assert_eq!(listing(&p), undone, "case {case}, stopped at {k}, undone");
            chmod(&p.join("data"), 0o755);
        }
    }
    points
}

#[cfg(debug_assertions)]
#[test]
fn a_restore_into_a_new_folder_that_fails_at_any_step_resumes() {
    let points = stop_the_hold_everywhere("fail", "SAQTA_TEST_FAIL_RESTORE_AFTER");
    // Four, five and five files, and a stop after all but the last of each.
    assert!(points >= 11, "{points} steps");
}

#[cfg(debug_assertions)]
#[test]
fn a_restore_into_a_new_folder_that_is_killed_after_any_step_resumes() {
    let points = stop_the_hold_everywhere("kill", "SAQTA_TEST_ABORT_AFTER");
    assert!(points >= 14, "{points} steps");
}

/// Killed right after each change of a folder's permissions: the first
/// comes before any file, the last after all of them.
#[cfg(debug_assertions)]
#[test]
fn a_restore_that_is_killed_while_it_sets_permissions_resumes() {
    let points = stop_the_hold_everywhere("modes", "SAQTA_TEST_ABORT_FOLDERS");
    assert!(points >= 4, "{points} changes of permissions");
}

/// A restore that fails before it puts anything back leaves no hold, and
/// the folder as the command left it.
#[cfg(debug_assertions)]
#[test]
fn a_restore_that_cannot_start_leaves_the_folders_permissions_alone() {
    let (s, p) = fixture("folders-no-start");
    notes(&p, "data", 5);
    chmod(&p.join("data"), 0o700);
    let before = tree_hash(&p);
    let code = "rm -rf data && mkdir -m 755 data";
    let o = agent(
        &s,
        &p,
        code,
        &[("SAQTA_TEST_FAIL_RESTORE_AFTER", OsStr::new("0"))],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(err(&o).contains("Nothing was restored."), "{}", err(&o));
    assert_eq!(mode(&p.join("data")), 0o755);
    undo_is_exact(&s, &p, &before);
}

/// The same for the undo of the command, a release and the undo of the
/// release, in a folder that is closed to its owner.
#[cfg(debug_assertions)]
#[test]
fn undo_and_release_in_a_closed_folder_resume_after_any_stop() {
    let code = "rm data/* && chmod 550 data && rmdir data && mkdir data && echo r > data/readme";
    let start = |name: &str| {
        let (s, p) = fixture(name);
        notes(&p, "data", 5);
        held(&agent(&s, &p, code, &[]));
        (s, p)
    };
    let (s, p) = start("folders-closed");
    if root_user(&p) {
        return;
    }
    let hold = listing(&p);
    assert_success(&saqta(&s, &["release", "1"]));
    let released = listing(&p);
    assert_success(&undo(&s, 2));
    assert_eq!(listing(&p), hold);
    assert_success(&undo(&s, 1));
    let undone = listing(&p);
    chmod(&p.join("data"), 0o755);
    let mut points = 0;
    for stop in [
        "SAQTA_TEST_FAIL_RESTORE_AFTER",
        "SAQTA_TEST_ABORT_AFTER",
        "SAQTA_TEST_ABORT_FOLDERS",
    ] {
        for k in 1.. {
            let (s, p) = start(&format!("folders-closed-{stop}-{k}"));
            let mut stopped = 0;
            // A release resumes when it is run again.
            stopped += usize::from(
                !saqta_stopped(&s, &["release", "1"], (stop, k))
                    .status
                    .success(),
            );
            if stopped == 1 {
                assert_success(&saqta(&s, &["release", "1"]));
            }
            assert_eq!(listing(&p), released, "{stop} {k}");
            for (id, after) in [("2", &hold), ("1", &undone)] {
                if !saqta_stopped(&s, &["undo", id], (stop, k)).status.success() {
                    stopped += 1;
                    assert_success(&saqta(&s, &["undo", id, "--resume"]));
                }
                assert_eq!(&listing(&p), after, "{stop} {k}, undo {id}");
            }
            chmod(&p.join("data"), 0o755);
            points += stopped;
            if stopped == 0 {
                break;
            }
        }
    }
    assert!(points >= 15, "{points} stops");
}

// -------------------------------------------------------------- The message

const RELEASE: &str = "  If the user really wants them discarded, they can run saqta release 1 in a separate terminal, not inside this agent session.\n";

/// The message of a hold of the person's five files in `folder`, whose last
/// sentences are `ran`.
fn five_notes(folder: &str, ran: &str) -> String {
    format!(
        "[saqta 1] Restored 5 untracked user files that this command discarded:\n  {folder}/n1.md, {folder}/n2.md, {folder}/n3.md (+2 more)\n  Move the files aside or ask the user before discarding them.\n  The command ran to the end. Saqta then put back {ran}\n{RELEASE}"
    )
}
const ONLY_THESE: &str = "only these files; the command's other changes stay.";

/// What `saqta show 1` says that the hold reversed beside its files.
fn show_undid(s: &Sandbox, p: &Path) -> Vec<String> {
    let names: Vec<String> = shown(s, 1)["hold_undid"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|name| {
            let name = Path::new(name.as_str().unwrap());
            name.strip_prefix(p).unwrap().display().to_string()
        })
        .collect();
    let o = saqta(s, &["show", "1"]);
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    let line = text.lines().find_map(|l| {
        l.strip_prefix("to put its files back, the hold also undid the command's changes to: ")
    });
    let all: Vec<String> = names
        .iter()
        .map(|name| p.join(name).display().to_string())
        .collect();
    assert_eq!(line.unwrap_or_default(), all.join(", "), "{text}");
    names
}

/// A new folder moved into place, a file made where the folder was, and the
/// old folder moved away first: the hold swaps what stands there, as before.
#[test]
fn a_hold_says_what_else_it_undid() {
    for (i, (folder, prepare, code, undid)) in [
        (
            "src",
            "src.new",
            "rm -rf src && mv src.new src",
            &["src", "src.new"][..],
        ),
        ("data", "", "rm -rf data && echo file > data", &["data"]),
        (
            "data",
            "",
            "mv data old && mkdir data && echo new > data/readme && rm -rf old",
            &["data"],
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let (s, p) = fixture(&format!("folders-says-{i}"));
        notes(&p, folder, 5);
        if !prepare.is_empty() {
            fs::create_dir(p.join(prepare)).unwrap();
            fs::write(p.join(prepare).join("new.ts"), "new\n").unwrap();
        }
        let before = tree_hash(&p);
        let o = agent(&s, &p, code, &[]);
        held(&o);
        let ran = format!(
            "these files. To do that, it also undid the command's changes to: {}. The command's other changes stay.",
            undid.join(", ")
        );
        assert_eq!(err(&o), five_notes(folder, &ran), "{code}");
        assert_eq!(show_undid(&s, &p), undid, "{code}");
        // What it says is all that the hold changed: the tree is as before.
        assert_tree(&before, &p);
    }
}

/// R1 stops the command after it moved a new folder into place.
#[test]
fn a_stopped_command_hears_what_else_was_undone() {
    let (s, p) = fixture("folders-says-r1");
    notes(&p, "src", 150);
    notes(&p, "lib", 150);
    fs::create_dir(p.join("src.new")).unwrap();
    fs::write(p.join("src.new/new.ts"), "new\n").unwrap();
    let before = tree_hash(&p);
    let o = agent(
        &s,
        &p,
        "rm -rf src && mv src.new src && rm -rf lib && echo not reached > end",
        &[],
    );
    held(&o);
    assert!(
        err(&o).contains("\n  The command stopped partway. Saqta put back these files. To do that, it also undid the command's changes to: src, src.new. Anything else it changed stays changed until the user runs saqta undo 1.\n"),
        "{}",
        err(&o)
    );
    assert_eq!(show_undid(&s, &p), ["src", "src.new"]);
    assert_tree(&before, &p);
}

/// Three names at most, quoted like the others. `saqta show` has them all.
#[test]
fn a_long_list_of_undone_changes_is_cut_in_the_message_only() {
    let (s, p) = fixture("folders-says-many");
    for folder in ["a dir", "b", "c", "d"] {
        notes(&p, folder, 5);
    }
    let before = tree_hash(&p);
    let o = agent(
        &s,
        &p,
        "for d in 'a dir' b c d; do rm -rf \"$d\"; echo file > \"$d\"; done",
        &[],
    );
    held(&o);
    assert!(
        err(&o).contains(" also undid the command's changes to: 'a dir', b, c (+1 more). The command's other changes stay.\n"),
        "{}",
        err(&o)
    );
    assert_eq!(show_undid(&s, &p), ["a dir", "b", "c", "d"]);
    assert_tree(&before, &p);
}

/// The other names of a held file and a gap in the record have lines of their
/// own otherwise. Beside the longer sentence they share its line.
#[test]
fn the_longer_message_stays_at_five_lines() {
    let (s, p) = fixture("folders-says-lines");
    if !python(&s) {
        note("SKIP: python3 unavailable");
        return;
    }
    notes(&p, "data", 5);
    fs::hard_link(p.join("data/n1.md"), p.join("keep.md")).unwrap();
    fs::write(p.join("large"), [b'x'; 1000]).unwrap();
    // Too large for a copy, so Saqta keeps no old version of it.
    let code = "rm -rf data && echo agent > keep.md && echo file > data \
                && python3 -c 'open(\"large\", \"r+b\").write(b\"y\")'";
    let o = agent(&s, &p, code, &[("SAQTA_MAX_COPY", OsStr::new("100"))]);
    held(&o);
    let ran = "these files. To do that, it also undid the command's changes to: data. The command's other changes stay. Also put back, as other names of the same files: keep.md. Some effects could not be protected. See: saqta show 1.";
    assert_eq!(err(&o), five_notes("data", ran));
    assert_eq!(show_undid(&s, &p), ["data"]);
}

/// Nothing but the held files changed back: the message is the one it was
/// before decision 0069, word for word.
#[test]
fn a_hold_that_undid_nothing_else_says_what_it_always_said() {
    // A folder that the command only removed, or made again.
    for (i, code) in ["rm -rf data", REMADE].into_iter().enumerate() {
        let (s, p) = fixture(&format!("folders-says-nothing-{i}"));
        notes(&p, "data", 5);
        let o = agent(&s, &p, code, &[]);
        held(&o);
        assert_eq!(err(&o), five_notes("data", ONLY_THESE), "{code}");
        assert!(show_undid(&s, &p).is_empty(), "{code}");
    }
    // A new file moved over a held one, and sed, which does the same.
    for (i, code) in [
        "echo agent > new && mv new .env",
        "sed -i s/person/agent/ .env",
    ]
    .into_iter()
    .enumerate()
    {
        let (s, p) = fixture(&format!("folders-says-moved-{i}"));
        fs::write(p.join(".env"), "person\n").unwrap();
        let before = tree_hash(&p);
        let o = agent(&s, &p, code, &[]);
        held(&o);
        assert_eq!(
            err(&o),
            format!(
                "[saqta 1] Restored 1 precious file that this command discarded:\n  .env\n  Ask the user before replacing or deleting these files.\n  The command ran to the end. Saqta then put back {ONLY_THESE}\n{RELEASE}"
            ),
            "{code}"
        );
        assert!(show_undid(&s, &p).is_empty(), "{code}");
        assert_tree(&before, &p);
    }
}
const REMADE: &str = "rm -rf data && mkdir data && echo r > data/readme";
