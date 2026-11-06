use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use serde_json::json;

use crate::cli::ListArgs;
use crate::config::Config;
use crate::exec::{have, warm_sudo};
use crate::libvirt::{libvirt_socket_active, virsh_text};
use crate::state::{self, RunRecord};

struct Entry {
    id: String,
    alias: String,
    domain: String,
    port: Option<u16>,
    created: String,
    tracked: bool,
    phase: String,
    state: String,
}

pub fn run(cfg: Config, args: ListArgs) -> Result<()> {
    let records = state::load_records(&cfg)?;
    let mut entries: BTreeMap<String, Entry> = BTreeMap::new();

    for record in &records {
        entries.insert(record.id.clone(), entry_from_record(record));
    }

    // Runs booted by an older `skybox vm` have a run dir and meta.env but no
    // JSON record. Show them instead of hiding a live guest.
    for id in state::run_dir_ids(&cfg) {
        if entries.contains_key(&id) {
            continue;
        }
        let entry = match state::meta_record(&cfg, &id) {
            Some(record) => entry_from_record(&record),
            None => Entry {
                id: id.clone(),
                alias: state::alias_for(&id),
                domain: cfg.domain_name(&id),
                port: None,
                created: String::new(),
                tracked: false,
                phase: "untracked".to_string(),
                state: "unknown".to_string(),
            },
        };
        entries.insert(id, entry);
    }

    let domains = domain_names(&cfg);
    if let Some(names) = &domains {
        for id in state::domain_ids(&cfg.domain_prefix, names) {
            if entries.contains_key(&id) {
                continue;
            }
            let entry = match state::meta_record(&cfg, &id) {
                Some(record) => entry_from_record(&record),
                None => Entry {
                    id: id.clone(),
                    alias: state::alias_for(&id),
                    domain: cfg.domain_name(&id),
                    port: None,
                    created: String::new(),
                    tracked: false,
                    phase: "untracked".to_string(),
                    state: "unknown".to_string(),
                },
            };
            entries.insert(id, entry);
        }
    }

    for entry in entries.values_mut() {
        entry.state = match &domains {
            Some(names) => host_state(&cfg, entry, names),
            None => "unknown".to_string(),
        };
    }

    if args.json {
        let rows: Vec<_> = entries
            .values()
            .map(|entry| {
                json!({
                    "id": entry.id,
                    "alias": entry.alias,
                    "domain": entry.domain,
                    "ssh_port": entry.port,
                    "state": entry.state,
                    "phase": entry.phase,
                    "tracked": entry.tracked,
                    "created": entry.created,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }

    if entries.is_empty() {
        say!("no VM runs");
        return Ok(());
    }

    let id_width = entries.keys().map(String::len).max().unwrap_or(2).max(2);
    let alias_width = entries
        .values()
        .map(|entry| entry.alias.len())
        .max()
        .unwrap_or(5)
        .max(5);
    let state_width = entries
        .values()
        .map(|entry| entry.state.len())
        .max()
        .unwrap_or(5)
        .max(5);

    println!(
        "{:<id_width$}  {:<alias_width$}  {:>5}  {:<state_width$}  {:<7}  CREATED",
        "ID",
        "ALIAS",
        "SSH",
        "STATE",
        "TRACKED",
        id_width = id_width,
        alias_width = alias_width,
        state_width = state_width,
    );
    for entry in entries.values() {
        println!(
            "{:<id_width$}  {:<alias_width$}  {:>5}  {:<state_width$}  {:<7}  {}",
            entry.id,
            entry.alias,
            entry
                .port
                .map(|port| port.to_string())
                .unwrap_or_else(|| "-".to_string()),
            entry.state,
            if entry.tracked { "yes" } else { "no" },
            if entry.created.is_empty() {
                "-"
            } else {
                entry.created.as_str()
            },
            id_width = id_width,
            alias_width = alias_width,
            state_width = state_width,
        );
    }
    say!("stop one: skybox vm down <id>; stop all: skybox vm down --all");
    Ok(())
}

fn entry_from_record(record: &RunRecord) -> Entry {
    Entry {
        id: record.id.clone(),
        alias: record.alias.clone(),
        domain: record.domain.clone(),
        port: Some(record.port),
        created: record.created.clone(),
        tracked: record.phase != "untracked",
        phase: record.phase.clone(),
        state: "unknown".to_string(),
    }
}

fn domain_names(cfg: &Config) -> Option<String> {
    if cfg.dry_run || !have("virsh") || !libvirt_socket_active() {
        return None;
    }
    if let Err(error) = warm_sudo(cfg) {
        warn!("cannot ask libvirt for domain state: {error:#}");
        return None;
    }
    match virsh_text(cfg, &["list", "--all", "--name"]) {
        Ok(text) => Some(text),
        Err(error) => {
            warn!("cannot ask libvirt for domain state: {error:#}");
            None
        }
    }
}

fn host_state(cfg: &Config, entry: &Entry, names: &str) -> String {
    let defined: BTreeSet<&str> = names.lines().map(str::trim).collect();
    if !defined.contains(entry.domain.as_str()) {
        return if entry.phase == state::STARTING {
            state::STARTING.to_string()
        } else {
            "not defined".to_string()
        };
    }
    virsh_text(cfg, &["domstate", &entry.domain])
        .map(|text| text.trim().to_string())
        .unwrap_or_else(|_| "unknown".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::values::valid_id;

    #[test]
    fn domain_list_parsing_ignores_other_domains() {
        assert_eq!(
            state::domain_ids(
                "opencode-vm",
                "opencode-vm-a\nopencode-vm-b\nsomething-else\n"
            ),
            vec!["a", "b"]
        );
        assert!(valid_id("a"));
    }
}
