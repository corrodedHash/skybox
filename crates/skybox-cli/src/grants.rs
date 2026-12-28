//! `skybox allow-pr` — explicit, human-owned grants for PR updates.

use std::ffi::OsString;

use crate::args::{self, Mode};
use crate::cli_state;
use crate::output;
use crate::paths::Paths;
use crate::revoke::{revoke, Hint, RevokeSpec};
use crate::target::resolve_target;

#[cfg(not(test))]
use super::load_paths;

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

#[cfg(not(test))]
pub fn allow_pr_command(args: &[OsString]) -> Result<(), i32> {
    let Some(action) = parse_action(args)? else {
        return Ok(());
    };
    let paths = load_paths()?;
    allow_pr_with_paths(action, &paths)
}

fn parse_action(args: &[OsString]) -> Result<Option<AllowPrAction>, i32> {
    let Some(parsed) = args::parse_mode("allow-pr", args)? else {
        return Ok(None);
    };
    let positionals = parsed.positionals;
    match parsed.mode {
        Some(Mode::List) => {
            if positionals.len() > 1 {
                output::error!("`skybox allow-pr --list` takes at most one project");
                return Err(2);
            }
            Ok(Some(AllowPrAction::List {
                project: positionals.into_iter().next(),
            }))
        }
        Some(Mode::Remove) => {
            let Some(number) = positionals.first() else {
                output::error!("`skybox allow-pr --remove` needs a pull-request number");
                return Err(2);
            };
            if positionals.len() > 2 {
                output::error!("`skybox allow-pr` takes at most one project");
                return Err(2);
            }
            Ok(Some(AllowPrAction::Remove {
                number: args::parse_number("allow-pr", number)?,
                project: positionals.get(1).cloned(),
            }))
        }
        None => {
            let Some(number) = positionals.first() else {
                output::error!("`skybox allow-pr` needs a pull-request number");
                return Err(2);
            };
            if positionals.len() > 2 {
                output::error!("`skybox allow-pr` takes at most one project");
                return Err(2);
            }
            Ok(Some(AllowPrAction::Grant {
                number: args::parse_number("allow-pr", number)?,
                project: positionals.get(1).cloned(),
            }))
        }
    }
}

fn allow_pr_with_paths(action: AllowPrAction, paths: &Paths) -> Result<(), i32> {
    match action {
        AllowPrAction::List { project } => {
            let filter = match project.as_deref() {
                Some(project) => match resolve_target(paths, Some(project)) {
                    Ok(target) => Some((target.owner, target.repo)),
                    Err(error) => {
                        output::error!("{error}");
                        return Err(1);
                    }
                },
                None => None,
            };
            let state = cli_state::open_optional(paths)?;
            let remote = filter
                .as_ref()
                .map(|(owner, repo)| (owner.as_str(), repo.as_str()));
            let records = match state {
                Some(state) => match state.list_allow(remote) {
                    Ok(records) => records,
                    Err(error) => {
                        output::error!("could not read the grants: {error}");
                        return Err(1);
                    }
                },
                None => Vec::new(),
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
            let target = match resolve_target(paths, project.as_deref()) {
                Ok(target) => target,
                Err(error) => {
                    output::error!("{error}");
                    return Err(1);
                }
            };
            let state = cli_state::open_or_create(paths)?;
            let record = skybox_state::AllowRecord {
                owner: target.owner.clone(),
                repo: target.repo.clone(),
                number,
            };
            if let Err(error) = state.write_allow(&record) {
                output::error!("could not store the grant: {error}");
                return Err(1);
            }
            println!(
                "allowed {}/{}#{} for `open_pr` + `edit_pr` (non-force; export `{}`)",
                target.owner, target.repo, number, target.export_name
            );
            Ok(())
        }
        AllowPrAction::Remove { number, project } => {
            let state = cli_state::open_or_create(paths)?;
            let spec = remove_spec(number);
            revoke(
                &state,
                paths,
                project.as_deref(),
                &spec,
                &format!("#{number}"),
                |owner, repo| format!("{owner}/{repo}#{number}"),
                |state| state.list_allow(None),
                |record| record.number == number,
                |state, owner, repo| state.remove_allow(owner, repo, number),
            )
        }
    }
}

fn remove_spec(number: u64) -> RevokeSpec {
    RevokeSpec {
        label: "explicit grant",
        ambiguous_subject: "grant",
        read_error: "could not read the grants",
        remove_error: "could not remove the grant",
        hint: Hint::command(&format!("allow-pr --remove {number} <project>")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{paths, project, write_session};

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
    fn list_does_not_create_the_state_directory() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        allow_pr_with_paths(AllowPrAction::List { project: None }, &paths).unwrap();
        assert!(!paths.provenance_root().exists());
    }

    #[test]
    fn ambiguous_remove_hint_has_exactly_one_skybox_prefix() {
        let records = vec![
            skybox_state::AllowRecord {
                owner: "owner".to_owned(),
                repo: "repo-a".to_owned(),
                number: 7,
            },
            skybox_state::AllowRecord {
                owner: "owner".to_owned(),
                repo: "repo-b".to_owned(),
                number: 7,
            },
        ];
        let message = crate::revoke::ambiguity_message(&remove_spec(7), "#7", &records);
        assert_eq!(message.matches("skybox: name the project:").count(), 1);
        assert!(!message.contains("skybox: skybox"), "{message}");
        assert!(message.starts_with("grant #7 exists in several repositories:\n"));
        assert!(message.contains("\n  owner/repo-a\n  owner/repo-b\n"));
        assert!(message.ends_with("skybox: name the project: skybox allow-pr --remove 7 <project>"));
        let rendered = crate::output::format_error(format_args!("{message}"));
        assert!(rendered.starts_with("skybox: grant #7 exists in several repositories:\n"));
        assert!(!rendered.contains("skybox: skybox"), "{rendered}");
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
