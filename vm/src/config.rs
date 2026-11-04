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
            ssh_port: env_u64("VM_SSH_PORT", 4097) as u16,
            state,
            agent_user,
            agent_home,
            ssh_dir,
        }
    }

    pub fn base_size_mib(&self) -> u64 {
        self.base_size / 1024 / 1024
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
