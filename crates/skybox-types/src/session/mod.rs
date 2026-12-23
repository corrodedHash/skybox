//! Shared names and pure formats for launcher-provided session data.
//!
//! The launcher passes the export descriptor through [`EXPORTS_ENV`], the
//! image descriptor through [`image::IMAGE_ENV`], and configures the bridge
//! socket through [`BRIDGE_SOCKET_ENV`]; inside the container the socket is
//! fixed at [`BRIDGE_SOCKET_PATH`].

use serde_json::{json, Value};

/// Container path of the session-scoped capability bridge socket.
pub const BRIDGE_SOCKET_PATH: &str = "/run/skybox/bridge.sock";
/// Environment override for the session bridge socket path.
pub const BRIDGE_SOCKET_ENV: &str = "SKYBOX_BRIDGE_SOCKET";
/// Environment variable carrying the session export descriptor.
pub const EXPORTS_ENV: &str = "SKYBOX_EXPORTS";
/// Record schema version written by `skybox` and read by `skybox-bridge`.
pub const RECORD_VERSION: u64 = 1;

pub mod image;
pub mod suggestion;
pub use image::*;
pub use suggestion::*;

/// Bounded inline Containerfile content per descriptor entry. Chosen so a
/// two-entry descriptor with worst-case JSON escaping still fits safely below
/// Linux `MAX_ARG_STRLEN` when passed in the `SKYBOX_IMAGE` argv/env value.
pub const MAX_CONTAINERFILE_BYTES: usize = 4 * 1024;
/// Bounded short summary on a suggestion.
pub const MAX_SUMMARY_BYTES: usize = 1024;
pub const MAX_IMAGE_NAME_BYTES: usize = 128;
pub const MAX_IMAGE_REFERENCE_BYTES: usize = 4096;
pub const MAX_PATH_BYTES: usize = 4096;

/// One exported project as listed in `skybox://exports`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportEntry {
    pub name: String,
    pub path: String,
    pub source: String,
}

/// The JSON object passed to sessions through [`EXPORTS_ENV`].
pub fn exports_descriptor(entries: &[ExportEntry]) -> Value {
    let exports: Vec<Value> = entries
        .iter()
        .map(|entry| {
            json!({
                "name": entry.name,
                "path": entry.path,
                "source": entry.source,
            })
        })
        .collect();
    json!({"exports": exports})
}

/// Parse the launcher-provided export descriptor strictly.
pub fn parse_exports_descriptor(text: &str) -> Result<Vec<ExportEntry>, String> {
    let value: Value =
        serde_json::from_str(text).map_err(|error| format!("invalid JSON: {error}"))?;
    let Some(object) = value.as_object() else {
        return Err("expected a JSON object".to_owned());
    };
    let Some(exports) = object.get("exports").and_then(Value::as_array) else {
        return Err("missing array field `exports`".to_owned());
    };
    let mut entries = Vec::with_capacity(exports.len());
    for (index, export) in exports.iter().enumerate() {
        let Some(export) = export.as_object() else {
            return Err(format!("export {index} is not an object"));
        };
        let field = |name: &str| -> Result<String, String> {
            export
                .get(name)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| format!("export {index} is missing string field `{name}`"))
        };
        entries.push(ExportEntry {
            name: field("name")?,
            path: field("path")?,
            source: field("source")?,
        });
    }
    Ok(entries)
}


pub(super) fn check_fields(
    object: &serde_json::Map<String, Value>,
    allowed: &[&str],
    label: &str,
) -> Result<(), String> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("{label} has unknown field `{key}`"));
        }
    }
    Ok(())
}

pub(super) fn required_string(
    object: &serde_json::Map<String, Value>,
    field: &str,
    label: &str,
) -> Result<String, String> {
    object
        .get(field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("{label} is missing string field `{field}`"))
}

pub(super) fn bounded_nonempty(value: &str, label: &str, max: usize) -> Result<String, String> {
    if value.is_empty() {
        return Err(format!("{label} must not be empty"));
    }
    if value.len() > max {
        return Err(format!("{label} exceeds {max} bytes"));
    }
    Ok(value.to_owned())
}

pub(super) fn validate_absolute_field(value: &str, label: &str) -> Result<String, String> {
    bounded_nonempty(value, label, MAX_PATH_BYTES)?;
    if !value.starts_with('/') {
        return Err(format!("{label} must be an absolute path"));
    }
    if value.split('/').any(|component| component == "..") {
        return Err(format!("{label} must not contain `..`"));
    }
    Ok(value.to_owned())
}

pub(super) fn validate_digest(value: &str) -> Result<String, String> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("`digest` must be a 64-character lowercase SHA-256 hex string".to_owned());
    }
    Ok(value.to_owned())
}

pub(super) fn validate_containerfile_content(value: &str) -> Result<String, String> {
    if value.len() > MAX_CONTAINERFILE_BYTES {
        return Err(format!(
            "Containerfile exceeds {MAX_CONTAINERFILE_BYTES} bytes"
        ));
    }
    if value.trim().is_empty() {
        return Err("Containerfile must not be empty".to_owned());
    }
    Ok(value.to_owned())
}

pub(super) fn validate_summary(value: &str) -> Result<String, String> {
    if value.len() > MAX_SUMMARY_BYTES {
        return Err(format!("summary exceeds {MAX_SUMMARY_BYTES} bytes"));
    }
    if value.trim().is_empty() {
        return Err("summary must not be empty".to_owned());
    }
    Ok(value.to_owned())
}


#[cfg(test)]
mod tests;
