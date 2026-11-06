use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use tempfile::NamedTempFile;

use crate::config::Config;
use crate::exec::create_dir_mode;
use crate::values::{now_iso, now_ms, ports_in_use, valid_id};

pub const STARTING: &str = "starting";
pub const READY: &str = "ready";

/// One booted (or booting) guest.
///
/// The record is the index: the human state dir holds one small JSON file per
/// run, so two `up`s cannot lose each other's entry. The run dir and libvirt
/// remain the authority for the guest itself; `list` reconciles all three.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunRecord {
    pub id: String,
    pub domain: String,
    pub port: u16,
    pub alias: String,
    pub started: u64,
    pub created: String,
    pub phase: String,
    pub strict: bool,
}

impl RunRecord {
    pub fn starting(cfg: &Config, id: &str, port: u16) -> Self {
        Self {
            id: id.to_string(),
            domain: cfg.domain_name(id),
            port,
            alias: alias_for(id),
            started: now_ms(),
            created: now_iso(),
            phase: STARTING.to_string(),
            strict: true,
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "domain": self.domain,
            "port": self.port,
            "alias": self.alias,
            "started": self.started,
            "created": self.created,
            "phase": self.phase,
            "strict": self.strict,
        })
    }

    fn from_json(value: &Value) -> Option<Self> {
        let id = value.get("id")?.as_str()?.to_string();
        if !valid_id(&id) {
            return None;
        }
        let port = u16::try_from(value.get("port")?.as_u64()?).ok()?;
        if port == 0 {
            return None;
        }
        let alias = value
            .get("alias")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| alias_for(&id));
        Some(Self {
            id,
            domain: value.get("domain")?.as_str()?.to_string(),
            port,
            alias,
            started: value.get("started")?.as_u64()?,
            created: value.get("created")?.as_str()?.to_string(),
            phase: value.get("phase")?.as_str()?.to_string(),
            strict: value.get("strict").and_then(Value::as_bool).unwrap_or(true),
        })
    }

    pub fn status_text(&self) -> String {
        format!(
            "id={}\ndomain={}\nalias={}\nssh_port={}\nstarted={}\n",
            self.id, self.domain, self.alias, self.port, self.created
        )
    }
}

pub fn alias_for(id: &str) -> String {
    format!("vm-{}", id.to_ascii_lowercase())
}

pub fn save_record(cfg: &Config, record: &RunRecord) -> Result<()> {
    let dir = cfg.records_dir();
    create_dir_mode(&dir, 0o755)?;
    let path = cfg.record_path(&record.id);
    let body =
        serde_json::to_string_pretty(&record.to_json()).context("serialize the run record")?;
    let mut tmp = NamedTempFile::new_in(&dir)
        .with_context(|| format!("create a temporary record in {}", dir.display()))?;
    tmp.write_all(body.as_bytes())
        .and_then(|_| tmp.write_all(b"\n"))
        .with_context(|| format!("write a temporary record in {}", dir.display()))?;
    tmp.persist(&path)
        .map_err(|error| anyhow!("write {}: {}", path.display(), error.error))?;
    Ok(())
}

pub fn load_record(cfg: &Config, id: &str) -> Result<Option<RunRecord>> {
    let path = cfg.record_path(id);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(anyhow!("read {}: {error}", path.display())),
    };
    let value: Value =
        serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
    let record = RunRecord::from_json(&value)
        .ok_or_else(|| anyhow!("{} is not a valid run record", path.display()))?;
    if record.id != id {
        bail!("{} records run '{}', not '{id}'", path.display(), record.id);
    }
    Ok(Some(record))
}

pub fn load_records(cfg: &Config) -> Result<Vec<RunRecord>> {
    let dir = cfg.records_dir();
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(anyhow!("read {}: {error}", dir.display())),
    };

    let mut records = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => {
                warn!("ignoring {}: {error}", path.display());
                continue;
            }
        };
        let value: Value = match serde_json::from_str(&text) {
            Ok(value) => value,
            Err(error) => {
                warn!("ignoring {}: {error}", path.display());
                continue;
            }
        };
        match RunRecord::from_json(&value) {
            Some(record) => records.push(record),
            None => warn!("ignoring {}: not a valid run record", path.display()),
        }
    }
    records.sort_by_key(|record| record.started);
    Ok(records)
}

pub fn remove_record(cfg: &Config, id: &str) -> Result<()> {
    let path = cfg.record_path(id);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(anyhow!("remove {}: {error}", path.display())),
    }
}

pub fn latest_ready(records: &[RunRecord]) -> Option<&RunRecord> {
    records
        .iter()
        .filter(|record| record.phase == READY)
        .max_by_key(|record| record.started)
}

pub fn write_last_id(cfg: &Config, id: Option<&str>) -> Result<()> {
    let path = cfg.last_id_path();
    match id {
        Some(id) => {
            create_dir_mode(&cfg.state, 0o755)?;
            fs::write(&path, format!("{id}\n")).with_context(|| format!("write {}", path.display()))
        }
        None => match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(anyhow!("remove {}: {error}", path.display())),
        },
    }
}

/// Pick the ssh forward for a new guest.
///
/// `requested` is an explicit `--port`; without one the first free port in the
/// configured range is used. A port assigned to another run counts as used even
/// when its passt process has not bound it yet.
pub fn choose_port<F>(
    records: &[RunRecord],
    requested: Option<u16>,
    first: u16,
    last: u16,
    in_use: F,
) -> Result<u16>
where
    F: Fn(u16) -> bool,
{
    if let Some(port) = requested {
        if port == 0 {
            bail!("bad --port 0: choose 1..=65535");
        }
        if let Some(run) = records.iter().find(|record| record.port == port) {
            bail!(
                "ssh port {port} is already assigned to run {} — pick another --port",
                run.id
            );
        }
        if in_use(port) {
            bail!("port {port} is already in use on 127.0.0.1 — use --port");
        }
        return Ok(port);
    }

    if first == 0 {
        bail!("VM_SSH_PORT must be 1..=65535");
    }
    for port in first..=last {
        if records.iter().any(|record| record.port == port) {
            continue;
        }
        if in_use(port) {
            continue;
        }
        return Ok(port);
    }
    bail!("no free ssh port in {first}..={last} — stop a run or set VM_SSH_PORT/VM_SSH_PORT_MAX")
}

pub fn allocate_port(cfg: &Config, records: &[RunRecord], requested: Option<u16>) -> Result<u16> {
    let used = ports_in_use();
    choose_port(records, requested, cfg.ssh_port, cfg.ssh_port_max, |port| {
        used.contains(&port)
    })
}

/// Claim the shared state before an `up` or `down` changes it.
///
/// One blocking `flock` covers id/port reservation, the base image, and the
/// agent's ssh config. Boots serialize; the guests still run concurrently.
pub struct StateLock {
    file: File,
}

impl StateLock {
    pub fn acquire(cfg: &Config) -> Result<Self> {
        create_dir_mode(&cfg.state, 0o755)?;
        let path = cfg.lock_path();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)
            .with_context(|| format!("open {}", path.display()))?;
        // SAFETY: flock has no preconditions; the fd is valid for the lifetime
        // of `file`.
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if result != 0 {
            bail!("lock {}: {}", path.display(), io::Error::last_os_error());
        }
        Ok(Self { file })
    }
}

impl Drop for StateLock {
    fn drop(&mut self) {
        // Closing the fd releases the lock; the explicit unlock is harmless and
        // keeps the intent local to this type.
        // SAFETY: the fd is still valid during Drop.
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

pub fn run_dir_ids(cfg: &Config) -> Vec<String> {
    let entries = match fs::read_dir(&cfg.runs) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    let mut ids = Vec::new();
    for entry in entries.flatten() {
        let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        if !is_dir {
            continue;
        }
        let id = entry.file_name().to_string_lossy().into_owned();
        if valid_id(&id) {
            ids.push(id);
        }
    }
    ids.sort();
    ids
}

/// IDs of domains whose name is `<prefix>-<id>`.
pub fn domain_ids(prefix: &str, names: &str) -> Vec<String> {
    names
        .lines()
        .filter_map(|line| {
            let name = line.trim();
            let id = name.strip_prefix(prefix)?.strip_prefix('-')?;
            if valid_id(id) {
                Some(id.to_string())
            } else {
                None
            }
        })
        .collect()
}

pub fn all_ids(cfg: &Config, domains: &[String]) -> Result<Vec<String>> {
    let mut ids: BTreeSet<String> = load_records(cfg)?
        .into_iter()
        .map(|record| record.id)
        .collect();
    ids.extend(run_dir_ids(cfg));
    ids.extend(domains.iter().cloned());
    Ok(ids.into_iter().collect())
}

pub fn meta_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let (name, value) = line.split_once('=')?;
        (name == key).then_some(value.trim())
    })
}

/// A record reconstructed from a run directory, for runs booted by an older
/// `skybox vm` that did not write the JSON index.
pub fn meta_record(cfg: &Config, id: &str) -> Option<RunRecord> {
    let text = fs::read_to_string(cfg.run_dir(id).join("meta.env")).ok()?;
    let port = meta_value(&text, "ssh_port")
        .and_then(|value| value.parse().ok())
        .unwrap_or(cfg.ssh_port);
    if port == 0 {
        return None;
    }
    Some(RunRecord {
        id: id.to_string(),
        domain: cfg.domain_name(id),
        port,
        alias: alias_for(id),
        started: 0,
        created: meta_value(&text, "created").unwrap_or("").to_string(),
        phase: "untracked".to_string(),
        strict: false,
    })
}

pub fn read_last_id(cfg: &Config) -> Option<String> {
    let text = fs::read_to_string(cfg.last_id_path()).ok()?;
    let id = text.trim();
    valid_id(id).then(|| id.to_string())
}

pub fn path_is_within(path: &Path, parent: &Path) -> bool {
    path.starts_with(parent) && path != parent
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_config;

    fn record(id: &str, port: u16, started: u64, phase: &str) -> RunRecord {
        RunRecord {
            id: id.to_string(),
            domain: format!("opencode-vm-{id}"),
            port,
            alias: alias_for(id),
            started,
            created: "2026-11-06T00:00:00+00:00".to_string(),
            phase: phase.to_string(),
            strict: true,
        }
    }

    #[test]
    fn aliases_are_prefixed_and_lowercase() {
        assert_eq!(alias_for("Build-1"), "vm-build-1");
    }

    #[test]
    fn records_round_trip_through_json() {
        let record = record("a", 4097, 10, READY);
        let parsed = RunRecord::from_json(&record.to_json()).unwrap();
        assert_eq!(parsed, record);
    }

    #[test]
    fn explicit_port_must_be_free() {
        let records = vec![record("a", 4097, 1, READY)];
        assert_eq!(
            choose_port(&records, Some(4098), 4097, 4197, |_| false).unwrap(),
            4098
        );
        assert!(choose_port(&records, Some(4097), 4097, 4197, |_| false).is_err());
        assert!(choose_port(&records, Some(4098), 4097, 4197, |p| p == 4098).is_err());
    }

    #[test]
    fn automatic_port_skips_records_and_listening_ports() {
        let records = vec![record("a", 4097, 1, READY)];
        let port = choose_port(&records, None, 4097, 4197, |p| p == 4098).unwrap();
        assert_eq!(port, 4099);
    }

    #[test]
    fn automatic_port_reports_an_exhausted_range() {
        let records = vec![record("a", 4097, 1, READY)];
        assert!(choose_port(&records, None, 4097, 4097, |_| false).is_err());
    }

    #[test]
    fn latest_ready_ignores_starting_runs() {
        let records = vec![
            record("a", 4097, 10, READY),
            record("b", 4098, 20, STARTING),
            record("c", 4099, 5, READY),
        ];
        assert_eq!(latest_ready(&records).unwrap().id, "a");
    }

    #[test]
    fn domain_names_become_ids() {
        assert_eq!(
            domain_ids("opencode-vm", "opencode-vm-a\nopencode-vm-b\nother\n"),
            vec!["a", "b"]
        );
    }

    #[test]
    fn saving_and_loading_runs_uses_one_file_each() {
        let mut cfg = test_config();
        let dir = tempfile::tempdir().unwrap();
        cfg.state = dir.path().to_path_buf();
        let first = record("a", 4097, 1, READY);
        let second = record("b", 4098, 2, READY);
        save_record(&cfg, &first).unwrap();
        save_record(&cfg, &second).unwrap();
        assert_eq!(load_record(&cfg, "a").unwrap(), Some(first));
        assert_eq!(load_records(&cfg).unwrap().len(), 2);
        remove_record(&cfg, "a").unwrap();
        assert_eq!(load_record(&cfg, "a").unwrap(), None);
    }

    #[test]
    fn meta_values_are_read_from_the_run_dir() {
        let text = "id=a\ndomain=opencode-vm-a\nssh_port=4098\n";
        assert_eq!(meta_value(text, "ssh_port"), Some("4098"));
        assert_eq!(meta_value(text, "missing"), None);
    }
}
