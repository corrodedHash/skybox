//! The immutable result of a successful policy check.
//!
//! The bridge validates a request and builds this; `skybox-egress` turns it
//! into argv. It is plain data so it can be logged, printed by
//! `skybox pr --dry-run`, and asserted on in tests (architecture rule 5).

use std::path::PathBuf;

use crate::remote::GithubSshRemote;

/// Everything `open_pr` needs after the policy checks passed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenPrPlan {
    /// Host-side root of the export (the recorded-origin key is its mount
    /// basename).
    pub source_root: PathBuf,
    /// Host-side path the agent asked for (the export root or a subdirectory).
    pub source: PathBuf,
    /// Repository toplevel, the cwd for every `git` invocation.
    pub top: PathBuf,
    /// The validated SSH remote, not the value from `.git/config`.
    pub remote: GithubSshRemote,
    /// Branch to push; already checked against the prefix and default rules.
    pub branch: String,
    /// Branch the PR targets (`gh pr create --base`): the default branch, or
    /// an existing branch on the recorded remote for a stacked PR. Never
    /// pushed.
    pub base: String,
    /// Commit the branch pointed at when the plan was built.
    pub commit: String,
    /// Single-line pull-request title.
    pub title: String,
    /// Pull-request body, sent on stdin to `gh pr create`.
    pub body: String,
}

impl OpenPrPlan {
    /// `owner/repo`, the `--repo` argument for `gh`.
    pub fn slug(&self) -> String {
        self.remote.slug()
    }

    /// The refspec pushed by `git push`.
    pub fn refspec(&self) -> String {
        format!("{}:refs/heads/{}", self.branch, self.branch)
    }
}

/// Everything `edit_pr` needs after the policy checks passed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdatePrPlan {
    /// The validated remote, from the export's recorded origin.
    pub remote: GithubSshRemote,
    /// The pull-request number.
    pub number: u64,
    /// New title, if the request changes it.
    pub title: Option<String>,
    /// New body, sent on stdin to `gh pr edit`.
    pub body: Option<String>,
    /// New base branch, already checked against the remote and the PR's head.
    pub base: Option<String>,
}
