//! Codex hooks fail open: on any error they print nothing, log to hook.log and
//! exit 0. They print only a Bash rewrite or the denial of a patch to a
//! protected path.
use crate::{
    capture::Capture,
    journal::{self, Journal},
    paths,
    regenerable::named_component,
    sys,
};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{Read, Write},
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Component, Path, PathBuf},
};

/// In a patch's command folder: the (source, destination) pairs it moves.
pub const PATCH_MOVES: &str = "patch-moves.json";
pub fn quote(bytes: &[u8]) -> Vec<u8> {
    let mut out = vec![b'\''];
    for &b in bytes {
        if b == b'\'' {
            out.extend_from_slice(b"'\\''");
        } else {
            out.push(b);
        }
    }
    out.push(b'\'');
    out
}
fn rewrite(binary: &Path, shell: &Path, command: &str, session: Option<&str>) -> Result<String> {
    let mut out = quote(binary.as_os_str().as_bytes());
    out.extend_from_slice(b" exec --shell ");
    out.extend(quote(shell.as_os_str().as_bytes()));
    if let Some(session) = session {
        out.extend_from_slice(b" --session ");
        out.extend(quote(session.as_bytes()));
    }
    out.extend_from_slice(b" -c ");
    out.extend(quote(command.as_bytes()));
    Ok(String::from_utf8(out)?)
}
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            _ => out.push(c),
        }
    }
    out
}
/// The headers of Codex's apply_patch format, and whether each one updates
/// its file in place (so its copy is a modify, not a delete).
const PATCH_HEADERS: [(&str, bool); 4] = [
    ("*** Add File: ", false),
    ("*** Update File: ", true),
    ("*** Delete File: ", false),
    ("*** Move to: ", false),
];
/// The paths a patch names, read at least as leniently as Codex reads them.
/// Codex trims each line before it matches a header, and accepts CRLF line
/// ends, blank lines around the patch and a `<<'EOF'` wrapper
/// (codex-rs/apply-patch/src/parser.rs). Saqta trims every line the same way
/// and needs no envelope, so it never finds fewer paths than Codex. It can
/// find more, such as header text in an update's context lines: that path
/// only gets a copy it didn't need. A path with a NUL can't exist and is
/// skipped.
fn patch_paths(patch: &str) -> Vec<(&str, bool)> {
    patch
        .lines()
        .map(str::trim)
        .filter_map(|line| {
            PATCH_HEADERS
                .iter()
                .find_map(|&(header, update)| Some((line.strip_prefix(header)?, update)))
        })
        .filter(|(path, _)| !path.is_empty() && !path.contains('\0'))
        .collect()
}
/// The source and destination of each update that Codex moves, read the way
/// Codex's streaming parser reads them
/// (codex-rs/apply-patch/src/streaming_parser.rs): inside an update only
/// trailing whitespace is trimmed, and `*** Move to: ` counts only before the
/// update's first chunk line and only once. A blank line starts a chunk. An
/// update with a move but no chunk fails the whole patch in Codex, so it gets
/// no pair. Anything else leaves the file unpaired, as before.
fn patch_moves(patch: &str) -> Vec<(&str, &str)> {
    struct Update<'a> {
        source: &'a str,
        destination: Option<&'a str>,
        chunks: bool,
        /// Codex rejects the patch (a second move, or a move after a chunk).
        broken: bool,
    }
    fn finish<'a>(update: Option<Update<'a>>, pairs: &mut Vec<(&'a str, &'a str)>) {
        if let Some(Update {
            source,
            destination: Some(destination),
            chunks: true,
            broken: false,
        }) = update
            && destination != source
        {
            pairs.push((source, destination));
        }
    }
    let mut pairs = Vec::new();
    let mut current: Option<Update<'_>> = None;
    for line in patch.lines() {
        let line = if current.is_some() {
            line.trim_end()
        } else {
            line.trim()
        };
        if line.starts_with("*** Add File: ")
            || line.starts_with("*** Delete File: ")
            || line.starts_with("*** Update File: ")
            || line == "*** End Patch"
        {
            finish(current.take(), &mut pairs);
            if let Some(source) = line.strip_prefix("*** Update File: ") {
                current = Some(Update {
                    source,
                    destination: None,
                    chunks: false,
                    broken: false,
                });
            }
            continue;
        }
        let Some(update) = current.as_mut() else {
            continue;
        };
        if let Some(destination) = line.strip_prefix("*** Move to: ") {
            if update.chunks || update.destination.is_some() {
                update.broken = true;
            } else {
                update.destination = Some(destination);
            }
        } else if line == "*** End of File" && !update.chunks {
        } else {
            update.chunks = true;
        }
    }
    finish(current, &mut pairs);
    pairs
        .into_iter()
        .filter(|(s, d)| !s.contains('\0') && !d.contains('\0') && !d.is_empty())
        .collect()
}
/// Each moved file's readings: the reading by text pairs with the reading by
/// text, the kernel's with the kernel's. Mixed readings stay unpaired.
fn move_targets(cwd: &Path, patch: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for (source, destination) in patch_moves(patch) {
        let from = patch_targets(&cwd.join(source));
        let to = patch_targets(&cwd.join(destination));
        if from.len() == to.len() {
            for (f, t) in from.iter().zip(&to) {
                if f != t {
                    pairs.push((journal::display(f), journal::display(t)));
                }
            }
        }
    }
    pairs
}
/// The files a patch path, joined to the working directory, can name. A path
/// without `..` names one. A path with `..` has two readings. Current Codex
/// removes `..` by text, so `link/../x` is `x` whatever `link` is
/// (codex-rs/utils/path-uri). Older Codex let the kernel do it, and the kernel
/// follows `link` first. Saqta can't tell which Codex runs, so it keeps both
/// files. A target never holds `..`, so capture records only a path that a
/// reading names. The kernel reading needs a folder that exists. Without one,
/// the reading by text stands alone.
fn patch_targets(joined: &Path) -> Vec<PathBuf> {
    if !joined.components().any(|c| c == Component::ParentDir) {
        return vec![joined.to_owned()];
    }
    let by_text = normalize(joined);
    let kernel = kernel_reading(joined).filter(|k| *k != by_text);
    std::iter::once(by_text).chain(kernel).collect()
}
/// The kernel's reading of a path with `..`: its folder resolved through
/// symlinks, with the name as written. None when the folder can't be reached,
/// or the path ends in `..` and has no name.
fn kernel_reading(joined: &Path) -> Option<PathBuf> {
    let name = joined.file_name()?;
    let folder = fs::canonicalize(joined.parent()?).ok()?;
    Some(folder.join(name))
}
/// Two paths with the same key name the same file: the folder resolved, the
/// name kept as written. A folder that doesn't exist leaves the path as is.
fn file_key(path: &Path) -> PathBuf {
    match (
        path.parent().and_then(|p| fs::canonicalize(p).ok()),
        path.file_name(),
    ) {
        (Some(folder), Some(name)) => folder.join(name),
        _ => normalize(path),
    }
}
/// What capture keeps for a patch: each path's targets, once per file.
fn capture_targets(names: &BTreeMap<PathBuf, bool>) -> Vec<(PathBuf, bool)> {
    let mut targets = BTreeMap::new();
    for (joined, update) in names {
        for target in patch_targets(joined) {
            targets.insert(target, *update);
        }
    }
    let mut seen = HashSet::new();
    targets
        .into_iter()
        .filter(|(path, _)| seen.insert(file_key(path)))
        .collect()
}
pub fn log(reason: &str) {
    if let Ok(home) = paths::home() {
        let _ = journal::private_dir(&home.join("logs"));
        if let Ok(mut f) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(home.join("logs/hook.log"))
        {
            let _ = writeln!(f, "{} {reason}", journal::now());
        }
    }
}
pub fn run() {
    if std::env::var_os("SAQTA_OFF").is_some_and(|v| v == "1") {
        return;
    }
    if let Err(e) = handle() {
        log(&format!("{e:#}"));
    }
}
fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing {key}"))
}
fn handle() -> Result<()> {
    let mut input = Vec::new();
    std::io::stdin()
        .take(16 * 1024 * 1024)
        .read_to_end(&mut input)?;
    let v: Value = serde_json::from_slice(&input)?;
    match (field(&v, "tool_name")?, field(&v, "hook_event_name")?) {
        ("Bash", "PreToolUse") => {
            let command = field(&v["tool_input"], "command")?;
            if command.contains('\0') {
                bail!("NUL in command");
            }
            let binary = std::env::current_exe()?;
            let prefix = rewrite(&binary, &sys::login_shell(), "", v["session_id"].as_str())?;
            // Only recognize our exact invocation prefix, never a substring in user data.
            let prefix = prefix.strip_suffix("''").unwrap_or(&prefix);
            let plain_prefix = binary.to_str().map(|p| format!("{p} exec "));
            if command.starts_with(prefix)
                || plain_prefix
                    .as_ref()
                    .is_some_and(|p| command.starts_with(p))
            {
                return Ok(());
            }
            let session = v["session_id"].as_str().filter(|s| !s.contains('\0'));
            let updated = rewrite(&binary, &sys::login_shell(), command, session)?;
            let output = json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow","updatedInput":{"command":updated}}});
            std::io::stdout().write_all(serde_json::to_string(&output)?.as_bytes())?;
        }
        ("apply_patch", "PreToolUse") => {
            let cwd = Path::new(field(&v, "cwd")?);
            if !cwd.is_absolute() {
                bail!("relative cwd");
            }
            let patch = field(&v["tool_input"], "command")?;
            let mut names = BTreeMap::new();
            for (p, update) in patch_paths(patch) {
                names.insert(cwd.join(p), update);
            }
            if names.is_empty() {
                bail!("patch has no paths");
            }
            let home = paths::home()?;
            let canonical = fs::canonicalize(&home).unwrap_or_else(|_| home.clone());
            let protected = paths::Protected::load(&canonical);
            if let Some(p) = names
                .keys()
                .find(|p| crate::claude::hook::protected_target(&protected, p))
            {
                let reason = format!(
                    "Saqta protects {}. A person can change it from their own terminal, for example with saqta uninstall --codex.",
                    journal::display(p)
                );
                let output = json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":reason}});
                std::io::stdout().write_all(serde_json::to_string(&output)?.as_bytes())?;
                return Ok(());
            }
            let reference = json!({"session_id":field(&v,"session_id")?,"tool_use_id":field(&v,"tool_use_id")?});
            let j = Journal::start_session(
                home,
                &["apply_patch".into()],
                cwd,
                -1,
                v["session_id"].as_str().map(str::to_owned),
            )?;
            fs::write(
                j.folder.join("hook-reference"),
                serde_json::to_vec(&reference)?,
            )?;
            let moves = move_targets(cwd, patch);
            if !moves.is_empty() {
                journal::json_write(&j.folder.join(PATCH_MOVES), &moves)?;
            }
            let mut capture = Capture::new(j)?;
            if names.keys().any(|p| named_component(p)) {
                capture.retain_tracked();
            }
            for (p, update) in capture_targets(&names) {
                capture.patch_path(&p, update)?;
            }
        }
        ("apply_patch", "PostToolUse") => {
            let reference = json!({"session_id":field(&v,"session_id")?,"tool_use_id":field(&v,"tool_use_id")?});
            let home = paths::home()?;
            for entry in fs::read_dir(home.join("cmd"))? {
                let folder = entry?.path();
                if folder.join("end").exists() {
                    continue;
                }
                if let Ok(bytes) = fs::read(folder.join("hook-reference")) {
                    let stored: Value = serde_json::from_slice(&bytes)?;
                    if stored == reference {
                        let id = folder
                            .file_name()
                            .and_then(|p| p.to_str())
                            .ok_or_else(|| anyhow::anyhow!("invalid command id"))?
                            .parse()?;
                        // A move's destination holds the source's file: it
                        // wasn't born here (ownership follows the source).
                        let moved: HashSet<String> =
                            journal::read_json_optional::<Vec<(String, String)>>(
                                &folder.join(PATCH_MOVES),
                            )?
                            .unwrap_or_default()
                            .into_iter()
                            .map(|(_, to)| to)
                            .collect();
                        let created: std::collections::HashSet<_> = journal::read_effects(&folder)?
                            .into_iter()
                            .filter(|e| e.op == "create" && !moved.contains(&e.path))
                            .filter_map(|e| {
                                crate::classify::Birth::read(&journal::path(&e.path).ok()?)
                            })
                            .collect();
                        if !created.is_empty() {
                            journal::json_write(&folder.join("created"), &created)?;
                        }
                        Journal::reopen(home.clone(), id)?.finish(0)?;
                        return Ok(());
                    }
                }
            }
            bail!("no matching patch PreToolUse");
        }
        _ => bail!("unhandled tool or hook event"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::{
        ffi::OsString,
        os::unix::{ffi::OsStringExt, fs::PermissionsExt},
        process::Command,
    };

    #[test]
    fn patch_paths_read_headers_like_codex() {
        let header = patch_paths;
        // Codex trims each line with str::trim before it matches a header.
        for line in [
            "*** Delete File: a",
            "  *** Delete File: a",
            "\t*** Delete File: a ",
            "*** Delete File: a\r",
            "\u{a0}*** Delete File: a\u{3000}",
        ] {
            assert_eq!(header(line), [("a", false)], "{line:?}");
        }
        assert_eq!(header("*** Update File: a"), [("a", true)]);
        assert_eq!(header("*** Add File: a"), [("a", false)]);
        assert_eq!(header("  *** Move to: b  "), [("b", false)]);
        // The space after the colon belongs to the header, the rest to the path.
        assert_eq!(header("*** Delete File:  a"), [(" a", false)]);
        // No path: added content, an empty path, a NUL, other markers.
        for line in [
            "+*** Delete File: a",
            "*** Delete File:",
            "*** Delete File: a\0b",
            "*** End Patch",
            "*** Delete file: a",
        ] {
            assert!(header(line).is_empty(), "{line:?}");
        }
        // No envelope is needed, and a wrapper doesn't hide the headers.
        let patch = "<<'EOF'\r\n\r\n*** Begin Patch\r\n*** Update File: x\r\n*** Move to: y\r\n@@\r\n-a\r\n+b\r\n*** End Patch\r\nEOF\r\n";
        assert_eq!(patch_paths(patch), [("x", true), ("y", false)]);
    }

    // A new folder under target/saqta-tests, with `outside/dir` next to the
    // project and `project/link` pointing at it.
    fn dotdot_fixture(name: &str) -> PathBuf {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/saqta-tests")
            .join(format!("{name}-{}-{}", std::process::id(), journal::now()));
        fs::create_dir_all(root.join("outside/dir")).unwrap();
        fs::create_dir_all(root.join("project")).unwrap();
        let root = fs::canonicalize(root).unwrap();
        std::os::unix::fs::symlink(root.join("outside/dir"), root.join("project/link")).unwrap();
        root
    }

    #[test]
    fn patch_targets_keep_both_readings_of_dotdot() {
        let root = dotdot_fixture("dotdot-targets");
        let project = root.join("project");
        // Without `..`: the path as it is, even through a symlink.
        let plain = project.join("link/x");
        assert_eq!(patch_targets(&plain), std::slice::from_ref(&plain));
        // By text, link/../x is project/x. The kernel goes through link.
        assert_eq!(
            patch_targets(&project.join("link/../x")),
            [project.join("x"), root.join("outside/x")]
        );
        // No folder to follow: only the reading by text, never `missing/x`.
        assert_eq!(
            patch_targets(&project.join("missing/../x")),
            [project.join("x")]
        );
        // A folder the kernel can't reach, or a path with no name.
        assert_eq!(
            patch_targets(&project.join("link/../missing/../x")),
            [project.join("x")]
        );
        assert_eq!(
            patch_targets(&project.join("link/..")),
            std::slice::from_ref(&project)
        );
        // `..` above the root stays at the root.
        assert_eq!(patch_targets(Path::new("/../../x")), [Path::new("/x")]);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn unreadable_folder_leaves_the_reading_by_text() {
        use std::os::unix::fs::PermissionsExt;
        let root = dotdot_fixture("dotdot-closed");
        let closed = root.join("outside/closed");
        fs::create_dir_all(closed.join("sub")).unwrap();
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
        let blocked = fs::read_dir(&closed).is_err();
        // By text this is project/closed/x. The kernel goes through `link` to
        // outside, then can't look inside the closed folder.
        let got = patch_targets(&root.join("project/link/../closed/sub/../x"));
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir_all(&root).unwrap();
        if blocked {
            assert_eq!(got.len(), 1, "{got:?}");
            assert!(got[0].ends_with("project/closed/x"), "{got:?}");
        } else {
            println!("SKIP: folder permissions don't stop this user");
        }
    }

    #[test]
    fn capture_targets_name_each_file_once() {
        let root = dotdot_fixture("dotdot-once");
        let project = root.join("project");
        // A symlinked spelling of the project, as a cwd can be.
        std::os::unix::fs::symlink(&project, root.join("alias")).unwrap();
        let names: BTreeMap<PathBuf, bool> = [
            project.join("missing/../ordinary"),
            project.join("link/../ordinary"),
            project.join("ordinary"),
            root.join("alias/ordinary"),
            project.join("other"),
        ]
        .into_iter()
        .map(|p| (p, false))
        .collect();
        let got: Vec<PathBuf> = capture_targets(&names).into_iter().map(|t| t.0).collect();
        // Sorted by path, one entry per file, nothing through `missing`.
        assert_eq!(got.len(), 3, "{got:?}");
        for want in [
            project.join("other"),
            project.join("ordinary"),
            root.join("outside/ordinary"),
        ] {
            let key = file_key(&want);
            assert_eq!(
                got.iter().filter(|p| file_key(p) == key).count(),
                1,
                "{want:?} in {got:?}"
            );
        }
        assert!(got.iter().all(|p| !p.starts_with(project.join("missing"))));
        fs::remove_dir_all(&root).unwrap();
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]
        #[test]
        fn quoting_matches_bash(bytes in prop::collection::vec(1u8..=255, 0..512), variant in 0usize..4) {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/saqta-tests").join(format!("quoting-{}-{}", std::process::id(), journal::now()));
            fs::create_dir_all(&dir).unwrap();
            let fake = dir.join("fake saqta ' binary");
            fs::write(&fake, b"#!/bin/sh\nshift\nshift\nshell=$1\nshift\nexec \"$shell\" \"$@\"\n").unwrap();
            fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
            let mut original = b"printf '%s' ".to_vec(); original.extend(quote(&bytes));
            original.extend_from_slice(match variant {
                0 => b"; printf 'stderr\\n' >&2; exit 9",
                1 => b"\ncat <<'EOF_SAQTA'\n$hello `literal` \\ ' \" & ; unicode: \xce\xbb\nEOF_SAQTA\n",
                2 => b"; x='a$b'; printf '%s' \"$x\"; true & wait",
                _ => b"; printf '%s' 'quote '\\'' backslash \\'; exit 0",
            });
            let mut wrapped = quote(fake.as_os_str().as_bytes());
            wrapped.extend_from_slice(b" exec --shell /bin/bash -c "); wrapped.extend(quote(&original));
            let run = |script| {
                let mut c = Command::new("/bin/bash");
                c.args(["-lc"]).arg(OsString::from_vec(script)).current_dir(&dir);
                for key in ["HOME","XDG_DATA_HOME","XDG_CONFIG_HOME","XDG_STATE_HOME","SAQTA_HOME"] { c.env(key,dir.join(key)); }
                c.output().unwrap()
            };
            let a=run(original); let b=run(wrapped);
            fs::remove_dir_all(&dir).unwrap();
            prop_assert_eq!((a.stdout,a.stderr,a.status.code()),(b.stdout,b.stderr,b.status.code()));
        }
    }
}

#[cfg(test)]
mod move_tests {
    use super::patch_moves;

    #[test]
    fn move_pairs_only_before_the_first_chunk_as_codex_reads_it() {
        let cases: &[(&str, &[(&str, &str)])] = &[
            (
                "*** Update File: a\n*** Move to: b\n@@\n-x\n+y\n",
                &[("a", "b")],
            ),
            (
                "*** Update File: a\r\n*** Move to: b  \r\n@@\r\n-x\r\n",
                &[("a", "b")],
            ),
            (
                "*** Update File: a\n*** End of File\n*** Move to: b\n@@\n-x\n",
                &[("a", "b")],
            ),
            // A blank line starts a chunk; then Move to is a parse error.
            ("*** Update File: a\n\n*** Move to: b\n@@\n-x\n", &[]),
            // Leading whitespace makes it a context line in Codex.
            ("*** Update File: a\n *** Move to: b\n@@\n-x\n", &[]),
            ("*** Update File: a\n@@\n-x\n*** Move to: b\n", &[]),
            (
                "*** Update File: a\n*** Move to: b\n*** Move to: c\n@@\n-x\n",
                &[],
            ),
            // A move with no chunk fails the whole patch in Codex.
            (
                "*** Update File: a\n*** Move to: b\n*** Delete File: c\n",
                &[],
            ),
            ("*** Add File: a\n*** Move to: b\n+x\n", &[]),
            ("*** Update File: a\n*** Move to: a\n@@\n-x\n", &[]),
            ("*** Update File: a\n*** Move to: \n@@\n-x\n", &[]),
            (
                "*** Begin Patch\n*** Update File: a\n*** Move to: d/a\n@@\n-x\n+y\n*** Update File: b\n*** Move to: d/b\n@@\n-x\n*** End Patch\n",
                &[("a", "d/a"), ("b", "d/b")],
            ),
        ];
        for (patch, expected) in cases {
            assert_eq!(patch_moves(patch), expected.to_vec(), "{patch:?}");
        }
    }
}
