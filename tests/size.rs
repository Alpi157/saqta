//! The work for one file must not grow with how many files a command changes.
//! Each test runs one kind of bulk change on n files and on 8n files. Linear
//! growth is 8 times; a loop over all files for each file is far more.
mod common;
use common::*;
use std::{
    ffi::OsStr,
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Output},
    sync::Mutex,
    time::{Duration, Instant},
};

const STEP: usize = 8;
const MOST: f64 = 16.0;
const RUNS: usize = 3;
const LIMIT: Duration = Duration::from_secs(60);
/// One measurement at a time: two would slow each other down.
static ALONE: Mutex<()> = Mutex::new(());

struct Project {
    s: Sandbox,
    p: PathBuf,
    n: usize,
}

impl Project {
    fn new(name: &str, n: usize) -> Self {
        let (mut s, p) = capture_fixture(name);
        s.env.remove(OsStr::new("SAQTA_RULES"));
        let project = Self { s, p, n };
        project.git(&["init", "-q"]);
        project.git(&["config", "user.name", "Saqta"]);
        project.git(&["config", "user.email", "saqta@example.invalid"]);
        project.git(&["config", "gc.auto", "0"]);
        project
    }

    fn git(&self, args: &[&str]) {
        let mut c = self.s.command("git");
        c.current_dir(&self.p).arg("--no-optional-locks").args(args);
        assert_success(&finish(c));
    }

    fn commit(&self) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-qm", "files"]);
    }

    /// 100 files in each folder, in the order that the commands use.
    fn files(&self, root: &str) -> impl Iterator<Item = PathBuf> {
        let root = self.p.join(root);
        (0..self.n).map(move |i| root.join(format!("d{}/f{i}", i / 100)))
    }

    fn write(&self, root: &str, text: &str) {
        for (i, path) in self.files(root).enumerate() {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("{text} {i}\n")).unwrap();
        }
    }

    fn folders(&self, root: &str) {
        for path in self.files(root).step_by(100) {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
        }
    }

    fn committed(&self) {
        self.write("t", "committed");
        self.commit();
    }

    fn exec(&self, program: &str, text: &str) -> Duration {
        let mut c = self
            .s
            .exec(&["--session", "size", "--", program, "-c", text]);
        c.current_dir(&self.p);
        timed(c)
    }

    fn undo(&self, args: &[&str]) -> Duration {
        let mut c = self.s.saqta(&["undo"]);
        c.args(args).current_dir(&self.p);
        timed(c)
    }

    /// `names` holds every file of `files`, without its root.
    fn python(&self, text: &str) -> Duration {
        let names = format!(
            "import os\nnames = [f'd{{i // 100}}/f{{i}}' for i in range({})]\n",
            self.n
        );
        self.exec("python3", &(names + text))
    }
}

fn finish(c: Command) -> Output {
    Running::spawn(c, None).output_with_timeout(LIMIT)
}

fn timed(c: Command) -> Duration {
    let started = Instant::now();
    assert_success(&finish(c));
    started.elapsed()
}

/// `measure` prepares a project and returns the time of each part it checks.
fn grows_in_proportion<const PARTS: usize>(
    name: &str,
    n: usize,
    parts: [&str; PARTS],
    measure: impl Fn(&Project) -> [Duration; PARTS],
) {
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    if !python(&Project::new(name, 0).s) {
        return;
    }
    let mut best = [f64::INFINITY; PARTS];
    for _ in 0..RUNS {
        let [small, large] = [n, n * STEP].map(|n| measure(&Project::new(name, n)));
        for (i, part) in parts.iter().enumerate() {
            let times = large[i].as_secs_f64() / small[i].as_secs_f64();
            note(format!(
                "{name}, {part}: {n} files {:.3?}, {} files {:.3?}: {times:.1} times",
                small[i],
                n * STEP,
                large[i]
            ));
            best[i] = best[i].min(times);
        }
        if best.iter().all(|times| *times <= MOST) {
            return;
        }
    }
    panic!("{name} {parts:?} took {best:.1?} times as long for {STEP} times the files");
}

const SED: &str = "find t -type f -print0 | xargs -0 sed -i s/committed/changed/";
const RENAME: &str = "for p in names:
    with open('t/' + p + '.tmp', 'w') as f: f.write('new\\n')
    os.rename('t/' + p + '.tmp', 't/' + p)";
const REWRITE: &str = "for p in names:
    with open('t/' + p, 'w') as f: f.write('rewritten\\n')";
const APPEND: &str = "for p in names:
    with open('t/' + p, 'a') as f: f.write('more\\n')";
const MOVE: &str = "for p in names: os.rename('t/' + p, 'other/' + p)";

#[test]
fn a_new_file_written_as_a_temp_file_and_renamed() {
    grows_in_proportion("size-rename", 500, ["command", "undo"], |p| {
        p.folders("t");
        let command = p.python(RENAME);
        [command, p.undo(&["1"])]
    });
}

#[test]
fn tracked_files_that_sed_edits() {
    grows_in_proportion("size-sed", 500, ["command", "undo"], |p| {
        p.committed();
        let command = p.exec("sh", SED);
        [command, p.undo(&["1"])]
    });
}

#[test]
fn files_rewritten_in_place() {
    grows_in_proportion("size-rewrite", 150, ["command", "undo"], |p| {
        p.committed();
        let command = p.python(REWRITE);
        [command, p.undo(&["1"])]
    });
}

#[test]
fn files_that_grow() {
    grows_in_proportion("size-append", 150, ["command", "undo"], |p| {
        p.committed();
        let command = p.python(APPEND);
        [command, p.undo(&["1"])]
    });
}

#[test]
fn grown_files_that_another_program_replaces() {
    grows_in_proportion("size-replaced", 150, ["undo"], |p| {
        p.committed();
        p.python(APPEND);
        // As an editor saves: a new file under each name.
        for path in p.files("t") {
            let new = path.with_extension("new");
            fs::write(&new, "by a person\n").unwrap();
            fs::rename(new, path).unwrap();
        }
        [p.undo(&["1", "--force"])]
    });
}

#[test]
fn files_moved_to_another_folder() {
    grows_in_proportion("size-move", 500, ["command", "undo"], |p| {
        p.committed();
        p.folders("other");
        let command = p.python(MOVE);
        [command, p.undo(&["1"])]
    });
}

/// The state of each file is at its name after the rename.
#[test]
fn files_in_a_folder_that_is_then_renamed() {
    grows_in_proportion("size-renamed-folder", 300, ["command", "undo"], |p| {
        p.committed();
        let command = p.python(&format!("{RENAME}\nos.rename('t', 'u')"));
        [command, p.undo(&["1"])]
    });
}

/// Following the files must not cost one step for each file and rename. The
/// command itself still does while it runs, so only its undo is measured; for
/// the end of the command see `many_renames_of_many_names` in src/finals.rs.
#[test]
fn files_in_a_folder_that_is_renamed_many_times() {
    grows_in_proportion("size-many-renames", 300, ["undo"], |p| {
        p.committed();
        p.python(&format!(
            "{RENAME}\nfor i in range(len(names) // 6): os.rename('t', 'u'); os.rename('u', 't')\nos.rename('t', 'u')"
        ));
        [p.undo(&["1"])]
    });
}

/// The second command's undo follows the moves that the first undo made.
#[test]
fn a_second_undo_after_the_first_moved_the_files() {
    grows_in_proportion("size-second", 60, ["undo"], |p| {
        p.committed();
        p.folders("other");
        p.python(MOVE);
        p.python("for p in names:\n    with open('other/' + p, 'a') as f: f.write('more\\n')");
        p.undo(&["1", "--force"]);
        [p.undo(&["2", "--force"])]
    });
}

/// The first undo leaves an entry for each file in the store's records.
#[test]
fn one_file_after_an_earlier_large_undo() {
    grows_in_proportion("size-one-after", 500, ["undo"], |p| {
        p.committed();
        p.exec("sh", SED);
        p.undo(&["1"]);
        p.exec("sh", "echo more >> t/d0/f0");
        [p.undo(&["2"])]
    });
}

#[test]
fn deleted_files_that_changed_under_another_name() {
    grows_in_proportion("size-kept-names", 300, ["undo"], |p| {
        p.committed();
        let outside = p.p.parent().unwrap().join("outside");
        for (i, path) in p.files("t").enumerate() {
            let link = outside.join(format!("d{}/f{i}", i / 100));
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            fs::hard_link(path, link).unwrap();
        }
        p.exec("sh", "rm -rf t");
        for i in 0..p.n {
            let link = outside.join(format!("d{}/f{i}", i / 100));
            let mut file = fs::OpenOptions::new().append(true).open(link).unwrap();
            file.write_all(b"through the other name\n").unwrap();
        }
        [p.undo(&["1", "--force"])]
    });
}

#[test]
fn links_that_are_all_renamed() {
    grows_in_proportion("size-link-rename", 500, ["command", "undo"], |p| {
        p.committed();
        let command = p.python(
            "os.system('cp -rl t u')\nfor p in names: os.rename('u/' + p, 'u/' + p + '.moved')",
        );
        [command, p.undo(&["1"])]
    });
}

#[test]
fn files_that_grow_through_their_links() {
    grows_in_proportion("size-link-append", 100, ["command", "undo"], |p| {
        p.committed();
        let command = p.python(
            "os.system('cp -rl t u')\nfor p in names:\n    with open('u/' + p, 'a') as f: f.write('more\\n')",
        );
        [command, p.undo(&["1"])]
    });
}

#[test]
fn a_folder_deleted_and_copied_again() {
    grows_in_proportion("size-recopy", 500, ["command", "undo"], |p| {
        p.write("copy", "committed");
        p.committed();
        let command = p.exec("sh", "rm -rf t && cp -r copy t");
        [command, p.undo(&["1"])]
    });
}

#[test]
fn new_files() {
    grows_in_proportion("size-create", 500, ["command", "undo"], |p| {
        p.folders("t");
        let command = p.python(REWRITE);
        [command, p.undo(&["1"])]
    });
}

#[test]
fn half_deleted_and_half_rewritten() {
    grows_in_proportion("size-mixed", 300, ["command", "undo"], |p| {
        p.committed();
        let command = p.python(
            "for i, p in enumerate(names):
    if i % 2: os.unlink('t/' + p)
    else:
        with open('t/' + p, 'w') as f: f.write('rewritten\\n')",
        );
        [command, p.undo(&["1"])]
    });
}

#[test]
fn edits_that_git_stashes() {
    grows_in_proportion("size-stash", 200, ["command", "undo"], |p| {
        p.committed();
        p.write("t", "edited");
        let command = p.exec("sh", "git stash -q");
        [command, p.undo(&["1"])]
    });
}

#[test]
fn a_switch_to_another_branch() {
    grows_in_proportion("size-switch", 500, ["command", "undo"], |p| {
        p.committed();
        p.git(&["checkout", "-q", "-b", "other"]);
        p.write("t", "other");
        p.commit();
        p.git(&["checkout", "-q", "-"]);
        let command = p.exec("sh", "git switch -q other");
        [command, p.undo(&["1"])]
    });
}

/// A rule holds every database that the command deleted (decision 0065).
#[test]
fn databases_that_a_hold_puts_back() {
    grows_in_proportion("size-hold", 500, ["command"], |p| {
        for path in p.files("t") {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path.with_extension("db"), "a person's\n").unwrap();
        }
        p.commit();
        let mut c =
            p.s.exec(&["--session", "size", "--", "sh", "-c", "rm -rf t"]);
        c.current_dir(&p.p);
        let started = Instant::now();
        let o = finish(c);
        let took = started.elapsed();
        assert_eq!(o.status.code(), Some(77), "{o:?}");
        assert!(p.files("t").all(|path| path.with_extension("db").exists()));
        [took]
    });
}

/// The undo of a release compares everything below the folder.
#[test]
fn undo_of_a_release_that_put_a_folder_in_place() {
    grows_in_proportion("size-release", 1_500, ["refusal", "undo"], |t| {
        let config = PathBuf::from(&t.s.env[OsStr::new("HOME")]).join(".config/saqta");
        fs::create_dir_all(&config).unwrap();
        fs::write(
            config.join("config.toml"),
            "release_without_terminal = true\n",
        )
        .unwrap();
        t.write("data", "old");
        t.write("new", "new");
        // Git has all of these, so only `.env` is held.
        t.commit();
        fs::write(t.p.join("data/.env"), "KEY=1\n").unwrap();
        let mut c = t.s.exec(&["--", "sh", "-c", "rm -rf data; mv new data"]);
        c.current_dir(&t.p);
        assert_eq!(finish(c).status.code(), Some(77));
        let mut c = t.s.saqta(&["release", "1"]);
        c.current_dir(&t.p);
        assert_success(&finish(c));
        std::thread::sleep(Duration::from_millis(50));
        let mine = t.p.join("data/d0/mine");
        fs::write(&mine, "mine\n").unwrap();
        let mut c = t.s.saqta(&["undo", "2"]);
        c.current_dir(&t.p);
        let started = Instant::now();
        let o = finish(c);
        assert_eq!(o.status.code(), Some(125), "{o:?}");
        let refusal = started.elapsed();
        fs::remove_file(mine).unwrap();
        [refusal, t.undo(&["2"])]
    });
}

/// A hold follows each link to its file, and gives the files their old names
/// back.
#[test]
fn hold_of_a_folder_with_many_links() {
    const LINK: &str = "os.system('mv k w; rm -rf w')
os.mkdir('k')
for i, p in enumerate(names):
    os.link('t/' + p, f'k/l{i}')
    os.unlink('t/' + p)";
    grows_in_proportion("size-links", 200, ["command", "undo"], |t| {
        t.committed();
        fs::create_dir_all(t.p.join("k")).unwrap();
        fs::write(t.p.join("k/.env"), "KEY=1\n").unwrap();
        let script = format!(
            "import os\nnames = [f'd{{i // 100}}/f{{i}}' for i in range({})]\n{LINK}",
            t.n
        );
        let mut c =
            t.s.exec(&["--session", "size", "--", "python3", "-c", &script]);
        c.current_dir(&t.p);
        let started = Instant::now();
        let o = finish(c);
        let command = started.elapsed();
        assert_eq!(o.status.code(), Some(77), "{o:?}");
        assert!(t.files("t").all(|path| path.exists()));
        [command, t.undo(&["1"])]
    });
}

/// A hold of a python script, and its undo.
fn held(t: &Project, script: &str) -> [Duration; 2] {
    let script = format!("import os, shutil\nn = {}\n{script}", t.n);
    let mut c =
        t.s.exec(&["--session", "size", "--", "python3", "-c", &script]);
    c.current_dir(&t.p);
    let started = Instant::now();
    let o = finish(c);
    let command = started.elapsed();
    assert_eq!(o.status.code(), Some(77), "{o:?}");
    [command, t.undo(&["1"])]
}

/// Files of one size, each with other bytes, in one folder.
fn of_one_size(t: &Project) {
    fs::create_dir_all(t.p.join("k")).unwrap();
    fs::create_dir_all(t.p.join("t")).unwrap();
    fs::write(t.p.join("k/.env"), "KEY=1\n").unwrap();
    for i in 0..t.n {
        fs::write(t.p.join(format!("t/f{i}")), format!("{i:08}\n")).unwrap();
    }
    t.commit();
}

/// A hold looks for the original of each copy that it takes away. Every file
/// has the same size, and half of the copies have no original.
#[test]
fn hold_of_many_copies() {
    grows_in_proportion("size-copies", 250, ["command", "undo"], |t| {
        of_one_size(t);
        let times = held(
            t,
            "os.system('mv k w; rm -rf w')
os.mkdir('k')
for i in range(n):
    if i % 2: shutil.copyfile(f't/f{i}', f'k/c{i}')
    else: open(f'k/c{i}', 'w').write(f'{i + n:08}\\n')
    os.unlink(f't/f{i}')",
        );
        assert!((0..t.n).all(|i| t.p.join(format!("t/f{i}")).exists()));
        times
    });
}

/// Each file that goes back takes the copy of the next one away.
#[test]
fn hold_of_a_chain_of_copies() {
    grows_in_proportion("size-chain", 250, ["command", "undo"], |t| {
        of_one_size(t);
        held(
            t,
            "shutil.copyfile('t/f0', 'k/.env')
for i in range(1, n): shutil.copyfile(f't/f{i}', f't/f{i - 1}')
os.unlink(f't/f{n - 1}')",
        )
    });
}

/// The content of a held file goes back at all of its names. The command
/// never uses half of them.
#[test]
fn hold_of_a_file_with_many_names() {
    grows_in_proportion("size-names", 250, ["command", "undo"], |t| {
        of_one_size(t);
        for i in 0..t.n {
            fs::hard_link(t.p.join("k/.env"), t.p.join(format!("t/old{i}"))).unwrap();
        }
        let times = held(
            t,
            "for i in range(n): os.link('k/.env', f't/new{i}')
open('k/.env', 'w').write('new\\n')
os.unlink('k/.env')",
        );
        let old = fs::read(t.p.join(format!("t/old{}", t.n - 1))).unwrap();
        assert_eq!(old, b"KEY=1\n");
        times
    });
}

/// A release copies the folders that it takes away, and says for each which
/// one it stands for. Its undo looks at all of them again. Below about 500
/// folders each one costs half as much, so a smaller start proves nothing.
#[test]
fn release_of_many_folders() {
    grows_in_proportion("size-release-folders", 500, ["release", "undo"], |t| {
        let config = PathBuf::from(&t.s.env[OsStr::new("HOME")]).join(".config/saqta");
        fs::create_dir_all(&config).unwrap();
        fs::write(
            config.join("config.toml"),
            "release_without_terminal = true\n",
        )
        .unwrap();
        for i in 0..t.n {
            let folder = t.p.join(format!("data/d{}/s{i}", i % 10));
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join(".env"), "KEY=1\n").unwrap();
        }
        let mut c = t.s.exec(&["--", "sh", "-c", "mv data all; rm -rf all"]);
        c.current_dir(&t.p);
        assert_eq!(finish(c).status.code(), Some(77));
        let mut c = t.s.saqta(&["release", "1"]);
        c.current_dir(&t.p);
        let started = Instant::now();
        assert_success(&finish(c));
        let release = started.elapsed();
        [release, t.undo(&["2"])]
    });
}

/// Git is asked once for all the objects that deleted branches named, and an
/// index can name as many.
#[test]
fn undo_of_branches_whose_commits_git_deleted() {
    grows_in_proportion("size-refs", 300, ["refusal", "force"], |t| {
        t.committed();
        let mut commits = String::new();
        for i in 0..t.n {
            commits += &format!(
                "commit refs/heads/b{i}\ncommitter n <n@example.invalid> {i} +0000\ndata 1\nc\n"
            );
        }
        fs::write(t.p.join("commits"), commits).unwrap();
        for script in [
            "git fast-import --quiet < commits",
            "echo staged >> t/d0/f0; git ls-files t | xargs sed -i s/committed/staged/; git add t",
        ] {
            let mut c = t.s.command("sh");
            c.args(["-c", script]).current_dir(&t.p);
            assert_success(&finish(c));
        }
        t.exec(
            "sh",
            "git for-each-ref --format='delete %(refname)' 'refs/heads/b*' | git update-ref --stdin; git reset -q",
        );
        let mut c = t.s.command("sh");
        c.args(["-c", "git repack -adq; git prune"])
            .current_dir(&t.p);
        assert_success(&finish(c));
        let mut c = t.s.saqta(&["undo", "1"]);
        c.current_dir(&t.p);
        let started = Instant::now();
        let o = finish(c);
        let refusal = started.elapsed();
        assert_eq!(o.status.code(), Some(125), "{o:?}");
        let said = String::from_utf8_lossy(&o.stderr);
        assert!(said.contains("git has deleted objects"), "{said}");
        assert!(said.contains(".git/index"), "{said}");
        [refusal, t.undo(&["1", "--force"])]
    });
}
