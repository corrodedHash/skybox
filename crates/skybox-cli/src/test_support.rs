//! Shared fixtures for CLI unit tests.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::paths::Paths;
use crate::session::{write_record, ExportRecord, SessionRecord};

pub(crate) fn paths(temp: &tempfile::TempDir) -> Paths {
    Paths {
        home: temp.path().join("home"),
        data_home: temp.path().join("data"),
        state_home: temp.path().join("state"),
        config_home: temp.path().join("config"),
        runtime_home: temp.path().join("run"),
    }
}

pub(crate) fn project(temp: &tempfile::TempDir, name: &str) -> PathBuf {
    let path = temp.path().join(name);
    fs::create_dir_all(&path).unwrap();
    fs::canonicalize(path).unwrap()
}

pub(crate) fn write_session(
    paths: &Paths,
    project: &Path,
    id: &str,
    export_name: &str,
    remote: &str,
) {
    let mut record = SessionRecord::new(id, project, None);
    record.exports = vec![ExportRecord {
        name: export_name.to_owned(),
        path: project.to_path_buf(),
        source: project.to_path_buf(),
    }];
    let state_dir = paths.session_state_dir(id);
    write_record(&state_dir, &record).unwrap();
    let origins = state_dir.join("origins");
    fs::create_dir_all(&origins).unwrap();
    fs::set_permissions(&origins, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        origins.join(export_name),
        serde_json::to_vec(&serde_json::json!({
            "source": project.to_string_lossy(),
            "remote": remote,
        }))
        .unwrap(),
    )
    .unwrap();
}
