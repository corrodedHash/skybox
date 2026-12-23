//! Read-only image definition descriptor passed to sessions in `SKYBOX_IMAGE`.

use serde_json::{json, Value};

use super::{
    bounded_nonempty, check_fields, required_string, validate_absolute_field, validate_digest,
    MAX_CONTAINERFILE_BYTES, MAX_IMAGE_NAME_BYTES, MAX_IMAGE_REFERENCE_BYTES,
};

/// Environment variable carrying the session image definition descriptor.
pub const IMAGE_ENV: &str = "SKYBOX_IMAGE";
/// Schema version of the image descriptor passed in [`IMAGE_ENV`].
pub const IMAGE_DESCRIPTOR_VERSION: u64 = 1;
/// Bound on the serialized descriptor so its `--env` argv string stays safely
/// below Linux's per-argument `MAX_ARG_STRLEN` (~128 KiB).
pub const MAX_IMAGE_DESCRIPTOR_BYTES: usize = 96 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageKind {
    Builtin,
    Containerfile,
    Prebuilt,
}

impl ImageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Containerfile => "containerfile",
            Self::Prebuilt => "prebuilt",
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "builtin" => Ok(Self::Builtin),
            "containerfile" => Ok(Self::Containerfile),
            "prebuilt" => Ok(Self::Prebuilt),
            other => Err(format!("unknown image kind `{other}`")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerfileRole {
    Base,
    Image,
}

impl ContainerfileRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Image => "image",
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "base" => Ok(Self::Base),
            "image" => Ok(Self::Image),
            other => Err(format!("unknown containerfile role `{other}`")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageContainerfile {
    pub role: ContainerfileRole,
    pub profile: Option<String>,
    pub path: String,
    /// Inline content, or `None` when the definition exceeded the bound.
    pub content: Option<String>,
    pub editable: bool,
}

/// Read-only snapshot of the image definition passed in [`IMAGE_ENV`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageDescriptor {
    pub name: String,
    pub reference: String,
    pub kind: ImageKind,
    pub context: Option<String>,
    pub containerfiles: Vec<ImageContainerfile>,
    pub digest: String,
    pub suggestion_path: Option<String>,
}

impl ImageDescriptor {
    /// Path of the single editable top-level Containerfile, if any.
    pub fn editable_path(&self) -> Option<&str> {
        self.containerfiles
            .iter()
            .find(|entry| entry.editable)
            .map(|entry| entry.path.as_str())
    }
}


/// Serialize an image descriptor for [`IMAGE_ENV`] or `skybox://containerfile`.
pub fn image_descriptor_to_json(descriptor: &ImageDescriptor) -> Value {
    let containerfiles: Vec<Value> = descriptor
        .containerfiles
        .iter()
        .map(|entry| {
            let mut object = serde_json::Map::new();
            object.insert("role".to_owned(), json!(entry.role.as_str()));
            if let Some(profile) = &entry.profile {
                object.insert("profile".to_owned(), json!(profile));
            }
            object.insert("path".to_owned(), json!(entry.path));
            object.insert(
                "content".to_owned(),
                entry
                    .content
                    .as_deref()
                    .map_or(Value::Null, |text| Value::String(text.to_owned())),
            );
            object.insert("editable".to_owned(), json!(entry.editable));
            Value::Object(object)
        })
        .collect();
    json!({
        "version": IMAGE_DESCRIPTOR_VERSION,
        "name": descriptor.name,
        "reference": descriptor.reference,
        "kind": descriptor.kind.as_str(),
        "context": descriptor.context.as_deref(),
        "containerfiles": containerfiles,
        "digest": descriptor.digest,
        "suggestion_path": descriptor.suggestion_path.as_deref(),
    })
}

pub fn format_image_descriptor(descriptor: &ImageDescriptor) -> String {
    image_descriptor_to_json(descriptor).to_string()
}

/// Parse and strictly validate a launcher-provided image descriptor.
pub fn parse_image_descriptor(text: &str) -> Result<ImageDescriptor, String> {
    if text.len() > MAX_IMAGE_DESCRIPTOR_BYTES {
        return Err(format!(
            "image descriptor exceeds {MAX_IMAGE_DESCRIPTOR_BYTES} bytes"
        ));
    }
    let value: Value =
        serde_json::from_str(text).map_err(|error| format!("invalid JSON: {error}"))?;
    let Some(object) = value.as_object() else {
        return Err("expected a JSON object".to_owned());
    };
    check_fields(
        object,
        &[
            "version",
            "name",
            "reference",
            "kind",
            "context",
            "containerfiles",
            "digest",
            "suggestion_path",
        ],
        "image descriptor",
    )?;
    let version = object
        .get("version")
        .and_then(Value::as_u64)
        .ok_or_else(|| "image descriptor is missing numeric field `version`".to_owned())?;
    if version != IMAGE_DESCRIPTOR_VERSION {
        return Err(format!(
            "unsupported image descriptor version {version} (expected {IMAGE_DESCRIPTOR_VERSION})"
        ));
    }
    let name = bounded_nonempty(
        &required_string(object, "name", "image descriptor")?,
        "`name`",
        MAX_IMAGE_NAME_BYTES,
    )?;
    let reference = bounded_nonempty(
        &required_string(object, "reference", "image descriptor")?,
        "`reference`",
        MAX_IMAGE_REFERENCE_BYTES,
    )?;
    let kind = ImageKind::parse(&required_string(object, "kind", "image descriptor")?)?;
    let context = match object.get("context") {
        Some(Value::Null) => None,
        Some(Value::String(value)) => Some(validate_absolute_field(value, "`context`")?),
        Some(_) => return Err("`context` must be a string or null".to_owned()),
        None => return Err("image descriptor is missing field `context`".to_owned()),
    };
    let Some(files) = object.get("containerfiles").and_then(Value::as_array) else {
        return Err("image descriptor is missing array field `containerfiles`".to_owned());
    };
    let mut containerfiles = Vec::with_capacity(files.len());
    for (index, file) in files.iter().enumerate() {
        let Some(entry) = file.as_object() else {
            return Err(format!("containerfiles[{index}] must be an object"));
        };
        let role = ContainerfileRole::parse(&required_string(
            entry,
            "role",
            &format!("containerfiles[{index}]"),
        )?)?;
        let mut allowed = vec!["role", "path", "content", "editable"];
        if role == ContainerfileRole::Base {
            allowed.push("profile");
        }
        check_fields(entry, &allowed, &format!("containerfiles[{index}]"))?;
        let profile = if role == ContainerfileRole::Base {
            Some(bounded_nonempty(
                &required_string(entry, "profile", &format!("containerfiles[{index}]"))?,
                "`profile`",
                MAX_IMAGE_NAME_BYTES,
            )?)
        } else {
            None
        };
        let path = validate_absolute_field(
            &required_string(entry, "path", &format!("containerfiles[{index}]"))?,
            &format!("containerfiles[{index}].path"),
        )?;
        let content = match entry.get("content") {
            Some(Value::Null) => None,
            Some(Value::String(text)) => {
                if text.len() > MAX_CONTAINERFILE_BYTES {
                    return Err(format!(
                        "containerfiles[{index}].content exceeds {MAX_CONTAINERFILE_BYTES} bytes"
                    ));
                }
                Some(text.clone())
            }
            Some(_) => {
                return Err(format!(
                    "containerfiles[{index}].content must be a string or null"
                ))
            }
            None => {
                return Err(format!(
                    "containerfiles[{index}] is missing field `content`"
                ))
            }
        };
        let editable = entry
            .get("editable")
            .and_then(Value::as_bool)
            .ok_or_else(|| format!("containerfiles[{index}] is missing boolean field `editable`"))?;
        containerfiles.push(ImageContainerfile {
            role,
            profile,
            path,
            content,
            editable,
        });
    }
    match kind {
        ImageKind::Prebuilt => {
            if context.is_some() {
                return Err("prebuilt image descriptor must have null `context`".to_owned());
            }
            if !containerfiles.is_empty() {
                return Err(
                    "prebuilt image descriptor must have an empty `containerfiles` list"
                        .to_owned(),
                );
            }
        }
        ImageKind::Builtin | ImageKind::Containerfile => {
            if context.is_none() {
                return Err("local image descriptor must have a `context` path".to_owned());
            }
            let editable_count = containerfiles.iter().filter(|entry| entry.editable).count();
            if editable_count != 1 {
                return Err(format!(
                    "image descriptor must have exactly one editable containerfile, found {editable_count}"
                ));
            }
            match containerfiles.as_slice() {
                [image]
                    if image.role == ContainerfileRole::Image
                        && image.editable
                        && image.profile.is_none() => {}
                [base, image]
                    if base.role == ContainerfileRole::Base
                        && !base.editable
                        && base.profile.is_some()
                        && image.role == ContainerfileRole::Image
                        && image.editable
                        && image.profile.is_none() => {}
                _ => {
                    return Err(
                        "image descriptor containerfiles must be one editable `image` entry, optionally preceded by a non-editable `base` entry with a profile"
                            .to_owned(),
                    )
                }
            }
        }
    }
    let digest = validate_digest(&required_string(object, "digest", "image descriptor")?)?;
    let suggestion_path = match object.get("suggestion_path") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => {
            Some(validate_absolute_field(value, "`suggestion_path`")?)
        }
        Some(_) => return Err("`suggestion_path` must be a string or null".to_owned()),
    };
    Ok(ImageDescriptor {
        name,
        reference,
        kind,
        context,
        containerfiles,
        digest,
        suggestion_path,
    })
}


#[cfg(test)]
mod tests;
