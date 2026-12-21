//! Whether a command that has no `end` may still run (decision 0053).
//!
//! A pid alone proves nothing: after a reboot, or once the numbers wrap,
//! another process has it. So Saqta records the boot, the PID namespace and
//! each process's start time while it knows the pid is that process, and
//! compares them later. What can't be read never proves that a command ended,
//! and clocks never decide: WSL's can jump by hours after the host sleeps.
use crate::{
    journal::{Effect, Meta},
    sys,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fs, io, sync::OnceLock};

/// The boot and the PID namespace in which a command's pids mean something.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Place {
    boot: String,
    /// What /proc/self/ns/pid points to.
    pid_ns: Option<String>,
    /// Start time of the namespace's PID 1. The kernel reuses namespace
    /// numbers, so a number alone doesn't name a namespace.
    init_start: Option<u64>,
}

/// What Saqta can tell about a command that has no `end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Life {
    /// One of its processes may still be there.
    MayRun,
    /// It ran in another PID namespace of this boot, and no process of that
    /// namespace is visible from here. Undo goes ahead; gc and temp rotation
    /// wait for the next boot.
    Unseen,
    /// None of its processes can be there.
    Over,
}

/// Where a command ran, seen from this process.
enum Seen {
    Here,
    Elsewhere,
    /// An earlier boot, or a PID namespace that no longer exists.
    Gone,
}

fn boot_id() -> Option<String> {
    #[cfg(debug_assertions)]
    if let Ok(fake) = std::env::var("SAQTA_TEST_BOOT_ID") {
        return Some(fake);
    }
    let id = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let id = id.trim();
    (!id.is_empty()).then(|| id.to_owned())
}

/// This process's own boot and PID namespace.
pub fn here() -> Option<&'static Place> {
    static HERE: OnceLock<Option<Place>> = OnceLock::new();
    HERE.get_or_init(|| {
        Some(Place {
            boot: boot_id()?,
            pid_ns: fs::read_link("/proc/self/ns/pid")
                .ok()
                .and_then(|p| p.into_os_string().into_string().ok()),
            init_start: start_time(1).ok(),
        })
    })
    .as_ref()
}

/// State (field 3) and start time (field 22) of /proc/<pid>/stat, read after
/// the last `)` because the command name can hold anything.
fn stat(pid: i32) -> io::Result<(u8, u64)> {
    let malformed = || io::Error::other("malformed stat");
    let stat = fs::read(format!("/proc/{pid}/stat"))?;
    let close = stat
        .iter()
        .rposition(|&b| b == b')')
        .ok_or_else(malformed)?;
    let rest = std::str::from_utf8(&stat[close + 1..]).map_err(io::Error::other)?;
    let mut fields = rest.split_ascii_whitespace();
    let state = fields
        .next()
        .and_then(|f| f.bytes().next())
        .ok_or_else(malformed)?;
    // The state was field 3, so field 22 is the 19th after it.
    let start = fields
        .nth(18)
        .and_then(|f| f.parse().ok())
        .ok_or_else(malformed)?;
    Ok((state, start))
}

pub fn start_time(pid: i32) -> io::Result<u64> {
    stat(pid).map(|(_, start)| start)
}

/// This process's own start time.
pub fn own_start() -> Option<u64> {
    static OWN: OnceLock<Option<u64>> = OnceLock::new();
    *OWN.get_or_init(|| start_time(sys::pid()).ok())
}

/// A recorded process is gone when its stat is missing, when it is a zombie,
/// or when the process there now started at another time. Any other read
/// error means it may still run. Without a recorded start time, as in records
/// from before decision 0053, any process with the pid counts as it.
pub fn gone(pid: i32, start: Option<u64>) -> bool {
    match stat(pid) {
        Ok((state, began)) => matches!(state, b'Z' | b'X') || start.is_some_and(|s| s != began),
        // A missing stat says nothing where /proc doesn't even show Saqta.
        Err(e) => {
            matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) && own_start().is_some()
        }
    }
}

/// A live process inside another PID namespace, found from outside: its
/// innermost pid is `pid` and it started at `start`.
fn visible_inside(pid: i32, start: u64) -> bool {
    let Ok(entries) = fs::read_dir("/proc") else {
        return false;
    };
    entries.flatten().any(|entry| {
        let Some(outer) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
            return false;
        };
        innermost_pid(outer) == Some(pid)
            && stat(outer)
                .is_ok_and(|(state, began)| began == start && !matches!(state, b'Z' | b'X'))
    })
}

/// The pid a process has in its own namespace, when that is a nested one.
fn innermost_pid(outer: i32) -> Option<i32> {
    let status = fs::read_to_string(format!("/proc/{outer}/status")).ok()?;
    let pids = status.lines().find_map(|l| l.strip_prefix("NSpid:"))?;
    let mut pids = pids.split_ascii_whitespace();
    pids.next()?;
    pids.next_back()?.parse().ok()
}

fn locate(meta: &Meta) -> Seen {
    let (Some(then), Some(now)) = (&meta.place, here()) else {
        return Seen::Here;
    };
    if then.boot != now.boot {
        return Seen::Gone;
    }
    if then.pid_ns != now.pid_ns {
        return Seen::Elsewhere;
    }
    match (then.init_start, now.init_start) {
        (Some(a), Some(b)) if a != b => Seen::Gone,
        _ => Seen::Here,
    }
}

/// The command ran before the machine last started.
pub fn earlier_boot(meta: &Meta) -> bool {
    meta.place
        .as_ref()
        .zip(here())
        .is_some_and(|(then, now)| then.boot != now.boot)
}

/// The command ran in another PID namespace of this boot.
pub fn elsewhere(meta: &Meta) -> bool {
    matches!(locate(meta), Seen::Elsewhere)
}

pub fn supervisor_may_run(meta: &Meta) -> bool {
    match locate(meta) {
        Seen::Gone => false,
        Seen::Here => !gone(meta.supervisor, meta.supervisor_start),
        Seen::Elsewhere => meta
            .supervisor_start
            .is_none_or(|start| visible_inside(meta.supervisor, start)),
    }
}

/// Whether a command that has no `end` may still run: its supervisor, its
/// child, or any process that recorded an effect.
pub fn life(meta: &Meta, effects: &[Effect]) -> Life {
    match locate(meta) {
        Seen::Gone => return Life::Over,
        Seen::Elsewhere => {
            // The kernel kills a whole namespace with its PID 1.
            let namespace = meta.place.as_ref().and_then(|p| p.init_start);
            return if namespace.is_none_or(|start| visible_inside(1, start)) {
                Life::MayRun
            } else {
                Life::Unseen
            };
        }
        Seen::Here => {}
    }
    if !gone(meta.supervisor, meta.supervisor_start)
        || (meta.child > 0 && !gone(meta.child, meta.child_start))
    {
        return Life::MayRun;
    }
    let processes: BTreeSet<(u32, Option<u64>)> =
        effects.iter().map(|e| (e.pid, e.note.pid_start)).collect();
    if processes
        .into_iter()
        .all(|(pid, start)| gone(pid as i32, start))
    {
        Life::Over
    } else {
        Life::MayRun
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_same_start_time_is_the_same_process() {
        let me = sys::pid();
        let start = start_time(me).unwrap();
        assert!(!gone(me, Some(start)));
        assert!(gone(me, Some(start + 1)));
        // A record without a start time: the pid alone.
        assert!(!gone(me, None));
        assert!(gone(i32::MAX, None));
        assert!(gone(i32::MAX, Some(start)));
    }

    #[test]
    fn a_zombie_is_gone() {
        let mut child = std::process::Command::new("/bin/true").spawn().unwrap();
        let pid = child.id() as i32;
        let start = start_time(pid).unwrap();
        while stat(pid).unwrap().0 != b'Z' {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(gone(pid, Some(start)));
        child.wait().unwrap();
        assert!(gone(pid, Some(start)));
    }
}
