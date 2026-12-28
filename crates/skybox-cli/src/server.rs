//! Host-only per-session OpenCode server endpoint and password state.
//!
//! The state lives beside `record.json` under the session's host-only state
//! directory and is never mounted into the container. The password is passed
//! to the in-container server and host client through environment files/vars,
//! never through podman argv or container labels.

use std::fs::{self, File};
use std::io::Read;
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::atomic::{write_atomic, AtomicWrite, AtomicWriteError};
use crate::session::ensure_private_dir;

pub const CONTAINER_SERVER_PORT: u16 = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerState {
    pub host_port: u16,
    pub password: String,
}

pub fn state_path(state_dir: &Path) -> PathBuf {
    state_dir.join("server.json")
}

pub fn env_path(state_dir: &Path) -> PathBuf {
    state_dir.join("server.env")
}

pub fn url(state: &ServerState) -> String {
    format!("http://127.0.0.1:{}", state.host_port)
}

pub fn allocate_loopback_port() -> Result<u16, String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .map_err(|error| format!("could not allocate a loopback server port: {error}"))?;
    let port = listener
        .local_addr()
        .map_err(|error| format!("could not read the allocated loopback port: {error}"))?
        .port();
    Ok(port)
}

pub fn port_available(port: u16) -> bool {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
}

fn generate_password() -> Result<String, String> {
    let mut bytes = [0_u8; 32];
    File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|error| format!("could not generate an OpenCode server password: {error}"))?;
    Ok(hex::encode(bytes))
}

fn validate_private_file(path: &Path, label: &str) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(format!("{label} {} must not be a symlink", path.display()));
            }
            if !metadata.is_file() {
                return Err(format!("{label} {} is not a regular file", path.display()));
            }
            if metadata.uid() != rustix::process::geteuid().as_raw() {
                return Err(format!(
                    "{label} {} is not owned by the invoking user",
                    path.display()
                ));
            }
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("could not stat {}: {error}", path.display())),
    }
}

fn validate_env_text(state: &ServerState, text: &str) -> Result<(), String> {
    let expected = format!("OPENCODE_PASSWORD={}\n", state.password);
    if text != expected {
        return Err("server env file does not match server.json".to_owned());
    }
    Ok(())
}

/// Read private server state. `Ok(None)` means it has not been created yet;
/// corrupt or symlinked state is refused rather than silently rotated.
pub fn read_state(state_dir: &Path) -> Result<Option<ServerState>, String> {
    let path = state_path(state_dir);
    if !validate_private_file(&path, "server state")? {
        return Ok(None);
    }
    let text = fs::read_to_string(&path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    let value: Value = serde_json::from_str(&text).map_err(|error| {
        format!(
            "corrupt server state {}: invalid JSON: {error}",
            path.display()
        )
    })?;
    let Some(object) = value.as_object() else {
        return Err(format!(
            "corrupt server state {}: expected an object",
            path.display()
        ));
    };
    let host_port = object
        .get("host_port")
        .and_then(Value::as_u64)
        .and_then(|port| u16::try_from(port).ok())
        .filter(|port| *port != 0)
        .ok_or_else(|| {
            format!(
                "corrupt server state {}: invalid `host_port`",
                path.display()
            )
        })?;
    let password = object
        .get("password")
        .and_then(Value::as_str)
        .filter(|password| {
            !password.is_empty()
                && password.len() <= 256
                && !password
                    .bytes()
                    .any(|byte| byte.is_ascii_whitespace() || byte == b'=')
        })
        .ok_or_else(|| {
            format!(
                "corrupt server state {}: invalid `password`",
                path.display()
            )
        })?
        .to_owned();
    let state = ServerState {
        host_port,
        password,
    };

    let env_file = env_path(state_dir);
    if !validate_private_file(&env_file, "server env file")? {
        return Err(format!(
            "server env file {} is missing for existing server state",
            env_file.display()
        ));
    }
    let env_text = fs::read_to_string(&env_file)
        .map_err(|error| format!("could not read {}: {error}", env_file.display()))?;
    validate_env_text(&state, &env_text)
        .map_err(|error| format!("corrupt server env file {}: {error}", env_file.display()))?;
    Ok(Some(state))
}

fn write_private_file(path: &Path, contents: &str, label: &str) -> Result<(), String> {
    validate_private_file(path, label)?;
    write_atomic(AtomicWrite {
        target: path,
        contents: contents.as_bytes(),
        mode: 0o600,
        create_parents: false,
    })
    .map_err(|error| match error {
        AtomicWriteError::TempSymlink(path) => format!("{} must not be a symlink", path.display()),
        AtomicWriteError::Write(error) => {
            format!("could not write {}: {error}", path.display())
        }
        AtomicWriteError::Publish(error) => {
            format!("could not publish {}: {error}", path.display())
        }
    })
}

pub fn write_state(state_dir: &Path, state: &ServerState) -> Result<(), String> {
    ensure_private_dir(state_dir)?;
    let value = json!({
        "host_port": state.host_port,
        "password": state.password,
    });
    let mut text = value.to_string();
    text.push('\n');
    // Write the env file first so server.json is the commit point: a crash
    // before it leaves no state and the next launch can regenerate both.
    let env_text = format!("OPENCODE_PASSWORD={}\n", state.password);
    write_private_file(&env_path(state_dir), &env_text, "server env file")?;
    write_private_file(&state_path(state_dir), &text, "server state")?;
    Ok(())
}

/// Read existing state or create a new password/loopback port pair.
pub fn ensure_state(state_dir: &Path) -> Result<ServerState, String> {
    if let Some(state) = read_state(state_dir)? {
        return Ok(state);
    }
    let state = ServerState {
        host_port: allocate_loopback_port()?,
        password: generate_password()?,
    };
    write_state(state_dir, &state)?;
    Ok(state)
}

pub fn remove_state(state_dir: &Path) -> Result<(), String> {
    for path in [state_path(state_dir), env_path(state_dir)] {
        match fs::symlink_metadata(&path) {
            Ok(_) => fs::remove_file(&path)
                .map_err(|error| format!("could not remove {}: {error}", path.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("could not stat {}: {error}", path.display())),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn state_round_trips_with_private_files_and_env() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        let state = ensure_state(&state_dir).unwrap();
        assert_ne!(state.host_port, 0);
        assert_eq!(read_state(&state_dir).unwrap(), Some(state.clone()));
        assert_eq!(
            fs::metadata(state_path(&state_dir))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(env_path(&state_dir))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            fs::read_to_string(env_path(&state_dir)).unwrap(),
            format!("OPENCODE_PASSWORD={}\n", state.password)
        );
        let text = fs::read_to_string(state_path(&state_dir)).unwrap();
        assert!(!text.contains("container"));
    }

    #[test]
    fn corrupt_or_symlinked_state_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        ensure_private_dir(&state_dir).unwrap();
        fs::write(state_path(&state_dir), "not json").unwrap();
        assert!(read_state(&state_dir).unwrap_err().contains("corrupt"));

        write_state(
            &state_dir,
            &ServerState {
                host_port: 4000,
                password: "abc".to_owned(),
            },
        )
        .unwrap();
        fs::write(env_path(&state_dir), "OPENCODE_PASSWORD=wrong\n").unwrap();
        assert!(read_state(&state_dir)
            .unwrap_err()
            .contains("does not match"));

        let target = temp.path().join("elsewhere");
        fs::write(&target, "{}").unwrap();
        fs::remove_file(state_path(&state_dir)).unwrap();
        symlink(&target, state_path(&state_dir)).unwrap();
        assert!(read_state(&state_dir).unwrap_err().contains("symlink"));
    }

    #[test]
    fn remove_state_removes_both_files() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        ensure_state(&state_dir).unwrap();
        remove_state(&state_dir).unwrap();
        assert!(!state_path(&state_dir).exists());
        assert!(!env_path(&state_dir).exists());
        assert_eq!(read_state(&state_dir).unwrap(), None);
        remove_state(&state_dir).unwrap();
    }

    #[test]
    fn port_allocation_prefers_loopback_and_detects_conflicts() {
        let port = allocate_loopback_port().unwrap();
        assert_ne!(port, 0);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
        assert!(!port_available(port));
        drop(listener);
        assert!(port_available(port));
    }
}
