//! Low-level private-directory and private-file helpers.

use std::fs::File;
use std::io::{self, Read, Write};
use std::mem::MaybeUninit;
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fd::{AsFd, BorrowedFd, OwnedFd};
use rustix::fs::{
    fchmod, fstat, mkdirat, openat, renameat, unlinkat, AtFlags, Mode, OFlags, RawDir,
};
use rustix::io::Errno;
use rustix::process::geteuid;
use serde_json::Value;

use crate::State;

static TEMPORARY: AtomicU64 = AtomicU64::new(0);

impl State {
    /// Open (and optionally create) the `<kind>/<owner>/<repo>` directory.
    ///
    /// This is the only walk from the state root through record directories;
    /// record logic lives in `lib.rs` and `listing.rs` and calls this method
    /// instead of raw directory helpers.
    pub(crate) fn kind_dir(
        &self,
        kind: &str,
        owner: &str,
        repo: &str,
        create: bool,
    ) -> io::Result<OwnedFd> {
        let kind_dir = open_child_dir(self.root.as_fd(), kind, create)?;
        let owner_dir = open_child_dir(kind_dir.as_fd(), owner, create)?;
        open_child_dir(owner_dir.as_fd(), repo, create)
    }
}

pub(crate) fn secure_directory(fd: &OwnedFd) -> io::Result<()> {
    let metadata = fstat(fd).map_err(io::Error::from)?;
    if metadata.st_mode & 0o170000 != 0o040000 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "state path is not a directory",
        ));
    }
    if metadata.st_uid as u32 != geteuid().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "state directory is not owned by this user",
        ));
    }
    fchmod(fd, Mode::from_bits_truncate(0o700)).map_err(io::Error::from)
}

pub(crate) fn open_child_dir(
    parent: BorrowedFd<'_>,
    name: &str,
    create: bool,
) -> io::Result<OwnedFd> {
    if create {
        match mkdirat(parent, name, Mode::from_bits_truncate(0o700)) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(err) => return Err(err.into()),
        }
    }
    let fd = openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(io::Error::from)?;
    secure_directory(&fd)?;
    Ok(fd)
}

pub(crate) fn list_names(dir: BorrowedFd<'_>) -> io::Result<Vec<String>> {
    let mut buffer = [MaybeUninit::<u8>::uninit(); 4096];
    let mut entries = RawDir::new(dir, &mut buffer);
    let mut names = Vec::new();
    while let Some(entry) = entries.next() {
        let entry = entry.map_err(io::Error::from)?;
        let bytes = entry.file_name().to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        let name = std::str::from_utf8(bytes)
            .map_err(|_| corrupt_state("state entry is not valid UTF-8"))?;
        names.push(name.to_owned());
    }
    Ok(names)
}

pub(crate) fn corrupt_state(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) fn read_json(dir: BorrowedFd<'_>, name: &str) -> Option<Value> {
    let bytes = read_file(dir, name).ok().flatten()?;
    serde_json::from_slice(&bytes).ok()
}

pub(crate) fn read_file(dir: BorrowedFd<'_>, name: &str) -> io::Result<Option<Vec<u8>>> {
    match openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    ) {
        Ok(fd) => {
            let metadata = fstat(&fd).map_err(io::Error::from)?;
            if metadata.st_mode & 0o170000 != 0o100000
                || metadata.st_uid as u32 != geteuid().as_raw()
                || metadata.st_mode & 0o077 != 0
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "state record is not a private regular file",
                ));
            }
            let mut file = File::from(fd);
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            Ok(Some(bytes))
        }
        Err(Errno::NOENT) => Ok(None),
        Err(err) => Err(err.into()),
    }
}

pub(crate) fn write_file(dir: BorrowedFd<'_>, name: &str, bytes: &[u8]) -> io::Result<()> {
    let temporary = format!(
        ".{name}.tmp-{}-{}",
        process::id(),
        TEMPORARY.fetch_add(1, Ordering::Relaxed)
    );
    let fd = openat(
        dir,
        temporary.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_bits_truncate(0o600),
    )
    .map_err(io::Error::from)?;
    let mut file = File::from(fd);
    let written = fchmod(&file, Mode::from_bits_truncate(0o600))
        .map_err(io::Error::from)
        .and_then(|()| file.write_all(bytes))
        .and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = written {
        let _ = unlinkat(dir, temporary.as_str(), AtFlags::empty());
        return Err(err);
    }
    if let Err(err) = renameat(dir, temporary.as_str(), dir, name) {
        let _ = unlinkat(dir, temporary.as_str(), AtFlags::empty());
        return Err(err.into());
    }
    Ok(())
}

pub(crate) fn remove_file(dir: BorrowedFd<'_>, name: &str) -> io::Result<bool> {
    match unlinkat(dir, name, AtFlags::empty()) {
        Ok(()) => Ok(true),
        Err(Errno::NOENT) => Ok(false),
        Err(err) => Err(err.into()),
    }
}
