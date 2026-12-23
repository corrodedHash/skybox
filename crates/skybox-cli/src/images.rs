//! Image definitions, discovery, planning, and local image preparation.
//!
//! Conventional images are discovered as
//! `$XDG_CONFIG_HOME/skybox/images/<name>/Containerfile` with the directory as
//! build context. Containerfile images may extend a shipped base profile by
//! declaring `# skybox-base: <profile>` in their leading comment block. Every
//! image name and path is validated before any session state or container is
//! touched.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use serde_json::Value;
use sha2::{Digest, Sha256};
use skybox_types::session::{
    ContainerfileRole, ImageContainerfile, ImageDescriptor, ImageKind, MAX_CONTAINERFILE_BYTES,
};

use crate::config::Config;
use crate::install;
use crate::paths::parse_absolute_path;

pub const BUILTIN_DEFAULT: &str = "default";
pub const BUILTIN_IMAGES: &[&str] = &[BUILTIN_DEFAULT];
const BASE_DIRECTIVE_PREFIX: &str = "skybox-base:";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageDefinition {
    /// Built-in image definition shipped by the package.
    BuiltinDefault,
    /// A prebuilt image reference pulled if absent.
    Prebuilt { reference: String },
    /// A user Containerfile built with the given context directory.
    Containerfile {
        containerfile: PathBuf,
        context: PathBuf,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BaseProfile {
    Arch1,
}

impl BaseProfile {
    const AVAILABLE: &'static str = "arch-1";

    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "arch-1" => Ok(Self::Arch1),
            _ => Err(format!(
                "unknown base profile `{value}` (available: {})",
                Self::AVAILABLE
            )),
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Arch1 => "arch-1",
        }
    }
}

/// Built-in image definitions directory from the compiled install layout;
/// `SKYBOX_IMAGES_DIR` is a test/developer override.
pub fn images_dir() -> PathBuf {
    install::env_path_override_or("SKYBOX_IMAGES_DIR", || install::layout().images_dir())
}

/// Local tag for built-in and user Containerfile images. Version-tagged so a
/// product upgrade builds a fresh image.
pub fn local_image_tag(name: &str, version: &str) -> String {
    format!("localhost/skybox/{name}:{version}")
}

/// Local tag for internal built-in base profile images. Uses a distinct
/// repository prefix from user/built-in image names.
pub fn base_image_tag(profile: &str, version: &str) -> String {
    format!("localhost/skybox-base/{profile}:{version}")
}

pub fn validate_image_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("image name must not be empty".to_owned());
    }
    if name.len() > 128 {
        return Err("image name is too long".to_owned());
    }
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return Err("image name must not be empty".to_owned());
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err(format!(
            "invalid image name `{name}`: must start with a lowercase letter or digit"
        ));
    }
    if !bytes.all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.' | b'-')
    }) {
        return Err(format!(
            "invalid image name `{name}`: use lowercase letters, digits, `.`, `_` or `-`"
        ));
    }
    Ok(())
}

/// Parse and validate one image entry from the `images` object in config.json.
pub fn parse_configured_image(name: &str, spec: &Value) -> Result<ImageDefinition, String> {
    validate_image_name(name)?;
    if BUILTIN_IMAGES.contains(&name) {
        return Err(format!(
            "image `{name}` is reserved for a built-in image; choose another name"
        ));
    }
    parse_image_definition(name, spec)
}

fn parse_image_definition(name: &str, spec: &Value) -> Result<ImageDefinition, String> {
    if let Some(reference) = spec.as_str() {
        return validate_reference(name, reference)
            .map(|reference| ImageDefinition::Prebuilt { reference });
    }
    let Some(object) = spec.as_object() else {
        return Err(format!(
            "image `{name}` must be a string reference or an object with `image` or `containerfile` and `context`"
        ));
    };
    for key in object.keys() {
        if !matches!(key.as_str(), "image" | "containerfile" | "context") {
            return Err(format!("image `{name}` has unknown field `{key}`"));
        }
    }
    let has_image = object.contains_key("image");
    let has_containerfile = object.contains_key("containerfile");
    let has_context = object.contains_key("context");
    if has_image && (has_containerfile || has_context) {
        return Err(format!(
            "image `{name}` must define either `image` or `containerfile` + `context`, not both"
        ));
    }
    if has_image {
        let Some(reference) = object.get("image").and_then(Value::as_str) else {
            return Err(format!("image `{name}`: `image` must be a string"));
        };
        return validate_reference(name, reference)
            .map(|reference| ImageDefinition::Prebuilt { reference });
    }
    if has_containerfile || has_context {
        let Some(containerfile) = object.get("containerfile").and_then(Value::as_str) else {
            return Err(format!(
                "image `{name}`: `containerfile` and `context` must both be absolute paths"
            ));
        };
        let Some(context) = object.get("context").and_then(Value::as_str) else {
            return Err(format!(
                "image `{name}`: `containerfile` and `context` must both be absolute paths"
            ));
        };
        let containerfile =
            parse_absolute_path(containerfile, &format!("image `{name}` containerfile"))?;
        let context = parse_absolute_path(context, &format!("image `{name}` context"))?;
        return containerfile_definition(name, containerfile, context);
    }
    Err(format!(
        "image `{name}` must define either `image` or `containerfile` + `context`"
    ))
}

fn containerfile_definition(
    name: &str,
    containerfile: PathBuf,
    context: PathBuf,
) -> Result<ImageDefinition, String> {
    let file_meta = fs::metadata(&containerfile).map_err(|error| {
        format!(
            "image `{name}` containerfile {} is not readable: {error}",
            containerfile.display()
        )
    })?;
    if !file_meta.is_file() {
        return Err(format!(
            "image `{name}` containerfile {} is not a regular file",
            containerfile.display()
        ));
    }
    let context_meta = fs::metadata(&context).map_err(|error| {
        format!(
            "image `{name}` context {} is not accessible: {error}",
            context.display()
        )
    })?;
    if !context_meta.is_dir() {
        return Err(format!(
            "image `{name}` context {} is not a directory",
            context.display()
        ));
    }
    Ok(ImageDefinition::Containerfile {
        containerfile,
        context,
    })
}

fn validate_reference(name: &str, reference: &str) -> Result<String, String> {
    let reference = reference.trim();
    if reference.is_empty() {
        return Err(format!("image `{name}` has an empty image reference"));
    }
    if reference.starts_with('-') {
        return Err(format!(
            "image `{name}` reference `{reference}` must not start with `-`"
        ));
    }
    if reference
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(format!(
            "image `{name}` reference `{reference}` must not contain whitespace or control characters"
        ));
    }
    Ok(reference.to_owned())
}

/// Read the optional `# skybox-base: <profile>` directive from a
/// Containerfile's leading comment block.
pub fn containerfile_base_profile(containerfile: &Path) -> Result<Option<BaseProfile>, String> {
    let text = fs::read_to_string(containerfile).map_err(|error| {
        format!(
            "could not read Containerfile {}: {error}",
            containerfile.display()
        )
    })?;
    parse_base_profile_directive(&text)
        .map_err(|error| format!("Containerfile {}: {error}", containerfile.display()))
}

/// Parse only the leading block of blank/comment lines. Directives after the
/// first non-comment instruction are treated as ordinary comments.
pub fn parse_base_profile_directive(text: &str) -> Result<Option<BaseProfile>, String> {
    let mut profile = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(comment) = trimmed.strip_prefix('#') else {
            break;
        };
        let body = comment.trim();
        let Some(value) = body.strip_prefix(BASE_DIRECTIVE_PREFIX) else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            return Err("`# skybox-base:` requires a profile name".to_owned());
        }
        if profile.is_some() {
            return Err("multiple `# skybox-base:` directives".to_owned());
        }
        profile = Some(BaseProfile::parse(value)?);
    }
    Ok(profile)
}

/// Strictly discover `$XDG_CONFIG_HOME/skybox/images/<name>/Containerfile`
/// definitions and merge them into the config image map.
pub fn discover_images(
    images: &mut BTreeMap<String, ImageDefinition>,
    images_dir: &Path,
) -> Result<(), String> {
    let entries = match fs::read_dir(images_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(format!(
                "could not read image directory {}: {error}",
                images_dir.display()
            ))
        }
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "could not read image directory {}: {error}",
                images_dir.display()
            )
        })?;
        paths.push(entry.path());
    }
    paths.sort();
    for path in paths {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            return Err(format!(
                "invalid image directory name at {}: must be valid UTF-8",
                path.display()
            ));
        };
        let name = name.to_owned();
        validate_image_name(&name)
            .map_err(|error| format!("image directory {}: {error}", path.display()))?;
        if BUILTIN_IMAGES.contains(&name.as_str()) {
            return Err(format!(
                "image directory {} uses reserved built-in image name `{name}`; choose another name",
                path.display()
            ));
        }
        if images.contains_key(&name) {
            return Err(format!(
                "image `{name}` is defined both in config.json and as directory {}",
                path.display()
            ));
        }
        let metadata = fs::metadata(&path).map_err(|error| {
            format!(
                "could not inspect entry {} in image directory {}: {error}",
                path.display(),
                images_dir.display()
            )
        })?;
        if !metadata.is_dir() {
            return Err(format!(
                "unexpected entry {} in image directory {}: expected an image directory containing Containerfile",
                path.display(),
                images_dir.display()
            ));
        }
        let containerfile = path.join("Containerfile");
        let definition = containerfile_definition(&name, containerfile, path)?;
        images.insert(name, definition);
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaseProfilePlan {
    pub profile: BaseProfile,
    pub tag: String,
    pub containerfile: PathBuf,
    pub context: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalBuildPlan {
    pub tag: String,
    pub containerfile: PathBuf,
    pub context: PathBuf,
    pub base: Option<BaseProfilePlan>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImagePlan {
    LocalBuild(LocalBuildPlan),
    Prebuilt { reference: String },
}

impl ImagePlan {
    pub fn reference(&self) -> &str {
        match self {
            ImagePlan::LocalBuild(plan) => &plan.tag,
            ImagePlan::Prebuilt { reference } => reference,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedImage {
    pub reference: String,
    pub id: String,
}

fn plan_base_profile(
    profile: BaseProfile,
    images_dir: &Path,
    version: &str,
) -> Result<BaseProfilePlan, String> {
    let context = images_dir.join("bases").join(profile.id());
    let containerfile = context.join("Containerfile");
    if !containerfile.is_file() {
        return Err(format!(
            "base profile `{}` definition {} is missing; reinstall opencode-skybox or set \
             SKYBOX_IMAGES_DIR",
            profile.id(),
            containerfile.display()
        ));
    }
    Ok(BaseProfilePlan {
        profile,
        tag: base_image_tag(profile.id(), version),
        containerfile,
        context,
    })
}

fn plan_local_build(
    name: &str,
    containerfile: PathBuf,
    context: PathBuf,
    images_dir: &Path,
    version: &str,
) -> Result<LocalBuildPlan, String> {
    let base = match containerfile_base_profile(&containerfile)? {
        Some(profile) => Some(plan_base_profile(profile, images_dir, version)?),
        None => None,
    };
    Ok(LocalBuildPlan {
        tag: local_image_tag(name, version),
        containerfile,
        context,
        base,
    })
}

/// Validate an image definition and compute local build inputs without
/// touching Podman storage or session state.
pub fn plan_image(
    config: &Config,
    name: &str,
    images_dir: &Path,
    version: &str,
) -> Result<ImagePlan, String> {
    config.validate_image_name(name)?;
    match config
        .image_definition(name)
        .ok_or_else(|| format!("unknown image `{name}`"))?
    {
        ImageDefinition::BuiltinDefault => {
            let context = images_dir.join(BUILTIN_DEFAULT);
            let containerfile = context.join("Containerfile");
            if !containerfile.is_file() {
                return Err(format!(
                    "built-in image definition {} is missing; reinstall opencode-skybox or set \
                     SKYBOX_IMAGES_DIR",
                    containerfile.display()
                ));
            }
            Ok(ImagePlan::LocalBuild(plan_local_build(
                name,
                containerfile,
                context,
                images_dir,
                version,
            )?))
        }
        ImageDefinition::Containerfile {
            containerfile,
            context,
        } => Ok(ImagePlan::LocalBuild(plan_local_build(
            name,
            containerfile,
            context,
            images_dir,
            version,
        )?)),
        ImageDefinition::Prebuilt { reference } => Ok(ImagePlan::Prebuilt { reference }),
    }
}

fn exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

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
        return Err(format!("{label} {} must be an absolute path", path.display()));
    }
    Ok(text.to_owned())
}

fn containerfile_content_bounded(path: &Path) -> Result<Option<String>, String> {
    let metadata = fs::metadata(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    if metadata.len() > MAX_CONTAINERFILE_BYTES as u64 {
        return Ok(None);
    }
    let bytes =
        fs::read(path).map_err(|error| format!("could not read {}: {error}", path.display()))?;
    if bytes.len() > MAX_CONTAINERFILE_BYTES {
        return Ok(None);
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| format!("Containerfile {} is not valid UTF-8", path.display()))
}

fn containerfile_content_and_digest(path: &Path) -> Result<(Option<String>, String), String> {
    let metadata = fs::metadata(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    if metadata.len() <= MAX_CONTAINERFILE_BYTES as u64 {
        let bytes =
            fs::read(path).map_err(|error| format!("could not read {}: {error}", path.display()))?;
        if bytes.len() <= MAX_CONTAINERFILE_BYTES {
            let digest = sha256_hex(&bytes);
            let content = String::from_utf8(bytes)
                .map_err(|_| format!("Containerfile {} is not valid UTF-8", path.display()))?;
            return Ok((Some(content), digest));
        }
    }
    Ok((None, sha256_file(path)?))
}

pub fn image_kind(config: &Config, name: &str) -> Result<ImageKind, String> {
    match config.image_definition(name) {
        Some(ImageDefinition::BuiltinDefault) => Ok(ImageKind::Builtin),
        Some(ImageDefinition::Containerfile { .. }) => Ok(ImageKind::Containerfile),
        Some(ImageDefinition::Prebuilt { .. }) => Ok(ImageKind::Prebuilt),
        None => Err(format!("unknown image `{name}`")),
    }
}

/// Build the read-only image definition snapshot from a planned image without
/// touching Podman or session state. Oversized Containerfile content is
/// omitted (`None`) while the snapshot digest still covers the full file.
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
    match plan {
        ImagePlan::Prebuilt { reference } => {
            if kind != ImageKind::Prebuilt {
                return Err(format!("image `{name}` plan does not match its definition"));
            }
            Ok(ImageDescriptor {
                name: name.to_owned(),
                reference: reference.clone(),
                kind,
                context: None,
                containerfiles: Vec::new(),
                digest: sha256_hex(reference.as_bytes()),
                suggestion_path,
            })
        }
        ImagePlan::LocalBuild(local) => {
            if kind == ImageKind::Prebuilt {
                return Err(format!("image `{name}` plan does not match its definition"));
            }
            let mut containerfiles =
                Vec::with_capacity(if local.base.is_some() { 2 } else { 1 });
            if let Some(base) = &local.base {
                containerfiles.push(ImageContainerfile {
                    role: ContainerfileRole::Base,
                    profile: Some(base.profile.id().to_owned()),
                    path: path_string(&base.containerfile, "base Containerfile")?,
                    content: containerfile_content_bounded(&base.containerfile)?,
                    editable: false,
                });
            }
            let (content, digest) = containerfile_content_and_digest(&local.containerfile)?;
            containerfiles.push(ImageContainerfile {
                role: ContainerfileRole::Image,
                profile: None,
                path: path_string(&local.containerfile, "Containerfile")?,
                content,
                editable: true,
            });
            Ok(ImageDescriptor {
                name: name.to_owned(),
                reference: local.tag.clone(),
                kind,
                context: Some(path_string(&local.context, "build context")?),
                containerfiles,
                digest,
                suggestion_path,
            })
        }
    }
}

/// Validate a proposed top-level Containerfile text for approval. Base
/// profiles remain read-only (their defined profile must merely resolve).
pub fn validate_containerfile_proposal(
    text: &str,
    images_dir: &Path,
) -> Result<Option<BaseProfile>, String> {
    if text.len() > MAX_CONTAINERFILE_BYTES {
        return Err(format!(
            "proposed Containerfile exceeds {MAX_CONTAINERFILE_BYTES} bytes"
        ));
    }
    if text.trim().is_empty() {
        return Err("proposed Containerfile must not be empty".to_owned());
    }
    let profile = parse_base_profile_directive(text)?;
    if let Some(profile) = profile {
        plan_base_profile(profile, images_dir, "0")?;
    }
    Ok(profile)
}

fn atomic_replace(
    target: &Path,
    content: &str,
    mode: u32,
    label: &str,
) -> Result<(), String> {
    let parent = target
        .parent()
        .ok_or_else(|| format!("{label} {} has no parent directory", target.display()))?;
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("{label} {} has no UTF-8 file name", target.display()))?;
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
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        fs::set_permissions(&temporary, fs::Permissions::from_mode(mode))
    };
    if let Err(error) = write() {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "could not write {label} {}: {error}",
            target.display()
        ));
    }
    if let Err(error) = fs::rename(&temporary, target) {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "could not publish {label} {}: {error}",
            target.display()
        ));
    }
    Ok(())
}

/// Atomically replace a user Containerfile in place, refusing symlinks,
/// non-regular files, and foreign-owned targets.
pub fn replace_user_containerfile(path: &Path, content: &str) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("could not stat Containerfile {}: {error}", path.display()))?;
    if metadata.file_type().is_symlink() {
        return Err(format!(
            "refusing to replace symlinked Containerfile {}",
            path.display()
        ));
    }
    if !metadata.is_file() {
        return Err(format!(
            "Containerfile {} is not a regular file",
            path.display()
        ));
    }
    if metadata.uid() != rustix::process::geteuid().as_raw() {
        return Err(format!(
            "refusing to replace Containerfile {} not owned by the invoking user",
            path.display()
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("Containerfile {} has no parent directory", path.display()))?;
    let parent_metadata = fs::symlink_metadata(parent)
        .map_err(|error| format!("could not stat {}: {error}", parent.display()))?;
    if parent_metadata.file_type().is_symlink() || !parent_metadata.is_dir() {
        return Err(format!(
            "Containerfile directory {} must be a real directory",
            parent.display()
        ));
    }
    atomic_replace(
        path,
        content,
        metadata.permissions().mode() & 0o777,
        "Containerfile",
    )
}

/// Validate a new materialized user image name: syntactically valid, not a
/// reserved built-in, not already configured/discovered, and not an existing
/// directory under the user images root.
pub fn validate_new_user_image_name(
    config: &Config,
    user_images_dir: &Path,
    name: &str,
) -> Result<(), String> {
    validate_image_name(name)?;
    if BUILTIN_IMAGES.contains(&name) {
        return Err(format!(
            "image name `{name}` is reserved for a built-in image; choose another name"
        ));
    }
    if config.image_definition(name).is_some() {
        return Err(format!("image `{name}` already exists; choose another name"));
    }
    let directory = user_images_dir.join(name);
    match fs::symlink_metadata(&directory) {
        Ok(_) => Err(format!(
            "user image directory {} already exists; choose another name",
            directory.display()
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "could not inspect user image directory {}: {error}",
            directory.display()
        )),
    }
}

/// Create a new user image directory and its Containerfile as one operation.
/// The directory is removed again if the Containerfile cannot be written.
pub fn materialize_user_image(
    user_images_dir: &Path,
    name: &str,
    content: &str,
) -> Result<PathBuf, String> {
    fs::create_dir_all(user_images_dir).map_err(|error| {
        format!(
            "could not create user images directory {}: {error}",
            user_images_dir.display()
        )
    })?;
    let metadata = fs::symlink_metadata(user_images_dir).map_err(|error| {
        format!(
            "could not inspect user images directory {}: {error}",
            user_images_dir.display()
        )
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(format!(
            "user images directory {} must be a real directory",
            user_images_dir.display()
        ));
    }
    let directory = user_images_dir.join(name);
    match fs::create_dir(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return Err(format!(
                "user image directory {} already exists",
                directory.display()
            ))
        }
        Err(error) => {
            return Err(format!(
                "could not create user image directory {}: {error}",
                directory.display()
            ))
        }
    }
    let containerfile = directory.join("Containerfile");
    let write = || -> io::Result<()> {
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(&containerfile)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()
    };
    if let Err(error) = write() {
        let _ = fs::remove_dir_all(&directory);
        return Err(format!(
            "could not write Containerfile {}: {error}",
            containerfile.display()
        ));
    }
    Ok(containerfile)
}

fn report<T>(result: Result<T, String>) -> Result<T, i32> {
    result.map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })
}

pub fn image_exists(podman: &Path, reference: &str) -> Result<bool, String> {
    let status = Command::new(podman)
        .args(["image", "exists", reference])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|error| format!("could not run {}: {error}", podman.display()))?;
    Ok(status.success())
}

/// Resolve the local image ID/digest used to detect rebuilt tags.
pub fn image_id(podman: &Path, reference: &str) -> Result<String, String> {
    let output = Command::new(podman)
        .args(["image", "inspect", "--format", "{{.Id}}", reference])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| format!("could not run {}: {error}", podman.display()))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        let detail = detail
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .map(str::trim)
            .unwrap_or("podman image inspect failed");
        return Err(format!("could not inspect image `{reference}`: {detail}"));
    }
    let id = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if id.is_empty() {
        return Err(format!(
            "podman image inspect returned no ID for `{reference}`"
        ));
    }
    Ok(id)
}

fn run_podman_display(
    podman: &Path,
    args: &[OsString],
    program: &str,
    failure: &str,
) -> Result<(), i32> {
    match Command::new(podman).args(args).status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => {
            eprintln!(
                "skybox: {failure} (exit {}) — project and session state were not changed",
                exit_code(status)
            );
            Err(exit_code(status).max(1))
        }
        Err(error) => {
            eprintln!("skybox: could not run {program}: {error}");
            Err(127)
        }
    }
}

fn build_local_image(
    podman: &Path,
    tag: &str,
    containerfile: &Path,
    context: &Path,
    base: Option<&BaseProfilePlan>,
    label: &str,
) -> Result<(), i32> {
    eprintln!(
        "skybox: building {label} ({tag}) from {}",
        containerfile.display()
    );
    let mut args: Vec<OsString> = vec![
        OsString::from("build"),
        OsString::from("--tag"),
        OsString::from(tag),
    ];
    if let Some(base) = base {
        args.push(OsString::from("--build-arg"));
        args.push(OsString::from(format!("SKYBOX_BASE={}", base.tag)));
    }
    args.push(OsString::from("--file"));
    args.push(containerfile.as_os_str().to_owned());
    args.push(context.as_os_str().to_owned());
    run_podman_display(
        podman,
        &args,
        "podman build",
        &format!("image build failed for `{label}`"),
    )
}

/// Prepare a previously planned image locally. Local Containerfile builds
/// always invoke `podman build` so Podman's layer cache detects Containerfile,
/// context, and base changes. Any failure is fatal before session/project
/// state is modified.
pub fn prepare_planned_image(
    podman: &Path,
    name: &str,
    plan: &ImagePlan,
) -> Result<PreparedImage, i32> {
    match plan {
        ImagePlan::LocalBuild(local) => {
            if let Some(base) = &local.base {
                build_local_image(
                    podman,
                    &base.tag,
                    &base.containerfile,
                    &base.context,
                    None,
                    &format!("base profile `{}`", base.profile.id()),
                )?;
            }
            build_local_image(
                podman,
                &local.tag,
                &local.containerfile,
                &local.context,
                local.base.as_ref(),
                &format!("image `{name}`"),
            )?;
            let id = report(image_id(podman, &local.tag))?;
            Ok(PreparedImage {
                reference: local.tag.clone(),
                id,
            })
        }
        ImagePlan::Prebuilt { reference } => {
            if !report(image_exists(podman, reference))? {
                eprintln!("skybox: pulling image `{name}` ({reference})");
                let args = vec![OsString::from("pull"), OsString::from(reference.clone())];
                run_podman_display(
                    podman,
                    &args,
                    "podman pull",
                    &format!("image pull failed for `{name}`"),
                )?;
            }
            let id = report(image_id(podman, reference))?;
            Ok(PreparedImage {
                reference: reference.clone(),
                id,
            })
        }
    }
}

/// Plan and prepare an image, returning both the prepared reference/ID and the
/// plan the launcher uses to build the read-only image descriptor.
pub fn prepare_image_with_plan(
    podman: &Path,
    config: &Config,
    name: &str,
    images_dir: &Path,
    version: &str,
) -> Result<(PreparedImage, ImagePlan), i32> {
    let plan = report(plan_image(config, name, images_dir, version))?;
    let image = prepare_planned_image(podman, name, &plan)?;
    Ok((image, plan))
}

/// Prepare an image locally. Local Containerfile builds always invoke
/// `podman build` so Podman's layer cache detects Containerfile, context, and
/// base changes. Any failure is fatal before session/project state is modified.
#[allow(dead_code)]
pub fn prepare_image(
    podman: &Path,
    config: &Config,
    name: &str,
    images_dir: &Path,
    version: &str,
) -> Result<PreparedImage, i32> {
    prepare_image_with_plan(podman, config, name, images_dir, version).map(|(image, _)| image)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Paths;

    fn write_file(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    #[test]
    fn base_profile_directive_parses_only_leading_comment_block() {
        assert_eq!(
            parse_base_profile_directive(
                "# description\n\n# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\n"
            )
            .unwrap(),
            Some(BaseProfile::Arch1)
        );
        assert_eq!(
            parse_base_profile_directive("FROM scratch\n").unwrap(),
            None
        );
        assert_eq!(
            parse_base_profile_directive("FROM scratch\n# skybox-base: arch-1\n").unwrap(),
            None
        );
        assert!(parse_base_profile_directive("# skybox-base:\n")
            .unwrap_err()
            .contains("requires a profile name"));
        assert!(
            parse_base_profile_directive("# skybox-base: arch-1\n# skybox-base: arch-1\n")
                .unwrap_err()
                .contains("multiple")
        );
        let unknown = parse_base_profile_directive("# skybox-base: debian-1\n").unwrap_err();
        assert!(
            unknown.contains("unknown base profile `debian-1`"),
            "{unknown}"
        );
        assert!(unknown.contains("arch-1"), "{unknown}");
    }

    #[test]
    fn directory_discovery_is_strict_and_merges_images() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("config/skybox/images");
        let rust_dir = root.join("rust");
        fs::create_dir_all(&rust_dir).unwrap();
        let containerfile = rust_dir.join("Containerfile");
        write_file(
            &containerfile,
            "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\n",
        );
        write_file(&rust_dir.join("config.toml"), "x = 1\n");

        let mut images = BTreeMap::new();
        discover_images(&mut images, &root).unwrap();
        assert_eq!(
            images.get("rust"),
            Some(&ImageDefinition::Containerfile {
                containerfile: containerfile.clone(),
                context: rust_dir.clone(),
            })
        );

        // Missing images directory means no discovered images.
        let missing = temp.path().join("missing");
        discover_images(&mut images, &missing).unwrap();
    }

    #[test]
    fn directory_discovery_rejects_stray_invalid_reserved_empty_and_duplicates() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("images");
        fs::create_dir_all(&root).unwrap();

        write_file(&root.join("stray.txt"), "not an image");
        let mut images = BTreeMap::new();
        let error = discover_images(&mut images, &root).unwrap_err();
        assert!(error.contains("expected an image directory"), "{error}");
        fs::remove_file(root.join("stray.txt")).unwrap();

        fs::create_dir_all(root.join("Bad")).unwrap();
        let error = discover_images(&mut images, &root).unwrap_err();
        assert!(error.contains("invalid image name"), "{error}");
        fs::remove_dir_all(root.join("Bad")).unwrap();

        fs::create_dir_all(root.join("default")).unwrap();
        write_file(&root.join("default/Containerfile"), "FROM scratch\n");
        let error = discover_images(&mut images, &root).unwrap_err();
        assert!(error.contains("reserved"), "{error}");
        fs::remove_dir_all(root.join("default")).unwrap();

        fs::create_dir_all(root.join("empty")).unwrap();
        let error = discover_images(&mut images, &root).unwrap_err();
        assert!(error.contains("Containerfile"), "{error}");
        fs::remove_dir_all(root.join("empty")).unwrap();

        fs::create_dir_all(root.join("rust")).unwrap();
        write_file(&root.join("rust/Containerfile"), "FROM scratch\n");
        images.insert(
            "rust".to_owned(),
            ImageDefinition::Prebuilt {
                reference: "docker.io/library/rust:1".to_owned(),
            },
        );
        let error = discover_images(&mut images, &root).unwrap_err();
        assert!(error.contains("defined both"), "{error}");
    }

    #[test]
    fn missing_config_file_still_discovers_images() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let paths = Paths::from_lookup(
            |name| match name {
                "HOME" => Some(home.as_os_str().to_owned()),
                "XDG_CONFIG_HOME" => Some(temp.path().join("cfg").into_os_string()),
                _ => None,
            },
            1000,
            temp.path(),
            None,
        )
        .unwrap();
        let image_dir = paths.user_images_dir().join("rust");
        fs::create_dir_all(&image_dir).unwrap();
        write_file(&image_dir.join("Containerfile"), "FROM scratch\n");
        let config = Config::load(&paths).unwrap();
        assert_eq!(config.default_image, "default");
        assert!(config.image_definition("rust").is_some());
    }

    #[test]
    fn image_plan_uses_version_tag_and_validates_builtin_base_profile() {
        let temp = tempfile::tempdir().unwrap();
        let images = temp.path().join("images");
        let default_dir = images.join("default");
        let base_dir = images.join("bases/arch-1");
        fs::create_dir_all(&default_dir).unwrap();
        fs::create_dir_all(&base_dir).unwrap();
        fs::write(
            default_dir.join("Containerfile"),
            "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\n",
        )
        .unwrap();
        fs::write(base_dir.join("Containerfile"), "FROM scratch\n").unwrap();

        let config = Config::default();
        assert_eq!(
            plan_image(&config, "default", &images, "9.9.9").unwrap(),
            ImagePlan::LocalBuild(LocalBuildPlan {
                tag: "localhost/skybox/default:9.9.9".to_owned(),
                containerfile: default_dir.join("Containerfile"),
                context: default_dir.clone(),
                base: Some(BaseProfilePlan {
                    profile: BaseProfile::Arch1,
                    tag: "localhost/skybox-base/arch-1:9.9.9".to_owned(),
                    containerfile: base_dir.join("Containerfile"),
                    context: base_dir.clone(),
                }),
            })
        );
        let error = plan_image(&Config::default(), "missing", &images, "9.9.9").unwrap_err();
        assert!(error.contains("unknown image"), "{error}");

        fs::remove_file(base_dir.join("Containerfile")).unwrap();
        let error = plan_image(&config, "default", &images, "9.9.9").unwrap_err();
        assert!(error.contains("base profile `arch-1`"), "{error}");

        fs::remove_file(default_dir.join("Containerfile")).unwrap();
        let error = plan_image(&config, "default", &images, "9.9.9").unwrap_err();
        assert!(error.contains("Containerfile"), "{error}");
    }

    #[test]
    fn image_plan_supports_standalone_base_profile_and_prebuilt() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("config-images");
        let rust_context = root.join("rust");
        fs::create_dir_all(&rust_context).unwrap();
        let containerfile = rust_context.join("Containerfile");
        fs::write(
            &containerfile,
            "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\n",
        )
        .unwrap();
        let standalone_context = root.join("standalone");
        fs::create_dir_all(&standalone_context).unwrap();
        let standalone_file = standalone_context.join("Containerfile");
        fs::write(&standalone_file, "FROM scratch\n").unwrap();
        let images = temp.path().join("installed-images");
        let base_dir = images.join("bases/arch-1");
        fs::create_dir_all(&base_dir).unwrap();
        fs::write(base_dir.join("Containerfile"), "FROM scratch\n").unwrap();
        let text = format!(
            r#"{{"images":{{"rust":{{"containerfile":"{}","context":"{}"}},"standalone":{{"containerfile":"{}","context":"{}"}},"node":{{"image":"docker.io/library/node:24"}}}}}}"#,
            containerfile.display(),
            rust_context.display(),
            standalone_file.display(),
            standalone_context.display()
        );
        let config = Config::parse(&text).unwrap();
        assert_eq!(
            plan_image(&config, "rust", &images, "1.0.0").unwrap(),
            ImagePlan::LocalBuild(LocalBuildPlan {
                tag: "localhost/skybox/rust:1.0.0".to_owned(),
                containerfile,
                context: rust_context,
                base: Some(BaseProfilePlan {
                    profile: BaseProfile::Arch1,
                    tag: "localhost/skybox-base/arch-1:1.0.0".to_owned(),
                    containerfile: base_dir.join("Containerfile"),
                    context: base_dir,
                }),
            })
        );
        assert_eq!(
            plan_image(&config, "standalone", &images, "1.0.0").unwrap(),
            ImagePlan::LocalBuild(LocalBuildPlan {
                tag: "localhost/skybox/standalone:1.0.0".to_owned(),
                containerfile: standalone_file,
                context: standalone_context,
                base: None,
            })
        );
        assert_eq!(
            plan_image(&config, "node", &images, "1.0.0").unwrap(),
            ImagePlan::Prebuilt {
                reference: "docker.io/library/node:24".to_owned(),
            }
        );
        assert_eq!(
            base_image_tag("arch-1", "1.0.0"),
            "localhost/skybox-base/arch-1:1.0.0"
        );
    }

    #[test]
    fn image_descriptor_covers_builtin_chain_user_standalone_and_prebuilt() {
        let temp = tempfile::tempdir().unwrap();
        let images = temp.path().join("installed-images");
        let base_dir = images.join("bases/arch-1");
        let default_dir = images.join("default");
        fs::create_dir_all(&base_dir).unwrap();
        fs::create_dir_all(&default_dir).unwrap();
        let base_text = "FROM scratch\n";
        let default_text = "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\nRUN true\n";
        fs::write(base_dir.join("Containerfile"), base_text).unwrap();
        fs::write(default_dir.join("Containerfile"), default_text).unwrap();

        let suggestion = temp.path().join("data/suggestions/containerfile.json");
        let config = Config::default();
        let plan = plan_image(&config, "default", &images, "1.0.0").unwrap();
        let descriptor =
            describe_image(&config, "default", &plan, Some(&suggestion)).unwrap();
        assert_eq!(descriptor.kind, ImageKind::Builtin);
        assert_eq!(descriptor.name, "default");
        assert_eq!(descriptor.reference, "localhost/skybox/default:1.0.0");
        assert_eq!(
            descriptor.context.as_deref(),
            Some(default_dir.to_str().unwrap())
        );
        assert_eq!(descriptor.containerfiles.len(), 2);
        assert_eq!(descriptor.containerfiles[0].role, ContainerfileRole::Base);
        assert_eq!(descriptor.containerfiles[0].profile.as_deref(), Some("arch-1"));
        assert_eq!(descriptor.containerfiles[0].content.as_deref(), Some(base_text));
        assert!(!descriptor.containerfiles[0].editable);
        assert_eq!(descriptor.containerfiles[1].role, ContainerfileRole::Image);
        assert_eq!(descriptor.containerfiles[1].content.as_deref(), Some(default_text));
        assert!(descriptor.containerfiles[1].editable);
        assert_eq!(descriptor.editable_path(), Some(default_dir.join("Containerfile").to_str().unwrap()));
        assert_eq!(descriptor.digest, sha256_hex(default_text.as_bytes()));
        assert_eq!(descriptor.suggestion_path.as_deref(), Some(suggestion.to_str().unwrap()));

        let standalone_context = temp.path().join("user/rust");
        fs::create_dir_all(&standalone_context).unwrap();
        let standalone_file = standalone_context.join("Containerfile");
        fs::write(&standalone_file, "FROM scratch\nRUN true\n").unwrap();
        let text = format!(
            r#"{{"images":{{"rust":{{"containerfile":"{}","context":"{}"}},"node":"docker.io/library/node:24"}}}}"#,
            standalone_file.display(),
            standalone_context.display()
        );
        let config = Config::parse(&text).unwrap();
        let plan = plan_image(&config, "rust", &images, "1.0.0").unwrap();
        let descriptor = describe_image(&config, "rust", &plan, None).unwrap();
        assert_eq!(descriptor.kind, ImageKind::Containerfile);
        assert_eq!(descriptor.containerfiles.len(), 1);
        assert_eq!(descriptor.containerfiles[0].role, ContainerfileRole::Image);
        assert!(descriptor.containerfiles[0].editable);
        assert_eq!(descriptor.containerfiles[0].content.as_deref(), Some("FROM scratch\nRUN true\n"));
        assert_eq!(descriptor.context.as_deref(), Some(standalone_context.to_str().unwrap()));
        assert_eq!(descriptor.suggestion_path, None);

        // Discovered user image under $XDG_CONFIG_HOME/skybox/images.
        let discovered_temp = tempfile::tempdir().unwrap();
        let paths = Paths::from_lookup(
            |name| match name {
                "HOME" => Some(discovered_temp.path().join("home").into_os_string()),
                "XDG_CONFIG_HOME" => Some(discovered_temp.path().join("cfg").into_os_string()),
                _ => None,
            },
            1000,
            discovered_temp.path(),
            None,
        )
        .unwrap();
        let discovered_dir = paths.user_images_dir().join("go");
        fs::create_dir_all(&discovered_dir).unwrap();
        let discovered_text = "FROM scratch\nRUN go version\n";
        fs::write(discovered_dir.join("Containerfile"), discovered_text).unwrap();
        let discovered_config = Config::load(&paths).unwrap();
        let plan = plan_image(&discovered_config, "go", &images, "1.0.0").unwrap();
        let descriptor = describe_image(&discovered_config, "go", &plan, None).unwrap();
        assert_eq!(descriptor.kind, ImageKind::Containerfile);
        assert_eq!(descriptor.name, "go");
        assert_eq!(
            descriptor.context.as_deref(),
            Some(discovered_dir.to_str().unwrap())
        );
        assert_eq!(
            descriptor.containerfiles[0].content.as_deref(),
            Some(discovered_text)
        );

        let plan = plan_image(&config, "node", &images, "1.0.0").unwrap();
        let descriptor = describe_image(&config, "node", &plan, None).unwrap();
        assert_eq!(descriptor.kind, ImageKind::Prebuilt);
        assert_eq!(descriptor.reference, "docker.io/library/node:24");
        assert_eq!(descriptor.context, None);
        assert!(descriptor.containerfiles.is_empty());
        assert_eq!(descriptor.digest, sha256_hex(b"docker.io/library/node:24"));
        assert!(descriptor.editable_path().is_none());

        // Oversized content is omitted while the digest covers the full file.
        let oversized = format!("FROM scratch\n#{}", "x".repeat(MAX_CONTAINERFILE_BYTES));
        fs::write(&standalone_file, &oversized).unwrap();
        let plan = plan_image(&config, "rust", &images, "1.0.0").unwrap();
        let descriptor = describe_image(&config, "rust", &plan, None).unwrap();
        assert_eq!(descriptor.containerfiles[0].content, None);
        assert_eq!(descriptor.digest, sha256_hex(oversized.as_bytes()));
    }

    #[test]
    fn proposed_containerfile_validation_checks_base_profile_resolution() {
        let temp = tempfile::tempdir().unwrap();
        let images = temp.path().join("installed-images");
        let base_dir = images.join("bases/arch-1");
        fs::create_dir_all(&base_dir).unwrap();
        fs::write(base_dir.join("Containerfile"), "FROM scratch\n").unwrap();

        assert_eq!(
            validate_containerfile_proposal("FROM scratch\n", &images).unwrap(),
            None
        );
        assert_eq!(
            validate_containerfile_proposal(
                "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\n",
                &images
            )
            .unwrap(),
            Some(BaseProfile::Arch1)
        );
        assert!(validate_containerfile_proposal("  \n", &images)
            .unwrap_err()
            .contains("must not be empty"));
        assert!(validate_containerfile_proposal("# skybox-base: nope\nFROM x\n", &images)
            .unwrap_err()
            .contains("unknown base profile"));
        fs::remove_file(base_dir.join("Containerfile")).unwrap();
        assert!(validate_containerfile_proposal(
            "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\n",
            &images
        )
        .unwrap_err()
        .contains("base profile `arch-1`"));
    }

    #[test]
    fn user_containerfile_replacement_is_atomic_and_refuses_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("Containerfile");
        fs::write(&path, "FROM scratch\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        replace_user_containerfile(&path, "FROM scratch\nRUN true\n").unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "FROM scratch\nRUN true\n"
        );
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o640);

        let target = temp.path().join("target");
        fs::write(&target, "FROM scratch\n").unwrap();
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let error = replace_user_containerfile(&link, "FROM scratch\n").unwrap_err();
        assert!(error.contains("symlink"), "{error}");
        assert_eq!(fs::read_to_string(&target).unwrap(), "FROM scratch\n");
    }

    #[test]
    fn materializing_a_user_image_creates_only_a_new_directory() {
        let temp = tempfile::tempdir().unwrap();
        let images_dir = temp.path().join("config/skybox/images");
        fs::create_dir_all(images_dir.join("existing")).unwrap();
        let config = Config::default();
        assert!(validate_new_user_image_name(&config, &images_dir, "default")
            .unwrap_err()
            .contains("reserved"));
        assert!(validate_new_user_image_name(&config, &images_dir, "existing")
            .unwrap_err()
            .contains("already exists"));
        assert!(validate_new_user_image_name(&config, &images_dir, "Bad")
            .unwrap_err()
            .contains("invalid image name"));
        validate_new_user_image_name(&config, &images_dir, "rust-custom").unwrap();

        let path =
            materialize_user_image(&images_dir, "rust-custom", "FROM scratch\n").unwrap();
        assert_eq!(path, images_dir.join("rust-custom/Containerfile"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "FROM scratch\n");
        assert!(fs::metadata(images_dir.join("rust-custom"))
            .unwrap()
            .is_dir());
        assert!(materialize_user_image(&images_dir, "rust-custom", "FROM scratch\n")
            .unwrap_err()
            .contains("already exists"));
    }
}
