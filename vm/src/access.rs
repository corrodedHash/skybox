use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use tempfile::NamedTempFile;

use crate::config::Config;
use crate::exec::{create_dir_mode, set_mode, write_text};
use crate::state::{RunRecord, READY};

/// Fixed location inside the session container. The per-session runtime
/// directory is mounted read-only at `/run/skybox`, so staging its `vm/`
/// subtree exposes the SSH material without mounting any host SSH tree.
pub const CONTAINER_SSH_ROOT: &str = "/run/skybox/vm";

fn container_key_path(id: &str) -> PathBuf {
    PathBuf::from(CONTAINER_SSH_ROOT)
        .join(id)
        .join("id_ed25519")
}

fn container_known_hosts_path(id: &str) -> PathBuf {
    PathBuf::from(CONTAINER_SSH_ROOT)
        .join(id)
        .join("known_hosts")
}

/// Rendered SSH integration files for the current registry state.
pub struct RenderedConfig {
    /// Content of `$XDG_DATA_HOME/skybox/vm/ssh/config` (host-facing, opt-in).
    pub generated: String,
    /// Content of `$XDG_DATA_HOME/skybox/vm/ssh/container/config`
    /// (container-facing, copied into each session runtime as `vm/config`).
    pub container: String,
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

fn host_block(
    record: &RunRecord,
    host: &str,
    marker: &str,
    identity: &Path,
    known_hosts: &Path,
) -> String {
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
        identity = ssh_token(identity),
        strict = strict,
        known_hosts = ssh_token(known_hosts),
    )
}

fn render_blocks<F>(ready: &[&RunRecord], paths: F) -> String
where
    F: Fn(&str) -> (PathBuf, PathBuf),
{
    let mut rendered = String::new();
    if let Some(latest) = ready.last() {
        let (identity, known_hosts) = paths(&latest.id);
        rendered.push_str(&host_block(latest, "vm", "latest", &identity, &known_hosts));
    }
    for record in ready.iter().rev() {
        let (identity, known_hosts) = paths(&record.id);
        rendered.push_str(&host_block(
            record,
            &record.alias,
            &format!("run:{}", record.id),
            &identity,
            &known_hosts,
        ));
    }
    rendered
}

/// Regenerate the host-facing config, the container-facing config and the run
/// list from the registry. The host's `~/.ssh/config` is never read or written.
pub fn render_config(cfg: &Config, records: &[RunRecord]) -> RenderedConfig {
    let mut ready: Vec<&RunRecord> = records
        .iter()
        .filter(|record| record.phase == READY)
        .collect();
    ready.sort_by_key(|record| record.started);

    let generated = render_blocks(&ready, |id| (cfg.ssh_key(id), cfg.ssh_known_hosts(id)));
    let container = render_blocks(&ready, |id| {
        (container_key_path(id), container_known_hosts_path(id))
    });

    let mut status = String::new();
    for record in &ready {
        status.push_str(&format!(
            "id={} alias={} domain={} ssh_port={} started={}\n",
            record.id, record.alias, record.domain, record.port, record.created
        ));
    }
    RenderedConfig {
        generated,
        container,
        status,
    }
}

pub(crate) fn install_file(cfg: &Config, source: &Path, target: &Path, mode: u32) -> Result<()> {
    if cfg.dry_run {
        detail!(
            "+ install -m {mode:04o} {} {}",
            source.display(),
            target.display()
        );
        return Ok(());
    }
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let mut temp = NamedTempFile::new_in(parent)
        .with_context(|| format!("create a temporary file in {}", parent.display()))?;
    let mut input = fs::File::open(source).with_context(|| format!("open {}", source.display()))?;
    std::io::copy(&mut input, temp.as_file_mut())
        .with_context(|| format!("copy {} to {}", source.display(), target.display()))?;
    temp.as_file_mut()
        .flush()
        .with_context(|| format!("flush temporary file for {}", target.display()))?;
    set_mode(temp.path(), mode)?;
    temp.persist(target)
        .map_err(|error| anyhow!("replace {}: {}", target.display(), error.error))?;
    Ok(())
}

fn remove_file(cfg: &Config, path: &Path) -> Result<()> {
    if cfg.dry_run {
        detail!("+ rm -f {}", path.display());
        return Ok(());
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(anyhow!("remove {}: {error}", path.display())),
    }
}

fn ensure_root_dir(cfg: &Config, path: &Path) -> Result<()> {
    if cfg.dry_run {
        detail!("+ mkdir -p -m 0700 {}", path.display());
        return Ok(());
    }
    create_dir_mode(path, 0o700)?;
    set_mode(path, 0o700)
}

pub fn ensure_ssh_dirs(cfg: &Config) -> Result<()> {
    ensure_root_dir(cfg, &cfg.ssh_dir)?;
    ensure_root_dir(cfg, &cfg.container_ssh_dir())
}

fn ensure_run_dir(cfg: &Config, id: &str) -> Result<()> {
    ensure_root_dir(cfg, &cfg.ssh_run_dir(id))?;
    ensure_root_dir(cfg, &cfg.container_ssh_run_dir(id))
}

/// Install one run's SSH material into both the host-only and container-facing
/// views.
pub fn install_run_access(cfg: &Config, id: &str, key: &Path, known_hosts: &Path) -> Result<()> {
    ensure_run_dir(cfg, id)?;
    install_file(cfg, key, &cfg.ssh_key(id), 0o600)?;
    install_file(cfg, key, &cfg.container_ssh_key(id), 0o600)?;
    install_file(cfg, known_hosts, &cfg.ssh_known_hosts(id), 0o644)?;
    install_file(cfg, known_hosts, &cfg.container_ssh_known_hosts(id), 0o644)?;
    Ok(())
}

pub fn install_config(cfg: &Config, rendered: &RenderedConfig, tmp: &Path) -> Result<()> {
    let staged_generated = tmp.join("generated-ssh-config");
    let staged_container = tmp.join("container-ssh-config");
    let staged_status = tmp.join("status");
    write_text(&staged_generated, &rendered.generated)?;
    write_text(&staged_container, &rendered.container)?;
    write_text(&staged_status, &rendered.status)?;

    ensure_ssh_dirs(cfg)?;
    if rendered.generated.is_empty() {
        remove_file(cfg, &cfg.generated_ssh_config())?;
    } else {
        install_file(cfg, &staged_generated, &cfg.generated_ssh_config(), 0o600)?;
    }
    // The container-facing config exists even when there are no ready runs so
    // the session Include resolves to an empty file instead of a missing path.
    install_file(cfg, &staged_container, &cfg.container_ssh_config(), 0o600)?;
    if rendered.status.is_empty() {
        remove_file(cfg, &cfg.ssh_status_all())?;
    } else {
        install_file(cfg, &staged_status, &cfg.ssh_status_all(), 0o644)?;
    }
    Ok(())
}

pub fn remove_run_dir(cfg: &Config, id: &str) -> Result<()> {
    remove_path(&cfg.ssh_run_dir(id))?;
    remove_path(&cfg.container_ssh_run_dir(id))
}

fn write_file_mode(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    fs::write(path, bytes).with_context(|| format!("write {}", path.display()))?;
    set_mode(path, mode)
}

fn remove_path(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() => {
            fs::remove_dir_all(path).with_context(|| format!("remove {}", path.display()))
        }
        Ok(_) => fs::remove_file(path).with_context(|| format!("remove {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(anyhow!("stat {}: {error}", path.display())),
    }
}

fn copy_snapshot_tree(source: &Path, dest: &Path) -> Result<()> {
    for entry in fs::read_dir(source).with_context(|| format!("read {}", source.display()))? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .with_context(|| format!("stat {}", path.display()))?;
        let target = dest.join(entry.file_name());
        if file_type.is_symlink() {
            bail!("{} must not be a symlink", path.display());
        } else if file_type.is_dir() {
            create_dir_mode(&target, 0o700)?;
            set_mode(&target, 0o700)?;
            copy_snapshot_tree(&path, &target)?;
        } else if file_type.is_file() {
            let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
            write_file_mode(&target, &bytes, 0o600)?;
        } else {
            bail!("{} is not a regular file or directory", path.display());
        }
    }
    Ok(())
}

fn publish_snapshot(temporary: &Path, dest: &Path) -> Result<()> {
    match fs::symlink_metadata(dest) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            bail!("{} must not be a symlink", dest.display())
        }
        Ok(metadata) if !metadata.is_dir() => {
            bail!("{} is not a directory", dest.display())
        }
        Ok(_) => {
            rustix::fs::renameat_with(
                rustix::fs::CWD,
                temporary,
                rustix::fs::CWD,
                dest,
                rustix::fs::RenameFlags::EXCHANGE,
            )
            .with_context(|| format!("swap {}", dest.display()))?;
            remove_path(temporary)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::rename(temporary, dest).with_context(|| format!("publish {}", dest.display()))?;
        }
        Err(error) => return Err(anyhow!("stat {}: {error}", dest.display())),
    }
    Ok(())
}

fn stage_snapshot(source: &Path, dest: &Path) -> Result<()> {
    match fs::symlink_metadata(source) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            bail!("{} must not be a symlink", source.display())
        }
        Ok(metadata) if !metadata.is_dir() => {
            bail!("{} is not a directory", source.display())
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return remove_path(dest),
        Err(error) => return Err(anyhow!("stat {}: {error}", source.display())),
    }

    let parent = dest
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent directory", dest.display()))?;
    let temporary = parent.join(format!(".vm.tmp.{}", std::process::id()));
    let _ = remove_path(&temporary);
    let result = (|| -> Result<()> {
        create_dir_mode(&temporary, 0o700)?;
        set_mode(&temporary, 0o700)?;
        copy_snapshot_tree(source, &temporary)?;
        publish_snapshot(&temporary, dest)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = remove_path(&temporary);
    }
    result
}

/// Refresh the staged `vm/` snapshot in every existing session runtime
/// directory. A broken/unwritable session is skipped with a warning so it
/// cannot block VM lifecycle operations.
pub fn sync_session_runtimes(cfg: &Config) -> Result<()> {
    if cfg.dry_run {
        detail!(
            "would refresh staged VM SSH access under {}",
            cfg.sessions_runtime_root().display()
        );
        return Ok(());
    }
    let root = cfg.sessions_runtime_root();
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(anyhow!("read {}: {error}", root.display())),
    };
    for entry in entries.flatten() {
        let runtime_dir = entry.path();
        match entry.file_type() {
            Ok(file_type) if file_type.is_dir() => {}
            _ => continue,
        }
        if let Err(error) = stage_snapshot(&cfg.container_ssh_dir(), &runtime_dir.join("vm")) {
            warn!(
                "could not refresh staged VM SSH access in {}: {error:#}",
                runtime_dir.display()
            );
        }
    }
    Ok(())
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
        cfg.ssh_dir = dir.join("data/skybox/vm/ssh");
        cfg.runtime_home = dir.join("run");
        cfg
    }

    #[test]
    fn config_renders_host_and_container_views_without_host_ssh_config() {
        let cfg = test_config();
        let records = vec![record("a", 4097, 1), record("b", 4098, 2)];
        let rendered = render_config(&cfg, &records);
        let config = &rendered.generated;
        let container = &rendered.container;

        assert!(config.contains("Host vm-a"));
        assert!(config.contains("Host vm-b"));
        assert!(config.contains("Host vm\n"));
        assert!(config.contains("Port 4098"));
        assert!(config.contains("HostName 127.0.0.1"));
        assert!(config.contains(&format!(
            "IdentityFile {}/a/id_ed25519",
            cfg.ssh_dir.display()
        )));
        assert!(!config.contains("~/.ssh"));

        assert!(container.contains("Host vm-a"));
        assert!(container.contains("Host vm-b"));
        assert!(container.contains("Host vm\n"));
        assert!(container.contains("HostName 127.0.0.1"));
        assert!(container.contains("IdentityFile /run/skybox/vm/a/id_ed25519"));
        assert!(container.contains("UserKnownHostsFile /run/skybox/vm/a/known_hosts"));
        assert!(!container.contains(&cfg.ssh_dir.display().to_string()));

        assert!(rendered.status.contains("id=a alias=vm-a"));
        assert!(rendered.status.contains("id=b alias=vm-b"));
    }

    #[test]
    fn latest_alias_points_at_the_newest_ready_run() {
        let cfg = test_config();
        let records = vec![record("a", 4097, 1), record("b", 4098, 2)];
        let rendered = render_config(&cfg, &records);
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
    fn no_ready_runs_leaves_an_empty_container_config() {
        let cfg = test_config();
        let rendered = render_config(&cfg, &[]);
        assert!(rendered.generated.is_empty());
        assert!(rendered.container.is_empty());
        assert!(rendered.status.is_empty());
    }

    #[test]
    fn install_cleanup_and_runtime_sync_stay_within_skybox_paths() {
        let temp = tempfile::tempdir().unwrap();
        let cfg = temp_config(temp.path());
        let staging = temp.path().join("staging");
        fs::create_dir_all(&staging).unwrap();

        let host_ssh = temp.path().join("host-home/.ssh");
        fs::create_dir_all(&host_ssh).unwrap();
        let host_config = host_ssh.join("config");
        fs::write(&host_config, "Host human\n    User me\n").unwrap();
        fs::set_permissions(&host_config, fs::Permissions::from_mode(0o600)).unwrap();

        let session = cfg.sessions_runtime_root().join("app-0123456789ab");
        create_dir_mode(&session, 0o700).unwrap();
        fs::write(session.join("bridge.sock"), b"socket").unwrap();

        let records = vec![record("a", 4097, 1)];
        let rendered = render_config(&cfg, &records);
        install_config(&cfg, &rendered, &staging).unwrap();
        ensure_run_dir(&cfg, "a").unwrap();
        fs::write(cfg.ssh_key("a"), "host-key").unwrap();
        fs::write(cfg.ssh_known_hosts("a"), "host-known").unwrap();
        let container_key_source = staging.join("container-key");
        write_text(&container_key_source, "container-key").unwrap();
        let container_known_source = staging.join("container-known");
        write_text(&container_known_source, "container-known").unwrap();
        install_file(
            &cfg,
            &container_key_source,
            &cfg.container_ssh_key("a"),
            0o600,
        )
        .unwrap();
        install_file(
            &cfg,
            &container_known_source,
            &cfg.container_ssh_known_hosts("a"),
            0o644,
        )
        .unwrap();
        sync_session_runtimes(&cfg).unwrap();

        assert!(cfg.generated_ssh_config().is_file());
        assert!(cfg.container_ssh_config().is_file());
        assert!(cfg.ssh_status_all().is_file());
        assert_eq!(
            fs::read_to_string(&host_config).unwrap(),
            "Host human\n    User me\n"
        );
        assert_eq!(
            fs::read_to_string(session.join("vm/config")).unwrap(),
            rendered.container
        );
        assert_eq!(
            fs::read_to_string(session.join("vm/a/id_ed25519")).unwrap(),
            "container-key"
        );
        assert_eq!(
            fs::read_to_string(session.join("vm/a/known_hosts")).unwrap(),
            "container-known"
        );
        assert!(session.join("bridge.sock").exists());

        remove_run_dir(&cfg, "a").unwrap();
        let cleared = render_config(&cfg, &[]);
        install_config(&cfg, &cleared, &staging).unwrap();
        sync_session_runtimes(&cfg).unwrap();
        assert!(!cfg.generated_ssh_config().exists());
        assert!(!cfg.ssh_status_all().exists());
        assert_eq!(fs::read_to_string(cfg.container_ssh_config()).unwrap(), "");
        assert_eq!(fs::read_to_string(session.join("vm/config")).unwrap(), "");
        assert!(!session.join("vm/a").exists());
        assert_eq!(
            fs::read_to_string(&host_config).unwrap(),
            "Host human\n    User me\n"
        );
    }

    #[test]
    fn failed_snapshot_stage_leaves_the_existing_snapshot_intact() {
        let temp = tempfile::tempdir().unwrap();
        let cfg = temp_config(temp.path());
        let container = cfg.container_ssh_dir();
        let session = cfg.sessions_runtime_root().join("app-0123456789ab");
        create_dir_mode(&session, 0o700).unwrap();
        create_dir_mode(&container, 0o700).unwrap();
        write_text(&container.join("config"), "old config\n").unwrap();
        sync_session_runtimes(&cfg).unwrap();
        assert_eq!(
            fs::read_to_string(session.join("vm/config")).unwrap(),
            "old config\n"
        );

        write_text(&container.join("config"), "new config\n").unwrap();
        std::os::unix::fs::symlink("/etc/passwd", container.join("link")).unwrap();
        let error = stage_snapshot(&container, &session.join("vm")).unwrap_err();
        assert!(
            error.to_string().contains("must not be a symlink"),
            "{error:#}"
        );
        assert_eq!(
            fs::read_to_string(session.join("vm/config")).unwrap(),
            "old config\n"
        );
    }

    #[test]
    fn dry_run_writes_and_removes_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let mut cfg = temp_config(temp.path());
        cfg.dry_run = true;
        let staging = temp.path().join("staging");
        fs::create_dir_all(&staging).unwrap();
        let rendered = render_config(&cfg, &[record("a", 4097, 1)]);
        install_config(&cfg, &rendered, &staging).unwrap();
        assert!(!cfg.ssh_dir.exists());
        assert!(!cfg.generated_ssh_config().exists());
        assert!(!cfg.container_ssh_config().exists());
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
