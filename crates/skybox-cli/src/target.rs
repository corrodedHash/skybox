//! Resolve a project/session target to its recorded GitHub repository.

use std::ffi::OsStr;
use std::fmt;
use std::path::Path;

use skybox_state::OriginError;

use crate::paths::{normalize_or_canonical, Paths};
use crate::session::{self, ExportRecord, FindSessionError, SessionRecord};

#[derive(Debug)]
pub(crate) struct RemoteTarget {
    pub(crate) owner: String,
    pub(crate) repo: String,
    pub(crate) export_name: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TargetError {
    /// No session exists for the current directory or named project.
    NoSession(String),
    /// Any other resolution failure (ambiguous project, missing origin, ...).
    Other(String),
}

impl TargetError {
    pub(crate) fn message(&self) -> &str {
        match self {
            Self::NoSession(message) | Self::Other(message) => message,
        }
    }
}

impl fmt::Display for TargetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl From<FindSessionError> for TargetError {
    fn from(error: FindSessionError) -> Self {
        match error {
            FindSessionError::NoSession(message) => Self::NoSession(message),
            FindSessionError::Other(message) => Self::Other(message),
        }
    }
}

pub(crate) fn resolve_target(
    paths: &Paths,
    project: Option<&OsStr>,
) -> Result<RemoteTarget, TargetError> {
    let records = session::list_records(paths).map_err(TargetError::Other)?;
    let cwd = std::env::current_dir().map_err(|error| {
        TargetError::Other(format!("could not read the current directory: {error}"))
    })?;
    let record = session::find_session(&records, project, &cwd).map_err(TargetError::from)?;
    let export = select_export(&record, project, &cwd).map_err(TargetError::Other)?;
    let origins = paths.session_state_dir(&record.session_id).join("origins");
    let recorded = skybox_state::read_origin_snapshot(&origins, &export.name, &export.path)
        .map_err(|error| TargetError::Other(origin_message(&export.name, error)))?;
    let remote = skybox_policy::parse_github_remote(&recorded)
        .map_err(|error| TargetError::Other(error.to_string()))?;
    Ok(RemoteTarget {
        owner: remote.owner,
        repo: remote.repo,
        export_name: export.name.clone(),
    })
}

fn origin_message(export: &str, error: OriginError) -> String {
    match error {
        OriginError::InvalidName => {
            format!("recorded origin for `{export}` has an invalid export name; re-run `skybox`")
        }
        OriginError::Missing => {
            format!("no recorded remote for `{export}` — run `skybox` in the project first")
        }
        OriginError::NotRegular => {
            format!("recorded origin for `{export}` is not a regular file; re-run `skybox`")
        }
        OriginError::Corrupt => {
            format!("recorded origin for `{export}` is corrupt; re-run `skybox`")
        }
        OriginError::SourceChanged => {
            "the export changed since the remote was recorded; re-run `skybox` in the project"
                .to_owned()
        }
        OriginError::EmptyRemote => "the session project has no origin remote".to_owned(),
    }
}

fn select_export<'a>(
    record: &'a SessionRecord,
    project: Option<&OsStr>,
    cwd: &Path,
) -> Result<&'a ExportRecord, String> {
    if let Some(text) = project.and_then(|value| value.to_str()) {
        if let Some(export) = record.exports.iter().find(|export| export.name == text) {
            return Ok(export);
        }
        if text == record.session_id {
            if let [export] = record.exports.as_slice() {
                return Ok(export);
            }
        }
    }
    let candidate = match project {
        Some(project) => {
            let raw = Path::new(project);
            let joined = if raw.is_absolute() {
                raw.to_path_buf()
            } else {
                cwd.join(raw)
            };
            normalize_or_canonical(&joined)
        }
        None => normalize_or_canonical(cwd),
    };
    let mut best: Option<(usize, &ExportRecord)> = None;
    for export in &record.exports {
        for root in [&export.path, &export.source] {
            let root = normalize_or_canonical(root);
            if candidate == root || skybox_policy::path_is_under(&candidate, &root) {
                let length = root.as_os_str().len();
                if best.is_none_or(|(best_length, _)| length > best_length) {
                    best = Some((length, export));
                }
            }
        }
    }
    if let Some((_, export)) = best {
        return Ok(export);
    }
    if let [export] = record.exports.as_slice() {
        return Ok(export);
    }
    Err(format!(
        "could not match {} to a session export; pass the project path",
        candidate.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{paths, project, write_session};
    use std::fs;

    #[test]
    fn resolves_the_recorded_remote_from_the_session_origin_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let project = project(&temp, "work/app");
        let id = "app-0123456789ab";
        write_session(&paths, &project, id, "app", "git@github.com:owner/repo.git");

        let target = resolve_target(&paths, Some(OsStr::new("app"))).unwrap();
        assert_eq!(target.owner, "owner");
        assert_eq!(target.repo, "repo");
        assert_eq!(target.export_name, "app");
        let target = resolve_target(&paths, Some(project.as_os_str())).unwrap();
        assert_eq!(target.owner, "owner");
    }

    #[test]
    fn rejects_a_symlinked_missing_or_changed_origin_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let project = project(&temp, "work/app");
        let id = "app-0123456789ab";
        write_session(&paths, &project, id, "app", "git@github.com:owner/repo.git");

        let origins = paths.session_state_dir(id).join("origins");
        let origin = origins.join("app");
        fs::remove_file(&origin).unwrap();
        assert!(resolve_target(&paths, Some(OsStr::new("app")))
            .unwrap_err()
            .to_string()
            .contains("no recorded remote"));

        let target = temp.path().join("elsewhere");
        fs::write(&target, "{}").unwrap();
        std::os::unix::fs::symlink(&target, &origin).unwrap();
        assert!(resolve_target(&paths, Some(OsStr::new("app")))
            .unwrap_err()
            .to_string()
            .contains("not a regular file"));

        fs::remove_file(&origin).unwrap();
        let other = temp.path().join("work/other");
        fs::create_dir_all(&other).unwrap();
        let other = fs::canonicalize(other).unwrap();
        fs::write(
            &origin,
            serde_json::to_vec(&serde_json::json!({
                "source": other.to_string_lossy(),
                "remote": "git@github.com:owner/repo.git",
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(resolve_target(&paths, Some(OsStr::new("app")))
            .unwrap_err()
            .to_string()
            .contains("export changed"));
    }

    #[test]
    fn reports_a_typed_no_session_error_when_nothing_matches() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let project = project(&temp, "work/app");
        let error = resolve_target(&paths, Some(project.as_os_str())).unwrap_err();
        assert!(matches!(error, TargetError::NoSession(_)), "{error}");
    }
}
