//! Local `suggest_containerfile` tool and session-data path handling.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use serde_json::{json, Value};
use skybox_types::session::{self, ContainerfileSuggestion};

use crate::image::ImageSource;

fn validate_suggestion_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err(format!(
            "session suggestion path {} must be absolute",
            path.display()
        ));
    }
    if path.file_name().and_then(|name| name.to_str()) != Some(session::SUGGESTION_FILE_NAME) {
        return Err(format!(
            "session suggestion path {} must name {}",
            path.display(),
            session::SUGGESTION_FILE_NAME
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("session suggestion path {} has no parent", path.display()))?;
    if parent.file_name().and_then(|name| name.to_str()) != Some(session::SUGGESTION_DIR_NAME) {
        return Err(format!(
            "session suggestion path {} must be inside the session's `{}` directory",
            path.display(),
            session::SUGGESTION_DIR_NAME
        ));
    }
    let parent_metadata = fs::symlink_metadata(parent).map_err(|error| {
        format!(
            "session suggestion directory {} is unavailable: {error}",
            parent.display()
        )
    })?;
    if parent_metadata.file_type().is_symlink() {
        return Err(format!(
            "session suggestion directory {} must not be a symlink",
            parent.display()
        ));
    }
    if !parent_metadata.is_dir() {
        return Err(format!(
            "session suggestion directory {} is not a directory",
            parent.display()
        ));
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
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
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("could not stat {}: {error}", path.display())),
    }
    Ok(())
}

fn write_suggestion_file(
    path: &Path,
    suggestion: &ContainerfileSuggestion,
) -> Result<(), String> {
    validate_suggestion_path(path)?;
    let mut text = session::format_containerfile_suggestion(suggestion);
    text.push('\n');
    if text.len() > session::MAX_SUGGESTION_BYTES {
        return Err(format!(
            "suggestion file would exceed {} bytes",
            session::MAX_SUGGESTION_BYTES
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("session suggestion path {} has no parent", path.display()))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("session suggestion path {} has no UTF-8 name", path.display()))?;
    let temporary = parent.join(format!(".{file_name}.skybox-tmp-{}", std::process::id()));
    match fs::symlink_metadata(&temporary) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(format!("{} must not be a symlink", temporary.display()))
        }
        Ok(metadata) if metadata.is_file() => {
            fs::remove_file(&temporary).map_err(|error| {
                format!("could not remove stale {}: {error}", temporary.display())
            })?;
        }
        Ok(_) => {
            return Err(format!(
                "{} is not a regular file",
                temporary.display()
            ))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!("could not stat {}: {error}", temporary.display()))
        }
    }
    let write = || -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600))
    };
    if let Err(error) = write() {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "could not write pending suggestion {}: {error}",
            path.display()
        ));
    }
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "could not publish pending suggestion {}: {error}",
            path.display()
        ));
    }
    Ok(())
}

pub(crate) fn suggest_containerfile(arguments: &Value, image: &ImageSource) -> Result<Value, String> {
    let descriptor = image.descriptor()?;
    let Some(object) = arguments.as_object() else {
        return Err("arguments must be an object".to_owned());
    };
    for key in object.keys() {
        if !matches!(key.as_str(), "containerfile" | "summary") {
            return Err(format!("unexpected argument `{key}`"));
        }
    }
    let Some(containerfile) = object.get("containerfile").and_then(Value::as_str) else {
        return Err("missing string argument `containerfile`".to_owned());
    };
    let Some(summary) = object.get("summary").and_then(Value::as_str) else {
        return Err("missing string argument `summary`".to_owned());
    };
    let suggestion =
        session::containerfile_suggestion_from_descriptor(&descriptor, containerfile, summary)?;
    let Some(suggestion_path) = descriptor.suggestion_path.as_deref() else {
        return Err(
            "suggestions are unavailable in this container because it has no known skybox session"
                .to_owned(),
        );
    };
    write_suggestion_file(Path::new(suggestion_path), &suggestion)?;
    let suggestion_json = session::containerfile_suggestion_to_json(&suggestion);
    Ok(json!({
        "status": "pending_human_approval",
        "message": concat!(
            "Suggestion recorded in this session's data directory; host image configuration ",
            "is unchanged. A human must review it with `skybox image diff` and apply it with ",
            "`skybox image approve` (or discard it with `skybox image reject`) on the host. ",
            "Approval does not build or start anything; the next `skybox` launch rebuilds the ",
            "image and recreates the container if needed."
        ),
        "target": suggestion_json["target"].clone(),
        "summary": suggestion.summary,
        "digest": suggestion.digest,
    }))
}

pub(crate) fn local_tool_success(payload: &Value) -> Value {
    json!({
        "content": [{"type": "text", "text": payload.to_string()}],
        "isError": false,
    })
}

#[cfg(test)]
mod tests;
