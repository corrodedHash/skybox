use std::path::Path;

use anyhow::Result;

use crate::config::Config;
use crate::exec::{elevated, elevated_exists, elevated_read, run as run_command, write_text};
use crate::state::{RunRecord, READY};
use crate::values::strip_managed;

/// The ssh path as the agent sees it. `VM_AGENT_HOME` and `VM_STATE` are
/// overridable, so fall back to an absolute path when the directory is not
/// under the agent's home.
fn agent_path(cfg: &Config, id: &str, leaf: &str) -> String {
    let path = cfg.agent_run_dir(id).join(leaf);
    match path.strip_prefix(&cfg.agent_home) {
        Ok(relative) => format!("~/{}", relative.display()),
        Err(_) => path.display().to_string(),
    }
}

fn host_block(cfg: &Config, record: &RunRecord, host: &str, marker: &str) -> String {
    let strict = if record.strict { "yes" } else { "accept-new" };
    format!(
        concat!(
            "# >>> opencode-vm:{marker} >>>\n",
            "# managed by skybox vm; skybox vm down removes this block\n",
            "Host {host}\n",
            "    HostName 127.0.0.1\n",
            "    Port {port}\n",
            "    User agent\n",
            "    IdentityFile {identity}\n",
            "    IdentitiesOnly yes\n",
            "    StrictHostKeyChecking {strict}\n",
            "    UserKnownHostsFile {known_hosts}\n",
            "    LogLevel ERROR\n",
            "# <<< opencode-vm:{marker} <<<\n",
        ),
        marker = marker,
        host = host,
        port = record.port,
        identity = agent_path(cfg, &record.id, "id_ed25519"),
        strict = strict,
        known_hosts = agent_path(cfg, &record.id, "known_hosts"),
    )
}

pub fn record_block(cfg: &Config, record: &RunRecord) -> String {
    host_block(cfg, record, &record.alias, &format!("run:{}", record.id))
}

pub fn latest_block(cfg: &Config, record: &RunRecord) -> String {
    host_block(cfg, record, "vm", "latest")
}

/// Regenerate the agent's managed ssh config and run list from the registry.
///
/// Every managed block is removed first and rebuilt from the ready records, so
/// stopping one guest cannot leave another guest's block stale.
pub fn render_config(cfg: &Config, records: &[RunRecord], existing: &str) -> (String, String) {
    let mut ready: Vec<&RunRecord> = records
        .iter()
        .filter(|record| record.phase == READY)
        .collect();
    ready.sort_by_key(|record| record.started);

    let mut config = String::new();
    if let Some(latest) = ready.last() {
        config.push_str(&latest_block(cfg, latest));
    }
    for record in ready.iter().rev() {
        config.push_str(&record_block(cfg, record));
    }
    config.push_str(&strip_managed(existing));

    let mut status = String::new();
    for record in &ready {
        status.push_str(&format!(
            "id={} alias={} domain={} ssh_port={} started={}\n",
            record.id, record.alias, record.domain, record.port, record.created
        ));
    }
    (config, status)
}

pub fn read_existing(cfg: &Config) -> Result<String> {
    if cfg.dry_run {
        return Ok(String::new());
    }
    let path = cfg.agent_home.join(".ssh/config");
    if elevated_exists(cfg, &path, "-f") {
        elevated_read(cfg, &path)
    } else {
        Ok(String::new())
    }
}

pub fn ensure_agent_dirs(cfg: &Config) -> Result<()> {
    let mut dirs = elevated(cfg, "install");
    dirs.args([
        "-d",
        "-m",
        "0700",
        "-o",
        cfg.agent_user.as_str(),
        "-g",
        cfg.agent_user.as_str(),
    ])
    .arg(cfg.agent_home.join(".ssh"))
    .arg(&cfg.ssh_dir);
    run_command(cfg, &mut dirs)
}

pub fn ensure_run_dir(cfg: &Config, id: &str) -> Result<()> {
    let mut dirs = elevated(cfg, "install");
    dirs.args([
        "-d",
        "-m",
        "0700",
        "-o",
        cfg.agent_user.as_str(),
        "-g",
        cfg.agent_user.as_str(),
    ])
    .arg(cfg.agent_run_dir(id));
    run_command(cfg, &mut dirs)
}

pub fn install_file(cfg: &Config, source: &Path, target: &Path, mode: &str) -> Result<()> {
    let mut install = elevated(cfg, "install");
    install
        .args([
            "-m",
            mode,
            "-o",
            cfg.agent_user.as_str(),
            "-g",
            cfg.agent_user.as_str(),
        ])
        .arg(source)
        .arg(target);
    run_command(cfg, &mut install)
}

pub fn install_config(cfg: &Config, config: &str, status: &str, tmp: &Path) -> Result<()> {
    ensure_agent_dirs(cfg)?;

    let staged_config = tmp.join("ssh_config");
    let staged_status = tmp.join("status");
    write_text(&staged_config, config)?;
    write_text(&staged_status, status)?;

    let config_path = cfg.agent_home.join(".ssh/config");
    if config.trim().is_empty() {
        let mut remove = elevated(cfg, "rm");
        remove.arg("-f").arg(&config_path);
        run_command(cfg, &mut remove)?;
    } else {
        install_file(cfg, &staged_config, &config_path, "0600")?;
    }

    if status.trim().is_empty() {
        let mut remove = elevated(cfg, "rm");
        remove.arg("-f").arg(cfg.agent_status_all());
        run_command(cfg, &mut remove)?;
    } else {
        install_file(cfg, &staged_status, &cfg.agent_status_all(), "0644")?;
    }
    Ok(())
}

pub fn remove_run_dir(cfg: &Config, id: &str) -> Result<()> {
    let mut remove = elevated(cfg, "rm");
    remove.args(["-rf", "--"]).arg(cfg.agent_run_dir(id));
    run_command(cfg, &mut remove)
}

/// Remove the pre-1.6 shared key and known_hosts, if present. The top-level
/// `status` is a current manifest, not legacy state, so it is not touched here.
pub fn remove_legacy(cfg: &Config) -> Result<()> {
    for path in [
        cfg.ssh_dir.join("id_ed25519"),
        cfg.ssh_dir.join("known_hosts"),
    ] {
        let mut remove = elevated(cfg, "rm");
        remove.arg("-f").arg(&path);
        run_command(cfg, &mut remove)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_config;
    use crate::state::RunRecord;

    fn record(id: &str, port: u16, started: u64) -> RunRecord {
        RunRecord {
            id: id.to_string(),
            domain: format!("opencode-vm-{id}"),
            port,
            alias: format!("vm-{id}"),
            started,
            created: "2026-11-06T00:00:00+00:00".to_string(),
            phase: READY.to_string(),
            strict: true,
        }
    }

    #[test]
    fn config_contains_one_block_per_run_and_a_latest_alias() {
        let cfg = test_config();
        let records = vec![record("a", 4097, 1), record("b", 4098, 2)];
        let existing = concat!(
            "# >>> opencode-vm:run:old >>>\n",
            "Host vm-old\n",
            "# <<< opencode-vm:run:old <<<\n",
            "Host human\n",
            "    User me\n",
        );
        let (config, status) = render_config(&cfg, &records, existing);

        assert!(config.contains("Host vm-a"));
        assert!(config.contains("Host vm-b"));
        assert!(config.contains("Host vm\n"));
        assert!(config.contains("Port 4098"));
        assert!(config.contains("known_hosts"));
        assert!(config.contains("Host human\n    User me\n"));
        assert!(!config.contains("vm-old"));
        assert!(status.contains("id=a alias=vm-a"));
        assert!(status.contains("id=b alias=vm-b"));
    }

    #[test]
    fn latest_alias_points_at_the_newest_ready_run() {
        let cfg = test_config();
        let records = vec![record("a", 4097, 1), record("b", 4098, 2)];
        let (config, _) = render_config(&cfg, &records, "");
        let latest = config.find("# >>> opencode-vm:latest >>>").unwrap();
        let run_a = config.find("Host vm-a").unwrap();
        let run_b = config.find("Host vm-b").unwrap();
        assert!(latest < run_a);
        assert!(latest < run_b);
        let latest_text = &config[latest..];
        assert!(latest_text.contains("Port 4098"));
    }

    #[test]
    fn no_ready_runs_leaves_only_the_human_config() {
        let cfg = test_config();
        let (config, status) = render_config(&cfg, &[], "Host human\n    User me\n");
        assert_eq!(config, "Host human\n    User me\n");
        assert!(status.is_empty());
    }
}
