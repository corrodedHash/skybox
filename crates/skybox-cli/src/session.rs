//! Host-only session records and target resolution.
//!
//! Records live under `$XDG_STATE_HOME/skybox/sessions/<session-id>/record.json`
//! and are never bind-mounted into a container. The capability bridge reads the
//! record on every call, so removing it revokes the allowlist immediately.

use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use skybox_types::session::{
    parse_containerfile_suggestion, ContainerfileSuggestion, MAX_SUGGESTION_BYTES, RECORD_VERSION,
    SUGGESTION_DIR_NAME, SUGGESTION_FILE_NAME,
};

use crate::paths::{
    container_name, export_name, normalize_or_canonical, validate_session_id, Paths,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportRecord {
    pub name: String,
    pub path: PathBuf,
    pub source: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BridgeState {
    pub socket: PathBuf,
    pub pid_file: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRecord {
    pub version: u64,
    pub session_id: String,
    pub projects: Vec<PathBuf>,
    pub exports: Vec<ExportRecord>,
    pub image_override: Option<String>,
    pub container_name: String,
    pub bridge: Option<BridgeState>,
}

impl SessionRecord {
    pub fn new(session_id: &str, project: &Path, image_override: Option<String>) -> Self {
        let name = export_name(project);
        Self {
            version: RECORD_VERSION,
            session_id: session_id.to_owned(),
            projects: vec![project.to_path_buf()],
            exports: vec![ExportRecord {
                name,
                path: project.to_path_buf(),
                source: project.to_path_buf(),
            }],
            image_override,
            container_name: container_name(session_id),
            bridge: None,
        }
    }
}

pub fn record_path(state_dir: &Path) -> PathBuf {
    state_dir.join("record.json")
}

pub fn validate_export_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 255 && name != "." && name != ".." && !name.contains('/')
}

/// Create a user-private directory (0700), rejecting symlinks and foreign
/// ownership on the leaf.
pub fn ensure_private_dir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path)
        .map_err(|error| format!("could not create {}: {error}", path.display()))?;
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("could not stat {}: {error}", path.display()))?;
    if metadata.file_type().is_symlink() {
        return Err(format!("{} must not be a symlink", path.display()));
    }
    if !metadata.is_dir() {
        return Err(format!("{} is not a directory", path.display()));
    }
    if metadata.uid() != rustix::process::geteuid().as_raw() {
        return Err(format!(
            "{} is not owned by the invoking user",
            path.display()
        ));
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("could not set permissions on {}: {error}", path.display()))
}

/// Create a file private to the user (0600) if missing, rejecting symlinks.
pub fn ensure_private_file(path: &Path, initial: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(format!("{} must not be a symlink", path.display()));
            }
            if !metadata.is_file() {
                return Err(format!("{} is not a regular file", path.display()));
            }
            if metadata.uid() != rustix::process::geteuid().as_raw() {
                return Err(format!(
                    "{} is not owned by the invoking user",
                    path.display()
                ));
            }
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))
                .map_err(|error| format!("could not chmod {}: {error}", path.display()))?;
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
                .map_err(|error| format!("could not create {}: {error}", path.display()))?;
            file.write_all(initial.as_bytes())
                .map_err(|error| format!("could not write {}: {error}", path.display()))?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))
                .map_err(|error| format!("could not chmod {}: {error}", path.display()))?;
            Ok(())
        }
        Err(error) => Err(format!("could not stat {}: {error}", path.display())),
    }
}

fn path_to_string(path: &Path, label: &str) -> Result<String, String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("{label} {} is not valid UTF-8", path.display()))
}

fn string_field(object: &serde_json::Map<String, Value>, name: &str) -> Result<String, String> {
    object
        .get(name)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("missing string field `{name}`"))
}

fn record_to_json(record: &SessionRecord) -> Result<String, String> {
    let projects: Vec<String> = record
        .projects
        .iter()
        .map(|path| path_to_string(path, "project path"))
        .collect::<Result<_, _>>()?;
    let exports: Vec<Value> = record
        .exports
        .iter()
        .map(|export| -> Result<Value, String> {
            Ok(json!({
                "name": export.name,
                "path": path_to_string(&export.path, "export path")?,
                "source": path_to_string(&export.source, "export source")?,
            }))
        })
        .collect::<Result<_, _>>()?;
    let bridge = match &record.bridge {
        Some(bridge) => json!({
            "socket": path_to_string(&bridge.socket, "bridge socket")?,
            "pid_file": path_to_string(&bridge.pid_file, "bridge pid file")?,
        }),
        None => Value::Null,
    };
    let value = json!({
        "version": record.version,
        "session_id": record.session_id,
        "projects": projects,
        "exports": exports,
        "image_override": record.image_override,
        "container_name": record.container_name,
        "bridge": bridge,
    });
    let mut text = value.to_string();
    text.push('\n');
    Ok(text)
}

fn parse_record(text: &str) -> Result<SessionRecord, String> {
    let value: Value =
        serde_json::from_str(text).map_err(|error| format!("invalid JSON: {error}"))?;
    let Some(object) = value.as_object() else {
        return Err("expected a JSON object".to_owned());
    };
    let version = object
        .get("version")
        .and_then(Value::as_u64)
        .ok_or_else(|| "missing numeric field `version`".to_owned())?;
    if version != RECORD_VERSION {
        return Err(format!("unsupported record version {version}"));
    }
    let session_id = string_field(object, "session_id")?;
    if !validate_session_id(&session_id) {
        return Err("invalid `session_id`".to_owned());
    }
    let container_name = string_field(object, "container_name")?;
    if container_name.is_empty() {
        return Err("empty `container_name`".to_owned());
    }
    let image_override = match object.get("image_override") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) if !name.is_empty() => Some(name.clone()),
        Some(Value::String(_)) => return Err("empty `image_override`".to_owned()),
        Some(_) => return Err("`image_override` must be a string or null".to_owned()),
    };

    let Some(projects_value) = object.get("projects").and_then(Value::as_array) else {
        return Err("missing array field `projects`".to_owned());
    };
    if projects_value.is_empty() {
        return Err("`projects` must not be empty".to_owned());
    }
    let mut projects = Vec::with_capacity(projects_value.len());
    for project in projects_value {
        let Some(text) = project.as_str() else {
            return Err("`projects` entries must be strings".to_owned());
        };
        let path = PathBuf::from(text);
        if !path.is_absolute() {
            return Err(format!("project path `{text}` must be absolute"));
        }
        projects.push(path);
    }

    let Some(exports_value) = object.get("exports").and_then(Value::as_array) else {
        return Err("missing array field `exports`".to_owned());
    };
    let mut exports = Vec::with_capacity(exports_value.len());
    for export in exports_value {
        let Some(export) = export.as_object() else {
            return Err("`exports` entries must be objects".to_owned());
        };
        let name = string_field(export, "name")?;
        if !validate_export_name(&name) {
            return Err(format!("invalid export name `{name}`"));
        }
        let path = PathBuf::from(string_field(export, "path")?);
        let source = PathBuf::from(string_field(export, "source")?);
        if !path.is_absolute() || !source.is_absolute() {
            return Err(format!("export `{name}` paths must be absolute"));
        }
        exports.push(ExportRecord { name, path, source });
    }
    if exports.is_empty() {
        return Err("`exports` must not be empty".to_owned());
    }

    let bridge = match object.get("bridge") {
        None | Some(Value::Null) => None,
        Some(Value::Object(bridge)) => Some(BridgeState {
            socket: PathBuf::from(string_field(bridge, "socket")?),
            pid_file: PathBuf::from(string_field(bridge, "pid_file")?),
        }),
        Some(_) => return Err("`bridge` must be an object or null".to_owned()),
    };

    Ok(SessionRecord {
        version,
        session_id,
        projects,
        exports,
        image_override,
        container_name,
        bridge,
    })
}

/// Read a record. `Ok(None)` means the file is missing; corruption is an error
/// so callers do not silently overwrite session state.
pub fn read_record(state_dir: &Path) -> Result<Option<SessionRecord>, String> {
    let path = record_path(state_dir);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("could not stat {}: {error}", path.display())),
    };
    if metadata.file_type().is_symlink() {
        return Err(format!(
            "session record {} must not be a symlink",
            path.display()
        ));
    }
    if !metadata.is_file() {
        return Err(format!(
            "session record {} is not a regular file",
            path.display()
        ));
    }
    let text = fs::read_to_string(&path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    let record = parse_record(&text)
        .map_err(|error| format!("corrupt session record {}: {error}", path.display()))?;
    Ok(Some(record))
}

/// Atomically write a record with mode 0600 inside a 0700 host-only state dir.
pub fn write_record(state_dir: &Path, record: &SessionRecord) -> Result<(), String> {
    ensure_private_dir(state_dir)?;
    let text = record_to_json(record)?;
    let temporary = state_dir.join("record.json.tmp");
    let target = record_path(state_dir);
    if let Ok(metadata) = fs::symlink_metadata(&temporary) {
        if metadata.file_type().is_symlink() {
            return Err(format!("{} must not be a symlink", temporary.display()));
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
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600))
    };
    if let Err(error) = write() {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "could not write session record {}: {error}",
            target.display()
        ));
    }
    if let Err(error) = fs::rename(&temporary, &target) {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "could not publish session record {}: {error}",
            target.display()
        ));
    }
    Ok(())
}

/// List every readable session record under the state sessions root in stable
/// session-id order. Missing record files are skipped; corrupt ones fail.
pub fn list_records(paths: &Paths) -> Result<Vec<SessionRecord>, String> {
    let root = paths.sessions_state_root();
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("could not read {}: {error}", root.display())),
    };
    let mut directories = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("could not read {}: {error}", root.display()))?;
        let file_type = entry
            .file_type()
            .map_err(|error| format!("could not stat {}: {error}", entry.path().display()))?;
        if file_type.is_dir() {
            directories.push(entry.path());
        }
    }
    directories.sort();
    let mut records = Vec::new();
    for directory in directories {
        let Some(record) = read_record(&directory)? else {
            continue;
        };
        if let Some(name) = directory.file_name().and_then(OsStr::to_str) {
            if record.session_id != name {
                return Err(format!(
                    "corrupt session record {}: session_id `{}` does not match directory `{name}`",
                    record_path(&directory).display(),
                    record.session_id
                ));
            }
        }
        records.push(record);
    }
    records.sort_by(|left, right| left.session_id.cmp(&right.session_id));
    Ok(records)
}

fn check_owned_by_euid(uid: u32, euid: u32, path: &Path) -> Result<(), String> {
    if uid != euid {
        return Err(format!(
            "{} is not owned by the invoking user",
            path.display()
        ));
    }
    Ok(())
}

/// Session data directory holding pending Containerfile suggestions.
pub fn suggestion_dir(paths: &Paths, session_id: &str) -> PathBuf {
    paths
        .session_data_dir(session_id)
        .join(SUGGESTION_DIR_NAME)
}

/// Pending suggestion file inside the path-identical session data directory.
pub fn suggestion_path(paths: &Paths, session_id: &str) -> PathBuf {
    suggestion_dir(paths, session_id).join(SUGGESTION_FILE_NAME)
}

fn validate_suggestion_dir(dir: &Path) -> Result<bool, String> {
    let metadata = match fs::symlink_metadata(dir) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("could not stat {}: {error}", dir.display())),
    };
    if metadata.file_type().is_symlink() {
        return Err(format!(
            "suggestion directory {} must not be a symlink",
            dir.display()
        ));
    }
    if !metadata.is_dir() {
        return Err(format!(
            "suggestion directory {} is not a directory",
            dir.display()
        ));
    }
    check_owned_by_euid(
        metadata.uid(),
        rustix::process::geteuid().as_raw(),
        dir,
    )?;
    Ok(true)
}

fn validate_suggestion_file(path: &Path, metadata: &fs::Metadata) -> Result<(), String> {
    if metadata.file_type().is_symlink() {
        return Err(format!(
            "pending suggestion {} must not be a symlink",
            path.display()
        ));
    }
    if !metadata.is_file() {
        return Err(format!(
            "pending suggestion {} is not a regular file",
            path.display()
        ));
    }
    check_owned_by_euid(
        metadata.uid(),
        rustix::process::geteuid().as_raw(),
        path,
    )?;
    if metadata.len() > MAX_SUGGESTION_BYTES as u64 {
        return Err(format!(
            "pending suggestion {} exceeds {MAX_SUGGESTION_BYTES} bytes",
            path.display()
        ));
    }
    Ok(())
}

/// Create the private session suggestion location and reject symlinked or
/// foreign-owned paths. Only known sessions get a suggestion location.
pub fn ensure_suggestion_location(paths: &Paths, session_id: &str) -> Result<PathBuf, String> {
    let dir = suggestion_dir(paths, session_id);
    ensure_private_dir(&dir)?;
    let file = dir.join(SUGGESTION_FILE_NAME);
    match fs::symlink_metadata(&file) {
        Ok(metadata) => validate_suggestion_file(&file, &metadata)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("could not stat {}: {error}", file.display())),
    }
    Ok(file)
}

/// Load and strictly validate the pending suggestion for a session. Missing
/// files return `Ok(None)`; corrupt, oversized, symlinked, or foreign-owned
/// files fail rather than being silently ignored.
pub fn load_pending_suggestion(
    paths: &Paths,
    session_id: &str,
) -> Result<Option<ContainerfileSuggestion>, String> {
    let dir = suggestion_dir(paths, session_id);
    if !validate_suggestion_dir(&dir)? {
        return Ok(None);
    }
    let path = dir.join(SUGGESTION_FILE_NAME);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("could not stat {}: {error}", path.display())),
    };
    validate_suggestion_file(&path, &metadata)?;
    let text = fs::read_to_string(&path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    if text.len() > MAX_SUGGESTION_BYTES {
        return Err(format!(
            "pending suggestion {} exceeds {MAX_SUGGESTION_BYTES} bytes",
            path.display()
        ));
    }
    let suggestion = parse_containerfile_suggestion(&text).map_err(|error| {
        format!(
            "corrupt pending Containerfile suggestion {}: {error}",
            path.display()
        )
    })?;
    Ok(Some(suggestion))
}

/// Remove only the pending suggestion file for a session.
pub fn remove_pending_suggestion(paths: &Paths, session_id: &str) -> Result<bool, String> {
    let dir = suggestion_dir(paths, session_id);
    if !validate_suggestion_dir(&dir)? {
        return Ok(false);
    }
    let path = dir.join(SUGGESTION_FILE_NAME);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("could not stat {}: {error}", path.display())),
    };
    validate_suggestion_file(&path, &metadata)?;
    fs::remove_file(&path).map_err(|error| {
        format!(
            "could not remove pending suggestion {}: {error}",
            path.display()
        )
    })?;
    Ok(true)
}

/// Remove a session directory (state, data or runtime) without following a
/// symlink at the leaf.
pub fn remove_dir_leaf(path: &Path) -> Result<(), String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("could not stat {}: {error}", path.display())),
    };
    let result = if metadata.file_type().is_symlink() || !metadata.is_dir() {
        fs::remove_file(path)
    } else {
        fs::remove_dir_all(path)
    };
    result.map_err(|error| format!("could not remove {}: {error}", path.display()))
}

fn path_is_same_or_under(path: &Path, root: &Path) -> bool {
    let path = skybox_policy::normalize_path(path);
    let root = skybox_policy::normalize_path(root);
    path == root || skybox_policy::path_is_under(&path, &root)
}

fn deepest_project_match<'a>(
    records: &'a [SessionRecord],
    candidate: &Path,
) -> Option<&'a SessionRecord> {
    let mut best: Option<(usize, &SessionRecord)> = None;
    for record in records {
        for project in &record.projects {
            if path_is_same_or_under(candidate, project) {
                let length = project.as_os_str().len();
                match best {
                    Some((best_length, _)) if best_length >= length => {}
                    _ => best = Some((length, record)),
                }
            }
        }
    }
    best.map(|(_, record)| record)
}

fn project_equals(candidate: &Path, project: &Path) -> bool {
    normalize_or_canonical(candidate) == normalize_or_canonical(project)
}

/// Resolve `skybox unmount`/`session delete` targets: no target means the
/// current project; otherwise a session id, a project path (or subdirectory),
/// or an unambiguous project basename/export name.
pub fn find_session(
    records: &[SessionRecord],
    target: Option<&OsStr>,
    cwd: &Path,
) -> Result<SessionRecord, String> {
    let Some(target) = target else {
        let candidate = normalize_or_canonical(cwd);
        return deepest_project_match(records, &candidate)
            .cloned()
            .ok_or_else(|| {
                format!(
                    "no skybox session for {} — run `skybox` there first",
                    candidate.display()
                )
            });
    };

    if let Some(text) = target.to_str() {
        let id_matches: Vec<&SessionRecord> = records
            .iter()
            .filter(|record| record.session_id == text)
            .collect();
        if id_matches.len() == 1 {
            return Ok(id_matches[0].clone());
        }
        if id_matches.len() > 1 {
            return Err(format!("ambiguous session id `{text}`"));
        }
    }

    let raw = Path::new(target);
    let looks_like_path =
        raw.is_absolute() || target.to_string_lossy().contains('/') || cwd.join(raw).exists();
    if looks_like_path {
        let joined = if raw.is_absolute() {
            raw.to_path_buf()
        } else {
            cwd.join(raw)
        };
        let candidate = normalize_or_canonical(&joined);
        let exact: Vec<&SessionRecord> = records
            .iter()
            .filter(|record| {
                record
                    .projects
                    .iter()
                    .any(|project| project_equals(&candidate, project))
            })
            .collect();
        if exact.len() == 1 {
            return Ok(exact[0].clone());
        }
        if exact.len() > 1 {
            return Err(format!(
                "ambiguous session target `{}` matches multiple sessions",
                target.to_string_lossy()
            ));
        }
        if let Some(found) = deepest_project_match(records, &candidate) {
            return Ok(found.clone());
        }
        // A target path may have been written with a symlink or relative
        // spelling that no longer exists on disk; still compare normalized
        // record project paths.
        if let Ok(real) = fs::canonicalize(&joined) {
            if let Some(found) = deepest_project_match(records, &real) {
                return Ok(found.clone());
            }
        }
    }

    if let Some(text) = target.to_str() {
        if !text.is_empty() && !text.contains('/') {
            let matches: Vec<&SessionRecord> = records
                .iter()
                .filter(|record| {
                    record
                        .projects
                        .iter()
                        .any(|project| export_name(project) == text)
                        || record.exports.iter().any(|export| export.name == text)
                })
                .collect();
            if matches.len() == 1 {
                return Ok(matches[0].clone());
            }
            if matches.len() > 1 {
                let ids: Vec<&str> = matches.iter().map(|r| r.session_id.as_str()).collect();
                return Err(format!(
                    "ambiguous session target `{text}` matches {} — use a session id or project path",
                    ids.join(", ")
                ));
            }
        }
    }

    Err(format!(
        "no skybox session matches `{}` — `skybox list` shows known sessions",
        target.to_string_lossy()
    ))
}

/// Whether `path` is contained lexically in `root` (used by tests).
#[cfg(test)]
fn is_under(path: &Path, root: &Path) -> bool {
    skybox_policy::path_is_under(
        &skybox_policy::normalize_path(path),
        &skybox_policy::normalize_path(root),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn temp_paths(temp: &tempfile::TempDir) -> Paths {
        Paths {
            home: temp.path().join("home"),
            data_home: temp.path().join("data"),
            state_home: temp.path().join("state"),
            config_home: temp.path().join("config"),
            runtime_home: temp.path().join("run"),
        }
    }

    fn project(temp: &tempfile::TempDir, name: &str) -> PathBuf {
        let path = temp.path().join(name);
        fs::create_dir_all(&path).unwrap();
        fs::canonicalize(path).unwrap()
    }

    #[test]
    fn record_round_trips_and_is_stored_outside_container_mounts() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let project = project(&temp, "work/app");
        let id = "app-0123456789ab";
        let state_dir = paths.session_state_dir(id);
        let data_dir = paths.session_data_dir(id);
        let mut record = SessionRecord::new(id, &project, Some("rust".to_owned()));
        record.bridge = Some(BridgeState {
            socket: paths.session_runtime_dir(id).join("bridge.sock"),
            pid_file: state_dir.join("bridge.pid"),
        });
        write_record(&state_dir, &record).unwrap();
        let metadata = fs::metadata(&state_dir).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
        let record_meta = fs::metadata(record_path(&state_dir)).unwrap();
        assert_eq!(record_meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(read_record(&state_dir).unwrap(), Some(record.clone()));
        assert_eq!(list_records(&paths).unwrap(), vec![record]);
        assert!(!is_under(&state_dir, &data_dir));
        assert!(!is_under(&state_dir, &paths.agent_dir()));
        let text = fs::read_to_string(record_path(&state_dir)).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["version"], 1);
        assert_eq!(value["session_id"], id);
        assert_eq!(value["image_override"], "rust");
        assert_eq!(
            value["bridge"]["socket"],
            paths
                .session_runtime_dir(id)
                .join("bridge.sock")
                .to_str()
                .unwrap()
        );
    }

    #[test]
    fn update_record_replaces_atomically_and_missing_reads_none() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let project = project(&temp, "work/app");
        let id = "app-0123456789ab";
        let state_dir = paths.session_state_dir(id);
        assert_eq!(read_record(&state_dir).unwrap(), None);
        let mut record = SessionRecord::new(id, &project, None);
        write_record(&state_dir, &record).unwrap();
        record.image_override = Some("node".to_owned());
        record.bridge = None;
        write_record(&state_dir, &record).unwrap();
        assert_eq!(read_record(&state_dir).unwrap(), Some(record));
    }

    #[test]
    fn corrupt_and_symlinked_records_are_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let project = project(&temp, "work/app");
        let id = "app-0123456789ab";
        let state_dir = paths.session_state_dir(id);
        fs::create_dir_all(&state_dir).unwrap();
        fs::write(record_path(&state_dir), "not json").unwrap();
        assert!(read_record(&state_dir).unwrap_err().contains("corrupt"));
        assert!(list_records(&paths).unwrap_err().contains("corrupt"));

        let target = temp.path().join("elsewhere.json");
        fs::write(&target, "{}").unwrap();
        fs::remove_file(record_path(&state_dir)).unwrap();
        symlink(&target, record_path(&state_dir)).unwrap();
        assert!(read_record(&state_dir).unwrap_err().contains("symlink"));

        fs::remove_file(record_path(&state_dir)).unwrap();
        let record = SessionRecord::new(id, &project, None);
        write_record(&state_dir, &record).unwrap();
        // Mismatched directory/session id is corrupt when listing.
        let other_dir = paths.session_state_dir("renamed-0123456789ab");
        write_record(&other_dir, &record).unwrap();
        assert!(list_records(&paths).unwrap_err().contains("does not match"));
    }

    #[test]
    fn missing_record_files_are_skipped_by_listing() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        fs::create_dir_all(paths.session_state_dir("empty")).unwrap();
        assert_eq!(list_records(&paths).unwrap(), Vec::new());
    }

    #[test]
    fn find_session_resolves_cwd_id_path_and_basename_with_ambiguity() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let first = project(&temp, "one/rust");
        let second = project(&temp, "two/rust");
        let sub = first.join("crates/a");
        fs::create_dir_all(&sub).unwrap();
        let first_id = "rust-111111111111";
        let second_id = "rust-222222222222";
        let first_record = SessionRecord::new(first_id, &first, None);
        let second_record = SessionRecord::new(second_id, &second, None);
        let records = vec![first_record.clone(), second_record.clone()];

        assert_eq!(find_session(&records, None, &first).unwrap(), first_record);
        assert_eq!(find_session(&records, None, &sub).unwrap(), first_record);
        assert_eq!(
            find_session(&records, Some(OsStr::new(first_id)), temp.path()).unwrap(),
            first_record
        );
        assert_eq!(
            find_session(
                &records,
                Some(OsStr::new(first.to_str().unwrap())),
                temp.path()
            )
            .unwrap(),
            first_record
        );
        assert_eq!(
            find_session(
                &records,
                Some(OsStr::new(&first.join("crates/a"))),
                temp.path()
            )
            .unwrap(),
            first_record
        );
        let ambiguous = find_session(&records, Some(OsStr::new("rust")), temp.path()).unwrap_err();
        assert!(ambiguous.contains("ambiguous"), "{ambiguous}");
        let unknown = find_session(&records, Some(OsStr::new("nope")), temp.path()).unwrap_err();
        assert!(unknown.contains("no skybox session"), "{unknown}");
        assert!(find_session(&records, None, &project(&temp, "three/none")).is_err());
        let _ = paths;
    }

    #[test]
    fn private_file_tightens_existing_mode_and_rejects_symlinks_and_dirs() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("private.json");
        fs::write(&file, "{}").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        ensure_private_file(&file, "{}").unwrap();
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), "{}");

        let directory = temp.path().join("directory");
        fs::create_dir(&directory).unwrap();
        assert!(ensure_private_file(&directory, "")
            .unwrap_err()
            .contains("regular file"));

        let target = temp.path().join("target");
        fs::write(&target, "").unwrap();
        let link = temp.path().join("link");
        symlink(&target, &link).unwrap();
        assert!(ensure_private_file(&link, "")
            .unwrap_err()
            .contains("symlink"));
    }

    #[test]
    fn delete_leaf_removes_symlink_without_following() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("precious");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("file"), "keep").unwrap();
        let link = temp.path().join("session");
        symlink(&target, &link).unwrap();
        remove_dir_leaf(&link).unwrap();
        assert!(!link.exists());
        assert!(target.join("file").exists());
    }

    fn sample_suggestion() -> ContainerfileSuggestion {
        let digest = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        ContainerfileSuggestion {
            target: skybox_types::session::SuggestionTarget {
                name: "rust".to_owned(),
                reference: "localhost/skybox/rust:1.2.3".to_owned(),
                kind: skybox_types::session::ImageKind::Containerfile,
                source: Some("/images/rust/Containerfile".to_owned()),
            },
            digest: digest.to_owned(),
            summary: "add a package".to_owned(),
            containerfile: "FROM scratch\nRUN true\n".to_owned(),
        }
    }

    #[test]
    fn pending_suggestions_load_and_remove_with_strict_checks() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let id = "app-0123456789ab";
        let path = ensure_suggestion_location(&paths, id).unwrap();
        assert_eq!(path, suggestion_path(&paths, id));
        assert_eq!(load_pending_suggestion(&paths, id).unwrap(), None);

        let suggestion = sample_suggestion();
        let text = skybox_types::session::format_containerfile_suggestion(&suggestion);
        fs::write(&path, &text).unwrap();
        assert_eq!(
            load_pending_suggestion(&paths, id).unwrap(),
            Some(suggestion)
        );
        assert!(remove_pending_suggestion(&paths, id).unwrap());
        assert_eq!(load_pending_suggestion(&paths, id).unwrap(), None);
        assert!(!remove_pending_suggestion(&paths, id).unwrap());
    }

    #[test]
    fn corrupt_oversized_and_symlinked_suggestions_are_refused() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let id = "app-0123456789ab";
        let path = ensure_suggestion_location(&paths, id).unwrap();
        fs::write(&path, "not json").unwrap();
        assert!(load_pending_suggestion(&paths, id)
            .unwrap_err()
            .contains("corrupt pending Containerfile suggestion"));

        fs::write(&path, "x".repeat(MAX_SUGGESTION_BYTES + 1)).unwrap();
        assert!(load_pending_suggestion(&paths, id)
            .unwrap_err()
            .contains("exceeds"));

        // Symlinked file is refused without following it.
        let elsewhere = temp.path().join("elsewhere.json");
        fs::write(&elsewhere, "{}").unwrap();
        fs::remove_file(&path).unwrap();
        symlink(&elsewhere, &path).unwrap();
        let error = load_pending_suggestion(&paths, id).unwrap_err();
        assert!(error.contains("symlink"), "{error}");
        let error = ensure_suggestion_location(&paths, id).unwrap_err();
        assert!(error.contains("symlink"), "{error}");

        // Symlinked suggestion directory is refused too.
        fs::remove_file(&path).unwrap();
        let target = temp.path().join("target-suggestions");
        fs::create_dir_all(&target).unwrap();
        fs::remove_dir(suggestion_dir(&paths, id)).unwrap();
        symlink(&target, suggestion_dir(&paths, id)).unwrap();
        let error = load_pending_suggestion(&paths, id).unwrap_err();
        assert!(error.contains("symlink"), "{error}");
        let error = ensure_suggestion_location(&paths, id).unwrap_err();
        assert!(error.contains("symlink"), "{error}");
    }

    #[test]
    fn foreign_ownership_is_refused_by_the_shared_check() {
        let temp = tempfile::tempdir().unwrap();
        assert!(check_owned_by_euid(1000, 1000, temp.path()).is_ok());
        let error = check_owned_by_euid(1000, 1001, temp.path()).unwrap_err();
        assert!(error.contains("not owned by the invoking user"), "{error}");
    }
}
