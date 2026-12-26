//! Shared per-user agent layer: OpenCode config/MCP registration, provider
//! auth and a global `AGENTS.md`, mounted into every session while session
//! histories/caches/worktrees stay per-session.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;
use skybox_types::session::ExportEntry;

use crate::paths::{export_name, Paths};
use crate::session::{ensure_private_dir, ensure_private_file};

pub const CONTAINER_MCP_PATH: &str = "/usr/local/bin/skybox-mcp";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentLayer {
    /// `$XDG_DATA_HOME/skybox/agent`
    pub dir: PathBuf,
    /// `$XDG_DATA_HOME/skybox/agent/config/opencode` -> `$HOME/.config/opencode`
    pub config_dir: PathBuf,
    /// `$XDG_DATA_HOME/skybox/agent/config/opencode/AGENTS.md` -> mounted
    /// read-only at `$HOME/.config/opencode/AGENTS.md`.
    pub agents_md: PathBuf,
    /// `$XDG_DATA_HOME/skybox/agent/opencode/auth.json` ->
    /// `$HOME/.local/share/opencode/auth.json`.
    pub auth_file: PathBuf,
}

impl AgentLayer {
    pub fn for_paths(paths: &Paths) -> Self {
        let dir = paths.agent_dir();
        let config_dir = dir.join("config/opencode");
        let agents_md = config_dir.join("AGENTS.md");
        let auth_file = dir.join("opencode/auth.json");
        Self {
            dir,
            config_dir,
            agents_md,
            auth_file,
        }
    }

    /// Create the shared layout if missing. Existing config/auth/AGENTS.md is
    /// never overwritten; symlinks are rejected so a session mount cannot
    /// silently follow into another host path.
    pub fn initialize(&self) -> Result<(), String> {
        ensure_private_dir(&self.dir)?;
        ensure_private_dir(&self.dir.join("config"))?;
        ensure_private_dir(&self.dir.join("opencode"))?;
        ensure_default_config_files(&self.config_dir)?;
        ensure_private_file(&self.auth_file, "{}\n")?;
        Ok(())
    }

    /// Choose the read-only config directory for an ephemeral run without
    /// creating or modifying the persistent shared agent layer: reuse the
    /// existing shared config directory if present, otherwise write a
    /// bootstrap config under `bootstrap_dir`.
    pub fn ephemeral_config_dir(&self, bootstrap_dir: &Path) -> Result<PathBuf, String> {
        let existing = self.existing_shared_config()?;
        if existing {
            Ok(self.config_dir.clone())
        } else {
            ensure_default_config_files(bootstrap_dir)?;
            Ok(bootstrap_dir.to_path_buf())
        }
    }

    fn existing_shared_config(&self) -> Result<bool, String> {
        for path in [&self.dir, &self.dir.join("config"), &self.config_dir] {
            match fs::symlink_metadata(path) {
                Ok(metadata) => {
                    if metadata.file_type().is_symlink() {
                        return Err(format!("{} must not be a symlink", path.display()));
                    }
                    if !metadata.is_dir() {
                        return Err(format!("{} is not a directory", path.display()));
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(false);
                }
                Err(error) => return Err(format!("could not stat {}: {error}", path.display())),
            }
        }
        Ok(true)
    }
}

/// Write the default OpenCode config and global `AGENTS.md` into `config_dir`
/// if missing. Used for the persistent shared layer and ephemeral bootstrap
/// configs under the runtime directory.
pub fn ensure_default_config_files(config_dir: &Path) -> Result<(), String> {
    ensure_private_dir(config_dir)?;

    let opencode_json = config_dir.join("opencode.json");
    let default_config = json!({
        "mcp": {
            "servers": {
                "skybox": {
                    "type": "local",
                    "command": [CONTAINER_MCP_PATH]
                }
            }
        }
    });
    let mut config_text = serde_json::to_string_pretty(&default_config)
        .map_err(|error| format!("could not encode default opencode.json: {error}"))?;
    config_text.push('\n');
    ensure_private_file(&opencode_json, &config_text)?;

    ensure_private_file(
        &config_dir.join("AGENTS.md"),
        "# Global agent instructions\n\n\
         Edit this file on the host; it is mounted read-only into every skybox session.\n",
    )?;
    Ok(())
}

/// Descriptor entry for a path-identical exported project (kept for callers
/// that build descriptors directly in tests/tools).
#[allow(dead_code)]
pub fn export_entry(project: &Path) -> ExportEntry {
    let path = project.to_string_lossy().into_owned();
    ExportEntry {
        name: export_name(project),
        source: path.clone(),
        path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn layer(temp: &tempfile::TempDir) -> (Paths, AgentLayer) {
        let paths = Paths {
            home: temp.path().join("home"),
            data_home: temp.path().join("data"),
            state_home: temp.path().join("state"),
            config_home: temp.path().join("config"),
            runtime_home: temp.path().join("run"),
        };
        let layer = AgentLayer::for_paths(&paths);
        (paths, layer)
    }

    #[test]
    fn initialize_creates_shared_config_auth_and_global_agents() {
        let temp = tempfile::tempdir().unwrap();
        let (paths, layer) = layer(&temp);
        layer.initialize().unwrap();
        assert_eq!(layer.dir, paths.agent_dir());
        assert_eq!(
            fs::metadata(&layer.agents_md).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&layer.auth_file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let config: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(layer.config_dir.join("opencode.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            config["mcp"]["servers"]["skybox"]["command"][0],
            CONTAINER_MCP_PATH
        );
        assert_eq!(fs::read_to_string(&layer.auth_file).unwrap().trim(), "{}");
        assert!(fs::read_to_string(&layer.agents_md)
            .unwrap()
            .contains("Global agent instructions"));
        let metadata = fs::metadata(&layer.dir).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
    }

    #[test]
    fn initialize_is_idempotent_and_never_overwrites_existing_files() {
        let temp = tempfile::tempdir().unwrap();
        let (_paths, layer) = layer(&temp);
        layer.initialize().unwrap();
        fs::write(layer.config_dir.join("opencode.json"), "{\"mine\":true}\n").unwrap();
        fs::write(&layer.auth_file, "{\"token\":\"x\"}\n").unwrap();
        fs::write(&layer.agents_md, "my instructions\n").unwrap();
        layer.initialize().unwrap();
        assert_eq!(
            fs::read_to_string(layer.config_dir.join("opencode.json")).unwrap(),
            "{\"mine\":true}\n"
        );
        assert_eq!(
            fs::read_to_string(&layer.auth_file).unwrap(),
            "{\"token\":\"x\"}\n"
        );
        assert_eq!(
            fs::read_to_string(&layer.agents_md).unwrap(),
            "my instructions\n"
        );
    }

    #[test]
    fn symlinked_shared_paths_are_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let (_paths, layer) = layer(&temp);
        layer.initialize().unwrap();
        let elsewhere = temp.path().join("elsewhere");
        fs::write(&elsewhere, "secret").unwrap();
        fs::remove_file(&layer.auth_file).unwrap();
        symlink(&elsewhere, &layer.auth_file).unwrap();
        let error = layer.initialize().unwrap_err();
        assert!(error.contains("symlink"), "{error}");
    }

    #[test]
    fn ephemeral_config_dir_reuses_shared_dir_or_writes_bootstrap_without_creating_shared() {
        let temp = tempfile::tempdir().unwrap();
        let (_paths, layer) = layer(&temp);
        let bootstrap = temp.path().join("run/ephemeral/id/bootstrap/opencode");
        let chosen = layer.ephemeral_config_dir(&bootstrap).unwrap();
        assert_eq!(chosen, bootstrap);
        assert!(bootstrap.join("opencode.json").is_file());
        assert!(
            !layer.dir.exists(),
            "must not create persistent shared layer"
        );

        fs::create_dir_all(&layer.config_dir).unwrap();
        fs::write(layer.config_dir.join("opencode.json"), "{\"mine\":true}\n").unwrap();
        let chosen = layer
            .ephemeral_config_dir(&temp.path().join("other-bootstrap"))
            .unwrap();
        assert_eq!(chosen, layer.config_dir);
        assert!(!temp.path().join("other-bootstrap").exists());

        fs::remove_dir_all(&layer.dir).unwrap();
        fs::create_dir_all(layer.dir.join("config")).unwrap();
        let target = temp.path().join("elsewhere");
        fs::create_dir_all(&target).unwrap();
        symlink(&target, &layer.config_dir).unwrap();
        let error = layer
            .ephemeral_config_dir(&temp.path().join("third-bootstrap"))
            .unwrap_err();
        assert!(error.contains("must not be a symlink"), "{error}");
    }

    #[test]
    fn ephemeral_bootstrap_config_writes_only_the_requested_directory() {
        let temp = tempfile::tempdir().unwrap();
        let bootstrap = temp.path().join("run/ephemeral/id/bootstrap/opencode");
        ensure_default_config_files(&bootstrap).unwrap();
        let config: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(bootstrap.join("opencode.json")).unwrap())
                .unwrap();
        assert_eq!(
            config["mcp"]["servers"]["skybox"]["command"][0],
            CONTAINER_MCP_PATH
        );
        assert!(bootstrap.join("AGENTS.md").is_file());
        assert!(!temp.path().join("run/ephemeral/id/auth.json").exists());
        assert!(!temp
            .path()
            .join("run/ephemeral/id/bootstrap/opencode/auth.json")
            .exists());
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
    }
}
