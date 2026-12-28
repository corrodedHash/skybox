//! `skybox provenance` — list and revoke implicit bridge provenance records.

use std::ffi::{OsStr, OsString};

use skybox_state::{PrRecord, PushRecord, State};
use skybox_types::limits::MAX_ISSUE_NUMBER;

use crate::grants::resolve_grant_target;
use crate::paths::Paths;

use super::{load_paths, print_usage};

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    List,
    Remove,
}

pub fn provenance_command(args: &[OsString]) -> Result<(), i32> {
    let Some(action) = parse_action(args)? else {
        return Ok(());
    };
    let paths = load_paths()?;
    provenance_with_paths(action, &paths)
}

fn parse_action(args: &[OsString]) -> Result<Option<ProvenanceAction>, i32> {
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
                    eprintln!("skybox: `skybox provenance` takes one of --list or --remove");
                    return Err(2);
                }
                mode = Some(Mode::List);
            }
            Some("--remove") => {
                if mode.is_some() {
                    eprintln!("skybox: `skybox provenance` takes one of --list or --remove");
                    return Err(2);
                }
                mode = Some(Mode::Remove);
            }
            Some(text) if text.starts_with('-') => {
                eprintln!("skybox: unrecognized argument for `skybox provenance`: {text}");
                return Err(2);
            }
            _ => positionals.push(arg.clone()),
        }
    }

    match mode {
        Some(Mode::List) => {
            if positionals.len() > 1 {
                eprintln!("skybox: `skybox provenance --list` takes at most one project");
                return Err(2);
            }
            Ok(Some(ProvenanceAction::List {
                project: positionals.into_iter().next(),
            }))
        }
        Some(Mode::Remove) => {
            let Some(kind) = positionals.first() else {
                eprintln!(
                    "skybox: `skybox provenance --remove` needs `pr <number>` or `branch <name>`"
                );
                return Err(2);
            };
            let Some(value) = positionals.get(1) else {
                eprintln!("skybox: `skybox provenance --remove` needs a PR number or branch name");
                return Err(2);
            };
            if positionals.len() > 3 {
                eprintln!("skybox: `skybox provenance` takes at most one project");
                return Err(2);
            }
            let project = positionals.get(2).cloned();
            match kind.to_str() {
                Some("pr") => Ok(Some(ProvenanceAction::RemovePr {
                    number: parse_number(value)?,
                    project,
                })),
                Some("branch") => Ok(Some(ProvenanceAction::RemoveBranch {
                    branch: parse_branch(value)?,
                    project,
                })),
                _ => {
                    eprintln!(
                        "skybox: `skybox provenance --remove` expects `pr` or `branch`, not {}",
                        kind.to_string_lossy()
                    );
                    Err(2)
                }
            }
        }
        None => {
            eprintln!("skybox: `skybox provenance` needs one of --list or --remove");
            Err(2)
        }
    }
}

fn parse_number(arg: &OsStr) -> Result<u64, i32> {
    let Some(text) = arg.to_str() else {
        eprintln!("skybox: `skybox provenance` expects a pull-request number");
        return Err(2);
    };
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        eprintln!("skybox: `skybox provenance` expects a pull-request number");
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

fn parse_branch(arg: &OsStr) -> Result<String, i32> {
    let Some(text) = arg.to_str() else {
        eprintln!("skybox: `skybox provenance` expects a UTF-8 branch name");
        return Err(2);
    };
    if text.is_empty() || text.len() > 4096 || text.bytes().any(|byte| byte <= b' ' || byte == 0x7f)
    {
        eprintln!("skybox: `skybox provenance` expects a valid branch name");
        return Err(2);
    }
    Ok(text.to_owned())
}

fn provenance_with_paths(action: ProvenanceAction, paths: &Paths) -> Result<(), i32> {
    let state_dir = paths.provenance_root();
    let state = match State::open_or_create(&state_dir) {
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
        ProvenanceAction::List { project } => {
            let (prs, pushes) = collect_listing(&state, paths, project.as_deref())?;
            for line in format_listing(&prs, &pushes) {
                println!("{line}");
            }
            Ok(())
        }
        ProvenanceAction::RemovePr { number, project } => {
            remove_pr(&state, paths, number, project.as_deref())
        }
        ProvenanceAction::RemoveBranch { branch, project } => {
            remove_branch(&state, paths, &branch, project.as_deref())
        }
    }
}

fn collect_listing(
    state: &State,
    paths: &Paths,
    project: Option<&OsStr>,
) -> Result<(Vec<PrRecord>, Vec<PushRecord>), i32> {
    let filter = match project {
        Some(project) => match resolve_grant_target(paths, Some(project)) {
            Ok(target) => Some((target.owner, target.repo)),
            Err(message) => {
                eprintln!("skybox: {message}");
                return Err(1);
            }
        },
        None => None,
    };
    let remote = filter
        .as_ref()
        .map(|(owner, repo)| (owner.as_str(), repo.as_str()));
    let prs = state.list_pr(remote).map_err(|error| {
        eprintln!("skybox: could not read the recorded pull requests: {error}");
        1
    })?;
    let pushes = state.list_push(remote).map_err(|error| {
        eprintln!("skybox: could not read the recorded pushed branches: {error}");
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

/// An explicit project is authoritative. Without one, use the current
/// session; if a record outlived the session, return `None` so the caller can
/// fall back to all matching records.
fn optional_target(
    paths: &Paths,
    project: Option<&OsStr>,
) -> Result<Option<(String, String)>, i32> {
    match project {
        Some(project) => match resolve_grant_target(paths, Some(project)) {
            Ok(target) => Ok(Some((target.owner, target.repo))),
            Err(message) => {
                eprintln!("skybox: {message}");
                Err(1)
            }
        },
        None => match resolve_grant_target(paths, None) {
            Ok(target) => Ok(Some((target.owner, target.repo))),
            Err(message) if message.starts_with("no skybox session for") => Ok(None),
            Err(message) => {
                eprintln!("skybox: {message}");
                Err(1)
            }
        },
    }
}

fn remove_pr(
    state: &State,
    paths: &Paths,
    number: u64,
    project: Option<&OsStr>,
) -> Result<(), i32> {
    if let Some((owner, repo)) = optional_target(paths, project)? {
        return match state.remove_pr(&owner, &repo, number) {
            Ok(true) => {
                println!("removed {owner}/{repo}#{number}");
                Ok(())
            }
            Ok(false) => {
                println!("no recorded pull request for {owner}/{repo}#{number}");
                Ok(())
            }
            Err(error) => {
                eprintln!("skybox: could not remove the pull-request record: {error}");
                Err(1)
            }
        };
    }

    let records = state.list_pr(None).map_err(|error| {
        eprintln!("skybox: could not read the recorded pull requests: {error}");
        1
    })?;
    let matches: Vec<_> = records
        .into_iter()
        .filter(|record| record.number == number)
        .collect();
    match matches.as_slice() {
        [] => {
            println!("no recorded pull request for #{number}");
            Ok(())
        }
        [record] => match state.remove_pr(&record.owner, &record.repo, number) {
            Ok(_) => {
                println!("removed {}/{}#{number}", record.owner, record.repo);
                Ok(())
            }
            Err(error) => {
                eprintln!("skybox: could not remove the pull-request record: {error}");
                Err(1)
            }
        },
        _ => {
            eprintln!("skybox: recorded pull request #{number} exists in several repositories:");
            for record in matches {
                eprintln!("  {}/{}", record.owner, record.repo);
            }
            eprintln!("skybox: name the project: skybox provenance --remove pr {number} <project>");
            Err(1)
        }
    }
}

fn remove_branch(
    state: &State,
    paths: &Paths,
    branch: &str,
    project: Option<&OsStr>,
) -> Result<(), i32> {
    if let Some((owner, repo)) = optional_target(paths, project)? {
        return match state.remove_push(&owner, &repo, branch) {
            Ok(true) => {
                println!("removed {owner}/{repo} branch {branch}");
                Ok(())
            }
            Ok(false) => {
                println!("no recorded pushed branch for {owner}/{repo}: {branch}");
                Ok(())
            }
            Err(error) => {
                eprintln!("skybox: could not remove the pushed-branch record: {error}");
                Err(1)
            }
        };
    }

    let records = state.list_push(None).map_err(|error| {
        eprintln!("skybox: could not read the recorded pushed branches: {error}");
        1
    })?;
    let matches: Vec<_> = records
        .into_iter()
        .filter(|record| record.branch == branch)
        .collect();
    match matches.as_slice() {
        [] => {
            println!("no recorded pushed branch for {branch}");
            Ok(())
        }
        [record] => match state.remove_push(&record.owner, &record.repo, branch) {
            Ok(_) => {
                println!("removed {}/{} branch {branch}", record.owner, record.repo);
                Ok(())
            }
            Err(error) => {
                eprintln!("skybox: could not remove the pushed-branch record: {error}");
                Err(1)
            }
        },
        _ => {
            eprintln!("skybox: recorded pushed branch {branch} exists in several repositories:");
            for record in matches {
                eprintln!("  {}/{}", record.owner, record.repo);
            }
            eprintln!(
                "skybox: name the project: skybox provenance --remove branch {branch} <project>"
            );
            Err(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::write_record;
    use crate::session::{ExportRecord, SessionRecord};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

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

        let (prs, pushes) = collect_listing(&state, &paths, None).unwrap();
        assert_eq!(prs.len(), 2);
        assert_eq!(pushes.len(), 2);

        let (prs, pushes) = collect_listing(&state, &paths, Some(OsStr::new("app"))).unwrap();
        assert_eq!(prs.len(), 1);
        assert_eq!(prs[0].repo, "repo");
        assert_eq!(pushes.len(), 1);
        assert_eq!(pushes[0].repo, "repo");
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

        assert_eq!(collect_listing(&state, &paths, None), Err(1));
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
