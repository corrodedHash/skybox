//! Runtime-only ephemeral sessions (`skybox --ephemeral`).
//!
//! One deterministic ephemeral slot exists per project:
//! `$XDG_RUNTIME_DIR/skybox/ephemeral/e-<session-id>/` and container
//! `skybox-e-<session-id>`. A new launch replaces any active prior run; each
//! run records an ownership token in the runtime directory and on the
//! container label so an older exiting run cannot remove a newer run's
//! container or directory.

use std::fs;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::agent::AgentLayer;
use crate::config::Config;
use crate::network::NetworkPolicy;
use crate::paths::{container_name, ephemeral_session_id, Paths};
use crate::podman::{self, ContainerSpec, SharedLayer};
use crate::session::{self, SessionRecord};
use crate::{descriptor_for, images, preflight, run_chat, vm_access};

const RUN_TOKEN_FILE: &str = "run-token";
const EPHEMERAL_CONTAINER_LABEL: &str = "skybox.ephemeral";

pub struct LaunchRequest<'a> {
    pub paths: &'a Paths,
    pub config: &'a Config,
    pub project: &'a Path,
    pub session_id: &'a str,
    pub image_override: &'a Option<String>,
    pub network: &'a NetworkPolicy,
    pub verbose: bool,
}

/// Exclusive per-project ephemeral slot lock. Held across slot replacement
/// (stale removal, token/directory creation, container ensure) and across
/// ownership-checked cleanup so overlapping runs cannot cross-remove each
/// other's container or runtime directory. Released on drop (close).
struct SlotLock {
    file: fs::File,
}

impl Drop for SlotLock {
    fn drop(&mut self) {
        let _ = rustix::fs::flock(self.file.as_fd(), rustix::fs::FlockOperation::Unlock);
    }
}

fn slot_lock_path(paths: &Paths, ephemeral_id: &str) -> PathBuf {
    paths.ephemeral_root().join(format!("{ephemeral_id}.lock"))
}

fn acquire_slot_lock(paths: &Paths, ephemeral_id: &str) -> Result<SlotLock, String> {
    session::ensure_private_dir(&paths.runtime_home)?;
    session::ensure_private_dir(&paths.runtime_home.join("skybox"))?;
    session::ensure_private_dir(&paths.ephemeral_root())?;
    let path = slot_lock_path(paths, ephemeral_id);
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(format!("{} must not be a symlink", path.display()));
            }
            if !metadata.is_file() {
                return Err(format!("{} is not a regular file", path.display()));
            }
            if metadata.uid() != rustix::process::geteuid().as_raw() {
                return Err(format!(
                    "{} is not owned by the invoking user",
                    path.display()
                ));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("could not stat {}: {error}", path.display())),
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)
        .map_err(|error| {
            format!(
                "could not open ephemeral slot lock {}: {error}",
                path.display()
            )
        })?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("could not stat {}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if metadata.uid() != rustix::process::geteuid().as_raw() {
        return Err(format!(
            "{} is not owned by the invoking user",
            path.display()
        ));
    }
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("could not chmod {}: {error}", path.display()))?;
    rustix::fs::flock(file.as_fd(), rustix::fs::FlockOperation::LockExclusive)
        .map_err(|error| format!("could not lock ephemeral slot {}: {error}", path.display()))?;
    Ok(SlotLock { file })
}

fn token_path(paths: &Paths, ephemeral_id: &str) -> PathBuf {
    paths.ephemeral_dir(ephemeral_id).join(RUN_TOKEN_FILE)
}

fn new_run_token() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    if let Ok(mut file) = fs::File::open("/dev/urandom") {
        if file.read_exact(&mut bytes).is_ok() {
            return Ok(hex::encode(bytes));
        }
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    Ok(format!(
        "{nanos:x}-{:x}-{:x}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

fn write_run_token(paths: &Paths, ephemeral_id: &str, token: &str) -> Result<(), String> {
    session::ensure_private_file(&token_path(paths, ephemeral_id), &format!("{token}\n"))
}

fn read_run_token(paths: &Paths, ephemeral_id: &str) -> Option<String> {
    let path = token_path(paths, ephemeral_id);
    let metadata = fs::symlink_metadata(&path).ok()?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    let token = text.trim();
    (!token.is_empty()).then(|| token.to_owned())
}

fn ensure_directories(
    paths: &Paths,
    ephemeral_id: &str,
    token: &str,
) -> Result<(PathBuf, PathBuf, PathBuf), String> {
    let run_dir = paths.ephemeral_dir(ephemeral_id);
    let data_dir = paths.ephemeral_data_dir(ephemeral_id);
    let home = data_dir.join("home");
    let state_dir = paths.ephemeral_state_dir(ephemeral_id);
    let runtime_dir = paths.ephemeral_runtime_dir(ephemeral_id);

    session::ensure_private_dir(&paths.runtime_home)?;
    session::ensure_private_dir(&paths.runtime_home.join("skybox"))?;
    session::ensure_private_dir(&paths.ephemeral_root())?;
    session::ensure_private_dir(&run_dir)?;
    // Record this run's ownership immediately after creating the run
    // directory so any subsequent setup failure can use ownership-checked
    // cleanup instead of unconditional slot replacement.
    if let Err(error) = write_run_token(paths, ephemeral_id, token) {
        let _ = session::remove_dir_leaf(&run_dir);
        return Err(error);
    }
    session::ensure_private_dir(&data_dir)?;
    session::ensure_private_dir(&data_dir.join("worktrees"))?;
    session::ensure_session_home(&home)?;
    vm_access::ensure_session_ssh_config(&home)?;
    session::ensure_private_dir(&state_dir)?;
    session::ensure_private_dir(&runtime_dir)?;
    vm_access::stage_runtime_snapshot(paths, &runtime_dir)?;
    Ok((data_dir, home, runtime_dir))
}

fn ephemeral_shared_layer(paths: &Paths, ephemeral_id: &str) -> Result<SharedLayer, String> {
    let agent = AgentLayer::for_paths(paths);
    let config_dir = agent.ephemeral_config_dir(&paths.ephemeral_bootstrap_dir(ephemeral_id))?;
    let auth_file = paths.ephemeral_auth_file(ephemeral_id);
    session::ensure_private_file(&auth_file, "{}\n")?;
    Ok(SharedLayer {
        config_dir,
        auth_file,
    })
}

/// Remove any previous ephemeral container and then its runtime directory.
/// The directory is deleted only after container removal succeeds so backing
/// files are never removed while the container may still exist.
fn remove_stale_residue(podman: &Path, paths: &Paths, ephemeral_id: &str) -> Result<(), String> {
    let container = container_name(ephemeral_id);
    podman::remove_container(podman, &container).map_err(|code| {
        format!(
            "could not remove ephemeral container `{container}` (exit {code}); runtime directory \
             left in place at {}",
            paths.ephemeral_dir(ephemeral_id).display()
        )
    })?;
    session::remove_dir_leaf(&paths.ephemeral_dir(ephemeral_id))
}

/// Cleanup for an exiting run. Only removes the container and runtime
/// directory if they still belong to `token`; a newer ephemeral launch for
/// the same project owns the deterministic slot and must be left untouched.
/// Acquires the per-project slot lock so the ownership check and removals are
/// atomic with respect to another launch/cleanup.
fn cleanup_owned_run(
    podman: &Path,
    paths: &Paths,
    ephemeral_id: &str,
    token: &str,
) -> Result<(), String> {
    let _lock = acquire_slot_lock(paths, ephemeral_id)?;
    cleanup_owned_run_locked(podman, paths, ephemeral_id, token)
}

/// Ownership-checked cleanup; caller must hold the project's `SlotLock`.
fn cleanup_owned_run_locked(
    podman: &Path,
    paths: &Paths,
    ephemeral_id: &str,
    token: &str,
) -> Result<(), String> {
    if read_run_token(paths, ephemeral_id).as_deref() != Some(token) {
        // The runtime directory is already gone or belongs to a newer run.
        return Ok(());
    }
    let container = container_name(ephemeral_id);
    let owned_container = match podman::inspect_container(podman, &container) {
        Ok(None) => false,
        Ok(Some(info)) => {
            let owned = info
                .labels
                .get(EPHEMERAL_CONTAINER_LABEL)
                .map(String::as_str)
                == Some(token);
            if !owned {
                // A newer/foreign container owns the deterministic name; do
                // not touch it or the slot directory.
                return Ok(());
            }
            true
        }
        Err(error) => {
            return Err(format!(
                "could not inspect ephemeral container `{container}` during cleanup: {error}; \
                 runtime directory left in place at {}",
                paths.ephemeral_dir(ephemeral_id).display()
            ))
        }
    };
    if owned_container {
        podman::remove_container(podman, &container).map_err(|code| {
            format!(
                "could not remove ephemeral container `{container}` (exit {code}); runtime \
                 directory left in place at {}",
                paths.ephemeral_dir(ephemeral_id).display()
            )
        })?;
    }
    // Re-check ownership immediately before deleting the directory.
    if read_run_token(paths, ephemeral_id).as_deref() != Some(token) {
        return Ok(());
    }
    session::remove_dir_leaf(&paths.ephemeral_dir(ephemeral_id))
}

pub fn launch(request: LaunchRequest<'_>) -> Result<(), i32> {
    let LaunchRequest {
        paths,
        config,
        project,
        session_id,
        image_override,
        network,
        verbose,
    } = request;
    let ephemeral_id = ephemeral_session_id(session_id);
    let effective_image = match image_override {
        Some(name) => {
            config.validate_image_name(name).map_err(|error| {
                eprintln!("skybox: {error}");
                1
            })?;
            name.clone()
        }
        None => config.resolve_name(None, project).map_err(|error| {
            eprintln!("skybox: {error}");
            1
        })?,
    };

    preflight::preflight().map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let podman = crate::podman_for_state_commands()?;
    let version = env!("CARGO_PKG_VERSION");
    let images_dir = images::images_dir();
    let mcp_binary = podman::skybox_mcp_binary().map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;

    // Serialize slot replacement/cleanup per project. The lock is held across
    // stale removal, image preparation, token/directory creation, and
    // container ensure so overlapping launches cannot cross-remove each other.
    let lock = acquire_slot_lock(paths, &ephemeral_id).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;

    // A previous interrupted ephemeral run leaves a deterministic container
    // and runtime directory; remove both before preparing a fresh run.
    remove_stale_residue(&podman, paths, &ephemeral_id).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let prepared_image = images::prepare_image(
        &podman,
        config,
        &effective_image,
        &images_dir,
        version,
        verbose,
    )?;

    let token = new_run_token().map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let setup = (|| -> Result<(), i32> {
        let (data_dir, home, runtime_dir) = ensure_directories(paths, &ephemeral_id, &token)
            .map_err(|error| {
                eprintln!("skybox: {error}");
                1
            })?;
        let shared = ephemeral_shared_layer(paths, &ephemeral_id).map_err(|error| {
            eprintln!("skybox: {error}");
            1
        })?;
        let record = SessionRecord::new(&ephemeral_id, project, image_override.clone());
        let spec = ContainerSpec {
            container_name: Some(record.container_name.clone()),
            session_id: Some(record.session_id.clone()),
            image_name: effective_image.clone(),
            image: prepared_image.clone(),
            project: Some(project.to_path_buf()),
            session_dir: Some(data_dir.clone()),
            home,
            workdir: project.to_path_buf(),
            shared,
            mcp_binary: mcp_binary.clone(),
            runtime_dir: Some(runtime_dir),
            network: network.clone(),
            ephemeral_token: Some(token.clone()),
            exports_descriptor: descriptor_for(&record),
        };
        podman::ensure_container(&podman, &spec)?;
        Ok(())
    })();
    if let Err(code) = setup {
        if let Err(error) = cleanup_owned_run_locked(&podman, paths, &ephemeral_id, &token) {
            eprintln!("skybox: {error}");
        }
        return Err(code);
    }
    drop(lock);

    let container = container_name(&ephemeral_id);
    let result = run_chat(&podman, &container);
    let cleanup = cleanup_owned_run(&podman, paths, &ephemeral_id, &token);
    match (result, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        (Ok(()), Err(error)) => {
            eprintln!("skybox: {error}");
            Err(1)
        }
        (Err(code), Ok(())) => Err(code),
        (Err(code), Err(error)) => {
            eprintln!("skybox: {error}");
            Err(code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(temp: &tempfile::TempDir) -> Paths {
        Paths {
            home: temp.path().join("home"),
            data_home: temp.path().join("data"),
            state_home: temp.path().join("state"),
            config_home: temp.path().join("config"),
            runtime_home: temp.path().join("run"),
        }
    }

    #[test]
    fn run_tokens_are_unique_and_private() {
        let first = new_run_token().unwrap();
        let second = new_run_token().unwrap();
        assert_ne!(first, second);
        assert!(!first.is_empty());
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let id = "e-app-0123456789ab";
        session::ensure_private_dir(&paths.ephemeral_dir(id)).unwrap();
        write_run_token(&paths, id, &first).unwrap();
        assert_eq!(read_run_token(&paths, id).as_deref(), Some(first.as_str()));
        let metadata = fs::metadata(token_path(&paths, id)).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn old_run_cleanup_skips_a_slot_owned_by_a_newer_token() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let id = "e-app-0123456789ab";
        session::ensure_private_dir(&paths.ephemeral_dir(id)).unwrap();
        write_run_token(&paths, id, "newer-token").unwrap();
        // No podman invocation should happen when the directory token differs.
        let result = cleanup_owned_run(Path::new("/nonexistent/podman"), &paths, id, "older-token");
        assert_eq!(result, Ok(()));
        assert!(paths.ephemeral_dir(id).exists());
        assert_eq!(read_run_token(&paths, id).as_deref(), Some("newer-token"));
    }

    #[test]
    fn slot_lock_is_private_and_blocks_a_second_holder_until_released() {
        use std::sync::mpsc;
        use std::time::Duration;

        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let id = "e-app-0123456789ab";
        let lock = acquire_slot_lock(&paths, id).unwrap();
        let lock_path = slot_lock_path(&paths, id);
        let metadata = fs::metadata(&lock_path).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);

        let paths_clone = paths.clone();
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            let second = acquire_slot_lock(&paths_clone, id).unwrap();
            done_tx.send(()).unwrap();
            drop(second);
        });
        started_rx.recv().unwrap();
        assert!(
            done_rx.recv_timeout(Duration::from_millis(150)).is_err(),
            "second lock holder must block while the first lock is held"
        );
        drop(lock);
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("second lock holder should acquire after release");
        waiter.join().unwrap();
    }
}
