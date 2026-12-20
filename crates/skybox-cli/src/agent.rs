//! Shared per-user agent layer for a selected harness: shared config, MCP
//! registration, provider auth, and a read-only global `AGENTS.md`, mounted
//! into every session while session histories/caches/worktrees stay
//! per-session.

use std::fs;
use std::path::{Component, Path, PathBuf};

use skybox_types::session::ExportEntry;

use crate::harness::{Harness, SharedFile};
use crate::paths::{export_name, Paths};
use crate::session::{ensure_private_dir, ensure_private_file};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedMountEntry {
    pub host: PathBuf,
    pub target: PathBuf,
    pub read_only: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentLayer {
    /// `$XDG_DATA_HOME/skybox/agent`
    pub dir: PathBuf,
    pub harness: &'static Harness,
}

impl AgentLayer {
    pub fn for_harness(paths: &Paths, harness: &'static Harness) -> Self {
        Self {
            dir: paths.agent_dir(),
            harness,
        }
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.dir.join(rel)
    }

    /// Create the shared layout if missing. Existing config/auth/AGENTS.md is
    /// never overwritten; symlinks are rejected so a session mount cannot
    /// silently follow into another host path.
    pub fn initialize(&self) -> Result<(), String> {
        ensure_private_dir(&self.dir)?;
        for dir in self.harness.shared_dirs {
            let mut current = self.dir.clone();
            for component in Path::new(dir).components() {
                if let Component::Normal(part) = component {
                    current.push(part);
                    ensure_private_dir(&current)?;
                }
            }
        }
        for file in self.harness.shared_files {
            let path = self.path(file.path);
            ensure_private_file(&path, file.initial)?;
        }
        // Reject symlinked files even when they already exist.
        for SharedFile { path, .. } in self.harness.shared_files {
            let path = self.path(path);
            let metadata = fs::symlink_metadata(&path)
                .map_err(|error| format!("could not stat {}: {error}", path.display()))?;
            if metadata.file_type().is_symlink() {
                return Err(format!("{} must not be a symlink", path.display()));
            }
        }
        Ok(())
    }

    /// Create the session-home mount-target placeholders for this harness.
    pub fn ensure_session_placeholders(&self, home: &Path) -> Result<(), String> {
        ensure_private_dir(home)?;
        for dir in self.harness.placeholder_dirs {
            ensure_private_dir(&home.join(dir))?;
        }
        for file in self.harness.placeholder_files {
            ensure_private_file(&home.join(file), "")?;
        }
        Ok(())
    }

    /// Descriptor-derived mounts into the given container `$HOME`.
    pub fn shared_mounts(&self, home: &Path) -> Vec<SharedMountEntry> {
        self.harness
            .mounts
            .iter()
            .map(|mount| SharedMountEntry {
                host: self.path(mount.host_rel),
                target: home.join(mount.target_rel),
                read_only: mount.read_only,
            })
            .collect()
    }

    /// Descriptor-derived harness environment for the container `$HOME`.
    pub fn environment(&self, home: &Path) -> Vec<(String, String)> {
        self.harness.environment(home)
    }
}

/// Descriptor entry for a path-identical exported project (kept for callers
/// that build descriptors directly in tests/tools).
#[allow(dead_code)]
pub fn export_entry(project: &Path) -> ExportEntry {
    let path = project.to_string_lossy().into_owned();
    ExportEntry {
        name: export_name(project),
        path: path.clone(),
        source: path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::{validate_name, CONTAINER_MCP_PATH, OPENCODE, PI};
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn paths(temp: &tempfile::TempDir) -> Paths {
        Paths {
            home: temp.path().join("home"),
            data_home: temp.path().join("data"),
            state_home: temp.path().join("state"),
            config_home: temp.path().join("config"),
            runtime_home: temp.path().join("run"),
        }
    }

    fn layer(temp: &tempfile::TempDir, harness: &'static Harness) -> (Paths, AgentLayer) {
        let paths = paths(temp);
        let layer = AgentLayer::for_harness(&paths, harness);
        (paths, layer)
    }

    #[test]
    fn initialize_creates_opencode_shared_config_auth_and_global_agents() {
        let temp = tempfile::tempdir().unwrap();
        let (paths, layer) = layer(&temp, &OPENCODE);
        layer.initialize().unwrap();
        assert_eq!(layer.dir, paths.agent_dir());
        let config_dir = layer.path("config/opencode");
        let agents_md = layer.path("config/opencode/AGENTS.md");
        let auth_file = layer.path("opencode/auth.json");
        assert_eq!(
            fs::metadata(&agents_md).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&auth_file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let config: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(config_dir.join("opencode.json")).unwrap())
                .unwrap();
        assert_eq!(
            config["mcp"]["servers"]["skybox"]["command"][0],
            CONTAINER_MCP_PATH
        );
        assert_eq!(fs::read_to_string(&auth_file).unwrap().trim(), "{}");
        assert!(fs::read_to_string(&agents_md)
            .unwrap()
            .contains("Global agent instructions"));
        let metadata = fs::metadata(&layer.dir).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
    }

    #[test]
    fn initialize_creates_pi_shared_config_auth_mcp_and_global_agents() {
        let temp = tempfile::tempdir().unwrap();
        let (_paths, layer) = layer(&temp, &PI);
        layer.initialize().unwrap();
        let shared = layer.path("pi");
        let mcp: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(shared.join("mcp.json")).unwrap()).unwrap();
        assert_eq!(mcp["mcpServers"]["skybox"]["command"], CONTAINER_MCP_PATH);
        assert_eq!(
            fs::read_to_string(shared.join("auth.json")).unwrap().trim(),
            "{}"
        );
        assert!(fs::read_to_string(shared.join("AGENTS.md"))
            .unwrap()
            .contains("Global agent instructions"));
        assert_eq!(
            fs::metadata(shared.join("auth.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn initialize_is_idempotent_and_never_overwrites_existing_files() {
        for harness in [&OPENCODE, &PI] {
            let temp = tempfile::tempdir().unwrap();
            let (_paths, layer) = layer(&temp, harness);
            layer.initialize().unwrap();
            let mut files = Vec::new();
            for file in harness.shared_files {
                let path = layer.path(file.path);
                fs::write(&path, "{\"mine\":true}\n").unwrap();
                files.push(path);
            }
            layer.initialize().unwrap();
            for path in files {
                assert_eq!(
                    fs::read_to_string(&path).unwrap(),
                    "{\"mine\":true}\n",
                    "{}",
                    path.display()
                );
            }
        }
    }

    #[test]
    fn symlinked_shared_paths_are_rejected_for_both_descriptors() {
        for harness in [&OPENCODE, &PI] {
            let temp = tempfile::tempdir().unwrap();
            let (_paths, layer) = layer(&temp, harness);
            layer.initialize().unwrap();
            let path = layer.path(harness.shared_files[0].path);
            let elsewhere = temp.path().join("elsewhere");
            fs::write(&elsewhere, "secret").unwrap();
            fs::remove_file(&path).unwrap();
            symlink(&elsewhere, &path).unwrap();
            let error = layer.initialize().unwrap_err();
            assert!(error.contains("symlink"), "{error}");
        }
    }

    #[test]
    fn mounts_and_environment_follow_the_descriptor() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let home = Path::new("/data/session/home");
        let opencode = AgentLayer::for_harness(&paths, &OPENCODE);
        let mounts = opencode.shared_mounts(home);
        assert_eq!(
            mounts,
            vec![
                SharedMountEntry {
                    host: paths.agent_dir().join("config/opencode"),
                    target: home.join(".config/opencode"),
                    read_only: false,
                },
                SharedMountEntry {
                    host: paths.agent_dir().join("opencode/auth.json"),
                    target: home.join(".local/share/opencode/auth.json"),
                    read_only: false,
                },
                SharedMountEntry {
                    host: paths.agent_dir().join("config/opencode/AGENTS.md"),
                    target: home.join(".config/opencode/AGENTS.md"),
                    read_only: true,
                },
            ]
        );
        assert!(opencode.environment(home).is_empty());

        let pi = AgentLayer::for_harness(&paths, &PI);
        assert_eq!(
            pi.shared_mounts(home),
            vec![
                SharedMountEntry {
                    host: paths.agent_dir().join("pi"),
                    target: home.join(".pi/agent"),
                    read_only: false,
                },
                SharedMountEntry {
                    host: paths.agent_dir().join("pi/AGENTS.md"),
                    target: home.join(".pi/agent/AGENTS.md"),
                    read_only: true,
                },
            ]
        );
        assert_eq!(
            pi.environment(home),
            vec![(
                "PI_CODING_AGENT_SESSION_DIR".to_owned(),
                home.join(".local/share/pi/sessions").display().to_string()
            )]
        );
    }

    #[test]
    fn session_placeholders_follow_the_descriptor() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let opencode_home = temp.path().join("session-opencode/home");
        AgentLayer::for_harness(&paths, &OPENCODE)
            .ensure_session_placeholders(&opencode_home)
            .unwrap();
        assert!(opencode_home.join(".config/opencode").is_dir());
        assert!(opencode_home.join(".local/share/opencode").is_dir());
        assert!(opencode_home
            .join(".local/share/opencode/auth.json")
            .is_file());
        assert!(opencode_home.join(".config/opencode/AGENTS.md").is_file());
        assert!(!opencode_home.join(".pi").exists());

        let pi_home = temp.path().join("session-pi/home");
        AgentLayer::for_harness(&paths, &PI)
            .ensure_session_placeholders(&pi_home)
            .unwrap();
        assert!(pi_home.join(".pi/agent").is_dir());
        assert!(pi_home.join(".local/share/pi/sessions").is_dir());
        assert!(pi_home.join(".pi/agent/AGENTS.md").is_file());
        assert!(!pi_home.join(".config/opencode").exists());
    }

    #[test]
    fn export_entry_is_path_identical_and_named_after_project() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("work/app");
        fs::create_dir_all(&project).unwrap();
        let project = fs::canonicalize(&project).unwrap();
        let entry = export_entry(&project);
        assert_eq!(entry.name, "app");
        assert_eq!(entry.path, project.display().to_string());
        assert_eq!(entry.source, entry.path);
        let _ = validate_name("opencode").unwrap();
    }
}
