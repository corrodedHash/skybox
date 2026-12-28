//! Shared revocation flow: explicit target, current session, or unique
//! cross-repository fallback with an ambiguity refusal.

use std::ffi::OsStr;
use std::io;

use skybox_state::{AllowRecord, PrRecord, PushRecord, State};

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
    pub(crate) hint: String,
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
                eprintln!("skybox: {error}");
                Err(1)
            }
        },
        None => match resolve_target(paths, None) {
            Ok(target) => Ok(Some((target.owner, target.repo))),
            Err(TargetError::NoSession(_)) => Ok(None),
            Err(error) => {
                eprintln!("skybox: {error}");
                Err(1)
            }
        },
    }
}

/// The complete stderr text for an ambiguous cross-repository match.
pub(crate) fn ambiguity_message<T: RevocableRecord>(
    spec: &RevokeSpec,
    query: &str,
    matches: &[T],
) -> String {
    let mut lines = vec![format!(
        "skybox: {} {query} exists in several repositories:",
        spec.ambiguous_subject
    )];
    for record in matches {
        lines.push(format!("  {}/{}", record.owner(), record.repo()));
    }
    lines.push(format!("skybox: name the project: {}", spec.hint));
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
            eprintln!("skybox: {}: {error}", spec.remove_error);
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
        eprintln!("skybox: {}: {error}", spec.read_error);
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
            eprintln!("{}", ambiguity_message(spec, query, &matches));
            Err(1)
        }
    }
}
