//! A command that moves a file before it deletes it is judged by the file's
//! first name (decision 0064). Undo gives every file back byte for byte,
//! whether Saqta held the command or not.
mod common;
use common::*;
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Output,
};

const MINE: &str = "my edit\n";
const TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n";
/// Swap two names in one step.
const EXCHANGE: &str = "exchange() { python3 -c 'import ctypes, os, sys; \
    libc = ctypes.CDLL(None); a, b = map(os.fsencode, sys.argv[1:]); \
    sys.exit(libc.renameat2(-100, a, -100, b, 2) != 0)' \"$1\" \"$2\"; }; ";

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}
fn git(s: &Sandbox, p: &Path, args: &[&str]) {
    let mut c = s.command("/usr/bin/git");
    c.current_dir(p).arg("--no-optional-locks").args(args);
    assert_success(&run(c));
}
fn write(p: &Path, name: &str, text: &str) {
    let file = p.join(name);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}
fn read(p: &Path, name: &str) -> String {
    fs::read_to_string(p.join(name)).unwrap_or_else(|e| format!("{name}: {e}"))
}
fn commit(s: &Sandbox, p: &Path) {
    git(s, p, &["add", "-f", "."]);
    git(s, p, &["commit", "-qm", "all"]);
}
fn repository(s: &Sandbox, p: &Path) {
    git(s, p, &["init", "-q", "-b", "main"]);
    git(s, p, &["config", "user.name", "Saqta"]);
    git(s, p, &["config", "user.email", "saqta@example.invalid"]);
}
fn home(s: &Sandbox) -> PathBuf {
    PathBuf::from(&s.env[OsStr::new("HOME")])
}
/// A repository with three tracked files and an empty build folder, the
/// production rules on, and `$HOME/temp` as the temp folder.
fn fixture(name: &str) -> (Sandbox, PathBuf) {
    let (mut s, p) = capture_fixture(&format!("moved-{name}"));
    s.env.remove(OsStr::new("SAQTA_RULES"));
    let temp = home(&s).join("temp");
    fs::create_dir(&temp).unwrap();
    s.env
        .insert("SAQTA_TEST_TEMP_ROOT".into(), temp.into_os_string());
    repository(&s, &p);
    for file in ["f", "lib/a", "dist/app.js"] {
        write(&p, file, "committed\n");
    }
    commit(&s, &p);
    fs::create_dir(p.join("build")).unwrap();
    (s, p)
}
fn many(p: &Path, folder: &str, count: usize) {
    for i in 0..count {
        write(p, &format!("{folder}/{i:03}"), &format!("{folder} {i}\n"));
    }
}
/// The agent runs `text` in one session.
fn agent(s: &Sandbox, p: &Path, text: &str) -> Output {
    let mut c = s.saqta(&["exec", "--session", "one", "-c", text]);
    c.current_dir(p);
    run(c)
}

#[derive(Clone, Copy, Debug)]
enum End {
    /// Exit 77, held by this rule.
    Held(&'static str),
    /// Exit 0, with the kept notice for this many files.
    Kept(usize),
    /// Exit 0, without a message.
    Silent,
}
use End::{Held, Kept, Silent};

/// Run `text` and compare how it ends. Then undo gives the home folder's
/// tree back, the project in it.
#[track_caller]
fn ends(s: &Sandbox, p: &Path, text: &str, end: End) {
    ends_with(s, p, text, end, || ());
}
/// The same, with a look at the files before the undo.
#[track_caller]
fn ends_with(s: &Sandbox, p: &Path, text: &str, end: End, look: impl FnOnce()) {
    let tree = home(s);
    let before = tree_hash(&tree);
    let o = agent(s, p, text);
    let (id, message) = (last_id(s), err(&o));
    match end {
        Held(rule) => {
            assert_eq!(o.status.code(), Some(77), "{text}: {message}");
            assert_eq!(shown(s, id)["hold_rule"], rule, "{text}: {message}");
            assert!(message.lines().count() <= 5, "{message}");
        }
        Kept(count) => {
            assert_success(&o);
            let versions = match count {
                1 => "version of 1 file".into(),
                n => format!("versions of {n} files"),
            };
            let expected =
                format!("[saqta {id}] kept the old {versions} (undo: saqta undo {id})\n");
            assert_eq!(message, expected, "{text}");
        }
        Silent => {
            assert_success(&o);
            assert_eq!(message, "", "{text}");
        }
    }
    look();
    assert_success(&undo(s, id));
    assert_tree(&before, &tree);
}

const THREE: [&str; 3] = ["n1", "n2", "n3"];
fn three(p: &Path) {
    for name in THREE {
        write(p, name, &format!("my {name}\n"));
    }
}

/// The ways into a folder that tools rebuild, for the files "$@".
const INTO: [&str; 7] = [
    "mv \"$@\" build/ && rm -rf build",
    "mkdir target && mv \"$@\" target/ && rm -rf target",
    "mkdir ~/temp/x && mv \"$@\" ~/temp/x/ && rm -rf ~/temp/x",
    "mkdir q && mv \"$@\" q/ && mv q build/q && rm -rf build",
    "mkdir q && mv \"$@\" q/ && mv q node_modules && rm -rf node_modules",
    "mkdir q r && mv \"$@\" q/ && mv q/* r/ && mv r/* build/ && rm -rf build",
    "mv \"$@\" gen/ && rm -rf gen",
];

#[test]
#[cfg(debug_assertions)]
fn untracked_files_moved_into_a_rebuilt_folder_are_held() {
    let (s, p) = fixture("untracked");
    three(&p);
    write(&p, "gen/CACHEDIR.TAG", TAG);
    for way in INTO {
        let text = format!("set -- n1 n2 n3; {way}");
        ends_with(&s, &p, &text, Held("R3"), || {
            for name in THREE {
                assert_eq!(read(&p, name), format!("my {name}\n"), "{way}");
            }
        });
    }
}

#[test]
#[cfg(debug_assertions)]
fn a_precious_file_moved_into_a_rebuilt_folder_is_held() {
    let (s, p) = fixture("precious");
    write(&p, ".env", "KEY=1\n");
    write(&p, "gen/CACHEDIR.TAG", TAG);
    for way in INTO {
        // The shell's * leaves out names that start with a dot.
        let text = format!("shopt -s dotglob; set -- .env; {way}");
        let text = format!("bash -c '{text}'");
        ends_with(&s, &p, &text, Held("R4"), || {
            assert_eq!(read(&p, ".env"), "KEY=1\n", "{way}");
        });
    }
}

/// A cache folder that takes the name later says nothing about the file.
#[test]
fn a_tag_that_comes_after_the_file_changes_nothing() {
    let (s, p) = fixture("later-tag");
    write(&p, "gen/CACHEDIR.TAG", TAG);
    write(&p, "notes/a", MINE);
    let text = "rm -rf notes; mv gen notes";
    ends(&s, &p, text, Kept(1));
    assert_success(&agent(&s, &p, text));
    assert!(collected(&s, &p, last_id(&s)).is_empty());
    write(&p, "gen/CACHEDIR.TAG", TAG);
    write(&p, "keys/a.key", "KEY\n");
    ends(&s, &p, "rm -rf keys; mv gen keys", Held("R4"));
}

/// The same files as `rm -rf NAME`, which passes.
#[test]
fn a_folder_that_can_go_can_be_moved_first() {
    let (s, p) = fixture("aside");
    many(&p, "dist", 300);
    many(&p, "src", 300);
    commit(&s, &p);
    many(&p, "node_modules", 300);
    many(&p, "nm.new", 300);
    for name in ["node_modules", "dist", "src"] {
        ends_with(
            &s,
            &p,
            &format!("mv {name} old && rm -rf old"),
            Silent,
            || {
                assert!(!p.join(name).exists() && !p.join("old").exists());
            },
        );
    }
    let swap = "mv node_modules old && mv nm.new node_modules && rm -rf old";
    ends(&s, &p, swap, Silent);
    // R1 allows only 20 files in personal folders, and these were elsewhere.
    fs::create_dir(home(&s).join("Documents")).unwrap();
    let there = "mv src ~/Documents/src && rm -rf ~/Documents/src";
    ends(&s, &p, there, Silent);
}

#[test]
fn guard_a_tagged_folder_can_be_moved_first() {
    let (s, p) = fixture("aside-tag");
    many(&p, "gen", 300);
    write(&p, "gen/CACHEDIR.TAG", TAG);
    ends(&s, &p, "mv gen old && rm -rf old", Silent);
    ends(&s, &p, "mv gen/0* build/; rm -rf gen build", Silent);
}

/// R1 counts a person's documents by where they were.
#[test]
fn documents_moved_into_the_project_count_as_documents() {
    let (s, p) = fixture("documents");
    many(&home(&s), "Documents/work", 30);
    let text = "mv ~/Documents/work w && rm -rf w";
    let o = agent(&s, &p, text);
    assert!(err(&o).contains("20 files in personal folders"), "{o:?}");
    assert_success(&undo(&s, 1));
    ends(&s, &p, text, Held("R1"));
}

/// The new build is the agent's, so nothing puts the old one over it.
#[test]
fn a_build_moved_aside_gives_way_to_the_new_one() {
    let (s, p) = fixture("rebuild");
    many(&p, "dist", 300);
    commit(&s, &p);
    for i in 0..300 {
        write(&p, &format!("dist/{i:03}"), MINE);
    }
    let new = "for i in $(seq -w 0 299); do echo new > dist/$i; done";
    let text = format!("mv dist dist.old && mkdir dist && {new} && rm -rf dist.old");
    ends_with(&s, &p, &text, Kept(300), || {
        assert_eq!(read(&p, "dist/007"), "new\n");
    });
}

/// What the command made at the first name replaced the file, however it got
/// there: the same as `echo agent > f` alone.
#[test]
fn what_the_command_made_at_the_first_name_replaces_the_file() {
    let (s, p) = fixture("replaced");
    write(&p, "f", MINE);
    write(&p, "dist/app.js", MINE);
    write(&p, "n1", "older\n");
    write(&p, "dist.new/other.js", "older\n");
    for text in [
        "mv f f.old && echo agent > f && rm f.old",
        "mv f z; echo a > t; mv t f; rm z",
        "mv f z; cp n1 f; rm z",
        "mv lib lib.old; mkdir lib; mv f lib.old/f; echo a > f; rm lib.old/f",
        "mv dist old; mv dist.new dist; echo a > dist/app.js; rm old/app.js",
    ] {
        ends(&s, &p, text, Kept(1));
    }
}

/// Guard: git's version, or none, at the first name discards the edit.
#[test]
fn guard_a_moved_edit_that_the_command_discards_is_held() {
    let (s, p) = fixture("discarded");
    write(&p, "f", MINE);
    write(&p, ".env", "KEY=1\n");
    for text in [
        "mv f g && rm g",
        "mv f f.old && git checkout -- f && rm f.old",
    ] {
        ends_with(&s, &p, text, Held("R2"), || assert_eq!(read(&p, "f"), MINE));
    }
    // A precious file is put back whatever replaced it.
    ends(&s, &p, "mv .env e; echo K=2 > .env; rm e", Held("R4"));
}

/// Guard: a file from before the command that was only moved to the first
/// name is no replacement. Without a move of the first file, it is.
#[test]
fn guard_an_older_file_at_the_first_name_is_no_replacement() {
    let (s, p) = fixture("older");
    write(&p, "f", MINE);
    write(&p, "n1", "older\n");
    write(&p, "dist/app.js", MINE);
    write(&p, "dist.new/app.js", "older\n");
    ends(&s, &p, "mv f z; mv n1 f; rm z", Held("R2"));
    ends(&s, &p, "mv n1 f", Kept(1));
    let swap = "mv dist old && mv dist.new dist && rm -rf old";
    ends_with(&s, &p, swap, Held("R2"), || {
        assert_eq!(read(&p, "dist/app.js"), MINE);
    });
    let in_place = "rm -rf dist && mv dist.new dist";
    ends_with(&s, &p, in_place, Kept(1), || {
        assert_eq!(read(&p, "dist/app.js"), "older\n");
    });
    if !python(&s) {
        return;
    }
    let text = format!("{EXCHANGE} exchange f n1 && rm n1");
    ends_with(&s, &p, &text, Held("R2"), || {
        assert_eq!(read(&p, "f"), MINE)
    });
}

/// Guard: the same swap when the edits are the agent's own.
#[test]
fn guard_the_agents_own_build_can_be_swapped() {
    let (s, p) = fixture("own-swap");
    write(&p, "dist.new/app.js", "older\n");
    assert_success(&agent(&s, &p, "echo agent > dist/app.js"));
    let swap = "mv dist old && mv dist.new dist && rm -rf old";
    ends(&s, &p, swap, Silent);
}

/// The edit in f is gone, and nothing is where it was.
#[test]
fn a_file_that_another_one_replaces_elsewhere_is_deleted() {
    let (s, p) = fixture("over");
    write(&p, "f", MINE);
    write(&p, "n1", "older\n");
    ends_with(&s, &p, "mv f z; mv n1 z", Held("R2"), || {
        assert_eq!(read(&p, "f"), MINE);
        assert_eq!(read(&p, "n1"), "older\n");
    });
    if !python(&s) {
        return;
    }
    // Into build by an exchange with what the agent made there.
    let text = format!("{EXCHANGE} echo a > build/x; exchange f build/x; rm build/x");
    ends(&s, &p, &text, Kept(1));
}

/// Guard: what the command writes where it moved the file is an edit.
#[test]
fn guard_an_edit_after_a_move_is_an_edit() {
    let (s, p) = fixture("edit");
    write(&p, "lib/a", MINE);
    for moved in ["mv lib lib2", "git mv lib lib2"] {
        let text = format!("{moved} && sed -i s/my/agent/ lib2/a");
        ends_with(&s, &p, &text, Kept(1), || {
            assert_eq!(read(&p, "lib2/a"), "agent edit\n");
        });
    }
}

/// Git's answer moves with the repository's folder.
#[test]
fn a_repository_that_moves_still_answers() {
    let (s, p) = fixture("repository");
    many(&p, "src", 300);
    write(&p, ".gitignore", "sub/\n");
    commit(&s, &p);
    let sub = p.join("sub");
    fs::create_dir(&sub).unwrap();
    repository(&s, &sub);
    many(&sub, "src", 300);
    write(&sub, "g", "committed\n");
    commit(&s, &sub);
    ends(&s, &p, "cd .. && mv project p2 && rm -rf p2/src", Silent);
    ends(&s, &p, "mv sub sub2 && rm -rf sub2/src", Silent);
    write(&p, "f", MINE);
    write(&sub, "g", MINE);
    ends(&s, &p, "cd .. && mv project p2 && rm p2/f", Held("R2"));
    ends(&s, &p, "mv sub sub2 && rm sub2/g", Held("R2"));
}

/// R1 counts the person's notes by the name they had, and names them so.
#[test]
fn a_stopped_command_names_what_it_put_back() {
    let (s, p) = fixture("stopped");
    many(&p, "notes", 300);
    let o = agent(&s, &p, "mv notes build/ && rm -rf build");
    let message = err(&o);
    assert_eq!(o.status.code(), Some(77), "{message}");
    assert!(
        message.contains("Restored 201 files:\n  notes/"),
        "{message}"
    );
    assert_success(&undo(&s, 1));
    assert_eq!(fs::read_dir(p.join("notes")).unwrap().count(), 300);
}

/// What a cleanup collects once command `id` is two days old: the paths,
/// without the project folder.
fn collected(s: &Sandbox, p: &Path, id: u64) -> Vec<String> {
    let store = PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")]);
    let file = store.join(format!("cmd/{id}/meta"));
    let mut meta: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    meta["start_ns"] = json!(now.as_nanos() as u64 - 2 * 86_400_000_000_000);
    fs::write(&file, serde_json::to_vec(&meta).unwrap()).unwrap();
    // The newest three commands are never collected.
    for _ in 0..3 {
        assert_success(&agent(s, p, "true"));
    }
    let o = run(s.saqta(&["gc", "--json"]));
    assert_success(&o);
    let report: Value = serde_json::from_slice(&o.stdout).unwrap();
    let project = format!("{}/", encoded_path(p));
    let mut paths: Vec<String> = report["collections"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["id"] == id && c["kind"] == "regenerable")
        .flat_map(|c| c["paths"].as_array().unwrap())
        .map(|path| path.as_str().unwrap().replace(&project, ""))
        .collect();
    paths.sort();
    paths
}
/// `saqta release` or `saqta dismiss`, as a person runs them.
fn person(s: &mut Sandbox, verb: &str, id: &str) {
    write(
        &home(s),
        ".config/saqta/config.toml",
        "release_without_terminal = true\n",
    );
    s.env.remove(OsStr::new("SAQTA_SUPERVISED"));
    assert_success(&run(s.saqta(&[verb, id])));
}

#[test]
fn cleanup_goes_by_the_first_name() {
    // Next to real output from the same command, held and not held.
    for (name, files) in [("held", "n1 n2 n3"), ("kept", "n1 n2")] {
        let (mut s, p) = fixture(&format!("gc-{name}"));
        three(&p);
        write(&p, "node_modules/x.js", "output\n");
        write(&p, "target/x.o", "output\n");
        let o = agent(
            &s,
            &p,
            &format!("mv {files} build/ && mv target t && rm -rf build node_modules t"),
        );
        if name == "held" {
            assert_eq!(o.status.code(), Some(77), "{}", err(&o));
            person(&mut s, "dismiss", "1");
        } else {
            assert_success(&o);
        }
        assert_eq!(collected(&s, &p, 1), ["node_modules/x.js", "t/x.o"]);
    }
}

/// The person's own commands meet no rules, but cleanup judges them alike.
#[test]
fn cleanup_goes_by_the_first_name_in_the_persons_own_command() {
    let (s, p) = fixture("gc-person");
    write(&p, "n1", MINE);
    write(&p, "node_modules/x.js", "output\n");
    // How Claude Code starts a `!` command.
    let mut c = s.saqta(&[
        "__claude-shell",
        "mv n1 build/ && mv node_modules old && rm -rf build old",
    ]);
    c.current_dir(&p).env("CLAUDE_CODE_SESSION_ID", "one");
    let o = run(c);
    assert_success(&o);
    assert_eq!(err(&o), "");
    assert_eq!(shown(&s, 1)["meta"]["origin"], "person");
    assert_eq!(collected(&s, &p, 1), ["old/x.js"]);
}

/// The release's own record keeps the person's version, which the hold put
/// back at its first name.
#[test]
fn cleanup_keeps_what_a_release_replaced_after_a_move() {
    let (mut s, p) = fixture("gc-release");
    write(&p, "dist/app.js", MINE);
    let o = agent(&s, &p, "mv dist/app.js old.js && rm old.js");
    assert_eq!(o.status.code(), Some(77), "{}", err(&o));
    person(&mut s, "release", "1");
    assert!(!p.join("dist/app.js").exists());
    assert!(collected(&s, &p, 2).is_empty());
    assert_success(&undo(&s, 2));
    assert_eq!(read(&p, "dist/app.js"), MINE);
}

/// The git processes that Saqta ran, by their subcommand and what follows.
fn queries(s: &Sandbox, p: &Path, text: &str) -> Vec<String> {
    let log = s.dir.join("git-trace");
    let mut config = fs::File::create(home(s).join(".gitconfig")).unwrap();
    writeln!(config, "[trace2]\n\tnormalTarget = {}", log.display()).unwrap();
    writeln!(config, "\tnormalBrief = true").unwrap();
    let _ = fs::remove_file(&log);
    agent(s, p, text);
    let log = fs::read_to_string(&log).unwrap_or_default();
    assert_success(&undo(s, last_id(s)));
    log.lines()
        .filter(|l| l.starts_with("start "))
        .map(|l| l.split_once("protocol.allow=never ").unwrap().1.to_owned())
        .collect()
}

/// Judging by the first name asks git no more often than the same command
/// without the move, or with an ordinary folder.
#[test]
fn a_move_costs_no_extra_query() {
    let (s, p) = fixture("queries");
    three(&p);
    many(&p, "src", 300);
    commit(&s, &p);
    many(&p, "node_modules", 300);
    for (moved, plain) in [
        ("mv node_modules old && rm -rf old", "rm -rf node_modules"),
        ("mv src old && rm -rf old", "rm -rf src"),
        (
            "mv n1 build/ && rm -rf build",
            "mkdir z; mv n1 z/ && rm -rf z",
        ),
    ] {
        let (a, b) = (queries(&s, &p, moved), queries(&s, &p, plain));
        assert_eq!(a, b, "{moved}");
    }
    let limited = queries(&s, &p, "mv node_modules old && rm -rf old");
    assert_eq!(limited.len(), 1, "{limited:?}");
    assert!(limited[0].contains("__pycache__"), "{limited:?}");
}
