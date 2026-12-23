use std::env;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::process::Command;

use crate::exec::status_ok;

/// A resolved passwd account used for VM SSH ownership/identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub name: String,
    pub group: String,
    pub home: PathBuf,
}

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
    /// Account that owns/reads the VM SSH material and its `~/.ssh/config`.
    /// Defaults to the invoking user; `VM_AGENT_USER` may override it.
    pub agent_user: String,
    pub agent_group: String,
    /// Passwd home (or explicit `VM_AGENT_HOME` override) whose `.ssh/config`
    /// gets the managed Include. Keys never live under this home.
    pub agent_home: PathBuf,
    /// Host-only VM SSH material root (`$XDG_DATA_HOME/skybox/vm/ssh`).
    pub ssh_dir: PathBuf,
    /// True when the SSH owner is the invoking user, so writes stay direct
    /// user-owned and require no sudo.
    pub ssh_owner_self: bool,
}

impl Config {
    pub fn from_env() -> Self {
        let current = account_by_uid(real_uid());
        Self::from_lookup(|name| env::var_os(name), current, account_by_name)
    }

    /// Resolve config from an injectable environment lookup and account
    /// database. Tests use this instead of mutating the process environment.
    pub fn from_lookup<F, A>(lookup: F, current: Option<Account>, by_name: A) -> Self
    where
        F: Fn(&str) -> Option<OsString>,
        A: Fn(&str) -> Option<Account>,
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

        let user_override = lookup("VM_AGENT_USER")
            .filter(|value| !value.is_empty())
            .and_then(|value| value.into_string().ok());
        let home_override = path_opt("VM_AGENT_HOME");
        let (agent_user, account, ssh_owner_self) = match user_override {
            Some(name) => {
                let account = by_name(&name);
                let is_self = current.as_ref().is_some_and(|current| {
                    current.name == name
                        || account
                            .as_ref()
                            .is_some_and(|account| account.name == current.name)
                });
                (name, account, is_self)
            }
            None => match current.clone() {
                Some(account) => (account.name.clone(), Some(account), true),
                None => {
                    let fallback = string("USER", "");
                    let account = if fallback.is_empty() {
                        None
                    } else {
                        by_name(&fallback)
                    };
                    let name = account
                        .as_ref()
                        .map(|account| account.name.clone())
                        .unwrap_or(fallback);
                    let name = if name.is_empty() {
                        "unknown".to_string()
                    } else {
                        name
                    };
                    (name, account, true)
                }
            },
        };
        let agent_group = account
            .as_ref()
            .map(|account| account.group.clone())
            .unwrap_or_else(|| agent_user.clone());
        let agent_home = home_override
            .or_else(|| account.as_ref().map(|account| account.home.clone()))
            .unwrap_or_else(|| home.clone());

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
            agent_user,
            agent_group,
            agent_home,
            ssh_dir,
            ssh_owner_self,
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

    /// The generated ssh config under `$XDG_DATA_HOME/skybox/vm/ssh/config`.
    pub fn generated_ssh_config(&self) -> PathBuf {
        self.ssh_dir.join("config")
    }

    /// The invoking/owner account's `~/.ssh/config`, which includes the
    /// generated file through a managed block.
    pub fn user_ssh_config(&self) -> PathBuf {
        self.agent_home.join(".ssh").join("config")
    }

    /// The `.ssh` directory under the owner's home.
    pub fn user_ssh_dir(&self) -> PathBuf {
        self.agent_home.join(".ssh")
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
        agent_user: "agent".to_string(),
        agent_group: "agent".to_string(),
        agent_home: PathBuf::from("/home/agent"),
        ssh_dir: PathBuf::from("/tmp/opencode-vm-test/data/skybox/vm/ssh"),
        ssh_owner_self: true,
    }
}

fn real_uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

pub fn account_by_uid(uid: u32) -> Option<Account> {
    getent_passwd(&uid.to_string())
}

pub fn account_by_name(name: &str) -> Option<Account> {
    getent_passwd(name)
}

fn getent_passwd(query: &str) -> Option<Account> {
    let out = Command::new("getent")
        .args(["passwd", query])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_passwd(&String::from_utf8_lossy(&out.stdout))
}

fn parse_passwd(text: &str) -> Option<Account> {
    let line = text.lines().next()?;
    let mut fields = line.split(':');
    let name = fields.next()?;
    let _password = fields.next()?;
    let _uid = fields.next()?;
    let gid = fields.next()?;
    let _gecos = fields.next()?;
    let home = fields.next()?;
    if name.is_empty() || home.is_empty() {
        return None;
    }
    let group = group_name(gid).unwrap_or_else(|| name.to_string());
    Some(Account {
        name: name.to_string(),
        group,
        home: PathBuf::from(home),
    })
}

fn group_name(gid: &str) -> Option<String> {
    let out = Command::new("getent").args(["group", gid]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let name = text.lines().next()?.split(':').next()?;
    (!name.is_empty()).then(|| name.to_string())
}

pub fn getent_ok(args: &[&str]) -> bool {
    let mut cmd = Command::new("getent");
    cmd.args(args);
    status_ok(cmd)
}

/// Validate the configured VM SSH owner account and, for an explicit
/// non-invoking owner, its group. Call before acquiring the state lock or
/// touching any state, libvirt, or SSH files.
pub fn validate_ssh_owner(cfg: &Config) -> Result<(), String> {
    if account_by_name(&cfg.agent_user).is_none() {
        return Err(format!(
            "user '{}' does not exist (check the passwd account or VM_AGENT_USER)",
            cfg.agent_user
        ));
    }
    if !cfg.ssh_owner_self && !getent_ok(&["group", cfg.agent_group.as_str()]) {
        return Err(format!(
            "group '{}' for VM_AGENT_USER '{}' does not exist",
            cfg.agent_group, cfg.agent_user
        ));
    }
    Ok(())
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

    fn alice() -> Account {
        Account {
            name: "alice".to_string(),
            group: "staff".to_string(),
            home: PathBuf::from("/home/alice"),
        }
    }

    fn config_with(env: &[(&str, &str)]) -> Config {
        Config::from_lookup(lookup(env), Some(alice()), |name| {
            (name == "bob").then(|| Account {
                name: "bob".to_string(),
                group: "wheel".to_string(),
                home: PathBuf::from("/var/lib/bob"),
            })
        })
    }

    #[test]
    fn current_uid_resolves_the_invoking_account() {
        let account = account_by_uid(real_uid()).expect("current uid has a passwd account");
        assert!(!account.name.is_empty());
        assert!(!account.home.as_os_str().is_empty());
        let cfg = Config::from_lookup(
            lookup(&[("HOME", "/home/alice")]),
            Some(account.clone()),
            |_| None,
        );
        assert_eq!(cfg.agent_user, account.name);
        assert_eq!(cfg.agent_home, account.home);
        assert!(cfg.ssh_owner_self);
        assert_ne!(cfg.agent_user, "opencode-agent");
    }

    #[test]
    fn defaults_use_invoking_user_and_xdg_vm_paths() {
        let cfg = config_with(&[("HOME", "/home/alice")]);

        assert_eq!(cfg.agent_user, "alice");
        assert_eq!(cfg.agent_group, "staff");
        assert_eq!(cfg.agent_home, PathBuf::from("/home/alice"));
        assert!(cfg.ssh_owner_self);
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
            cfg.user_ssh_config(),
            PathBuf::from("/home/alice/.ssh/config")
        );
        assert_ne!(cfg.agent_user, "opencode-agent");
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
        ]);
        assert_eq!(cfg.state, PathBuf::from("/state/skybox/vm"));
        assert_eq!(cfg.ssh_dir, PathBuf::from("/data/skybox/vm/ssh"));

        let cfg = config_with(&[
            ("HOME", "/home/alice"),
            ("XDG_STATE_HOME", "/state"),
            ("VM_STATE", "/custom/vm-state"),
        ]);
        assert_eq!(cfg.state, PathBuf::from("/custom/vm-state"));
    }

    #[test]
    fn agent_overrides_stay_explicit_and_keep_ssh_material_in_xdg() {
        let cfg = config_with(&[
            ("HOME", "/home/alice"),
            ("VM_AGENT_USER", "bob"),
            ("VM_AGENT_HOME", "/custom/bob-home"),
        ]);
        assert_eq!(cfg.agent_user, "bob");
        assert_eq!(cfg.agent_group, "wheel");
        assert_eq!(cfg.agent_home, PathBuf::from("/custom/bob-home"));
        assert!(!cfg.ssh_owner_self);
        assert_eq!(
            cfg.ssh_dir,
            PathBuf::from("/home/alice/.local/share/skybox/vm/ssh")
        );

        let cfg = config_with(&[("HOME", "/home/alice"), ("VM_AGENT_USER", "alice")]);
        assert_eq!(cfg.agent_user, "alice");
        assert!(cfg.ssh_owner_self);
    }

    #[test]
    fn ssh_dir_is_always_derived_outside_mounted_xdg_trees() {
        for data_home in ["/home/alice/.local/share", "/data", "/tmp/skybox/agent"] {
            let cfg = Config::from_lookup(
                lookup(&[("HOME", "/home/alice"), ("XDG_DATA_HOME", data_home)]),
                Some(alice()),
                |_| None,
            );
            let base = PathBuf::from(data_home);
            assert_eq!(cfg.ssh_dir, base.join("skybox/vm/ssh"));
            assert!(!cfg.ssh_dir.starts_with(base.join("skybox/agent")));
            assert!(!cfg.ssh_dir.starts_with(base.join("skybox/sessions")));
        }
    }

    #[test]
    fn owner_validation_checks_passwd_account_and_non_self_group() {
        let current = account_by_uid(real_uid()).expect("current uid has a passwd account");
        let mut cfg = Config::from_lookup(
            lookup(&[("HOME", "/home/alice")]),
            Some(current.clone()),
            |_| None,
        );
        assert!(validate_ssh_owner(&cfg).is_ok());

        cfg.agent_user = "skybox-no-such-user".to_string();
        cfg.ssh_owner_self = false;
        let error = validate_ssh_owner(&cfg).unwrap_err();
        assert!(error.contains("skybox-no-such-user"));
        assert!(error.contains("does not exist"));

        cfg.agent_user = current.name;
        cfg.agent_group = "skybox-no-such-group".to_string();
        let error = validate_ssh_owner(&cfg).unwrap_err();
        assert!(error.contains("skybox-no-such-group"));
        assert!(error.contains("does not exist"));

        cfg.agent_group = current.group;
        assert!(validate_ssh_owner(&cfg).is_ok());
    }

    #[test]
    fn passwd_lines_resolve_name_group_and_home() {
        let account = parse_passwd("alice:x:1000:1000:Alice:/home/alice:/bin/bash\n").unwrap();
        assert_eq!(account.name, "alice");
        assert_eq!(account.home, PathBuf::from("/home/alice"));
        assert!(!account.group.is_empty());
        assert!(parse_passwd("broken:line\n").is_none());
    }
}
