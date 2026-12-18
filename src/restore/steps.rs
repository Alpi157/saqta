//! Replayable filesystem actions. Each handler recognizes an already completed step.
use super::*;

impl Undo {
    pub(super) fn copy_tree(
        from: i32,
        name: &std::ffi::CStr,
        to: i32,
        dest: &std::ffi::CStr,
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
            Self::copy_tree(source.as_raw_fd(), &child, target.as_raw_fd(), &child)?;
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
            if self.state(&temp)?.is_some() {
                // A killed copy may be partial. Retain it before rebuilding from its immutable source.
                let partial = self.backup_path.join(format!(
                    "partial-{}-{}-{}",
                    self.recovery.effect,
                    self.recovery.cursor,
                    journal::now()
                ));
                match self.rename(&temp, &partial) {
                    Ok(()) => {}
                    Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                        let a = self.parent(&temp)?;
                        let b = self.parent(&partial)?;
                        let st = sys::stat_at(a.fd.as_raw_fd(), &a.name)?
                            .ok_or_else(|| io::Error::other("missing partial copy"))?;
                        Self::copy_entry(
                            a.fd.as_raw_fd(),
                            &a.name,
                            b.fd.as_raw_fd(),
                            &b.name,
                            &st,
                        )?;
                        sys::unlink_at(
                            a.fd.as_raw_fd(),
                            &a.name,
                            st.st_mode & libc::S_IFMT == libc::S_IFDIR,
                        )?;
                    }
                    Err(e) => return Err(e),
                }
            }
            let a = self.parent(from)?;
            let b = self.parent(&temp)?;
            Self::copy_tree(a.fd.as_raw_fd(), &a.name, b.fd.as_raw_fd(), &b.name)?;
            progress.1 = self.state(&temp)?;
            journal::json_write(&marker, &progress)?;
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
            self.began.set(true);
            let knowledge = action.clone();
            match action {
                Action::Move { from, to } => self.execute_move(from, to)?,
                Action::Copy { from, to } => {
                    self.copy_atomic(&journal::path(&from)?, &journal::path(&to)?)?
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
            match knowledge {
                Action::Move { from, to } => {
                    if self.recovery.before.as_ref().is_some_and(State::directory) {
                        self.absent.clear();
                    }
                    self.absent.remove(&journal::path(&to)?);
                    self.absent.insert(journal::path(&from)?);
                }
                Action::Directory { path, .. } => {
                    self.absent.remove(&journal::path(&path)?);
                }
                Action::Write { to, .. } => {
                    self.absent.remove(&journal::path(&to)?);
                }
                Action::Copy { .. } | Action::Exchange { .. } => self.absent.clear(),
            }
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
            self.recovery.replaced_input = false;
            // Record the next move's input before a checkpoint, as planning
            // does for a first move: a resume then knows the file it planned
            // to move, even if something replaced it meanwhile.
            if let Some(Action::Move { from, .. }) = self.recovery.pending.get(self.recovery.cursor)
            {
                self.recovery.before = self.state(&journal::path(from)?)?;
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
        let moved =
            journal::state_at(b.fd.as_raw_fd(), &b.name)?.is_some_and(|s| s.same_inode(&expected));
        // A gone source is a deletion, unless a cross-device copy of this
        // step is in progress: its marker exists, and the copy replays.
        let copying = || {
            copy_marker(
                &self.backup_path,
                self.recovery.effect,
                self.recovery.cursor,
            )
            .exists()
        };
        let gone = source.is_none() && !self.recovery.replaced_input;
        let replaced = match &source {
            Some(actual) => !actual.same_inode(&expected),
            None => self.recovery.replaced_input || !copying(),
        };
        if replaced && !moved {
            if from.starts_with(&self.home) {
                return Err(io::Error::other(
                    "recovery move input changed; kept both versions",
                ));
            }
            if !(self.force && self.resuming) {
                return Err(io::Error::other(replaced_source_message(
                    self.id,
                    &journal::display(&from),
                    &journal::display(&to),
                    gone,
                    &self.backup_path,
                )));
            }
            return self.leave_replaced(&from, &to, &expected, source.is_some(), gone);
        }
        // A newer entry at the source of a move that already happened is
        // not this step's input: leave it to the steps that publish there.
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
                    sys::unlink_at(a.fd.as_raw_fd(), &a.name, expected.directory())?;
                }
                Err(e) => return Err(e),
            }
        } else if !moved {
            self.copy_atomic(&from, &to)?;
        }
        let name = journal::display(&to);
        if self
            .recovery
            .data_handles
            .get(&name)
            .is_some_and(|retained| retained.same_inode(&expected))
            && let Some(actual) = self.state(&to)?
            && actual.incarnation.available()
            && !actual.same_inode(&expected)
        {
            // A replayable cross-filesystem copy has a new incarnation. Its
            // publication marker proves this is our retained data, not reuse.
            self.recovery
                .data_handles
                .insert(name.clone(), actual.clone());
            self.recovery.origins.insert(name, (expected, actual));
        }
        Ok(())
    }

    /// A resumed --force run at a move whose source was replaced or deleted
    /// after the step was planned: the file it planned to move is gone. Move
    /// a newer entry to the recovery folder, logged like any displaced
    /// version, leave the destination as it is and go on (decision 0050).
    fn leave_replaced(
        &mut self,
        from: &Path,
        to: &Path,
        expected: &State,
        present: bool,
        gone: bool,
    ) -> io::Result<()> {
        self.recovery.left_in_place.insert(self.recovery.effect);
        if present {
            // Persisted by displace's checkpoint before the entry moves.
            self.recovery.replaced_input = true;
            self.displace(from)?;
        }
        let copy = self
            .kept_link(expected)
            .map(|p| format!("; Saqta keeps that file at {}", journal::display(&p)))
            .unwrap_or_default();
        let note = if gone {
            format!(
                "left {} as it is: {} was deleted after this undo planned to move it there{copy}",
                journal::display(to),
                journal::display(from),
            )
        } else {
            format!(
                "left {} as it is: {} was replaced after this undo planned to move it there, so the file it planned to move is no longer there{copy}; the newer version is kept in {} (see recovery.log)",
                journal::display(to),
                journal::display(from),
                journal::display(&self.backup_path)
            )
        };
        self.output.line(format_args!("{note}"));
        // An automatic restore prints nothing; `saqta undo N --resume`
        // prints these notes after it (see `left_in_place_notes`).
        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(self.backup_path.join(LEFT_IN_PLACE))?;
        writeln!(log, "{note}")?;
        log.sync_data()
    }
    /// Another name of `expected` in this command's store or recovery folder.
    fn kept_link(&self, expected: &State) -> Option<PathBuf> {
        [&self.qpath, &self.backup_path]
            .into_iter()
            .flat_map(|dir| fs::read_dir(dir).into_iter().flatten().flatten())
            .map(|entry| entry.path())
            .find(|p| {
                self.state(p)
                    .ok()
                    .flatten()
                    .is_some_and(|s| s.same_inode(expected))
            })
    }

    fn execute_directory(&mut self, path: String, before: State) -> io::Result<()> {
        let p = journal::path(&path)?;
        let at = self.parent(&p)?;
        if sys::stat_at(at.fd.as_raw_fd(), &at.name)?.is_none() {
            sys::mkdir_at(at.fd.as_raw_fd(), &at.name, before.mode & 0o7777)?;
        }
        let fd = sys::open_at(
            at.fd.as_raw_fd(),
            &at.name,
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
            0,
        )?;
        sys::metadata_fd(fd.as_raw_fd(), before.mode, before.mtime, before.mtime_ns)?;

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
        dst.sync_all()?;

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
            first = self
                .state(&path_a)?
                .ok_or_else(|| io::Error::other("missing exchange input"))?;
            second = self
                .state(&path_b)?
                .ok_or_else(|| io::Error::other("missing exchange input"))?;
            self.recovery.before = Some(first.clone());
            self.recovery.pending[self.recovery.cursor] = Action::Exchange {
                a: a.clone(),
                b: b.clone(),
                first: first.clone(),
                second: second.clone(),
            };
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
