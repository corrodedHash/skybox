//! Human-owned capability bridge process management and host-side origin
//! snapshots.
//!
//! One bridge/socket belongs to a session. The bridge reads the host-only
//! record on every call; its socket is the only bridge artifact exposed to
//! the container.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use rustix::process::{kill_process, Pid, Signal};

use crate::atomic::{write_atomic, AtomicWrite, AtomicWriteError};
use crate::install;
use crate::paths::Paths;
use crate::podman::{find_in_path, is_executable};
use crate::session::{ensure_private_dir, validate_export_name};

pub const BRIDGE_SOCKET_NAME: &str = "bridge.sock";

/// Resolve `skybox-bridge` from the compiled install layout. `SKYBOX_BRIDGE`
/// is a developer/test override, not user configuration.
pub fn bridge_binary() -> PathBuf {
    install::env_path_override_or("SKYBOX_BRIDGE", || install::layout().skybox_bridge_binary())
}

pub fn bridge_socket_path(paths: &Paths, session_id: &str) -> PathBuf {
    paths
        .session_runtime_dir(session_id)
        .join(BRIDGE_SOCKET_NAME)
}

pub fn bridge_pid_file(state_dir: &Path) -> PathBuf {
    state_dir.join("bridge.pid")
}

/// Pure origin-record JSON encoder.
pub fn origin_record(source: &str, remote: &str) -> String {
    format!(
        "{{\"source\":{},\"remote\":{}}}\n",
        serde_json::Value::String(source.to_owned()),
        serde_json::Value::String(remote.to_owned())
    )
}

pub fn git_remote(project: &Path) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(project)
        .args(["config", "--get", "remote.origin.url"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let remote = String::from_utf8_lossy(&output.stdout)
        .trim_end_matches('\n')
        .to_owned();
    if remote.is_empty() {
        None
    } else {
        Some(remote)
    }
}

/// Snapshot `remote.origin.url` on the host into
/// `<state-dir>/origins/<export-name>`; remove any stale snapshot when the
/// project has no origin remote. Never writes inside the project tree.
pub fn snapshot_origin(state_dir: &Path, export_name: &str, project: &Path) -> Result<(), String> {
    if !validate_export_name(export_name) {
        return Err(format!("invalid export name `{export_name}`"));
    }
    ensure_private_dir(state_dir)?;
    let origins = state_dir.join("origins");
    ensure_private_dir(&origins)?;
    let record = origins.join(export_name);
    let Some(remote) = git_remote(project) else {
        match fs::remove_file(&record) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(format!(
                    "could not remove stale origin snapshot {}: {error}",
                    record.display()
                ))
            }
        }
    };
    let source = project.to_string_lossy().into_owned();
    let contents = origin_record(&source, &remote);
    write_atomic(AtomicWrite {
        target: &record,
        contents: contents.as_bytes(),
        mode: 0o600,
        create_parents: false,
    })
    .map_err(|error| match error {
        AtomicWriteError::TempSymlink(path) => {
            format!("{} must not be a symlink", path.display())
        }
        AtomicWriteError::Write(error) => {
            format!(
                "could not write origin snapshot {}: {error}",
                record.display()
            )
        }
        AtomicWriteError::Publish(error) => {
            format!(
                "could not publish origin snapshot {}: {error}",
                record.display()
            )
        }
    })
}

/// Args passed to `skybox-bridge` after the binary.
pub fn bridge_launch_args(
    socket: &Path,
    state_dir: &Path,
    provenance_dir: &Path,
) -> Vec<OsString> {
    vec![
        "--socket".into(),
        socket.as_os_str().to_owned(),
        "--state-dir".into(),
        state_dir.as_os_str().to_owned(),
        "--provenance-dir".into(),
        provenance_dir.as_os_str().to_owned(),
    ]
}

fn process_alive(pid: u32) -> bool {
    Path::new("/proc").join(pid.to_string()).exists()
}

fn process_matches_state_dir(pid: u32, state_dir: &Path) -> bool {
    let Ok(bytes) = fs::read(Path::new("/proc").join(pid.to_string()).join("cmdline")) else {
        return false;
    };
    let expected = state_dir.as_os_str().as_encoded_bytes();
    let has_flag = bytes
        .split(|byte| *byte == 0)
        .any(|argument| argument == b"--state-dir");
    let has_dir = bytes
        .split(|byte| *byte == 0)
        .any(|argument| argument == expected);
    has_flag && has_dir
}

fn read_pid(path: &Path) -> Option<u32> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Start or reuse the session's one bridge. Returns an error message (the
/// caller reports capabilities disabled) when the bridge cannot start.
pub fn start_session_bridge(
    paths: &Paths,
    session_id: &str,
    state_dir: &Path,
) -> Result<(), String> {
    let runtime_dir = paths.session_runtime_dir(session_id);
    ensure_private_dir(&runtime_dir)?;
    let socket = runtime_dir.join(BRIDGE_SOCKET_NAME);
    let pid_file = bridge_pid_file(state_dir);
    if let Some(pid) = read_pid(&pid_file) {
        if process_alive(pid) && process_matches_state_dir(pid, state_dir) {
            if socket_exists(paths, session_id) {
                return Ok(());
            }
            // A live bridge without its socket is unhealthy: stop and restart.
            if let Some(pid) = Pid::from_raw(pid as i32) {
                let _ = kill_process(pid, Signal::TERM);
            }
            wait_for_exit(pid, Duration::from_secs(1));
        }
    }

    let bridge = bridge_binary();
    if !is_executable(&bridge) {
        return Err(format!(
            "{} not found; capabilities disabled",
            bridge.display()
        ));
    }
    let Some(setsid) = find_in_path("setsid") else {
        return Err("setsid not found; capabilities disabled".to_owned());
    };

    let log_path = state_dir.join("bridge.log");
    if let Ok(metadata) = fs::symlink_metadata(&log_path) {
        if metadata.file_type().is_symlink() {
            return Err(format!("{} must not be a symlink", log_path.display()));
        }
    }
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&log_path)
        .map_err(|error| format!("could not open {}: {error}", log_path.display()))?;
    fs::set_permissions(&log_path, fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("could not secure {}: {error}", log_path.display()))?;
    let log_error = log
        .try_clone()
        .map_err(|error| format!("could not duplicate bridge log handle: {error}"))?;

    let _ = fs::remove_file(&pid_file);
    let provenance_dir = paths.state_home.join("skybox");
    let mut command = Command::new(setsid);
    command.arg("--fork").arg(&bridge);
    command.args(bridge_launch_args(&socket, state_dir, &provenance_dir));
    command
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_error));
    let status = command.status().map_err(|error| {
        format!(
            "could not start {}: {error}; capabilities disabled",
            bridge.display()
        )
    })?;
    if !status.success() {
        return Err(format!(
            "skybox-bridge launcher exited with {}; capabilities disabled",
            status.code().unwrap_or(1)
        ));
    }
    // The bridge writes its pid file only after binding the socket; waiting
    // for it makes `--bridge` deterministic and surfaces immediate failures.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if read_pid(&pid_file).is_some() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "bridge did not start listening (see {}); capabilities disabled",
                log_path.display()
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_exit(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !process_alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    !process_alive(pid)
}

/// Stop the session's bridge (if any) and remove its socket/runtime files.
/// Persistent session state, origins and audit log are preserved.
pub fn stop_session_bridge(
    paths: &Paths,
    session_id: &str,
    state_dir: &Path,
) -> Result<(), String> {
    let pid_file = bridge_pid_file(state_dir);
    if let Some(pid) = read_pid(&pid_file) {
        if process_alive(pid) && process_matches_state_dir(pid, state_dir) {
            let raw = pid;
            if let Ok(pid) = Pid::from_raw(raw as i32).ok_or(()) {
                let _ = kill_process(pid, Signal::TERM);
                if !wait_for_exit(raw, Duration::from_secs(1)) {
                    let _ = kill_process(pid, Signal::KILL);
                    let _ = wait_for_exit(raw, Duration::from_secs(1));
                }
            }
        }
    }
    match fs::remove_file(&pid_file) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("could not remove {}: {error}", pid_file.display())),
    }
    let runtime_dir = paths.session_runtime_dir(session_id);
    let socket = runtime_dir.join(BRIDGE_SOCKET_NAME);
    match fs::remove_file(&socket) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("could not remove {}: {error}", socket.display())),
    }
    let _ = fs::remove_dir(&runtime_dir);
    Ok(())
}

pub fn socket_exists(paths: &Paths, session_id: &str) -> bool {
    fs::symlink_metadata(bridge_socket_path(paths, session_id))
        .map(|metadata| metadata.file_type().is_socket())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn spawn_retrying(command: &mut Command) -> std::process::Child {
        for attempt in 0..100 {
            match command.spawn() {
                Ok(child) => return child,
                Err(error)
                    if error.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 99 =>
                {
                    std::thread::yield_now();
                }
                Err(error) => panic!("could not spawn command: {error}"),
            }
        }
        unreachable!("bounded retry loop returns or panics")
    }

    // Close the file before renaming so it is never executable while open for writing.
    fn write_executable(path: &Path, contents: &str) {
        use std::io::Write;
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let parent = path.parent().unwrap();
        let temporary = parent.join(format!(
            ".{}.{}.{}.tmp",
            path.file_name().unwrap().to_string_lossy(),
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .unwrap();
            file.write_all(contents.as_bytes()).unwrap();
            file.set_permissions(fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        fs::rename(&temporary, path).unwrap();
    }

    fn paths(temp: &tempfile::TempDir) -> Paths {
        Paths {
            home: temp.path().join("home"),
            data_home: temp.path().join("data"),
            state_home: temp.path().join("state"),
            config_home: temp.path().join("config"),
            runtime_home: temp.path().join("run"),
        }
    }

    #[test]
    fn origin_record_escapes_fields_and_snapshot_round_trips() {
        let record = origin_record("/home/me/project", "git@github.com:me/repo.git");
        let parsed: serde_json::Value = serde_json::from_str(&record).unwrap();
        assert_eq!(parsed["source"], "/home/me/project");
        assert_eq!(parsed["remote"], "git@github.com:me/repo.git");
        assert!(record.ends_with('\n'));

        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        fs::create_dir_all(&project).unwrap();
        Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(["init", "--quiet"])
            .status()
            .unwrap();
        Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(["remote", "add", "origin", "git@github.com:owner/repo.git"])
            .status()
            .unwrap();
        let state = temp.path().join("state");
        snapshot_origin(&state, "project", &project).unwrap();
        let snapshot = fs::read_to_string(state.join("origins/project")).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&snapshot).unwrap();
        assert_eq!(parsed["remote"], "git@github.com:owner/repo.git");
        assert_eq!(
            fs::metadata(state.join("origins/project"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(["remote", "remove", "origin"])
            .status()
            .unwrap();
        snapshot_origin(&state, "project", &project).unwrap();
        assert!(!state.join("origins/project").exists());
    }

    #[test]
    fn snapshot_rejects_invalid_export_names_and_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("p");
        fs::create_dir_all(&project).unwrap();
        assert!(snapshot_origin(temp.path(), "../escape", &project).is_err());
        let state = temp.path().join("state");
        let elsewhere = temp.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        ensure_private_dir(&state).unwrap();
        std::os::unix::fs::symlink(&elsewhere, state.join("origins")).unwrap();
        let error = snapshot_origin(&state, "project", &project).unwrap_err();
        assert!(error.contains("symlink"), "{error}");
    }

    #[test]
    fn bridge_launch_args_are_session_scoped() {
        let args: Vec<String> = bridge_launch_args(
            Path::new("/run/u/skybox/sessions/id/bridge.sock"),
            Path::new("/state/u/skybox/sessions/id"),
            Path::new("/state/u/skybox"),
        )
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
        assert_eq!(
            args,
            [
                "--socket",
                "/run/u/skybox/sessions/id/bridge.sock",
                "--state-dir",
                "/state/u/skybox/sessions/id",
                "--provenance-dir",
                "/state/u/skybox"
            ]
        );
        assert!(!args.iter().any(|arg| arg.contains("allow-uid")
            || arg.contains("allow-gid")
            || arg.contains("projects-root")));
    }

    #[test]
    fn stop_bridge_stops_only_matching_bridge_and_removes_runtime_files() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let session_id = "app-0123456789ab";
        let state = paths.session_state_dir(session_id);
        let runtime = paths.session_runtime_dir(session_id);
        ensure_private_dir(&state).unwrap();
        ensure_private_dir(&runtime).unwrap();
        let socket = runtime.join(BRIDGE_SOCKET_NAME);
        fs::write(&socket, b"placeholder").unwrap();
        let script = temp.path().join("fake-bridge");
        write_executable(&script, "#!/bin/sh\nsleep 30\n");
        let mut child = spawn_retrying(Command::new(&script).arg("--state-dir").arg(&state));
        let pid = child.id();
        fs::write(bridge_pid_file(&state), format!("{pid}\n")).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !process_matches_state_dir(pid, &state) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(process_matches_state_dir(pid, &state));
        stop_session_bridge(&paths, session_id, &state).unwrap();
        let status = child.wait().unwrap();
        assert!(!status.success());
        assert!(!socket.exists());
        assert!(!runtime.exists());
        assert!(!bridge_pid_file(&state).exists());
        assert!(state.exists());
    }

    #[test]
    fn start_bridge_reuses_a_matching_live_bridge() {
        use std::os::unix::net::UnixListener;

        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let session_id = "app-0123456789ab";
        let state = paths.session_state_dir(session_id);
        let runtime = paths.session_runtime_dir(session_id);
        ensure_private_dir(&state).unwrap();
        ensure_private_dir(&runtime).unwrap();
        let socket = runtime.join(BRIDGE_SOCKET_NAME);
        let _listener = UnixListener::bind(&socket).unwrap();

        let script = temp.path().join("fake-bridge");
        write_executable(&script, "#!/bin/sh\nsleep 30\n");
        let mut child = spawn_retrying(Command::new(&script).arg("--state-dir").arg(&state));
        let pid = child.id();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !process_matches_state_dir(pid, &state) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(process_matches_state_dir(pid, &state));
        fs::write(bridge_pid_file(&state), format!("{pid}\n")).unwrap();

        start_session_bridge(&paths, session_id, &state).unwrap();
        assert_eq!(read_pid(&bridge_pid_file(&state)), Some(pid));

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn start_bridge_missing_binary_reports_capabilities_disabled() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let session_id = "app-0123456789ab";
        let state = paths.session_state_dir(session_id);
        ensure_private_dir(&state).unwrap();
        // Override to a missing path via env; restore afterwards.
        let previous = std::env::var_os("SKYBOX_BRIDGE");
        std::env::set_var("SKYBOX_BRIDGE", temp.path().join("missing-bridge"));
        let result = start_session_bridge(&paths, session_id, &state);
        if let Some(value) = previous {
            std::env::set_var("SKYBOX_BRIDGE", value);
        } else {
            std::env::remove_var("SKYBOX_BRIDGE");
        }
        let error = result.unwrap_err();
        assert!(error.contains("capabilities disabled"), "{error}");
    }
}
