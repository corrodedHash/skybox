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
//! and the bridge opens them with `O_NOFOLLOW`.
//!
//! This crate is human-side only: `skybox-mcp` does not depend on it.

#![forbid(unsafe_code)]

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fd::{AsFd, BorrowedFd, OwnedFd};
use rustix::fs::{
    flock, mkdirat, openat, renameat, unlinkat, AtFlags, FlockOperation, Mode, OFlags,
};
use rustix::io::Errno;
use rustix::process::geteuid;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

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
    /// The PR the bridge found or created, once there is one.
    pub number: Option<u64>,
    pub base: Option<String>,
    pub url: Option<String>,
}

/// A pull request the bridge opened or found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrRecord {
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub head: String,
    pub base: String,
    pub url: String,
}

/// A pull request the human explicitly granted to update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllowRecord {
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

/// An open handle to the state directory.
pub struct State {
    root: OwnedFd,
    path: PathBuf,
}

impl State {
    /// Create the directory if needed, then require that it is ours, is a real
    /// directory, and is not group- or world-accessible.
    pub fn open_or_create(path: &Path) -> io::Result<Self> {
        fs::create_dir_all(path)?;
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
        if metadata.mode() & 0o077 != 0 {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
        let root = rustix::fs::open(
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io::Error::from)?;
        Ok(Self {
            root,
            path: path.to_path_buf(),
        })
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
    pub fn list_allow(&self, remote: Option<(&str, &str)>) -> io::Result<Vec<AllowRecord>> {
        let mut records = Vec::new();
        let allow = self.path.join("allow");
        let owners = match fs::read_dir(&allow) {
            Ok(owners) => owners,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(records),
            Err(err) => return Err(err),
        };
        for owner_entry in owners {
            let owner_entry = owner_entry?;
            if !owner_entry.file_type()?.is_dir() {
                continue;
            }
            let owner = owner_entry.file_name().to_string_lossy().into_owned();
            if !valid_name(&owner) {
                continue;
            }
            if let Some((wanted, _)) = remote {
                if owner != wanted {
                    continue;
                }
            }
            for repo_entry in fs::read_dir(owner_entry.path())? {
                let repo_entry = repo_entry?;
                if !repo_entry.file_type()?.is_dir() {
                    continue;
                }
                let repo = repo_entry.file_name().to_string_lossy().into_owned();
                if !valid_name(&repo) {
                    continue;
                }
                if let Some((_, wanted)) = remote {
                    if repo != wanted {
                        continue;
                    }
                }
                for entry in fs::read_dir(repo_entry.path())? {
                    let entry = entry?;
                    if !entry.file_type()?.is_file() {
                        continue;
                    }
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let Some(number) = name.strip_suffix(".json").and_then(|n| n.parse().ok())
                    else {
                        continue;
                    };
                    let Ok(bytes) = fs::read(entry.path()) else {
                        continue;
                    };
                    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
                        continue;
                    };
                    if let Some(record) = AllowRecord::from_json(&value, &owner, &repo, number) {
                        records.push(record);
                    }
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

fn open_child_dir(parent: BorrowedFd<'_>, name: &str, create: bool) -> io::Result<OwnedFd> {
    if create {
        match mkdirat(parent, name, Mode::from_bits_truncate(0o700)) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(err) => return Err(err.into()),
        }
    }
    openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(io::Error::from)
}

fn read_json(dir: BorrowedFd<'_>, name: &str) -> Option<Value> {
    let bytes = read_file(dir, name).ok().flatten()?;
    serde_json::from_slice(&bytes).ok()
}

fn read_file(dir: BorrowedFd<'_>, name: &str) -> io::Result<Option<Vec<u8>>> {
    match openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => {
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
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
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

fn valid_url(url: &str) -> bool {
    !url.is_empty() && url.len() <= 2048 && !url.contains('\0')
}

fn validate_push(record: &PushRecord) -> io::Result<()> {
    if !valid_name(&record.owner)
        || !valid_name(&record.repo)
        || !valid_branch(&record.branch)
        || !valid_sha(&record.sha)
        || record
            .base
            .as_deref()
            .is_some_and(|base| !valid_branch(base))
        || record.url.as_deref().is_some_and(|url| !valid_url(url))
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
        || !valid_branch(&record.base)
        || !valid_url(&record.url)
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
            "number": self.number,
            "base": self.base,
            "url": self.url,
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
        let sha = object.get("sha")?.as_str()?.to_owned();
        if !valid_sha(&sha) {
            return None;
        }
        Some(Self {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            branch: branch.to_owned(),
            sha,
            number: object.get("number").and_then(Value::as_u64),
            base: object
                .get("base")
                .and_then(Value::as_str)
                .map(str::to_owned),
            url: object.get("url").and_then(Value::as_str).map(str::to_owned),
        })
    }
}

impl PrRecord {
    fn to_json(&self) -> Value {
        json!({
            "owner": self.owner,
            "repo": self.repo,
            "number": self.number,
            "head": self.head,
            "base": self.base,
            "url": self.url,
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
        Some(Self {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            number,
            head: object.get("head")?.as_str()?.to_owned(),
            base: object.get("base")?.as_str()?.to_owned(),
            url: object.get("url")?.as_str()?.to_owned(),
        })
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
        Some(Self {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            number,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            number: Some(7),
            base: Some("main".to_owned()),
            url: Some("https://github.com/owner/repo/pull/7".to_owned()),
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
            base: "main".to_owned(),
            url: "https://github.com/owner/repo/pull/12".to_owned(),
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
    fn state_directory_is_private() {
        let (_temp, state) = state();
        let metadata = fs::metadata(state.path()).unwrap();
        assert_eq!(metadata.mode() & 0o777, 0o700);
    }
}
