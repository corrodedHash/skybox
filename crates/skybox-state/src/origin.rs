//! Recorded `remote.origin.url` snapshots from the host-only session state.
//!
//! `skybox` writes `origins/<export-name>` at launch. The bridge and the CLI
//! re-read that snapshot instead of trusting the agent-writable `.git/config`.

use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use rustix::fd::{AsFd, BorrowedFd};
use rustix::fs::{fstat, openat, Mode, OFlags};
use rustix::io::Errno;
use serde_json::Value;

/// Why a recorded origin snapshot cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OriginError {
    InvalidName,
    Missing,
    NotRegular,
    Corrupt,
    SourceChanged,
    EmptyRemote,
}

impl fmt::Display for OriginError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidName => "invalid export name",
            Self::Missing => "no recorded origin for this export",
            Self::NotRegular => "recorded origin is not a regular file",
            Self::Corrupt => "recorded origin is corrupt",
            Self::SourceChanged => "the export changed since the remote was recorded",
            Self::EmptyRemote => "the session project has no origin remote",
        })
    }
}

impl std::error::Error for OriginError {}

/// Read and validate `<origins>/<key>` relative to an already-open origins
/// directory. Refuses symlinks and non-regular files, requires the recorded
/// source to match `source_root`, and returns the recorded remote URL.
pub fn read_recorded_origin(
    origins: BorrowedFd<'_>,
    key: &str,
    source_root: &Path,
) -> Result<String, OriginError> {
    if key.is_empty() || key.contains('/') || key.contains('\0') || key == "." || key == ".." {
        return Err(OriginError::InvalidName);
    }

    let fd = openat(
        origins,
        key,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map_err(|err| match err {
        Errno::NOENT => OriginError::Missing,
        Errno::LOOP => OriginError::NotRegular,
        _ => OriginError::Corrupt,
    })?;
    let metadata = fstat(&fd).map_err(|_| OriginError::Corrupt)?;
    if metadata.st_mode & 0o170000 != 0o100000 {
        return Err(OriginError::NotRegular);
    }
    let mut file = File::from(fd);
    let mut contents = Vec::new();
    file.read_to_end(&mut contents)
        .map_err(|_| OriginError::Corrupt)?;
    let value: Value = serde_json::from_slice(&contents).map_err(|_| OriginError::Corrupt)?;
    let Some(record) = value.as_object() else {
        return Err(OriginError::Corrupt);
    };
    let Some(recorded_source) = record.get("source").and_then(Value::as_str) else {
        return Err(OriginError::Corrupt);
    };
    let Some(remote) = record.get("remote").and_then(Value::as_str) else {
        return Err(OriginError::Corrupt);
    };
    if !same_path(Path::new(recorded_source), source_root) {
        return Err(OriginError::SourceChanged);
    }
    if remote.is_empty() {
        return Err(OriginError::EmptyRemote);
    }
    Ok(remote.to_owned())
}

/// Open an origins directory by path and read one recorded origin snapshot.
pub fn read_origin_snapshot(
    origins_dir: &Path,
    key: &str,
    source_root: &Path,
) -> Result<String, OriginError> {
    let fd = rustix::fs::open(
        origins_dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|err| match err {
        Errno::NOENT => OriginError::Missing,
        _ => OriginError::Corrupt,
    })?;
    read_recorded_origin(fd.as_fd(), key, source_root)
}

fn same_path(left: &Path, right: &Path) -> bool {
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => lexical_normalize(left) == lexical_normalize(right),
    }
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_valid_origin_and_rejects_invalid_names() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("project");
        std::fs::create_dir(&source).unwrap();
        let origins = temp.path().join("origins");
        std::fs::create_dir(&origins).unwrap();
        std::fs::write(
            origins.join("project"),
            serde_json::to_vec(&serde_json::json!({
                "source": source.to_string_lossy(),
                "remote": "git@github.com:owner/repo.git",
            }))
            .unwrap(),
        )
        .unwrap();
        let fd = rustix::fs::open(
            &origins,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap();
        assert_eq!(
            read_recorded_origin(fd.as_fd(), "project", &source).unwrap(),
            "git@github.com:owner/repo.git"
        );
        for key in ["", ".", "..", "a/b"] {
            assert_eq!(
                read_recorded_origin(fd.as_fd(), key, &source).unwrap_err(),
                OriginError::InvalidName
            );
        }
    }

    #[test]
    fn distinguishes_missing_corrupt_symlink_and_changed_source() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("project");
        let other = temp.path().join("other");
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&other).unwrap();
        let origins = temp.path().join("origins");
        std::fs::create_dir(&origins).unwrap();
        let fd = rustix::fs::open(
            &origins,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap();

        assert_eq!(
            read_recorded_origin(fd.as_fd(), "project", &source).unwrap_err(),
            OriginError::Missing
        );
        std::fs::write(origins.join("project"), b"{not json").unwrap();
        assert_eq!(
            read_recorded_origin(fd.as_fd(), "project", &source).unwrap_err(),
            OriginError::Corrupt
        );
        std::fs::write(
            origins.join("project"),
            serde_json::to_vec(&serde_json::json!({
                "source": other.to_string_lossy(),
                "remote": "git@github.com:owner/repo.git",
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            read_recorded_origin(fd.as_fd(), "project", &source).unwrap_err(),
            OriginError::SourceChanged
        );
        let target = temp.path().join("target");
        std::fs::write(
            &target,
            serde_json::to_vec(&serde_json::json!({
                "source": source.to_string_lossy(),
                "remote": "git@github.com:owner/repo.git",
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::remove_file(origins.join("project")).unwrap();
        std::os::unix::fs::symlink(&target, origins.join("project")).unwrap();
        assert_eq!(
            read_recorded_origin(fd.as_fd(), "project", &source).unwrap_err(),
            OriginError::NotRegular
        );
    }
}
