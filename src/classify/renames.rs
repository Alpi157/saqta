//! Which names a file had: what each rename and exchange of a command did to
//! it, found by the names that the rename touched.
use super::Effect;
use crate::journal;
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
};

fn map_name(path: &mut PathBuf, from: &Path, to: &Path) -> bool {
    if let Ok(tail) = path.strip_prefix(from) {
        *path = if tail.as_os_str().is_empty() {
            to.to_owned()
        } else {
            to.join(tail)
        };
        true
    } else {
        false
    }
}

/// One rename or exchange.
struct Step {
    seq: u64,
    from: PathBuf,
    to: PathBuf,
    exchange: bool,
}

impl Step {
    fn read(e: &Effect) -> io::Result<Self> {
        Ok(Self {
            seq: e.seq,
            from: journal::path(&e.path)?,
            to: journal::path(&e.path2)?,
            exchange: e.op == "exchange",
        })
    }

    /// Give `path` the name that it had before the step, or has after it.
    fn apply(&self, path: &mut PathBuf, reverse: bool) {
        let (from, to) = if reverse {
            (&self.to, &self.from)
        } else {
            (&self.from, &self.to)
        };
        if !map_name(path, from, to) && self.exchange {
            map_name(path, to, from);
        }
    }
}

/// Positions in the list of steps, in order, by a name.
type ByName = HashMap<PathBuf, Vec<usize>>;

/// The renames and exchanges of a command, or of several, in order.
#[derive(Default)]
pub struct Renames {
    steps: Vec<Step>,
    /// The steps that gave something this name.
    arrived: ByName,
    /// The steps that took something away from this name.
    left: ByName,
    /// The ones whose names can't be read: their place and their names.
    unreadable: Vec<(u64, [String; 2])>,
}

/// The last of the sorted `positions` below `end`.
fn last_below(positions: &[usize], end: usize) -> Option<usize> {
    positions[..positions.partition_point(|&at| at < end)]
        .last()
        .copied()
}

/// The first of the sorted `positions` from `start` on.
fn first_from(positions: &[usize], start: usize) -> Option<usize> {
    positions
        .get(positions.partition_point(|&at| at < start))
        .copied()
}

impl Renames {
    /// `effects` are in the order of the effect log.
    pub fn new<'a>(effects: impl Iterator<Item = &'a Effect>) -> Self {
        let mut renames = Self::default();
        renames.extend(effects);
        renames
    }

    /// Go on with the effects that came next.
    pub fn extend<'a>(&mut self, effects: impl Iterator<Item = &'a Effect>) {
        for e in effects.filter(|e| matches!(e.op.as_str(), "rename" | "exchange")) {
            match Step::read(e) {
                Ok(step) => self.add(step),
                Err(_) => self
                    .unreadable
                    .push((e.seq, [e.path.clone(), e.path2.clone()])),
            }
        }
    }

    fn add(&mut self, step: Step) {
        let at = self.steps.len();
        let note = |names: &mut ByName, name: &PathBuf| {
            names.entry(name.clone()).or_default().push(at);
        };
        note(&mut self.arrived, &step.to);
        note(&mut self.left, &step.from);
        if step.exchange {
            note(&mut self.arrived, &step.from);
            note(&mut self.left, &step.to);
        }
        self.steps.push(step);
    }

    /// The name that the file which `e` changed is judged by (decision 0064),
    /// and the name it would have now. `name` is its name at that moment: the
    /// command keeps judging what it made itself by that one.
    pub fn trace(&self, e: &Effect, name: &str) -> io::Result<(PathBuf, PathBuf)> {
        let path = journal::path(name)?;
        let mut original = path.clone();
        if !e.note.agent_created {
            let unreadable = self.unreadable.partition_point(|m| m.0 < e.seq);
            if let Some(m) = self.unreadable[..unreadable].last() {
                refuse(m)?;
            }
            let mut end = self.steps.partition_point(|m| m.seq < e.seq);
            // Only a step that names the path or a folder above it moves it.
            while let Some(at) = original
                .ancestors()
                .filter_map(|p| last_below(self.arrived.get(p)?, end))
                .max()
            {
                self.steps[at].apply(&mut original, true);
                end = at;
            }
        }
        let unreadable = self.unreadable.partition_point(|m| m.0 <= e.seq);
        if let Some(m) = self.unreadable.get(unreadable) {
            refuse(m)?;
        }
        Ok((original, self.after(e.seq, path)))
    }

    /// The name that `path` got from the renames after effect `seq`. One
    /// whose names can't be read changes nothing.
    pub fn after(&self, seq: u64, path: PathBuf) -> PathBuf {
        self.from(self.steps.partition_point(|m| m.seq <= seq), path)
    }

    /// The name that `path` got from all the renames.
    pub fn all(&self, path: PathBuf) -> PathBuf {
        self.from(0, path)
    }

    fn from(&self, mut start: usize, mut path: PathBuf) -> PathBuf {
        while let Some(at) = path
            .ancestors()
            .filter_map(|p| first_from(self.left.get(p)?, start))
            .min()
        {
            self.steps[at].apply(&mut path, false);
            start = at + 1;
        }
        path
    }
}

/// The error of a rename whose names can't be read.
fn refuse((_, names): &(u64, [String; 2])) -> io::Result<()> {
    for name in names {
        journal::path(name)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Renames, map_name};
    use crate::journal::{self, Detail, Effect};
    use proptest::prelude::*;
    use std::{io, path::PathBuf};

    fn effect(seq: u64, op: &str, path: &str, path2: &str) -> Effect {
        Effect {
            seq,
            time_ns: 0,
            pid: 0,
            op: op.into(),
            path: path.into(),
            path2: path2.into(),
            quarantine: String::new(),
            flags: 0,
            note: Detail::default(),
            fault: None,
        }
    }

    /// The plain definition: go through every step, one after the other.
    fn move_name(path: &mut PathBuf, e: &Effect, reverse: bool) -> io::Result<()> {
        if matches!(e.op.as_str(), "rename" | "exchange") {
            let first = journal::path(&e.path)?;
            let second = journal::path(&e.path2)?;
            let (from, to) = if reverse {
                (&second, &first)
            } else {
                (&first, &second)
            };
            if !map_name(path, from, to) && e.op == "exchange" {
                map_name(path, to, from);
            }
        }
        Ok(())
    }

    fn trace(effects: &[Effect], e: &Effect, name: &str) -> io::Result<(PathBuf, PathBuf)> {
        let path = journal::path(name)?;
        let mut original = path.clone();
        if !e.note.agent_created {
            for m in effects.iter().rev().filter(|m| m.seq < e.seq) {
                move_name(&mut original, m, true)?;
            }
        }
        let mut current = path;
        for m in effects.iter().filter(|m| m.seq > e.seq) {
            move_name(&mut current, m, false)?;
        }
        Ok((original, current))
    }

    fn name() -> impl Strategy<Value = String> {
        let part = prop::sample::select(vec!["a", "a-b", "b", "c%FF"]);
        prop_oneof![
            60 => proptest::collection::vec(part, 1..4).prop_map(|parts| "/".to_owned() + &parts.join("/")),
            // Malformed escapes: a damaged record.
            1 => Just("/a%Z1".to_owned()),
            1 => Just("/b%2".to_owned()),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(1024))]

        #[test]
        fn a_file_is_traced_like_through_every_rename(
            steps in proptest::collection::vec((0..4u8, name(), name(), any::<bool>()), 1..24),
        ) {
            let effects: Vec<_> = steps
                .iter()
                .enumerate()
                .map(|(i, (op, a, b, made))| {
                    let op = ["rename", "rename", "exchange", "delete"][*op as usize];
                    let mut e = effect(i as u64 * 2 + 1, op, a, b);
                    e.note.agent_created = *made;
                    e
                })
                .collect();
            let renames = Renames::new(effects.iter());
            for e in &effects {
                for name in [&e.path, &e.path2] {
                    let found = renames.trace(e, name).map_err(|e| e.to_string());
                    let expected = trace(&effects, e, name).map_err(|e| e.to_string());
                    prop_assert_eq!(found, expected);
                }
            }
        }

        #[test]
        fn a_name_is_followed_like_through_every_later_rename(
            steps in proptest::collection::vec((0..4u8, name(), name()), 0..24),
            split in 0..24usize,
            start in name(),
        ) {
            let Ok(start) = journal::path(&start) else {
                return Ok(());
            };
            let effects: Vec<_> = steps
                .iter()
                .enumerate()
                .map(|(i, (op, a, b))| {
                    let op = ["rename", "rename", "exchange", "delete"][*op as usize];
                    effect(i as u64, op, a, b)
                })
                .collect();
            // The names of a rename that can't be read change nothing.
            let follow = |effects: &[Effect]| {
                let mut path = start.clone();
                for e in effects {
                    let _ = move_name(&mut path, e, false);
                }
                path
            };
            let (first, rest) = effects.split_at(split.min(effects.len()));
            let mut renames = Renames::new(first.iter());
            renames.extend(rest.iter());
            prop_assert_eq!(renames.all(start.clone()), follow(&effects));
            for (i, e) in effects.iter().enumerate() {
                prop_assert_eq!(renames.after(e.seq, start.clone()), follow(&effects[i + 1..]));
            }
        }
    }
}
