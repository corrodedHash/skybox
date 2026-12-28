//! Human-owned state shared by `skybox` and `skybox-bridge`.
//!
//! Three small records, all keyed by the repository slug (`owner/repo`):
//!
//! * **push** — the last commit the bridge pushed for a branch. A branch that
//!   exists on the remote may only be updated when its head is still this
//!   commit, so the bridge never rewrites a branch it did not create.
//! * **pr** — a pull request the bridge opened (or found) for a branch. This is
//!   the implicit provenance that lets `edit_pr` touch it.
//! * **allow** — a pull request the human explicitly granted to update with
//!   `skybox allow-pr`: non-force fast-forward pushes to its head and
//!   `edit_pr` metadata.
//!
//! The directory lives under `$XDG_STATE_HOME/skybox` (default
//! `~/.local/state/skybox`), in the human's home. The agent cannot read or
//! write it, so these records are a human-owned decision and not another
//! sandbox-writable allowlist. The directory is `0700`, every file is `0600`,
//! and all operations are relative to the opened directory with `O_NOFOLLOW`.
//!
//! This crate is human-side only: `skybox-mcp` does not depend on it.

#![forbid(unsafe_code)]

mod listing;
pub mod origin;
mod record;
mod store;

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{fchmod, flock, fstat, openat, FlockOperation, Mode, OFlags};
use rustix::process::geteuid;

pub use origin::{read_origin_snapshot, read_recorded_origin, OriginError};
pub use record::{valid_branch, AllowRecord, PrRecord, PushRecord};

use record::{branch_key, valid_name, validate_allow, validate_pr, validate_push};
use store::{open_child_dir, read_json, secure_directory, write_file};

/// The directory name under the state root.
const APP: &str = "skybox";

/// `$XDG_STATE_HOME/skybox`, or `~/.local/state/skybox`.
pub fn default_dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_STATE_HOME") {
        let xdg = PathBuf::from(xdg);
        if xdg.is_absolute() {
            return Some(xdg.join(APP));
        }
    }
    let home = std::env::var_os("HOME")?;
    let home = PathBuf::from(home);
    if home.as_os_str().is_empty() {
        return None;
    }
    Some(home.join(".local").join("state").join(APP))
}

/// An open handle to an existing, private state directory.
#[derive(Debug)]
pub struct State {
    root: OwnedFd,
    path: PathBuf,
}

impl State {
    /// Open an existing state directory. Requires that it is ours, is a real
    /// directory, and is not group- or world-accessible.
    pub fn open(path: &Path) -> io::Result<Self> {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.file_type().is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "state path is not a directory",
            ));
        }
        if metadata.uid() != geteuid().as_raw() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "state directory is not owned by this user",
            ));
        }
        let root = rustix::fs::open(
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io::Error::from)?;
        let opened = fstat(&root).map_err(io::Error::from)?;
        if opened.st_dev as u64 != metadata.dev()
            || opened.st_ino as u64 != metadata.ino()
            || opened.st_uid as u32 != geteuid().as_raw()
        {
            return Err(io::Error::other("state directory changed while opening it"));
        }
        secure_directory(&root)?;
        Ok(Self {
            root,
            path: path.to_path_buf(),
        })
    }

    /// Create the directory if needed, then open it with [`State::open`].
    pub fn open_or_create(path: &Path) -> io::Result<Self> {
        fs::create_dir_all(path)?;
        Self::open(path)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn read_push(&self, owner: &str, repo: &str, branch: &str) -> Option<PushRecord> {
        if !valid_name(owner) || !valid_name(repo) || !valid_branch(branch) {
            return None;
        }
        let dir = self.kind_dir("push", owner, repo, false).ok()?;
        let value = read_json(dir.as_fd(), &format!("{}.json", branch_key(branch)))?;
        PushRecord::from_json(&value, owner, repo, branch)
    }

    pub fn write_push(&self, record: &PushRecord) -> io::Result<()> {
        validate_push(record)?;
        let dir = self.kind_dir("push", &record.owner, &record.repo, true)?;
        let bytes = serde_json::to_vec(&record.to_json())
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        write_file(
            dir.as_fd(),
            &format!("{}.json", branch_key(&record.branch)),
            &bytes,
        )
    }

    /// Serialize `open_pr`'s read-push-write sequence for one branch. Held
    /// until the returned guard is dropped.
    pub fn lock_push(&self, owner: &str, repo: &str, branch: &str) -> io::Result<PushLock> {
        if !valid_name(owner) || !valid_name(repo) || !valid_branch(branch) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid push record key",
            ));
        }
        let dir = self.kind_dir("push", owner, repo, true)?;
        let name = format!("{}.lock", branch_key(branch));
        let fd = openat(
            dir.as_fd(),
            name.as_str(),
            OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_bits_truncate(0o600),
        )
        .map_err(io::Error::from)?;
        let file = File::from(fd);
        fchmod(&file, Mode::from_bits_truncate(0o600)).map_err(io::Error::from)?;
        flock(&file, FlockOperation::LockExclusive).map_err(io::Error::from)?;
        Ok(PushLock { file })
    }

    pub fn read_pr(&self, owner: &str, repo: &str, number: u64) -> Option<PrRecord> {
        if !valid_name(owner) || !valid_name(repo) || number == 0 {
            return None;
        }
        let dir = self.kind_dir("pr", owner, repo, false).ok()?;
        let value = read_json(dir.as_fd(), &format!("{number}.json"))?;
        PrRecord::from_json(&value, owner, repo, number)
    }

    pub fn write_pr(&self, record: &PrRecord) -> io::Result<()> {
        validate_pr(record)?;
        let dir = self.kind_dir("pr", &record.owner, &record.repo, true)?;
        let bytes = serde_json::to_vec(&record.to_json())
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        write_file(dir.as_fd(), &format!("{}.json", record.number), &bytes)
    }

    pub fn is_allowed(&self, owner: &str, repo: &str, number: u64) -> bool {
        if !valid_name(owner) || !valid_name(repo) || number == 0 {
            return false;
        }
        let Ok(dir) = self.kind_dir("allow", owner, repo, false) else {
            return false;
        };
        let Some(value) = read_json(dir.as_fd(), &format!("{number}.json")) else {
            return false;
        };
        AllowRecord::from_json(&value, owner, repo, number).is_some()
    }

    pub fn write_allow(&self, record: &AllowRecord) -> io::Result<()> {
        validate_allow(record)?;
        let dir = self.kind_dir("allow", &record.owner, &record.repo, true)?;
        let bytes = serde_json::to_vec(&record.to_json())
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        write_file(dir.as_fd(), &format!("{}.json", record.number), &bytes)
    }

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

/// Held for the duration of one branch update.
pub struct PushLock {
    file: File,
}

impl Drop for PushLock {
    fn drop(&mut self) {
        let _ = flock(&self.file, FlockOperation::Unlock);
    }
}

#[cfg(test)]
mod tests;
