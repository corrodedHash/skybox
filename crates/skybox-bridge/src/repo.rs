//! Resolve a repository's validated remote and git identity for the PR verbs.

use std::path::PathBuf;

use skybox_policy::{
    check_git_identity, parse_github_remote, reject_local_url_rewrites, GithubSshRemote,
};

use crate::{
    effective_url_rewrites, git_capture, git_out, trusted_url_rewrites, CapabilityError, Refusal,
    ResolvedExport,
};

pub(crate) struct GitRemote {
    pub top: PathBuf,
    pub remote: GithubSshRemote,
}

/// Check the repository storage and `origin`, reject local URL rewrites, and
/// return the expanded SSH remote used by git commands. Both `open_pr` and
/// `edit_pr` use the same answer.
pub(crate) fn validated_git_remote(
    resolved: &ResolvedExport,
) -> Result<GitRemote, CapabilityError> {
    let top_raw = git_out(&resolved.source, &["rev-parse", "--show-toplevel"])?;
    let top_path = std::path::Path::new(&top_raw);
    let common_raw = git_out(
        top_path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let gitdir_raw = git_out(
        top_path,
        &["rev-parse", "--path-format=absolute", "--git-dir"],
    )?;
    let top = check_git_identity(
        top_path,
        std::path::Path::new(&common_raw),
        std::path::Path::new(&gitdir_raw),
        &resolved.allowed,
    )?;

    // The remote is snapshotted at session launch. `.git/config` is inside the
    // project, so the agent can edit it; the record is in a host-only
    // directory the agent cannot write.
    let current = git_capture(&top, &["config", "--get-all", "remote.origin.url"])?;
    if !current.success() {
        return Err(Refusal::refused("the repository has no origin remote").into());
    }
    let urls: Vec<&str> = current
        .stdout
        .lines()
        .filter(|line| !line.is_empty())
        .collect();
    if urls.len() != 1 {
        return Err(Refusal::refused("the repository has more than one origin URL").into());
    }
    if urls[0] != resolved.recorded {
        return Err(Refusal::refused(
            "remote.origin.url changed since the session was launched; re-run `skybox`",
        )
        .into());
    }
    reject_local_url_rewrites(&trusted_url_rewrites(&top)?, &effective_url_rewrites(&top)?)?;

    let expanded = git_capture(&top, &["remote", "get-url", "origin"])?;
    if !expanded.success() {
        return Err(
            Refusal::refused(format!("could not resolve origin: {}", expanded.detail())).into(),
        );
    }
    let remote = parse_github_remote(expanded.stdout.trim())?;
    Ok(GitRemote { top, remote })
}
