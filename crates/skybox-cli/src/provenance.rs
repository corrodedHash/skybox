//! `skybox provenance` — list and revoke implicit bridge provenance records.

use std::ffi::{OsStr, OsString};

use skybox_state::{valid_branch, PrRecord, PushRecord, State};

use crate::args::{self, Mode};
use crate::cli_state;
use crate::output;
use crate::paths::Paths;
use crate::revoke::{revoke, Hint, RevokeSpec};
use crate::target::resolve_target;

#[cfg(not(test))]
use super::load_paths;

#[derive(Clone, Debug, PartialEq, Eq)]
enum ProvenanceAction {
    List {
        project: Option<OsString>,
    },
    RemovePr {
        number: u64,
        project: Option<OsString>,
    },
    RemoveBranch {
        branch: String,
        project: Option<OsString>,
    },
}

#[cfg(not(test))]
pub fn provenance_command(args: &[OsString]) -> Result<(), i32> {
    let Some(action) = parse_action(args)? else {
        return Ok(());
    };
    let paths = load_paths()?;
    provenance_with_paths(action, &paths)
}

fn parse_action(args: &[OsString]) -> Result<Option<ProvenanceAction>, i32> {
    let Some(parsed) = args::parse_mode("provenance", args)? else {
        return Ok(None);
    };
    let positionals = parsed.positionals;
    match parsed.mode {
        Some(Mode::List) => {
            if positionals.len() > 1 {
                output::error!("`skybox provenance --list` takes at most one project");
                return Err(2);
            }
            Ok(Some(ProvenanceAction::List {
                project: positionals.into_iter().next(),
            }))
        }
        Some(Mode::Remove) => {
            let Some(kind) = positionals.first() else {
                output::error!(
                    "`skybox provenance --remove` needs `pr <number>` or `branch <name>`"
                );
                return Err(2);
            };
            let Some(value) = positionals.get(1) else {
                output::error!("`skybox provenance --remove` needs a PR number or branch name");
                return Err(2);
            };
            if positionals.len() > 3 {
                output::error!("`skybox provenance` takes at most one project");
                return Err(2);
            }
            let project = positionals.get(2).cloned();
            match kind.to_str() {
                Some("pr") => Ok(Some(ProvenanceAction::RemovePr {
                    number: args::parse_number("provenance", value)?,
                    project,
                })),
                Some("branch") => Ok(Some(ProvenanceAction::RemoveBranch {
                    branch: parse_branch(value)?,
                    project,
                })),
                _ => {
                    output::error!(
                        "`skybox provenance --remove` expects `pr` or `branch`, not {}",
                        kind.to_string_lossy()
                    );
                    Err(2)
                }
            }
        }
        None => {
            output::error!("`skybox provenance` needs one of --list or --remove");
            Err(2)
        }
    }
}

fn parse_branch(arg: &OsStr) -> Result<String, i32> {
    let Some(text) = arg.to_str() else {
        output::error!("`skybox provenance` expects a UTF-8 branch name");
        return Err(2);
    };
    if !valid_branch(text) {
        output::error!("`skybox provenance` expects a valid branch name");
        return Err(2);
    }
    Ok(text.to_owned())
}

fn provenance_with_paths(action: ProvenanceAction, paths: &Paths) -> Result<(), i32> {
    match action {
        ProvenanceAction::List { project } => {
            let (prs, pushes) = collect_listing(paths, project.as_deref())?;
            for line in format_listing(&prs, &pushes) {
                println!("{line}");
            }
            Ok(())
        }
        ProvenanceAction::RemovePr { number, project } => {
            let state = cli_state::open_or_create(paths)?;
            remove_pr(&state, paths, number, project.as_deref())
        }
        ProvenanceAction::RemoveBranch { branch, project } => {
            let state = cli_state::open_or_create(paths)?;
            remove_branch(&state, paths, &branch, project.as_deref())
        }
    }
}

fn collect_listing(
    paths: &Paths,
    project: Option<&OsStr>,
) -> Result<(Vec<PrRecord>, Vec<PushRecord>), i32> {
    let filter = match project {
        Some(project) => match resolve_target(paths, Some(project)) {
            Ok(target) => Some((target.owner, target.repo)),
            Err(error) => {
                output::error!("{error}");
                return Err(1);
            }
        },
        None => None,
    };
    let Some(state) = cli_state::open_optional(paths)? else {
        return Ok((Vec::new(), Vec::new()));
    };
    let remote = filter
        .as_ref()
        .map(|(owner, repo)| (owner.as_str(), repo.as_str()));
    let prs = state.list_pr(remote).map_err(|error| {
        output::error!("could not read the recorded pull requests: {error}");
        1
    })?;
    let pushes = state.list_push(remote).map_err(|error| {
        output::error!("could not read the recorded pushed branches: {error}");
        1
    })?;
    Ok((prs, pushes))
}

fn format_listing(prs: &[PrRecord], pushes: &[PushRecord]) -> Vec<String> {
    let mut lines = vec!["PULL REQUESTS".to_owned()];
    if prs.is_empty() {
        lines.push("(none)".to_owned());
    } else {
        let rows: Vec<[String; 4]> = prs
            .iter()
            .map(|record| {
                [
                    record.owner.clone(),
                    record.repo.clone(),
                    format!("#{}", record.number),
                    record.head.clone(),
                ]
            })
            .collect();
        lines.extend(format_table(["OWNER", "REPO", "PR", "HEAD"], &rows));
    }
    lines.push(String::new());
    lines.push("PUSHED BRANCHES".to_owned());
    if pushes.is_empty() {
        lines.push("(none)".to_owned());
    } else {
        let rows: Vec<[String; 4]> = pushes
            .iter()
            .map(|record| {
                [
                    record.owner.clone(),
                    record.repo.clone(),
                    record.branch.clone(),
                    record.sha.clone(),
                ]
            })
            .collect();
        lines.extend(format_table(["OWNER", "REPO", "BRANCH", "SHA"], &rows));
    }
    lines
}

fn format_table(headers: [&str; 4], rows: &[[String; 4]]) -> Vec<String> {
    let mut widths = [0usize; 4];
    for (index, header) in headers.iter().enumerate() {
        widths[index] = header.chars().count();
    }
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(cell.chars().count());
        }
    }
    let mut lines = Vec::with_capacity(rows.len() + 1);
    lines.push(format!(
        "{:<w0$}  {:<w1$}  {:<w2$}  {:<w3$}",
        headers[0],
        headers[1],
        headers[2],
        headers[3],
        w0 = widths[0],
        w1 = widths[1],
        w2 = widths[2],
        w3 = widths[3]
    ));
    for row in rows {
        lines.push(format!(
            "{:<w0$}  {:<w1$}  {:<w2$}  {:<w3$}",
            row[0],
            row[1],
            row[2],
            row[3],
            w0 = widths[0],
            w1 = widths[1],
            w2 = widths[2],
            w3 = widths[3]
        ));
    }
    lines
}

fn remove_pr_spec(number: u64) -> RevokeSpec {
    RevokeSpec {
        label: "recorded pull request",
        ambiguous_subject: "recorded pull request",
        read_error: "could not read the recorded pull requests",
        remove_error: "could not remove the pull-request record",
        hint: Hint::command(&format!("provenance --remove pr {number} <project>")),
    }
}

fn remove_branch_spec(branch: &str) -> RevokeSpec {
    RevokeSpec {
        label: "recorded pushed branch",
        ambiguous_subject: "recorded pushed branch",
        read_error: "could not read the recorded pushed branches",
        remove_error: "could not remove the pushed-branch record",
        hint: Hint::command(&format!("provenance --remove branch {branch} <project>")),
    }
}

fn remove_pr(
    state: &State,
    paths: &Paths,
    number: u64,
    project: Option<&OsStr>,
) -> Result<(), i32> {
    let spec = remove_pr_spec(number);
    revoke(
        state,
        paths,
        project,
        &spec,
        &format!("#{number}"),
        |owner, repo| format!("{owner}/{repo}#{number}"),
        |state| state.list_pr(None),
        |record| record.number == number,
        |state, owner, repo| state.remove_pr(owner, repo, number),
    )
}

fn remove_branch(
    state: &State,
    paths: &Paths,
    branch: &str,
    project: Option<&OsStr>,
) -> Result<(), i32> {
    let spec = remove_branch_spec(branch);
    revoke(
        state,
        paths,
        project,
        &spec,
        branch,
        |owner, repo| format!("{owner}/{repo} branch {branch}"),
        |state| state.list_push(None),
        |record| record.branch == branch,
        |state, owner, repo| state.remove_push(owner, repo, branch),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{paths, project, write_session};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn write_pr(state: &State, owner: &str, repo: &str, number: u64, head: &str) {
        state
            .write_pr(&PrRecord {
                owner: owner.to_owned(),
                repo: repo.to_owned(),
                number,
                head: head.to_owned(),
            })
            .unwrap();
    }

    fn write_push(state: &State, owner: &str, repo: &str, branch: &str, sha: &str) {
        state
            .write_push(&PushRecord {
                owner: owner.to_owned(),
                repo: repo.to_owned(),
                branch: branch.to_owned(),
                sha: sha.to_owned(),
            })
            .unwrap();
    }

    #[test]
    fn ambiguous_remove_hints_have_exactly_one_skybox_prefix() {
        let prs = vec![
            PrRecord {
                owner: "owner".to_owned(),
                repo: "repo-a".to_owned(),
                number: 7,
                head: "feat/x".to_owned(),
            },
            PrRecord {
                owner: "owner".to_owned(),
                repo: "repo-b".to_owned(),
                number: 7,
                head: "feat/x".to_owned(),
            },
        ];
        let message = crate::revoke::ambiguity_message(&remove_pr_spec(7), "#7", &prs);
        assert_eq!(message.matches("skybox: name the project:").count(), 1);
        assert!(!message.contains("skybox: skybox"), "{message}");
        assert!(message.starts_with("recorded pull request #7 exists in several repositories:\n"));
        assert!(message
            .ends_with("skybox: name the project: skybox provenance --remove pr 7 <project>"));
        let rendered = crate::output::format_error(format_args!("{message}"));
        assert!(rendered
            .starts_with("skybox: recorded pull request #7 exists in several repositories:\n"));
        assert!(!rendered.contains("skybox: skybox"), "{rendered}");

        let pushes = vec![
            PushRecord {
                owner: "owner".to_owned(),
                repo: "repo-a".to_owned(),
                branch: "feat/x".to_owned(),
                sha: "a".repeat(40),
            },
            PushRecord {
                owner: "owner".to_owned(),
                repo: "repo-b".to_owned(),
                branch: "feat/x".to_owned(),
                sha: "a".repeat(40),
            },
        ];
        let message =
            crate::revoke::ambiguity_message(&remove_branch_spec("feat/x"), "feat/x", &pushes);
        assert_eq!(message.matches("skybox: name the project:").count(), 1);
        assert!(!message.contains("skybox: skybox"), "{message}");
        assert!(
            message.starts_with("recorded pushed branch feat/x exists in several repositories:\n")
        );
        assert!(message.ends_with(
            "skybox: name the project: skybox provenance --remove branch feat/x <project>"
        ));
        let rendered = crate::output::format_error(format_args!("{message}"));
        assert!(rendered.starts_with(
            "skybox: recorded pushed branch feat/x exists in several repositories:\n"
        ));
        assert!(!rendered.contains("skybox: skybox"), "{rendered}");
    }

    #[test]
    fn argument_parser_is_typed_and_rejects_conflicts() {
        let strings =
            |values: &[&str]| -> Vec<OsString> { values.iter().map(OsString::from).collect() };
        assert_eq!(
            parse_action(&strings(&["--list"])).unwrap(),
            Some(ProvenanceAction::List { project: None })
        );
        assert_eq!(
            parse_action(&strings(&["--list", "proj"])).unwrap(),
            Some(ProvenanceAction::List {
                project: Some(OsString::from("proj")),
            })
        );
        assert_eq!(
            parse_action(&strings(&["--remove", "pr", "7"])).unwrap(),
            Some(ProvenanceAction::RemovePr {
                number: 7,
                project: None,
            })
        );
        assert_eq!(
            parse_action(&strings(&["--remove", "pr", "7", "proj"])).unwrap(),
            Some(ProvenanceAction::RemovePr {
                number: 7,
                project: Some(OsString::from("proj")),
            })
        );
        assert_eq!(
            parse_action(&strings(&["--remove", "branch", "feat/x"])).unwrap(),
            Some(ProvenanceAction::RemoveBranch {
                branch: "feat/x".to_owned(),
                project: None,
            })
        );
        assert_eq!(
            parse_action(&strings(&["--remove", "branch", "feat/x", "proj"])).unwrap(),
            Some(ProvenanceAction::RemoveBranch {
                branch: "feat/x".to_owned(),
                project: Some(OsString::from("proj")),
            })
        );

        assert_eq!(parse_action(&strings(&[])), Err(2));
        assert_eq!(parse_action(&strings(&["--list", "a", "b"])), Err(2));
        assert_eq!(
            parse_action(&strings(&["--list", "--remove", "pr", "7"])),
            Err(2)
        );
        assert_eq!(parse_action(&strings(&["--remove"])), Err(2));
        assert_eq!(parse_action(&strings(&["--remove", "pr"])), Err(2));
        assert_eq!(parse_action(&strings(&["--remove", "pr", "0"])), Err(2));
        assert_eq!(parse_action(&strings(&["--remove", "pr", "+7"])), Err(2));
        assert_eq!(
            parse_action(&strings(&["--remove", "pr", "99999999999999999999"])),
            Err(2)
        );
        assert_eq!(parse_action(&strings(&["--remove", "branch", ""])), Err(2));
        assert_eq!(
            parse_action(&strings(&["--remove", "branch", "bad branch"])),
            Err(2)
        );
        assert_eq!(
            parse_action(&strings(&["--remove", "branch", "bad\0branch"])),
            Err(2)
        );
        assert_eq!(
            parse_action(&strings(&["--remove", "branch", "bad\u{1b}[31m"])),
            Err(2)
        );
        assert_eq!(parse_action(&strings(&["--remove", "tag", "7"])), Err(2));
        assert_eq!(
            parse_action(&strings(&["--remove", "pr", "7", "proj", "extra"])),
            Err(2)
        );
        assert_eq!(parse_action(&strings(&["--list", "--bogus"])), Err(2));
    }

    #[test]
    fn collect_listing_returns_both_kinds_and_filters_by_project() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let project = project(&temp, "work/app");
        let id = "app-0123456789ab";
        write_session(&paths, &project, id, "app", "git@github.com:owner/repo.git");

        let state = State::open_or_create(&paths.provenance_root()).unwrap();
        let sha = "a".repeat(40);
        write_pr(&state, "owner", "repo", 2, "feat/a");
        write_pr(&state, "owner", "other", 5, "feat/b");
        write_push(&state, "owner", "repo", "feat/a", &sha);
        write_push(&state, "owner", "other", "feat/b", &sha);
        state
            .write_allow(&skybox_state::AllowRecord {
                owner: "owner".to_owned(),
                repo: "repo".to_owned(),
                number: 2,
            })
            .unwrap();

        let (prs, pushes) = collect_listing(&paths, None).unwrap();
        assert_eq!(prs.len(), 2);
        assert_eq!(pushes.len(), 2);

        let (prs, pushes) = collect_listing(&paths, Some(OsStr::new("app"))).unwrap();
        assert_eq!(prs.len(), 1);
        assert_eq!(prs[0].repo, "repo");
        assert_eq!(pushes.len(), 1);
        assert_eq!(pushes[0].repo, "repo");
    }

    #[test]
    fn list_does_not_create_the_state_directory() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let (prs, pushes) = collect_listing(&paths, None).unwrap();
        assert!(prs.is_empty());
        assert!(pushes.is_empty());
        assert!(!paths.provenance_root().exists());
    }

    #[test]
    fn format_listing_renders_aligned_sections_and_empty_markers() {
        let empty = format_listing(&[], &[]);
        assert_eq!(
            empty,
            vec!["PULL REQUESTS", "(none)", "", "PUSHED BRANCHES", "(none)"]
        );

        let prs = vec![PrRecord {
            owner: "owner".to_owned(),
            repo: "repo".to_owned(),
            number: 12,
            head: "feat/x".to_owned(),
        }];
        let pushes = vec![PushRecord {
            owner: "owner".to_owned(),
            repo: "repo".to_owned(),
            branch: "feat/x".to_owned(),
            sha: "abc123".to_owned(),
        }];
        let lines = format_listing(&prs, &pushes);
        assert_eq!(lines[0], "PULL REQUESTS");
        assert!(lines[1].starts_with("OWNER  REPO  PR"));
        assert!(lines[1].trim_end().ends_with("HEAD"));
        assert!(lines[2].starts_with("owner  repo  #12"));
        assert!(lines[2].ends_with("feat/x"));
        assert_eq!(lines[3], "");
        assert_eq!(lines[4], "PUSHED BRANCHES");
        assert!(lines[5].starts_with("OWNER  REPO  BRANCH"));
        assert!(lines[5].trim_end().ends_with("SHA"));
        assert!(lines[6].starts_with("owner  repo  feat/x"));
        assert!(lines[6].ends_with("abc123"));
    }

    #[test]
    fn remove_uses_the_project_target_and_reports_absence() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let project = project(&temp, "work/app");
        let id = "app-0123456789ab";
        write_session(&paths, &project, id, "app", "git@github.com:owner/repo.git");
        let state = State::open_or_create(&paths.provenance_root()).unwrap();
        write_pr(&state, "owner", "repo", 7, "feat/x");
        write_push(&state, "owner", "repo", "feat/x", &"b".repeat(40));

        let project_arg = Some(project.into_os_string());
        provenance_with_paths(
            ProvenanceAction::RemovePr {
                number: 7,
                project: project_arg.clone(),
            },
            &paths,
        )
        .unwrap();
        assert!(state.read_pr("owner", "repo", 7).is_none());
        provenance_with_paths(
            ProvenanceAction::RemovePr {
                number: 7,
                project: project_arg.clone(),
            },
            &paths,
        )
        .unwrap();

        provenance_with_paths(
            ProvenanceAction::RemoveBranch {
                branch: "feat/x".to_owned(),
                project: project_arg.clone(),
            },
            &paths,
        )
        .unwrap();
        assert!(state.read_push("owner", "repo", "feat/x").is_none());
        provenance_with_paths(
            ProvenanceAction::RemoveBranch {
                branch: "feat/x".to_owned(),
                project: project_arg,
            },
            &paths,
        )
        .unwrap();
    }

    #[test]
    fn remove_without_session_uses_a_unique_match_and_refuses_ambiguity() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let state = State::open_or_create(&paths.provenance_root()).unwrap();
        let sha = "c".repeat(40);
        write_pr(&state, "owner", "repo-a", 9, "feat/a");
        write_push(&state, "owner", "repo-a", "feat/unique", &sha);

        provenance_with_paths(
            ProvenanceAction::RemovePr {
                number: 9,
                project: None,
            },
            &paths,
        )
        .unwrap();
        assert!(state.read_pr("owner", "repo-a", 9).is_none());
        provenance_with_paths(
            ProvenanceAction::RemoveBranch {
                branch: "feat/unique".to_owned(),
                project: None,
            },
            &paths,
        )
        .unwrap();
        assert!(state.read_push("owner", "repo-a", "feat/unique").is_none());

        assert_eq!(
            provenance_with_paths(
                ProvenanceAction::RemovePr {
                    number: 9,
                    project: None,
                },
                &paths,
            ),
            Ok(())
        );

        for repo in ["repo-a", "repo-b"] {
            write_pr(&state, "owner", repo, 7, "feat/x");
            write_push(&state, "owner", repo, "feat/shared", &sha);
        }
        assert_eq!(
            provenance_with_paths(
                ProvenanceAction::RemovePr {
                    number: 7,
                    project: None,
                },
                &paths,
            ),
            Err(1)
        );
        assert!(state.read_pr("owner", "repo-a", 7).is_some());
        assert!(state.read_pr("owner", "repo-b", 7).is_some());
        assert_eq!(
            provenance_with_paths(
                ProvenanceAction::RemoveBranch {
                    branch: "feat/shared".to_owned(),
                    project: None,
                },
                &paths,
            ),
            Err(1)
        );
        assert!(state.read_push("owner", "repo-a", "feat/shared").is_some());
        assert!(state.read_push("owner", "repo-b", "feat/shared").is_some());
    }

    #[test]
    fn corrupt_state_is_reported_as_an_error() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let state = State::open_or_create(&paths.provenance_root()).unwrap();
        write_pr(&state, "owner", "repo", 3, "feat/x");
        let file = state.path().join("pr/owner/repo/3.json");
        fs::write(&file, b"{not json").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();

        assert_eq!(collect_listing(&paths, None), Err(1));
        assert_eq!(
            provenance_with_paths(ProvenanceAction::List { project: None }, &paths),
            Err(1)
        );
        assert_eq!(
            provenance_with_paths(
                ProvenanceAction::RemovePr {
                    number: 3,
                    project: None,
                },
                &paths,
            ),
            Err(1)
        );
        assert!(file.exists());
    }
}
