//! Shared per-user agent layer: OpenCode config/MCP registration, the
//! `opencode auth export` credential snapshot, legacy V1 auth and a global
//! `AGENTS.md`, mounted into every session while session histories, caches,
//! worktrees and user-local installs stay per-session.
//!
//! OpenCode V2 keeps provider credentials in its per-session sqlite database
//! (`$XDG_DATA_HOME/opencode/opencode.db`), not in `auth.json`. The launcher
//! imports the shared snapshot before agent invocations that can read
//! credentials and exports the session's credentials back after they change,
//! so logins are shared across sessions while each session keeps its own
//! database.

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
    /// `$XDG_DATA_HOME/skybox/agent/opencode/auth.json` -> mounted at
    /// `$HOME/.local/share/opencode/auth.json`; legacy OpenCode V1 provider
    /// auth that OpenCode's one-time database migration reads.
    pub auth_file: PathBuf,
    /// `$XDG_DATA_HOME/skybox/agent/opencode/credentials` mounted read-only
    /// at `$HOME/.local/share/opencode/credentials`. Mounting the directory
    /// (not the single file) keeps host-side atomic replacement of the
    /// snapshot visible inside already-running session containers.
    pub credentials_dir: PathBuf,
    /// `$XDG_DATA_HOME/skybox/agent/opencode/credentials/credentials.json`;
    /// the shared OpenCode V2 `auth export` snapshot. Created on the first
    /// credential export (absence means "not initialized yet").
    pub credentials_file: PathBuf,
}

impl AgentLayer {
    pub fn for_paths(paths: &Paths) -> Self {
        let dir = paths.agent_dir();
        let config_dir = dir.join("config/opencode");
        let agents_md = config_dir.join("AGENTS.md");
        let auth_file = dir.join("opencode/auth.json");
        let credentials_dir = dir.join("opencode/credentials");
        let credentials_file = credentials_dir.join("credentials.json");
        Self {
            dir,
            config_dir,
            agents_md,
            auth_file,
            credentials_dir,
            credentials_file,
        }
    }

    /// Create the shared layout if missing. Existing config/auth/AGENTS.md is
    /// never overwritten; symlinks are rejected so a session mount cannot
    /// silently follow into another host path.
    pub fn initialize(&self) -> Result<(), String> {
        ensure_private_dir(&self.dir)?;
        ensure_private_dir(&self.dir.join("config"))?;
        ensure_private_dir(&self.config_dir)?;
        ensure_private_dir(&self.dir.join("opencode"))?;

        let opencode_json = self.config_dir.join("opencode.json");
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
            &self.agents_md,
            "# Global agent instructions\n\n\
             Edit this file on the host; it is mounted read-only into every skybox session.\n",
        )?;
        ensure_private_file(&self.auth_file, "{}\n")?;
        ensure_private_dir(&self.credentials_dir)?;

        // Reject symlinked files even when they already exist.
        for path in [&opencode_json, &self.agents_md, &self.auth_file] {
            let metadata = fs::symlink_metadata(path)
                .map_err(|error| format!("could not stat {}: {error}", path.display()))?;
            if metadata.file_type().is_symlink() {
                return Err(format!("{} must not be a symlink", path.display()));
            }
        }
        // The V2 credential snapshot starts absent: absence means it has not
        // been initialized yet, so existing per-session credentials can seed
        // it, while a present snapshot (including `[]`) is authoritative.
        match fs::symlink_metadata(&self.credentials_file) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Err(format!(
                        "{} must not be a symlink",
                        self.credentials_file.display()
                    ));
                }
                if !metadata.is_file() {
                    return Err(format!(
                        "{} is not a regular file",
                        self.credentials_file.display()
                    ));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "could not stat {}: {error}",
                    self.credentials_file.display()
                ));
            }
        }
        Ok(())
    }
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
        assert!(!layer.credentials_file.exists());
        assert_eq!(
            fs::metadata(&layer.credentials_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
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
        fs::write(
            &layer.credentials_file,
            "[{\"id\":\"cred_1\",\"integrationID\":\"anthropic\"}]\n",
        )
        .unwrap();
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
            fs::read_to_string(&layer.credentials_file).unwrap(),
            "[{\"id\":\"cred_1\",\"integrationID\":\"anthropic\"}]\n"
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

        fs::remove_file(&layer.auth_file).unwrap();
        fs::write(&layer.auth_file, "{}\n").unwrap();
        symlink(&elsewhere, &layer.credentials_file).unwrap();
        let error = layer.initialize().unwrap_err();
        assert!(error.contains("symlink"), "{error}");
        assert!(error.contains("credentials.json"), "{error}");

        fs::remove_file(&layer.credentials_file).unwrap();
        fs::remove_dir(&layer.credentials_dir).unwrap();
        let elsewhere_dir = temp.path().join("elsewhere-dir");
        fs::create_dir(&elsewhere_dir).unwrap();
        symlink(&elsewhere_dir, &layer.credentials_dir).unwrap();
        let error = layer.initialize().unwrap_err();
        assert!(error.contains("symlink"), "{error}");
        assert!(error.contains("credentials"), "{error}");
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
