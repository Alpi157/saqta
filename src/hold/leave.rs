//! The files of a database that a restore would have to change (decision
//! 0065).
use super::*;

/// The files that putting back the database `base` would write into,
/// replace or remove (decision 0065): what stands now at a name that the
/// command changed, and a kept file that the command also wrote into, whose
/// old content would go back in place. A kept file that only gets its name
/// back is none: linking it writes into no file.
pub(super) fn touched(j: &Journal, record: &Record, base: &Path) -> BTreeSet<database::File> {
    let members = database::members(base);
    let names = members.each_ref().map(|member| journal::display(member));
    let effects: Vec<&Effect> = record
        .effects
        .iter()
        .filter(|e| names.contains(&e.path) || names.contains(&e.path2))
        .filter(|e| record.outcomes.get(&e.seq) != Some(&false) && e.op != "blocked")
        .collect();
    let file = |path: &Path| {
        fs::symlink_metadata(path)
            .ok()
            .filter(|file| file.is_file())
            .map(|file| (file.dev(), file.ino()))
    };
    let named = |name: &String| effects.iter().any(|e| e.path == *name || e.path2 == *name);
    let mut files: BTreeSet<database::File> = members
        .iter()
        .zip(&names)
        .filter(|(_, name)| named(name))
        .filter_map(|(member, _)| file(member))
        .collect();
    let written: BTreeSet<database::File> = effects
        .iter()
        .filter(|e| matches!(e.op.as_str(), "modify" | "size"))
        .filter_map(|e| e.note.before.as_ref().map(|state| (state.dev, state.ino)))
        .collect();
    files.extend(
        effects
            .iter()
            .filter(|e| !e.quarantine.is_empty())
            .filter_map(|e| file(&j.quarantine.join(&e.quarantine)))
            .filter(|kept| written.contains(kept)),
    );
    files
}
