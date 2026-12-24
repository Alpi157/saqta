//! The records of one session's other commands, read once per assessment.
//!
//! The ownership tests in `ownership.rs` need, for each earlier command of the
//! session: who ran it, its effects in order, its post-states, its births and
//! where its kept copies are. A record that can't be read never causes an
//! error. It only leaves that command out, so a test that needed it fails.
use super::Birth;
use crate::{
    hold,
    journal::{self, Effect, Meta, State},
};
use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

/// One finished agent command: a candidate for the ownership tests.
#[cfg_attr(test, derive(Debug))]
pub(super) struct Command {
    pub(super) id: u64,
    /// A Claude Code file call or a Codex patch. Its effects come from
    /// comparing before and after, so they have no system call order.
    pub(super) tool: bool,
    pub(super) start_ns: u64,
    /// None while the command's background part still runs. Its foreground
    /// post-states are sealed already.
    pub(super) end_ns: Option<u64>,
    /// Applied effects, in order, without gaps, blocks and failed outcomes.
    pub(super) effects: Vec<Effect>,
    pub(super) posts: BTreeMap<String, Option<State>>,
    pub(super) births: HashSet<Birth>,
    pub(super) quarantine: PathBuf,
    /// Paths of "not protected" and failed-lookup records. An empty string
    /// stands for a record whose path Saqta couldn't read.
    pub(super) unclear: Unclear,
    /// A Codex patch's moves: destination to source.
    pub(super) moves: HashMap<String, String>,
    /// Effect positions by recorded path, built on first use.
    pub(super) by_path: OnceCell<HashMap<String, Vec<usize>>>,
}

impl Command {
    /// Positions of the effects whose first or second path is `path`, in order.
    pub(super) fn touching(&self, path: &str) -> &[usize] {
        self.by_path
            .get_or_init(|| {
                let mut index: HashMap<String, Vec<usize>> = HashMap::new();
                for (i, e) in self.effects.iter().enumerate() {
                    index.entry(e.path.clone()).or_default().push(i);
                    if !e.path2.is_empty() && e.path2 != e.path {
                        index.entry(e.path2.clone()).or_default().push(i);
                    }
                }
                index
            })
            .get(path)
            .map_or(&[], Vec::as_slice)
    }
}

/// The names that a command's records say nothing certain about.
#[derive(Default)]
#[cfg_attr(test, derive(Debug))]
pub(super) struct Unclear {
    /// A record names no path: every name is unclear.
    all: bool,
    names: HashSet<String>,
    paths: HashSet<PathBuf>,
}

impl Unclear {
    pub(super) fn add(&mut self, name: String) {
        self.all |= name.is_empty();
        self.paths.extend(journal::path(&name).ok());
        self.names.insert(name);
    }
    /// The name itself, or a folder above it.
    pub(super) fn about(&self, name: &str) -> bool {
        self.all
            || self.names.contains(name)
            || (!self.paths.is_empty()
                && journal::path(name)
                    .is_ok_and(|path| path.ancestors().any(|above| self.paths.contains(above))))
    }
}

/// What a test may rely on from the session's other commands.
#[derive(Default)]
pub(super) struct History {
    pub(super) agents: Vec<Command>,
    /// Every file state a person's command of the session recorded as changed.
    pub(super) person_files: Vec<State>,
    /// A person's command whose records couldn't be read.
    pub(super) person_unreadable: bool,
    /// Paths of file calls and patches that haven't closed.
    pub(super) open: BTreeSet<String>,
    /// How many session commands were read. Each one is read once.
    pub(super) commands_read: usize,
}

impl History {
    pub(super) fn load(home: &Path, session: &str, current: u64) -> Self {
        let mut history = Self::default();
        // The session's own list: the cost follows the session, not the store.
        let Ok(commands) = crate::sessions::commands(home, session) else {
            return history;
        };
        for (id, folder, meta) in commands {
            if id == current {
                continue;
            }
            history.commands_read += 1;
            if meta.origin.as_deref() == Some("person") {
                history.read_person(&folder);
            } else {
                history.read_agent(home, id, &meta, &folder);
            }
        }
        history
    }

    fn read_person(&mut self, folder: &Path) {
        match journal::read_effects(folder) {
            Ok(effects) => {
                // An entry whose kept version is gone or is another file
                // doesn't say which file the person's command changed.
                self.person_unreadable |= effects.iter().any(|e| e.fault.is_some());
                self.person_files.extend(
                    effects
                        .into_iter()
                        .flat_map(|e| [e.note.before, e.note.before2])
                        .flatten(),
                );
            }
            Err(_) => self.person_unreadable = true,
        }
    }

    fn read_agent(&mut self, home: &Path, id: u64, meta: &Meta, folder: &Path) {
        let tool =
            folder.join("claude-call.json").exists() || folder.join("hook-reference").exists();
        let end: Option<journal::End> = journal::read_json_optional(&folder.join("end"))
            .ok()
            .flatten();
        if tool && end.is_none() {
            self.open.extend(open_paths(folder));
            return;
        }
        let sealed =
            folder.join("post.log").exists() || folder.join("recovered-post.json").exists();
        // An undone command's changes are gone. A command with no sealed
        // post-state (still in its foreground, or killed first) has none.
        if folder.join("undone").exists() || (end.is_none() && !sealed) {
            return;
        }
        if let Some(command) = read_command(home, id, meta, folder, tool, end) {
            self.agents.push(command);
        }
    }
}

/// The paths an open file call or patch can still write.
fn open_paths(folder: &Path) -> Vec<String> {
    let mut paths = Vec::new();
    if let Ok(call) =
        journal::read_json::<crate::claude::calls::Call>(&folder.join("claude-call.json"))
    {
        paths.extend(call.paths.into_iter().map(|w| w.kept.path));
    }
    if let Ok(effects) = journal::read_effects(folder) {
        paths.extend(effects.into_iter().map(|e| e.path));
    }
    paths
}

fn read_command(
    home: &Path,
    id: u64,
    meta: &Meta,
    folder: &Path,
    tool: bool,
    end: Option<journal::End>,
) -> Option<Command> {
    let effects = journal::read_effects(folder).ok()?;
    let mut posts = journal::post_states(folder).ok()?.known;
    let failed = failed_outcomes(folder)?;
    // A held command's restored paths are back to their earlier versions.
    let restored = hold::restored(home, id).ok()?;
    if let Some((_, restored_posts)) = &restored {
        posts.extend(restored_posts.clone());
    }
    let births = journal::read_json_optional::<HashSet<Birth>>(&folder.join("created"))
        .ok()
        .flatten()
        .unwrap_or_default();
    let mut command = Command {
        id,
        tool,
        start_ns: meta.start_ns,
        end_ns: end.map(|end| end.end_ns),
        effects: Vec::new(),
        posts,
        births,
        quarantine: home.join("q/main").join(id.to_string()),
        unclear: Unclear::default(),
        moves: journal::read_json_optional::<Vec<(String, String)>>(
            &folder.join(crate::hook::PATCH_MOVES),
        )
        .ok()
        .flatten()
        .unwrap_or_default()
        .into_iter()
        .map(|(from, to)| (to, from))
        .collect(),
        by_path: OnceCell::new(),
    };
    for e in effects {
        if failed.contains(&e.seq)
            || restored
                .as_ref()
                .is_some_and(|(seqs, _)| seqs.contains(&e.seq))
        {
            continue;
        }
        // An entry whose kept version is gone or is another file proves
        // nothing about the file at its path (decision 0067).
        if e.note.lookup_failed || e.op == "not protected" || e.fault.is_some() {
            // "<pathname unavailable ...>" names no path: it is unclear for all.
            command.unclear.add(if e.path.starts_with('<') {
                String::new()
            } else {
                e.path.clone()
            });
            if !e.path2.is_empty() {
                command.unclear.add(e.path2.clone());
            }
        } else if e.op != "blocked" {
            command.effects.push(e);
        }
    }
    Some(command)
}

/// Effects whose system call failed. Unknown outcomes count as applied.
fn failed_outcomes(folder: &Path) -> Option<BTreeSet<u64>> {
    let text = match fs::read_to_string(folder.join("outcomes.log")) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return None,
    };
    let mut failed = BTreeSet::new();
    for line in text.lines() {
        let (seq, applied) = line.split_once('\t')?;
        if applied == "0" {
            failed.insert(seq.parse().ok()?);
        }
    }
    Some(failed)
}
