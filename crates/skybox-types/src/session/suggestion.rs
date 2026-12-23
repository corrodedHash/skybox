//! Pending Containerfile suggestion schema, validation, and local MCP tool.

use serde_json::{json, Value};

use super::image::{ImageDescriptor, ImageKind};
use super::{
    bounded_nonempty, check_fields, required_string, validate_absolute_field,
    validate_containerfile_content, validate_digest, validate_summary, MAX_CONTAINERFILE_BYTES,
    MAX_IMAGE_NAME_BYTES, MAX_IMAGE_REFERENCE_BYTES, MAX_SUMMARY_BYTES,
};

/// Schema version of a pending Containerfile suggestion.
pub const SUGGESTION_VERSION: u64 = 1;
/// Session data subdirectory holding pending Containerfile suggestions.
pub const SUGGESTION_DIR_NAME: &str = "suggestions";
/// Pending suggestion file name inside [`SUGGESTION_DIR_NAME`].
pub const SUGGESTION_FILE_NAME: &str = "containerfile.json";
/// Local MCP tool that records a pending Containerfile suggestion.
pub const SUGGEST_CONTAINERFILE_TOOL: &str = "suggest_containerfile";
/// Bounded serialized suggestion file size (JSON escaping included).
pub const MAX_SUGGESTION_BYTES: usize = MAX_CONTAINERFILE_BYTES * 6 + 64 * 1024;

/// Target identity a suggestion was recorded against.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuggestionTarget {
    pub name: String,
    pub reference: String,
    pub kind: ImageKind,
    pub source: Option<String>,
}

/// Pending top-level Containerfile proposal in session data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerfileSuggestion {
    pub target: SuggestionTarget,
    pub digest: String,
    pub summary: String,
    pub containerfile: String,
}

/// Validate a suggestion payload independently of its JSON encoding.
pub fn validate_containerfile_suggestion(
    suggestion: &ContainerfileSuggestion,
) -> Result<(), String> {
    bounded_nonempty(
        &suggestion.target.name,
        "`target.name`",
        MAX_IMAGE_NAME_BYTES,
    )?;
    bounded_nonempty(
        &suggestion.target.reference,
        "`target.reference`",
        MAX_IMAGE_REFERENCE_BYTES,
    )?;
    match (&suggestion.target.kind, &suggestion.target.source) {
        (ImageKind::Prebuilt, None) => {}
        (ImageKind::Prebuilt, Some(_)) => {
            return Err("prebuilt suggestion target must have null `source`".to_owned())
        }
        (_, Some(source)) => {
            validate_absolute_field(source, "`target.source`")?;
        }
        (_, None) => {
            return Err("local suggestion target must have a `source` path".to_owned())
        }
    }
    validate_digest(&suggestion.digest)?;
    validate_summary(&suggestion.summary)?;
    validate_containerfile_content(&suggestion.containerfile)?;
    Ok(())
}

pub fn containerfile_suggestion_to_json(suggestion: &ContainerfileSuggestion) -> Value {
    json!({
        "version": SUGGESTION_VERSION,
        "target": {
            "name": suggestion.target.name,
            "reference": suggestion.target.reference,
            "kind": suggestion.target.kind.as_str(),
            "source": suggestion.target.source.as_deref(),
        },
        "digest": suggestion.digest,
        "summary": suggestion.summary,
        "containerfile": suggestion.containerfile,
    })
}

pub fn format_containerfile_suggestion(suggestion: &ContainerfileSuggestion) -> String {
    containerfile_suggestion_to_json(suggestion).to_string()
}

/// Build and validate a suggestion from the descriptor the agent saw.
pub fn containerfile_suggestion_from_descriptor(
    descriptor: &ImageDescriptor,
    containerfile: impl Into<String>,
    summary: impl Into<String>,
) -> Result<ContainerfileSuggestion, String> {
    let suggestion = ContainerfileSuggestion {
        target: SuggestionTarget {
            name: descriptor.name.clone(),
            reference: descriptor.reference.clone(),
            kind: descriptor.kind,
            source: descriptor.editable_path().map(str::to_owned),
        },
        digest: descriptor.digest.clone(),
        summary: summary.into(),
        containerfile: containerfile.into(),
    };
    validate_containerfile_suggestion(&suggestion)?;
    Ok(suggestion)
}

/// Parse and strictly validate a pending suggestion file.
pub fn parse_containerfile_suggestion(
    text: &str,
) -> Result<ContainerfileSuggestion, String> {
    let value: Value =
        serde_json::from_str(text).map_err(|error| format!("invalid JSON: {error}"))?;
    let Some(object) = value.as_object() else {
        return Err("expected a JSON object".to_owned());
    };
    check_fields(
        object,
        &["version", "target", "digest", "summary", "containerfile"],
        "Containerfile suggestion",
    )?;
    let version = object
        .get("version")
        .and_then(Value::as_u64)
        .ok_or_else(|| "suggestion is missing numeric field `version`".to_owned())?;
    if version != SUGGESTION_VERSION {
        return Err(format!(
            "unsupported suggestion version {version} (expected {SUGGESTION_VERSION})"
        ));
    }
    let Some(target) = object.get("target").and_then(Value::as_object) else {
        return Err("suggestion is missing object field `target`".to_owned());
    };
    check_fields(
        target,
        &["name", "reference", "kind", "source"],
        "suggestion target",
    )?;
    let kind = ImageKind::parse(&required_string(target, "kind", "suggestion target")?)?;
    let source = match target.get("source") {
        Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => return Err("suggestion target `source` must be a string or null".to_owned()),
        None => return Err("suggestion target is missing field `source`".to_owned()),
    };
    let suggestion = ContainerfileSuggestion {
        target: SuggestionTarget {
            name: required_string(target, "name", "suggestion target")?,
            reference: required_string(target, "reference", "suggestion target")?,
            kind,
            source,
        },
        digest: required_string(object, "digest", "suggestion")?,
        summary: required_string(object, "summary", "suggestion")?,
        containerfile: required_string(object, "containerfile", "suggestion")?,
    };
    validate_containerfile_suggestion(&suggestion)?;
    Ok(suggestion)
}

/// MCP input schema for the local suggestion tool.
pub fn suggest_containerfile_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "containerfile": {
                "type": "string",
                "description": "Complete proposed top-level Containerfile content. Base-profile Containerfiles are read-only and cannot be proposed for editing.",
                "maxLength": MAX_CONTAINERFILE_BYTES,
            },
            "summary": {
                "type": "string",
                "description": "Short summary of the proposed change for the human reviewer.",
                "maxLength": MAX_SUMMARY_BYTES,
            },
        },
        "required": ["containerfile", "summary"],
        "additionalProperties": false,
    })
}

/// MCP tool descriptor for the local suggestion tool (not a bridge verb).
pub fn suggest_containerfile_tool_json() -> Value {
    json!({
        "name": SUGGEST_CONTAINERFILE_TOOL,
        "description": concat!(
            "Record a complete proposed top-level Containerfile and a short summary ",
            "for human review in this session's data directory. This local tool ",
            "needs no bridge or credential and never modifies host image configuration, ",
            "base profiles, or project files. A human must review it on the host with ",
            "`skybox image diff` and apply it with `skybox image approve`; the next ",
            "launch rebuilds the image and recreates the session container if needed. ",
            "When this container has no known session, the tool returns an error and ",
            "writes nothing."
        ),
        "inputSchema": suggest_containerfile_schema(),
        "annotations": {
            "title": "Suggest a Containerfile change",
            "readOnlyHint": false,
            "destructiveHint": false,
            "idempotentHint": false,
            "openWorldHint": false,
        },
    })
}

#[cfg(test)]
mod tests;
