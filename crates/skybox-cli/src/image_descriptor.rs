//! Read-only image definition snapshot construction for `SKYBOX_IMAGE`.

use std::fs;
use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};
use skybox_types::session::{
    format_image_descriptor, ContainerfileRole, ImageContainerfile, ImageDescriptor, ImageKind,
    MAX_CONTAINERFILE_BYTES, MAX_IMAGE_DESCRIPTOR_BYTES,
};

use crate::config::Config;
use crate::images::{ImageDefinition, ImagePlan};

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("could not read {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn path_string(path: &Path, label: &str) -> Result<String, String> {
    let text = path
        .to_str()
        .ok_or_else(|| format!("{label} {} is not valid UTF-8", path.display()))?;
    if !text.starts_with('/') {
        return Err(format!(
            "{label} {} must be an absolute path",
            path.display()
        ));
    }
    Ok(text.to_owned())
}

/// Read one Containerfile through the shared bounded-content path. Content is
/// omitted when the file exceeds [`MAX_CONTAINERFILE_BYTES`]; an optional
/// digest always covers the full file.
fn containerfile_snapshot(
    path: &Path,
    include_digest: bool,
) -> Result<(Option<String>, Option<String>), String> {
    let metadata = fs::metadata(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    if metadata.len() <= MAX_CONTAINERFILE_BYTES as u64 {
        let bytes = fs::read(path)
            .map_err(|error| format!("could not read {}: {error}", path.display()))?;
        if bytes.len() <= MAX_CONTAINERFILE_BYTES {
            let digest = include_digest.then(|| sha256_hex(&bytes));
            let content = String::from_utf8(bytes)
                .map_err(|_| format!("Containerfile {} is not valid UTF-8", path.display()))?;
            return Ok((Some(content), digest));
        }
    }
    let digest = if include_digest {
        Some(sha256_file(path)?)
    } else {
        None
    };
    Ok((None, digest))
}

pub fn image_kind(config: &Config, name: &str) -> Result<ImageKind, String> {
    match config.image_definition(name) {
        Some(ImageDefinition::BuiltinDefault) => Ok(ImageKind::Builtin),
        Some(ImageDefinition::Containerfile { .. }) => Ok(ImageKind::Containerfile),
        Some(ImageDefinition::Prebuilt { .. }) => Ok(ImageKind::Prebuilt),
        None => Err(format!("unknown image `{name}`")),
    }
}

fn fit_descriptor(mut descriptor: ImageDescriptor) -> Result<ImageDescriptor, String> {
    if format_image_descriptor(&descriptor).len() <= MAX_IMAGE_DESCRIPTOR_BYTES {
        return Ok(descriptor);
    }
    for index in 0..descriptor.containerfiles.len() {
        descriptor.containerfiles[index].content = None;
        if format_image_descriptor(&descriptor).len() <= MAX_IMAGE_DESCRIPTOR_BYTES {
            return Ok(descriptor);
        }
    }
    if format_image_descriptor(&descriptor).len() > MAX_IMAGE_DESCRIPTOR_BYTES {
        return Err(format!(
            "image descriptor exceeds {MAX_IMAGE_DESCRIPTOR_BYTES} bytes even without inline Containerfile content"
        ));
    }
    Ok(descriptor)
}

/// Build the read-only image definition snapshot from a planned image without
/// touching Podman or session state. Content that would exceed the descriptor
/// budget is omitted (`None`) while the snapshot digest still covers the file.
pub fn describe_image(
    config: &Config,
    name: &str,
    plan: &ImagePlan,
    suggestion_path: Option<&Path>,
) -> Result<ImageDescriptor, String> {
    let kind = image_kind(config, name)?;
    let suggestion_path = match suggestion_path {
        Some(path) => Some(path_string(path, "suggestion path")?),
        None => None,
    };
    let descriptor = match plan {
        ImagePlan::Prebuilt { reference } => {
            if kind != ImageKind::Prebuilt {
                return Err(format!("image `{name}` plan does not match its definition"));
            }
            ImageDescriptor {
                name: name.to_owned(),
                reference: reference.clone(),
                kind,
                context: None,
                containerfiles: Vec::new(),
                digest: sha256_hex(reference.as_bytes()),
                suggestion_path,
            }
        }
        ImagePlan::LocalBuild(local) => {
            if kind == ImageKind::Prebuilt {
                return Err(format!("image `{name}` plan does not match its definition"));
            }
            let mut containerfiles =
                Vec::with_capacity(if local.base.is_some() { 2 } else { 1 });
            if let Some(base) = &local.base {
                let (content, _) = containerfile_snapshot(&base.containerfile, false)?;
                containerfiles.push(ImageContainerfile {
                    role: ContainerfileRole::Base,
                    profile: Some(base.profile.id().to_owned()),
                    path: path_string(&base.containerfile, "base Containerfile")?,
                    content,
                    editable: false,
                });
            }
            let (content, digest) = containerfile_snapshot(&local.containerfile, true)?;
            containerfiles.push(ImageContainerfile {
                role: ContainerfileRole::Image,
                profile: None,
                path: path_string(&local.containerfile, "Containerfile")?,
                content,
                editable: true,
            });
            ImageDescriptor {
                name: name.to_owned(),
                reference: local.tag.clone(),
                kind,
                context: Some(path_string(&local.context, "build context")?),
                containerfiles,
                digest: digest.expect("editable Containerfile always computes a digest"),
                suggestion_path,
            }
        }
    };
    fit_descriptor(descriptor)
}

/// Serialize the read-only image descriptor for `SKYBOX_IMAGE`.
pub fn describe_image_text(
    config: &Config,
    name: &str,
    plan: &ImagePlan,
    suggestion_path: Option<&Path>,
) -> Result<String, String> {
    describe_image(config, name, plan, suggestion_path).map(|descriptor| format_image_descriptor(&descriptor))
}

#[cfg(test)]
mod tests;
