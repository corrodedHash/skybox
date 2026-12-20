//! `skybox allow-pr` — explicit, human-owned grants for PR updates.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};

use crate::paths::Paths;
use crate::session::{self, ExportRecord, SessionRecord};

use super::{load_paths, print_usage};

pub fn allow_pr_command(args: &[OsString]) -> Result<(), i32> {
    let mut list = false;
    let mut remove = false;
    let mut number: Option<u64> = None;
    let mut project: Option<OsString> = None;

    for arg in args {
        match arg.to_str() {
            Some("--help") | Some("-h") => {
                print_usage();
                return Ok(());
            }
            Some("--list") => list = true,
            Some("--remove") => remove = true,
            Some(text) if text.starts_with('-') => {
                eprintln!("skybox: unrecognized argument for `skybox allow-pr`: {text}");
                return Err(2);
            }
            _ => {
                if number.is_none() && !list {
                    match arg.to_str().and_then(|value| value.parse::<u64>().ok()) {
                        Some(value) if value > 0 => number = Some(value),
                        _ => {
                            eprintln!("skybox: `skybox allow-pr` expects a pull-request number");
                            return Err(2);
                        }
                    }
                } else if project.is_none() {
                    project = Some(arg.clone());
                } else {
                    eprintln!("skybox: `skybox allow-pr` takes at most one project");
                    return Err(2);
                }
            }
        }
    }

    if list && remove {
        eprintln!("skybox: `skybox allow-pr` takes --list or --remove, not both");
        return Err(2);
    }
    if remove && number.is_none() {
        eprintln!("skybox: `skybox allow-pr --remove` needs a pull-request number");
        return Err(2);
    }
    if !list && !remove && number.is_none() {
        eprintln!("skybox: `skybox allow-pr` needs a pull-request number");
        return Err(2);
    }

    let paths = load_paths()?;
    let state_dir = paths.state_home.join("skybox");
    let state = match skybox_state::State::open_or_create(&state_dir) {
        Ok(state) => state,
        Err(error) => {
            eprintln!(
                "skybox: could not open the state directory {}: {error}",
                state_dir.display()
            );
            return Err(1);
        }
    };

    if list {
        let filter = match project.as_deref() {
            Some(project) => match resolve_grant_target(&paths, Some(project)) {
                Ok((owner, repo, _name)) => Some((owner, repo)),
                Err(message) => {
                    eprintln!("skybox: {message}");
                    return Err(1);
                }
            },
            None => None,
        };
        let records = match state.list_allow(
            filter
                .as_ref()
                .map(|(owner, repo)| (owner.as_str(), repo.as_str())),
        ) {
            Ok(records) => records,
            Err(error) => {
                eprintln!("skybox: could not read the grants: {error}");
                return Err(1);
            }
        };
        if records.is_empty() {
            println!("skybox: no explicitly allowed pull requests");
        }
        for record in records {
            println!("{}/{}#{}", record.owner, record.repo, record.number);
        }
        return Ok(());
    }

    let number = number.expect("checked above");

    if remove {
        // An explicit project is authoritative. Without one, use the current
        // session; if the grant outlived the session, fall back to the one
        // grant with this number so the human can still revoke it.
        let resolved = match project.as_deref() {
            Some(project) => match resolve_grant_target(&paths, Some(project)) {
                Ok(resolved) => Some(resolved),
                Err(message) => {
                    eprintln!("skybox: {message}");
                    return Err(1);
                }
            },
            None => resolve_grant_target(&paths, None).ok(),
        };
        if let Some((owner, repo, _name)) = resolved {
            match state.remove_allow(&owner, &repo, number) {
                Ok(true) => println!("removed {owner}/{repo}#{number}"),
                Ok(false) => println!("no explicit grant for {owner}/{repo}#{number}"),
                Err(error) => {
                    eprintln!("skybox: could not remove the grant: {error}");
                    return Err(1);
                }
            }
            return Ok(());
        }

        let records = match state.list_allow(None) {
            Ok(records) => records,
            Err(error) => {
                eprintln!("skybox: could not read the grants: {error}");
                return Err(1);
            }
        };
        let matches: Vec<_> = records
            .into_iter()
            .filter(|record| record.number == number)
            .collect();
        match matches.as_slice() {
            [] => println!("no explicit grant for #{number}"),
            [record] => match state.remove_allow(&record.owner, &record.repo, number) {
                Ok(_) => println!("removed {}/{}#{}", record.owner, record.repo, number),
                Err(error) => {
                    eprintln!("skybox: could not remove the grant: {error}");
                    return Err(1);
                }
            },
            _ => {
                println!("grant #{number} exists in several repositories:");
                for record in matches {
                    println!("  {}/{}", record.owner, record.repo);
                }
                println!("name the project: skybox allow-pr --remove {number} <project>");
            }
        }
        return Ok(());
    }

    let (owner, repo, name) = match resolve_grant_target(&paths, project.as_deref()) {
        Ok(resolved) => resolved,
        Err(message) => {
            eprintln!("skybox: {message}");
            return Err(1);
        }
    };

    let record = skybox_state::AllowRecord {
        owner: owner.clone(),
        repo: repo.clone(),
        number,
    };
    if let Err(error) = state.write_allow(&record) {
        eprintln!("skybox: could not store the grant: {error}");
        return Err(1);
    }
    println!(
        "allowed {owner}/{repo}#{number} for `open_pr` + `edit_pr` (non-force; export `{name}`)"
    );
    Ok(())
}

fn resolve_grant_target(
    paths: &Paths,
    project: Option<&OsStr>,
) -> Result<(String, String, String), String> {
    let records = session::list_records(paths)?;
    let cwd = std::env::current_dir()
        .map_err(|error| format!("could not read the current directory: {error}"))?;
    let record = session::find_session(&records, project, &cwd)?;
    let candidate = target_candidate(project, &cwd);
    let export = select_export(&record, &candidate)?;
    let origin_path = paths
        .session_state_dir(&record.session_id)
        .join("origins")
        .join(&export.name);
    let metadata = fs::symlink_metadata(&origin_path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            format!(
                "no recorded remote for `{}` — run `skybox` in the project first",
                export.name
            )
        } else {
            format!("could not inspect {}: {error}", origin_path.display())
        }
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(format!(
            "recorded origin for `{}` is not a regular file; re-run `skybox`",
            export.name
        ));
    }
    let text = fs::read_to_string(&origin_path)
        .map_err(|error| format!("could not read {}: {error}", origin_path.display()))?;
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|_| {
        format!(
            "recorded origin for `{}` is corrupt; re-run `skybox`",
            export.name
        )
    })?;
    let remote = value
        .get("remote")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            format!(
                "recorded origin for `{}` is corrupt; re-run `skybox`",
                export.name
            )
        })?;
    let remote = skybox_policy::parse_github_remote(remote).map_err(|error| error.to_string())?;
    Ok((remote.owner, remote.repo, export.name.clone()))
}

fn target_candidate(project: Option<&OsStr>, cwd: &Path) -> PathBuf {
    match project {
        Some(project) => {
            let raw = Path::new(project);
            let joined = if raw.is_absolute() {
                raw.to_path_buf()
            } else {
                cwd.join(raw)
            };
            if joined.exists() {
                fs::canonicalize(&joined).unwrap_or_else(|_| skybox_policy::normalize_path(&joined))
            } else {
                skybox_policy::normalize_path(&joined)
            }
        }
        None => fs::canonicalize(cwd).unwrap_or_else(|_| skybox_policy::normalize_path(cwd)),
    }
}

fn select_export<'a>(
    record: &'a SessionRecord,
    candidate: &Path,
) -> Result<&'a ExportRecord, String> {
    if let [export] = record.exports.as_slice() {
        return Ok(export);
    }
    let candidate = skybox_policy::normalize_path(candidate);
    let mut best: Option<(usize, &ExportRecord)> = None;
    for export in &record.exports {
        for root in [&export.path, &export.source] {
            let root = skybox_policy::normalize_path(root);
            if candidate == root || skybox_policy::path_is_under(&candidate, &root) {
                let length = root.as_os_str().len();
                if best.is_none_or(|(best_length, _)| length > best_length) {
                    best = Some((length, export));
                }
            }
        }
    }
    best.map(|(_, export)| export).ok_or_else(|| {
        format!(
            "could not match {} to a session export; pass the project path",
            candidate.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::write_record;
    use std::os::unix::fs::PermissionsExt;

    fn paths(temp: &tempfile::TempDir) -> Paths {
        Paths {
            home: temp.path().join("home"),
            data_home: temp.path().join("data"),
            state_home: temp.path().join("state"),
            config_home: temp.path().join("config"),
            runtime_home: temp.path().join("run"),
        }
    }

    fn project(temp: &tempfile::TempDir, name: &str) -> PathBuf {
        let path = temp.path().join(name);
        fs::create_dir_all(&path).unwrap();
        fs::canonicalize(path).unwrap()
    }

    #[test]
    fn resolves_the_recorded_remote_from_the_session_origin_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let project = project(&temp, "work/app");
        let id = "app-0123456789ab";
        let mut record = SessionRecord::new(id, &project, None);
        record.exports = vec![ExportRecord {
            name: "app".to_owned(),
            path: project.clone(),
            source: project.clone(),
        }];
        let state_dir = paths.session_state_dir(id);
        write_record(&state_dir, &record).unwrap();
        let origins = state_dir.join("origins");
        fs::create_dir_all(&origins).unwrap();
        fs::set_permissions(&origins, fs::Permissions::from_mode(0o700)).unwrap();
        let origin = origins.join("app");
        fs::write(
            &origin,
            serde_json::to_vec(&serde_json::json!({
                "source": project.to_string_lossy(),
                "remote": "git@github.com:owner/repo.git",
            }))
            .unwrap(),
        )
        .unwrap();

        let resolved = resolve_grant_target(&paths, Some(OsStr::new("app"))).unwrap();
        assert_eq!(
            resolved,
            ("owner".to_owned(), "repo".to_owned(), "app".to_owned())
        );
        let resolved =
            resolve_grant_target(&paths, Some(project.as_os_str())).unwrap();
        assert_eq!(resolved.0, "owner");
    }

    #[test]
    fn rejects_a_symlinked_or_missing_origin_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let project = project(&temp, "work/app");
        let id = "app-0123456789ab";
        let mut record = SessionRecord::new(id, &project, None);
        record.exports = vec![ExportRecord {
            name: "app".to_owned(),
            path: project.clone(),
            source: project.clone(),
        }];
        let state_dir = paths.session_state_dir(id);
        write_record(&state_dir, &record).unwrap();
        let origins = state_dir.join("origins");
        fs::create_dir_all(&origins).unwrap();
        let target_name = OsStr::new("app");
        assert!(resolve_grant_target(&paths, Some(target_name))
            .unwrap_err()
            .contains("no recorded remote"));

        let target = temp.path().join("elsewhere");
        fs::write(&target, "{}").unwrap();
        let origin = origins.join("app");
        std::os::unix::fs::symlink(&target, &origin).unwrap();
        assert!(resolve_grant_target(&paths, Some(target_name))
            .unwrap_err()
            .contains("not a regular file"));
    }
}
