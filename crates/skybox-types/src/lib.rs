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
        "request. `repo` is the absolute agent-side path of a live skybox export ",
        "(the exported checkout, not the remote repository); a subdirectory of ",
        "the export is accepted. Worktrees under `coding/worktrees/` are not ",
        "exports: if you developed in a worktree, pass the exported main ",
        "checkout as `repo` and the worktree's branch name as `branch`; the ",
        "branch is visible through the shared git directory. Preconditions: the ",
        "export is live (run `skybox` in the project); the branch exists as a ",
        "local ref in the exported checkout (it does not need to be checked out ",
        "there); `origin` is the remote recorded when the export was created; ",
        "the branch starts with feat/, fix/, docs/, chore/, refactor/, test/, ",
        "perf/, build/, ci/ or style/; it is not the default branch; and it does ",
        "not already exist on the remote at a different commit. The bridge ",
        "pushes with the human's SSH credentials and creates the pull request ",
        "with their `gh` login. Returns the pull-request URL."
    ),
    instructions: concat!(
        "The skybox capability bridge can push a branch from an exported repository ",
        "and open a pull request using the human's own credentials. It is a narrow ",
        "bridge, not a general GitHub client: only `open_pr` is available, only ",
        "paths under a live skybox export are accepted, and the branch must use an ",
        "allowed prefix, differ from the default branch, and not already exist at ",
        "a different commit. `repo` is the exported checkout, not the remote ",
        "repository. A worktree under `coding/worktrees/` is not an export: pass ",
        "the exported main checkout and the worktree's branch."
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
                "description": "Absolute agent-side path of the live export (the exported checkout, not the remote repository). A subdirectory of the export is accepted. Worktrees under coding/worktrees/ are not exports; pass the exported main checkout as `repo` and the worktree's branch name as `branch`.",
                "maxLength": limits::MAX_REPO,
            },
            "branch": {
                "type": "string",
                "description": "Local branch to push. It must exist as a local ref in the exported checkout (a branch checked out only in a worktree is fine), use an allowed prefix, and not be the default branch.",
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

    #[test]
    fn open_pr_description_explains_exports_and_worktrees() {
        let description = OPEN_PR.description;
        assert!(description.contains("live skybox export"));
        assert!(description.contains("not the remote repository"));
        assert!(description.contains("coding/worktrees/"));
        assert!(description.contains("exported main checkout"));
        assert!(description.contains("does not need to be checked out"));
        assert!(description.contains("feat/"));
        assert!(description.contains("recorded when the export was created"));
    }

    #[test]
    fn the_repo_parameter_is_an_export_path() {
        let repo = &(OPEN_PR.schema)()["properties"]["repo"]["description"];
        let repo = repo.as_str().unwrap();
        assert!(repo.contains("live export"));
        assert!(repo.contains("not the remote repository"));
        assert!(repo.contains("coding/worktrees/"));
    }
}
