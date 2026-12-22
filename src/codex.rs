//! Project-local Codex installation and inspection.
use crate::{
    hook,
    install::{self, CODEX, Change, Install, Out, Part},
    journal, paths,
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{fs, os::unix::ffi::OsStrExt, path::Path};

fn command() -> Result<String> {
    Ok(format!(
        "{} hook codex",
        String::from_utf8(hook::quote(std::env::current_exe()?.as_os_str().as_bytes()))?
    ))
}
fn entries(cmd: &str) -> Vec<(&'static str, Value)> {
    [("PreToolUse", "^Bash$"), ("PreToolUse", "^apply_patch$"), ("PostToolUse", "^apply_patch$")].into_iter().map(|(event, matcher)| (event, json!({"matcher":matcher,"hooks":[{"type":"command","command":cmd,"statusMessage":"saqta"}]}))).collect()
}
fn hooks_edit(bytes: &[u8], cmd: &str, remove: bool) -> Result<Vec<u8>> {
    let mut v: Value = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(bytes)?
    };
    let obj = v.as_object_mut().context("hooks.json must be an object")?;
    let hooks = obj
        .entry("hooks")
        .or_insert(json!({}))
        .as_object_mut()
        .context("hooks must be an object")?;
    for (event, entry) in entries(cmd) {
        let array = hooks
            .entry(event)
            .or_insert(json!([]))
            .as_array_mut()
            .context("event hooks must be arrays")?;
        if remove {
            array.retain(|e| e != &entry);
        } else if !array.contains(&entry) {
            array.push(entry);
        }
    }
    let mut out = serde_json::to_vec_pretty(&v)?;
    out.push(b'\n');
    Ok(out)
}
fn config_edit(bytes: &[u8], home: &Path, remove: bool) -> Result<Vec<u8>> {
    use toml_edit::{DocumentMut, Item, Table, value};
    let mut doc = std::str::from_utf8(bytes)?.parse::<DocumentMut>()?;
    let home = home
        .to_str()
        .context("Codex writable_roots needs a UTF-8 SAQTA_HOME")?;
    if doc.get("sandbox_workspace_write").is_none() {
        doc["sandbox_workspace_write"] = Item::Table(Table::new());
    }
    let table = doc
        .get_mut("sandbox_workspace_write")
        .and_then(Item::as_table_like_mut)
        .context("sandbox_workspace_write must be a table")?;
    if table.get("writable_roots").is_none() {
        table.insert("writable_roots", value(toml_edit::Array::new()));
    }
    let array = table
        .get_mut("writable_roots")
        .and_then(Item::as_array_mut)
        .context("writable_roots must be an array")?;
    if remove {
        for i in (0..array.len()).rev() {
            if array.get(i).and_then(|v| v.as_str()) == Some(home) {
                array.remove(i);
            }
        }
    } else if !array.iter().any(|v| v.as_str() == Some(home)) {
        array.push(home);
    }
    Ok(doc.to_string().into_bytes())
}
/// Uninstall Codex from the project recorded as `key`.
pub fn remove(home: &Path, key: &str, out: &mut Out) -> Result<()> {
    let mut rows = install::read(home, &CODEX)?;
    let plan = install::plan_removal(&rows, key, |c, current, cmd| {
        remove_owned(c, current, cmd, home)
    })?;
    match plan {
        Some(plan) => install::remove(home, &CODEX, &mut rows, plan, out),
        None => {
            install::nothing_installed(key, out);
            Ok(())
        }
    }
}
pub fn init(home: &Path, project: &Path, out: &mut Out) -> Result<()> {
    let mut rows = install::read(home, &CODEX)?;
    let key = journal::display(project);
    if rows.iter().any(|r| r.project == key) {
        out.line(format_args!("Already configured {}", key));
        next_steps(out);
        return Ok(());
    }
    let cmd = command()?;
    let codex = project.join(".codex");
    let hooks = codex.join("hooks.json");
    let config = codex.join("config.toml");
    install::refuse_symlinks(&[&codex, &hooks, &config], "Codex")?;
    fs::create_dir_all(&codex)?;
    let mut changes = Vec::new();
    install::record(
        hooks.clone(),
        hooks_edit(&install::read_or_empty(&hooks)?, &cmd, false)?,
        &mut changes,
        out,
    )?;
    install::record(
        config.clone(),
        config_edit(&install::read_or_empty(&config)?, home, false)?,
        &mut changes,
        out,
    )?;
    install::exclude(
        project,
        &[".codex/hooks.json", ".codex/config.toml"],
        &mut changes,
        out,
    )?;
    install::commit(
        home,
        &CODEX,
        &mut rows,
        Install {
            project: key.clone(),
            changes,
            command: cmd,
        },
        out,
    )?;
    out.line(format_args!("Recorded project {}", key));
    next_steps(out);
    Ok(())
}
fn next_steps(out: &mut Out) {
    out.line(format_args!("Open Codex in this project, type /hooks, and trust the three saqta hooks. Then run `saqta doctor` through Codex to check that protection works inside the sandbox."));
}
pub fn status() -> Result<i32> {
    let home = paths::home_to_read()?;
    let cmd = command()?;
    for row in install::read(&home, &CODEX)? {
        let project = journal::path(&row.project)?;
        let v: Value =
            journal::read_json_optional(&project.join(".codex/hooks.json"))?.unwrap_or(Value::Null);
        let present = entries(&cmd)
            .iter()
            .filter(|(event, e)| v["hooks"][event].as_array().is_some_and(|a| a.contains(e)))
            .count();
        for (event, expected) in entries(&cmd) {
            let matching = v["hooks"][event]
                .as_array()
                .and_then(|a| a.iter().find(|e| e["matcher"] == expected["matcher"]));
            println!(
                "  {event} {}: present {}; current binary {}",
                expected["matcher"],
                matching.is_some(),
                v["hooks"][event]
                    .as_array()
                    .is_some_and(|a| a.contains(&expected))
            );
        }
        let config = fs::read(project.join(".codex/config.toml")).unwrap_or_default();
        let writable = config_edit(&config, &home, false).is_ok_and(|b| b == config);
        println!(
            "{}: hooks {present}/3 point at current binary; writable root {}",
            row.project,
            if writable { "set" } else { "missing" }
        );
    }
    crate::claude::install::status(&home)?;
    crate::claude::calls::status(&home);
    crate::gc::status(&home)?;
    journal::log(5, false)
}

// Undo the exact changed span when surrounding bytes have been edited. Without
// one such span, take out the entries themselves. A file that holds none stays.
fn remove_owned(c: &Change, current: &[u8], cmd: &str, home: &Path) -> Result<Part> {
    let hooks = c.path.ends_with("hooks.json");
    if !hooks && !c.path.ends_with("config.toml") {
        return install::remove_lines(c, current);
    }
    if let Some(out) = install::remove_span(c, current) {
        return Ok(Part::Restore(out));
    }
    let left = if hooks {
        remove_hooks(current, cmd, c.before.as_deref().unwrap_or_default())
    } else {
        remove_root(current, home)
    };
    let left = left.map_err(|e| {
        // A TOML error goes on for lines, with a picture of the place.
        let reason = e.to_string();
        let reason = reason.lines().next().unwrap_or("it can't be parsed");
        install::fix_by_hand(format_args!("{}: {reason}", c.path))
    })?;
    Ok(if left == current {
        Part::Clean
    } else {
        Part::Restore(left)
    })
}
fn remove_root(bytes: &[u8], home: &Path) -> Result<Vec<u8>> {
    // toml_edit retains user comments and formatting for the other values.
    let left = config_edit(bytes, home, true)?;
    let doc = std::str::from_utf8(bytes)?.parse::<toml_edit::DocumentMut>()?;
    let there = doc
        .get("sandbox_workspace_write")
        .and_then(|t| t.get("writable_roots"))
        .and_then(toml_edit::Item::as_array)
        .is_some_and(|roots| roots.iter().any(|r| r.as_str() == home.to_str()));
    // Without our root, the edit would still add an empty list.
    Ok(if there { left } else { bytes.to_vec() })
}
fn json_end(bytes: &[u8], start: usize) -> Result<usize> {
    let mut stream =
        serde_json::Deserializer::from_slice(&bytes[start..]).into_iter::<serde::de::IgnoredAny>();
    stream.next().context("missing JSON value")??;
    Ok(start + stream.byte_offset())
}
fn skip(bytes: &[u8], mut i: usize) -> usize {
    while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    i
}
fn members(bytes: &[u8], start: usize) -> Result<Vec<(String, usize, usize)>> {
    let mut i = skip(bytes, start + 1);
    let mut result = Vec::new();
    while bytes.get(i) != Some(&b'}') {
        let end = json_end(bytes, i)?;
        let key: String = serde_json::from_slice(&bytes[i..end])?;
        i = skip(bytes, end);
        if bytes.get(i) != Some(&b':') {
            bail!("invalid JSON object");
        }
        i = skip(bytes, i + 1);
        let end = json_end(bytes, i)?;
        result.push((key, i, end));
        i = skip(bytes, end);
        if bytes.get(i) == Some(&b',') {
            i = skip(bytes, i + 1);
        } else {
            break;
        }
    }
    Ok(result)
}
fn remove_hooks(bytes: &[u8], cmd: &str, original: &[u8]) -> Result<Vec<u8>> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let _: Value = serde_json::from_slice(bytes)?;
    let before: Value = if original.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(original)?
    };
    let mut out = bytes.to_vec();
    loop {
        let bytes = &out;
        let Some((_, hooks, _)) = members(bytes, skip(bytes, 0))?
            .into_iter()
            .find(|(k, _, _)| k == "hooks")
        else {
            break;
        };
        let mut remove = None;
        'events: for (event, start, _) in members(bytes, hooks)? {
            if !matches!(event.as_str(), "PreToolUse" | "PostToolUse") {
                continue;
            }
            let mut i = skip(bytes, start + 1);
            let mut previous = None;
            while bytes.get(i) != Some(&b']') {
                let end = json_end(bytes, i)?;
                let v: Value = serde_json::from_slice(&bytes[i..end])?;
                let next = skip(bytes, end);
                if entries(cmd).iter().any(|(e, entry)| {
                    *e == event
                        && *entry == v
                        && !before["hooks"][&event]
                            .as_array()
                            .is_some_and(|a| a.contains(entry))
                }) {
                    remove = Some(if bytes.get(next) == Some(&b',') {
                        (i, next + 1)
                    } else {
                        (previous.unwrap_or(i), end)
                    });
                    break 'events;
                }
                if bytes.get(next) == Some(&b',') {
                    previous = Some(next);
                    i = skip(bytes, next + 1);
                } else {
                    break;
                }
            }
        }
        if let Some((a, b)) = remove {
            out.drain(a..b);
        } else {
            break;
        }
    }
    let _: Value = serde_json::from_slice(&out)?;
    Ok(out)
}
