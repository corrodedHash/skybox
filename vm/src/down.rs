use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use tempfile::{Builder, TempDir};

use crate::cli::DownArgs;
use crate::config::Config;
use crate::exec::{
    elevated, elevated_exists, elevated_read, have, read_text, require_not_root, run as run_command, warm_sudo,
    write_text,
};
use crate::libvirt::{virsh_output, virsh_run, virsh_text};
use crate::ssh::vm_ssh;
use crate::values::{fail, strip_block, valid_id};

pub struct Down {
    cfg: Config,
    id: String,
    name: String,
    run_dir: PathBuf,
    key_dir: PathBuf,
    key: PathBuf,
    port: u16,
    keep: bool,
    force: bool,
    tmp: TempDir,
}

impl Down {
    pub fn new(cfg: Config, args: DownArgs) -> Result<Self> {
        let mut cfg = cfg;
        cfg.dry_run |= args.dry_run;

        let id = match args.id {
            Some(id) => id,
            None => {
                let path = cfg.state.join("last-id");
                read_text(&path)
                    .map_err(|_| anyhow!("no ID given and no last run recorded"))?
                    .trim()
                    .to_string()
            }
        };
        if !valid_id(&id) {
            bail!("bad ID '{id}'");
        }

        let run_dir = cfg.runs.join(&id);
        if !run_dir.starts_with(&cfg.runs) || run_dir == cfg.runs {
            bail!("refusing to touch {}", run_dir.display());
        }
        let name = format!("{}-{}", cfg.domain_prefix, id);
        let key_dir = cfg.state.join("keys").join(&id);
        let key = key_dir.join("id_ed25519");
        let mut port = cfg.ssh_port;
        if let Ok(text) = fs::read_to_string(run_dir.join("meta.env")) {
            if let Some(line) = text.lines().find_map(|line| line.strip_prefix("ssh_port=")) {
                if let Ok(value) = line.trim().parse() {
                    port = value;
                }
            }
        }
        let tmp = Builder::new()
            .prefix("opencode-vm-down.")
            .tempdir()
            .context("create a temp directory")?;

        Ok(Self {
            cfg,
            id,
            name,
            run_dir,
            key_dir,
            key,
            port,
            keep: args.keep,
            force: args.force,
            tmp,
        })
    }

    fn banner(&self) {
        say!("stopping {}", self.id);
        say!("run:    {}", self.id);
        say!("domain: {}", self.name);
    }
}

// --- stages ---------------------------------------------------------------

fn preflight(down: &mut Down) -> Result<()> {
    let cfg = down.cfg.clone();
    require_not_root(&cfg)?;

    if !have("virsh") {
        fail(
            &cfg,
            "virsh not found — sudo pacman -S --needed libvirt".to_string(),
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
                bail!(
                    "cannot ask libvirt about {}: {}",
                    down.name,
                    stderr.trim()
                );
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

    // The domain may have taken a while to power off; keep the read of the
    // agent's config from depending on a stale sudo timestamp.
    if !cfg.dry_run {
        warm_sudo(&cfg)?;
    }

    // The agent's access is per-run: remove it even with --keep, because there
    // is nothing left to connect to. If the agent's `Host vm` block points at a
    // different run (two guests, --port), leave it alone.
    let mut current = String::new();
    if !cfg.dry_run && elevated_exists(&cfg, &cfg.ssh_dir.join("status"), "-f") {
        let text = elevated_read(&cfg, &cfg.ssh_dir.join("status"))?;
        current = text
            .lines()
            .find_map(|line| line.strip_prefix("id="))
            .unwrap_or("")
            .trim()
            .to_string();
    }

    if !current.is_empty() && current != down.id {
        say!("agent access belongs to {} — leaving it in place", current);
        return Ok(());
    }

    let config_path = cfg.agent_home.join(".ssh/config");
    if !cfg.dry_run && elevated_exists(&cfg, &config_path, "-f") {
        let existing = elevated_read(&cfg, &config_path)?;
        let rest = strip_block(&existing);
        if !rest.trim().is_empty() {
            let staged = down.tmp.path().join("ssh_config");
            write_text(&staged, &rest)?;
            let mut install = elevated(&cfg, "install");
            install
                .args([
                    "-m",
                    "0600",
                    "-o",
                    cfg.agent_user.as_str(),
                    "-g",
                    cfg.agent_user.as_str(),
                ])
                .arg(&staged)
                .arg(&config_path);
            run_command(&cfg, &mut install)?;
        } else {
            let mut remove = elevated(&cfg, "rm");
            remove.arg("-f").arg(&config_path);
            run_command(&cfg, &mut remove)?;
        }
    }

    let mut remove = elevated(&cfg, "rm");
    remove.args(["-rf", "--"]).arg(&cfg.ssh_dir);
    run_command(&cfg, &mut remove)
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
        detail!(
            "would clear {}",
            down.cfg.state.join("last-id").display()
        );
        return Ok(());
    }

    let path = down.cfg.state.join("last-id");
    if let Ok(text) = fs::read_to_string(&path) {
        if text.trim() == down.id {
            let _ = fs::remove_file(&path);
        }
    }
    Ok(())
}

const STAGES: &[(&str, fn(&mut Down) -> Result<()>)] = &[
    ("preflight", preflight),
    ("domain", domain),
    ("agent access", agent_access),
    ("files", files),
    ("last-run marker", last_marker),
];

pub fn run(cfg: Config, args: DownArgs) -> Result<()> {
    let mut down = Down::new(cfg, args)?;
    down.banner();
    crate::ui::run_stages(&mut down, STAGES)
}
