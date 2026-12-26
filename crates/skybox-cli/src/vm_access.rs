//! Session-scoped delivery of disposable-VM SSH access.
//!
//! The VM crate keeps canonical SSH material under
//! `$XDG_DATA_HOME/skybox/vm/ssh`. Each session gets a private copy of the
//! derived `container/` view under its runtime directory (`vm/`), which is
//! already mounted read-only at `/run/skybox`; no host SSH tree or VM state
//! directory is bind-mounted. Session containers reach the host-loopback VM
//! ports through pasta's scoped `-T` forwarding for the configured VM port
//! range only.

use std::env;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use crate::atomic::{write_atomic, AtomicWrite, AtomicWriteError};
use crate::config::{NetworkMode, NetworkPolicy};
use crate::paths::Paths;
use crate::session;

pub const CONTAINER_SSH_INCLUDE: &str = "/run/skybox/vm/config";
const MARKER_BEGIN: &str = "# >>> skybox-vm:include >>>";
const MARKER_END: &str = "# <<< skybox-vm:include <<<";
const DEFAULT_SSH_PORT: u16 = 4097;

fn env_port(lookup: &impl Fn(&str) -> Option<String>, name: &str) -> Option<u16> {
    lookup(name)
        .filter(|value| !value.is_empty())
        .and_then(|value| value.parse::<u64>().ok())
        .map(|value| value.min(u16::MAX as u64) as u16)
}

fn port_range_from_lookup(lookup: impl Fn(&str) -> Option<String>) -> (u16, u16) {
    let start = env_port(&lookup, "VM_SSH_PORT").unwrap_or(DEFAULT_SSH_PORT);
    let default_max = start.saturating_add(100);
    let max = env_port(&lookup, "VM_SSH_PORT_MAX")
        .unwrap_or(default_max)
        .max(start);
    (start, max)
}

/// The VM SSH port range a new session container will be able to reach.
/// Mirrors `vm/src/config.rs` (`VM_SSH_PORT` / `VM_SSH_PORT_MAX`).
pub fn planned_port_range() -> (u16, u16) {
    port_range_from_lookup(|name| env::var(name).ok())
}

pub fn network_arg_for_range(start: u16, max: u16) -> String {
    format!("--network=pasta:-T,{start}-{max}")
}

/// Pasta `-T` maps only the configured VM loopback port range from the
/// container's loopback to the host's loopback; the VM's passt forward stays
/// bound to `127.0.0.1` and is not exposed to the LAN or other containers.
pub fn network_arg() -> String {
    let (start, max) = planned_port_range();
    network_arg_for_range(start, max)
}

/// Rootless pasta argument for an opt-in `host-only` network policy: IPv4
/// only, outbound binds to host loopback, DNS/ICMP/UDP disabled, and only the
/// explicitly listed host-loopback TCP ports forwarded. The VM SSH range is
/// deliberately omitted because a VM guest has open egress.
pub fn host_only_network_arg(ports: &[u16]) -> String {
    let mut arg =
        String::from("--network=pasta:--ipv4-only,-o,127.0.0.1,-D,none,--no-icmp,--no-udp");
    for port in ports {
        arg.push_str(&format!(",-T,{port}"));
    }
    arg
}

pub fn network_arg_for_policy(policy: &NetworkPolicy) -> String {
    match policy.mode {
        NetworkMode::Open => network_arg(),
        NetworkMode::HostOnly => host_only_network_arg(&policy.host_loopback_ports),
    }
}

fn strip_managed(text: &str) -> String {
    let mut out = String::new();
    let mut skip = false;
    for line in text.lines() {
        if line.starts_with("# >>> skybox-vm") {
            skip = true;
            continue;
        }
        if line.starts_with("# <<< skybox-vm") {
            skip = false;
            continue;
        }
        if !skip {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn include_block() -> String {
    format!(
        "{MARKER_BEGIN}\n\
         # managed by skybox; includes this session's staged VM SSH config\n\
         Include {CONTAINER_SSH_INCLUDE}\n\
         {MARKER_END}\n"
    )
}

/// Ensure the session home's `~/.ssh/config` includes the staged VM config.
/// This writes only the session's own home (mounted as the container `$HOME`)
/// and preserves any non-managed content; the human's host `~/.ssh` is never
/// touched.
pub fn ensure_session_ssh_config(home: &Path) -> Result<(), String> {
    let ssh_dir = home.join(".ssh");
    session::ensure_private_dir(&ssh_dir)?;
    let config = ssh_dir.join("config");
    session::ensure_private_file(&config, "")?;
    let existing = fs::read_to_string(&config)
        .map_err(|error| format!("could not read {}: {error}", config.display()))?;
    let contents = format!("{}{}", include_block(), strip_managed(&existing));
    write_atomic(AtomicWrite {
        target: &config,
        contents: contents.as_bytes(),
        mode: 0o600,
        create_parents: false,
    })
    .map_err(|error| match error {
        AtomicWriteError::TempSymlink(path) => format!("{} must not be a symlink", path.display()),
        AtomicWriteError::Write(error) => {
            format!("could not write {}: {error}", config.display())
        }
        AtomicWriteError::Publish(error) => {
            format!("could not publish {}: {error}", config.display())
        }
    })
}

fn write_file(path: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .map_err(|error| format!("could not create {}: {error}", path.display()))?;
    file.write_all(bytes)
        .map_err(|error| format!("could not write {}: {error}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|error| format!("could not chmod {}: {error}", path.display()))
}

fn remove_path(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() => fs::remove_dir_all(path)
            .map_err(|error| format!("could not remove {}: {error}", path.display())),
        Ok(_) => fs::remove_file(path)
            .map_err(|error| format!("could not remove {}: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("could not stat {}: {error}", path.display())),
    }
}

fn copy_snapshot_tree(source: &Path, dest: &Path) -> Result<(), String> {
    let entries = fs::read_dir(source)
        .map_err(|error| format!("could not read {}: {error}", source.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("could not read {}: {error}", source.display()))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|error| format!("could not stat {}: {error}", path.display()))?;
        let target = dest.join(entry.file_name());
        if file_type.is_symlink() {
            return Err(format!("{} must not be a symlink", path.display()));
        } else if file_type.is_dir() {
            session::ensure_private_dir(&target)?;
            copy_snapshot_tree(&path, &target)?;
        } else if file_type.is_file() {
            let bytes = fs::read(&path)
                .map_err(|error| format!("could not read {}: {error}", path.display()))?;
            write_file(&target, &bytes, 0o600)?;
        } else {
            return Err(format!(
                "{} is not a regular file or directory",
                path.display()
            ));
        }
    }
    Ok(())
}

fn publish_snapshot(temporary: &Path, dest: &Path) -> Result<(), String> {
    match fs::symlink_metadata(dest) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(format!("{} must not be a symlink", dest.display()));
        }
        Ok(metadata) if !metadata.is_dir() => {
            return Err(format!("{} is not a directory", dest.display()));
        }
        Ok(_) => {
            rustix::fs::renameat_with(
                rustix::fs::CWD,
                temporary,
                rustix::fs::CWD,
                dest,
                rustix::fs::RenameFlags::EXCHANGE,
            )
            .map_err(|error| format!("could not swap {}: {error}", dest.display()))?;
            remove_path(temporary)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::rename(temporary, dest)
                .map_err(|error| format!("could not publish {}: {error}", dest.display()))?;
        }
        Err(error) => return Err(format!("could not stat {}: {error}", dest.display())),
    }
    Ok(())
}

/// Refresh `runtime_dir/vm` from the VM crate's container-facing snapshot.
/// The swap happens inside the session runtime directory, so a running
/// container sees updates through its existing read-only `/run/skybox` mount.
pub fn stage_runtime_snapshot(paths: &Paths, runtime_dir: &Path) -> Result<(), String> {
    let source = paths.data_home.join("skybox/vm/ssh/container");
    let dest = runtime_dir.join("vm");
    match fs::symlink_metadata(&source) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(format!("{} must not be a symlink", source.display()));
        }
        Ok(metadata) if !metadata.is_dir() => {
            return Err(format!("{} is not a directory", source.display()));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return remove_path(&dest);
        }
        Err(error) => return Err(format!("could not stat {}: {error}", source.display())),
    }

    session::ensure_private_dir(runtime_dir)?;
    let temporary = runtime_dir.join(format!(".vm.tmp.{}", std::process::id()));
    remove_path(&temporary)?;
    let result = (|| -> Result<(), String> {
        session::ensure_private_dir(&temporary)?;
        copy_snapshot_tree(&source, &temporary)?;
        publish_snapshot(&temporary, &dest)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = remove_path(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(root: &Path) -> Paths {
        Paths {
            home: root.join("home"),
            data_home: root.join("data"),
            state_home: root.join("state"),
            config_home: root.join("config"),
            runtime_home: root.join("run"),
        }
    }

    #[test]
    fn network_argument_is_scoped_to_the_vm_port_range() {
        let arg = network_arg_for_range(4097, 4197);
        assert_eq!(arg, "--network=pasta:-T,4097-4197");
        assert!(!arg.contains("--map-host-loopback"));
        assert!(!arg.contains("--network=host"));
    }

    #[test]
    fn host_only_network_argument_restricts_egress_and_forwards_only_listed_ports() {
        let arg = host_only_network_arg(&[11434, 8080]);
        assert_eq!(
            arg,
            "--network=pasta:--ipv4-only,-o,127.0.0.1,-D,none,--no-icmp,--no-udp,-T,11434,-T,8080"
        );
        assert!(!arg.contains("4097-4197"));
        assert!(!arg.contains("--network=host"));
        assert!(!arg.contains("--map-host-loopback"));
        assert!(!arg.contains("--map-gw"));
        assert_eq!(
            host_only_network_arg(&[]),
            "--network=pasta:--ipv4-only,-o,127.0.0.1,-D,none,--no-icmp,--no-udp"
        );
    }

    #[test]
    fn policy_selector_keeps_open_behavior_and_uses_host_only_rules() {
        let open = network_arg_for_policy(&NetworkPolicy::default());
        assert_eq!(open, network_arg());
        assert!(open.starts_with("--network=pasta:-T,"));
        let host_only = network_arg_for_policy(&NetworkPolicy {
            mode: NetworkMode::HostOnly,
            host_loopback_ports: vec![11434],
        });
        assert_eq!(host_only, host_only_network_arg(&[11434]));
    }

    #[test]
    fn planned_port_range_mirrors_vm_defaults_and_env_caps() {
        assert_eq!(port_range_from_lookup(|_| None), (4097, 4197));
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned())
            }
        };
        assert_eq!(
            port_range_from_lookup(env(&[("VM_SSH_PORT", "5000")])),
            (5000, 5100)
        );
        assert_eq!(
            port_range_from_lookup(env(
                &[("VM_SSH_PORT", "5000"), ("VM_SSH_PORT_MAX", "4000"),]
            )),
            (5000, 5000)
        );
        assert_eq!(
            port_range_from_lookup(env(&[("VM_SSH_PORT", "70000")])),
            (u16::MAX, u16::MAX)
        );
    }

    #[test]
    fn session_ssh_config_adds_include_and_preserves_human_session_lines() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let ssh = home.join(".ssh");
        fs::create_dir_all(&ssh).unwrap();
        fs::write(
            ssh.join("config"),
            concat!(
                "# >>> skybox-vm:include >>>\n",
                "Include /old\n",
                "# <<< skybox-vm:include <<<\n",
                "Host example\n",
                "    User me\n",
            ),
        )
        .unwrap();

        ensure_session_ssh_config(&home).unwrap();

        let text = fs::read_to_string(ssh.join("config")).unwrap();
        assert_eq!(text.matches("Include /run/skybox/vm/config").count(), 1);
        assert!(!text.contains("Include /old"));
        assert!(text.contains("Host example\n    User me\n"));
        assert_eq!(
            fs::metadata(ssh.join("config"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        ensure_session_ssh_config(&home).unwrap();
        let again = fs::read_to_string(ssh.join("config")).unwrap();
        assert_eq!(again, text);
    }

    #[test]
    fn runtime_snapshot_copies_vm_material_and_removes_stale_runs() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let source = paths.data_home.join("skybox/vm/ssh/container");
        let run = source.join("run1");
        fs::create_dir_all(&run).unwrap();
        fs::write(source.join("config"), "Host vm-run1\n    Port 4097\n").unwrap();
        fs::write(run.join("id_ed25519"), "private key").unwrap();
        fs::write(run.join("known_hosts"), "known host").unwrap();

        let runtime = paths.runtime_home.join("skybox/sessions/session1");
        fs::create_dir_all(&runtime).unwrap();
        stage_runtime_snapshot(&paths, &runtime).unwrap();

        assert_eq!(
            fs::read_to_string(runtime.join("vm/config")).unwrap(),
            "Host vm-run1\n    Port 4097\n"
        );
        assert_eq!(
            fs::read_to_string(runtime.join("vm/run1/id_ed25519")).unwrap(),
            "private key"
        );
        assert_eq!(
            fs::metadata(runtime.join("vm/run1/id_ed25519"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        fs::remove_dir_all(&run).unwrap();
        fs::write(source.join("config"), "").unwrap();
        stage_runtime_snapshot(&paths, &runtime).unwrap();
        assert_eq!(fs::read_to_string(runtime.join("vm/config")).unwrap(), "");
        assert!(!runtime.join("vm/run1").exists());

        fs::remove_dir_all(&source).unwrap();
        stage_runtime_snapshot(&paths, &runtime).unwrap();
        assert!(!runtime.join("vm").exists());
    }

    #[test]
    fn failed_runtime_snapshot_leaves_the_existing_snapshot_intact() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let source = paths.data_home.join("skybox/vm/ssh/container");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("config"), "old config\n").unwrap();
        let runtime = paths.runtime_home.join("skybox/sessions/session1");
        fs::create_dir_all(&runtime).unwrap();
        stage_runtime_snapshot(&paths, &runtime).unwrap();

        fs::write(source.join("config"), "new config\n").unwrap();
        std::os::unix::fs::symlink("/etc/passwd", source.join("link")).unwrap();
        let error = stage_runtime_snapshot(&paths, &runtime).unwrap_err();
        assert!(error.contains("must not be a symlink"), "{error}");
        assert_eq!(
            fs::read_to_string(runtime.join("vm/config")).unwrap(),
            "old config\n"
        );
    }
}
