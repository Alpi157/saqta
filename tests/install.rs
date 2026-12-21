// scripts/install.sh and scripts/release.sh. The release files come from
// `release.sh package`, so these tests install what the workflow attaches.
// Nothing here uses the network: releases are local folders, and curl and
// wget are stand-ins.
mod common;
use common::*;
use std::{
    ffi::OsStr,
    fs,
    io::Read,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output},
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn binary_name(version: &str) -> String {
    format!("saqta-{version}-x86_64-linux-gnu")
}
fn script(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("scripts")
        .join(name)
}
fn write_program(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}
fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}
fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

struct Machine {
    s: Sandbox,
    /// The release files.
    release: PathBuf,
    /// Everything on the installer's PATH: the tools it may use, no more.
    tools: PathBuf,
}

impl Machine {
    fn new(name: &str) -> Self {
        let s = Sandbox::new(name);
        let release = s.dir.join("release");
        let mut package = s.command(script("release.sh"));
        package.arg("package").arg(BIN).arg(&release);
        assert_success(&run(package));
        let tools = s.dir.join("tools");
        fs::create_dir(&tools).unwrap();
        fs::create_dir(s.dir.join("tmp")).unwrap();
        // What the script says it needs: coreutils and sha256sum.
        for tool in [
            "uname",
            "mktemp",
            "mkdir",
            "rmdir",
            "rm",
            "cp",
            "mv",
            "chmod",
            "cat",
            "head",
            "sha256sum",
        ] {
            let real = ["/usr/bin", "/bin"]
                .iter()
                .map(|dir| Path::new(dir).join(tool))
                .find(|p| p.exists())
                .unwrap_or_else(|| panic!("no {tool}"));
            symlink(real, tools.join(tool)).unwrap();
        }
        Self { s, release, tools }
    }
    fn home(&self) -> PathBuf {
        PathBuf::from(&self.s.env[OsStr::new("HOME")])
    }
    fn installed(&self) -> PathBuf {
        self.home().join(".local/bin/saqta")
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut c = self.s.command("/bin/sh");
        c.arg(self.release.join("install.sh"))
            .args(args)
            .env("PATH", &self.tools)
            .env("SHELL", "/bin/bash")
            .env("TMPDIR", self.s.dir.join("tmp"))
            .env("SAQTA_RELEASE_FROM", &self.release);
        c
    }
    fn install(&self) -> Output {
        run(self.command(&[]))
    }
    /// Replace the release's binary with a shell script, with a right checksum.
    fn fake_release(&self, version: &str, text: &str) {
        let name = binary_name(version);
        write_program(&self.release.join(&name), text);
        let mut sum = self.s.command("sha256sum");
        sum.arg(&name).current_dir(&self.release);
        let o = run(sum);
        assert_success(&o);
        fs::write(self.release.join("SHA256SUMS"), o.stdout).unwrap();
    }
    fn assert_refused(&self, o: &Output, sentence: &str) {
        assert_eq!(o.status.code(), Some(1), "{}{}", out(o), err(o));
        assert_eq!(err(o).lines().last(), Some(sentence), "{}", err(o));
        self.assert_no_leftovers();
    }
    fn assert_no_leftovers(&self) {
        let left: Vec<_> = fs::read_dir(self.s.dir.join("tmp")).unwrap().collect();
        assert!(left.is_empty(), "{left:?}");
        if let Ok(folder) = fs::read_dir(self.home().join(".local/bin")) {
            for entry in folder {
                assert_eq!(entry.unwrap().file_name(), "saqta");
            }
        }
    }
}

fn fake_saqta(version: &str) -> String {
    format!(
        "#!/bin/sh\ncase $1 in\n--version) echo 'saqta {version}' ;;\ndoctor) echo 'ok: fake doctor' ;;\nesac\n"
    )
}

#[test]
fn install_from_a_local_release_folder() {
    let m = Machine::new("install-local");
    let o = m.install();
    assert_success(&o);
    let text = out(&o);
    assert_eq!(fs::read(m.installed()).unwrap(), fs::read(BIN).unwrap());
    assert_eq!(
        fs::metadata(m.installed()).unwrap().permissions().mode() & 0o777,
        0o755
    );
    let line = format!("Installed {} {VERSION}", m.installed().display());
    assert!(text.lines().any(|l| l == line), "{text}");
    // The installed saqta's own doctor ran, then the next steps.
    let doctor = text.find("ok: functional probe").expect(&text);
    let next = text.find("Next:").expect(&text);
    assert!(doctor < next, "{text}");
    for step in [
        "run: saqta init",
        "restart Claude Code there",
        "ask Claude to run saqta doctor",
    ] {
        assert!(text[next..].contains(step), "{text}");
    }
    m.assert_no_leftovers();
    // Nothing else in HOME: the store is where SAQTA_HOME says.
    let home: Vec<_> = fs::read_dir(m.home())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(home, [".local"]);
    // Running it again is fine.
    let again = m.install();
    assert_success(&again);
    assert!(out(&again).contains(&line), "{}", out(&again));
}

#[test]
fn install_dir_can_be_chosen() {
    let m = Machine::new("install-dir");
    let folder = m.s.dir.join("a folder/bin");
    let mut c = m.command(&[]);
    c.env("SAQTA_INSTALL_DIR", &folder);
    let o = run(c);
    assert_success(&o);
    assert_eq!(
        fs::read(folder.join("saqta")).unwrap(),
        fs::read(BIN).unwrap()
    );
    assert!(!m.home().join(".local").exists());
    // It isn't ~/.local/bin, so no ~/.profile adds it.
    let line = format!("  export PATH=\"{}:$PATH\"", folder.display());
    assert!(out(&o).lines().any(|l| l == line), "{}", out(&o));
}

#[test]
fn a_wrong_checksum_installs_nothing() {
    let m = Machine::new("install-checksum");
    let name = binary_name(VERSION);
    let mut bytes = fs::read(m.release.join(&name)).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(m.release.join(&name), &bytes).unwrap();
    let sentence = format!(
        "saqta install: the downloaded {name} doesn't match its checksum in SHA256SUMS; nothing was installed."
    );
    m.assert_refused(&m.install(), &sentence);
    assert!(!m.home().join(".local").exists());

    // An installed saqta stays as it is.
    fs::create_dir_all(m.home().join(".local/bin")).unwrap();
    write_program(&m.installed(), &fake_saqta("0.0.1"));
    m.assert_refused(&m.install(), &sentence);
    assert_eq!(
        fs::read_to_string(m.installed()).unwrap(),
        fake_saqta("0.0.1")
    );

    // A list without this file, and a file that isn't there.
    fs::write(m.release.join("SHA256SUMS"), "0000  something-else\n").unwrap();
    m.assert_refused(
        &m.install(),
        &format!("saqta install: SHA256SUMS doesn't list {name}; nothing was installed."),
    );
    fs::remove_file(m.release.join(&name)).unwrap();
    m.assert_refused(
        &m.install(),
        &format!(
            "saqta install: can't get {name} from {}; nothing was installed.",
            m.release.display()
        ),
    );
}

#[test]
fn a_binary_that_does_not_run_installs_nothing() {
    let m = Machine::new("install-broken");
    m.fake_release(
        VERSION,
        "#!/bin/sh\necho \"saqta: /lib/x86_64-linux-gnu/libc.so.6: version \\`GLIBC_2.34' not found (required by saqta)\" >&2\nexit 1\n",
    );
    m.assert_refused(
        &m.install(),
        "saqta install: Saqta needs Ubuntu 22.04 or newer; nothing was installed.",
    );
    m.fake_release(VERSION, "#!/bin/sh\necho 'no such device' >&2\nexit 1\n");
    m.assert_refused(
        &m.install(),
        "saqta install: the downloaded saqta doesn't run on this machine (no such device); nothing was installed.",
    );
    m.fake_release(VERSION, &fake_saqta("0.0.1"));
    m.assert_refused(
        &m.install(),
        &format!("saqta install: the downloaded file says it is \"saqta 0.0.1\", not saqta {VERSION}; nothing was installed."),
    );
    assert!(!m.home().join(".local").exists());
}

#[test]
fn another_system_is_refused() {
    let m = Machine::new("install-system");
    fs::remove_file(m.tools.join("uname")).unwrap();
    for (system, machine) in [("Darwin", "arm64"), ("Linux", "aarch64")] {
        write_program(
            &m.tools.join("uname"),
            &format!("#!/bin/sh\ncase $1 in -s) echo {system} ;; -m) echo {machine} ;; esac\n"),
        );
        m.assert_refused(
            &m.install(),
            &format!("saqta install: Saqta runs on Linux x86_64 only, and this is {system} {machine}; nothing was installed."),
        );
    }
    assert!(!m.home().join(".local").exists());
}

/// An upgrade renames a new file over the old one: the old inode, which a
/// running saqta has open, never changes. A supervised command that started
/// before the upgrade ends as usual and can be undone.
#[test]
fn an_upgrade_replaces_the_binary_in_one_step() {
    let m = Machine::new("install-upgrade");
    assert_success(&m.install());
    let mut old = fs::File::open(m.installed()).unwrap();
    let inode = old.metadata().unwrap().ino();
    let project = m.home().join("project");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("file"), "before\n").unwrap();
    let mut c = m.s.command(m.installed());
    c.args(["exec", "-c", "echo after > file; echo up > ../started; while ! [ -e ../go ]; do sleep 0.01; done; rm file"])
        .current_dir(&project);
    let running = Running::spawn(c, None);
    wait_until(std::time::Duration::from_secs(10), || {
        m.home().join("started").exists()
    });
    // In a container, the installer's doctor recorded a command first.
    let id = last_id(&m.s);

    m.fake_release("9.9.9", &fake_saqta("9.9.9"));
    let o = run(m.command(&["v9.9.9"]));
    assert_success(&o);
    let line = format!(
        "Upgraded {} from {VERSION} to 9.9.9",
        m.installed().display()
    );
    assert!(out(&o).lines().any(|l| l == line), "{}", out(&o));
    assert_eq!(
        fs::read_to_string(m.installed()).unwrap(),
        fake_saqta("9.9.9")
    );
    assert_ne!(fs::metadata(m.installed()).unwrap().ino(), inode);
    let mut bytes = Vec::new();
    old.read_to_end(&mut bytes).unwrap();
    assert!(bytes == fs::read(BIN).unwrap(), "the old file changed");
    m.assert_no_leftovers();

    fs::write(m.home().join("go"), "").unwrap();
    assert_success(&running.output());
    assert!(!project.join("file").exists());
    assert_success(&undo(&m.s, id));
    assert_eq!(
        fs::read_to_string(project.join("file")).unwrap(),
        "before\n"
    );
}

#[test]
fn another_saqta_first_on_path_is_named() {
    let m = Machine::new("install-another");
    let mut c = m.command(&[]);
    let cargo = m.home().join(".cargo/bin");
    fs::create_dir_all(&cargo).unwrap();
    write_program(&cargo.join("saqta"), &fake_saqta("0.0.1"));
    let bin = m.home().join(".local/bin");
    let path = |dirs: &[&Path]| {
        std::env::join_paths(dirs.iter().copied().chain([m.tools.as_path()])).unwrap()
    };
    c.env("PATH", path(&[&cargo, &bin]));
    let o = run(c);
    assert_success(&o);
    let line = format!(
        "Another saqta comes first on your PATH: {}",
        cargo.join("saqta").display()
    );
    let text = out(&o);
    assert!(text.lines().any(|l| l == line), "{text}");
    assert!(
        text.contains("Remove it with: cargo uninstall saqta"),
        "{text}"
    );
    assert!(!text.contains("isn't on"), "{text}");
    // Doctor sees the same from the inside.
    assert!(text.contains("warn: PATH: saqta runs "), "{text}");

    // Ours first, or a link to ours: nothing to say.
    let links = m.s.dir.join("links");
    fs::create_dir(&links).unwrap();
    symlink(m.installed(), links.join("saqta")).unwrap();
    for order in [[&bin, &cargo], [&links, &bin]] {
        let mut c = m.command(&[]);
        c.env("PATH", path(&[order[0], order[1]]));
        let o = run(c);
        assert_success(&o);
        assert!(!out(&o).contains("Another saqta"), "{}", out(&o));
    }
}

#[test]
fn a_folder_not_on_path_gets_the_exact_advice() {
    let m = Machine::new("install-path");
    let bin = m.home().join(".local/bin");
    let add = format!("  export PATH=\"{}:$PATH\"", bin.display());
    // No ~/.profile that adds it: the line to add.
    let text = out(&m.install());
    assert!(
        text.contains("isn't on your PATH. Add this line to ~/.bashrc"),
        "{text}"
    );
    assert!(text.lines().any(|l| l == add), "{text}");
    // Ubuntu's ~/.profile: a new terminal is enough.
    fs::write(
        m.home().join(".profile"),
        "if [ -d \"$HOME/.local/bin\" ] ; then\n    PATH=\"$HOME/.local/bin:$PATH\"\nfi\n",
    )
    .unwrap();
    let text = out(&m.install());
    assert!(text.contains("Open a new terminal"), "{text}");
    assert!(!text.lines().any(|l| l == add), "{text}");
    // zsh doesn't read ~/.profile.
    let mut c = m.command(&[]);
    c.env("SHELL", "/usr/bin/zsh");
    let text = out(&run(c));
    assert!(text.contains("Add this line to ~/.zshrc"), "{text}");
    // On PATH already: silence.
    let mut c = m.command(&[]);
    c.env(
        "PATH",
        std::env::join_paths([m.tools.as_path(), bin.as_path()]).unwrap(),
    );
    let text = out(&run(c));
    assert!(!text.contains("PATH."), "{text}");
}

/// Without SAQTA_RELEASE_FROM the files come from the GitHub release the
/// script belongs to, through curl, or wget when there is no curl.
#[test]
fn downloads_name_the_release_the_script_came_with() {
    let m = Machine::new("install-urls");
    let log = m.s.dir.join("urls");
    let fetch = |target: &str| {
        format!(
            "#!/bin/sh\nfor url in \"$@\"; do :; done\necho \"$url\" >> '{}'\nwhile [ \"$1\" != {target} ]; do shift; done\nexec cp \"{}/${{url##*/}}\" \"$2\"\n",
            log.display(),
            m.release.display()
        )
    };
    let base = "https://github.com/Alpi157/saqta/releases/download";
    let urls = |version: &str| {
        ["SHA256SUMS".to_owned(), binary_name(version)]
            .map(|f| format!("{base}/v{version}/{f}\n"))
            .concat()
    };
    for (tool, target) in [("curl", "-o"), ("wget", "-O")] {
        write_program(&m.tools.join(tool), &fetch(target));
        let mut c = m.command(&[]);
        c.env_remove("SAQTA_RELEASE_FROM");
        assert_success(&run(c));
        assert_eq!(fs::read_to_string(&log).unwrap(), urls(VERSION), "{tool}");
        fs::remove_file(&log).unwrap();
        fs::remove_file(m.tools.join(tool)).unwrap();
    }
    // SAQTA_VERSION names another release.
    m.fake_release("9.9.9", &fake_saqta("9.9.9"));
    write_program(&m.tools.join("curl"), &fetch("-o"));
    let mut c = m.command(&[]);
    c.env_remove("SAQTA_RELEASE_FROM")
        .env("SAQTA_VERSION", "9.9.9");
    assert_success(&run(c));
    assert_eq!(fs::read_to_string(&log).unwrap(), urls("9.9.9"));
    // Neither tool.
    fs::remove_file(m.tools.join("curl")).unwrap();
    let mut c = m.command(&[]);
    c.env_remove("SAQTA_RELEASE_FROM");
    m.assert_refused(
        &run(c),
        "saqta install: install curl or wget first; nothing was installed.",
    );
}

/// `curl | sh` can be cut off anywhere. Only the whole script does anything.
#[test]
fn a_script_that_was_cut_off_does_nothing() {
    let m = Machine::new("install-cut");
    let text = fs::read_to_string(m.release.join("install.sh")).unwrap();
    let whole = text.trim_end().len();
    let cut = m.s.dir.join("cut.sh");
    let lines = text.match_indices('\n').map(|(i, _)| i + 1);
    // Every line break, and inside the last line.
    for end in lines.filter(|&i| i < whole).chain([whole - 7]) {
        fs::write(&cut, &text[..end]).unwrap();
        let mut c = m.command(&[]);
        c = {
            let mut cut_command = m.s.command("/bin/sh");
            cut_command.arg(&cut).envs(
                c.get_envs()
                    .filter_map(|(k, v)| Some((k.to_owned(), v?.to_owned()))),
            );
            cut_command
        };
        let o = c.output().unwrap();
        assert!(o.stdout.is_empty(), "{end}: {}", out(&o));
        assert!(!m.home().join(".local").exists(), "{end}");
    }
}

/// The copy in the repository belongs to no release.
#[test]
fn the_repositorys_copy_asks_for_a_version() {
    let m = Machine::new("install-unreleased");
    let mut c = m.s.command("/bin/sh");
    c.arg(script("install.sh")).env("PATH", &m.tools);
    m.assert_refused(
        &run(c),
        "saqta install: this copy has no version built in; name one, for example: sh install.sh 0.1.0-alpha.1",
    );
}

#[test]
fn release_files_are_named_and_listed() {
    let m = Machine::new("release-files");
    let mut names: Vec<_> = fs::read_dir(&m.release)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(
        names,
        ["SHA256SUMS", "install.sh", binary_name(VERSION).as_str()]
    );
    let mut check = m.s.command("sha256sum");
    check
        .args(["--check", "--strict", "SHA256SUMS"])
        .current_dir(&m.release);
    let o = run(check);
    assert_success(&o);
    assert_eq!(out(&o).lines().count(), 2, "{}", out(&o));
    let script = fs::read_to_string(m.release.join("install.sh")).unwrap();
    assert!(
        script.contains(&format!("\nBUILT_IN={VERSION}\n")),
        "{script}"
    );
}

/// A small repository with this release.sh, whose origin/main is one commit
/// behind when `ahead`.
fn release_repository(s: &Sandbox, ahead: bool) -> PathBuf {
    let repo = s.dir.join(if ahead { "ahead" } else { "merged" });
    fs::create_dir_all(repo.join("scripts")).unwrap();
    for name in ["release.sh", "install.sh"] {
        fs::copy(script(name), repo.join("scripts").join(name)).unwrap();
    }
    fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = \"x\"\nversion = \"1.2.3-alpha.4\"\n\n[dependencies]\n",
    )
    .unwrap();
    let git = |args: &[&str]| {
        let mut c = s.command("git");
        c.current_dir(&repo)
            .args(["--no-optional-locks", "-c", "user.name=Saqta"])
            .args(["-c", "user.email=saqta@example.invalid"])
            .args(args);
        assert_success(&run(c));
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-qm", "one"]);
    git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    if ahead {
        git(&["commit", "-q", "--allow-empty", "-m", "two"]);
    }
    repo
}

#[test]
fn only_a_matching_tag_on_main_is_published() {
    let m = Machine::new("release-tag");
    let check = |repo: &Path, tag: &str| {
        let mut c = m.s.command(repo.join("scripts/release.sh"));
        c.args(["check-tag", tag]);
        run(c)
    };
    let merged = release_repository(&m.s, false);
    assert_success(&check(&merged, "v1.2.3-alpha.4"));
    for tag in [
        "1.2.3-alpha.4",
        "v1.2.3",
        "v1.2.3-alpha.5",
        "v1x2.3-alpha.4",
    ] {
        let o = check(&merged, tag);
        assert_eq!(o.status.code(), Some(1), "{tag}");
        assert!(
            err(&o).contains("tag v1.2.3-alpha.4 instead"),
            "{}",
            err(&o)
        );
    }
    let ahead = release_repository(&m.s, true);
    let o = check(&ahead, "v1.2.3-alpha.4");
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("is not on origin/main"), "{}", err(&o));

    // publish checks the tag again, then the files, and calls gh once.
    let bin = m.s.dir.join("gh-bin");
    fs::create_dir(&bin).unwrap();
    let calls = m.s.dir.join("gh-calls");
    write_program(
        &bin.join("gh"),
        &format!("#!/bin/sh\nprintf '<%s>' \"$@\" >> '{}'\n", calls.display()),
    );
    let files = merged.join("files");
    let mut package = m.s.command(merged.join("scripts/release.sh"));
    package.args(["package", BIN]).arg(&files);
    assert_success(&run(package));
    let publish = |repo: &Path| {
        let mut path = bin.clone().into_os_string();
        path.push(":");
        path.push(&m.s.env[OsStr::new("PATH")]);
        let mut c = m.s.command(repo.join("scripts/release.sh"));
        c.args(["publish", "v1.2.3-alpha.4"])
            .arg(&files)
            .env("PATH", path);
        run(c)
    };
    assert!(!publish(&ahead).status.success());
    assert!(!calls.exists());
    assert_success(&publish(&merged));
    let text = fs::read_to_string(&calls).unwrap();
    assert!(
        text.starts_with(
            "<release><create><v1.2.3-alpha.4><--verify-tag><--title><saqta 1.2.3-alpha.4><--prerelease>"
        ),
        "{text}"
    );
    for file in [
        "saqta-1.2.3-alpha.4-x86_64-linux-gnu",
        "SHA256SUMS",
        "install.sh",
    ] {
        assert!(text.contains(&format!("/{file}>")), "{text}");
    }
    // A file that changed on the way is never published.
    fs::remove_file(&calls).unwrap();
    fs::write(files.join("install.sh"), "changed\n").unwrap();
    assert!(!publish(&merged).status.success());
    assert!(!calls.exists());
}

/// People copy the install line from the docs, and it names a version.
#[test]
fn the_docs_install_this_version() {
    let line = format!(
        "curl -fsSL https://github.com/Alpi157/saqta/releases/download/v{}/install.sh | sh",
        env!("CARGO_PKG_VERSION")
    );
    for doc in ["README.md", "docs/quick-start.md"] {
        let text = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(doc)).unwrap();
        assert!(text.lines().any(|l| l == line), "{doc} needs: {line}");
    }
}
