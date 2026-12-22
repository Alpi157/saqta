//! `saqta stats`: what a person can paste into a feedback form. Counts only:
//! no path, file name, command text, project name, session id or user name.
use crate::{doctor, gc, git, install, journal, paths, sys};
use anyhow::Result;
use serde_json::{Value, json};
use std::{collections::BTreeSet, fs, path::Path};

pub mod ledger;
use ledger::{HoldState, Kind, Snapshot};

const KINDS: [(Kind, &str); 5] = [
    (Kind::ClaudeShell, "Claude Code shell"),
    (Kind::ClaudeFileEdit, "Claude Code file edits"),
    (Kind::Person, "your ! commands"),
    (Kind::Codex, "Codex"),
    (Kind::Other, "other"),
];
const STATES: [(HoldState, &str); 4] = [
    (HoldState::Released, "released"),
    (HoldState::Dismissed, "dismissed"),
    (HoldState::Undone, "undone"),
    (HoldState::Open, "still open"),
];
const RULES: [crate::rules::Rule; 6] = {
    use crate::rules::Rule::*;
    [R1, R2, R3, R4, R5, R6]
};
const LATE: &str = "These counts start with the commands the store still kept when this Saqta began counting. What gc removed before that isn't in them.";

pub fn run(json_output: bool) -> Result<i32> {
    // The store may not exist, and inside a supervised command nothing in it
    // can be written: only look.
    let home = paths::home_location()?;
    let report = Report::collect(&home)?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&report.json())?);
    } else {
        print!("{}", report.text());
    }
    Ok(0)
}

struct Report {
    kernel: String,
    wsl: bool,
    claude: Option<String>,
    projects: usize,
    counts: Snapshot,
    unclaimed: (u64, u64),
    store_bytes: u64,
    last_gc: Option<String>,
}

impl Report {
    fn collect(home: &Path) -> Result<Self> {
        let projects: BTreeSet<_> = install::registered_projects(home)?.into_iter().collect();
        Ok(Self {
            kernel: fs::read_to_string("/proc/sys/kernel/osrelease")?
                .trim()
                .to_owned(),
            wsl: doctor::wsl(),
            claude: claude_version(),
            projects: projects.len(),
            counts: ledger::snapshot(home)?,
            unclaimed: doctor::unclaimed(home),
            store_bytes: gc::store_size(home)?,
            last_gc: journal::read_json_optional::<u64>(&home.join(gc::LAST))?
                .map(sys::local_time)
                .transpose()?,
        })
    }

    fn holds(&self, state: HoldState) -> u64 {
        let by_rule = self.counts.totals.holds.values();
        by_rule.filter_map(|states| states.get(&state)).sum()
    }
    fn kind(&self, kind: Kind) -> u64 {
        self.counts.totals.kinds.get(&kind).copied().unwrap_or(0)
    }
    fn rule(&self, rule: crate::rules::Rule) -> u64 {
        let states = self.counts.totals.holds.get(&rule);
        states.map_or(0, |states| states.values().sum())
    }
    fn without_version(&self) -> u64 {
        self.counts.totals.commands - self.counts.totals.versions.values().sum::<u64>()
    }

    fn json(&self) -> Value {
        let c = &self.counts;
        let t = &c.totals;
        json!({
            "saqta_version": crate::VERSION,
            "kernel": self.kernel,
            "wsl": self.wsl,
            "claude_code_version": self.claude,
            "first_day": t.days.first(),
            "days_with_commands": t.days.len(),
            "projects_set_up": self.projects,
            "lifetime_counts": c.lifetime,
            "commands": {
                "total": t.commands,
                "claude_code_shell": self.kind(Kind::ClaudeShell),
                "claude_code_file_edits": self.kind(Kind::ClaudeFileEdit),
                "person": self.kind(Kind::Person),
                "codex": self.kind(Kind::Codex),
                "other": self.kind(Kind::Other),
                "by_saqta_version": t.versions,
                "version_not_recorded": self.without_version(),
                "damaged_records": c.damaged,
                "collected_without_counts": c.uncounted,
            },
            "holds": {
                "by_rule": RULES
                    .map(|rule| (format!("{rule:?}"), self.rule(rule)))
                    .into_iter()
                    .collect::<std::collections::BTreeMap<_, _>>(),
                "released": self.holds(HoldState::Released),
                "dismissed": self.holds(HoldState::Dismissed),
                "undone": self.holds(HoldState::Undone),
                "open": self.holds(HoldState::Open),
            },
            "undos": {
                "finished": t.undone,
                "finished_with_force": t.undone_with_force,
                "finished_resumed": t.undone_resumed,
                "refused": c.refused,
            },
            "gaps": {
                "commands_with_not_protected_entries": t.not_protected,
                "unrecognized_claude_code_commands": self.unclaimed.0,
                "unrecognized_claude_code_commands_last_7_days": self.unclaimed.1,
                "commands_with_a_saqta_error": t.own_errors,
            },
            "store": {
                "bytes": self.store_bytes,
                "last_gc": self.last_gc,
            },
        })
    }

    fn text(&self) -> String {
        let c = &self.counts;
        let t = &c.totals;
        let list = |items: Vec<(String, u64)>| {
            let items: Vec<_> = items.iter().map(|(k, n)| format!("{k} {n}")).collect();
            items.join(", ")
        };
        let mut lines = vec![
            format!("Saqta {}", crate::VERSION),
            format!(
                "kernel {}; WSL: {}",
                self.kernel,
                if self.wsl { "yes" } else { "no" }
            ),
            format!(
                "Claude Code: {}",
                self.claude.as_deref().unwrap_or("not found")
            ),
            format!(
                "first command: {}; days with commands: {}; projects set up: {}",
                t.days.first().map_or("none yet", String::as_str),
                t.days.len(),
                self.projects
            ),
        ];
        if !c.lifetime {
            lines.push(LATE.into());
        }
        lines.push(format!("commands: {}", t.commands));
        for (kind, name) in KINDS {
            lines.push(format!("  {name}: {}", self.kind(kind)));
        }
        let mut versions: Vec<_> = t.versions.clone().into_iter().collect();
        if self.without_version() > 0 {
            versions.push(("not recorded".into(), self.without_version()));
        }
        if !versions.is_empty() {
            lines.push(format!("  by Saqta version: {}", list(versions)));
        }
        if c.damaged > 0 {
            lines.push(format!("  damaged records, not counted: {}", c.damaged));
        }
        if c.uncounted > 0 {
            lines.push(format!(
                "  collected by gc, but not counted: {}",
                c.uncounted
            ));
        }
        let rules = RULES.map(|rule| (format!("{rule:?}"), self.rule(rule)));
        let states = STATES.map(|(state, name)| (name.to_owned(), self.holds(state)));
        lines.extend([
            format!("holds: {}", rules.iter().map(|(_, n)| n).sum::<u64>()),
            format!("  by rule: {}", list(rules.to_vec())),
            format!("  by outcome: {}", list(states.to_vec())),
            format!(
                "undos finished: {} (with --force: {}, resumed: {})",
                t.undone, t.undone_with_force, t.undone_resumed
            ),
            format!("undos refused: {}", c.refused),
            "gaps:".into(),
            format!(
                "  commands with \"not protected\" entries: {}",
                t.not_protected
            ),
            format!(
                "  Claude Code commands Saqta didn't recognize: {} (last {} days: {})",
                self.unclaimed.0,
                doctor::UNCLAIMED_DAYS,
                self.unclaimed.1
            ),
            format!(
                "  commands with a Saqta error after they ran: {}",
                t.own_errors
            ),
            format!(
                "store: {}; gc last ran: {}",
                size(self.store_bytes),
                self.last_gc.as_deref().unwrap_or("never")
            ),
        ]);
        lines.push(String::new());
        lines.join("\n")
    }
}

/// Only what looks like a version: whatever else a program called claude
/// prints must not end up in a form.
fn claude_version() -> Option<String> {
    let line = git::version_line(&paths::on_path("claude")?).ok()?;
    let version = line.split_whitespace().next()?;
    let plain = version.starts_with(|c: char| c.is_ascii_digit())
        && version.len() <= 40
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
    plain.then(|| version.to_owned())
}

/// In the units `saqta gc --max-size` takes.
fn size(bytes: u64) -> String {
    let units = [(1_000_000_000, "GB"), (1_000_000, "MB"), (1000, "KB")];
    match units.into_iter().find(|(unit, _)| bytes >= *unit) {
        Some((unit, name)) => format!("{:.1} {name}", bytes as f64 / unit as f64),
        None => format!("{bytes} B"),
    }
}
