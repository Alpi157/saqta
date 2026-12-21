mod common;
use common::*;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
fn home(s: &Sandbox) -> PathBuf {
    PathBuf::from(&s.env[OsStr::new("SAQTA_HOME")])
}
fn age(s: &Sandbox, id: u64, days: u64) {
    let p = home(s).join(format!("cmd/{id}/meta"));
    let mut m: Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
    m["start_ns"] = json!(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64
            - days * 86_400_000_000_000
    );
    fs::write(p, serde_json::to_vec(&m).unwrap()).unwrap();
}
fn pad(s: &Sandbox, p: &Path) {
    for _ in 0..3 {
        assert_success(&script(s, p, "true"));
    }
}
fn gc(s: &Sandbox, args: &[&str]) -> Value {
    let mut c = s.saqta(&["gc", "--json"]);
    c.args(args);
    let o = run(c);
    assert_success(&o);
    serde_json::from_slice(&o.stdout).unwrap()
}
#[test]
fn age_size_dry_run_and_newest_three() {
    let (s, p) = capture_fixture("gc-limits");
    // A project build folder is regenerable by name. The fixture's own
    // absolute path (under target/) must not decide that.
    fs::create_dir(p.join("build")).unwrap();
    for i in 1u8..=6 {
        fs::write(p.join("build/source"), vec![i; 4096]).unwrap();
        assert_success(&script(&s, &p, "rm build/source"));
        age(&s, u64::from(i), 10);
    }
    let before = tree_hash(&home(&s));
    let plan = gc(&s, &["--dry-run", "--older-than", "7d", "--max-size", "0B"]);
    assert_eq!(plan["dry_run"], true);
    assert_tree(&before, &home(&s));
    let done = gc(&s, &["--older-than", "7d", "--max-size", "0B"]);
    assert!(
        done["after_bytes"].as_u64().unwrap() > 0,
        "newest three form a protected floor"
    );
    let kinds: Vec<_> = done["collections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["kind"].as_str().unwrap())
        .collect();
    assert_eq!(&kinds[..3], &["regenerable"; 3]);
    assert!(kinds[3..].iter().all(|k| *k == "age"));
    for id in 1..=6 {
        assert_eq!(home(&s).join(format!("cmd/{id}")).exists(), id > 3);
    }
    let (s, p) = capture_fixture("gc-size");
    for _ in 0..6 {
        assert_success(&script(&s, &p, "true"));
    }
    let result = gc(&s, &["--older-than", "100d", "--max-size", "0"]);
    assert!(
        result["collections"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["kind"] == "size")
    );
    for id in 1..=6 {
        assert_eq!(home(&s).join(format!("cmd/{id}")).exists(), id > 3);
    }
}
// Physical fixtures live under target/. Use a synthetic prefix only while
// testing classification. No syscall executes against these synthetic paths.
fn logical_paths(s: &Sandbox, id: u64, p: &Path) -> Vec<u8> {
    let log = home(s).join(format!("cmd/{id}/effects.log"));
    let original = fs::read(&log).unwrap();
    fs::write(
        log,
        String::from_utf8(original.clone())
            .unwrap()
            .replace(p.to_str().unwrap(), "/saqta-fixture-project"),
    )
    .unwrap();
    original
}
#[test]
#[cfg(debug_assertions)]
fn system_temp_preimages_are_collected_before_ordinary_content() {
    let (mut s, p) = capture_fixture("gc-system-temp");
    let temp = p.join("system-temp");
    fs::create_dir(&temp).unwrap();
    fs::write(temp.join("database.sqlite"), "temp file").unwrap();
    fs::write(p.join("source"), "project file").unwrap();
    s.env
        .insert("SAQTA_TEST_TEMP_ROOT".into(), temp.into_os_string());
    assert_success(&script(&s, &p, "rm system-temp/database.sqlite source"));
    age(&s, 1, 2);
    pad(&s, &p);

    // The fixture's physical path already contains the regenerable component
    // "target". Use synthetic paths to isolate the effect of the temp prefix.
    let original = logical_paths(&s, 1, &p);
    s.env.insert(
        "SAQTA_TEST_TEMP_ROOT".into(),
        "/saqta-fixture-project/system-temp".into(),
    );
    let plan = gc(
        &s,
        &["--dry-run", "--older-than", "100d", "--max-size", "5GB"],
    );
    assert_eq!(plan["collections"].as_array().unwrap().len(), 1, "{plan}");
    assert_eq!(plan["collections"][0]["kind"], "regenerable");
    assert_eq!(
        plan["collections"][0]["paths"],
        json!(["/saqta-fixture-project/system-temp/database.sqlite"])
    );
    fs::write(home(&s).join("cmd/1/effects.log"), original).unwrap();
    assert_success(&undo(&s, 1));
}
#[test]
fn regenerable_content_expires_first_and_undo_restores_other_content() {
    let (s, p) = capture_fixture("gc-content");
    fs::create_dir(p.join("node_modules")).unwrap();
    fs::write(p.join("node_modules/cache"), "cache version").unwrap();
    fs::write(p.join("source"), "source version").unwrap();
    assert_success(&script(
        &s,
        &p,
        "rm node_modules/cache source; mkdir created",
    ));
    let original = logical_paths(&s, 1, &p);
    age(&s, 1, 2);
    pad(&s, &p);
    let result = gc(&s, &["--older-than", "7d", "--max-size", "5GB"]);
    let items = result["collections"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["kind"], "regenerable");
    let paths = items[0]["paths"].as_array().unwrap();
    assert_eq!(paths.len(), 1);
    assert!(paths[0].as_str().unwrap().contains("node_modules"));
    fs::write(home(&s).join("cmd/1/effects.log"), original).unwrap();
    let o = undo(&s, 1);
    assert_success(&o);
    assert!(String::from_utf8_lossy(&o.stdout).contains("expired (collected by gc)"));
    assert_eq!(fs::read(p.join("source")).unwrap(), b"source version");
    assert!(!p.join("node_modules/cache").exists());
    assert!(!p.join("created").exists());
}
#[test]
fn cachedir_tag_and_shared_preimages_keep_nonregenerable_references() {
    let (s, p) = capture_fixture("gc-tag");
    fs::create_dir(p.join("cachearea")).unwrap();
    fs::write(
        p.join("cachearea/CACHEDIR.TAG"),
        b"Signature: 8a477f597d28d172789f06886806bc55\n",
    )
    .unwrap();
    fs::write(p.join("cachearea/file"), "cache").unwrap();
    assert_success(&script(&s, &p, "rm cachearea/file"));
    age(&s, 1, 2);
    pad(&s, &p);
    assert_eq!(gc(&s, &[])["collections"][0]["kind"], "regenerable");
    let (s, p) = capture_fixture("gc-shared");
    fs::create_dir(p.join("node_modules")).unwrap();
    fs::write(p.join("source"), "original").unwrap();
    fs::hard_link(p.join("source"), p.join("node_modules/alias")).unwrap();
    assert_success(&script(
        &s,
        &p,
        "printf changed > source; printf again > node_modules/alias",
    ));
    logical_paths(&s, 1, &p);
    age(&s, 1, 2);
    pad(&s, &p);
    assert!(gc(&s, &[])["collections"].as_array().unwrap().is_empty());
}
/// Each file's name and bytes under `root`, without times.
fn contents_tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let relative = path.strip_prefix(root).unwrap().to_path_buf();
            if path.is_dir() {
                out.insert(relative, b"/".to_vec());
                stack.push(path);
            } else {
                out.insert(relative, fs::read(&path).unwrap());
            }
        }
    }
    out
}
/// The project tree after an uninterrupted undo of `rm file && touch ready`.
fn uninterrupted_undo() -> BTreeMap<PathBuf, Vec<u8>> {
    let (s, p) = capture_fixture("gc-protection-reference");
    fs::write(p.join("file"), "original").unwrap();
    assert_success(&script(&s, &p, "rm file && touch ready"));
    pad(&s, &p);
    assert_success(&run(s.saqta(&["undo", "1"])));
    contents_tree(&p)
}
#[test]
fn running_and_interrupted_undo_are_protected() {
    let (s, p) = capture_fixture("gc-protection");
    fs::write(p.join("file"), "original").unwrap();
    let before = tree_hash(&p);
    let mut c = s.exec(&[
        "-c",
        "rm file && touch ready && timeout --foreground 30 sh -c 'until [ -e ../release ]; do sleep 0.01; done'",
    ]);
    c.current_dir(&p);
    let child = Running::spawn(c, None);
    wait_until(Duration::from_secs(3), || p.join("ready").exists());
    age(&s, 1, 10);
    pad(&s, &p);
    gc(&s, &["--max-size", "0"]);
    assert!(home(&s).join("cmd/1").exists());
    fs::write(p.with_file_name("release"), b"").unwrap();
    assert_success(&child.output());
    pad(&s, &p);
    let mut c = s.saqta(&["undo", "1"]);
    c.env("SAQTA_TEST_ABORT_AFTER", "1");
    assert_eq!(run(c).status.code(), Some(86));
    let deferred = gc(&s, &["--max-size", "0"]);
    let reason = deferred["deferred"].as_str().unwrap();
    assert!(reason.contains("undo in progress"), "{reason}");
    // Only what command 1's undo may read is kept (decision 0051).
    assert!(
        reason.contains("undo in progress for command 1: collection deferred for commands 1 "),
        "{reason}"
    );
    assert!(
        !home(&s).join("cmd/2").exists(),
        "an unrelated command is collected while the undo is unfinished"
    );
    assert!(home(&s).join("cmd/1/undo-in-progress").exists());
    assert_success(&run(s.saqta(&["undo", "1", "--resume"])));
    assert_eq!(fs::read(p.join("file")).unwrap(), b"original");
    assert_tree(&before, &p);
    assert_eq!(contents_tree(&p), uninterrupted_undo());
}
#[test]
fn incremental_history_does_not_reparse_seventy_thousand_effects() {
    let (s, p) = capture_fixture("history-speed");
    fs::write(p.join("file"), "original").unwrap();
    assert_success(&script(&s, &p, "rm file"));
    let folder = home(&s).join("cmd/0");
    fs::create_dir(&folder).unwrap();
    let mut m: Value =
        serde_json::from_slice(&fs::read(home(&s).join("cmd/1/meta")).unwrap()).unwrap();
    m["id"] = json!(0);
    fs::write(folder.join("meta"), serde_json::to_vec(&m).unwrap()).unwrap();
    fs::write(folder.join("end"), b"{\"status\":0,\"end_ns\":1}").unwrap();
    let mut text = String::new();
    for i in 1..=70_000 {
        text.push_str(&format!("{i}\t1\t0\tnot protected\t\t\t\t0\t{{\"before\":null,\"before2\":null,\"kept\":\"\",\"message\":\"fixture\"}}\n"));
    }
    fs::write(folder.join("effects.log"), text).unwrap();
    let cold = Instant::now();
    assert_success(&run(s.saqta(&["log", "--json"])));
    note(format!(
        "70,000 effects initial import: {:?}",
        cold.elapsed()
    ));
    let db = rusqlite::Connection::open(home(&s).join("journal.db")).unwrap();
    db.execute_batch("CREATE TRIGGER no_reimport BEFORE DELETE ON effects BEGIN SELECT RAISE(FAIL,'unchanged effects reimported'); END;").unwrap();
    for args in [
        vec!["log", "--json"],
        vec!["show", "1", "--json"],
        vec!["undo", "1"],
    ] {
        let start = Instant::now();
        assert_success(&run(s.saqta(&args)));
        let elapsed = start.elapsed();
        note(format!("70,000 effects history, {}: {elapsed:?}", args[0]));
        assert!(elapsed < Duration::from_secs(2), "loose CI bound");
    }
    assert_eq!(fs::read(p.join("file")).unwrap(), b"original");
}
#[test]
fn opportunistic_gc_runs_after_output_at_most_once_per_day() {
    let (s, p) = capture_fixture("gc-opportunistic");
    assert_success(&script(&s, &p, "true"));
    fs::write(home(&s).join("gc-attempt"), b"0").unwrap();
    let start = Instant::now();
    let o = run(s.saqta(&["log", "--json"]));
    assert_success(&o);
    serde_json::from_slice::<Value>(&o.stdout).unwrap();
    note(format!(
        "log scheduling background gc: {:?}",
        start.elapsed()
    ));
    assert!(start.elapsed() < Duration::from_secs(2));
    wait_until(Duration::from_secs(5), || home(&s).join("last-gc").exists());
    let last = fs::read(home(&s).join("last-gc")).unwrap();
    for args in [
        vec!["log"],
        vec!["show", "1"],
        vec!["status"],
        vec!["undo", "1"],
    ] {
        assert_success(&run(s.saqta(&args)));
    }
    assert_eq!(fs::read(home(&s).join("last-gc")).unwrap(), last);
    let o = run(s.saqta(&["status"]));
    assert_success(&o);
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(text.contains("store size:"));
    assert!(text.contains("last gc:"));
}
#[test]
fn gc_keeps_a_newer_copy_when_an_older_retained_hard_link_was_changed() {
    let (s, p) = capture_fixture("gc-old-link");
    fs::create_dir(p.join("node_modules")).unwrap();
    fs::write(p.join("source"), b"original source version").unwrap();
    fs::hard_link(p.join("source"), p.join("node_modules/alias")).unwrap();
    let before = tree_hash(&p);
    assert_success(&script(&s, &p, "rm source"));
    assert_success(&script(&s, &p, "printf newer > node_modules/alias"));
    age(&s, 1, 2);
    age(&s, 2, 2);
    pad(&s, &p);
    // The changed pre-image keeps its group (both commands share the original
    // inode); gc still succeeds and says what it kept (docs/decisions/0041).
    let o = run(s.saqta(&["gc"]));
    assert_success(&o);
    assert!(String::from_utf8_lossy(&o.stdout).contains("pre-image changed in command 1"));
    let status = String::from_utf8(run(s.saqta(&["status"])).stdout).unwrap();
    assert!(status.contains("kept commands 1, 2"), "{status}");
    let copies = fs::read_dir(home(&s).join("q/main/2"))
        .unwrap()
        .map(|e| fs::read(e.unwrap().path()).unwrap())
        .collect::<Vec<_>>();
    assert!(copies.contains(&b"original source version".to_vec()));
    assert_success(&undo(&s, 2));
    assert_success(&undo(&s, 1));
    assert_tree(&before, &p);
}
/// A project inside a folder named like a build folder: its own files are not
/// regenerable, so their copies stay for the whole-command age, not one day.
#[test]
fn project_inside_a_build_folder_keeps_copies_past_one_day() {
    let (s, home_project) = capture_fixture("gc-build-parent");
    let p = home_project.join("build/app");
    fs::create_dir_all(&p).unwrap();
    fs::write(p.join("notes.txt"), b"person's notes\n").unwrap();
    assert_success(&script(&s, &p, "rm notes.txt"));
    pad(&s, &p);
    age(&s, 1, 2);
    let result = gc(&s, &["--older-than", "7d"]);
    assert_eq!(result["collections"], json!([]), "{result}");
    assert_success(&undo(&s, 1));
    assert_eq!(fs::read(p.join("notes.txt")).unwrap(), b"person's notes\n");
}
/// Shaped like dogfood command 202: a kept hard link whose other name is later
/// touched. Only the command that kept it is held back; an old neighbour goes.
fn changed_preimage_fixture(name: &str) -> (Sandbox, PathBuf) {
    let (s, p) = capture_fixture(name);
    fs::write(p.join("neighbour"), b"old neighbour").unwrap();
    assert_success(&script(&s, &p, "rm neighbour"));
    fs::write(p.join("object"), b"immutable object").unwrap();
    fs::hard_link(p.join("object"), p.join("tmp_obj")).unwrap();
    assert_success(&script(&s, &p, "rm tmp_obj"));
    // Git freshens an existing object by touching it through its own name.
    let mut touch = s.command("touch");
    touch.current_dir(&p).args(["-d", "2026-01-02", "object"]);
    assert_success(&run(touch));
    pad(&s, &p);
    (s, p)
}
#[test]
fn changed_preimage_keeps_only_its_group_while_an_old_neighbour_is_collected() {
    let (s, _p) = changed_preimage_fixture("gc-changed-group");
    age(&s, 1, 10);
    age(&s, 2, 3);
    let result = gc(&s, &["--older-than", "7d"]);
    let ids: Vec<_> = result["collections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_u64().unwrap())
        .collect();
    assert_eq!(ids, vec![1], "{result}");
    assert!(home(&s).join("cmd/2").exists());
    let kept = result["kept"].as_str().unwrap();
    assert!(kept.contains("kept commands 2"), "{kept}");
    assert!(kept.contains("pre-image changed in command 2"), "{kept}");
    let error: String =
        serde_json::from_slice(&fs::read(home(&s).join("last-gc-error")).unwrap()).unwrap();
    assert_eq!(error, kept);
}
#[test]
fn changed_preimage_group_goes_at_the_normal_age() {
    let (s, _p) = changed_preimage_fixture("gc-changed-age");
    age(&s, 2, 3);
    let result = gc(&s, &["--older-than", "7d"]);
    assert!(home(&s).join("cmd/2").exists(), "{result}");
    age(&s, 2, 8);
    let result = gc(&s, &["--older-than", "7d"]);
    assert!(!home(&s).join("cmd/2").exists(), "{result}");
    assert!(result["kept"].is_null(), "{result}");
    assert!(!home(&s).join("last-gc-error").exists());
}
fn stamp_days_ago(s: &Sandbox, days: u64) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    fs::write(
        home(s).join("gc-attempt"),
        serde_json::to_vec(&(now - days * 86_400_000_000_000)).unwrap(),
    )
    .unwrap();
}
/// One old command behind three newer ones, so only age protects it.
fn old_command(name: &str) -> (Sandbox, PathBuf) {
    let (s, p) = capture_fixture(name);
    fs::write(p.join("draft"), b"old draft").unwrap();
    assert_success(&script(&s, &p, "rm draft"));
    pad(&s, &p);
    age(&s, 1, 10);
    stamp_days_ago(&s, 2);
    (s, p)
}
/// A person who never runs saqta's CLI still gets the daily collection while
/// their agent works (docs/decisions/0039).
#[test]
fn agent_command_collects_an_old_command_without_cli_use() {
    let (s, p) = old_command("gc-after-command");
    let start = Instant::now();
    assert_success(&script(&s, &p, "true"));
    note(format!(
        "agent command with a due collection: {:?}",
        start.elapsed()
    ));
    wait_until(Duration::from_secs(20), || !home(&s).join("cmd/1").exists());
    // The collector records the collection just after its last deletion.
    wait_until(Duration::from_secs(20), || {
        home(&s).join("last-gc").exists()
    });
    // The day is reserved: the next command starts no second collection.
    let stamp = fs::read(home(&s).join("gc-attempt")).unwrap();
    assert_success(&script(&s, &p, "true"));
    assert_eq!(fs::read(home(&s).join("gc-attempt")).unwrap(), stamp);
}
/// Claude Code's Esc sends SIGTERM to the command's process group. The
/// collector runs in its own group, so it still finishes.
#[test]
#[cfg(debug_assertions)]
fn collector_survives_sigterm_to_the_command_group() {
    use std::os::unix::process::CommandExt;
    let (mut s, p) = old_command("gc-after-esc");
    s.env.insert("SAQTA_TEST_GC_DELAY_MS".into(), "1500".into());
    let mut c = s.exec(&["-c", "true"]);
    c.current_dir(&p).process_group(0);
    let child = c.spawn().unwrap();
    let group = child.id() as i32;
    let out = child.wait_with_output().unwrap();
    assert_success(&out);
    // The wrapper has exited; anything left in its group gets the signal.
    // kill fails when nothing is left in the group, as intended.
    let _ = std::process::Command::new("kill")
        .args(["-TERM", "--", &format!("-{group}")])
        .stderr(std::process::Stdio::null())
        .status();
    assert!(home(&s).join("cmd/1").exists(), "collector waits first");
    wait_until(Duration::from_secs(20), || !home(&s).join("cmd/1").exists());
    // It goes on writing after that deletion.
    s.wait_for_saqta(Duration::from_secs(20)).unwrap();
    assert!(home(&s).join("last-gc").exists(), "it finished its work");
}

/// A sandbox is deleted only when its background collector is done, also when
/// that starts late. Otherwise the two race, or the collector makes the
/// deleted folder again.
#[test]
fn a_sandbox_waits_for_its_background_collector() {
    let (mut s, p) = old_command("gc-outlives-command");
    let dir = s.dir.clone();
    s.env.insert("SAQTA_TEST_GC_DELAY_MS".into(), "1000".into());
    assert_success(&script(&s, &p, "true"));
    assert_eq!(s.run_markers(), [0; 0]);
    // The bound names what still runs.
    let error = s.wait_for_saqta(Duration::ZERO).unwrap_err();
    assert!(error.contains(" gc --auto --daily\"]"), "{error}");
    assert!(error.contains(dir.to_str().unwrap()), "{error}");
    assert!(home(&s).join("cmd/1").exists(), "it hasn't begun");
    // Another sandbox isn't held up.
    let other = Sandbox::new("gc-elsewhere");
    other.wait_for_saqta(Duration::ZERO).unwrap();
    drop(s);
    assert!(!dir.exists());
    std::thread::sleep(Duration::from_millis(1500));
    assert!(!dir.exists(), "nothing made it again");
}
/// A collector never runs inside a supervised process.
#[test]
fn collector_never_runs_inside_a_supervised_command() {
    let (s, p) = old_command("gc-inside");
    stamp_days_ago(&s, 0);
    assert_success(&script(
        &s,
        &p,
        "saqta gc --auto --daily; saqta exec -c true",
    ));
    std::thread::sleep(Duration::from_millis(500));
    assert!(home(&s).join("cmd/1").exists());
    assert!(!home(&s).join("last-gc").exists());
}
/// A sandbox whose temp root is a folder of its own.
#[cfg(debug_assertions)]
fn temp_fixture(name: &str) -> (Sandbox, PathBuf, PathBuf) {
    let (mut s, p) = capture_fixture(name);
    let temp = s.dir.join("tmp");
    fs::create_dir(&temp).unwrap();
    s.env
        .insert("SAQTA_TEST_TEMP_ROOT".into(), temp.clone().into_os_string());
    (s, p, temp)
}
/// pytest's basetemp in miniature: run N makes run-N, deletes run-(N-2).
#[cfg(debug_assertions)]
fn temp_run(s: &Sandbox, p: &Path, temp: &Path, n: u32, also: &str) {
    let t = temp.display();
    let old = n.saturating_sub(2);
    let text = format!(
        "mkdir {t}/run-{n} && for i in 1 2 3; do printf 'run {n} file %s\\n' $i > {t}/run-{n}/f$i; done; rm -rf {t}/run-{old}; {also}"
    );
    assert_success(&script(s, p, &text));
}
#[cfg(debug_assertions)]
fn wait_swept(s: &Sandbox, id: u64) {
    wait_until(Duration::from_secs(20), || {
        home(s).join(format!("cmd/{id}/temp-swept")).exists()
            && !home(s).join("temp-rotation-pending").exists()
    });
}
#[cfg(debug_assertions)]
fn kept_names(s: &Sandbox, id: u64) -> usize {
    fs::read_dir(home(s).join(format!("q/main/{id}"))).map_or(0, |d| d.count())
}
#[cfg(debug_assertions)]
fn set_origin(s: &Sandbox, id: u64, origin: &str) {
    let p = home(s).join(format!("cmd/{id}/meta"));
    let mut m: Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
    m["origin"] = json!(origin);
    fs::write(p, serde_json::to_vec(&m).unwrap()).unwrap();
}
/// Copies of files an earlier agent command created under the temp root go
/// early, in every command but the newest; other copies stay.
#[test]
#[cfg(debug_assertions)]
fn temp_rotation_expires_only_copies_of_journaled_creations() {
    let (s, p, temp) = temp_fixture("rotation-basic");
    fs::write(temp.join("by-hand.txt"), b"made outside Saqta").unwrap();
    temp_run(&s, &p, &temp, 1, "true");
    temp_run(&s, &p, &temp, 2, "true");
    temp_run(
        &s,
        &p,
        &temp,
        3,
        &format!("rm {}/by-hand.txt", temp.display()),
    );
    assert_eq!(kept_names(&s, 3), 4, "run-1's three files and by-hand.txt");
    temp_run(&s, &p, &temp, 4, "true");
    wait_swept(&s, 3);
    assert_eq!(kept_names(&s, 3), 1, "only by-hand.txt stays");
    assert_eq!(kept_names(&s, 4), 3, "the newest run keeps its copies");
    let shown = shown(&s, 3);
    let effects = shown["effects"].as_array().unwrap();
    let early: Vec<_> = effects
        .iter()
        .filter(|e| e["note"]["message"] == "expired early (temp rotation)")
        .collect();
    assert_eq!(early.len(), 3, "{shown}");
    assert!(
        effects.iter().any(|e| {
            e["path"].as_str().unwrap().ends_with("by-hand.txt") && e["op"] == "delete"
        })
    );
}
/// F3: a command whose supervisor died takes part in rotation once none of
/// its processes is left: its copies expire, and what it created counts.
#[test]
#[cfg(debug_assertions)]
fn temp_rotation_includes_a_dead_command() {
    let (s, p, temp) = temp_fixture("rotation-dead");
    let t = temp.display();
    assert_success(&script(&s, &p, &format!("echo one > {t}/one; true")));
    let text = format!(
        "exec >/dev/null 2>&1; rm {t}/one; echo two > {t}/two; sleep 0.05; echo later > {t}/later; echo up > up; i=0; while [ ! -e release ] && [ $i -lt 3000 ]; do i=$((i+1)); sleep 0.02; done"
    );
    let mut c = s.exec(&["-c", &text]);
    c.current_dir(&p);
    let running = Running::spawn(c, None);
    wait_until(Duration::from_secs(5), || {
        s.run_markers().len() == 1 && fs::metadata(p.join("up")).is_ok_and(|m| m.len() > 0)
    });
    signal(s.run_markers()[0], libc::SIGKILL);
    assert!(!running.output().status.success());
    fs::write(p.join("release"), b"").unwrap();
    let log = fs::read_to_string(home(&s).join("cmd/2/effects.log")).unwrap();
    wait_until(Duration::from_secs(5), || {
        log.lines().all(|l| {
            !Path::new("/proc")
                .join(l.split('\t').nth(2).unwrap())
                .exists()
        })
    });
    // Saqta learns what the command left when it first reads the dead record.
    assert_eq!(shown(&s, 2)["status"], "incomplete");
    assert_eq!(kept_names(&s, 2), 1);
    assert_success(&script(&s, &p, &format!("rm {t}/two")));
    assert_success(&script(&s, &p, &format!("echo four > {t}/four")));
    wait_swept(&s, 3);
    assert_eq!(kept_names(&s, 2), 0, "the dead command's copy of `one`");
    assert_eq!(kept_names(&s, 3), 0, "a copy of what the dead command made");
}
/// Rotation's expiry is labelled in show and undo and isn't a gap.
#[test]
#[cfg(debug_assertions)]
fn rotated_copies_show_as_expired_early_not_as_gaps() {
    let (s, p, temp) = temp_fixture("rotation-labels");
    for n in 1..=4 {
        temp_run(&s, &p, &temp, n, "true");
    }
    wait_swept(&s, 3);
    let log: Value = serde_json::from_slice(&run(s.saqta(&["log", "--json"])).stdout).unwrap();
    let three = log
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == 3)
        .unwrap();
    assert_eq!(three["counts"]["not_protected"], 0, "{three}");
    let text = String::from_utf8(run(s.saqta(&["show", "3"])).stdout).unwrap();
    assert!(text.contains("expired early (temp rotation)"), "{text}");
    fs::remove_dir_all(temp.join("run-4")).unwrap();
    let o = run(s.saqta(&["undo", "4", "--force"]));
    assert_success(&o);
    let o = run(s.saqta(&["undo", "3", "--force"]));
    assert_success(&o);
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("expired early (temp rotation)"), "{out}");
    assert!(!out.contains("not protected"), "{out}");
}
/// ADR 0027: a file moved into the temp root from outside keeps its copy.
#[test]
#[cfg(debug_assertions)]
fn file_moved_into_temp_root_stays_undoable() {
    let (s, p, temp) = temp_fixture("rotation-moved-in");
    fs::write(p.join("notes.txt"), b"person's notes").unwrap();
    let t = temp.display();
    assert_success(&script(&s, &p, &format!("mv notes.txt {t}/notes.txt")));
    temp_run(&s, &p, &temp, 1, &format!("rm {t}/notes.txt"));
    temp_run(&s, &p, &temp, 2, "true");
    temp_run(&s, &p, &temp, 3, "true");
    wait_swept(&s, 2);
    assert_eq!(kept_names(&s, 2), 1);
    for id in [4, 3, 2, 1] {
        assert_success(&run(s.saqta(&["undo", &id.to_string(), "--force"])));
    }
    assert_eq!(fs::read(p.join("notes.txt")).unwrap(), b"person's notes");
}
/// A temp file Saqta never saw created, or one a person's own command
/// created, keeps the normal one-day retention.
#[test]
#[cfg(debug_assertions)]
fn person_made_temp_file_keeps_one_day_retention() {
    let (s, p, temp) = temp_fixture("rotation-person");
    let t = temp.display();
    fs::write(temp.join("by-hand.txt"), b"made outside Saqta").unwrap();
    assert_success(&script(&s, &p, &format!("printf typed > {t}/typed.txt")));
    set_origin(&s, 1, "person");
    temp_run(
        &s,
        &p,
        &temp,
        1,
        &format!("rm {t}/by-hand.txt {t}/typed.txt"),
    );
    temp_run(&s, &p, &temp, 2, "true");
    wait_swept(&s, 2);
    assert_eq!(kept_names(&s, 2), 2, "both copies stay");
    pad(&s, &p);
    age(&s, 2, 2);
    let result = gc(&s, &["--older-than", "7d"]);
    let item = result["collections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == 2)
        .cloned()
        .unwrap_or_default();
    assert_eq!(item["kind"], "regenerable", "{result}");
    assert_eq!(kept_names(&s, 2), 0);
}
/// A command held by R4 (a deleted .env), with rules on and release allowed
/// without a terminal.
fn held_command(name: &str) -> (Sandbox, PathBuf) {
    let (mut s, p) = capture_fixture(name);
    s.env.remove(OsStr::new("SAQTA_RULES"));
    let config = PathBuf::from(&s.env[OsStr::new("HOME")]).join(".config/saqta");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        "release_without_terminal = true\n",
    )
    .unwrap();
    fs::write(p.join(".env"), "SECRET=1\n").unwrap();
    let o = script(&s, &p, "rm .env");
    assert_eq!(
        o.status.code(),
        Some(77),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    (s, p)
}
/// F8: a dismissed hold ages out with its command.
#[test]
fn dismissed_hold_ages_out_with_its_command() {
    let (s, p) = held_command("gc-dismissed-hold");
    assert_success(&run(s.saqta(&["dismiss", "1"])));
    pad(&s, &p);
    age(&s, 1, 10);
    gc(&s, &["--older-than", "7d"]);
    assert!(!home(&s).join("cmd/1").exists());
    assert!(!home(&s).join("holds/1").exists());
}
/// F8: a released hold stays while its release command can be undone, and
/// goes at the next collection after that command ages out.
#[test]
fn released_hold_ages_out_after_its_release_command() {
    let (s, p) = held_command("gc-released-hold");
    assert_success(&run(s.saqta(&["release", "1"])));
    assert!(home(&s).join("cmd/2").exists(), "release is command 2");
    pad(&s, &p);
    age(&s, 1, 10);
    age(&s, 2, 10);
    gc(&s, &["--older-than", "7d"]);
    assert!(!home(&s).join("cmd/2").exists());
    assert!(
        home(&s).join("holds/1").exists(),
        "kept while release 2 existed"
    );
    gc(&s, &["--older-than", "7d"]);
    assert!(!home(&s).join("cmd/1").exists());
    assert!(!home(&s).join("holds/1").exists());
}
/// An open hold keeps its command however old it is, by design.
#[test]
fn open_hold_keeps_its_command_past_the_age_limit() {
    let (s, p) = held_command("gc-open-hold");
    pad(&s, &p);
    age(&s, 1, 30);
    gc(&s, &["--older-than", "7d"]);
    assert!(home(&s).join("cmd/1").exists());
    assert!(home(&s).join("holds/1").exists());
}
