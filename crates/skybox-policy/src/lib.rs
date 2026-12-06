//! Pure policy decisions for the capability bridge.
//!
//! No process spawning, no sockets, no clock and no environment here: the
//! bridge reads the mount table, asks git for state, and passes both in. That
//! keeps every refusal unit-testable without a sandbox.
//!
//! It replaces the earlier Python bridge; the messages are kept where a test or
//! a model may match on them.
//!
//! See `docs/architecture.md` and D12/D14.

#![forbid(unsafe_code)]

use std::error::Error;

pub mod branch;
pub mod export;
pub mod git;
pub mod issue;
pub mod mountinfo;
pub mod plan;
pub mod pr;
pub mod remote;
pub mod text;

pub use branch::{
    branch_name_is_safe, choose_default_branch, validate_base, validate_base_with_ref_check,
    validate_branch, validate_branch_with_ref_check, validate_granted_branch,
};
pub use export::{
    check_git_identity, find_export_mount, host_export_root, live_export_sources, live_exports,
    normalize_path, path_is_under, repos_under, resolve_export, source_for_mount, Export,
};
pub use git::{
    parse_config_pairs, reject_git_storage, reject_local_url_rewrites, unexpected_url_rewrites,
    MAX_GIT_ENTRIES,
};
pub use issue::{
    parse_issue_limit, parse_issue_number, parse_issue_state, CreateIssuePlan, GetIssuePlan,
    IssueListPlan, IssueState,
};
pub use mountinfo::{parse_mountinfo, read_mountinfo, Mount};
pub use plan::{OpenPrPlan, UpdatePrPlan};
pub use pr::{parse_pr_number, require_edit_field};
pub use remote::{parse_github_remote, GithubSshRemote};
pub use text::{
    check_text, check_title, find_issue_url, find_pull_request_url, is_issue_url,
    is_pull_request_url, pull_request_number, text_value,
};

pub use skybox_types::limits::{
    DEFAULT_ISSUE_LIMIT, MAX_BODY, MAX_BRANCH, MAX_ISSUE_LIMIT, MAX_ISSUE_NUMBER, MAX_REPO,
    MAX_TITLE, MAX_URL,
};

/// The coding root shared with the sandbox (D13).
pub const DEFAULT_PROJECTS_ROOT: &str = "/var/lib/opencode-agent/coding";

/// Why a request was refused.
///
/// `NotExported` is the routing case: the shim understands
/// `{"skybox":"not-exported"}` and tries the next bridge, because another
/// session may own the requested repository. Everything else is a plain
/// refusal shown to the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefusalKind {
    NotExported,
    Refused,
}

/// A refusal or failure that should be shown to the agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub kind: RefusalKind,
    pub message: String,
}

impl Refusal {
    pub fn not_exported(message: impl Into<String>) -> Self {
        Self {
            kind: RefusalKind::NotExported,
            message: message.into(),
        }
    }

    pub fn refused(message: impl Into<String>) -> Self {
        Self {
            kind: RefusalKind::Refused,
            message: message.into(),
        }
    }

    /// True when the shim should try another bridge.
    pub fn is_not_exported(&self) -> bool {
        self.kind == RefusalKind::NotExported
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for Refusal {}
