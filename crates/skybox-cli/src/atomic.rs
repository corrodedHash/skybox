//! Shared atomic file replacement: sibling temp file, sync, mode, rename.
//!
//! Callers are responsible for resolving symlinked targets and ensuring the
//! target's parent/permissions fit their state layout. The temporary file is
//! created beside the target with a per-process name so rename stays in the
//! same filesystem, and is removed on any write or publish failure.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub struct AtomicWrite<'a> {
    pub target: &'a Path,
    pub contents: &'a [u8],
    pub mode: u32,
    pub create_parents: bool,
}

#[derive(Debug)]
pub enum AtomicWriteError {
    TempSymlink(PathBuf),
    Write(io::Error),
    Publish(io::Error),
}

pub fn write_atomic(options: AtomicWrite<'_>) -> Result<(), AtomicWriteError> {
    let target = options.target;
    let parent = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if options.create_parents {
        fs::create_dir_all(parent).map_err(AtomicWriteError::Write)?;
    }
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let temporary = parent.join(format!(".{file_name}.tmp.{}", std::process::id()));
    if let Ok(metadata) = fs::symlink_metadata(&temporary) {
        if metadata.file_type().is_symlink() {
            return Err(AtomicWriteError::TempSymlink(temporary));
        }
        let _ = fs::remove_file(&temporary);
    }
    let write = || -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(options.contents)?;
        file.sync_all()?;
        fs::set_permissions(&temporary, fs::Permissions::from_mode(options.mode))
    };
    if let Err(error) = write() {
        let _ = fs::remove_file(&temporary);
        return Err(AtomicWriteError::Write(error));
    }
    if let Err(error) = fs::rename(&temporary, target) {
        let _ = fs::remove_file(&temporary);
        return Err(AtomicWriteError::Publish(error));
    }
    if let Ok(directory) = File::open(parent) {
        let _ = directory.sync_all();
    }
    Ok(())
}
