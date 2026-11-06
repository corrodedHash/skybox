use std::env;
use std::path::PathBuf;
use std::process::Command;

use crate::exec::status_ok;

/// Host-side configuration that does not change per run.
///
/// Per-run choices (`--port`, `--mem`, …) live on the `up`/`down` contexts; this
/// struct is only the environment, paths and pinned image.
#[derive(Clone, Debug)]
pub struct Config {
    pub dry_run: bool,
    pub sudo: bool,

    pub root: PathBuf,
    pub images: PathBuf,
    pub runs: PathBuf,
    pub base: PathBuf,

    pub libvirt_uri: String,
    pub qemu_user: String,
    pub domain_prefix: String,

    pub base_url: String,
    pub base_sha512: String,
    pub base_size: u64,

    pub ssh_port: u16,
    pub ssh_port_max: u16,

    pub state: PathBuf,
    pub agent_user: String,
    pub agent_home: PathBuf,
    pub ssh_dir: PathBuf,
}

impl Config {
    pub fn from_env() -> Self {
        let root = env_path("VM_ROOT", "/var/lib/opencode-vm");
        let images = root.join("images");
        let base = images.join("base.qcow2");
        let runs = root.join("runs");
        let state = env_path_opt("VM_STATE").unwrap_or_else(|| {
            env_path_opt("XDG_STATE_HOME")
                .unwrap_or_else(|| home_dir().join(".local/state"))
                .join("opencode-vm")
        });
        let agent_user = env_string("VM_AGENT_USER", "opencode-agent");
        let agent_home = env_path_opt("VM_AGENT_HOME")
            .or_else(|| getent_home(&agent_user))
            .unwrap_or_else(|| PathBuf::from("/var/lib/opencode-agent/home"));
        let ssh_dir = agent_home.join(".ssh").join("opencode-vm");
        let ssh_port = env_u64("VM_SSH_PORT", 4097).min(u16::MAX as u64) as u16;
        let ssh_port_max = env_u64(
            "VM_SSH_PORT_MAX",
            (ssh_port as u64).saturating_add(100).min(u16::MAX as u64),
        )
        .max(ssh_port as u64)
        .min(u16::MAX as u64) as u16;

        Self {
            dry_run: env_flag("DRY_RUN"),
            sudo: real_uid() != 0,
            root,
            images,
            runs,
            base,
            libvirt_uri: env_string("LIBVIRT_URI", "qemu:///system"),
            qemu_user: env_string("VM_QEMU_USER", "libvirt-qemu"),
            domain_prefix: env_string("VM_DOMAIN_PREFIX", "opencode-vm"),
            base_url: env_string(
                "VM_BASE_URL",
                "https://cloud.debian.org/images/cloud/trixie/20261103-2651/debian-13-genericcloud-amd64-20261103-2651.qcow2",
            ),
            base_sha512: env_string(
                "VM_BASE_SHA512",
                "d25999de0770d4cde1be72c299ba3ad94eac7ea8fd4d18f8cc86c69df69337e2e8a91d64465a9bfd8f2a78c566fcbcb0842eacc91c09efdef72d719d9f13b535",
            ),
            base_size: env_u64("VM_BASE_SIZE", 341_180_416),
            ssh_port,
            ssh_port_max,
            state,
            agent_user,
            agent_home,
            ssh_dir,
        }
    }

    pub fn base_size_mib(&self) -> u64 {
        self.base_size / 1024 / 1024
    }

    pub fn domain_name(&self, id: &str) -> String {
        format!("{}-{}", self.domain_prefix, id)
    }

    pub fn run_dir(&self, id: &str) -> PathBuf {
        self.runs.join(id)
    }

    pub fn key_dir(&self, id: &str) -> PathBuf {
        self.state.join("keys").join(id)
    }

    pub fn records_dir(&self) -> PathBuf {
        self.state.join("vms")
    }

    pub fn record_path(&self, id: &str) -> PathBuf {
        self.records_dir().join(format!("{id}.json"))
    }

    pub fn lock_path(&self) -> PathBuf {
        self.state.join("lock")
    }

    pub fn last_id_path(&self) -> PathBuf {
        self.state.join("last-id")
    }

    pub fn agent_run_dir(&self, id: &str) -> PathBuf {
        self.ssh_dir.join(id)
    }

    pub fn agent_key(&self, id: &str) -> PathBuf {
        self.agent_run_dir(id).join("id_ed25519")
    }

    pub fn agent_known_hosts(&self, id: &str) -> PathBuf {
        self.agent_run_dir(id).join("known_hosts")
    }

    pub fn agent_status(&self, id: &str) -> PathBuf {
        self.agent_run_dir(id).join("status")
    }

    pub fn agent_status_all(&self) -> PathBuf {
        self.ssh_dir.join("status")
    }
}

#[cfg(test)]
pub(crate) fn test_config() -> Config {
    Config {
        dry_run: false,
        sudo: false,
        root: PathBuf::from("/tmp/opencode-vm-test"),
        images: PathBuf::from("/tmp/opencode-vm-test/images"),
        runs: PathBuf::from("/tmp/opencode-vm-test/runs"),
        base: PathBuf::from("/tmp/opencode-vm-test/images/base.qcow2"),
        libvirt_uri: "qemu:///system".to_string(),
        qemu_user: "libvirt-qemu".to_string(),
        domain_prefix: "opencode-vm".to_string(),
        base_url: "https://example.invalid/base.qcow2".to_string(),
        base_sha512: "00".to_string(),
        base_size: 0,
        ssh_port: 4097,
        ssh_port_max: 4197,
        state: PathBuf::from("/tmp/opencode-vm-test/state"),
        agent_user: "opencode-agent".to_string(),
        agent_home: PathBuf::from("/var/lib/opencode-agent/home"),
        ssh_dir: PathBuf::from("/var/lib/opencode-agent/home/.ssh/opencode-vm"),
    }
}

fn env_string(name: &str, default: &str) -> String {
    env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn env_path(name: &str, default: &str) -> PathBuf {
    env_path_opt(name).unwrap_or_else(|| PathBuf::from(default))
}

fn env_path_opt(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn env_u64(name: &str, default: u64) -> u64 {
    env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn env_flag(name: &str) -> bool {
    matches!(
        env::var(name).ok().as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

fn home_dir() -> PathBuf {
    env_path_opt("HOME").unwrap_or_else(|| PathBuf::from("."))
}

fn real_uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

pub fn getent_home(user: &str) -> Option<PathBuf> {
    let out = Command::new("getent")
        .args(["passwd", user])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout);
    let home = line.trim_end().split(':').nth(5)?;
    if home.is_empty() {
        None
    } else {
        Some(PathBuf::from(home))
    }
}

pub fn getent_ok(args: &[&str]) -> bool {
    let mut cmd = Command::new("getent");
    cmd.args(args);
    status_ok(cmd)
}
