//! Reading and validated atomic persistence for
//! `$XDG_CONFIG_HOME/skybox/config.json`.
//!
//! Reading an existing document is separate from resolving a write target:
//! `get` only reads and validates, while updates resolve symlinks, preserve the
//! existing mode, create missing directories, and replace the file atomically.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::atomic::{write_atomic, AtomicWrite, AtomicWriteError};
use crate::config::Config;
use crate::paths::Paths;

pub struct ConfigDocument {
    pub value: Value,
    pub config: Config,
}

pub fn load_document(paths: &Paths) -> Result<ConfigDocument, String> {
    let path = paths.config_file();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => "{}".to_owned(),
        Err(error) => {
            return Err(format!(
                "could not read skybox config {}: {error}",
                path.display()
            ))
        }
    };
    let value: Value = serde_json::from_str(&text).map_err(|error| {
        format!(
            "invalid skybox config {}: invalid JSON: {error}",
            path.display()
        )
    })?;
    let config = Config::parse_for_paths(&text, paths)
        .map_err(|error| format!("invalid skybox config {}: {error}", path.display()))?;
    Ok(ConfigDocument { value, config })
}

pub fn write_document(paths: &Paths, document: &Value) -> Result<(), String> {
    let path = paths.config_file();
    let text = serde_json::to_string_pretty(document)
        .map_err(|error| format!("could not serialize skybox config: {error}"))?;
    let text = format!("{text}\n");
    Config::parse_for_paths(&text, paths).map_err(|error| {
        format!(
            "refusing to update skybox config {}: {error}",
            path.display()
        )
    })?;
    let (target, mode) = resolve_write_target(&path)?;
    write_atomic(AtomicWrite {
        target: &target,
        contents: text.as_bytes(),
        mode: mode.unwrap_or(0o644),
        create_parents: true,
    })
    .map_err(|error| match error {
        AtomicWriteError::TempSymlink(temporary) => {
            format!("{} must not be a symlink", temporary.display())
        }
        AtomicWriteError::Write(error) | AtomicWriteError::Publish(error) => {
            format!(
                "could not write skybox config {}: {error}",
                target.display()
            )
        }
    })
}

fn resolve_write_target(path: &Path) -> Result<(PathBuf, Option<u32>), String> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok((path.to_path_buf(), None)),
        Err(error) => Err(format!(
            "could not inspect skybox config {}: {error}",
            path.display()
        )),
        Ok(metadata) => {
            let file_metadata = if metadata.file_type().is_symlink() {
                fs::metadata(path).map_err(|error| {
                    format!(
                        "could not resolve skybox config symlink {}: {error}",
                        path.display()
                    )
                })?
            } else {
                metadata
            };
            if !file_metadata.is_file() {
                return Err(format!(
                    "skybox config {} is not a regular file — refusing to replace it",
                    path.display()
                ));
            }
            let target = fs::canonicalize(path).map_err(|error| {
                format!(
                    "could not resolve skybox config {}: {error}",
                    path.display()
                )
            })?;
            let mode = Some(file_metadata.permissions().mode() & 0o777);
            Ok((target, mode))
        }
    }
}
