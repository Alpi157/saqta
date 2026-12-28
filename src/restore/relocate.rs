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
#[derive(Clone)]
struct Relocation {
    from: PathBuf,
    to: PathBuf,
    object: State,
    valid: bool,
}

/// The moves of one undo action, made at once (both halves of an exchange).
type Step = Vec<Relocation>;

/// The moves of earlier undos, in the order they were made.
struct Moves {
    steps: Vec<Step>,
    /// The steps with a valid move from this name.
    from: HashMap<PathBuf, BTreeSet<usize>>,
}

/// For each of `r`'s names that an earlier undo moved, the name it has now.
/// `things` are the names that the things of `r` had when it ended.
pub(super) fn places(
    home: &Path,
    root: i32,
    r: &journal::Record,
    posts: &BTreeMap<String, Option<State>>,
    unknown: &BTreeSet<String>,
    things: &[newer::Thing],
) -> BTreeMap<String, String> {
    let Some(end_ns) = r.end_ns else {
        return BTreeMap::new();
    };
    let mut moves = Moves::new(earlier_undo_steps(home, &r.meta, end_ns));
    if moves.steps.is_empty() {
        return BTreeMap::new();
    }
    let current = |p: &Path| current_secure(root, p).ok();
    // A move counts when its object is where the later moves put it now: the
    // object the earlier command recorded, or the one this command left at
    // the move's source (--force moves whatever is there).
    moves.keep_checked(&|relocation, now| {
        let left = posts.get(&journal::display(&relocation.from));
        current(now).flatten().is_some_and(|s| {
            s.same_inode(&relocation.object)
                || matches!(left, Some(Some(left)) if left.same_inode(&s))
        })
    });
    let mut places = BTreeMap::new();
    for name in r
        .effects
        .iter()
        .flat_map(|e| [&e.path, &e.path2])
        .filter(|name| !name.is_empty())
        .chain(things.iter().map(|thing| &thing.name))
    {
        let Ok(p) = journal::path(name) else {
            continue;
        };
        let (moved, _) = moves.follow(0, &p);
        // What the command left at an unknown name can't be checked there.
        if moved == p || places.contains_key(name) || unknown.contains(name) {
            continue;
        }
        let there = |p: &Path| current(p).is_some_and(|now| now.is_some());
        let expected = match posts.get(name) {
            Some(expected) => expected.clone(),
            // No state is recorded for it. It went where its folder went.
            None if there(&moved) => {
                if !there(&p) {
                    places.insert(name.clone(), journal::display(&moved));
                }
                continue;
            }
            None => None,
        };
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
    let mut removed = None;
    let first = undone.iter().map(|(_, id)| id + 1).min().unwrap_or(meta.id);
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
                    && !removed
                        .get_or_insert_with(|| removed_between(home, first..meta.id))
                        .any(from, id + 1..meta.id)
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

/// What the commands with these numbers took away. When one of them took the
/// name of a move, or a folder above it, the name may not mean the object
/// that the earlier undo moved.
fn removed_between(home: &Path, ids: std::ops::Range<u64>) -> Removed {
    let mut removed = Removed::default();
    let Ok(entries) = fs::read_dir(home.join("cmd")) else {
        return removed;
    };
    for id in entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u64>().ok())
        .filter(|id| ids.contains(id))
    {
        if let Ok(other) = others::read(home, id) {
            removed.add(id, &other.applied);
        }
    }
    removed
}

impl Moves {
    fn new(steps: Vec<Step>) -> Self {
        let mut from: HashMap<PathBuf, BTreeSet<usize>> = HashMap::new();
        for (k, step) in steps.iter().enumerate() {
            for relocation in step.iter().filter(|relocation| relocation.valid) {
                from.entry(relocation.from.clone()).or_default().insert(k);
            }
        }
        Self { steps, from }
    }

    /// `p`'s name after the valid moves from step `start` on, and the steps
    /// that moved it.
    fn follow(&self, mut start: usize, p: &Path) -> (PathBuf, Vec<usize>) {
        let mut p = p.to_path_buf();
        let mut through = Vec::new();
        // Only a move of the name itself or of a folder above it counts.
        while let Some(k) = p
            .ancestors()
            .filter_map(|name| self.from.get(name)?.range(start..).next().copied())
            .min()
        {
            if let Some((relocation, tail)) = self.steps[k]
                .iter()
                .filter(|relocation| relocation.valid)
                .find_map(|relocation| Some((relocation, p.strip_prefix(&relocation.from).ok()?)))
            {
                p = under(&relocation.to, tail);
            }
            through.push(k);
            start = k + 1;
        }
        (p, through)
    }

    /// Keep only the moves whose object is `there`, at the name that the
    /// later moves give it. Dropping one move changes where earlier ones
    /// end, so check those again until no more are dropped.
    fn keep_checked(&mut self, there: &dyn Fn(&Relocation, &Path) -> bool) {
        // The moves whose object goes on through a step.
        let mut through: HashMap<usize, Vec<(usize, usize)>> = HashMap::new();
        let mut round: BTreeSet<(usize, usize)> = self
            .steps
            .iter()
            .enumerate()
            .flat_map(|(k, step)| (0..step.len()).map(move |i| (k, i)))
            .collect();
        while !round.is_empty() {
            let mut next = BTreeSet::new();
            for (k, i) in round {
                if !self.steps[k][i].valid {
                    continue;
                }
                let (now, steps) = self.follow(k + 1, &self.steps[k][i].to);
                for step in steps {
                    through.entry(step).or_default().push((k, i));
                }
                if !there(&self.steps[k][i], &now) {
                    self.drop_move(k, i);
                    next.extend(through.remove(&k).unwrap_or_default());
                }
            }
            round = next;
        }
    }

    fn drop_move(&mut self, k: usize, i: usize) {
        self.steps[k][i].valid = false;
        if let Some(steps) = self.from.get_mut(&self.steps[k][i].from) {
            steps.remove(&k);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// The plain definition: go through every step.
    fn plain_follow(steps: &[Step], from: usize, p: &Path) -> PathBuf {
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

    /// The plain definition: check every move again after each round that
    /// dropped one.
    fn plain_keep(steps: &mut [Step], there: &dyn Fn(&Relocation, &Path) -> bool) {
        loop {
            let mut dropped = false;
            for k in 0..steps.len() {
                for i in 0..steps[k].len() {
                    if !steps[k][i].valid {
                        continue;
                    }
                    let now = plain_follow(steps, k + 1, &steps[k][i].to);
                    if !there(&steps[k][i], &now) {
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

    fn valid(steps: &[Step]) -> Vec<Vec<bool>> {
        let of_step = |step: &Step| step.iter().map(|relocation| relocation.valid).collect();
        steps.iter().map(of_step).collect()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2048))]

        #[test]
        fn a_name_is_followed_like_through_every_move(
            moves in proptest::collection::vec(
                (names::tests::name(), names::tests::name(), any::<bool>(), 0..4u64),
                0..16,
            ),
            objects in proptest::collection::hash_map(names::tests::name(), 0..4u64, 0..12),
            path in names::tests::name(),
        ) {
            let steps: Vec<Step> = moves
                .iter()
                .filter(|(a, b, ..)| a != b)
                .map(|(a, b, exchange, object)| {
                    let (a, b) = (journal::path(a).unwrap(), journal::path(b).unwrap());
                    let relocation = |from: &PathBuf, to: &PathBuf| Relocation {
                        from: from.clone(),
                        to: to.clone(),
                        object: names::tests::state(*object),
                        valid: true,
                    };
                    let mut step = vec![relocation(&b, &a)];
                    if *exchange {
                        step.push(relocation(&a, &b));
                    }
                    step
                })
                .collect();
            // Most names have the object, so that some moves stay.
            let there = |relocation: &Relocation, now: &Path| {
                let object = objects.get(&journal::display(now));
                object.is_none_or(|object| *object == relocation.object.ino)
            };
            let mut plain = steps.clone();
            plain_keep(&mut plain, &there);
            let mut moves = Moves::new(steps);
            moves.keep_checked(&there);
            prop_assert_eq!(valid(&moves.steps), valid(&plain));
            let path = journal::path(&path).unwrap();
            for from in 0..=plain.len() {
                prop_assert_eq!(moves.follow(from, &path).0, plain_follow(&plain, from, &path));
            }
        }
    }
}
