//! `skybox allow-pr` — explicit, human-owned grants for PR updates.

use std::ffi::{OsStr, OsString};
use std::path::Path;

use skybox_state::OriginError;
use skybox_types::limits::MAX_ISSUE_NUMBER;

use crate::paths::{normalize_or_canonical, Paths};
use crate::session::{self, ExportRecord, SessionRecord};

use super::{load_paths, print_usage};

#[derive(Clone, Debug, PartialEq, Eq)]
enum AllowPrAction {
    List {
        project: Option<OsString>,
    },
    Grant {
        number: u64,
        project: Option<OsString>,
    },
    Remove {
        number: u64,
        project: Option<OsString>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    List,
    Remove,
}

pub fn allow_pr_command(args: &[OsString]) -> Result<(), i32> {
    let Some(action) = parse_action(args)? else {
        return Ok(());
    };
    let paths = load_paths()?;
    allow_pr_with_paths(action, &paths)
}

fn parse_action(args: &[OsString]) -> Result<Option<AllowPrAction>, i32> {
    let mut mode = None;
    let mut positionals = Vec::new();
    for arg in args {
        match arg.to_str() {
            Some("--help") | Some("-h") => {
                print_usage();
                return Ok(None);
            }
            Some("--list") => {
                if mode.is_some() {
                    eprintln!("skybox: `skybox allow-pr` takes one of --list or --remove");
                    return Err(2);
                }
                mode = Some(Mode::List);
            }
            Some("--remove") => {
                if mode.is_some() {
                    eprintln!("skybox: `skybox allow-pr` takes one of --list or --remove");
                    return Err(2);
                }
                mode = Some(Mode::Remove);
            }
            Some(text) if text.starts_with('-') => {
                eprintln!("skybox: unrecognized argument for `skybox allow-pr`: {text}");
                return Err(2);
            }
            _ => positionals.push(arg.clone()),
        }
    }

    match mode {
        Some(Mode::List) => {
            if positionals.len() > 1 {
                eprintln!("skybox: `skybox allow-pr --list` takes at most one project");
                return Err(2);
            }
            Ok(Some(AllowPrAction::List {
                project: positionals.into_iter().next(),
            }))
        }
        Some(Mode::Remove) => {
            let Some(number) = positionals.first() else {
                eprintln!("skybox: `skybox allow-pr --remove` needs a pull-request number");
                return Err(2);
            };
            if positionals.len() > 2 {
                eprintln!("skybox: `skybox allow-pr` takes at most one project");
                return Err(2);
            }
            Ok(Some(AllowPrAction::Remove {
                number: parse_number(number)?,
                project: positionals.get(1).cloned(),
            }))
        }
        None => {
            let Some(number) = positionals.first() else {
                eprintln!("skybox: `skybox allow-pr` needs a pull-request number");
                return Err(2);
            };
            if positionals.len() > 2 {
                eprintln!("skybox: `skybox allow-pr` takes at most one project");
                return Err(2);
            }
            Ok(Some(AllowPrAction::Grant {
                number: parse_number(number)?,
                project: positionals.get(1).cloned(),
            }))
        }
    }
}

fn parse_number(arg: &OsStr) -> Result<u64, i32> {
    let Some(text) = arg.to_str() else {
        eprintln!("skybox: `skybox allow-pr` expects a pull-request number");
        return Err(2);
    };
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        eprintln!("skybox: `skybox allow-pr` expects a pull-request number");
        return Err(2);
    }
    match text.parse::<u64>() {
        Ok(number) if (1..=MAX_ISSUE_NUMBER).contains(&number) => Ok(number),
        _ => {
            eprintln!("skybox: pull-request number must be between 1 and {MAX_ISSUE_NUMBER}");
            Err(2)
        }
    }
}

fn allow_pr_with_paths(action: AllowPrAction, paths: &Paths) -> Result<(), i32> {
    let state_dir = paths.provenance_root();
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

    match action {
        AllowPrAction::List { project } => {
            let filter = match project.as_deref() {
                Some(project) => match resolve_grant_target(paths, Some(project)) {
                    Ok(target) => Some((target.owner, target.repo)),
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
            Ok(())
        }
        AllowPrAction::Grant { number, project } => {
            let target = match resolve_grant_target(paths, project.as_deref()) {
                Ok(target) => target,
                Err(message) => {
                    eprintln!("skybox: {message}");
                    return Err(1);
                }
            };
            let record = skybox_state::AllowRecord {
                owner: target.owner.clone(),
                repo: target.repo.clone(),
                number,
            };
            if let Err(error) = state.write_allow(&record) {
                eprintln!("skybox: could not store the grant: {error}");
                return Err(1);
            }
            println!(
                "allowed {}/{}#{} for `open_pr` + `edit_pr` (non-force; export `{}`)",
                target.owner, target.repo, number, target.export_name
            );
            Ok(())
        }
        AllowPrAction::Remove { number, project } => {
            // An explicit project is authoritative. Without one, use the
            // current session; if the grant outlived the session, fall back to
            // the one grant with this number so the human can still revoke it.
            let resolved = match project.as_deref() {
                Some(project) => match resolve_grant_target(paths, Some(project)) {
                    Ok(target) => Some(target),
                    Err(message) => {
                        eprintln!("skybox: {message}");
                        return Err(1);
                    }
                },
                None => match resolve_grant_target(paths, None) {
                    Ok(target) => Some(target),
                    Err(message) if message.starts_with("no skybox session for") => None,
                    Err(message) => {
                        eprintln!("skybox: {message}");
                        return Err(1);
                    }
                },
            };
            if let Some(target) = resolved {
                match state.remove_allow(&target.owner, &target.repo, number) {
                    Ok(true) => println!("removed {}/{}#{number}", target.owner, target.repo),
                    Ok(false) => println!(
                        "no explicit grant for {}/{}#{number}",
                        target.owner, target.repo
                    ),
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
                [] => {
                    println!("no explicit grant for #{number}");
                    Ok(())
                }
                [record] => match state.remove_allow(&record.owner, &record.repo, number) {
                    Ok(_) => {
                        println!("removed {}/{}#{}", record.owner, record.repo, number);
                        Ok(())
                    }
                    Err(error) => {
                        eprintln!("skybox: could not remove the grant: {error}");
                        Err(1)
                    }
                },
                _ => {
                    eprintln!("skybox: grant #{number} exists in several repositories:");
                    for record in matches {
                        eprintln!("  {}/{}", record.owner, record.repo);
                    }
                    eprintln!(
                        "skybox: name the project: skybox allow-pr --remove {number} <project>"
                    );
                    Err(1)
                }
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct GrantTarget {
    pub(crate) owner: String,
    pub(crate) repo: String,
    pub(crate) export_name: String,
}

pub(crate) fn resolve_grant_target(
    paths: &Paths,
    project: Option<&OsStr>,
) -> Result<GrantTarget, String> {
    let records = session::list_records(paths)?;
    let cwd = std::env::current_dir()
        .map_err(|error| format!("could not read the current directory: {error}"))?;
    let record = session::find_session(&records, project, &cwd)?;
    let export = select_export(&record, project, &cwd)?;
    let origins = paths.session_state_dir(&record.session_id).join("origins");
    let recorded = skybox_state::read_origin_snapshot(&origins, &export.name, &export.path)
        .map_err(|error| origin_message(&export.name, error))?;
    let remote =
        skybox_policy::parse_github_remote(&recorded).map_err(|error| error.to_string())?;
    Ok(GrantTarget {
        owner: remote.owner,
        repo: remote.repo,
        export_name: export.name.clone(),
    })
}

fn origin_message(export: &str, error: OriginError) -> String {
    match error {
        OriginError::InvalidName => {
            format!("recorded origin for `{export}` has an invalid export name; re-run `skybox`")
        }
        OriginError::Missing => {
            format!("no recorded remote for `{export}` — run `skybox` in the project first")
        }
        OriginError::NotRegular => {
            format!("recorded origin for `{export}` is not a regular file; re-run `skybox`")
        }
        OriginError::Corrupt => {
            format!("recorded origin for `{export}` is corrupt; re-run `skybox`")
        }
        OriginError::SourceChanged => format!(
            "the export changed since the remote was recorded; re-run `skybox` in the project"
        ),
        OriginError::EmptyRemote => "the session project has no origin remote".to_owned(),
    }
}

fn select_export<'a>(
    record: &'a SessionRecord,
    project: Option<&OsStr>,
    cwd: &Path,
) -> Result<&'a ExportRecord, String> {
    if let Some(text) = project.and_then(|value| value.to_str()) {
        if let Some(export) = record.exports.iter().find(|export| export.name == text) {
            return Ok(export);
        }
        if text == record.session_id {
            if let [export] = record.exports.as_slice() {
                return Ok(export);
            }
        }
    }
    let candidate = match project {
        Some(project) => {
            let raw = Path::new(project);
            let joined = if raw.is_absolute() {
                raw.to_path_buf()
            } else {
                cwd.join(raw)
            };
            normalize_or_canonical(&joined)
        }
        None => normalize_or_canonical(cwd),
    };
    let mut best: Option<(usize, &ExportRecord)> = None;
    for export in &record.exports {
        for root in [&export.path, &export.source] {
            let root = normalize_or_canonical(root);
            if candidate == root || skybox_policy::path_is_under(&candidate, &root) {
                let length = root.as_os_str().len();
                if best.is_none_or(|(best_length, _)| length > best_length) {
                    best = Some((length, export));
                }
            }
        }
    }
    if let Some((_, export)) = best {
        return Ok(export);
    }
    if let [export] = record.exports.as_slice() {
        return Ok(export);
    }
    Err(format!(
        "could not match {} to a session export; pass the project path",
        candidate.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::write_record;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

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

    fn write_session(paths: &Paths, project: &Path, id: &str, export_name: &str, remote: &str) {
        let mut record = SessionRecord::new(id, project, None);
        record.exports = vec![ExportRecord {
            name: export_name.to_owned(),
            path: project.to_path_buf(),
            source: project.to_path_buf(),
        }];
        let state_dir = paths.session_state_dir(id);
        write_record(&state_dir, &record).unwrap();
        let origins = state_dir.join("origins");
        fs::create_dir_all(&origins).unwrap();
        fs::set_permissions(&origins, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            origins.join(export_name),
            serde_json::to_vec(&serde_json::json!({
                "source": project.to_string_lossy(),
                "remote": remote,
            }))
            .unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn resolves_the_recorded_remote_from_the_session_origin_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let project = project(&temp, "work/app");
        let id = "app-0123456789ab";
        write_session(&paths, &project, id, "app", "git@github.com:owner/repo.git");

        let target = resolve_grant_target(&paths, Some(OsStr::new("app"))).unwrap();
        assert_eq!(target.owner, "owner");
        assert_eq!(target.repo, "repo");
        assert_eq!(target.export_name, "app");
        let target = resolve_grant_target(&paths, Some(project.as_os_str())).unwrap();
        assert_eq!(target.owner, "owner");
    }

    #[test]
    fn rejects_a_symlinked_missing_or_changed_origin_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let project = project(&temp, "work/app");
        let id = "app-0123456789ab";
        write_session(&paths, &project, id, "app", "git@github.com:owner/repo.git");

        let origins = paths.session_state_dir(id).join("origins");
        let origin = origins.join("app");
        fs::remove_file(&origin).unwrap();
        assert!(resolve_grant_target(&paths, Some(OsStr::new("app")))
            .unwrap_err()
            .contains("no recorded remote"));

        let target = temp.path().join("elsewhere");
        fs::write(&target, "{}").unwrap();
        std::os::unix::fs::symlink(&target, &origin).unwrap();
        assert!(resolve_grant_target(&paths, Some(OsStr::new("app")))
            .unwrap_err()
            .contains("not a regular file"));

        fs::remove_file(&origin).unwrap();
        let other = temp.path().join("work/other");
        fs::create_dir_all(&other).unwrap();
        let other = fs::canonicalize(other).unwrap();
        fs::write(
            &origin,
            serde_json::to_vec(&serde_json::json!({
                "source": other.to_string_lossy(),
                "remote": "git@github.com:owner/repo.git",
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(resolve_grant_target(&paths, Some(OsStr::new("app")))
            .unwrap_err()
            .contains("export changed"));
    }

    #[test]
    fn grants_are_written_listed_and_removed_through_the_typed_command() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let project = project(&temp, "work/app");
        let id = "app-0123456789ab";
        write_session(&paths, &project, id, "app", "git@github.com:owner/repo.git");

        allow_pr_with_paths(
            AllowPrAction::Grant {
                number: 7,
                project: Some(project.clone().into_os_string()),
            },
            &paths,
        )
        .unwrap();
        let state = skybox_state::State::open(&paths.provenance_root()).unwrap();
        assert!(state.is_allowed("owner", "repo", 7));

        allow_pr_with_paths(
            AllowPrAction::List {
                project: Some(project.clone().into_os_string()),
            },
            &paths,
        )
        .unwrap();
        allow_pr_with_paths(
            AllowPrAction::Remove {
                number: 7,
                project: Some(project.into_os_string()),
            },
            &paths,
        )
        .unwrap();
        assert!(!state.is_allowed("owner", "repo", 7));
    }

    #[test]
    fn ambiguous_remove_exits_nonzero_and_changes_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let state = skybox_state::State::open_or_create(&paths.provenance_root()).unwrap();
        for repo in ["repo-a", "repo-b"] {
            state
                .write_allow(&skybox_state::AllowRecord {
                    owner: "owner".to_owned(),
                    repo: repo.to_owned(),
                    number: 7,
                })
                .unwrap();
        }
        let error = allow_pr_with_paths(
            AllowPrAction::Remove {
                number: 7,
                project: None,
            },
            &paths,
        )
        .unwrap_err();
        assert_eq!(error, 1);
        assert!(state.is_allowed("owner", "repo-a", 7));
        assert!(state.is_allowed("owner", "repo-b", 7));
    }

    #[test]
    fn argument_parser_is_typed_and_rejects_conflicts() {
        let strings =
            |values: &[&str]| -> Vec<OsString> { values.iter().map(OsString::from).collect() };
        assert_eq!(
            parse_action(&strings(&["7", "proj"])).unwrap(),
            Some(AllowPrAction::Grant {
                number: 7,
                project: Some(OsString::from("proj")),
            })
        );
        assert_eq!(
            parse_action(&strings(&["--list"])).unwrap(),
            Some(AllowPrAction::List { project: None })
        );
        assert_eq!(
            parse_action(&strings(&["--remove", "7"])).unwrap(),
            Some(AllowPrAction::Remove {
                number: 7,
                project: None,
            })
        );
        assert_eq!(parse_action(&strings(&["7", "--list", "proj"])), Err(2));
        assert_eq!(parse_action(&strings(&["--list", "--remove", "7"])), Err(2));
        assert_eq!(parse_action(&strings(&["0"])), Err(2));
        assert_eq!(parse_action(&strings(&["+7"])), Err(2));
        assert_eq!(parse_action(&strings(&["99999999999999999999"])), Err(2));
    }
}
