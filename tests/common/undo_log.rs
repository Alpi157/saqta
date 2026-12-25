//! The state of an undo that stopped, as a resume reads it from its recovery
//! folder: `state.json`, then the complete lines of `state.log`.
use serde_json::{Map, Value};
use std::{fs, path::Path};

/// The whole state. None when the undo wrote none yet.
pub fn undo_state(folder: &Path) -> Option<Value> {
    let mut state = serde_json::from_slice(&fs::read(folder.join("state.json")).ok()?).ok()?;
    let log = fs::read(folder.join("state.log")).unwrap_or_default();
    let complete = &log[..log.iter().rposition(|&b| b == b'\n').unwrap_or(0)];
    for line in complete.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        redo(&mut state, line)?;
    }
    Some(state)
}

/// Every whole state that the log goes through, the one in `state.json` first.
pub fn undo_states(folder: &Path) -> Vec<Value> {
    let state = fs::read(folder.join("state.json")).unwrap();
    let mut states: Vec<Value> = vec![serde_json::from_slice(&state).unwrap()];
    let log = fs::read(folder.join("state.log")).unwrap_or_default();
    for line in log.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        let mut next = states.last().unwrap().clone();
        redo(&mut next, line).unwrap();
        states.push(next);
    }
    states
}

/// Do what a line says. A line of alpha.3 is a whole state.
fn redo(state: &mut Value, line: &[u8]) -> Option<()> {
    let Some(line) = line.strip_prefix(b"+") else {
        // Such a line can only be older than a state with a number.
        if state.get("logged").is_none() {
            *state = serde_json::from_slice(line).ok()?;
        }
        return Some(());
    };
    let line: Map<String, Value> = serde_json::from_slice(line).ok()?;
    let number = line.get("line")?.as_u64()?;
    if state.get("logged").and_then(Value::as_u64) >= Some(number) {
        return Some(());
    }
    state["logged"] = number.into();
    for (field, change) in line {
        match field.as_str() {
            "line" => {}
            "pending" | "units" => tail(&mut state[&field], &change)?,
            "conflicts" | "git_indexes" | "finished" => set(&mut state[&field], &change)?,
            "origins" | "alias_parents" | "repaired_aliases" | "data_handles" | "expected" => {
                map(&mut state[&field], &change)?;
            }
            "completed_through" | "serial" | "effect" | "cursor" | "before" | "steps" | "noted" => {
                state[&field] = change;
            }
            _ => return None,
        }
    }
    Some(())
}

fn tail(list: &mut Value, change: &Value) -> Option<()> {
    let mut items = list.as_array().cloned().unwrap_or_default();
    items.truncate(usize::try_from(change["keep"].as_u64()?).ok()?);
    items.extend(change["then"].as_array()?.iter().cloned());
    *list = items.into();
    Some(())
}

fn edits(change: &Value) -> (bool, Map<String, Value>, Vec<Value>) {
    (
        change["clear"].as_bool().unwrap_or(false),
        change["put"].as_object().cloned().unwrap_or_default(),
        change["drop"].as_array().cloned().unwrap_or_default(),
    )
}

fn set(names: &mut Value, change: &Value) -> Option<()> {
    let (clear, put, drop) = edits(change);
    let mut items = names.as_array().cloned().unwrap_or_default();
    items.retain(|name| !clear && !drop.contains(name));
    for name in put.into_iter().map(|(name, _)| Value::from(name)) {
        if !items.contains(&name) {
            items.push(name);
        }
    }
    *names = items.into();
    Some(())
}

fn map(entries: &mut Value, change: &Value) -> Option<()> {
    let (clear, put, drop) = edits(change);
    let mut items = entries.as_object().cloned().unwrap_or_default();
    items.retain(|name, _| !clear && !drop.iter().any(|d| d == name));
    items.extend(put);
    *entries = items.into();
    Some(())
}
