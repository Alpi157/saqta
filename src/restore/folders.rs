//! The permissions of folders that stand and get files back (decision 0069).
//!
//! A command removed such a folder and made it again. Before the first file
//! goes in, the folder gets the permission bits that it is to end with, and
//! all of its owner's bits: Saqta can work in it, and it is never more open
//! to others than it ends up. The exact bits go on last. Both steps can run
//! any number of times, so a resumed restore runs them again and needs no
//! checkpoint for them.
use super::*;
use std::os::unix::fs::PermissionsExt;

/// Folders by recorded path, each with the permission bits it ends with.
pub type Folders = BTreeMap<String, u32>;

/// The bits that a folder has while files move.
pub(super) fn working(mode: u32) -> u32 {
    mode & 0o7777 | 0o700
}

/// A folder, opened without following a link.
struct Folder(OwnedFd);
impl Folder {
    /// None when nothing, or something else, is at `name`.
    fn at(root: i32, name: &str) -> io::Result<Option<Self>> {
        let path = journal::path(name)?;
        let relative = path.strip_prefix("/").map_err(io::Error::other)?;
        match sys::open_restore_parent(root, &cstr(relative.as_os_str())?) {
            Ok(fd) => Ok(Some(Self(fd))),
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP)
                ) =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
    /// The open folder's own name: it needs no permission on the folder.
    fn handle(&self) -> String {
        format!("/proc/self/fd/{}", self.0.as_raw_fd())
    }
    fn mode(&self) -> io::Result<u32> {
        Ok(fs::metadata(self.handle())?.permissions().mode() & 0o7777)
    }
    /// Set the bits. False when Saqta may not: the folder belongs to
    /// another user.
    fn set(&self, name: &str, mode: u32) -> io::Result<bool> {
        if self.mode()? == mode {
            return Ok(true);
        }
        #[cfg(debug_assertions)]
        if std::env::var_os("SAQTA_TEST_FOREIGN_FOLDER").is_some_and(|foreign| {
            journal::path(name).is_ok_and(|path| path.as_os_str() == foreign)
        }) {
            return Ok(false);
        }
        match fs::set_permissions(self.handle(), fs::Permissions::from_mode(mode)) {
            Ok(()) => {}
            Err(e) if e.raw_os_error() == Some(libc::EPERM) => return Ok(false),
            Err(e) => {
                return Err(io::Error::new(
                    e.kind(),
                    format!("could not set the permissions of {name}: {e}"),
                ));
            }
        }
        #[cfg(debug_assertions)]
        abort_for_test();
        Ok(true)
    }
}

/// Fault injection: die like a crash after the change of permissions that
/// `SAQTA_TEST_ABORT_FOLDERS` counts to.
#[cfg(debug_assertions)]
fn abort_for_test() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static CHANGES: AtomicU64 = AtomicU64::new(0);
    units::abort_at(
        "SAQTA_TEST_ABORT_FOLDERS",
        CHANGES.fetch_add(1, Ordering::Relaxed) + 1,
    );
}

/// The bits that opened folders had before.
#[derive(Default)]
pub struct Opened(Vec<(String, u32)>);
impl Opened {
    /// Nothing went into the folders after all: they get their bits back.
    pub fn put_back(self) {
        let Ok(root) = root() else { return };
        for (name, mode) in self.0.iter().rev() {
            if let Ok(Some(folder)) = Folder::at(root.as_raw_fd(), name) {
                let _ = folder.set(name, *mode);
            }
        }
    }
}

fn root() -> io::Result<OwnedFd> {
    sys::open_at(libc::AT_FDCWD, c"/", libc::O_PATH | libc::O_DIRECTORY, 0)
}

/// Before anything moves: make the folders fit for their files. A folder
/// that is gone, or that another user owns, stays as it is.
pub fn open(folders: &Folders) -> io::Result<Opened> {
    let mut opened = Opened::default();
    if folders.is_empty() {
        return Ok(opened);
    }
    let root = root()?;
    for (name, mode) in folders {
        let result = Folder::at(root.as_raw_fd(), name).and_then(|folder| {
            let Some(folder) = folder else {
                return Ok(());
            };
            let before = folder.mode()?;
            if folder.set(name, working(*mode))? {
                opened.0.push((name.clone(), before));
            }
            Ok(())
        });
        if let Err(e) = result {
            opened.put_back();
            return Err(e);
        }
    }
    Ok(opened)
}

/// After everything moved: the exact bits, the inner folders first. Returns
/// the folders whose permissions Saqta may not change, each with its bits.
pub fn close(folders: &Folders) -> io::Result<Folders> {
    let mut refused = Folders::new();
    if folders.is_empty() {
        return Ok(refused);
    }
    let root = root()?;
    for (name, mode) in folders.iter().rev() {
        if let Some(folder) = Folder::at(root.as_raw_fd(), name)?
            && !folder.set(name, *mode)?
        {
            refused.insert(name.clone(), folder.mode()?);
        }
    }
    Ok(refused)
}
