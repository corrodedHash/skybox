//! Host-side validation and materialization of approved Containerfile suggestions.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use skybox_types::session::MAX_CONTAINERFILE_BYTES;

use crate::atomic;
use crate::config::Config;
use crate::images::{self, BUILTIN_IMAGES};

/// Validate a proposed top-level Containerfile text for approval. Base
/// profiles remain read-only (their defined profile must merely resolve).
pub fn validate_containerfile_proposal(
    text: &str,
    images_dir: &Path,
) -> Result<Option<images::BaseProfile>, String> {
    if text.len() > MAX_CONTAINERFILE_BYTES {
        return Err(format!(
            "proposed Containerfile exceeds {MAX_CONTAINERFILE_BYTES} bytes"
        ));
    }
    if text.trim().is_empty() {
        return Err("proposed Containerfile must not be empty".to_owned());
    }
    let profile = images::parse_base_profile_directive(text)?;
    if let Some(profile) = profile {
        images::plan_base_profile(profile, images_dir, "0")?;
    }
    Ok(profile)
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
    let temporary = atomic::temporary_sibling(path)?;
    atomic::replace_file(
        path,
        &temporary,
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
    images::validate_image_name(name)?;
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

#[cfg(test)]
mod tests;
