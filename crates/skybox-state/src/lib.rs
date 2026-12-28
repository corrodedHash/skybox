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

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::mem::MaybeUninit;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fd::{AsFd, BorrowedFd, OwnedFd};
use rustix::fs::{
    fchmod, flock, fstat, mkdirat, openat, renameat, unlinkat, AtFlags, FlockOperation, Mode,
    OFlags, RawDir,
};
use rustix::io::Errno;
use rustix::process::geteuid;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub mod origin;
pub use origin::{read_origin_snapshot, read_recorded_origin, OriginError};

static TEMPORARY: AtomicU64 = AtomicU64::new(0);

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

/// The last commit the bridge pushed for a branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushRecord {
    pub owner: String,
    pub repo: String,
    pub branch: String,
    pub sha: String,
}

/// A pull request the bridge opened or found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrRecord {
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub head: String,
}

/// A pull request the human explicitly granted to update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllowRecord {
    pub owner: String,
    pub repo: String,
    pub number: u64,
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
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "state directory changed while opening it",
            ));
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
        let value = record.to_json();
        let bytes = serde_json::to_vec(&value)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        write_file(
            dir.as_fd(),
            &format!("{}.json", branch_key(&record.branch)),
            &bytes,
        )
    }

    pub fn remove_push(&self, owner: &str, repo: &str, branch: &str) -> io::Result<bool> {
        if !valid_name(owner) || !valid_name(repo) || !valid_branch(branch) {
            return Ok(false);
        }
        let dir = match self.kind_dir("push", owner, repo, false) {
            Ok(dir) => dir,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(err),
        };
        remove_file(dir.as_fd(), &format!("{}.json", branch_key(branch)))
    }

    /// Every bridge-pushed branch record, optionally filtered to one repository.
    ///
    /// Corruption is an error rather than an empty result: the CLI must not
    /// silently pretend a broken state tree has no provenance.
    pub fn list_push(&self, remote: Option<(&str, &str)>) -> io::Result<Vec<PushRecord>> {
        let push = match open_child_dir(self.root.as_fd(), "push", false) {
            Ok(dir) => dir,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let mut records = Vec::new();
        for owner in list_names(push.as_fd())? {
            if !valid_name(&owner) {
                return Err(corrupt_state("invalid push owner directory"));
            }
            if let Some((wanted, _)) = remote {
                if owner != wanted {
                    continue;
                }
            }
            let owner_dir = open_child_dir(push.as_fd(), &owner, false)?;
            for repo in list_names(owner_dir.as_fd())? {
                if !valid_name(&repo) {
                    return Err(corrupt_state("invalid push repository directory"));
                }
                if let Some((_, wanted)) = remote {
                    if repo != wanted {
                        continue;
                    }
                }
                let repo_dir = open_child_dir(owner_dir.as_fd(), &repo, false)?;
                for name in list_names(repo_dir.as_fd())? {
                    let Some(stem) = name.strip_suffix(".json") else {
                        continue;
                    };
                    let bytes = read_file(repo_dir.as_fd(), &name)?
                        .ok_or_else(|| corrupt_state("push record vanished"))?;
                    let value: Value = serde_json::from_slice(&bytes)
                        .map_err(|_| corrupt_state("push record is corrupt"))?;
                    let branch = value
                        .get("branch")
                        .and_then(Value::as_str)
                        .filter(|branch| valid_branch(branch))
                        .ok_or_else(|| corrupt_state("push record is corrupt"))?;
                    if branch_key(branch) != stem {
                        return Err(corrupt_state("push record does not match its file name"));
                    }
                    let record = PushRecord::from_json(&value, &owner, &repo, branch)
                        .ok_or_else(|| corrupt_state("push record is corrupt"))?;
                    records.push(record);
                }
            }
        }
        records.sort_by(|left, right| {
            (&left.owner, &left.repo, &left.branch).cmp(&(&right.owner, &right.repo, &right.branch))
        });
        Ok(records)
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

    pub fn remove_pr(&self, owner: &str, repo: &str, number: u64) -> io::Result<bool> {
        if !valid_name(owner) || !valid_name(repo) || number == 0 {
            return Ok(false);
        }
        let dir = match self.kind_dir("pr", owner, repo, false) {
            Ok(dir) => dir,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(err),
        };
        remove_file(dir.as_fd(), &format!("{number}.json"))
    }

    /// Every pull request the bridge opened or found, optionally filtered to
    /// one repository.
    ///
    /// Corruption is an error rather than an empty result: the CLI must not
    /// silently pretend a broken state tree has no provenance.
    pub fn list_pr(&self, remote: Option<(&str, &str)>) -> io::Result<Vec<PrRecord>> {
        let pr = match open_child_dir(self.root.as_fd(), "pr", false) {
            Ok(dir) => dir,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let mut records = Vec::new();
        for owner in list_names(pr.as_fd())? {
            if !valid_name(&owner) {
                return Err(corrupt_state("invalid pull-request owner directory"));
            }
            if let Some((wanted, _)) = remote {
                if owner != wanted {
                    continue;
                }
            }
            let owner_dir = open_child_dir(pr.as_fd(), &owner, false)?;
            for repo in list_names(owner_dir.as_fd())? {
                if !valid_name(&repo) {
                    return Err(corrupt_state("invalid pull-request repository directory"));
                }
                if let Some((_, wanted)) = remote {
                    if repo != wanted {
                        continue;
                    }
                }
                let repo_dir = open_child_dir(owner_dir.as_fd(), &repo, false)?;
                for name in list_names(repo_dir.as_fd())? {
                    let Some(stem) = name.strip_suffix(".json") else {
                        continue;
                    };
                    let number = stem
                        .parse::<u64>()
                        .ok()
                        .filter(|number| *number > 0)
                        .ok_or_else(|| corrupt_state("invalid pull-request record name"))?;
                    let bytes = read_file(repo_dir.as_fd(), &name)?
                        .ok_or_else(|| corrupt_state("pull-request record vanished"))?;
                    let value: Value = serde_json::from_slice(&bytes)
                        .map_err(|_| corrupt_state("pull-request record is corrupt"))?;
                    let record = PrRecord::from_json(&value, &owner, &repo, number)
                        .ok_or_else(|| corrupt_state("pull-request record is corrupt"))?;
                    records.push(record);
                }
            }
        }
        records.sort_by(|left, right| {
            (&left.owner, &left.repo, left.number).cmp(&(&right.owner, &right.repo, right.number))
        });
        Ok(records)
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

    pub fn remove_allow(&self, owner: &str, repo: &str, number: u64) -> io::Result<bool> {
        if !valid_name(owner) || !valid_name(repo) || number == 0 {
            return Ok(false);
        }
        let dir = match self.kind_dir("allow", owner, repo, false) {
            Ok(dir) => dir,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(err),
        };
        remove_file(dir.as_fd(), &format!("{number}.json"))
    }

    /// Every explicit grant, optionally filtered to one repository.
    ///
    /// Corruption is an error rather than an empty result: the CLI must not
    /// silently pretend a broken state tree has no grants.
    pub fn list_allow(&self, remote: Option<(&str, &str)>) -> io::Result<Vec<AllowRecord>> {
        let allow = match open_child_dir(self.root.as_fd(), "allow", false) {
            Ok(dir) => dir,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let mut records = Vec::new();
        for owner in list_names(allow.as_fd())? {
            if !valid_name(&owner) {
                return Err(corrupt_state("invalid grant owner directory"));
            }
            if let Some((wanted, _)) = remote {
                if owner != wanted {
                    continue;
                }
            }
            let owner_dir = open_child_dir(allow.as_fd(), &owner, false)?;
            for repo in list_names(owner_dir.as_fd())? {
                if !valid_name(&repo) {
                    return Err(corrupt_state("invalid grant repository directory"));
                }
                if let Some((_, wanted)) = remote {
                    if repo != wanted {
                        continue;
                    }
                }
                let repo_dir = open_child_dir(owner_dir.as_fd(), &repo, false)?;
                for name in list_names(repo_dir.as_fd())? {
                    let Some(stem) = name.strip_suffix(".json") else {
                        continue;
                    };
                    let number = stem
                        .parse::<u64>()
                        .ok()
                        .filter(|number| *number > 0)
                        .ok_or_else(|| corrupt_state("invalid grant record name"))?;
                    let bytes = read_file(repo_dir.as_fd(), &name)?
                        .ok_or_else(|| corrupt_state("grant record vanished"))?;
                    let value: Value = serde_json::from_slice(&bytes)
                        .map_err(|_| corrupt_state("grant record is corrupt"))?;
                    let record = AllowRecord::from_json(&value, &owner, &repo, number)
                        .ok_or_else(|| corrupt_state("grant record is corrupt"))?;
                    records.push(record);
                }
            }
        }
        records.sort_by(|left, right| {
            (&left.owner, &left.repo, left.number).cmp(&(&right.owner, &right.repo, right.number))
        });
        Ok(records)
    }

    fn kind_dir(&self, kind: &str, owner: &str, repo: &str, create: bool) -> io::Result<OwnedFd> {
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

fn secure_directory(fd: &OwnedFd) -> io::Result<()> {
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

fn open_child_dir(parent: BorrowedFd<'_>, name: &str, create: bool) -> io::Result<OwnedFd> {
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

fn list_names(dir: BorrowedFd<'_>) -> io::Result<Vec<String>> {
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

fn corrupt_state(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn read_json(dir: BorrowedFd<'_>, name: &str) -> Option<Value> {
    let bytes = read_file(dir, name).ok().flatten()?;
    serde_json::from_slice(&bytes).ok()
}

fn read_file(dir: BorrowedFd<'_>, name: &str) -> io::Result<Option<Vec<u8>>> {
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

fn write_file(dir: BorrowedFd<'_>, name: &str, bytes: &[u8]) -> io::Result<()> {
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

fn remove_file(dir: BorrowedFd<'_>, name: &str) -> io::Result<bool> {
    match unlinkat(dir, name, AtFlags::empty()) {
        Ok(()) => Ok(true),
        Err(Errno::NOENT) => Ok(false),
        Err(err) => Err(err.into()),
    }
}

fn branch_key(branch: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(branch.as_bytes());
    hex::encode(hasher.finalize())
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
}

fn valid_branch(branch: &str) -> bool {
    !branch.is_empty() && branch.len() <= 4096 && !branch.contains('\0')
}

fn valid_sha(sha: &str) -> bool {
    (sha.len() == 40 || sha.len() == 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn validate_push(record: &PushRecord) -> io::Result<()> {
    if !valid_name(&record.owner)
        || !valid_name(&record.repo)
        || !valid_branch(&record.branch)
        || !valid_sha(&record.sha)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid push record",
        ));
    }
    Ok(())
}

fn validate_pr(record: &PrRecord) -> io::Result<()> {
    if !valid_name(&record.owner)
        || !valid_name(&record.repo)
        || record.number == 0
        || !valid_branch(&record.head)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid pull-request record",
        ));
    }
    Ok(())
}

fn validate_allow(record: &AllowRecord) -> io::Result<()> {
    if !valid_name(&record.owner) || !valid_name(&record.repo) || record.number == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid pull-request grant",
        ));
    }
    Ok(())
}

impl PushRecord {
    fn to_json(&self) -> Value {
        json!({
            "owner": self.owner,
            "repo": self.repo,
            "branch": self.branch,
            "sha": self.sha,
        })
    }

    fn from_json(value: &Value, owner: &str, repo: &str, branch: &str) -> Option<Self> {
        let object = value.as_object()?;
        if object.get("owner")?.as_str()? != owner
            || object.get("repo")?.as_str()? != repo
            || object.get("branch")?.as_str()? != branch
        {
            return None;
        }
        let record = Self {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            branch: branch.to_owned(),
            sha: object.get("sha")?.as_str()?.to_owned(),
        };
        validate_push(&record).ok()?;
        Some(record)
    }
}

impl PrRecord {
    fn to_json(&self) -> Value {
        json!({
            "owner": self.owner,
            "repo": self.repo,
            "number": self.number,
            "head": self.head,
        })
    }

    fn from_json(value: &Value, owner: &str, repo: &str, number: u64) -> Option<Self> {
        let object = value.as_object()?;
        if object.get("owner")?.as_str()? != owner
            || object.get("repo")?.as_str()? != repo
            || object.get("number")?.as_u64()? != number
        {
            return None;
        }
        let record = Self {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            number,
            head: object.get("head")?.as_str()?.to_owned(),
        };
        validate_pr(&record).ok()?;
        Some(record)
    }
}

impl AllowRecord {
    fn to_json(&self) -> Value {
        json!({
            "owner": self.owner,
            "repo": self.repo,
            "number": self.number,
        })
    }

    fn from_json(value: &Value, owner: &str, repo: &str, number: u64) -> Option<Self> {
        let object = value.as_object()?;
        if object.get("owner")?.as_str()? != owner
            || object.get("repo")?.as_str()? != repo
            || object.get("number")?.as_u64()? != number
        {
            return None;
        }
        let record = Self {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            number,
        };
        validate_allow(&record).ok()?;
        Some(record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn state() -> (tempfile::TempDir, State) {
        let temp = tempfile::tempdir().unwrap();
        let state = State::open_or_create(&temp.path().join("state")).unwrap();
        (temp, state)
    }

    #[test]
    fn push_records_round_trip_per_branch() {
        let (_temp, state) = state();
        let record = PushRecord {
            owner: "owner".to_owned(),
            repo: "repo".to_owned(),
            branch: "feat/thing".to_owned(),
            sha: "a".repeat(40),
        };
        state.write_push(&record).unwrap();
        assert_eq!(state.read_push("owner", "repo", "feat/thing"), Some(record));
        assert_eq!(state.read_push("owner", "repo", "feat/other"), None);
        assert_eq!(state.read_push("owner", "other", "feat/thing"), None);
    }

    #[test]
    fn pr_and_allow_records_are_separate() {
        let (_temp, state) = state();
        let pr = PrRecord {
            owner: "owner".to_owned(),
            repo: "repo".to_owned(),
            number: 12,
            head: "feat/x".to_owned(),
        };
        state.write_pr(&pr).unwrap();
        assert_eq!(state.read_pr("owner", "repo", 12), Some(pr));
        assert!(!state.is_allowed("owner", "repo", 12));

        let allow = AllowRecord {
            owner: "owner".to_owned(),
            repo: "repo".to_owned(),
            number: 12,
        };
        state.write_allow(&allow).unwrap();
        assert!(state.is_allowed("owner", "repo", 12));
        assert_eq!(
            state.list_allow(Some(("owner", "repo"))).unwrap(),
            vec![allow.clone()]
        );
        assert!(state.remove_allow("owner", "repo", 12).unwrap());
        assert!(!state.is_allowed("owner", "repo", 12));
        assert!(!state.remove_allow("owner", "repo", 12).unwrap());
    }

    #[test]
    fn list_allow_is_sorted_and_can_filter_by_repository() {
        let (_temp, state) = state();
        for (owner, repo, number) in [
            ("b", "repo", 2),
            ("a", "repo", 3),
            ("a", "repo", 1),
            ("a", "other", 9),
        ] {
            state
                .write_allow(&AllowRecord {
                    owner: owner.to_owned(),
                    repo: repo.to_owned(),
                    number,
                })
                .unwrap();
        }
        let all = state.list_allow(None).unwrap();
        let keys: Vec<_> = all
            .iter()
            .map(|record| (record.owner.as_str(), record.repo.as_str(), record.number))
            .collect();
        assert_eq!(
            keys,
            [
                ("a", "other", 9),
                ("a", "repo", 1),
                ("a", "repo", 3),
                ("b", "repo", 2)
            ]
        );
        let filtered = state.list_allow(Some(("a", "repo"))).unwrap();
        assert_eq!(filtered.len(), 2);
    }

    #[test]
    fn record_keys_cannot_escape_the_state_directory() {
        let (_temp, state) = state();
        assert!(state.read_push("..", "repo", "feat/x").is_none());
        assert!(state.read_push("owner", "../repo", "feat/x").is_none());
        assert!(state.read_pr("owner", "repo", 0).is_none());
        assert!(!state.is_allowed("owner", "repo", 0));
        assert!(state
            .write_allow(&AllowRecord {
                owner: "-owner".to_owned(),
                repo: "repo".to_owned(),
                number: 1,
            })
            .is_err());
    }

    #[test]
    fn state_directories_and_files_are_private() {
        let (_temp, state) = state();
        let record = PrRecord {
            owner: "owner".to_owned(),
            repo: "repo".to_owned(),
            number: 1,
            head: "feat/x".to_owned(),
        };
        state.write_pr(&record).unwrap();
        let root_metadata = fs::metadata(state.path()).unwrap();
        assert_eq!(root_metadata.mode() & 0o777, 0o700);
        let pr_dir = state.path().join("pr/owner/repo");
        assert_eq!(fs::metadata(&pr_dir).unwrap().mode() & 0o777, 0o700);
        let file = pr_dir.join("1.json");
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o600);
    }

    #[test]
    fn existing_state_permissions_are_tightened() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("state");
        let repo = root.join("pr/owner/repo");
        fs::create_dir_all(&repo).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&repo, fs::Permissions::from_mode(0o755)).unwrap();
        let state = State::open(&root).unwrap();
        let record = PrRecord {
            owner: "owner".to_owned(),
            repo: "repo".to_owned(),
            number: 1,
            head: "feat/x".to_owned(),
        };
        state.write_pr(&record).unwrap();
        assert_eq!(fs::metadata(&root).unwrap().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&repo).unwrap().mode() & 0o777, 0o700);
    }

    #[test]
    fn open_rejects_a_missing_or_symlinked_state_directory() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(
            State::open(&temp.path().join("missing"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        let target = temp.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(State::open(&link).is_err());
    }

    #[test]
    fn read_and_list_refuse_corrupt_or_symlinked_records() {
        let (_temp, state) = state();
        let record = AllowRecord {
            owner: "owner".to_owned(),
            repo: "repo".to_owned(),
            number: 7,
        };
        state.write_allow(&record).unwrap();
        let file = state.path().join("allow/owner/repo/7.json");

        fs::write(&file, b"{not json").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(state.list_allow(None).is_err());

        fs::write(
            &file,
            serde_json::to_vec(&json!({
                "owner": "other",
                "repo": "repo",
                "number": 7,
            }))
            .unwrap(),
        )
        .unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(state.list_allow(None).is_err());

        fs::remove_file(&file).unwrap();
        let target = state.path().join("elsewhere.json");
        fs::write(
            &target,
            serde_json::to_vec(&json!({
                "owner": "owner",
                "repo": "repo",
                "number": 7,
            }))
            .unwrap(),
        )
        .unwrap();
        std::os::unix::fs::symlink(&target, &file).unwrap();
        assert!(state.list_allow(None).is_err());
        assert!(!state.is_allowed("owner", "repo", 7));
    }

    fn write_push(state: &State, owner: &str, repo: &str, branch: &str, sha: &str) {
        state
            .write_push(&PushRecord {
                owner: owner.to_owned(),
                repo: repo.to_owned(),
                branch: branch.to_owned(),
                sha: sha.to_owned(),
            })
            .unwrap();
    }

    fn write_pr(state: &State, owner: &str, repo: &str, number: u64, head: &str) {
        state
            .write_pr(&PrRecord {
                owner: owner.to_owned(),
                repo: repo.to_owned(),
                number,
                head: head.to_owned(),
            })
            .unwrap();
    }

    #[test]
    fn list_pr_is_sorted_and_can_filter_by_repository() {
        let (_temp, state) = state();
        for (owner, repo, number) in [
            ("b", "repo", 2),
            ("a", "repo", 3),
            ("a", "repo", 1),
            ("a", "other", 9),
        ] {
            write_pr(&state, owner, repo, number, "feat/x");
        }
        let all = state.list_pr(None).unwrap();
        let keys: Vec<_> = all
            .iter()
            .map(|record| (record.owner.as_str(), record.repo.as_str(), record.number))
            .collect();
        assert_eq!(
            keys,
            [
                ("a", "other", 9),
                ("a", "repo", 1),
                ("a", "repo", 3),
                ("b", "repo", 2)
            ]
        );
        let filtered = state.list_pr(Some(("a", "repo"))).unwrap();
        assert_eq!(filtered.len(), 2);
        assert!(state.list_pr(Some(("missing", "repo"))).unwrap().is_empty());
    }

    #[test]
    fn list_push_is_sorted_and_can_filter_by_repository() {
        let (_temp, state) = state();
        let sha = "a".repeat(40);
        for (owner, repo, branch) in [
            ("b", "repo", "feat/z"),
            ("a", "repo", "feat/b"),
            ("a", "repo", "feat/a"),
            ("a", "other", "feat/c"),
        ] {
            write_push(&state, owner, repo, branch, &sha);
        }
        let all = state.list_push(None).unwrap();
        let keys: Vec<_> = all
            .iter()
            .map(|record| {
                (
                    record.owner.as_str(),
                    record.repo.as_str(),
                    record.branch.as_str(),
                )
            })
            .collect();
        assert_eq!(
            keys,
            [
                ("a", "other", "feat/c"),
                ("a", "repo", "feat/a"),
                ("a", "repo", "feat/b"),
                ("b", "repo", "feat/z")
            ]
        );
        let filtered = state.list_push(Some(("a", "repo"))).unwrap();
        assert_eq!(filtered.len(), 2);
        assert!(state
            .list_push(Some(("missing", "repo")))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn pr_push_and_allow_listings_are_separate() {
        let (_temp, state) = state();
        write_pr(&state, "owner", "repo", 4, "feat/pr");
        write_push(&state, "owner", "repo", "feat/push", &"b".repeat(40));
        state
            .write_allow(&AllowRecord {
                owner: "owner".to_owned(),
                repo: "repo".to_owned(),
                number: 4,
            })
            .unwrap();

        assert_eq!(state.list_pr(None).unwrap().len(), 1);
        assert_eq!(state.list_push(None).unwrap().len(), 1);
        assert_eq!(state.list_allow(None).unwrap().len(), 1);
        assert!(state.remove_pr("owner", "repo", 4).unwrap());
        assert_eq!(state.list_pr(None).unwrap().len(), 0);
        assert_eq!(state.list_push(None).unwrap().len(), 1);
        assert_eq!(state.list_allow(None).unwrap().len(), 1);
        assert!(state.remove_push("owner", "repo", "feat/push").unwrap());
        assert_eq!(state.list_push(None).unwrap().len(), 0);
        assert_eq!(state.list_allow(None).unwrap().len(), 1);
    }

    #[test]
    fn remove_pr_and_push_report_absence() {
        let (_temp, state) = state();
        assert!(!state.remove_pr("owner", "repo", 1).unwrap());
        assert!(!state.remove_push("owner", "repo", "feat/x").unwrap());

        write_pr(&state, "owner", "repo", 1, "feat/x");
        write_push(&state, "owner", "repo", "feat/x", &"c".repeat(40));
        assert!(state.remove_pr("owner", "repo", 1).unwrap());
        assert!(!state.remove_pr("owner", "repo", 1).unwrap());
        assert!(state.remove_push("owner", "repo", "feat/x").unwrap());
        assert!(!state.remove_push("owner", "repo", "feat/x").unwrap());
        assert!(state.read_pr("owner", "repo", 1).is_none());
        assert!(state.read_push("owner", "repo", "feat/x").is_none());

        assert!(!state.remove_pr("..", "repo", 1).unwrap());
        assert!(!state.remove_pr("owner", "repo", 0).unwrap());
        assert!(!state.remove_push("owner", "../repo", "feat/x").unwrap());
    }

    #[test]
    fn listings_skip_non_json_temp_and_lock_files() {
        let (_temp, state) = state();
        write_pr(&state, "owner", "repo", 1, "feat/x");
        write_push(&state, "owner", "repo", "feat/x", &"d".repeat(40));
        let _lock = state.lock_push("owner", "repo", "feat/x").unwrap();

        let pr_dir = state.path().join("pr/owner/repo");
        fs::write(pr_dir.join(".1.json.tmp-1-0"), b"{not json").unwrap();
        fs::set_permissions(
            pr_dir.join(".1.json.tmp-1-0"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let push_dir = state.path().join("push/owner/repo");
        fs::write(push_dir.join("notes.txt"), b"{not json").unwrap();
        fs::set_permissions(
            push_dir.join("notes.txt"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();

        assert_eq!(state.list_pr(None).unwrap().len(), 1);
        assert_eq!(state.list_push(None).unwrap().len(), 1);
    }

    #[test]
    fn listings_reject_corrupt_records() {
        let (_temp, state) = state();
        write_pr(&state, "owner", "repo", 7, "feat/x");
        let pr_file = state.path().join("pr/owner/repo/7.json");

        fs::write(&pr_file, b"{not json").unwrap();
        fs::set_permissions(&pr_file, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(state.list_pr(None).is_err());

        fs::write(
            &pr_file,
            serde_json::to_vec(&json!({
                "owner": "other",
                "repo": "repo",
                "number": 7,
                "head": "feat/x",
            }))
            .unwrap(),
        )
        .unwrap();
        fs::set_permissions(&pr_file, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(state.list_pr(None).is_err());

        write_push(&state, "owner", "repo", "feat/x", &"e".repeat(40));
        let push_dir = state.path().join("push/owner/repo");
        let push_file = push_dir.join(format!("{}.json", branch_key("feat/x")));

        fs::write(&push_file, b"{not json").unwrap();
        fs::set_permissions(&push_file, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(state.list_push(None).is_err());

        write_push(&state, "owner", "repo", "feat/x", &"e".repeat(40));
        let wrong_key = push_dir.join(format!("{}.json", branch_key("feat/other")));
        fs::write(
            &wrong_key,
            serde_json::to_vec(&json!({
                "owner": "owner",
                "repo": "repo",
                "branch": "feat/x",
                "sha": "e".repeat(40),
            }))
            .unwrap(),
        )
        .unwrap();
        fs::set_permissions(&wrong_key, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(state.list_push(None).is_err());
    }
}
