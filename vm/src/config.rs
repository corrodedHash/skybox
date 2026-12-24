use std::env;
use std::ffi::{OsStr, OsString};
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
    /// Host-only VM SSH material root (`$XDG_DATA_HOME/skybox/vm/ssh`).
    pub ssh_dir: PathBuf,
    /// Host runtime root (`$XDG_RUNTIME_DIR`) containing per-session runtime
    /// directories whose `vm/` subtrees receive the staged SSH material.
    pub runtime_home: PathBuf,
}

impl Config {
    pub fn from_env() -> Self {
        Self::from_lookup(|name| env::var_os(name), default_runtime_home(real_uid()))
    }

    /// Resolve config from an injectable environment lookup and runtime-home
    /// fallback. Tests use this instead of mutating the process environment.
    pub fn from_lookup<F>(lookup: F, runtime_fallback: PathBuf) -> Self
    where
        F: Fn(&str) -> Option<OsString>,
    {
        let path_opt = |name: &str| {
            lookup(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let string = |name: &str, default: &str| {
            lookup(name)
                .filter(|value| !value.is_empty())
                .and_then(|value| value.into_string().ok())
                .unwrap_or_else(|| default.to_string())
        };
        let u64_env = |name: &str, default: u64| {
            lookup(name)
                .filter(|value| !value.is_empty())
                .and_then(|value| value.into_string().ok())
                .and_then(|value| value.parse().ok())
                .unwrap_or(default)
        };
        let flag = |name: &str| {
            matches!(
                lookup(name).as_deref().and_then(OsStr::to_str),
                Some("1" | "true" | "yes" | "on")
            )
        };

        let root = path_opt("VM_ROOT").unwrap_or_else(|| PathBuf::from("/var/lib/opencode-vm"));
        let images = root.join("images");
        let base = images.join("base.qcow2");
        let runs = root.join("runs");
        let home = path_opt("HOME").unwrap_or_else(|| PathBuf::from("."));
        let data_home = path_opt("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share"));
        let state_home = path_opt("XDG_STATE_HOME").unwrap_or_else(|| home.join(".local/state"));
        let state = path_opt("VM_STATE").unwrap_or_else(|| state_home.join("skybox").join("vm"));
        let ssh_dir = data_home.join("skybox").join("vm").join("ssh");
        let runtime_home = path_opt("XDG_RUNTIME_DIR").unwrap_or(runtime_fallback);

        let ssh_port = u64_env("VM_SSH_PORT", 4097).min(u16::MAX as u64) as u16;
        let ssh_port_max = u64_env(
            "VM_SSH_PORT_MAX",
            (ssh_port as u64).saturating_add(100).min(u16::MAX as u64),
        )
        .max(ssh_port as u64)
        .min(u16::MAX as u64) as u16;

        Self {
            dry_run: flag("DRY_RUN"),
            sudo: real_uid() != 0,
            root,
            images,
            runs,
            base,
            libvirt_uri: string("LIBVIRT_URI", "qemu:///system"),
            qemu_user: string("VM_QEMU_USER", "libvirt-qemu"),
            domain_prefix: string("VM_DOMAIN_PREFIX", "opencode-vm"),
            base_url: string(
                "VM_BASE_URL",
                "https://cloud.debian.org/images/cloud/trixie/20261103-2651/debian-13-genericcloud-amd64-20261103-2651.qcow2",
            ),
            base_sha512: string(
                "VM_BASE_SHA512",
                "d25999de0770d4cde1be72c299ba3ad94eac7ea8fd4d18f8cc86c69df69337e2e8a91d64465a9bfd8f2a78c566fcbcb0842eacc91c09efdef72d719d9f13b535",
            ),
            base_size: u64_env("VM_BASE_SIZE", 341_180_416),
            ssh_port,
            ssh_port_max,
            state,
            ssh_dir,
            runtime_home,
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

    /// The host-facing ssh config under `$XDG_DATA_HOME/skybox/vm/ssh/config`.
    /// It is opt-in for manual host use (`ssh -F ...`) and is never included
    /// from `~/.ssh/config` by skybox.
    pub fn generated_ssh_config(&self) -> PathBuf {
        self.ssh_dir.join("config")
    }

    /// The container-facing snapshot tree copied into each session runtime
    /// directory and exposed read-only at `/run/skybox/vm`.
    pub fn container_ssh_dir(&self) -> PathBuf {
        self.ssh_dir.join("container")
    }

    /// The generated ssh config inside [`Self::container_ssh_dir`].
    pub fn container_ssh_config(&self) -> PathBuf {
        self.container_ssh_dir().join("config")
    }

    pub fn container_ssh_run_dir(&self, id: &str) -> PathBuf {
        self.container_ssh_dir().join(id)
    }

    pub fn container_ssh_key(&self, id: &str) -> PathBuf {
        self.container_ssh_run_dir(id).join("id_ed25519")
    }

    pub fn container_ssh_known_hosts(&self, id: &str) -> PathBuf {
        self.container_ssh_run_dir(id).join("known_hosts")
    }

    pub fn sessions_runtime_root(&self) -> PathBuf {
        self.runtime_home.join("skybox").join("sessions")
    }

    pub fn ssh_run_dir(&self, id: &str) -> PathBuf {
        self.ssh_dir.join(id)
    }

    pub fn ssh_key(&self, id: &str) -> PathBuf {
        self.ssh_run_dir(id).join("id_ed25519")
    }

    pub fn ssh_known_hosts(&self, id: &str) -> PathBuf {
        self.ssh_run_dir(id).join("known_hosts")
    }

    pub fn ssh_status(&self, id: &str) -> PathBuf {
        self.ssh_run_dir(id).join("status")
    }

    pub fn ssh_status_all(&self) -> PathBuf {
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
        ssh_dir: PathBuf::from("/tmp/opencode-vm-test/data/skybox/vm/ssh"),
        runtime_home: PathBuf::from("/tmp/opencode-vm-test/run"),
    }
}

fn real_uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

/// Match the launcher's runtime-directory fallback: `$XDG_RUNTIME_DIR`, then
/// an existing `/run/user/<uid>`, then a per-user temp directory.
fn default_runtime_home(uid: u32) -> PathBuf {
    let run_user = PathBuf::from(format!("/run/user/{uid}"));
    if run_user.is_dir() {
        run_user
    } else {
        env::temp_dir().join(format!("skybox-runtime-{uid}"))
    }
}

pub fn getent_ok(args: &[&str]) -> bool {
    let mut cmd = Command::new("getent");
    cmd.args(args);
    status_ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: HashMap<String, OsString> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), OsString::from(value)))
            .collect();
        move |name| map.get(name).cloned()
    }

    fn config_with(env: &[(&str, &str)]) -> Config {
        Config::from_lookup(lookup(env), PathBuf::from("/tmp/opencode-vm-test/run"))
    }

    #[test]
    fn defaults_use_xdg_vm_paths_without_host_ssh_config() {
        let cfg = config_with(&[("HOME", "/home/alice")]);

        assert_eq!(
            cfg.state,
            PathBuf::from("/home/alice/.local/state/skybox/vm")
        );
        assert_eq!(
            cfg.ssh_dir,
            PathBuf::from("/home/alice/.local/share/skybox/vm/ssh")
        );
        assert_eq!(cfg.generated_ssh_config(), cfg.ssh_dir.join("config"));
        assert_eq!(
            cfg.container_ssh_config(),
            cfg.ssh_dir.join("container/config")
        );
        assert_eq!(
            cfg.container_ssh_key("a"),
            cfg.ssh_dir.join("container/a/id_ed25519")
        );
        assert_eq!(
            cfg.container_ssh_known_hosts("a"),
            cfg.ssh_dir.join("container/a/known_hosts")
        );
        assert_eq!(
            cfg.sessions_runtime_root(),
            PathBuf::from("/tmp/opencode-vm-test/run/skybox/sessions")
        );
        assert!(!cfg.state.ends_with("opencode-vm"));
        assert!(!cfg.ssh_dir.ends_with("opencode-vm"));
        let data_home = PathBuf::from("/home/alice/.local/share");
        assert!(!cfg.ssh_dir.starts_with(data_home.join("skybox/agent")));
        assert!(!cfg.ssh_dir.starts_with(data_home.join("skybox/sessions")));
    }

    #[test]
    fn xdg_overrides_and_vm_state_override_are_used() {
        let cfg = config_with(&[
            ("HOME", "/home/alice"),
            ("XDG_DATA_HOME", "/data"),
            ("XDG_STATE_HOME", "/state"),
            ("XDG_RUNTIME_DIR", "/run/user/1234"),
        ]);
        assert_eq!(cfg.state, PathBuf::from("/state/skybox/vm"));
        assert_eq!(cfg.ssh_dir, PathBuf::from("/data/skybox/vm/ssh"));
        assert_eq!(cfg.runtime_home, PathBuf::from("/run/user/1234"));

        let cfg = config_with(&[
            ("HOME", "/home/alice"),
            ("XDG_STATE_HOME", "/state"),
            ("VM_STATE", "/custom/vm-state"),
        ]);
        assert_eq!(cfg.state, PathBuf::from("/custom/vm-state"));
    }

    #[test]
    fn retired_agent_overrides_do_not_redirect_ssh_material() {
        let cfg = config_with(&[
            ("HOME", "/home/alice"),
            ("XDG_DATA_HOME", "/data"),
            ("VM_AGENT_USER", "bob"),
            ("VM_AGENT_HOME", "/custom/bob-home"),
        ]);
        assert_eq!(cfg.ssh_dir, PathBuf::from("/data/skybox/vm/ssh"));
        assert_eq!(cfg.runtime_home, PathBuf::from("/tmp/opencode-vm-test/run"));
    }

    #[test]
    fn ssh_dir_is_always_derived_outside_mounted_xdg_trees() {
        for data_home in ["/home/alice/.local/share", "/data", "/tmp/skybox/agent"] {
            let cfg = Config::from_lookup(
                lookup(&[("HOME", "/home/alice"), ("XDG_DATA_HOME", data_home)]),
                PathBuf::from("/tmp/opencode-vm-test/run"),
            );
            let base = PathBuf::from(data_home);
            assert_eq!(cfg.ssh_dir, base.join("skybox/vm/ssh"));
            assert!(!cfg.ssh_dir.starts_with(base.join("skybox/agent")));
            assert!(!cfg.ssh_dir.starts_with(base.join("skybox/sessions")));
        }
    }
}
