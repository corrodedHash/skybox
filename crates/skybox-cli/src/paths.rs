//! XDG path resolution and deterministic session identity.
//!
//! Session identity is `<basename>-<sha256(realpath)[:12]>`, so a symlink or
//! relative spelling of the same project resolves to the same session and
//! colliding basenames still get distinct ids.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    pub home: PathBuf,
    pub data_home: PathBuf,
    pub state_home: PathBuf,
    pub config_home: PathBuf,
    pub runtime_home: PathBuf,
}

impl Paths {
    pub fn from_env() -> Result<Self, String> {
        let euid = rustix::process::geteuid().as_raw();
        let run_user = PathBuf::from(format!("/run/user/{euid}"));
        let run_user = run_user.is_dir().then_some(run_user);
        Self::from_lookup(
            |name| env::var_os(name),
            euid,
            &env::temp_dir(),
            run_user.as_deref(),
        )
    }

    /// Resolve XDG paths from an injectable environment lookup. Tests use this
    /// with temporary homes instead of mutating the process environment.
    pub fn from_lookup<F>(
        lookup: F,
        euid: u32,
        temp_dir: &Path,
        run_user: Option<&Path>,
    ) -> Result<Self, String>
    where
        F: Fn(&str) -> Option<OsString>,
    {
        let home = nonempty(lookup("HOME"))
            .map(PathBuf::from)
            .ok_or_else(|| "HOME is not set".to_owned())?;
        let data_home = nonempty(lookup("XDG_DATA_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"));
        let state_home = nonempty(lookup("XDG_STATE_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/state"));
        let config_home = nonempty(lookup("XDG_CONFIG_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        let runtime_home = nonempty(lookup("XDG_RUNTIME_DIR"))
            .map(PathBuf::from)
            .or_else(|| run_user.map(Path::to_path_buf))
            .unwrap_or_else(|| temp_dir.join(format!("skybox-runtime-{euid}")));
        Ok(Self {
            home,
            data_home,
            state_home,
            config_home,
            runtime_home,
        })
    }

    pub fn sessions_data_root(&self) -> PathBuf {
        self.data_home.join("skybox/sessions")
    }

    pub fn sessions_state_root(&self) -> PathBuf {
        self.state_home.join("skybox/sessions")
    }

    pub fn sessions_runtime_root(&self) -> PathBuf {
        self.runtime_home.join("skybox/sessions")
    }

    pub fn session_data_dir(&self, session_id: &str) -> PathBuf {
        self.sessions_data_root().join(session_id)
    }

    pub fn session_state_dir(&self, session_id: &str) -> PathBuf {
        self.sessions_state_root().join(session_id)
    }

    pub fn session_runtime_dir(&self, session_id: &str) -> PathBuf {
        self.sessions_runtime_root().join(session_id)
    }

    pub fn ephemeral_root(&self) -> PathBuf {
        self.runtime_home.join("skybox/ephemeral")
    }

    pub fn ephemeral_dir(&self, ephemeral_id: &str) -> PathBuf {
        self.ephemeral_root().join(ephemeral_id)
    }

    pub fn ephemeral_data_dir(&self, ephemeral_id: &str) -> PathBuf {
        self.ephemeral_dir(ephemeral_id).join("data")
    }

    pub fn ephemeral_state_dir(&self, ephemeral_id: &str) -> PathBuf {
        self.ephemeral_dir(ephemeral_id).join("state")
    }

    pub fn ephemeral_runtime_dir(&self, ephemeral_id: &str) -> PathBuf {
        self.ephemeral_dir(ephemeral_id).join("runtime")
    }

    pub fn ephemeral_bootstrap_dir(&self, ephemeral_id: &str) -> PathBuf {
        self.ephemeral_dir(ephemeral_id).join("bootstrap/opencode")
    }

    pub fn ephemeral_auth_file(&self, ephemeral_id: &str) -> PathBuf {
        self.ephemeral_dir(ephemeral_id).join("auth.json")
    }

    pub fn agent_dir(&self) -> PathBuf {
        self.data_home.join("skybox/agent")
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_home.join("skybox/config.json")
    }

    pub fn user_images_dir(&self) -> PathBuf {
        self.config_home.join("skybox/images")
    }
}

impl Paths {
    #[cfg(test)]
    fn direct(home: &Path) -> Self {
        Self {
            home: home.to_path_buf(),
            data_home: home.join(".local/share"),
            state_home: home.join(".local/state"),
            config_home: home.join(".config"),
            runtime_home: home.join("run"),
        }
    }
}

fn nonempty(value: Option<OsString>) -> Option<OsString> {
    value.filter(|value| !value.is_empty())
}

/// Canonicalize a project directory (symlinks and relative spellings resolve
/// to the same realpath).
pub fn canonical_project(path: &Path) -> Result<PathBuf, String> {
    let metadata = fs::metadata(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    if !metadata.is_dir() {
        return Err(format!("{} is not a directory", path.display()));
    }
    fs::canonicalize(path).map_err(|error| format!("could not resolve {}: {error}", path.display()))
}

/// Project basename used in `skybox://exports` and origin records. Root (`/`)
/// falls back to `root`.
pub fn export_name(project: &Path) -> String {
    project
        .file_name()
        .and_then(OsStr::to_str)
        .filter(|name| !name.is_empty() && *name != "." && *name != "..")
        .map(str::to_owned)
        .unwrap_or_else(|| "root".to_owned())
}

/// `sha256(realpath)` prefix for session ids.
pub fn short_hash(project: &Path, length: usize) -> String {
    let digest = Sha256::digest(project.as_os_str().as_bytes());
    let full = hex::encode(digest);
    full[..length.min(full.len())].to_owned()
}

fn sanitize_basename(project: &Path) -> String {
    let raw = project
        .file_name()
        .and_then(OsStr::to_str)
        .filter(|name| !name.is_empty())
        .unwrap_or("project");
    let mut cleaned = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => {
                cleaned.push(byte as char)
            }
            _ => cleaned.push('_'),
        }
    }
    let start_ok = cleaned
        .as_bytes()
        .first()
        .is_some_and(|byte| byte.is_ascii_alphanumeric());
    if !start_ok {
        cleaned.insert(0, '_');
    }
    if cleaned == "." || cleaned == ".." {
        cleaned = "project".to_owned();
    }
    // Keep the readable slug bounded; the hash carries the identity anyway.
    if cleaned.len() > 64 {
        cleaned.truncate(64);
        while cleaned.ends_with('.') {
            cleaned.pop();
        }
    }
    cleaned
}

/// Deterministic v1 session id for a canonical project realpath.
pub fn session_id(project: &Path) -> String {
    format!("{}-{}", sanitize_basename(project), short_hash(project, 12))
}

pub fn container_name(session_id: &str) -> String {
    format!("skybox-{session_id}")
}

/// Ephemeral session identity derived from the project's persistent session id.
pub fn ephemeral_session_id(session_id: &str) -> String {
    format!("e-{session_id}")
}

/// Canonicalize when the path exists, otherwise lexically normalize it.
pub fn normalize_or_canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| skybox_policy::normalize_path(path))
}

/// Absolute path without `.`/`..` tricks, canonicalized when it exists.
pub fn parse_absolute_path(value: &str, label: &str) -> Result<PathBuf, String> {
    let path = Path::new(value);
    if value.is_empty() || !path.is_absolute() {
        return Err(format!("{label} `{value}` must be an absolute path"));
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(format!("{label} `{value}` must not contain `..`"));
    }
    Ok(normalize_or_canonical(path))
}

pub fn validate_session_id(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id.len() <= 128
        && session_id != "."
        && session_id != ".."
        && session_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

const HOST_PROTECTED_ROOTS: &[&str] = &[
    "/usr", "/etc", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32", "/boot", "/dev",
    "/proc", "/sys", "/run", "/var", "/root", "/home", "/tmp", "/opt",
];
const HOST_FORBIDDEN_SUBTREES: &[&str] = &[
    "/usr", "/etc", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32", "/boot", "/dev",
    "/proc", "/sys", "/run", "/root", "/var/lib",
];

/// Refuse to bind-mount a protected host location as a project. Exporting `/`,
/// `$HOME`, an ancestor of the state/XDG directories, a managed skybox state
/// directory, or a system directory would expose host credentials/toolchains
/// or host-only state beyond the project boundary.
pub fn validate_project_path(paths: &Paths, project: &Path) -> Result<(), String> {
    let project = normalize_or_canonical(project);
    if !project.is_absolute() {
        return Err(format!(
            "refusing to export relative project path {}",
            project.display()
        ));
    }
    let refuse = || {
        format!(
            "refusing to export protected host path {} — run `skybox` from inside a project \
             directory, not /, $HOME, a system directory, or a skybox/XDG state directory",
            project.display()
        )
    };
    if project == Path::new("/") {
        return Err(refuse());
    }
    for root in HOST_PROTECTED_ROOTS {
        let root = Path::new(root);
        if project == root || skybox_policy::path_is_under(root, &project) {
            return Err(refuse());
        }
    }
    for root in HOST_FORBIDDEN_SUBTREES {
        let root = Path::new(root);
        if project == root || skybox_policy::path_is_under(&project, root) {
            return Err(refuse());
        }
    }
    let dynamic_roots = [
        paths.home.as_path(),
        paths.data_home.as_path(),
        paths.state_home.as_path(),
        paths.config_home.as_path(),
        paths.runtime_home.as_path(),
    ];
    for root in dynamic_roots {
        let root = normalize_or_canonical(root);
        if project == root || skybox_policy::path_is_under(&root, &project) {
            return Err(refuse());
        }
    }
    let managed_roots = [
        paths.data_home.join("skybox"),
        paths.state_home.join("skybox"),
        paths.config_home.join("skybox"),
        paths.runtime_home.join("skybox"),
    ];
    for root in &managed_roots {
        let root = normalize_or_canonical(root);
        if project == root || skybox_policy::path_is_under(&project, &root) {
            return Err(refuse());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: std::collections::HashMap<String, OsString> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), OsString::from(value)))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn default_xdg_paths_follow_home_and_fall_back_runtime() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let paths = Paths::from_lookup(
            lookup(&[("HOME", home.to_str().unwrap())]),
            1000,
            temp.path(),
            None,
        )
        .unwrap();
        assert_eq!(paths.data_home, home.join(".local/share"));
        assert_eq!(paths.state_home, home.join(".local/state"));
        assert_eq!(paths.config_home, home.join(".config"));
        assert_eq!(paths.runtime_home, temp.path().join("skybox-runtime-1000"));
        assert_eq!(paths.config_file(), home.join(".config/skybox/config.json"));
        assert_eq!(paths.user_images_dir(), home.join(".config/skybox/images"));
        assert_eq!(paths.agent_dir(), home.join(".local/share/skybox/agent"));
    }

    #[test]
    fn overridden_xdg_paths_are_used_verbatim() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let paths = Paths::from_lookup(
            lookup(&[
                ("HOME", home.to_str().unwrap()),
                ("XDG_DATA_HOME", "/data"),
                ("XDG_STATE_HOME", "/state"),
                ("XDG_CONFIG_HOME", "/config"),
                ("XDG_RUNTIME_DIR", "/run/user/1234"),
            ]),
            1234,
            temp.path(),
            None,
        )
        .unwrap();
        assert_eq!(paths.data_home, PathBuf::from("/data"));
        assert_eq!(paths.state_home, PathBuf::from("/state"));
        assert_eq!(paths.config_home, PathBuf::from("/config"));
        assert_eq!(paths.runtime_home, PathBuf::from("/run/user/1234"));
        assert_eq!(
            paths.session_data_dir("id"),
            PathBuf::from("/data/skybox/sessions/id")
        );
        assert_eq!(
            paths.session_state_dir("id"),
            PathBuf::from("/state/skybox/sessions/id")
        );
        assert_eq!(
            paths.session_runtime_dir("id"),
            PathBuf::from("/run/user/1234/skybox/sessions/id")
        );
        assert_eq!(
            paths.ephemeral_root(),
            PathBuf::from("/run/user/1234/skybox/ephemeral")
        );
        assert_eq!(
            paths.ephemeral_data_dir("e-app-id"),
            PathBuf::from("/run/user/1234/skybox/ephemeral/e-app-id/data")
        );
        assert_eq!(
            paths.ephemeral_state_dir("e-app-id"),
            PathBuf::from("/run/user/1234/skybox/ephemeral/e-app-id/state")
        );
        assert_eq!(
            paths.ephemeral_runtime_dir("e-app-id"),
            PathBuf::from("/run/user/1234/skybox/ephemeral/e-app-id/runtime")
        );
        assert_eq!(
            paths.ephemeral_bootstrap_dir("e-app-id"),
            PathBuf::from("/run/user/1234/skybox/ephemeral/e-app-id/bootstrap/opencode")
        );
        assert_eq!(
            paths.ephemeral_auth_file("e-app-id"),
            PathBuf::from("/run/user/1234/skybox/ephemeral/e-app-id/auth.json")
        );
    }

    #[test]
    fn home_is_required() {
        let temp = tempfile::tempdir().unwrap();
        assert!(Paths::from_lookup(|_| None, 1000, temp.path(), None).is_err());
    }

    #[test]
    fn session_id_uses_canonical_realpath_and_relative_spelling() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        fs::create_dir_all(&project).unwrap();
        let link = temp.path().join("link");
        symlink(&project, &link).unwrap();
        let canonical = canonical_project(&project).unwrap();
        let via_link = canonical_project(&link).unwrap();
        assert_eq!(canonical, via_link);
        assert_eq!(session_id(&canonical), session_id(&via_link));
        let id = session_id(&canonical);
        assert_eq!(id, format!("project-{}", short_hash(&canonical, 12)));
        assert_eq!(short_hash(&canonical, 12).len(), 12);
        assert!(validate_session_id(&id));
    }

    #[test]
    fn same_basename_in_different_directories_gives_distinct_sessions() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("one/rust");
        let second = temp.path().join("two/rust");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        let first = canonical_project(&first).unwrap();
        let second = canonical_project(&second).unwrap();
        assert_ne!(session_id(&first), session_id(&second));
        assert!(session_id(&first).starts_with("rust-"));
        assert!(session_id(&second).starts_with("rust-"));
    }

    #[test]
    fn basename_is_sanitized_for_container_names_and_paths() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("my project");
        fs::create_dir_all(&project).unwrap();
        let project = canonical_project(&project).unwrap();
        let id = session_id(&project);
        assert!(id.starts_with("my_project-"));
        assert!(validate_session_id(&id));
        assert_eq!(container_name(&id), format!("skybox-{id}"));
    }

    #[test]
    fn protected_project_paths_are_refused() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let paths = Paths {
            home: home.clone(),
            data_home: temp.path().join("data"),
            state_home: temp.path().join("state"),
            config_home: temp.path().join("config"),
            runtime_home: temp.path().join("run"),
        };
        let project = temp.path().join("projects/app");
        fs::create_dir_all(&project).unwrap();
        assert_eq!(validate_project_path(&paths, &project), Ok(()));

        for refused in [
            PathBuf::from("/"),
            PathBuf::from("/tmp"),
            PathBuf::from("/usr"),
            PathBuf::from("/usr/local"),
            PathBuf::from("/etc"),
            PathBuf::from("/home"),
            home.clone(),
            temp.path().to_path_buf(),
            paths.data_home.join("skybox/sessions/id"),
            paths.state_home.join("skybox/sessions/id"),
            paths.config_home.join("skybox"),
            paths.runtime_home.join("skybox/sessions/id"),
            paths.runtime_home.join("skybox/ephemeral/e-id/data"),
            paths.data_home.join("skybox"),
        ] {
            let error = validate_project_path(&paths, &refused).unwrap_err();
            assert!(error.contains("refusing to export"), "{refused:?}: {error}");
        }
        assert_eq!(
            validate_project_path(&paths, Path::new("/does/not/exist")),
            Ok(())
        );
    }

    #[test]
    fn ephemeral_identity_is_distinct_from_persistent_session_and_container() {
        let persistent = "app-0123456789ab";
        let ephemeral = ephemeral_session_id(persistent);
        assert_eq!(ephemeral, "e-app-0123456789ab");
        assert_ne!(ephemeral, persistent);
        assert_eq!(container_name(&ephemeral), "skybox-e-app-0123456789ab");
        assert_ne!(container_name(&ephemeral), container_name(persistent));
        assert!(validate_session_id(&ephemeral));
    }

    #[test]
    fn export_name_uses_basename_rootalike_fallback() {
        assert_eq!(export_name(Path::new("/work/project")), "project");
        assert_eq!(export_name(Path::new("/")), "root");
    }

    #[test]
    fn relative_path_canonicalizes_against_current_directory_shape() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("nested/project");
        fs::create_dir_all(&project).unwrap();
        let canonical = canonical_project(&project).unwrap();
        // A relative spelling ending in the same nested path canonicalizes to
        // the same realpath when resolved from temp.path().
        let relative = Path::new("nested/project");
        let from_base = canonical_project(&temp.path().join(relative)).unwrap();
        assert_eq!(canonical, from_base);
        assert_eq!(session_id(&canonical), session_id(&from_base));
        let _ = Paths::direct(temp.path());
    }
}
