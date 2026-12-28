//! What another command did, for an undo that has to look at it. A call that
//! failed or was blocked did nothing, so it is left out. A call whose outcome
//! is unknown counts as one that happened, as elsewhere.
use super::*;

/// The effects of another command, in order.
pub(super) struct Other {
    /// Those that still count.
    pub(super) applied: Vec<Effect>,
    /// Those that its hold took back. Like the effects of an undone command
    /// they decide nothing, but a kept copy that is still there can serve.
    pub(super) taken_back: Vec<Effect>,
}

/// Read what command `id` did. An error when its effects, or what its hold
/// took back, can't be read.
pub(super) fn read(home: &Path, id: u64) -> Result<Other> {
    let folder = home.join("cmd").join(id.to_string());
    let failed = journal::failed_outcomes(&folder).unwrap_or_default();
    let held = crate::hold::restored_sequences(home, id)?;
    let (taken_back, applied) = journal::read_effects(&folder)?
        .into_iter()
        .filter(|e| e.op != "blocked" && !failed.contains(&e.seq))
        .partition(|e| held.contains(&e.seq));
    Ok(Other {
        applied,
        taken_back,
    })
}
