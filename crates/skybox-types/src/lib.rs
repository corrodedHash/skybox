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
    /// Default and maximum for `list_issues`.
    pub const DEFAULT_ISSUE_LIMIT: u64 = 30;
    pub const MAX_ISSUE_LIMIT: u64 = 100;
    /// GitHub issue and pull-request numbers are far below this.
    pub const MAX_ISSUE_NUMBER: u64 = 999_999_999;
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
    Base,
    Title,
    Body,
    IssueNumber,
    IssueState,
    Limit,
    PrNumber,
}

pub struct Capability {
    pub name: &'static str,
    pub description: &'static str,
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

/// The `initialize` instructions: one description of the whole bridge.
pub static INSTRUCTIONS: &str = concat!(
    "The skybox capability bridge can act on an exported project with the ",
    "human's own credentials. It is a narrow bridge, not a general GitHub ",
    "client: `open_pr` pushes a branch and opens a pull request, `edit_pr` ",
    "changes the title, body or base of a pull request the bridge opened (or ",
    "one the human explicitly allowed with `skybox allow-pr`), `list_issues` ",
    "reads issue summaries, `get_issue` reads one issue with its comments, and ",
    "`create_issue` opens an issue. Only paths under the session's exported ",
    "project are accepted. `repo` is the absolute path of the exported ",
    "project as visible in the container (path-identical to the host path), ",
    "not the remote repository; a subdirectory of the project is accepted. ",
    "Session worktrees live in the session's `worktrees/` directory (outside ",
    "the exported project), are not exports, and must not be passed as `repo`; ",
    "pass the exported project as `repo` and the worktree's branch as ",
    "`branch`. Issues are read from and created in the remote recorded when ",
    "`skybox` launched the session."
);

pub static OPEN_PR: &Capability = &Capability {
    name: "open_pr",
    description: concat!(
        "Push a local branch from an exported project and open a GitHub pull ",
        "request. `repo` is the absolute path of the session's exported project ",
        "(the checkout itself, not the remote repository); a subdirectory of the ",
        "project is accepted. Session worktrees in the session's `worktrees/` ",
        "directory (outside the exported project) are not exports: if you ",
        "developed in a worktree, pass the exported project as ",
        "`repo` and the worktree's branch name as `branch`; the branch is ",
        "visible through the shared git directory. Preconditions: the project is ",
        "the session's exported project (run `skybox` in the project); the ",
        "branch exists as a local ref in the exported project (it does not need ",
        "to be checked out there); `origin` is the remote recorded when the ",
        "session launched; the branch starts with feat/, fix/, docs/, chore/, ",
        "refactor/, test/, perf/, build/, ci/ or style/; it is not the default ",
        "branch; and it does not already exist on the remote at a different ",
        "commit. `base` is optional: it must be an existing branch on the ",
        "recorded remote and defaults to the default branch; pass the parent ",
        "branch to open a stacked pull request. The base is never pushed. The ",
        "bridge pushes with the human's SSH credentials and creates the pull ",
        "request with their `gh` login. Returns the pull-request URL."
    ),
    egress: &[Egress::GitPushSsh, Egress::GithubApi],
    outbound: &[Field::Branch, Field::Base, Field::Title, Field::Body],
    schema: open_pr_schema,
    annotations: open_pr_annotations,
};

pub static EDIT_PR: &Capability = &Capability {
    name: "edit_pr",
    description: concat!(
        "Change the title, body or base branch of an existing pull request. ",
        "`repo` is the absolute path of the session's exported project (the ",
        "checkout itself, not the remote repository); a subdirectory is ",
        "accepted. `number` is the pull-request number. At least one of ",
        "`title`, `body` or `base` is required. The pull request must be one ",
        "the bridge opened, or one the human explicitly allowed with ",
        "`skybox allow-pr`; the bridge refuses any other PR, so it cannot edit ",
        "an arbitrary pull request in the repository. `base` must be an ",
        "existing branch on the recorded remote and differ from the PR's head. ",
        "This verb changes metadata only, not commits: push new commits with ",
        "`open_pr`. Returns the pull-request URL."
    ),
    egress: &[Egress::GithubApi],
    outbound: &[Field::PrNumber, Field::Title, Field::Body, Field::Base],
    schema: edit_pr_schema,
    annotations: edit_pr_annotations,
};

pub static LIST_ISSUES: &Capability = &Capability {
    name: "list_issues",
    description: concat!(
        "List issues in the exported project. `repo` is the absolute path of ",
        "the session's exported project (a subdirectory is accepted), not the ",
        "remote repository. ",
        "`state` is open (default), closed or all; `limit` is 1-100 (default ",
        "30). Returns `{\"issues\": [...]}` with number, title, state, url, ",
        "author, labels and createdAt. Use `get_issue` to read an issue's body ",
        "and comments."
    ),
    egress: &[Egress::GithubApi],
    outbound: &[Field::IssueState, Field::Limit],
    schema: list_issues_schema,
    annotations: list_issues_annotations,
};

pub static GET_ISSUE: &Capability = &Capability {
    name: "get_issue",
    description: concat!(
        "Read one issue from the exported project, including its body and ",
        "comments. `repo` is the absolute path of the session's exported ",
        "project (a subdirectory is accepted), not the remote repository; ",
        "`number` is the issue number. Returns the issue object as JSON."
    ),
    egress: &[Egress::GithubApi],
    outbound: &[Field::IssueNumber],
    schema: get_issue_schema,
    annotations: get_issue_annotations,
};

pub static CREATE_ISSUE: &Capability = &Capability {
    name: "create_issue",
    description: concat!(
        "Open an issue in the exported project with the human's `gh` login. ",
        "`repo` is the absolute path of the session's exported project (a ",
        "subdirectory is accepted), not the remote repository. ",
        "`title` must be one non-blank line; `body` is Markdown. Returns the ",
        "issue URL."
    ),
    egress: &[Egress::GithubApi],
    outbound: &[Field::Title, Field::Body],
    schema: create_issue_schema,
    annotations: create_issue_annotations,
};

/// Shared names and the pure format of the launcher-provided session data.
///
/// The launcher passes the export descriptor to `skybox-mcp` through
/// [`EXPORTS_ENV`] and configures the bridge socket through
/// [`BRIDGE_SOCKET_ENV`]; inside the container the socket is fixed at
/// [`BRIDGE_SOCKET_PATH`].
pub mod session {
    use serde_json::{json, Value};

    /// Container path of the session-scoped capability bridge socket.
    pub const BRIDGE_SOCKET_PATH: &str = "/run/skybox/bridge.sock";
    /// Environment override for the session bridge socket path.
    pub const BRIDGE_SOCKET_ENV: &str = "SKYBOX_BRIDGE_SOCKET";
    /// Environment variable carrying the session export descriptor.
    pub const EXPORTS_ENV: &str = "SKYBOX_EXPORTS";
    /// Record schema version written by `skybox` and read by `skybox-bridge`.
    pub const RECORD_VERSION: u64 = 1;

    /// One exported project as listed in `skybox://exports`.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct ExportEntry {
        pub name: String,
        pub path: String,
        pub source: String,
    }

    /// The JSON object passed to sessions through [`EXPORTS_ENV`].
    pub fn exports_descriptor(entries: &[ExportEntry]) -> Value {
        let exports: Vec<Value> = entries
            .iter()
            .map(|entry| {
                json!({
                    "name": entry.name,
                    "path": entry.path,
                    "source": entry.source,
                })
            })
            .collect();
        json!({"exports": exports})
    }

    /// Parse the launcher-provided export descriptor strictly.
    pub fn parse_exports_descriptor(text: &str) -> Result<Vec<ExportEntry>, String> {
        let value: Value =
            serde_json::from_str(text).map_err(|error| format!("invalid JSON: {error}"))?;
        let Some(object) = value.as_object() else {
            return Err("expected a JSON object".to_owned());
        };
        let Some(exports) = object.get("exports").and_then(Value::as_array) else {
            return Err("missing array field `exports`".to_owned());
        };
        let mut entries = Vec::with_capacity(exports.len());
        for (index, export) in exports.iter().enumerate() {
            let Some(export) = export.as_object() else {
                return Err(format!("export {index} is not an object"));
            };
            let field = |name: &str| -> Result<String, String> {
                export
                    .get(name)
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| format!("export {index} is missing string field `{name}`"))
            };
            entries.push(ExportEntry {
                name: field("name")?,
                path: field("path")?,
                source: field("source")?,
            });
        }
        Ok(entries)
    }
}

pub static CAPABILITIES: &[&Capability] = &[OPEN_PR, EDIT_PR, LIST_ISSUES, GET_ISSUE, CREATE_ISSUE];

pub fn find(name: &str) -> Option<&'static Capability> {
    CAPABILITIES
        .iter()
        .copied()
        .find(|capability| capability.name == name)
}

const REPO_DESCRIPTION: &str = "Absolute path of the session's exported project as visible in the container (path-identical to the host path; the checkout itself, not the remote repository). A subdirectory of the project is accepted. Session worktrees in the session's `worktrees/` directory (outside the exported project) are not exports; pass the exported project as `repo` and the worktree's branch name as `branch`.";

fn repo_schema(description: &str) -> Value {
    json!({
        "type": "string",
        "description": description,
        "maxLength": limits::MAX_REPO,
    })
}

fn open_pr_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "repo": repo_schema(REPO_DESCRIPTION),
            "branch": {
                "type": "string",
                "description": "Local branch to push. It must exist as a local ref in the exported checkout (a branch checked out only in a worktree is fine), use an allowed prefix, and not be the default branch.",
                "maxLength": limits::MAX_BRANCH,
            },
            "base": {
                "type": "string",
                "description": "Existing branch on the remote to target (the `gh pr create --base` branch). Defaults to the default branch. Pass the parent branch to open a stacked pull request; the base is never pushed.",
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

fn edit_pr_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "repo": repo_schema(REPO_DESCRIPTION),
            "number": {
                "type": "integer",
                "description": "Pull-request number.",
                "minimum": 1,
                "maximum": limits::MAX_ISSUE_NUMBER,
            },
            "title": {
                "type": "string",
                "description": "New pull-request title (single line).",
                "maxLength": limits::MAX_TITLE,
            },
            "body": {
                "type": "string",
                "description": "New pull-request body in Markdown.",
                "maxLength": limits::MAX_BODY,
            },
            "base": {
                "type": "string",
                "description": "New base branch. It must already exist on the recorded remote and differ from the PR's head; the bridge never pushes it.",
                "maxLength": limits::MAX_BRANCH,
            },
        },
        "required": ["repo", "number"],
        "additionalProperties": false,
    })
}

fn edit_pr_annotations() -> Value {
    json!({
        "title": "Edit a pull request",
        "readOnlyHint": false,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": true,
    })
}

fn list_issues_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "repo": repo_schema(REPO_DESCRIPTION),
            "state": {
                "type": "string",
                "description": "Issue state to list.",
                "enum": ["open", "closed", "all"],
                "default": "open",
            },
            "limit": {
                "type": "integer",
                "description": "Maximum number of issues to return.",
                "minimum": 1,
                "maximum": limits::MAX_ISSUE_LIMIT,
                "default": limits::DEFAULT_ISSUE_LIMIT,
            },
        },
        "required": ["repo"],
        "additionalProperties": false,
    })
}

fn list_issues_annotations() -> Value {
    json!({
        "title": "List issues",
        "readOnlyHint": true,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": true,
    })
}

fn get_issue_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "repo": repo_schema(REPO_DESCRIPTION),
            "number": {
                "type": "integer",
                "description": "Issue number.",
                "minimum": 1,
                "maximum": limits::MAX_ISSUE_NUMBER,
            },
        },
        "required": ["repo", "number"],
        "additionalProperties": false,
    })
}

fn get_issue_annotations() -> Value {
    json!({
        "title": "Read an issue",
        "readOnlyHint": true,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": true,
    })
}

fn create_issue_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "repo": repo_schema(REPO_DESCRIPTION),
            "title": {
                "type": "string",
                "description": "Issue title (single line).",
                "maxLength": limits::MAX_TITLE,
            },
            "body": {
                "type": "string",
                "description": "Issue body in Markdown.",
                "maxLength": limits::MAX_BODY,
            },
        },
        "required": ["repo", "title", "body"],
        "additionalProperties": false,
    })
}

fn create_issue_annotations() -> Value {
    json!({
        "title": "Create an issue",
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
        assert_eq!(
            schema["properties"]["base"]["maxLength"],
            json!(limits::MAX_BRANCH)
        );
        assert!(
            !schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|field| field == "base"),
            "base is optional"
        );
    }

    #[test]
    fn issue_schemas_are_closed_and_typed() {
        let list = (LIST_ISSUES.schema)();
        assert_eq!(list["additionalProperties"], false);
        assert_eq!(
            list["properties"]["state"]["enum"],
            json!(["open", "closed", "all"])
        );
        assert_eq!(
            list["properties"]["limit"]["maximum"],
            json!(limits::MAX_ISSUE_LIMIT)
        );

        let get = (GET_ISSUE.schema)();
        assert_eq!(get["required"], json!(["repo", "number"]));
        assert_eq!(get["properties"]["number"]["minimum"], 1);

        let create = (CREATE_ISSUE.schema)();
        assert_eq!(create["required"], json!(["repo", "title", "body"]));
        assert_eq!(create["additionalProperties"], false);
    }

    #[test]
    fn read_tools_are_marked_read_only() {
        for capability in [LIST_ISSUES, GET_ISSUE] {
            assert_eq!((capability.annotations)()["readOnlyHint"], true);
        }
        for capability in [OPEN_PR, CREATE_ISSUE, EDIT_PR] {
            assert_eq!((capability.annotations)()["readOnlyHint"], false);
        }
    }

    #[test]
    fn edit_pr_schema_is_closed_and_takes_a_number() {
        let schema = (EDIT_PR.schema)();
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["required"], json!(["repo", "number"]));
        assert_eq!(schema["properties"]["number"]["minimum"], 1);
        assert_eq!(
            schema["properties"]["number"]["maximum"],
            json!(limits::MAX_ISSUE_NUMBER)
        );
        for field in ["title", "body", "base"] {
            assert_eq!(
                schema["properties"][field]["maxLength"],
                json!(match field {
                    "title" => limits::MAX_TITLE,
                    "body" => limits::MAX_BODY,
                    _ => limits::MAX_BRANCH,
                })
            );
        }
    }

    #[test]
    fn edit_pr_is_in_the_manifest() {
        assert!(find("edit_pr").is_some());
        assert!(EDIT_PR.description.contains("skybox allow-pr"));
        assert!(EDIT_PR.description.contains("not commits"));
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
        assert!(description.contains("exported project"));
        assert!(description.contains("not the remote repository"));
        assert!(description.contains("worktrees/"));
        assert!(description.contains("pass the exported project"));
        assert!(description.contains("does not need to be checked out"));
        assert!(description.contains("feat/"));
        assert!(description.contains("session launched"));
        assert!(description.contains("stacked"));
        assert!(description.contains("never pushed"));
    }

    #[test]
    fn the_repo_parameter_is_an_export_path() {
        let repo = &(OPEN_PR.schema)()["properties"]["repo"]["description"];
        let repo = repo.as_str().unwrap();
        assert!(repo.contains("exported project"));
        assert!(repo.contains("not the remote repository"));
        assert!(repo.contains("worktrees/"));
    }

    #[test]
    fn exports_descriptor_round_trips_and_validates() {
        let entries = vec![session::ExportEntry {
            name: "project".to_owned(),
            path: "/work/project".to_owned(),
            source: "/work/project".to_owned(),
        }];
        let descriptor = session::exports_descriptor(&entries).to_string();
        assert_eq!(session::parse_exports_descriptor(&descriptor), Ok(entries));

        assert!(session::parse_exports_descriptor("[]").is_err());
        assert!(session::parse_exports_descriptor(r#"{"exports":{}}"#).is_err());
        assert!(session::parse_exports_descriptor(r#"{"exports":[{"name":"x"}]}"#).is_err());
        assert_eq!(
            session::parse_exports_descriptor(r#"{"exports":[]}"#),
            Ok(Vec::new())
        );
    }
}
