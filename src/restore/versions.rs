//! The versions that a command had in each file. A file can have other names,
//! and an earlier undo can have put a version of its own there. Undo repairs
//! such a name only while it holds one of these versions (decision 0022).
use super::{names::Inode, *};

/// What tells two versions of a file apart, also in a copy of it.
type Version = (u32, i64, i64, i64);

fn version(state: &State) -> Version {
    (state.mode, state.size, state.mtime, state.mtime_ns)
}

#[derive(Default)]
pub struct Versions(HashSet<(Inode, Version)>);

impl Versions {
    /// Every state in the `effects` of a command.
    pub fn new(effects: &[Effect]) -> Self {
        let mut versions = Self::default();
        versions.add(Self::states(effects));
        versions
    }
    pub fn states(effects: &[Effect]) -> impl Iterator<Item = &State> {
        let states = effects
            .iter()
            .flat_map(|e| [&e.note.before, &e.note.before2]);
        states.flatten()
    }
    /// States that were recorded elsewhere.
    pub fn add<'a>(&mut self, states: impl IntoIterator<Item = &'a State>) {
        let files = states.into_iter().filter(|state| !state.directory());
        self.0
            .extend(files.map(|state| (names::inode(state), version(state))));
    }
    /// Whether `now`, at a name of `file`, is one of the versions.
    pub(super) fn has(&self, file: &State, now: &State) -> bool {
        self.0.contains(&(names::inode(file), version(now)))
    }
}
