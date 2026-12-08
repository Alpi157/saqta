//! `saqta init --claude` and `saqta uninstall --claude`, status and doctor checks.
use crate::{
    hook,
    install::{self, CLAUDE, Change, Install, Out},
    journal,
    output::Progress,
    paths,
};
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use std::{
    fs, io,
    io::Write,
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
};

pub const PREFIX: &str = "CLAUDE_CODE_SHELL_PREFIX";
const SETTINGS: &str = ".claude/settings.local.json";
const FILE_MATCHER: &str = "Bash|Edit|MultiEdit|Write|NotebookEdit";

pub fn script_path(home: &Path) -> PathBuf {
    home.join("bin/claude-shell")
}

/// The hook groups init adds, by event. All ten run the same entry.
fn groups(binary: &str) -> Vec<(&'static str, Value)> {
    let entry = json!({"type":"command","command":binary,"args":["hook","claude"]});
    let with_matcher = ["PreToolUse", "PostToolUse", "PostToolUseFailure"].map(|event| {
        (
            event,
            json!({"matcher":FILE_MATCHER,"hooks":[entry.clone()]}),
        )
    });
    let without = [
        "PostToolBatch",
        "UserPromptSubmit",
        "Stop",
        "StopFailure",
        "SubagentStop",
        "SessionStart",
        "SessionEnd",
    ]
    .map(|event| (event, json!({"hooks":[entry.clone()]})));
    with_matcher.into_iter().chain(without).collect()
}

pub const REINSTALL: &str = "run saqta uninstall --claude, then saqta init --claude";

fn utf8<'a>(p: &'a Path, what: &str) -> Result<&'a str> {
    p.to_str().with_context(|| {
        format!(
            "{what} must be valid UTF-8 for Claude Code settings: {}",
            journal::display(p)
        )
    })
}

/// An absolute Claude Code permission path: `//abs/path`.
fn absolute_rule(p: &Path, directory: bool) -> Result<String> {
    let text = utf8(p, "protected path")?;
    if text.contains(['(', ')', '*', '?', '[', ']', '{', '}', '\\', '\n']) {
        bail!(
            "cannot write a Claude Code deny rule for {text}: the path holds a pattern character"
        );
    }
    Ok(format!(
        "Edit(/{text}{})",
        if directory { "/**" } else { "" }
    ))
}

/// Deny rules that stop Claude's file tools from switching Saqta off.
pub fn deny_rules(home: &Path) -> Result<Vec<String>> {
    let mut rules: Vec<String> = [
        "Edit(/.claude/settings.json)",
        "Edit(/.claude/settings.local.json)",
    ]
    .map(String::from)
    .to_vec();
    rules.push(absolute_rule(home, true)?);
    rules.extend(
        [
            "Edit(~/.claude/settings.json)",
            "Edit(~/.claude/settings.local.json)",
            "Edit(~/.codex/config.toml)",
            "Edit(~/.codex/hooks.json)",
        ]
        .map(String::from),
    );
    for p in paths::protected_configs() {
        let rule = absolute_rule(&p, !p.is_file())?;
        if !rules.contains(&rule) {
            rules.push(rule);
        }
    }
    Ok(rules)
}

fn script(binary: &Path) -> Vec<u8> {
    let mut s = b"#!/bin/sh\n# Written by saqta init --claude. Claude Code runs shell commands through this file.\nsaqta=".to_vec();
    s.extend(hook::quote(binary.as_os_str().as_bytes()));
    s.extend_from_slice(b"\nif [ -x \"$saqta\" ]; then exec \"$saqta\" __claude-shell \"$@\"; fi\nprintf '%s\\n' \"[saqta] not protected: $saqta is missing; run saqta init --claude again\" >&2\nexec /bin/bash -c \"$1\"\n");
    s
}

/// Write the prefix script atomically, mode 0700. Keep an identical one.
fn write_script(home: &Path, binary: &Path) -> Result<(PathBuf, bool)> {
    use std::os::unix::fs::PermissionsExt;
    let path = script_path(home);
    let bytes = script(binary);
    if fs::read(&path).is_ok_and(|b| b == bytes)
        && fs::symlink_metadata(&path)
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o777 == 0o700)
    {
        return Ok((path, false));
    }
    let dir = path.parent().context("script folder")?;
    journal::private_dir(dir)?;
    let temporary = dir.join(format!(".claude-shell.tmp-{}", std::process::id()));
    let _ = fs::remove_file(&temporary);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(&temporary)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    fs::rename(&temporary, &path)?;
    Ok((path, true))
}

/// The binary a prefix script runs, from its `saqta=` line.
fn script_binary(bytes: &[u8]) -> Option<PathBuf> {
    let line = bytes
        .split(|b| *b == b'\n')
        .find_map(|l| l.strip_prefix(b"saqta="))?;
    let mut out = Vec::new();
    let mut quoted = false;
    let mut i = 0;
    while i < line.len() {
        match (line[i], quoted) {
            (b'\'', _) => quoted = !quoted,
            (b'\\', false) => {
                i += 1;
                out.push(*line.get(i)?);
            }
            (b, _) => out.push(b),
        }
        i += 1;
    }
    Some(PathBuf::from(
        <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(out),
    ))
}

fn parse(bytes: &[u8], path: &Path) -> Result<Value> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(json!({}));
    }
    let v: Value = journal::parse_json(path, bytes)?;
    if !v.is_object() {
        bail!("{} must hold a JSON object", journal::display(path));
    }
    Ok(v)
}

/// Refuse when any settings file Claude Code reads names another prefix.
fn refuse_foreign_prefix(project: &Path, script: &str) -> Result<()> {
    let mut files = vec![
        project.join(".claude/settings.json"),
        project.join(SETTINGS),
    ];
    files.extend(paths::user_home().map(|h| h.join(".claude/settings.json")));
    for file in files {
        let bytes = install::read_or_empty(&file)?;
        let v = parse(&bytes, &file)?;
        if let Some(other) = v["env"].get(PREFIX)
            && other.as_str() != Some(script)
        {
            bail!(
                "{} already sets {PREFIX} to {other}. Saqta never chains shell prefixes. Remove that setting, then run saqta init --claude again",
                journal::display(&file)
            );
        }
    }
    Ok(())
}

fn object<'a>(v: &'a mut Value, key: &str) -> Result<&'a mut Map<String, Value>> {
    v.as_object_mut()
        .context("settings must be an object")?
        .entry(key)
        .or_insert(json!({}))
        .as_object_mut()
        .with_context(|| format!("{key} must be an object"))
}

fn array<'a>(map: &'a mut Map<String, Value>, key: &str) -> Result<&'a mut Vec<Value>> {
    map.entry(key)
        .or_insert(json!([]))
        .as_array_mut()
        .with_context(|| format!("{key} must be an array"))
}

fn settings_edit(
    bytes: &[u8],
    path: &Path,
    binary: &str,
    script: &str,
    rules: &[String],
) -> Result<Vec<u8>> {
    let mut v = parse(bytes, path)?;
    object(&mut v, "env")?.insert(PREFIX.into(), json!(script));
    let hooks = object(&mut v, "hooks")?;
    for (event, group) in groups(binary) {
        let list = array(hooks, event)?;
        if !list.contains(&group) {
            list.push(group);
        }
    }
    let deny = array(object(&mut v, "permissions")?, "deny")?;
    for rule in rules {
        if !deny.iter().any(|r| r == rule.as_str()) {
            deny.push(json!(rule));
        }
    }
    let mut out = serde_json::to_vec_pretty(&v)?;
    out.push(b'\n');
    Ok(out)
}

pub fn configure(project: Option<&PathBuf>, remove: bool) -> Result<i32> {
    let project = install::root(project)?;
    let home = paths::home()?;
    let _lock = install::lock(&home)?;
    let mut rows = install::read(&home, &CLAUDE)?;
    let key = journal::display(&project);
    let mut out = Progress::new(io::stdout());
    if remove {
        let script = script_path(&home);
        let script_text = utf8(&script, "SAQTA_HOME")?.to_owned();
        let removed = install::uninstall(
            &home,
            &CLAUDE,
            &mut rows,
            &key,
            &mut out,
            |c, current, binary| remove_owned(c, current, binary, &script_text),
        )?;
        if removed && rows.is_empty() {
            match fs::remove_file(&script) {
                Ok(()) => out.line(format_args!("Removed {}", journal::display(&script))),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        return Ok(0);
    }
    install::refuse_saqta_repository(&project)?;
    let binary = std::env::current_exe()?;
    let binary_text = utf8(&binary, "the saqta binary path")?.to_owned();
    let script_text = utf8(&script_path(&home), "SAQTA_HOME")?.to_owned();
    let claude = project.join(".claude");
    let settings = project.join(SETTINGS);
    install::refuse_symlinks(&[&claude, &settings], "Claude Code")?;
    refuse_foreign_prefix(&project, &script_text)?;
    let rules = deny_rules(&fs::canonicalize(&home)?)?;
    let (script, written) = write_script(&home, &binary)?;
    if written {
        out.line(format_args!("Wrote {}", journal::display(&script)));
    }
    if rows.iter().any(|r| r.project == key) {
        out.line(format_args!("Already configured {key}"));
        // Settings are never upgraded in place: uninstall's exact-byte
        // guarantee depends on the recorded bytes.
        if check(&home, &project).is_ok_and(|c| c.hooks < c.hooks_expected) {
            out.line(format_args!(
                "Its Claude Code hooks are from an older Saqta. Run saqta uninstall --claude, then saqta init --claude."
            ));
        }
        next_steps(&mut out);
        return Ok(0);
    }
    fs::create_dir_all(&claude)?;
    let mut changes = Vec::new();
    let after = settings_edit(
        &install::read_or_empty(&settings)?,
        &settings,
        &binary_text,
        &script_text,
        &rules,
    )?;
    install::record(settings, after, &mut changes, &mut out)?;
    install::exclude(&project, &[SETTINGS], &mut changes, &mut out)?;
    install::commit(
        &home,
        &CLAUDE,
        &mut rows,
        Install {
            project: key.clone(),
            changes,
            command: binary_text,
        },
        &mut out,
    )?;
    out.line(format_args!("Recorded project {key}"));
    next_steps(&mut out);
    Ok(0)
}

fn next_steps(out: &mut Out) {
    out.line(format_args!(
        "Restart Claude Code in this project, then ask Claude to run `saqta doctor`."
    ));
    out.line(format_args!(
        "Saqta protects no other project until you run saqta init --claude there."
    ));
}

/// Remove only what init provably added to a file that changed since.
fn remove_owned(c: &Change, current: &[u8], binary: &str, script: &str) -> Result<Option<Vec<u8>>> {
    if !c.path.ends_with(SETTINGS) {
        return install::remove_span(c, current)
            .map(Some)
            .ok_or_else(|| install::ambiguous(&c.path));
    }
    let path = journal::path(&c.path)?;
    let before = parse(c.before.as_deref().unwrap_or_default(), &path)?;
    let after = parse(&c.after, &path)?;
    let Ok(mut v) = parse(current, &path) else {
        return Err(install::ambiguous(&c.path));
    };
    remove_settings(&mut v, &before, &after, binary, script)
        .ok_or_else(|| install::ambiguous(&c.path))?;
    if c.before.is_none() && v.as_object().is_some_and(Map::is_empty) {
        return Ok(None);
    }
    let mut out = serde_json::to_vec_pretty(&v)?;
    out.push(b'\n');
    Ok(Some(out))
}

/// Remove the env key if it still holds our script, our hook entries and the
/// deny rules init added. None when a container has an unexpected type.
fn remove_settings(
    v: &mut Value,
    before: &Value,
    after: &Value,
    binary: &str,
    script: &str,
) -> Option<()> {
    let root = v.as_object_mut()?;
    if before["env"].get(PREFIX).is_none() {
        edit(root, before, "env", |env| {
            let env = env.as_object_mut()?;
            if env.get(PREFIX).and_then(Value::as_str) == Some(script) {
                env.remove(PREFIX);
            }
            Some(())
        })?;
    }
    let entry = json!({"type":"command","command":binary,"args":["hook","claude"]});
    edit(root, before, "hooks", |hooks| {
        let hooks = hooks.as_object_mut()?;
        for (event, _) in groups(binary) {
            if before["hooks"][event].as_array().is_some_and(|a| {
                a.iter()
                    .any(|g| g["hooks"].as_array().is_some_and(|h| h.contains(&entry)))
            }) {
                continue;
            }
            let Some(list) = hooks.get_mut(event) else {
                continue;
            };
            let list = list.as_array_mut()?;
            for group in list.iter_mut() {
                let inner = group.get_mut("hooks").and_then(Value::as_array_mut);
                if let Some(inner) = inner {
                    inner.retain(|h| h != &entry);
                }
            }
            list.retain(|g| !g["hooks"].as_array().is_some_and(Vec::is_empty));
            if list.is_empty() && before["hooks"].get(event).is_none() {
                hooks.remove(event);
            }
        }
        Some(())
    })?;
    let added: Vec<&Value> = after["permissions"]["deny"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| {
            !before["permissions"]["deny"]
                .as_array()
                .is_some_and(|a| a.contains(r))
        })
        .collect();
    edit(root, before, "permissions", |permissions| {
        let permissions = permissions.as_object_mut()?;
        if let Some(deny) = permissions.get_mut("deny") {
            deny.as_array_mut()?.retain(|r| !added.contains(&r));
            if deny.as_array().is_some_and(Vec::is_empty)
                && before["permissions"].get("deny").is_none()
            {
                permissions.remove("deny");
            }
        }
        Some(())
    })
}

/// Apply `change` to `root[key]` when present, then drop it if it became an
/// empty object that did not exist before install.
fn edit(
    root: &mut Map<String, Value>,
    before: &Value,
    key: &str,
    change: impl FnOnce(&mut Value) -> Option<()>,
) -> Option<()> {
    let Some(value) = root.get_mut(key) else {
        return Some(());
    };
    change(value)?;
    if value.as_object().is_some_and(Map::is_empty) && before.get(key).is_none() {
        root.remove(key);
    }
    Some(())
}

/// What init wrote, as found now. Used by status and doctor.
pub struct Check {
    pub script_ok: bool,
    pub prefix_ok: bool,
    pub hooks: usize,
    pub hooks_expected: usize,
    pub rules: usize,
    pub rules_expected: usize,
}

pub fn check(home: &Path, project: &Path) -> Result<Check> {
    let binary = std::env::current_exe()?;
    let script = script_path(home);
    let script_ok = fs::read(&script)
        .ok()
        .and_then(|b| script_binary(&b))
        .is_some_and(|b| b == binary)
        && fs::metadata(&script).is_ok_and(|m| {
            use std::os::unix::fs::PermissionsExt;
            m.permissions().mode() & 0o100 != 0
        });
    let settings = project.join(SETTINGS);
    let v = parse(&install::read_or_empty(&settings)?, &settings).unwrap_or(Value::Null);
    let prefix_ok = binary.to_str().is_some() && v["env"][PREFIX].as_str() == script.to_str();
    let hooks = binary.to_str().map_or(0, |b| {
        groups(b)
            .iter()
            .filter(|(event, group)| {
                v["hooks"][event]
                    .as_array()
                    .is_some_and(|a| a.contains(group))
            })
            .count()
    });
    let expected = deny_rules(&fs::canonicalize(home)?).unwrap_or_default();
    let rules = expected
        .iter()
        .filter(|r| {
            v["permissions"]["deny"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x == r.as_str()))
        })
        .count();
    Ok(Check {
        script_ok,
        prefix_ok,
        hooks,
        hooks_expected: groups("").len(),
        rules,
        rules_expected: expected.len(),
    })
}

pub fn status(home: &Path) -> Result<()> {
    for row in install::read(home, &CLAUDE)? {
        let project = journal::path(&row.project)?;
        let c = check(home, &project)?;
        println!(
            "{}: Claude Code shell prefix {}; script {}; hooks {}/{} point at current binary; deny rules {}/{}",
            row.project,
            if c.prefix_ok { "set" } else { "missing" },
            if c.script_ok {
                "current"
            } else {
                "missing or stale"
            },
            c.hooks,
            c.hooks_expected,
            c.rules,
            c.rules_expected
        );
    }
    Ok(())
}

/// True when an ancestor is `saqta __claude-shell`.
pub fn under_prefix() -> bool {
    let mut pid = std::process::id();
    for _ in 0..64 {
        let Ok(status) = fs::read_to_string(format!("/proc/{pid}/status")) else {
            return false;
        };
        let Some(parent) = status
            .lines()
            .find_map(|l| l.strip_prefix("PPid:")?.trim().parse::<u32>().ok())
        else {
            return false;
        };
        if parent == 0 {
            return false;
        }
        let cmdline = fs::read(format!("/proc/{parent}/cmdline")).unwrap_or_default();
        if cmdline.split(|b| *b == 0).nth(1) == Some(b"__claude-shell") {
            return true;
        }
        pid = parent;
    }
    false
}

/// Doctor checks for the Claude Code installation of the current project.
pub fn doctor(add: &mut dyn FnMut(&str, &str, String)) {
    let inside = std::env::var_os(PREFIX).is_some() || std::env::var_os("CLAUDECODE").is_some();
    let home = match paths::home() {
        Ok(h) => h,
        Err(_) => return,
    };
    let project = install::root(None).ok();
    let row = project.as_ref().and_then(|p| {
        let key = journal::display(p);
        install::read(&home, &CLAUDE)
            .ok()?
            .into_iter()
            .find(|r| r.project == key)
    });
    let (Some(project), Some(_)) = (project.clone(), row) else {
        let own = project.is_some_and(|p| install::refuse_saqta_repository(&p).is_err());
        if inside && own {
            add(
                "Claude Code",
                "info",
                "Saqta can't protect its own repository: its tests run their own supervisors"
                    .into(),
            );
        } else if inside {
            add(
                "Claude Code",
                "warn",
                "this project has no Saqta installation; a person can run saqta init --claude"
                    .into(),
            );
        }
        return;
    };
    match check(&home, &project) {
        Ok(c) => {
            add(
                "Claude Code script",
                if c.script_ok { "ok" } else { "fail" },
                if c.script_ok {
                    format!(
                        "{} runs this saqta binary",
                        journal::display(&script_path(&home))
                    )
                } else {
                    "the shell prefix script is missing or runs another binary; run saqta init --claude".into()
                },
            );
            let settings_ok =
                c.prefix_ok && c.hooks == c.hooks_expected && c.rules == c.rules_expected;
            add(
                "Claude Code settings",
                if settings_ok { "ok" } else { "fail" },
                format!(
                    "shell prefix {}; exec-form hooks {}/{}; deny rules {}/{}{}",
                    if c.prefix_ok { "set" } else { "missing" },
                    c.hooks,
                    c.hooks_expected,
                    c.rules,
                    c.rules_expected,
                    if c.hooks < c.hooks_expected {
                        format!("; {REINSTALL}")
                    } else {
                        String::new()
                    }
                ),
            );
        }
        Err(e) => add("Claude Code settings", "fail", format!("{e:#}")),
    }
    let prefix = under_prefix();
    let supervised = crate::exec::is_supervised();
    let (status, advice) = match (inside, prefix, supervised) {
        (false, false, _) => ("info", "not running inside Claude Code".to_string()),
        (_, true, true) => ("ok", "this command runs under the shell prefix and a supervisor".into()),
        (_, true, false) => ("fail", "this command runs under the shell prefix but no supervisor".into()),
        (true, false, _) => ("fail", "this command did not run through the shell prefix; restart Claude Code in this project".into()),
    };
    add("Claude Code shell", status, advice);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn script_binary_reads_back_the_quoted_path() {
        for p in ["/usr/bin/saqta", "/odd path/it's/saqta"] {
            let bytes = script(Path::new(p));
            assert_eq!(script_binary(&bytes), Some(PathBuf::from(p)));
        }
    }
}
