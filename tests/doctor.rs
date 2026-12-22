mod common;
use common::*;
use std::{
    ffi::OsStr,
    fs,
    os::unix::{fs::PermissionsExt, process::ExitStatusExt},
    path::{Path, PathBuf},
};

fn doctor(s: &Sandbox) -> serde_json::Value {
    let mut command = s.command(BIN);
    command.args(["doctor", "--json"]);
    let o = run(command);
    assert_success(&o);
    serde_json::from_slice(&o.stdout).unwrap()
}
fn home_check(value: &serde_json::Value) -> &serde_json::Value {
    value["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "SAQTA_HOME")
        .unwrap()
}
#[test]
fn doctor_json_reports_functional_probe_and_setuid_note() {
    let s = Sandbox::new("doctor_json_reports_functional_probe_and_setuid_note");
    let obj = doctor(&s);
    assert!(
        obj["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "functional probe" && c["status"] == "ok")
    );
    assert!(obj["note"].as_str().unwrap().contains("no_new_privs"));
}
/// `saqta doctor | head -1`: like other tools, doctor ends without a word
/// when its reader is gone.
#[test]
fn doctor_is_silent_when_its_reader_is_gone() {
    let s = Sandbox::new("doctor_is_silent_when_its_reader_is_gone");
    for args in [&["doctor"][..], &["doctor", "--json"]] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let o = s.saqta(args).stdout(writer).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&o.stderr), "", "{args:?}");
        assert_eq!(o.status.signal(), Some(libc::SIGPIPE), "{args:?}");
    }
}
#[test]
fn doctor_shows_filesystem_name_and_free_gib() {
    let s = Sandbox::new("doctor_shows_filesystem_name_and_free_gib");
    let obj = doctor(&s);
    let advice = home_check(&obj)["advice"].as_str().unwrap();
    assert!(advice.contains(" GiB free;"), "{advice}");
    assert!(
        ["ext4", "btrfs", "xfs", "tmpfs", "9p", "overlayfs", "0x"]
            .iter()
            .any(|name| advice.contains(&format!("filesystem {name}"))),
        "{advice}"
    );
    let kind = advice
        .split("filesystem ")
        .nth(1)
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    assert!(
        ["ext4", "btrfs", "xfs", "tmpfs", "9p", "overlayfs"].contains(&kind)
            || kind.starts_with("0x"),
        "{advice}"
    );
    assert!(advice.contains("same filesystem: true"));
}
#[test]
fn existing_home_permissions_are_preserved_and_doctor_warns() {
    let mut s = Sandbox::new("existing_home_permissions_are_preserved_and_doctor_warns");
    // Model SAQTA_HOME=$HOME using only this test's isolated home directory.
    let home = s.env[OsStr::new("HOME")].clone();
    s.env.insert("SAQTA_HOME".into(), home.clone());
    for mode in [0o744, 0o722, 0o700, 0o750, 0o720, 0o704, 0o702, 0o755] {
        fs::set_permissions(Path::new(&home), fs::Permissions::from_mode(mode)).unwrap();
        assert_success(&s.run(&["--", "true"]));
        assert_eq!(
            fs::metadata(&home).unwrap().permissions().mode() & 0o777,
            mode
        );
        let obj = doctor(&s);
        let check = home_check(&obj);
        assert_eq!(check["status"], if mode == 0o700 { "ok" } else { "warn" });
        assert_eq!(
            check["advice"]
                .as_str()
                .unwrap()
                .contains("readable or writable by group or others"),
            mode != 0o700
        );
        assert_eq!(
            fs::metadata(&home).unwrap().permissions().mode() & 0o777,
            mode
        );
    }
}
#[test]
fn newly_created_home_is_private() {
    let mut s = Sandbox::new("newly_created_home_is_private");
    let home = s.dir.join("new/home");
    s.env
        .insert("SAQTA_HOME".into(), home.clone().into_os_string());
    assert_success(&s.run(&["--", "true"]));
    assert_eq!(
        fs::metadata(&home).unwrap().permissions().mode() & 0o777,
        0o700
    );
}
#[test]
fn home_falls_back_to_xdg_then_home() {
    let mut s = Sandbox::new("home_falls_back_to_xdg_then_home");
    s.env.remove(OsStr::new("SAQTA_HOME"));
    let xdg = Path::new(&s.env[OsStr::new("XDG_DATA_HOME")]).join("saqta");
    assert_success(&s.run(&["--", "true"]));
    assert!(xdg.is_dir());
    s.env.remove(OsStr::new("XDG_DATA_HOME"));
    let home = Path::new(&s.env[OsStr::new("HOME")]).join(".local/share/saqta");
    assert_success(&s.run(&["--", "true"]));
    assert!(home.is_dir());
}
#[test]
fn cli_help_describes_commands_and_arguments() {
    let s = Sandbox::new("cli_help_describes_commands_and_arguments");
    for args in [
        vec!["--help"],
        vec!["exec", "--help"],
        vec!["doctor", "--help"],
    ] {
        let mut command = s.command(BIN);
        command.args(&args);
        let o = run(command);
        assert_success(&o);
        let help = String::from_utf8(o.stdout).unwrap();
        match args[0] {
            "exec" => {
                for description in [
                    "Run a shell string",
                    "Shell for -c",
                    "Run STRING",
                    "Program and arguments",
                ] {
                    assert!(help.contains(description), "{help}");
                }
            }
            "doctor" => {
                assert!(help.contains("Check whether"));
                assert!(help.contains("Print checks and advice as JSON"));
            }
            _ => {
                assert!(help.contains("Run coding agent commands"));
                assert!(help.contains("Check whether"));
                assert!(help.contains("Run a shell string"));
            }
        }
    }
    let mut command = s.command(BIN);
    command.arg("--version");
    let o = run(command);
    assert_success(&o);
    assert_eq!(
        String::from_utf8_lossy(&o.stdout),
        format!("saqta {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn supervised_doctor_reports_info_without_store_write_attempts() {
    let (s, p) = capture_fixture("doctor-supervised");
    let mut c = s.exec(&["--", BIN, "doctor", "--json"]);
    c.current_dir(&p);
    let o = run(c);
    assert_success(&o);
    let value: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let checks = value["checks"].as_array().unwrap();
    assert!(checks.iter().any(|c| c["name"] == "functional probe"
        && c["status"] == "info"
        && c["advice"].as_str().unwrap().contains("already supervised")));
    assert!(
        checks
            .iter()
            .any(|c| c["name"] == "SAQTA_HOME" && c["status"] == "info")
    );
    let r = shown(&s, last_id(&s));
    assert!(
        !r["effects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["op"] == "blocked")
    );
}

fn check<'a>(value: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
    value["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
}
fn program(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}
/// Doctor's text output and exit code, with `folders` as the whole PATH.
fn doctor_text(s: &Sandbox, folders: &[&Path]) -> (Option<i32>, String) {
    let mut c = s.saqta(&["doctor"]);
    c.env("PATH", std::env::join_paths(folders).unwrap());
    let o = run(c);
    (
        o.status.code(),
        String::from_utf8_lossy(&o.stdout).into_owned(),
    )
}

#[test]
fn doctor_starts_with_the_version() {
    let s = Sandbox::new("doctor-version");
    let (code, text) = doctor_text(&s, &[Path::new("/usr/bin")]);
    assert_eq!(code, Some(0), "{text}");
    let first = format!("ok: Saqta: version {}", env!("CARGO_PKG_VERSION"));
    assert_eq!(text.lines().next(), Some(first.as_str()));
    assert_eq!(doctor(&s)["checks"][0]["name"], "Saqta");
}

#[test]
fn doctor_warns_when_path_finds_another_saqta() {
    let s = Sandbox::new("doctor-path");
    let ours = Path::new(BIN).parent().unwrap();
    let other = s.dir.join("cargo-bin");
    program(&other.join("saqta"), "#!/bin/sh\necho 'saqta 0.0.1'\n");
    // A folder and a file that can't run are no saqta.
    let odd = s.dir.join("odd");
    fs::create_dir_all(odd.join("saqta")).unwrap();
    let line = |folders: &[&Path]| {
        let (code, text) = doctor_text(&s, folders);
        assert_eq!(code, Some(0), "{text}");
        text.lines()
            .find(|l| l.contains(": PATH: "))
            .unwrap()
            .to_owned()
    };
    assert_eq!(
        line(&[&other, ours]),
        format!(
            "warn: PATH: saqta runs {}, not this binary, {BIN}; remove the one you don't use, or put this one's folder first on your PATH",
            other.join("saqta").display()
        )
    );
    assert_eq!(
        line(&[&odd, ours, &other]),
        "ok: PATH: saqta runs this binary"
    );
    // A link to this binary is this binary.
    let links = s.dir.join("links");
    fs::create_dir(&links).unwrap();
    std::os::unix::fs::symlink(BIN, links.join("saqta")).unwrap();
    assert_eq!(line(&[&links, &other]), "ok: PATH: saqta runs this binary");
    assert_eq!(
        line(&[&odd]),
        format!("info: PATH: no saqta on this PATH; this binary is {BIN}")
    );
}

/// The version is shown, never judged. A claude that doesn't answer costs a
/// bounded wait, and a missing one nothing.
#[test]
fn doctor_shows_the_claude_code_version() {
    let s = Sandbox::new("doctor-claude");
    let bin = s.dir.join("claude-bin");
    let claude = |text: &str| {
        program(&bin.join("claude"), text);
        let started = std::time::Instant::now();
        let (code, text) = doctor_text(&s, &[&bin, Path::new("/usr/bin"), Path::new("/bin")]);
        assert_eq!(code, Some(0), "{text}");
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
        text.lines()
            .find(|l| l.contains(": claude: "))
            .map(str::to_owned)
    };
    assert_eq!(
        claude("#!/bin/sh\n[ \"$1\" = --version ] && echo '99.0.0 (Claude Code)'\n").as_deref(),
        Some("ok: claude: 99.0.0 (Claude Code)")
    );
    assert_eq!(
        claude("#!/bin/sh\nexit 3\n").as_deref(),
        Some("warn: claude: version unknown: it doesn't answer")
    );
    let slow = format!("#!/bin/sh\nexec sleep 61 # {}\n", s.tag);
    assert_eq!(
        claude(&slow).as_deref(),
        Some("warn: claude: version unknown: it doesn't answer in time")
    );
    fs::remove_file(bin.join("claude")).unwrap();
    let (_, text) = doctor_text(&s, &[&bin]);
    assert!(!text.contains(": claude: "), "{text}");
}

/// Only the last week counts, and nothing in the line says what or where.
#[test]
fn doctor_counts_unrecognized_claude_commands_without_paths() {
    let s = Sandbox::new("doctor-unclaimed");
    let logs = Path::new(&s.env[OsStr::new("SAQTA_HOME")]).join("logs");
    fs::create_dir(&logs).unwrap();
    let day = 86_400_000_000_000u64;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    let line = |age: u64, reason: &str| format!("{} {reason}\n", now - age);
    let marker = "claude hook: unclaimed marker /secret-place/claude/pending/x.json";
    let old = [
        line(8 * day, marker),
        line(day, "claude hook: input larger than 64 MiB; not read"),
        "not a log line\n\u{fffd}\n".into(),
    ]
    .concat();
    fs::write(logs.join("hook.log"), &old).unwrap();
    assert!(check(&doctor(&s), "Claude Code commands").is_none());
    let recent = [old, line(6 * day, marker), line(0, marker)].concat();
    fs::write(logs.join("hook.log"), recent).unwrap();
    let value = doctor(&s);
    let found = check(&value, "Claude Code commands").unwrap();
    assert_eq!(found["status"], "warn");
    assert_eq!(
        found["advice"],
        "Saqta didn't recognize 2 of Claude's commands in the last 7 days. Claude Code may now run commands in a way this Saqta doesn't know: update Saqta, or report it with the output of saqta stats"
    );
}

#[test]
fn doctor_fails_on_another_filesystem_than_the_store() {
    let s = Sandbox::new("doctor-filesystem");
    let supervised: &[&str] = &["exec", "--", BIN, "doctor"];
    for args in [&["doctor"][..], supervised] {
        let mut c = s.saqta(args);
        c.env("SAQTA_TEST_OTHER_FILESYSTEM", &s.dir);
        let o = run(c);
        assert_eq!(o.status.code(), Some(1), "{args:?}");
        let text = String::from_utf8_lossy(&o.stdout).into_owned();
        let line = text.lines().find(|l| l.contains(": SAQTA_HOME: ")).unwrap();
        assert!(line.starts_with("fail: "), "{line}");
        assert!(
            line.contains("; same filesystem: false") && line.ends_with(
                ". Undo across filesystems isn't safe yet: a file with two names can end up only in the store (planned for a later version). Keep projects under ~ (in WSL, not under /mnt/c)."
            ),
            "{line}"
        );
    }
}

/// Doctor's settings check in `project`: status and advice. A warning alone
/// never makes doctor fail.
fn settings_check(s: &Sandbox, project: &Path) -> (String, String) {
    let mut c = s.saqta(&["doctor", "--json"]);
    c.current_dir(project);
    let o = run(c);
    assert_success(&o);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let c = check(&v, "settings").unwrap();
    let text = |key: &str| c[key].as_str().unwrap().to_owned();
    // The text form has the same line.
    let mut text_form = s.saqta(&["doctor"]);
    text_form.current_dir(project);
    let o = run(text_form);
    let line = format!("{}: settings: {}", text("status"), text("advice"));
    assert!(
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .any(|l| l == line),
        "{line}"
    );
    (text("status"), text("advice"))
}

#[test]
fn doctor_says_which_settings_are_in_effect() {
    let (s, p) = capture_fixture("doctor-settings");
    init_project(&s, &p);
    let folder = PathBuf::from(&s.env[OsStr::new("HOME")]).join(".config/saqta");
    fs::create_dir_all(&folder).unwrap();
    let (own, project) = (folder.join("config.toml"), p.join(".saqta.toml"));
    let (a, b) = (own.display(), project.display());
    let inside = p.join("src");
    fs::create_dir(&inside).unwrap();
    // Each case: config.toml, .saqta.toml, status, advice.
    let cases: [(Option<&str>, Option<&str>, &str, String); 16] = [
        (
            None,
            None,
            "ok",
            "no settings files; the defaults apply".into(),
        ),
        (Some("max_files = 500\n"), None, "ok", format!("from {a}")),
        (None, Some("max_files = 100\n"), "ok", format!("from {b}")),
        (
            Some("release_without_terminal = true\n"),
            Some(""),
            "ok",
            format!("from {a} and {b}"),
        ),
        // Ignored: the other file and the defaults still apply.
        (
            Some("max_files = \"500\"\n"),
            None,
            "warn",
            format!(
                "Saqta ignores all of {a}: invalid Saqta setting max_files; the defaults still apply"
            ),
        ),
        (
            Some("max_files = 500\n"),
            Some("precious = \"*.csv\"\n"),
            "warn",
            format!(
                "Saqta ignores all of {b}: invalid Saqta setting precious; {a} and the defaults still apply"
            ),
        ),
        (
            Some("max_files = -1\n"),
            Some("max_bytes = 1.5\n"),
            "warn",
            format!(
                "Saqta ignores all of {a}: invalid Saqta setting max_files; the defaults still apply. Saqta ignores all of {b}: invalid Saqta setting max_bytes; the defaults still apply"
            ),
        ),
        // Unknown keys: the rest of the file is in effect.
        (
            Some("max_file = 500\n"),
            None,
            "warn",
            format!("{a} has a setting Saqta doesn't know: max_file"),
        ),
        (
            None,
            Some("max_file = 500\nmax_files = 100\n[more]\nx = 1\n"),
            "warn",
            format!("{b} has settings Saqta doesn't know: max_file, more"),
        ),
        (
            Some("max_files = \"500\"\n"),
            Some("max_file = 5\n"),
            "warn",
            format!(
                "Saqta ignores all of {a}: invalid Saqta setting max_files; {b} and the defaults still apply. {b} has a setting Saqta doesn't know: max_file"
            ),
        ),
        (
            None,
            Some("release_without_terminal = true\n"),
            "warn",
            format!(
                "release_without_terminal in {b} has no effect: only your own config.toml can set it"
            ),
        ),
        // A project's file can't loosen a rule. Each such setting is named.
        (
            None,
            Some("max_files = 500\nmax_untracked = 0\n"),
            "warn",
            format!(
                "max_files in {b} has no effect: a project's file can only lower a limit, and this one is already 200; to raise it, set it in your own config.toml"
            ),
        ),
        (
            Some("max_bytes = 10\nmax_irreplaceable = 5\nmax_untracked = 1\n"),
            Some("max_bytes = 11\nmax_irreplaceable = 6\nmax_untracked = 2\n"),
            "warn",
            [("max_bytes", 10), ("max_irreplaceable", 5), ("max_untracked", 1)]
                .map(|(key, own)| {
                    format!(
                        "{key} in {b} has no effect: a project's file can only lower a limit, and this one is already {own}; to raise it, set it in your own config.toml"
                    )
                })
                .join(". "),
        ),
        (
            None,
            Some("precious_exclude = [\"*\"]\n"),
            "warn",
            format!(
                "precious_exclude in {b} has no effect: a project's file can only add precious files; set it in your own config.toml"
            ),
        ),
        // Nothing is lost here, so there is nothing to say.
        (
            None,
            Some("max_files = 200\nprecious_exclude = []\n"),
            "ok",
            format!("from {b}"),
        ),
        (
            Some("max_files = 500\n"),
            Some("max_files = 500\n"),
            "ok",
            format!("from {a} and {b}"),
        ),
    ];
    for (own_text, project_text, status, advice) in cases {
        for (file, text) in [(&own, own_text), (&project, project_text)] {
            let _ = fs::remove_file(file);
            if let Some(text) = text {
                fs::write(file, text).unwrap();
            }
        }
        for place in [&p, &inside] {
            assert_eq!(
                settings_check(&s, place),
                (status.to_owned(), advice.clone()),
                "{own_text:?} {project_text:?}"
            );
        }
    }
}

/// Every `.saqta.toml` from the project's root to the folder doctor runs in.
#[test]
fn doctor_names_every_project_settings_file() {
    let (s, p) = capture_fixture("doctor-settings-several");
    init_project(&s, &p);
    let own = PathBuf::from(&s.env[OsStr::new("HOME")]).join(".config/saqta/config.toml");
    let inside = p.join("src/app");
    for folder in [own.parent().unwrap(), &inside] {
        fs::create_dir_all(folder).unwrap();
    }
    let files = [
        p.join(".saqta.toml"),
        p.join("src/.saqta.toml"),
        inside.join(".saqta.toml"),
    ];
    for file in files.iter().chain([&own]) {
        fs::write(file, "max_files = 100\n").unwrap();
    }
    let [a, b, c] = files.each_ref().map(|p| p.display());
    let own = own.display();
    assert_eq!(
        settings_check(&s, &p),
        ("ok".into(), format!("from {own} and {a}"))
    );
    assert_eq!(
        settings_check(&s, &inside),
        ("ok".into(), format!("from {own}, {a}, {b} and {c}"))
    );
    // One is ignored whole, one has a setting without effect.
    fs::write(&files[1], "max_files = \"1\"\n").unwrap();
    fs::write(&files[2], "max_files = 101\n").unwrap();
    assert_eq!(
        settings_check(&s, &inside),
        (
            "warn".into(),
            format!(
                "Saqta ignores all of {b}: invalid Saqta setting max_files; {own}, {a}, {c} and the defaults still apply. max_files in {c} has no effect: a project's file can only lower a limit, and this one is already 100; to raise it, set it in your own config.toml"
            )
        )
    );
}

#[test]
fn doctor_puts_a_toml_error_on_one_line() {
    let (s, p) = capture_fixture("doctor-settings-toml");
    init_project(&s, &p);
    let file = p.join(".saqta.toml");
    fs::write(&file, "# mine\nmax_files 500\n").unwrap();
    let (status, advice) = settings_check(&s, &p);
    assert_eq!(status, "warn");
    let start = format!(
        "Saqta ignores all of {}: TOML parse error at line 2, column ",
        file.display()
    );
    assert!(advice.starts_with(&start), "{advice}");
    assert!(advice.ends_with("; the defaults still apply"), "{advice}");
    note(advice);
    fs::remove_file(&file).unwrap();
    // Not a file at all.
    fs::create_dir(&file).unwrap();
    let (status, advice) = settings_check(&s, &p);
    assert_eq!(status, "warn", "{advice}");
    assert!(advice.contains("must be a regular file"), "{advice}");
}
