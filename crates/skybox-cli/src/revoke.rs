//! Shared revocation flow: explicit target, current session, or unique
//! cross-repository fallback with an ambiguity refusal.

use std::ffi::OsStr;
use std::fmt;
use std::io;

use skybox_state::{AllowRecord, PrRecord, PushRecord, State};

use crate::output;
use crate::paths::Paths;
use crate::target::{resolve_target, TargetError};

pub(crate) trait RevocableRecord {
    fn owner(&self) -> &str;
    fn repo(&self) -> &str;
}

impl RevocableRecord for AllowRecord {
    fn owner(&self) -> &str {
        &self.owner
    }

    fn repo(&self) -> &str {
        &self.repo
    }
}

impl RevocableRecord for PrRecord {
    fn owner(&self) -> &str {
        &self.owner
    }

    fn repo(&self) -> &str {
        &self.repo
    }
}

impl RevocableRecord for PushRecord {
    fn owner(&self) -> &str {
        &self.owner
    }

    fn repo(&self) -> &str {
        &self.repo
    }
}

/// A rendered `skybox ...` command suggestion.
///
/// The inner string is private and `Hint::command` takes only the subcommand
/// and arguments, adding the `skybox` program name itself. The constructor
/// rejects an empty command, embedded newlines, and arguments that already
/// repeat the `skybox` program name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Hint(String);

impl Hint {
    /// Build `skybox {args}`; `args` must be the subcommand and arguments only.
    pub(crate) fn command(args: &str) -> Self {
        assert!(!args.is_empty(), "hint args must name a command");
        assert!(
            !args.contains('\n'),
            "hint args must be a single command line"
        );
        assert!(
            !args.trim_start().starts_with("skybox"),
            "hint args must not repeat the `skybox` program name"
        );
        Self(format!("skybox {args}"))
    }
}

impl fmt::Display for Hint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Wording for one kind of record in the shared revocation flow.
pub(crate) struct RevokeSpec {
    /// Used as `no {label} for ...`.
    pub(crate) label: &'static str,
    /// Subject in the ambiguity error (`{subject} #{n} exists ...`).
    pub(crate) ambiguous_subject: &'static str,
    /// Prefix for a listing failure (`could not read ...`).
    pub(crate) read_error: &'static str,
    /// Prefix for a removal failure (`could not remove ...`).
    pub(crate) remove_error: &'static str,
    /// Bare `skybox ... <project>` command shown after
    /// `skybox: name the project:` on an ambiguous match.
    pub(crate) hint: Hint,
}

/// An explicit project is authoritative. Without one, use the current
/// session; if a record outlived the session, return `Ok(None)` so the caller
/// can fall back to all matching records.
fn optional_target(
    paths: &Paths,
    project: Option<&OsStr>,
) -> Result<Option<(String, String)>, i32> {
    match project {
        Some(project) => match resolve_target(paths, Some(project)) {
            Ok(target) => Ok(Some((target.owner, target.repo))),
            Err(error) => {
                output::error!("{error}");
                Err(1)
            }
        },
        None => match resolve_target(paths, None) {
            Ok(target) => Ok(Some((target.owner, target.repo))),
            Err(TargetError::NoSession(_)) => Ok(None),
            Err(error) => {
                output::error!("{error}");
                Err(1)
            }
        },
    }
}

/// The rendered stderr body for an ambiguous cross-repository match.
///
/// The first line carries no `skybox: ` prefix so the caller's output helper
/// adds it once; the final actionable line is prefixed through the same
/// helper so both lines share the canonical prefix without duplication.
pub(crate) fn ambiguity_message<T: RevocableRecord>(
    spec: &RevokeSpec,
    query: &str,
    matches: &[T],
) -> String {
    let mut lines = vec![format!(
        "{} {query} exists in several repositories:",
        spec.ambiguous_subject
    )];
    for record in matches {
        lines.push(format!("  {}/{}", record.owner(), record.repo()));
    }
    lines.push(output::format_error(format_args!(
        "name the project: {}",
        spec.hint
    )));
    lines.join("\n")
}

fn report_removal(
    result: io::Result<bool>,
    spec: &RevokeSpec,
    repo_identifier: &str,
) -> Result<(), i32> {
    match result {
        Ok(true) => {
            println!("removed {repo_identifier}");
            Ok(())
        }
        Ok(false) => {
            println!("no {} for {repo_identifier}", spec.label);
            Ok(())
        }
        Err(error) => {
            output::error!("{}: {error}", spec.remove_error);
            Err(1)
        }
    }
}

/// Revoke one record by key, using the project/session target when available.
#[allow(clippy::too_many_arguments)]
pub(crate) fn revoke<T, R>(
    state: &State,
    paths: &Paths,
    project: Option<&OsStr>,
    spec: &RevokeSpec,
    query: &str,
    repo_identifier: R,
    list: impl FnOnce(&State) -> io::Result<Vec<T>>,
    matches: impl Fn(&T) -> bool,
    remove: impl Fn(&State, &str, &str) -> io::Result<bool>,
) -> Result<(), i32>
where
    T: RevocableRecord,
    R: Fn(&str, &str) -> String,
{
    if let Some((owner, repo)) = optional_target(paths, project)? {
        let repo_id = repo_identifier(&owner, &repo);
        let result = remove(state, &owner, &repo);
        return report_removal(result, spec, &repo_id);
    }

    let records = list(state).map_err(|error| {
        output::error!("{}: {error}", spec.read_error);
        1
    })?;
    let matches: Vec<T> = records
        .into_iter()
        .filter(|record| matches(record))
        .collect();
    match matches.as_slice() {
        [] => {
            println!("no {} for {query}", spec.label);
            Ok(())
        }
        [record] => {
            let owner = record.owner().to_owned();
            let repo = record.repo().to_owned();
            let repo_id = repo_identifier(&owner, &repo);
            let result = remove(state, &owner, &repo);
            report_removal(result, spec, &repo_id)
        }
        _ => {
            output::error!("{}", ambiguity_message(spec, query, &matches));
            Err(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hint_command_owns_the_skybox_prefix() {
        let hint = Hint::command("allow-pr --remove 7 <project>");
        assert_eq!(hint.to_string(), "skybox allow-pr --remove 7 <project>");
        assert!(!hint.to_string().contains("skybox:"));
    }

    #[test]
    #[should_panic(expected = "name a command")]
    fn hint_command_rejects_empty_args() {
        let _ = Hint::command("");
    }

    #[test]
    #[should_panic(expected = "must not repeat")]
    fn hint_command_rejects_a_repeated_skybox_prefix() {
        let _ = Hint::command("skybox allow-pr --remove 7");
    }

    #[test]
    #[should_panic(expected = "single command line")]
    fn hint_command_rejects_multiline_commands() {
        let _ = Hint::command("allow-pr --remove 7\n<project>");
    }
}
