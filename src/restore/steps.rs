//! Replayable filesystem actions. Each handler recognizes an already completed step.
use super::*;

impl Undo {
    pub(super) fn copy_tree(
        from: i32,
        name: &std::ffi::CStr,
        to: i32,
        dest: &std::ffi::CStr,
    ) -> io::Result<()> {
        Self::copy_folders(from, name, to, dest, &mut Vec::new())
    }

    /// `copy_tree` that adds each folder it makes to `made`, with the folder
    /// that it is a copy of. Both are the open folders, whatever happens to
    /// their names meanwhile.
    pub(super) fn copy_folders(
        from: i32,
        name: &std::ffi::CStr,
        to: i32,
        dest: &std::ffi::CStr,
        made: &mut Vec<Copied>,
    ) -> io::Result<()> {
        let st = sys::stat_at(from, name)?
            .ok_or_else(|| io::Error::other("missing displaced move input"))?;
        if st.st_mode & libc::S_IFMT != libc::S_IFDIR {
            return Self::copy_entry(from, name, to, dest, &st);
        }
        let source = sys::open_at(
            from,
            name,
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
            0,
        )?;
        sys::mkdir_at(to, dest, 0o700)?;
        let target = sys::open_at(
            to,
            dest,
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
            0,
        )?;
        for entry in fs::read_dir(format!("/proc/self/fd/{}", source.as_raw_fd()))? {
            let child = cstr(&entry?.file_name())?;
            Self::copy_folders(source.as_raw_fd(), &child, target.as_raw_fd(), &child, made)?;
        }
        if let (Some(new), Some(old)) = (
            journal::state_at(target.as_raw_fd(), c".")?,
            journal::state_at(source.as_raw_fd(), c".")?,
        ) {
            made.push(Copied { new, old });
        }
        sys::metadata_fd(
            target.as_raw_fd(),
            st.st_mode,
            st.st_mtime,
            st.st_mtime_nsec,
        )
    }
    fn copy_entry(
        from: i32,
        name: &std::ffi::CStr,
        to: i32,
        dest: &std::ffi::CStr,
        st: &libc::stat,
    ) -> io::Result<()> {
        match st.st_mode & libc::S_IFMT {
            libc::S_IFREG => {
                let src = sys::open_at(
                    from,
                    name,
                    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
                    0,
                )?;
                let dst = sys::open_at(
                    to,
                    dest,
                    libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW,
                    0o600,
                )?;
                sys::copy_regular(File::from(src), File::from(dst), st)
            }
            libc::S_IFLNK => {
                let target = fs::read_link(
                    PathBuf::from(format!("/proc/self/fd/{from}"))
                        .join(OsStr::from_bytes(name.to_bytes())),
                )?;
                sys::symlink_at(&cstr(target.as_os_str())?, to, dest)?;
                sys::symlink_mtime(to, dest, st.st_mtime, st.st_mtime_nsec)
            }
            libc::S_IFDIR => {
                // Cross-filesystem directory backups are safe only when empty.
                let source = sys::open_at(
                    from,
                    name,
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
                    0,
                )?;
                if fs::read_dir(format!("/proc/self/fd/{}", source.as_raw_fd()))?
                    .next()
                    .is_some()
                {
                    return Err(io::Error::other(
                        "cannot move a nonempty directory across filesystems; kept it in place",
                    ));
                }
                sys::mkdir_at(to, dest, st.st_mode & 0o7777)?;
                let fd = sys::open_at(
                    to,
                    dest,
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
                    0,
                )?;
                sys::metadata_fd(fd.as_raw_fd(), st.st_mode, st.st_mtime, st.st_mtime_nsec)
            }
            _ => Err(io::Error::other(
                "cannot copy a special file across filesystems; kept it in place",
            )),
        }
    }

    /// A killed copy may be partial. Retain it in the recovery folder.
    fn keep_partial(&self, temp: &Path) -> io::Result<()> {
        if self.state(temp)?.is_none() {
            return Ok(());
        }
        let partial = self.backup_path.join(format!(
            "partial-{}-{}-{}",
            self.recovery.effect,
            self.recovery.cursor,
            journal::now()
        ));
        match self.rename(temp, &partial) {
            Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                let a = self.parent(temp)?;
                let b = self.parent(&partial)?;
                let st = sys::stat_at(a.fd.as_raw_fd(), &a.name)?
                    .ok_or_else(|| io::Error::other("missing partial copy"))?;
                Self::copy_entry(a.fd.as_raw_fd(), &a.name, b.fd.as_raw_fd(), &b.name, &st)?;
                sys::unlink_at(
                    a.fd.as_raw_fd(),
                    &a.name,
                    st.st_mode & libc::S_IFMT == libc::S_IFDIR,
                )
            }
            result => result,
        }
    }
    /// Planning the step at the cursor again gives up a copy it began and
    /// never finished. Retire the marker, or the new step would take that
    /// copy for its own.
    pub(super) fn retire_copy(&self) -> io::Result<()> {
        let (effect, cursor) = (self.recovery.effect, self.recovery.cursor);
        let marker = copy_marker(&self.backup_path, effect, cursor);
        if !marker.exists() {
            return Ok(());
        }
        let (temp, _): (String, Option<State>) = journal::read_json(&marker)?;
        self.keep_partial(&journal::path(&temp)?)?;
        let retired = format!("retired-copy-{effect}-{cursor}-{}.json", journal::now());
        fs::rename(&marker, self.backup_path.join(retired))
    }

    /// Copy one kept version within the store. The copy gets its name in one
    /// step, once it is whole, and only this step makes that name. So the
    /// name itself says that the step ran, and the copy needs no marker.
    fn copy_kept(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        if self.resuming
            && let Some(there) = self.state(to)?
        {
            let whole = self.state(from)?.is_some_and(|source| {
                source.mode == there.mode
                    && (source.mtime, source.mtime_ns) == (there.mtime, there.mtime_ns)
                    && (source.directory() || source.size == there.size)
            });
            if whole {
                return Ok(());
            }
            self.keep_partial(to)?;
        }
        let temp = to.with_file_name(format!(".saqta-restore-{}-{}", sys::pid(), journal::now()));
        let a = self.parent(from)?;
        let b = self.parent(&temp)?;
        Self::copy_tree(a.fd.as_raw_fd(), &a.name, b.fd.as_raw_fd(), &b.name)?;
        #[cfg(debug_assertions)]
        units::abort_at("SAQTA_TEST_ABORT_COPYING", self.recovery.steps);
        self.rename(&temp, to)
    }

    fn copy_atomic(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        let marker = copy_marker(
            &self.backup_path,
            self.recovery.effect,
            self.recovery.cursor,
        );
        let mut progress: (String, Option<State>) = if marker.exists() {
            journal::read_json(&marker)?
        } else {
            let temp =
                to.with_file_name(format!(".saqta-restore-{}-{}", sys::pid(), journal::now()));
            let progress = (journal::display(&temp), None);
            journal::json_write(&marker, &progress)?;
            progress
        };
        let temp = journal::path(&progress.0)?;
        if progress.1.is_none() {
            self.keep_partial(&temp)?;
            let a = self.parent(from)?;
            let b = self.parent(&temp)?;
            Self::copy_tree(a.fd.as_raw_fd(), &a.name, b.fd.as_raw_fd(), &b.name)?;
            #[cfg(debug_assertions)]
            units::abort_at("SAQTA_TEST_ABORT_COPYING", self.recovery.steps);
            progress.1 = self.state(&temp)?;
            journal::json_write(&marker, &progress)?;
            #[cfg(debug_assertions)]
            units::abort_at("SAQTA_TEST_ABORT_STAGED", self.recovery.steps);
        }
        let st = progress
            .1
            .ok_or_else(|| io::Error::other("missing staged copy"))?;
        if self.state(&temp)?.is_none() && self.state(to)?.is_some_and(|s| s.same_inode(&st)) {
            return Ok(());
        }
        self.publish(&temp, to)
    }
    pub(super) fn execute(&mut self) -> io::Result<()> {
        while let Some(action) = self.recovery.pending.get(self.recovery.cursor).cloned() {
            self.moved.sync_if_due()?;
            // Fault injection: fail, not crash, once k steps are done, at a
            // clean action boundary. k = 0 fails before any change.
            #[cfg(debug_assertions)]
            if std::env::var("SAQTA_TEST_FAIL_RESTORE_AFTER")
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                == Some(self.recovery.steps)
            {
                self.save_state()?;
                return Err(io::Error::other(format!(
                    "injected restore failure after {} steps",
                    self.recovery.steps
                )));
            }
            #[cfg(debug_assertions)]
            self.race_edit();
            // A unit reads a project entry a person may have changed since
            // the plan was made: refuse before it starts (decision 0052).
            self.check_unit_start()?;
            self.began.set(true);
            let knowledge = action.clone();
            if let Action::Move { to, .. }
            | Action::Copy { to, .. }
            | Action::Directory { path: to, .. } = &action
            {
                self.make_missing(&journal::path(to)?)?;
            }
            match action {
                Action::Move { from, to } => self.execute_move(from, to)?,
                Action::Copy { from, to } => {
                    let (from, to) = (journal::path(&from)?, journal::path(&to)?);
                    if units::kept_copy(&self.home, &from, &to)
                        && matches!(copying(&self.backup_path, &self.recovery)?, Copying::No)
                    {
                        self.copy_kept(&from, &to)?;
                    } else {
                        self.copy_atomic(&from, &to)?;
                        self.copied_folders(&from, &to)?;
                    }
                }
                Action::Directory { path, before } => self.execute_directory(path, before)?,
                Action::Write { from, to, before } => self.execute_write(from, to, before)?,
                Action::Exchange {
                    a,
                    b,
                    first,
                    second,
                } => self.execute_exchange(a, b, first, second)?,
            }
            // Only optimize absences proved by preflight or a completed move.
            // Publication still uses NOREPLACE if unrelated work appears later.
            match &knowledge {
                Action::Move { from, to } => {
                    if self.recovery.before.as_ref().is_some_and(State::directory) {
                        self.absent = HashSet::new();
                    }
                    self.absent.remove(&journal::path(to)?);
                    self.absent.insert(journal::path(from)?);
                }
                Action::Directory { path, .. } => {
                    self.absent.remove(&journal::path(path)?);
                }
                Action::Write { to, .. } => {
                    self.absent.remove(&journal::path(to)?);
                }
                Action::Copy { .. } | Action::Exchange { .. } => self.absent = HashSet::new(),
            }
            for name in units::named(&knowledge) {
                self.changed(&journal::path(name)?);
            }
            // The files that this run wrote in place go where they are moved.
            match &knowledge {
                Action::Move { from: a, to: b } | Action::Exchange { a, b, .. } => move_names(
                    &mut self.wrote,
                    &journal::path(a)?,
                    &journal::path(b)?,
                    matches!(knowledge, Action::Exchange { .. }),
                )?,
                _ => {}
            }
            self.expect_after(&knowledge)?;
            // Abort after the mutation but before its completion record. Resume must identify it.
            #[cfg(debug_assertions)]
            if std::env::var("SAQTA_TEST_ABORT_AFTER")
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                == Some(self.recovery.steps + 1)
            {
                sys::exit(86);
            }
            self.recovery.cursor += 1;
            self.recovery.steps += 1;
            self.recovery.before = None;
            // Record the next move's input before a checkpoint, as planning
            // does for a first move: the entry the plan expects there, so a
            // replacement since is never taken for it.
            if let Some(Action::Move { from, .. }) =
                self.recovery.pending.get(self.recovery.cursor).cloned()
            {
                self.recovery.before = self.input_state(&from)?;
            }
            if self.recovery.cursor < self.recovery.pending.len() {
                self.save_state()?;
            }
        }
        Ok(())
    }
    fn execute_move(&mut self, from: String, to: String) -> io::Result<()> {
        let from = journal::path(&from)?;
        let to = journal::path(&to)?;
        let a = self.parent(&from)?;
        let b = self.parent(&to)?;
        let source = journal::state_at(a.fd.as_raw_fd(), &a.name)?;
        if self.recovery.before.is_none() {
            self.recovery.before = source.clone();
            if self.recovery.before.is_none() {
                return Err(io::Error::other("missing recovery move source"));
            }
            self.save_state()?;
        }
        let expected = self
            .recovery
            .before
            .clone()
            .ok_or_else(|| io::Error::other("missing move identity"))?;
        let copy = copying(&self.backup_path, &self.recovery)?;
        let staged = match &copy {
            Copying::Staged(staged) => Some(staged),
            Copying::No | Copying::Begun => None,
        };
        // The destination has the entry, or its finished cross-device copy.
        let moved = journal::state_at(b.fd.as_raw_fd(), &b.name)?.is_some_and(|s| {
            s.same_inode(&expected) || staged.is_some_and(|copy| s.same_inode(copy))
        });
        // A gone source is a deletion, unless a cross-device copy of this
        // step is in progress: the copy replays. Once the copy is complete,
        // a source saved in place since is newer than it: never remove it.
        let replaced = match &source {
            Some(actual) if staged.is_some() => !units::unchanged(Some(&expected), Some(actual)),
            Some(actual) => !actual.same_inode(&expected),
            None => matches!(copy, Copying::No),
        };
        if replaced && !moved && staged.is_none() {
            if from.starts_with(&self.home) {
                return Err(io::Error::other(
                    "recovery move input changed; kept both versions",
                ));
            }
            // A project input moves only at a unit start, and this one never
            // ran: neither the entry nor a finished copy of it is elsewhere.
            // The refusal over a changed path (decision 0052).
            return Err(self.stale(vec![journal::display(&from)]));
        }
        // A newer entry at the source of a move that already happened, or
        // whose copy is complete, is not this step's input: leave it to the
        // steps that publish there.
        if source.is_some() && !replaced {
            let rename = |a: &Parent, b: &Parent| {
                sys::rename_at(
                    a.fd.as_raw_fd(),
                    &a.name,
                    b.fd.as_raw_fd(),
                    &b.name,
                    libc::RENAME_NOREPLACE,
                )
            };
            let mut result = rename(&a, &b);
            if let Err(e) = result {
                if e.raw_os_error() == Some(libc::EEXIST) {
                    self.occupied(&to, e)?;
                    result = rename(&a, &b);
                } else {
                    result = Err(e);
                }
            }
            match result {
                Ok(()) => {}
                Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                    self.copy_atomic(&from, &to)?;
                    self.copied_folders(&from, &to)?;
                    sys::unlink_at(a.fd.as_raw_fd(), &a.name, expected.directory())?;
                }
                Err(e) => return Err(e),
            }
        } else if !moved {
            self.copy_atomic(&from, &to)?;
        }
        if self
            .recovery
            .data_handles
            .get(&to)
            .is_some_and(|retained| retained.same_inode(&expected))
            && let Some(actual) = self.state(&to)?
            && actual.incarnation.available()
            && !actual.same_inode(&expected)
        {
            // A replayable cross-filesystem copy has a new incarnation. Its
            // publication marker proves this is our retained data, not reuse.
            self.recovery
                .data_handles
                .insert(to.clone(), actual.clone());
            self.recovery.origins.insert(to.clone(), (expected, actual));
            self.learned(&to);
        }
        Ok(())
    }

    /// Make the folders above `to` that are gone: an undo that has begun
    /// never stops because someone removed one. This can run again. A file
    /// where a folder was is newer work, as at a publication.
    fn make_missing(&mut self, to: &Path) -> io::Result<()> {
        if self.automatic
            || to.starts_with(&self.home)
            || !parent_missing(self.root.as_raw_fd(), to)
        {
            return Ok(());
        }
        let mut above: Vec<&Path> = to.ancestors().skip(1).collect();
        // Not the root folder.
        above.pop();
        let mut mode = libc::S_IFDIR | 0o755;
        for folder in above.into_iter().rev() {
            if let Some(there) = self.state(folder)?.filter(State::directory) {
                mode = there.mode;
                continue;
            }
            let name = journal::display(folder);
            let new = self.new_folder(&name, mode);
            mode = new.mode;
            self.execute_directory(name, new)?;
            self.absent.remove(folder);
        }
        Ok(())
    }

    fn execute_directory(&mut self, path: String, before: State) -> io::Result<()> {
        let p = journal::path(&path)?;
        let at = self.parent(&p)?;
        match sys::stat_at(at.fd.as_raw_fd(), &at.name)? {
            None => sys::mkdir_at(at.fd.as_raw_fd(), &at.name, before.mode & 0o7777)?,
            // Newer work where the folder goes, as at a publication: a
            // resumed --force run moves it aside, any other run refuses.
            Some(st) if st.st_mode & libc::S_IFMT != libc::S_IFDIR => {
                self.occupied(&p, io::Error::from_raw_os_error(libc::EEXIST))?;
                sys::mkdir_at(at.fd.as_raw_fd(), &at.name, before.mode & 0o7777)?;
            }
            Some(_) => {}
        }
        let fd = sys::open_at(
            at.fd.as_raw_fd(),
            &at.name,
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
            0,
        )?;
        sys::metadata_fd(fd.as_raw_fd(), before.mode, before.mtime, before.mtime_ns)?;
        // `make_parents` makes folders that stand for none.
        if (before.dev, before.ino) != (0, 0)
            && let Some(new) = journal::state_at(at.fd.as_raw_fd(), &at.name)?
        {
            self.stands_for(&new, &before);
        }
        Ok(())
    }

    /// Folder `new` stands for `old` from now on (decision 0074). Without
    /// this note a later plain undo refuses, and nothing is lost. So a
    /// failure never stops the undo.
    fn stands_for(&mut self, new: &State, old: &State) {
        let added = match &mut self.stands {
            Some(log) => log.add(new, old),
            none => stands::Log::open(&self.home).and_then(|log| none.insert(log).add(new, old)),
        };
        if let Err(e) = added {
            let folder = self.home.join("cmd").join(self.id.to_string());
            journal::warn_at(&folder, &format!("folder record: {e}"));
        }
    }

    /// `to` is a copy of `from`. The folders in it stand for the first ones.
    fn copied_folders(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        if to.starts_with(&self.home) {
            return Ok(());
        }
        let mut open = vec![(from.to_owned(), to.to_owned())];
        while let Some((from, to)) = open.pop() {
            let (Some(old), Some(new)) = (self.state(&from)?, self.state(&to)?) else {
                continue;
            };
            if !old.directory() || !new.directory() {
                continue;
            }
            self.stands_for(&new, &old);
            for entry in fs::read_dir(&to)? {
                let name = entry?.file_name();
                open.push((from.join(&name), to.join(&name)));
            }
        }
        Ok(())
    }

    fn execute_write(&mut self, from: String, to: String, before: State) -> io::Result<()> {
        let to = journal::path(&to)?;
        self.repair_target(&to)?;
        let at = self.parent(&to)?;
        let fd = sys::open_at(
            at.fd.as_raw_fd(),
            &at.name,
            libc::O_WRONLY | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_NONBLOCK,
            0o600,
        )?;
        let mut dst = File::from(fd);
        if !from.is_empty() {
            let source = self.parent(&journal::path(&from)?)?;
            let mut src = File::from(sys::open_at(
                source.fd.as_raw_fd(),
                &source.name,
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
                0,
            )?);
            dst.set_len(0)?;
            use std::io::Read;
            if io::copy(&mut (&mut src).take(before.size as u64), &mut dst)? != before.size as u64 {
                return Err(io::Error::other("short recovery write; source retained"));
            }
        }
        dst.set_len(before.size as u64)?;
        sys::metadata_fd(dst.as_raw_fd(), before.mode, before.mtime, before.mtime_ns)?;
        self.written.add(dst)?;
        if !from.is_empty() {
            self.wrote.insert(to, (before, journal::path(&from)?));
        }
        Ok(())
    }

    fn execute_exchange(
        &mut self,
        a: String,
        b: String,
        first: State,
        second: State,
    ) -> io::Result<()> {
        let mut first = first;
        let mut second = second;
        let path_a = journal::path(&a)?;
        let path_b = journal::path(&b)?;
        if self.recovery.before.is_none() {
            // Both sides must still be what the plan expects.
            first = self.exchange_input(&a)?;
            second = self.exchange_input(&b)?;
            self.recovery.before = Some(first.clone());
            if let Some(action) = self.recovery.pending.change(self.recovery.cursor) {
                *action = Action::Exchange {
                    a: a.clone(),
                    b: b.clone(),
                    first: first.clone(),
                    second: second.clone(),
                };
            }
            self.save_state()?;
        }
        let a = path_a;
        let b = path_b;
        if !(self.state(&a)?.is_some_and(|s| s.same_inode(&second))
            && self.state(&b)?.is_some_and(|s| s.same_inode(&first)))
        {
            let x = self.parent(&a)?;
            let y = self.parent(&b)?;
            sys::rename_at(
                x.fd.as_raw_fd(),
                &x.name,
                y.fd.as_raw_fd(),
                &y.name,
                libc::RENAME_EXCHANGE,
            )?;
        }

        Ok(())
    }
}
