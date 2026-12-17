//! Paths an earlier command's undo moved after this command ran.
//!
//! Command M moves a folder; command N, after it, changes files in the folder
//! at its new name; then M is undone, which moves the folder back. N's journal
//! still names the folder's new name. Undo of N follows M's undo there, but
//! only where it can check the move: the object M's undo moved is at its
//! restored name, with the same identity, and N's path there holds what N
//! left (or nothing, for a path N removed). See decision 0046.
use super::*;

/// One move an undo made: the object `object` went from `from` back to `to`.
struct Relocation {
    from: PathBuf,
    to: PathBuf,
    object: State,
    valid: bool,
}

/// The moves of one undo action, made at once (both halves of an exchange).
type Step = Vec<Relocation>;

/// For each of `r`'s names that an earlier undo moved, the name it has now.
pub(super) fn places(
    home: &Path,
    root: i32,
    r: &journal::Record,
    posts: &BTreeMap<String, Option<State>>,
    unknown: &BTreeSet<String>,
) -> BTreeMap<String, String> {
    let Some(end_ns) = r.end_ns else {
        return BTreeMap::new();
    };
    let mut steps = earlier_undo_steps(home, &r.meta, end_ns);
    if steps.is_empty() {
        return BTreeMap::new();
    }
    keep_checked(&mut steps, root, posts);
    let current = |p: &Path| current_secure(root, p).ok();
    let mut places = BTreeMap::new();
    for name in r
        .effects
        .iter()
        .flat_map(|e| [&e.path, &e.path2])
        .filter(|name| !name.is_empty())
    {
        let Ok(p) = journal::path(name) else {
            continue;
        };
        let moved = follow(&steps, 0, &p);
        // What the command left at an unknown name can't be checked there.
        if moved == p || places.contains_key(name) || unknown.contains(name) {
            continue;
        }
        let expected = posts.get(name).cloned().flatten();
        let fits = |q: &Path| {
            current(q).is_some_and(|now| match &expected {
                // N left a file or folder here: it must be there unchanged.
                Some(left) => now.as_ref().is_some_and(|now| {
                    left.same_inode(now) && same_post(Some(left), Some(now))
                        || left.directory() && now.directory() && left.same_inode(now)
                }),
                // N left nothing here: the moved folder must hold nothing.
                None => now.is_none(),
            })
        };
        if fits(&moved) && !(expected.is_some() && fits(&p)) {
            places.insert(name.clone(), journal::display(&moved));
        }
    }
    drop_nested(r, &mut places);
    places
}

/// A rename or exchange whose two names would end up one inside the other
/// cannot be undone there: keep both names as they were.
fn drop_nested(r: &journal::Record, places: &mut BTreeMap<String, String>) {
    for e in r.effects.iter().filter(|e| !e.path2.is_empty()) {
        let place =
            |name: &String| journal::path(places.get(name).unwrap_or(name)).unwrap_or_default();
        let (a, b) = (place(&e.path), place(&e.path2));
        if a.starts_with(&b) || b.starts_with(&a) {
            places.remove(&e.path);
            places.remove(&e.path2);
        }
    }
}

/// Rename `r`'s paths and post-states to the names in `places`.
pub(super) fn relocate(
    r: &mut journal::Record,
    posts: &mut BTreeMap<String, Option<State>>,
    places: &BTreeMap<String, String>,
) {
    if places.is_empty() {
        return;
    }
    for e in &mut r.effects {
        for name in [&mut e.path, &mut e.path2] {
            if let Some(place) = places.get(name.as_str()) {
                name.clone_from(place);
            }
        }
    }
    *posts = std::mem::take(posts)
        .into_iter()
        .map(|(name, state)| (places.get(&name).cloned().unwrap_or(name), state))
        .collect();
}

/// The moves made by undos of commands that ended before `meta`'s command
/// started and were undone after it ended, in the order they were made.
fn earlier_undo_steps(home: &Path, meta: &journal::Meta, end_ns: u64) -> Vec<Step> {
    let Ok(entries) = fs::read_dir(home.join("cmd")) else {
        return Vec::new();
    };
    let mut undone: Vec<(u64, u64)> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u64>().ok())
        .filter(|&id| id < meta.id)
        .filter_map(|id| {
            let folder = home.join("cmd").join(id.to_string());
            let at: u64 = journal::read_json_optional(&folder.join("undone")).ok()??;
            (at > end_ns).then_some((at, id))
        })
        .collect();
    undone.sort_unstable();
    let mut steps = Vec::new();
    for (_, id) in undone {
        let Ok(earlier) = journal::load(home, id) else {
            continue;
        };
        if earlier.end_ns.is_none_or(|end| end > meta.start_ns) {
            continue;
        }
        // A hold reversed these when the command ended, before this one
        // ran; the later undo left them alone.
        let Ok(held) = crate::hold::restored_sequences(home, id) else {
            continue;
        };
        for e in earlier.effects.iter().rev().filter(|e| {
            matches!(e.op.as_str(), "rename" | "exchange")
                && earlier.outcomes.get(&e.seq) != Some(&false)
                && !held.contains(&e.seq)
        }) {
            let (Ok(a), Ok(b)) = (journal::path(&e.path), journal::path(&e.path2)) else {
                continue;
            };
            let mut step = Vec::new();
            let mut back = |from: &PathBuf, to: &PathBuf, object: &Option<State>| {
                if let Some(object) = object
                    && !moved_between(home, from, id, meta.id)
                {
                    step.push(Relocation {
                        from: from.clone(),
                        to: to.clone(),
                        object: object.clone(),
                        valid: true,
                    });
                }
            };
            back(&b, &a, &e.note.before);
            if e.op == "exchange" {
                back(&a, &b, &e.note.before2);
            }
            steps.push(step);
        }
    }
    steps
}

/// Whether a command between `after` and `before` renamed, exchanged or
/// removed `p` or a folder above it: then the name may not mean the object
/// the earlier undo moved.
fn moved_between(home: &Path, p: &Path, after: u64, before: u64) -> bool {
    (after + 1..before).any(|id| {
        journal::read_effects(&home.join("cmd").join(id.to_string())).is_ok_and(|effects| {
            effects.iter().any(|e| {
                matches!(e.op.as_str(), "rename" | "exchange" | "delete" | "rmdir")
                    && [&e.path, &e.path2].into_iter().any(|name| {
                        !name.is_empty()
                            && journal::path(name).is_ok_and(|named| p.starts_with(named))
                    })
            })
        })
    })
}

/// Keep only the moves whose object is where the later moves put it now:
/// the object the earlier command recorded, or the one this command left at
/// the move's source (--force moves whatever is there). Dropping one move
/// changes where earlier ones end, so repeat until stable.
fn keep_checked(steps: &mut [Step], root: i32, posts: &BTreeMap<String, Option<State>>) {
    loop {
        let mut dropped = false;
        for k in 0..steps.len() {
            for i in 0..steps[k].len() {
                if !steps[k][i].valid {
                    continue;
                }
                let now = follow(steps, k + 1, &steps[k][i].to);
                let left = posts
                    .get(&journal::display(&steps[k][i].from))
                    .cloned()
                    .flatten();
                let there = current_secure(root, &now).ok().flatten().is_some_and(|s| {
                    s.same_inode(&steps[k][i].object)
                        || left.is_some_and(|left| left.same_inode(&s))
                });
                if !there {
                    steps[k][i].valid = false;
                    dropped = true;
                }
            }
        }
        if !dropped {
            return;
        }
    }
}

/// `p`'s name after the checked moves of `steps[from..]`.
fn follow(steps: &[Step], from: usize, p: &Path) -> PathBuf {
    let mut p = p.to_path_buf();
    for step in &steps[from..] {
        if let Some((relocation, tail)) = step
            .iter()
            .filter(|relocation| relocation.valid)
            .find_map(|relocation| Some((relocation, p.strip_prefix(&relocation.from).ok()?)))
        {
            p = under(&relocation.to, tail);
        }
    }
    p
}
