use std::fs;
use std::io::Write;
use std::path::Path;

use anyhow::{anyhow, Context, Result};
use tempfile::NamedTempFile;

use crate::config::Config;
use crate::exec::{
    create_dir_mode, elevated, elevated_exists, elevated_read, run as run_command, set_mode,
    write_text,
};
use crate::state::{RunRecord, READY};
use crate::values::strip_managed;

/// Rendered SSH integration files for the current registry state.
pub struct RenderedConfig {
    /// Content of `$XDG_DATA_HOME/skybox/vm/ssh/config` (host blocks).
    pub generated: String,
    /// Content of the owner's `~/.ssh/config` (managed Include + human lines).
    pub user: String,
    /// Content of `$XDG_DATA_HOME/skybox/vm/ssh/status`.
    pub status: String,
}

/// Quote an ssh_config argument when the path contains characters that need it.
fn ssh_token(path: &Path) -> String {
    let text = path.to_string_lossy();
    if text
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '#' | '\\'))
    {
        format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        text.into_owned()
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
        identity = ssh_token(&cfg.ssh_key(&record.id)),
        strict = strict,
        known_hosts = ssh_token(&cfg.ssh_known_hosts(&record.id)),
    )
}

pub fn record_block(cfg: &Config, record: &RunRecord) -> String {
    host_block(cfg, record, &record.alias, &format!("run:{}", record.id))
}

pub fn latest_block(cfg: &Config, record: &RunRecord) -> String {
    host_block(cfg, record, "vm", "latest")
}

fn include_block(cfg: &Config) -> String {
    format!(
        concat!(
            "# >>> opencode-vm:include >>>\n",
            "# managed by skybox vm; skybox vm down removes this block when no runs remain\n",
            "Include {path}\n",
            "# <<< opencode-vm:include <<<\n",
        ),
        path = ssh_token(&cfg.generated_ssh_config()),
    )
}

/// Regenerate the host-only ssh config, the user's managed Include, and the
/// run list from the registry.
///
/// Every managed block is removed from the user's `~/.ssh/config` first and
/// rebuilt only when there are ready records, so stopping one guest cannot
/// leave another guest's block stale and the human's non-managed content is
/// preserved.
pub fn render_config(cfg: &Config, records: &[RunRecord], existing: &str) -> RenderedConfig {
    let mut ready: Vec<&RunRecord> = records
        .iter()
        .filter(|record| record.phase == READY)
        .collect();
    ready.sort_by_key(|record| record.started);

    let mut generated = String::new();
    if let Some(latest) = ready.last() {
        generated.push_str(&latest_block(cfg, latest));
    }
    for record in ready.iter().rev() {
        generated.push_str(&record_block(cfg, record));
    }

    let stripped = strip_managed(existing);
    let user = if generated.is_empty() {
        stripped
    } else {
        format!("{}{}", include_block(cfg), stripped)
    };

    let mut status = String::new();
    for record in &ready {
        status.push_str(&format!(
            "id={} alias={} domain={} ssh_port={} started={}\n",
            record.id, record.alias, record.domain, record.port, record.created
        ));
    }
    RenderedConfig {
        generated,
        user,
        status,
    }
}

/// Filesystem operations for the SSH owner. The default invoking-user owner
/// writes directly (with atomic replace); an explicit non-invoking owner uses
/// elevated `install`/`rm` with the validated account/group.
struct Owner<'a> {
    cfg: &'a Config,
}

impl<'a> Owner<'a> {
    fn new(cfg: &'a Config) -> Self {
        Self { cfg }
    }

    fn read_optional(&self, path: &Path) -> Result<String> {
        if self.cfg.dry_run {
            return Ok(String::new());
        }
        if self.cfg.ssh_owner_self {
            match fs::read_to_string(path) {
                Ok(text) => Ok(text),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
                Err(error) => Err(anyhow!("read {}: {error}", path.display())),
            }
        } else if elevated_exists(self.cfg, path, "-f") {
            elevated_read(self.cfg, path)
        } else {
            Ok(String::new())
        }
    }

    fn ensure_dir(&self, path: &Path, mode: u32) -> Result<()> {
        if !self.cfg.ssh_owner_self {
            let mut dirs = elevated(self.cfg, "install");
            dirs.args([
                "-d",
                "-m",
                &format!("{mode:04o}"),
                "-o",
                self.cfg.agent_user.as_str(),
                "-g",
                self.cfg.agent_group.as_str(),
            ])
            .arg(path);
            return run_command(self.cfg, &mut dirs);
        }
        if self.cfg.dry_run {
            detail!("+ mkdir -p -m {mode:04o} {}", path.display());
            return Ok(());
        }
        create_dir_mode(path, mode)?;
        set_mode(path, mode)
    }

    fn install_file(&self, source: &Path, target: &Path, mode: &str) -> Result<()> {
        if !self.cfg.ssh_owner_self {
            let mut install = elevated(self.cfg, "install");
            install
                .args([
                    "-m",
                    mode,
                    "-o",
                    self.cfg.agent_user.as_str(),
                    "-g",
                    self.cfg.agent_group.as_str(),
                ])
                .arg(source)
                .arg(target);
            return run_command(self.cfg, &mut install);
        }
        if self.cfg.dry_run {
            detail!(
                "+ install -m {mode} {} {}",
                source.display(),
                target.display()
            );
            return Ok(());
        }
        let parent = target.parent().unwrap_or_else(|| Path::new("."));
        let mut temp = NamedTempFile::new_in(parent)
            .with_context(|| format!("create a temporary file in {}", parent.display()))?;
        let mut input =
            fs::File::open(source).with_context(|| format!("open {}", source.display()))?;
        std::io::copy(&mut input, temp.as_file_mut())
            .with_context(|| format!("copy {} to {}", source.display(), target.display()))?;
        temp.as_file_mut()
            .flush()
            .with_context(|| format!("flush temporary file for {}", target.display()))?;
        set_mode(temp.path(), u32::from_str_radix(mode, 8).unwrap_or(0o600))?;
        temp.persist(target)
            .map_err(|error| anyhow!("replace {}: {}", target.display(), error.error))?;
        Ok(())
    }

    fn remove_file(&self, path: &Path) -> Result<()> {
        if !self.cfg.ssh_owner_self {
            let mut remove = elevated(self.cfg, "rm");
            remove.arg("-f").arg(path);
            return run_command(self.cfg, &mut remove);
        }
        if self.cfg.dry_run {
            detail!("+ rm -f {}", path.display());
            return Ok(());
        }
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(anyhow!("remove {}: {error}", path.display())),
        }
    }

    fn remove_tree(&self, path: &Path) -> Result<()> {
        if !self.cfg.ssh_owner_self {
            let mut remove = elevated(self.cfg, "rm");
            remove.args(["-rf", "--"]).arg(path);
            return run_command(self.cfg, &mut remove);
        }
        if self.cfg.dry_run {
            detail!("+ rm -rf -- {}", path.display());
            return Ok(());
        }
        match fs::remove_dir_all(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(anyhow!("remove {}: {error}", path.display())),
        }
    }
}

pub fn read_existing(cfg: &Config) -> Result<String> {
    Owner::new(cfg).read_optional(&cfg.user_ssh_config())
}

pub fn ensure_ssh_dirs(cfg: &Config) -> Result<()> {
    let owner = Owner::new(cfg);
    owner.ensure_dir(&cfg.ssh_dir, 0o700)?;
    owner.ensure_dir(&cfg.user_ssh_dir(), 0o700)
}

pub fn ensure_run_dir(cfg: &Config, id: &str) -> Result<()> {
    Owner::new(cfg).ensure_dir(&cfg.ssh_run_dir(id), 0o700)
}

pub fn install_file(cfg: &Config, source: &Path, target: &Path, mode: &str) -> Result<()> {
    Owner::new(cfg).install_file(source, target, mode)
}

pub fn install_config(cfg: &Config, rendered: &RenderedConfig, tmp: &Path) -> Result<()> {
    let staged_generated = tmp.join("generated-ssh-config");
    let staged_user = tmp.join("user-ssh-config");
    let staged_status = tmp.join("status");
    write_text(&staged_generated, &rendered.generated)?;
    write_text(&staged_user, &rendered.user)?;
    write_text(&staged_status, &rendered.status)?;

    if !rendered.generated.is_empty() || !rendered.user.is_empty() || !rendered.status.is_empty() {
        ensure_ssh_dirs(cfg)?;
    }

    let owner = Owner::new(cfg);
    if rendered.generated.is_empty() {
        owner.remove_file(&cfg.generated_ssh_config())?;
    } else {
        owner.install_file(&staged_generated, &cfg.generated_ssh_config(), "0600")?;
    }
    if rendered.status.is_empty() {
        owner.remove_file(&cfg.ssh_status_all())?;
    } else {
        owner.install_file(&staged_status, &cfg.ssh_status_all(), "0644")?;
    }
    if rendered.user.is_empty() {
        owner.remove_file(&cfg.user_ssh_config())?;
    } else {
        owner.install_file(&staged_user, &cfg.user_ssh_config(), "0600")?;
    }
    Ok(())
}

pub fn remove_run_dir(cfg: &Config, id: &str) -> Result<()> {
    Owner::new(cfg).remove_tree(&cfg.ssh_run_dir(id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_config;
    use crate::state::{self, RunRecord};
    use std::os::unix::fs::PermissionsExt;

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

    fn temp_config(dir: &Path) -> Config {
        let mut cfg = test_config();
        cfg.state = dir.join("state");
        cfg.agent_home = dir.join("owner-home");
        cfg.ssh_dir = dir.join("data/skybox/vm/ssh");
        cfg.ssh_owner_self = true;
        cfg
    }

    fn dir_names(path: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn config_uses_include_and_absolute_xdg_key_paths() {
        let cfg = test_config();
        let records = vec![record("a", 4097, 1), record("b", 4098, 2)];
        let existing = concat!(
            "# >>> opencode-vm:run:old >>>\n",
            "Host vm-old\n",
            "# <<< opencode-vm:run:old <<<\n",
            "Host human\n",
            "    User me\n",
        );
        let rendered = render_config(&cfg, &records, existing);
        let config = &rendered.generated;
        let user = &rendered.user;

        assert!(config.contains("Host vm-a"));
        assert!(config.contains("Host vm-b"));
        assert!(config.contains("Host vm\n"));
        assert!(config.contains("Port 4098"));
        assert!(config.contains(&format!(
            "IdentityFile {}/a/id_ed25519",
            cfg.ssh_dir.display()
        )));
        assert!(config.contains(&format!(
            "UserKnownHostsFile {}/a/known_hosts",
            cfg.ssh_dir.display()
        )));
        assert!(!config.contains("~/"));
        assert!(!config.contains(".ssh/opencode-vm"));
        assert!(!config.contains("opencode-agent"));

        assert!(user.starts_with("# >>> opencode-vm:include >>>\n"));
        assert!(user.contains(&format!("Include {}", cfg.generated_ssh_config().display())));
        assert!(user.contains("Host human\n    User me\n"));
        assert!(!user.contains("vm-old"));
        assert!(rendered.status.contains("id=a alias=vm-a"));
        assert!(rendered.status.contains("id=b alias=vm-b"));
    }

    #[test]
    fn latest_alias_points_at_the_newest_ready_run() {
        let cfg = test_config();
        let records = vec![record("a", 4097, 1), record("b", 4098, 2)];
        let rendered = render_config(&cfg, &records, "");
        let generated = &rendered.generated;
        let latest = generated.find("# >>> opencode-vm:latest >>>").unwrap();
        let run_a = generated.find("Host vm-a").unwrap();
        let run_b = generated.find("Host vm-b").unwrap();
        assert!(latest < run_a);
        assert!(latest < run_b);
        let latest_text = &generated[latest..];
        assert!(latest_text.contains("Port 4098"));
    }

    #[test]
    fn no_ready_runs_leaves_only_the_human_config_and_no_include() {
        let cfg = test_config();
        let existing = concat!(
            "# >>> opencode-vm:include >>>\n",
            "Include /old/config\n",
            "# <<< opencode-vm:include <<<\n",
            "Host human\n",
            "    User me\n",
        );
        let rendered = render_config(&cfg, &[], existing);
        assert!(rendered.generated.is_empty());
        assert_eq!(rendered.user, "Host human\n    User me\n");
        assert!(rendered.status.is_empty());
        assert!(!rendered.user.contains("Include"));
    }

    #[test]
    fn install_and_cleanup_update_xdg_files_and_preserve_human_config() {
        let temp = tempfile::tempdir().unwrap();
        let cfg = temp_config(temp.path());
        let staging = temp.path().join("staging");
        fs::create_dir_all(&staging).unwrap();
        let user_config = cfg.user_ssh_config();
        fs::create_dir_all(user_config.parent().unwrap()).unwrap();
        fs::write(
            &user_config,
            concat!(
                "Host human\n",
                "    User me\n",
                "# >>> opencode-vm:run:old >>>\n",
                "Host vm-old\n",
                "# <<< opencode-vm:run:old <<<\n",
            ),
        )
        .unwrap();

        let records = vec![record("a", 4097, 1)];
        let existing = read_existing(&cfg).unwrap();
        let rendered = render_config(&cfg, &records, &existing);
        install_config(&cfg, &rendered, &staging).unwrap();

        assert!(cfg.generated_ssh_config().is_file());
        assert!(cfg.ssh_status_all().is_file());
        assert_eq!(dir_names(&cfg.user_ssh_dir()), vec!["config"]);
        assert_eq!(dir_names(&cfg.ssh_dir), vec!["config", "status"]);
        let written_user = fs::read_to_string(&user_config).unwrap();
        assert!(written_user.contains("Include "));
        assert!(written_user.contains("Host human\n    User me\n"));
        assert!(!written_user.contains("vm-old"));
        assert_eq!(
            fs::metadata(cfg.generated_ssh_config())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        ensure_run_dir(&cfg, "a").unwrap();
        fs::write(cfg.ssh_key("a"), "key").unwrap();
        remove_run_dir(&cfg, "a").unwrap();
        assert!(!cfg.ssh_run_dir("a").exists());

        let existing = read_existing(&cfg).unwrap();
        let cleared = render_config(&cfg, &[], &existing);
        install_config(&cfg, &cleared, &staging).unwrap();
        assert!(!cfg.generated_ssh_config().exists());
        assert!(!cfg.ssh_status_all().exists());
        assert_eq!(
            fs::read_to_string(&user_config).unwrap(),
            "Host human\n    User me\n"
        );
    }

    #[test]
    fn dry_run_writes_and_removes_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let mut cfg = temp_config(temp.path());
        cfg.dry_run = true;
        let staging = temp.path().join("staging");
        fs::create_dir_all(&staging).unwrap();
        let rendered = render_config(&cfg, &[record("a", 4097, 1)], "");
        install_config(&cfg, &rendered, &staging).unwrap();
        assert!(!cfg.ssh_dir.exists());
        assert!(!cfg.user_ssh_config().exists());
        assert!(!cfg.generated_ssh_config().exists());
    }

    #[test]
    fn record_status_and_registry_round_trip_without_legacy_accounts() {
        let temp = tempfile::tempdir().unwrap();
        let mut cfg = temp_config(temp.path());
        cfg.runs = temp.path().join("runs");
        let rec = record("a", 4097, 1);
        state::save_record(&cfg, &rec).unwrap();
        assert_eq!(state::load_record(&cfg, "a").unwrap(), Some(rec));
    }
}
