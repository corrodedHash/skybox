//! Atomic file replacement shared by host-side image and session state writes.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

/// Atomically write `contents` to `temporary` and rename it over `target`.
///
/// `temporary` must be in the target's directory. Existing regular stale
/// temporary files are removed; symlinked or non-file temporaries are refused.
pub fn replace_file(
    target: &Path,
    temporary: &Path,
    contents: &str,
    mode: u32,
    label: &str,
) -> Result<(), String> {
    let target_parent = target
        .parent()
        .ok_or_else(|| format!("{label} {} has no parent directory", target.display()))?;
    let temporary_parent = temporary.parent().ok_or_else(|| {
        format!(
            "{label} temporary path {} has no parent directory",
            temporary.display()
        )
    })?;
    if target_parent != temporary_parent {
        return Err(format!(
            "{label} temporary path {} must be in the target directory {}",
            temporary.display(),
            target_parent.display()
        ));
    }
    match fs::symlink_metadata(temporary) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(format!("{} must not be a symlink", temporary.display()))
        }
        Ok(metadata) if metadata.is_file() => {
            fs::remove_file(temporary).map_err(|error| {
                format!("could not remove stale {}: {error}", temporary.display())
            })?;
        }
        Ok(_) => {
            return Err(format!("{} is not a regular file", temporary.display()))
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
            .open(temporary)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        fs::set_permissions(temporary, fs::Permissions::from_mode(mode))
    };
    if let Err(error) = write() {
        let _ = fs::remove_file(temporary);
        return Err(format!(
            "could not write {label} {}: {error}",
            target.display()
        ));
    }
    if let Err(error) = fs::rename(temporary, target) {
        let _ = fs::remove_file(temporary);
        return Err(format!(
            "could not publish {label} {}: {error}",
            target.display()
        ));
    }
    Ok(())
}

/// Preferred temporary sibling path for [`replace_file`].
pub fn temporary_sibling(target: &Path) -> Result<std::path::PathBuf, String> {
    let parent = target
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", target.display()))?;
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("{} has no UTF-8 file name", target.display()))?;
    Ok(parent.join(format!(
        ".{file_name}.skybox-tmp-{}",
        std::process::id()
    )))
}
