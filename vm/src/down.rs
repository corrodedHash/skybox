use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tempfile::{Builder, TempDir};

use crate::access;
use crate::cli::DownArgs;
use crate::config::{validate_ssh_owner, Config};
use crate::exec::{elevated, have, require_not_root, run as run_command, warm_sudo};
use crate::libvirt::{libvirt_socket_active, virsh_output, virsh_run, virsh_text};
use crate::ssh::vm_ssh;
use crate::state;
use crate::ui::Stage;
use crate::values::{fail, valid_id};

pub struct Down {
    cfg: Config,
    id: String,
    name: String,
    alias: String,
    run_dir: PathBuf,
    key_dir: PathBuf,
    key: PathBuf,
    port: u16,
    keep: bool,
    force: bool,
    tmp: TempDir,
}

impl Down {
    pub fn new(cfg: Config, id: String, keep: bool, force: bool, dry_run: bool) -> Result<Self> {
        let mut cfg = cfg;
        cfg.dry_run |= dry_run;

        if !valid_id(&id) {
            bail!("bad ID '{id}'");
        }

        let run_dir = cfg.run_dir(&id);
        if !state::path_is_within(&run_dir, &cfg.runs) {
            bail!("refusing to touch {}", run_dir.display());
        }
        let key_dir = cfg.key_dir(&id);
        let key = key_dir.join("id_ed25519");

        let (port, alias, name) = match state::load_record(&cfg, &id)? {
            Some(record) => (record.port, record.alias, record.domain),
            None => {
                let mut port = cfg.ssh_port;
                if let Ok(text) = fs::read_to_string(run_dir.join("meta.env")) {
                    if let Some(value) = state::meta_value(&text, "ssh_port") {
                        if let Ok(value) = value.parse() {
                            port = value;
                        }
                    }
                }
                (port, state::alias_for(&id), cfg.domain_name(&id))
            }
        };

        let tmp = Builder::new()
            .prefix("opencode-vm-down.")
            .tempdir()
            .context("create a temp directory")?;

        Ok(Self {
            cfg,
            id,
            name,
            alias,
            run_dir,
            key_dir,
            key,
            port,
            keep,
            force,
            tmp,
        })
    }

    fn banner(&self) {
        say!("stopping {}", self.id);
        say!("run:    {}", self.id);
        say!("domain: {}", self.name);
        say!("alias:  {}", self.alias);
    }
}

// --- stages ---------------------------------------------------------------

fn preflight(down: &mut Down) -> Result<()> {
    let cfg = down.cfg.clone();

    if !have("virsh") {
        fail(
            &cfg,
            "virsh not found — install libvirt (provides virsh)".to_string(),
        )?;
    }
    if !cfg.dry_run {
        // The domain query below captures stderr (to tell "no such domain" from
        // "libvirt is unreachable"), so ask for sudo before that, where the
        // prompt is still visible.
        warm_sudo(&cfg)?;
    }
    detail!("ssh port {}", down.port);
    Ok(())
}

fn domain(down: &mut Down) -> Result<()> {
    let cfg = down.cfg.clone();

    if cfg.dry_run {
        virsh_run(&cfg, &["destroy", &down.name])?;
        virsh_run(&cfg, &["undefine", &down.name])?;
        return Ok(());
    }

    // Distinguish "no such domain" from "libvirt is unreachable": the latter
    // must not fall through to deleting files for a guest that may still run.
    let mut defined = false;
    let mut state = String::new();
    match virsh_output(&cfg, &["dominfo", &down.name]) {
        Ok(out) if out.status.success() => {
            defined = true;
            state = virsh_text(&cfg, &["domstate", &down.name])
                .map(|text| text.trim().to_string())
                .unwrap_or_default();
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let lower = stderr.to_lowercase();
            if lower.contains("failed to get domain")
                || lower.contains("no domain with matching name")
            {
                say!("domain {} is not defined", down.name);
            } else {
                bail!("cannot ask libvirt about {}: {}", down.name, stderr.trim());
            }
        }
        Err(error) => return Err(error),
    }

    if defined && (state == "running" || state == "paused") {
        if !down.force && down.key.exists() {
            // poweroff drops the connection; that is success here.
            let _ = vm_ssh(&down.key, down.port, &["sudo -n poweroff"]);
            say!("sent poweroff, waiting");
            for _ in 0..30 {
                let current = virsh_text(&cfg, &["domstate", &down.name])
                    .map(|text| text.trim().to_string())
                    .unwrap_or_default();
                if current != "running" {
                    break;
                }
                thread::sleep(Duration::from_secs(1));
            }
        }

        let current = virsh_text(&cfg, &["domstate", &down.name])
            .map(|text| text.trim().to_string())
            .unwrap_or_default();
        if current == "running" || current == "paused" {
            say!("domain still active — destroying it");
            virsh_run(&cfg, &["destroy", &down.name])?;
        }
    }

    if defined {
        virsh_run(&cfg, &["undefine", &down.name])?;
    }
    Ok(())
}

fn agent_access(down: &mut Down) -> Result<()> {
    let cfg = down.cfg.clone();

    // The domain may have taken a while to power off; an explicit non-invoking
    // SSH owner still needs sudo for its config. The default self-owned path
    // reads and writes directly.
    if !cfg.dry_run && !cfg.ssh_owner_self {
        warm_sudo(&cfg)?;
    }

    let mut records = state::load_records(&cfg)?;
    records.retain(|record| record.id != down.id);
    if !cfg.dry_run {
        state::remove_record(&cfg, &down.id)?;
    }

    // Only this run's key and known_hosts disappear; other guests keep theirs.
    access::remove_run_dir(&cfg, &down.id)?;

    let existing = access::read_existing(&cfg)?;
    let rendered = access::render_config(&cfg, &records, &existing);
    access::install_config(&cfg, &rendered, down.tmp.path())?;
    Ok(())
}

fn files(down: &mut Down) -> Result<()> {
    let cfg = down.cfg.clone();

    if down.keep {
        say!("kept: {}", down.run_dir.display());
        say!("kept: {}", down.key_dir.display());
        return Ok(());
    }

    let mut run_rm = elevated(&cfg, "rm");
    run_rm.args(["-rf", "--"]).arg(&down.run_dir);
    run_command(&cfg, &mut run_rm)?;

    let mut key_rm = Command::new("rm");
    key_rm.args(["-rf", "--"]).arg(&down.key_dir);
    run_command(&cfg, &mut key_rm)?;

    if !cfg.dry_run {
        say!("destroyed run {}", down.id);
    }
    Ok(())
}

fn last_marker(down: &mut Down) -> Result<()> {
    if down.cfg.dry_run {
        detail!("would update {}", down.cfg.last_id_path().display());
        return Ok(());
    }

    let records = state::load_records(&down.cfg)?;
    let latest = state::latest_ready(&records).map(|record| record.id.clone());
    state::write_last_id(&down.cfg, latest.as_deref())
}

const STAGES: &[Stage<Down>] = &[
    ("preflight", preflight),
    ("domain", domain),
    ("agent access", agent_access),
    ("files", files),
    ("last-run marker", last_marker),
];

fn run_one(cfg: Config, id: String, keep: bool, force: bool, dry_run: bool) -> Result<()> {
    let mut down = Down::new(cfg, id, keep, force, dry_run)?;
    down.banner();
    crate::ui::run_stages(&mut down, STAGES)
}

pub fn run(cfg: Config, args: DownArgs) -> Result<()> {
    require_not_root(&cfg)?;
    validate_ssh_owner(&cfg).map_err(anyhow::Error::msg)?;
    let dry_run = cfg.dry_run || args.dry_run;
    let _lock = if dry_run {
        None
    } else {
        Some(state::StateLock::acquire(&cfg)?)
    };

    if args.all {
        let ids = resolve_all(&cfg)?;
        if ids.is_empty() {
            say!("no runs to stop");
            return Ok(());
        }

        let mut failures = Vec::new();
        for id in ids {
            say!("");
            match run_one(cfg.clone(), id.clone(), args.keep, args.force, args.dry_run) {
                Ok(()) => {}
                Err(error) => {
                    warn!("{error:#}");
                    failures.push(id);
                }
            }
        }
        if !failures.is_empty() {
            bail!("failed to stop: {}", failures.join(", "));
        }
        return Ok(());
    }

    let id = match args.id {
        Some(id) => id,
        None => resolve_default(&cfg)?,
    };
    run_one(cfg, id, args.keep, args.force, args.dry_run)
}

fn resolve_default(cfg: &Config) -> Result<String> {
    let mut ids: BTreeSet<String> = state::load_records(cfg)?
        .into_iter()
        .map(|record| record.id)
        .collect();
    ids.extend(state::run_dir_ids(cfg));

    match ids.len() {
        1 => return Ok(ids.into_iter().next().unwrap()),
        count if count > 1 => {
            bail!(
                "multiple runs exist ({}) — use `skybox vm down <id>` or `skybox vm down --all`",
                ids.into_iter().collect::<Vec<_>>().join(", ")
            );
        }
        _ => {}
    }

    if let Some(id) = state::read_last_id(cfg) {
        return Ok(id);
    }
    bail!("no ID given and no recorded runs — use `skybox vm list`")
}

fn resolve_all(cfg: &Config) -> Result<Vec<String>> {
    let domains = domain_names(cfg);
    let domains = state::domain_ids(&cfg.domain_prefix, &domains);
    state::all_ids(cfg, &domains)
}

fn domain_names(cfg: &Config) -> String {
    if cfg.dry_run || !have("virsh") || !libvirt_socket_active() {
        return String::new();
    }
    if let Err(error) = warm_sudo(cfg) {
        warn!("cannot ask libvirt for domains: {error:#}");
        return String::new();
    }
    match virsh_text(cfg, &["list", "--all", "--name"]) {
        Ok(text) => text,
        Err(error) => {
            warn!("cannot ask libvirt for domains: {error:#}");
            String::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{account_by_uid, test_config};
    use crate::state::{self, RunRecord, READY};

    fn temp_config(dir: &std::path::Path) -> Config {
        let mut cfg = test_config();
        cfg.sudo = true;
        cfg.root = dir.join("root");
        cfg.images = cfg.root.join("images");
        cfg.runs = cfg.root.join("runs");
        cfg.base = cfg.images.join("base.qcow2");
        cfg.state = dir.join("state");
        cfg.agent_home = dir.join("owner-home");
        cfg.ssh_dir = dir.join("data/skybox/vm/ssh");
        cfg
    }

    fn args(id: &str) -> DownArgs {
        DownArgs {
            id: Some(id.to_string()),
            all: false,
            keep: false,
            force: false,
            dry_run: false,
        }
    }

    fn record(cfg: &Config, id: &str, port: u16, started: u64) -> RunRecord {
        RunRecord {
            id: id.to_string(),
            domain: cfg.domain_name(id),
            port,
            alias: state::alias_for(id),
            started,
            created: "2026-11-06T00:00:00+00:00".to_string(),
            phase: READY.to_string(),
            strict: true,
        }
    }

    #[test]
    fn one_record_is_the_default_target() {
        let temp = tempfile::tempdir().unwrap();
        let mut cfg = test_config();
        cfg.state = temp.path().join("state");
        cfg.runs = temp.path().join("runs");
        let run = record(&cfg, "a", 4097, 1);
        state::save_record(&cfg, &run).unwrap();
        assert_eq!(resolve_default(&cfg).unwrap(), "a");
    }

    #[test]
    fn several_records_require_an_explicit_target() {
        let temp = tempfile::tempdir().unwrap();
        let mut cfg = test_config();
        cfg.state = temp.path().join("state");
        cfg.runs = temp.path().join("runs");
        for (id, port, started) in [("a", 4097, 1), ("b", 4098, 2)] {
            state::save_record(&cfg, &record(&cfg, id, port, started)).unwrap();
        }
        let error = resolve_default(&cfg).unwrap_err().to_string();
        assert!(error.contains("multiple runs exist"));
        assert!(error.contains("--all"));
    }

    #[test]
    fn a_record_plus_a_legacy_dir_is_not_a_default() {
        let temp = tempfile::tempdir().unwrap();
        let mut cfg = test_config();
        cfg.state = temp.path().join("state");
        cfg.runs = temp.path().join("runs");
        state::save_record(&cfg, &record(&cfg, "a", 4097, 1)).unwrap();
        std::fs::create_dir_all(cfg.run_dir("legacy")).unwrap();

        let error = resolve_default(&cfg).unwrap_err().to_string();
        assert!(error.contains("multiple runs exist"));
    }

    #[test]
    fn missing_agent_user_is_refused_before_lock_or_state_changes() {
        let temp = tempfile::tempdir().unwrap();
        let mut cfg = temp_config(temp.path());
        cfg.agent_user = "skybox-no-such-user".to_string();
        cfg.agent_group = "skybox-no-such-group".to_string();
        cfg.ssh_owner_self = false;

        let error = run(cfg.clone(), args("probe")).unwrap_err().to_string();
        assert!(error.contains("skybox-no-such-user"), "{error}");
        assert!(error.contains("does not exist"), "{error}");
        assert!(!cfg.root.exists());
        assert!(!cfg.state.exists());
        assert!(!cfg.lock_path().exists());
        assert!(!cfg.ssh_dir.exists());
    }

    #[test]
    fn missing_agent_group_is_refused_before_lock_or_state_changes() {
        let temp = tempfile::tempdir().unwrap();
        let current = account_by_uid(unsafe { libc::getuid() }).expect("current passwd account");
        let mut cfg = temp_config(temp.path());
        cfg.agent_user = current.name;
        cfg.agent_group = "skybox-no-such-group".to_string();
        cfg.ssh_owner_self = false;

        let error = run(cfg.clone(), args("probe")).unwrap_err().to_string();
        assert!(error.contains("skybox-no-such-group"), "{error}");
        assert!(error.contains("does not exist"), "{error}");
        assert!(!cfg.root.exists());
        assert!(!cfg.state.exists());
        assert!(!cfg.lock_path().exists());
        assert!(!cfg.ssh_dir.exists());
    }

    #[test]
    fn a_legacy_run_dir_or_last_id_is_still_a_target() {
        let temp = tempfile::tempdir().unwrap();
        let mut cfg = test_config();
        cfg.state = temp.path().join("state");
        cfg.runs = temp.path().join("runs");
        std::fs::create_dir_all(cfg.run_dir("legacy")).unwrap();

        assert_eq!(resolve_default(&cfg).unwrap(), "legacy");
        std::fs::remove_dir(cfg.run_dir("legacy")).unwrap();

        std::fs::create_dir_all(&cfg.state).unwrap();
        std::fs::write(cfg.last_id_path(), "old\n").unwrap();
        assert_eq!(resolve_default(&cfg).unwrap(), "old");
    }
}
