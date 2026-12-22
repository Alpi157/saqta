//! Setting up Claude Code in a project, removing it, status and doctor checks.
use crate::{
    hook,
    install::{self, CLAUDE, Change, Install, Out, Part, Removal},
    journal, paths,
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
/// Claude Code runs no hook at all where this is true. Init sets it to false,
/// because the project's own file wins over the shared and the personal one
/// (decision 0063).
const HOOKS_OFF: &str = "disableAllHooks";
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
    let (files, folders): (Vec<_>, Vec<_>) = paths::protected_configs()
        .into_iter()
        .partition(|p| p.is_file());
    // A folder's rule covers the files in it. A config.toml that links to a
    // file elsewhere needs its own.
    let files = files.into_iter().filter(|file| {
        let mut covered = folders.iter().map(PathBuf::as_path).chain([home]);
        !covered.any(|folder| file.starts_with(folder))
    });
    for (paths, directory) in [(folders.clone(), true), (files.collect(), false)] {
        for p in paths {
            let rule = absolute_rule(&p, directory)?;
            if !rules.contains(&rule) {
                rules.push(rule);
            }
        }
    }
    Ok(rules)
}

/// Every deny rule that init writes, or that an older Saqta wrote: it gave a
/// config.toml inside a covered folder a rule of its own.
fn known_rules(home: &Path) -> Result<Vec<Value>> {
    let mut rules = deny_rules(home)?;
    for p in paths::protected_configs() {
        rules.extend(absolute_rule(&p.join("config.toml"), false));
    }
    Ok(rules.into_iter().map(Value::from).collect())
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

/// The settings files Claude Code reads for a project. A key in one wins over
/// the same key in a later one. `claude --settings` and managed settings win
/// over them all, and Saqta doesn't look at those.
fn layers(project: &Path) -> Vec<PathBuf> {
    let mut files = vec![
        project.join(SETTINGS),
        project.join(".claude/settings.json"),
    ];
    files.extend(paths::user_home().map(|h| h.join(".claude/settings.json")));
    files
}

/// Refuse when any settings file Claude Code reads names another prefix, or
/// when the project's own file turns hooks off. Returns the file that turns
/// them off for the project when it's one that Saqta's setting overrides.
fn refuse_conflicts(project: &Path, script: &str) -> Result<Option<PathBuf>> {
    let mut hooks = None;
    for file in layers(project) {
        let bytes = install::read_or_empty(&file)?;
        let v = parse(&bytes, &file)?;
        if let Some(other) = v["env"].get(PREFIX)
            && other.as_str() != Some(script)
        {
            bail!(
                "{} already sets {PREFIX} to {other}. Saqta never chains shell prefixes. Remove that setting, then run saqta init again",
                journal::display(&file)
            );
        }
        let Some(off) = v.get(HOOKS_OFF) else {
            continue;
        };
        if !file.ends_with(SETTINGS) {
            hooks.get_or_insert((file, off == true));
        } else if off != false {
            bail!(
                "{} already sets {HOOKS_OFF} to {off}. Saqta needs hooks to tell Claude's commands from yours. Remove that setting, then run saqta init again",
                journal::display(&file)
            );
        }
    }
    Ok(hooks.and_then(|(file, off)| off.then_some(file)))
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
    v.as_object_mut()
        .context("settings must be an object")?
        .entry(HOOKS_OFF)
        .or_insert(json!(false));
    let mut out = serde_json::to_vec_pretty(&v)?;
    out.push(b'\n');
    Ok(out)
}

/// Uninstall Claude Code from the project `key`: recorded, or one that holds
/// Saqta's entries without a receipt. The last one also takes the shared
/// prefix script.
pub fn remove(home: &Path, key: &str, out: &mut Out) -> Result<()> {
    let mut rows = install::read(home, &CLAUDE)?;
    let binary = rows.iter().find(|r| r.project == key);
    if let Some(binary) = binary.map(|r| r.command.clone()) {
        adopt(home, &journal::path(key)?, &mut rows, &binary)?;
    } else if adopt_unrecorded(home, key, &mut rows)? {
        out.line(format_args!(
            "Found Saqta's settings in {key} without a receipt, as a moved or copied project has them"
        ));
    }
    let Some(plan) = plan_removal(home, &rows, key)? else {
        install::nothing_installed(key, out);
        return Ok(());
    };
    install::remove(home, &CLAUDE, &mut rows, plan, out)?;
    if rows.is_empty() {
        let script = script_path(home);
        match fs::remove_file(&script) {
            Ok(()) => out.line(format_args!("Removed {}", journal::display(&script))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn plan_removal(home: &Path, rows: &[Install], key: &str) -> Result<Option<Removal>> {
    let script = script_path(home);
    let script = utf8(&script, "SAQTA_HOME")?;
    install::plan_removal(rows, key, |c, current, binary| {
        remove_owned(c, current, binary, script)
    })
}

/// Set up Claude Code, or repair a setup that isn't what this Saqta writes.
/// Settings are never upgraded in place: uninstall's exact-byte guarantee
/// depends on the recorded bytes, so a repair removes and installs again. A
/// project that holds Saqta's entries without a receipt gets one first.
pub fn init(home: &Path, project: &Path, out: &mut Out) -> Result<()> {
    let key = journal::display(project);
    let mut rows = install::read(home, &CLAUDE)?;
    let binary = std::env::current_exe()?;
    let binary_text = utf8(&binary, "the saqta binary path")?.to_owned();
    let script_text = utf8(&script_path(home), "SAQTA_HOME")?.to_owned();
    let claude = project.join(".claude");
    let settings = project.join(SETTINGS);
    // Every refusal, uninstall's first, comes before anything is written.
    let adopted = adopt(home, project, &mut rows, &binary_text)?;
    let configured = rows.iter().any(|r| r.project == key);
    let reason = if configured {
        outdated(home, project, &binary)?
    } else {
        None
    };
    let repair = match reason {
        Some(reason) => plan_removal(home, &rows, &key)?.map(|plan| (plan, reason)),
        None => None,
    };
    install::refuse_symlinks(&[&claude, &settings], "Claude Code")?;
    let overridden = refuse_conflicts(project, &script_text)?;
    let rules = deny_rules(&fs::canonicalize(home)?)?;
    let reinstall = !configured || repair.is_some();
    if adopted {
        install::save(home, &CLAUDE, &rows)?;
        out.line(format_args!(
            "{key} already held Saqta's settings, as a moved or copied project does; they are recorded now"
        ));
    }
    if let Some((plan, reason)) = repair {
        out.line(format_args!("Repairing {key}: {reason}"));
        // The prefix script stays: a running Claude Code uses it meanwhile.
        install::remove(home, &CLAUDE, &mut rows, plan, out)?;
    }
    let (script, written) = write_script(home, &binary)?;
    if written {
        out.line(format_args!("Wrote {}", journal::display(&script)));
    }
    if !reinstall {
        let state = if adopted {
            "Recorded project"
        } else {
            "Already configured"
        };
        out.line(format_args!("{state} {key}"));
        next_steps(overridden.as_deref(), out);
        return Ok(());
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
    install::record(settings, after, &mut changes, out)?;
    install::exclude(project, &[SETTINGS], &mut changes, out)?;
    install::commit(
        home,
        &CLAUDE,
        &mut rows,
        Install {
            project: key.clone(),
            changes,
            command: binary_text,
        },
        out,
    )?;
    out.line(format_args!("Recorded project {key}"));
    next_steps(overridden.as_deref(), out);
    Ok(())
}

/// Why a configured project needs a repair, if it does: its hooks, prefix or
/// deny rules aren't the ones this binary writes, or the shared script runs
/// another binary. A script that is only missing is simply written again.
fn outdated(home: &Path, project: &Path, binary: &Path) -> Result<Option<String>> {
    const OTHER: &str = " (another saqta binary)";
    let c = check(home, project)?;
    let elsewhere = fs::read(script_path(home))
        .ok()
        .and_then(|b| script_binary(&b))
        .is_some_and(|b| b != binary);
    if !elsewhere && c.settings_ok() {
        return Ok(None);
    }
    let settings = project.join(SETTINGS);
    let gone = install::missing(&settings);
    let mut parts = Vec::new();
    if !c.prefix_ok && !gone {
        parts.push("shell prefix".into());
    }
    if elsewhere {
        parts.push(format!("script{OTHER}"));
    } else if !c.script_ok {
        parts.push("script".into());
    }
    if c.hooks != c.hooks_expected && !gone {
        let v = parse(&install::read_or_empty(&settings)?, &settings).unwrap_or(Value::Null);
        let other = if runs_another(&v, binary) { OTHER } else { "" };
        parts.push(format!("hooks {}/{}{other}", c.hooks, c.hooks_expected));
    }
    if c.rules != c.rules_expected && !gone {
        parts.push(format!("deny rules {}/{}", c.rules, c.rules_expected));
    }
    if !gone {
        parts.extend(c.hooks_off());
    }
    let mut reasons = Vec::new();
    if gone {
        reasons.push("its Claude Code settings file is gone".to_owned());
    }
    if !parts.is_empty() {
        reasons.push(format!("out of date: {}", parts.join(", ")));
    }
    Ok(Some(reasons.join("; ")))
}

/// Whether one of Saqta's hooks in these settings runs another saqta.
fn runs_another(settings: &Value, binary: &Path) -> bool {
    let groups = settings["hooks"].as_object().into_iter().flatten();
    groups
        .flat_map(|(_, groups)| groups.as_array().into_iter().flatten())
        .flat_map(|group| group["hooks"].as_array().into_iter().flatten())
        .filter(|entry| is_saqta_hook(entry))
        .any(|entry| entry["command"].as_str().map(Path::new) != Some(binary))
}

/// An exec-form entry that runs `saqta hook claude`, wherever that saqta is.
fn is_saqta_hook(entry: &Value) -> bool {
    let Some(command) = entry["command"].as_str() else {
        return false;
    };
    let name = Path::new(command).file_name().unwrap_or_default();
    // saqta-VERSION-TARGET is the name of a downloaded release file.
    entry["args"] == json!(["hook", "claude"])
        && (name == "saqta" || name.as_bytes().starts_with(b"saqta-"))
}

/// `overridden` is the file whose setting to run no hooks lost to Saqta's.
fn next_steps(overridden: Option<&Path>, out: &mut Out) {
    if let Some(file) = overridden {
        out.line(format_args!(
            "{} turns hooks off ({HOOKS_OFF}), but Saqta needs them: all hooks run in this project now, your own included.",
            journal::display(file)
        ));
    }
    out.line(format_args!(
        "Restart Claude Code in this project, then ask Claude to run `saqta doctor`."
    ));
    out.line(format_args!(
        "Saqta protects no other project until you run saqta init there."
    ));
}

/// Remove only what init provably added to a file that changed since.
fn remove_owned(c: &Change, current: &[u8], binary: &str, script: &str) -> Result<Part> {
    if !c.path.ends_with(SETTINGS) {
        return install::remove_lines(c, current);
    }
    let path = journal::path(&c.path)?;
    let before = parse(c.before.as_deref().unwrap_or_default(), &path)?;
    let after = parse(&c.after, &path)?;
    let rules: Vec<Value> = deny_list(&after)
        .filter(|r| !deny_list(&before).any(|b| b == *r))
        .cloned()
        .collect();
    let mut v = parse(current, &path).map_err(install::fix_by_hand)?;
    let ours = Ours {
        binary,
        script,
        rules: &rules,
        hooks_on: after[HOOKS_OFF] == false && before.get(HOOKS_OFF).is_none(),
    };
    if !ours.take_out(&mut v, &before, &path)? {
        return Ok(Part::Clean);
    }
    left(&v, c.before.is_none())
}

/// What stays of the settings. A file init created goes when that is nothing.
fn left(v: &Value, created: bool) -> Result<Part> {
    if created && v.as_object().is_some_and(Map::is_empty) {
        return Ok(Part::Delete);
    }
    let mut out = serde_json::to_vec_pretty(v)?;
    out.push(b'\n');
    Ok(Part::Restore(out))
}

/// Make the project's receipt cover every entry of Saqta's. A moved or copied
/// project has them without a receipt, and an older Saqta then recorded them as
/// the person's. Returns whether there were any. Only `rows` changes here.
fn adopt(home: &Path, project: &Path, rows: &mut Vec<Install>, binary: &str) -> Result<bool> {
    if install::missing(project) {
        return Ok(false);
    }
    let (key, settings) = (journal::display(project), project.join(SETTINGS));
    let path = journal::display(&settings);
    let row = rows.iter().position(|r| r.project == key);
    let change = row.and_then(|i| rows[i].changes.iter().position(|c| c.path == path));
    // What the receipt calls the person's, or without one all there is.
    let bytes = match (row, change) {
        (Some(i), Some(j)) => rows[i].changes[j].before.clone().unwrap_or_default(),
        _ => install::read_or_empty(&settings)?,
    };
    let before = match without_ours(home, &settings, &bytes, binary)? {
        Part::Restore(before) => Some(before),
        Part::Delete => None,
        Part::Clean | Part::Gone => return Ok(false),
    };
    let line = install::adopt_line(project, SETTINGS, rows)?;
    let i = row.unwrap_or_else(|| {
        rows.push(Install {
            project: key,
            changes: Vec::new(),
            command: binary.to_owned(),
        });
        rows.len() - 1
    });
    match change {
        Some(j) => rows[i].changes[j].before = before,
        None => rows[i].changes.push(Change {
            path,
            before,
            after: bytes,
        }),
    }
    rows[i].changes.extend(line);
    Ok(true)
}

/// Whether the project holds Saqta's entries but has no receipt. Fails when
/// that can't be told.
pub fn holds_unrecorded(home: &Path, key: &str) -> Result<bool> {
    adopt_unrecorded(home, key, &mut install::read(home, &CLAUDE)?)
}

/// `adopt` for uninstall, in a project that has no receipt and may never have
/// had one: settings that can't be parsed matter only when they name Saqta.
fn adopt_unrecorded(home: &Path, key: &str, rows: &mut Vec<Install>) -> Result<bool> {
    use io::ErrorKind::{IsADirectory, NotADirectory, NotFound};
    if rows.iter().any(|r| r.project == key) {
        return Ok(false);
    }
    let project = journal::path(key)?;
    let settings = project.join(SETTINGS);
    let bytes = match fs::read(&settings) {
        Ok(bytes) => bytes,
        Err(e) if matches!(e.kind(), NotFound | NotADirectory | IsADirectory) => return Ok(false),
        Err(e) => return Err(install::unreadable(&settings, &e)),
    };
    let binary = std::env::current_exe()?.to_string_lossy().into_owned();
    let store = journal::display(home);
    let named = ["saqta", &binary, &store].iter().any(|name| {
        bytes
            .windows(name.len())
            .any(|bytes| bytes == name.as_bytes())
    });
    match adopt(home, &project, rows, &binary) {
        Err(_) if !named => Ok(false),
        found => found,
    }
}

/// The settings without Saqta's entries, for a file that has no receipt. The
/// general deny rules and the setting that keeps hooks on could be the person's
/// own. They count as Saqta's only beside an entry that nobody else writes: the prefix, a hook, or the rule
/// that names this store.
fn without_ours(home: &Path, path: &Path, bytes: &[u8], binary: &str) -> Result<Part> {
    let mut v = parse(bytes, path).map_err(install::fix_by_hand)?;
    let (home, script) = (fs::canonicalize(home)?, script_path(home));
    let nothing = json!({});
    // A store that no rule can name has none here.
    let store: Vec<Value> = absolute_rule(&home, true)
        .map(Value::from)
        .into_iter()
        .collect();
    let mut ours = Ours {
        binary,
        script: utf8(&script, "SAQTA_HOME")?,
        rules: &store,
        hooks_on: false,
    };
    if !ours.take_out(&mut v, &nothing, path)? {
        return Ok(Part::Clean);
    }
    let rules = known_rules(&home)?;
    ours.rules = &rules;
    ours.hooks_on = true;
    ours.take_out(&mut v, &nothing, path)?;
    left(&v, true)
}

fn deny_list(settings: &Value) -> impl Iterator<Item = &Value> {
    let deny = settings["permissions"]["deny"].as_array();
    deny.into_iter().flatten()
}

/// Which entries in a settings file are Saqta's.
struct Ours<'a> {
    binary: &'a str,
    script: &'a str,
    rules: &'a [Value],
    /// Whether a setting that keeps hooks on is.
    hooks_on: bool,
}
impl Ours<'_> {
    /// A moved project may name an older saqta, and the binary init used may
    /// have another name.
    fn is_hook(&self, entry: &Value) -> bool {
        is_saqta_hook(entry)
            || (entry["args"] == json!(["hook", "claude"]) && entry["command"] == self.binary)
    }

    /// Take Saqta's entries out of `v`, and what that empties unless `before`
    /// had it. Returns whether there were any. Fails when a container has a
    /// type that init never leaves.
    fn take_out(&self, v: &mut Value, before: &Value, path: &Path) -> Result<bool> {
        self.take_out_each(v, before)
            .map_err(|e| install::fix_by_hand(format_args!("{}: {e}", journal::display(path))))
    }

    fn take_out_each(&self, v: &mut Value, before: &Value) -> Result<bool> {
        let root = v.as_object_mut().context("it must hold a JSON object")?;
        let env = edit(root, before, "env", |env| {
            let ours = env.get(PREFIX).and_then(Value::as_str) == Some(self.script);
            if ours {
                env.remove(PREFIX);
            }
            Ok(ours)
        })?;
        let hooks = edit(root, before, "hooks", |hooks| {
            for (event, _) in groups("") {
                if hooks.get(event).is_some_and(|l| !l.is_array()) {
                    bail!("hooks.{event} must be an array");
                }
            }
            let mut any = false;
            hooks.retain(|event, list| {
                let Some(list) = list.as_array_mut() else {
                    return true;
                };
                let ours = self.take_hooks(list);
                any |= ours;
                !(ours && list.is_empty() && before["hooks"].get(event).is_none())
            });
            Ok(any)
        })?;
        let rules = edit(root, before, "permissions", |permissions| {
            let Some(deny) = permissions.get_mut("deny") else {
                return Ok(false);
            };
            let deny = deny
                .as_array_mut()
                .context("permissions.deny must be an array")?;
            let all = deny.len();
            deny.retain(|r| !self.rules.contains(r));
            let ours = deny.len() < all;
            if ours && deny.is_empty() && before["permissions"].get("deny").is_none() {
                permissions.remove("deny");
            }
            Ok(ours)
        })?;
        let on = self.hooks_on && root.get(HOOKS_OFF).is_some_and(|off| off == false);
        if on {
            root.remove(HOOKS_OFF);
        }
        Ok(env || hooks || rules || on)
    }

    /// Take Saqta's entries out of one event's groups, and the groups that
    /// this empties.
    fn take_hooks(&self, groups: &mut Vec<Value>) -> bool {
        let mut any = false;
        groups.retain_mut(|group| {
            let Some(entries) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                return true;
            };
            let all = entries.len();
            entries.retain(|e| !self.is_hook(e));
            let ours = entries.len() < all;
            any |= ours;
            !(ours && entries.is_empty())
        });
        any
    }
}

/// Apply `change` to the object `root[key]` when present. When it took
/// something out and left nothing, the object goes too, unless `before` had it.
fn edit(
    root: &mut Map<String, Value>,
    before: &Value,
    key: &str,
    change: impl FnOnce(&mut Map<String, Value>) -> Result<bool>,
) -> Result<bool> {
    let Some(value) = root.get_mut(key) else {
        return Ok(false);
    };
    let object = value
        .as_object_mut()
        .with_context(|| format!("{key} must be an object"))?;
    let ours = change(object)?;
    if ours && object.is_empty() && before.get(key).is_none() {
        root.remove(key);
    }
    Ok(ours)
}

/// What init wrote, as found now. Used by status and doctor.
pub struct Check {
    pub script_ok: bool,
    pub prefix_ok: bool,
    pub hooks: usize,
    pub hooks_expected: usize,
    pub rules: usize,
    pub rules_expected: usize,
    /// What the project's own settings say about turning hooks off.
    off: Option<Value>,
}
impl Check {
    fn settings_ok(&self) -> bool {
        self.prefix_ok
            && self.hooks == self.hooks_expected
            && self.rules == self.rules_expected
            && self.hooks_off().is_none()
    }

    /// Why hooks may not run, unless the project's own settings keep them on.
    fn hooks_off(&self) -> Option<String> {
        match &self.off {
            None => Some(format!("{HOOKS_OFF} missing")),
            Some(off) => (off != false).then(|| format!("{HOOKS_OFF} is {off}")),
        }
    }

    /// What doctor says to do about settings that aren't ok. Init refuses a
    /// file that turns hooks off.
    fn repair(&self, project: &Path) -> String {
        if self.off.as_ref().is_some_and(|off| off != false) {
            format!(
                ", so Claude Code runs no hooks. Remove that setting from {}, then run saqta init",
                journal::display(&project.join(SETTINGS))
            )
        } else {
            "; run saqta init".into()
        }
    }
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
        off: v.get(HOOKS_OFF).cloned(),
    })
}

pub fn status(home: &Path) -> Result<()> {
    for row in install::read(home, &CLAUDE)? {
        let project = journal::path(&row.project)?;
        let c = check(home, &project)?;
        println!(
            "{}: Claude Code shell prefix {}; script {}; hooks {}/{} point at current binary; deny rules {}/{}{}",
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
            c.rules_expected,
            c.hooks_off()
                .map_or(String::new(), |off| format!("; {off}"))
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

/// The variables in Claude Code's settings that turn Saqta off, or part of it,
/// as doctor says it. Such a setting is a choice, so nothing refuses it. A file
/// that can't be read has no say here.
fn switched_off(project: &Path) -> Vec<String> {
    let settings: Vec<(PathBuf, Value)> = layers(project)
        .into_iter()
        .filter_map(|file| {
            let v = parse(&fs::read(&file).ok()?, &file).ok()?;
            Some((file, v))
        })
        .collect();
    let switches = [
        (
            "SAQTA_OFF",
            "1",
            "Saqta is off in Claude Code here: commands run without it and its hooks do nothing",
        ),
        (
            "SAQTA_RULES",
            "off",
            "the rules R1 to R7 are off in Claude Code here: Saqta keeps old versions for undo, but stops nothing and puts nothing back",
        ),
    ];
    let mut found = Vec::new();
    for (name, value, effect) in switches {
        let set = settings
            .iter()
            .find_map(|(file, v)| Some((file, v["env"].get(name)?)));
        if let Some((file, set)) = set
            // Claude Code makes text of a number.
            && set.as_str().map_or_else(|| set.to_string(), str::to_owned) == value
        {
            found.push(format!(
                "{name}={value} in {}, so {effect}. To turn it on again, remove that setting",
                journal::display(file)
            ));
        }
    }
    found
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
                "this project has no Saqta installation; a person can run saqta init".into(),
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
                    "the shell prefix script is missing or runs another binary; run saqta init"
                        .into()
                },
            );
            let settings_ok = c.settings_ok();
            add(
                "Claude Code settings",
                if settings_ok { "ok" } else { "fail" },
                format!(
                    "shell prefix {}; exec-form hooks {}/{}; deny rules {}/{}{}{}",
                    if c.prefix_ok { "set" } else { "missing" },
                    c.hooks,
                    c.hooks_expected,
                    c.rules,
                    c.rules_expected,
                    c.hooks_off()
                        .map_or(String::new(), |off| format!("; {off}")),
                    if settings_ok {
                        String::new()
                    } else {
                        c.repair(&project)
                    }
                ),
            );
        }
        Err(e) => add("Claude Code settings", "fail", format!("{e:#}")),
    }
    for advice in switched_off(&project) {
        add("Claude Code env", "warn", advice);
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
