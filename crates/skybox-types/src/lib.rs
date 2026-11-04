//! Shared vocabulary for the skybox tools.
//!
//! This crate has no I/O. The capability manifest lives here so that the MCP
//! shim, the policy crate and the bridge all describe the same verb; the
//! egress crate has one implementation per [`Egress`] variant.

#![forbid(unsafe_code)]

use serde_json::{json, Value};

/// Wire limits. Every agent-supplied string is bounded before it is used.
pub mod limits {
    pub const MAX_REQUEST: usize = 1_048_576;
    pub const MAX_REPO: usize = 4096;
    pub const MAX_BRANCH: usize = 200;
    pub const MAX_TITLE: usize = 256;
    pub const MAX_BODY: usize = 64 * 1024;
    pub const MAX_URL: usize = 2048;
}

pub const BRANCH_PREFIXES: &[&str] = &[
    "feat/",
    "fix/",
    "docs/",
    "chore/",
    "refactor/",
    "test/",
    "perf/",
    "build/",
    "ci/",
    "style/",
];

/// Where a capability can send data. The egress crate implements one function
/// per variant, and a test fails if a capability declares one with no
/// implementation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Egress {
    /// `git push` over the recorded SSH remote.
    GitPushSsh,
    /// `gh` against `github.com`.
    GithubApi,
}

/// The input fields a capability may send off the machine. `Repo` is
/// deliberately absent: it is an agent-side path used only for local
/// resolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Repo,
    Branch,
    Title,
    Body,
}

pub struct Capability {
    pub name: &'static str,
    pub description: &'static str,
    pub instructions: &'static str,
    pub egress: &'static [Egress],
    pub outbound: &'static [Field],
    pub schema: fn() -> Value,
    pub annotations: fn() -> Value,
}

impl Capability {
    /// The JSON object advertised by MCP `tools/list`.
    pub fn tool_json(&self) -> Value {
        json!({
            "name": self.name,
            "description": self.description,
            "inputSchema": (self.schema)(),
            "annotations": (self.annotations)(),
        })
    }
}

pub static OPEN_PR: &Capability = &Capability {
    name: "open_pr",
    description: concat!(
        "Push a local branch from an exported repository and open a GitHub pull ",
        "request. `repo` is the agent-side path (the current workspace or a ",
        "subdirectory of it), not the host path. The bridge pushes with the ",
        "human's SSH credentials and creates the PR with their `gh` login. ",
        "The branch must start with feat/, fix/, docs/, chore/, refactor/, ",
        "test/, perf/, build/, ci/ or style/; it must not be the default branch; ",
        "and it must not already exist on the remote at a different commit. ",
        "Returns the pull-request URL."
    ),
    instructions: concat!(
        "The skybox capability bridge can push a branch from an exported repository ",
        "and open a pull request using the human's own credentials. It is a narrow ",
        "bridge, not a general GitHub client: only `open_pr` is available, only ",
        "repository paths under a live skybox export are accepted, and the branch ",
        "must use an allowed prefix and not already exist at a different commit."
    ),
    egress: &[Egress::GitPushSsh, Egress::GithubApi],
    outbound: &[Field::Branch, Field::Title, Field::Body],
    schema: open_pr_schema,
    annotations: open_pr_annotations,
};

pub static CAPABILITIES: &[&Capability] = &[OPEN_PR];

pub fn find(name: &str) -> Option<&'static Capability> {
    CAPABILITIES
        .iter()
        .copied()
        .find(|capability| capability.name == name)
}

fn open_pr_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "repo": {
                "type": "string",
                "description": "Absolute agent-side path of the exported repository, usually the current workspace.",
                "maxLength": limits::MAX_REPO,
            },
            "branch": {
                "type": "string",
                "description": "Local branch to push (not the default branch).",
                "maxLength": limits::MAX_BRANCH,
            },
            "title": {
                "type": "string",
                "description": "Pull-request title (single line).",
                "maxLength": limits::MAX_TITLE,
            },
            "body": {
                "type": "string",
                "description": "Pull-request body in Markdown.",
                "maxLength": limits::MAX_BODY,
            },
        },
        "required": ["repo", "branch", "title", "body"],
        "additionalProperties": false,
    })
}

fn open_pr_annotations() -> Value {
    json!({
        "title": "Open a pull request",
        "readOnlyHint": false,
        "destructiveHint": false,
        "idempotentHint": false,
        "openWorldHint": true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_capability_is_reachable_and_has_egress() {
        for capability in CAPABILITIES {
            assert!(find(capability.name).is_some());
            assert!(!capability.egress.is_empty());
            assert!(!capability.outbound.is_empty());
        }
    }

    #[test]
    fn open_pr_schema_is_closed() {
        let schema = (OPEN_PR.schema)();
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["required"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn tool_json_uses_the_manifest() {
        let tool = OPEN_PR.tool_json();
        assert_eq!(tool["name"], "open_pr");
        assert_eq!(tool["inputSchema"]["type"], "object");
    }
}
