//! The deletions that only git can judge, and when to ask it (decision 0023).
//! A question costs several git processes while the command waits, so each one
//! that doesn't stop the command makes the next one wait longer.
use crate::{classify::GitDeletion, rules::Policy, sys};

/// After the first question, no question comes for fewer files than this.
const FEWEST: usize = 32;
/// How long a command must have deleted nothing before it counts as idle.
const IDLE_MS: i64 = 100;

/// Why git may be asked now.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// The command deleted something and waits for the answer.
    Deleted,
    /// The command makes no calls. It may sleep after its last deletion.
    Idle,
    /// The command is over.
    End,
}

pub(super) struct Waiting {
    pub(super) files: Vec<GitDeletion>,
    pub(super) bytes: u64,
    pub(super) irreplaceable: usize,
    /// Until this many files wait, a deletion causes no question.
    enough: usize,
    last_ms: i64,
    idle_ms: i64,
}

impl Default for Waiting {
    fn default() -> Self {
        Self {
            files: Vec::new(),
            bytes: 0,
            irreplaceable: 0,
            enough: 0,
            last_ms: 0,
            idle_ms: IDLE_MS,
        }
    }
}

impl Waiting {
    pub(super) fn push(&mut self, file: GitDeletion, policy: &Policy) {
        self.bytes = self.bytes.saturating_add(file.before.size.max(0) as u64);
        self.irreplaceable += usize::from(policy.irreplaceable(&file.path));
        self.files.push(file);
        self.last_ms = sys::monotonic_ms();
    }

    pub(super) fn due(&self, when: When) -> bool {
        !self.files.is_empty()
            && match when {
                When::Deleted => self.files.len() >= self.enough,
                When::Idle => sys::monotonic_ms() - self.last_ms >= self.idle_ms,
                When::End => true,
            }
    }

    /// The files to ask about now. The next question waits for twice as many,
    /// or for a command that is idle for twice as long.
    pub(super) fn take(&mut self, when: When) -> Vec<GitDeletion> {
        let files = std::mem::take(&mut self.files);
        (self.bytes, self.irreplaceable) = (0, 0);
        self.enough = self.enough.max(files.len().saturating_mul(2)).max(FEWEST);
        if when == When::Idle {
            self.idle_ms = self.idle_ms.saturating_mul(2);
        }
        files
    }
}
