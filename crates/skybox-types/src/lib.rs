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
    "client: `open_pr` pushes a branch and opens a pull request, `list_issues` ",
    "reads issue summaries, `get_issue` reads one issue with its comments, and ",
    "`create_issue` opens an issue. Only paths under the session's exported ",
    "project are accepted. `repo` is the absolute path of the exported ",
    "project as visible in the container (path-identical to the host path), ",
    "not the remote repository; a subdirectory of the project is accepted. ",
    "Session worktrees live in the session's `worktrees/` directory (outside ",
    "the exported project), are not exports, and must not be passed as `repo`; ",
    "pass the exported project as `repo` and the worktree's branch as ",
    "`branch`. Issues are read from and created in the remote recorded when ",
    "`skybox` launched the session. Read the read-only `skybox://containerfile` ",
    "resource to inspect the effective sandbox image definition (image name, ",
    "reference, build context, top-level Containerfile, and any extended ",
    "base-profile Containerfile; prebuilt images have no local Containerfile). ",
    "Use the local `suggest_containerfile` tool to record a complete proposed ",
    "top-level Containerfile and short summary in this session's data directory ",
    "for human review; it needs no bridge or credential and never edits host ",
    "image configuration. Only a human can apply a suggestion on the host ",
    "(`skybox image suggestions`, `skybox image diff`, `skybox image approve`, ",
    "`skybox image reject`); base profiles and package-installed definitions ",
    "stay read-only."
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

    /// Environment variable carrying the session image definition descriptor.
    pub const IMAGE_ENV: &str = "SKYBOX_IMAGE";
    /// Schema version of the image descriptor passed in [`IMAGE_ENV`].
    pub const IMAGE_DESCRIPTOR_VERSION: u64 = 1;
    /// Schema version of a pending Containerfile suggestion.
    pub const SUGGESTION_VERSION: u64 = 1;
    /// Session data subdirectory holding pending Containerfile suggestions.
    pub const SUGGESTION_DIR_NAME: &str = "suggestions";
    /// Pending suggestion file name inside [`SUGGESTION_DIR_NAME`].
    pub const SUGGESTION_FILE_NAME: &str = "containerfile.json";
    /// Local MCP tool that records a pending Containerfile suggestion.
    pub const SUGGEST_CONTAINERFILE_TOOL: &str = "suggest_containerfile";
    /// Bounded inline Containerfile content per descriptor entry.
    pub const MAX_CONTAINERFILE_BYTES: usize = 256 * 1024;
    /// Bounded short summary on a suggestion.
    pub const MAX_SUMMARY_BYTES: usize = 1024;
    /// Bounded serialized suggestion file size (JSON escaping included).
    pub const MAX_SUGGESTION_BYTES: usize = MAX_CONTAINERFILE_BYTES * 6 + 64 * 1024;
    pub const MAX_IMAGE_NAME_BYTES: usize = 128;
    pub const MAX_IMAGE_REFERENCE_BYTES: usize = 4096;
    pub const MAX_PATH_BYTES: usize = 4096;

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

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum ImageKind {
        Builtin,
        Containerfile,
        Prebuilt,
    }

    impl ImageKind {
        pub fn as_str(self) -> &'static str {
            match self {
                Self::Builtin => "builtin",
                Self::Containerfile => "containerfile",
                Self::Prebuilt => "prebuilt",
            }
        }

        pub fn parse(value: &str) -> Result<Self, String> {
            match value {
                "builtin" => Ok(Self::Builtin),
                "containerfile" => Ok(Self::Containerfile),
                "prebuilt" => Ok(Self::Prebuilt),
                other => Err(format!("unknown image kind `{other}`")),
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum ContainerfileRole {
        Base,
        Image,
    }

    impl ContainerfileRole {
        pub fn as_str(self) -> &'static str {
            match self {
                Self::Base => "base",
                Self::Image => "image",
            }
        }

        pub fn parse(value: &str) -> Result<Self, String> {
            match value {
                "base" => Ok(Self::Base),
                "image" => Ok(Self::Image),
                other => Err(format!("unknown containerfile role `{other}`")),
            }
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct ImageContainerfile {
        pub role: ContainerfileRole,
        pub profile: Option<String>,
        pub path: String,
        /// Inline content, or `None` when the definition exceeded the bound.
        pub content: Option<String>,
        pub editable: bool,
    }

    /// Read-only snapshot of the image definition passed in [`IMAGE_ENV`].
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct ImageDescriptor {
        pub name: String,
        pub reference: String,
        pub kind: ImageKind,
        pub context: Option<String>,
        pub containerfiles: Vec<ImageContainerfile>,
        pub digest: String,
        pub suggestion_path: Option<String>,
    }

    impl ImageDescriptor {
        /// Path of the single editable top-level Containerfile, if any.
        pub fn editable_path(&self) -> Option<&str> {
            self.containerfiles
                .iter()
                .find(|entry| entry.editable)
                .map(|entry| entry.path.as_str())
        }
    }

    fn check_fields(
        object: &serde_json::Map<String, Value>,
        allowed: &[&str],
        label: &str,
    ) -> Result<(), String> {
        for key in object.keys() {
            if !allowed.contains(&key.as_str()) {
                return Err(format!("{label} has unknown field `{key}`"));
            }
        }
        Ok(())
    }

    fn required_string(
        object: &serde_json::Map<String, Value>,
        field: &str,
        label: &str,
    ) -> Result<String, String> {
        object
            .get(field)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("{label} is missing string field `{field}`"))
    }

    fn bounded_nonempty(value: &str, label: &str, max: usize) -> Result<String, String> {
        if value.is_empty() {
            return Err(format!("{label} must not be empty"));
        }
        if value.len() > max {
            return Err(format!("{label} exceeds {max} bytes"));
        }
        Ok(value.to_owned())
    }

    fn validate_absolute_field(value: &str, label: &str) -> Result<String, String> {
        bounded_nonempty(value, label, MAX_PATH_BYTES)?;
        if !value.starts_with('/') {
            return Err(format!("{label} must be an absolute path"));
        }
        if value.split('/').any(|component| component == "..") {
            return Err(format!("{label} must not contain `..`"));
        }
        Ok(value.to_owned())
    }

    fn validate_digest(value: &str) -> Result<String, String> {
        if value.len() != 64
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err("`digest` must be a 64-character lowercase SHA-256 hex string".to_owned());
        }
        Ok(value.to_owned())
    }

    fn validate_containerfile_content(value: &str) -> Result<String, String> {
        if value.len() > MAX_CONTAINERFILE_BYTES {
            return Err(format!(
                "Containerfile exceeds {MAX_CONTAINERFILE_BYTES} bytes"
            ));
        }
        if value.trim().is_empty() {
            return Err("Containerfile must not be empty".to_owned());
        }
        Ok(value.to_owned())
    }

    fn validate_summary(value: &str) -> Result<String, String> {
        if value.len() > MAX_SUMMARY_BYTES {
            return Err(format!("summary exceeds {MAX_SUMMARY_BYTES} bytes"));
        }
        if value.trim().is_empty() {
            return Err("summary must not be empty".to_owned());
        }
        Ok(value.to_owned())
    }

    /// Serialize an image descriptor for [`IMAGE_ENV`] or `skybox://containerfile`.
    pub fn image_descriptor_to_json(descriptor: &ImageDescriptor) -> Value {
        let containerfiles: Vec<Value> = descriptor
            .containerfiles
            .iter()
            .map(|entry| {
                let mut object = serde_json::Map::new();
                object.insert("role".to_owned(), json!(entry.role.as_str()));
                if let Some(profile) = &entry.profile {
                    object.insert("profile".to_owned(), json!(profile));
                }
                object.insert("path".to_owned(), json!(entry.path));
                object.insert(
                    "content".to_owned(),
                    entry
                        .content
                        .as_deref()
                        .map_or(Value::Null, |text| Value::String(text.to_owned())),
                );
                object.insert("editable".to_owned(), json!(entry.editable));
                Value::Object(object)
            })
            .collect();
        json!({
            "version": IMAGE_DESCRIPTOR_VERSION,
            "name": descriptor.name,
            "reference": descriptor.reference,
            "kind": descriptor.kind.as_str(),
            "context": descriptor.context.as_deref(),
            "containerfiles": containerfiles,
            "digest": descriptor.digest,
            "suggestion_path": descriptor.suggestion_path.as_deref(),
        })
    }

    pub fn format_image_descriptor(descriptor: &ImageDescriptor) -> String {
        image_descriptor_to_json(descriptor).to_string()
    }

    /// Parse and strictly validate a launcher-provided image descriptor.
    pub fn parse_image_descriptor(text: &str) -> Result<ImageDescriptor, String> {
        let value: Value =
            serde_json::from_str(text).map_err(|error| format!("invalid JSON: {error}"))?;
        let Some(object) = value.as_object() else {
            return Err("expected a JSON object".to_owned());
        };
        check_fields(
            object,
            &[
                "version",
                "name",
                "reference",
                "kind",
                "context",
                "containerfiles",
                "digest",
                "suggestion_path",
            ],
            "image descriptor",
        )?;
        let version = object
            .get("version")
            .and_then(Value::as_u64)
            .ok_or_else(|| "image descriptor is missing numeric field `version`".to_owned())?;
        if version != IMAGE_DESCRIPTOR_VERSION {
            return Err(format!(
                "unsupported image descriptor version {version} (expected {IMAGE_DESCRIPTOR_VERSION})"
            ));
        }
        let name = bounded_nonempty(
            &required_string(object, "name", "image descriptor")?,
            "`name`",
            MAX_IMAGE_NAME_BYTES,
        )?;
        let reference = bounded_nonempty(
            &required_string(object, "reference", "image descriptor")?,
            "`reference`",
            MAX_IMAGE_REFERENCE_BYTES,
        )?;
        let kind = ImageKind::parse(&required_string(object, "kind", "image descriptor")?)?;
        let context = match object.get("context") {
            Some(Value::Null) => None,
            Some(Value::String(value)) => Some(validate_absolute_field(value, "`context`")?),
            Some(_) => return Err("`context` must be a string or null".to_owned()),
            None => return Err("image descriptor is missing field `context`".to_owned()),
        };
        let Some(files) = object.get("containerfiles").and_then(Value::as_array) else {
            return Err("image descriptor is missing array field `containerfiles`".to_owned());
        };
        let mut containerfiles = Vec::with_capacity(files.len());
        for (index, file) in files.iter().enumerate() {
            let Some(entry) = file.as_object() else {
                return Err(format!("containerfiles[{index}] must be an object"));
            };
            let role = ContainerfileRole::parse(&required_string(
                entry,
                "role",
                &format!("containerfiles[{index}]"),
            )?)?;
            let mut allowed = vec!["role", "path", "content", "editable"];
            if role == ContainerfileRole::Base {
                allowed.push("profile");
            }
            check_fields(entry, &allowed, &format!("containerfiles[{index}]"))?;
            let profile = if role == ContainerfileRole::Base {
                Some(bounded_nonempty(
                    &required_string(entry, "profile", &format!("containerfiles[{index}]"))?,
                    "`profile`",
                    MAX_IMAGE_NAME_BYTES,
                )?)
            } else {
                None
            };
            let path = validate_absolute_field(
                &required_string(entry, "path", &format!("containerfiles[{index}]"))?,
                &format!("containerfiles[{index}].path"),
            )?;
            let content = match entry.get("content") {
                Some(Value::Null) => None,
                Some(Value::String(text)) => {
                    if text.len() > MAX_CONTAINERFILE_BYTES {
                        return Err(format!(
                            "containerfiles[{index}].content exceeds {MAX_CONTAINERFILE_BYTES} bytes"
                        ));
                    }
                    Some(text.clone())
                }
                Some(_) => {
                    return Err(format!(
                        "containerfiles[{index}].content must be a string or null"
                    ))
                }
                None => {
                    return Err(format!(
                        "containerfiles[{index}] is missing field `content`"
                    ))
                }
            };
            let editable = entry
                .get("editable")
                .and_then(Value::as_bool)
                .ok_or_else(|| format!("containerfiles[{index}] is missing boolean field `editable`"))?;
            containerfiles.push(ImageContainerfile {
                role,
                profile,
                path,
                content,
                editable,
            });
        }
        match kind {
            ImageKind::Prebuilt => {
                if context.is_some() {
                    return Err("prebuilt image descriptor must have null `context`".to_owned());
                }
                if !containerfiles.is_empty() {
                    return Err(
                        "prebuilt image descriptor must have an empty `containerfiles` list"
                            .to_owned(),
                    );
                }
            }
            ImageKind::Builtin | ImageKind::Containerfile => {
                if context.is_none() {
                    return Err("local image descriptor must have a `context` path".to_owned());
                }
                let editable_count = containerfiles.iter().filter(|entry| entry.editable).count();
                if editable_count != 1 {
                    return Err(format!(
                        "image descriptor must have exactly one editable containerfile, found {editable_count}"
                    ));
                }
                match containerfiles.as_slice() {
                    [image]
                        if image.role == ContainerfileRole::Image
                            && image.editable
                            && image.profile.is_none() => {}
                    [base, image]
                        if base.role == ContainerfileRole::Base
                            && !base.editable
                            && base.profile.is_some()
                            && image.role == ContainerfileRole::Image
                            && image.editable
                            && image.profile.is_none() => {}
                    _ => {
                        return Err(
                            "image descriptor containerfiles must be one editable `image` entry, optionally preceded by a non-editable `base` entry with a profile"
                                .to_owned(),
                        )
                    }
                }
            }
        }
        let digest = validate_digest(&required_string(object, "digest", "image descriptor")?)?;
        let suggestion_path = match object.get("suggestion_path") {
            None | Some(Value::Null) => None,
            Some(Value::String(value)) => {
                Some(validate_absolute_field(value, "`suggestion_path`")?)
            }
            Some(_) => return Err("`suggestion_path` must be a string or null".to_owned()),
        };
        Ok(ImageDescriptor {
            name,
            reference,
            kind,
            context,
            containerfiles,
            digest,
            suggestion_path,
        })
    }

    /// Target identity a suggestion was recorded against.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct SuggestionTarget {
        pub name: String,
        pub reference: String,
        pub kind: ImageKind,
        pub source: Option<String>,
    }

    /// Pending top-level Containerfile proposal in session data.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct ContainerfileSuggestion {
        pub target: SuggestionTarget,
        pub digest: String,
        pub summary: String,
        pub containerfile: String,
    }

    /// Validate a suggestion payload independently of its JSON encoding.
    pub fn validate_containerfile_suggestion(
        suggestion: &ContainerfileSuggestion,
    ) -> Result<(), String> {
        bounded_nonempty(
            &suggestion.target.name,
            "`target.name`",
            MAX_IMAGE_NAME_BYTES,
        )?;
        bounded_nonempty(
            &suggestion.target.reference,
            "`target.reference`",
            MAX_IMAGE_REFERENCE_BYTES,
        )?;
        match (&suggestion.target.kind, &suggestion.target.source) {
            (ImageKind::Prebuilt, None) => {}
            (ImageKind::Prebuilt, Some(_)) => {
                return Err("prebuilt suggestion target must have null `source`".to_owned())
            }
            (_, Some(source)) => {
                validate_absolute_field(source, "`target.source`")?;
            }
            (_, None) => {
                return Err("local suggestion target must have a `source` path".to_owned())
            }
        }
        validate_digest(&suggestion.digest)?;
        validate_summary(&suggestion.summary)?;
        validate_containerfile_content(&suggestion.containerfile)?;
        Ok(())
    }

    pub fn containerfile_suggestion_to_json(suggestion: &ContainerfileSuggestion) -> Value {
        json!({
            "version": SUGGESTION_VERSION,
            "target": {
                "name": suggestion.target.name,
                "reference": suggestion.target.reference,
                "kind": suggestion.target.kind.as_str(),
                "source": suggestion.target.source.as_deref(),
            },
            "digest": suggestion.digest,
            "summary": suggestion.summary,
            "containerfile": suggestion.containerfile,
        })
    }

    pub fn format_containerfile_suggestion(suggestion: &ContainerfileSuggestion) -> String {
        containerfile_suggestion_to_json(suggestion).to_string()
    }

    /// Build and validate a suggestion from the descriptor the agent saw.
    pub fn containerfile_suggestion_from_descriptor(
        descriptor: &ImageDescriptor,
        containerfile: impl Into<String>,
        summary: impl Into<String>,
    ) -> Result<ContainerfileSuggestion, String> {
        let suggestion = ContainerfileSuggestion {
            target: SuggestionTarget {
                name: descriptor.name.clone(),
                reference: descriptor.reference.clone(),
                kind: descriptor.kind,
                source: descriptor.editable_path().map(str::to_owned),
            },
            digest: descriptor.digest.clone(),
            summary: summary.into(),
            containerfile: containerfile.into(),
        };
        validate_containerfile_suggestion(&suggestion)?;
        Ok(suggestion)
    }

    /// Parse and strictly validate a pending suggestion file.
    pub fn parse_containerfile_suggestion(
        text: &str,
    ) -> Result<ContainerfileSuggestion, String> {
        let value: Value =
            serde_json::from_str(text).map_err(|error| format!("invalid JSON: {error}"))?;
        let Some(object) = value.as_object() else {
            return Err("expected a JSON object".to_owned());
        };
        check_fields(
            object,
            &["version", "target", "digest", "summary", "containerfile"],
            "Containerfile suggestion",
        )?;
        let version = object
            .get("version")
            .and_then(Value::as_u64)
            .ok_or_else(|| "suggestion is missing numeric field `version`".to_owned())?;
        if version != SUGGESTION_VERSION {
            return Err(format!(
                "unsupported suggestion version {version} (expected {SUGGESTION_VERSION})"
            ));
        }
        let Some(target) = object.get("target").and_then(Value::as_object) else {
            return Err("suggestion is missing object field `target`".to_owned());
        };
        check_fields(
            target,
            &["name", "reference", "kind", "source"],
            "suggestion target",
        )?;
        let kind = ImageKind::parse(&required_string(target, "kind", "suggestion target")?)?;
        let source = match target.get("source") {
            Some(Value::Null) => None,
            Some(Value::String(value)) => Some(value.clone()),
            Some(_) => return Err("suggestion target `source` must be a string or null".to_owned()),
            None => return Err("suggestion target is missing field `source`".to_owned()),
        };
        let suggestion = ContainerfileSuggestion {
            target: SuggestionTarget {
                name: required_string(target, "name", "suggestion target")?,
                reference: required_string(target, "reference", "suggestion target")?,
                kind,
                source,
            },
            digest: required_string(object, "digest", "suggestion")?,
            summary: required_string(object, "summary", "suggestion")?,
            containerfile: required_string(object, "containerfile", "suggestion")?,
        };
        validate_containerfile_suggestion(&suggestion)?;
        Ok(suggestion)
    }

    /// MCP input schema for the local suggestion tool.
    pub fn suggest_containerfile_schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "containerfile": {
                    "type": "string",
                    "description": "Complete proposed top-level Containerfile content. Base-profile Containerfiles are read-only and cannot be proposed for editing.",
                    "maxLength": MAX_CONTAINERFILE_BYTES,
                },
                "summary": {
                    "type": "string",
                    "description": "Short summary of the proposed change for the human reviewer.",
                    "maxLength": MAX_SUMMARY_BYTES,
                },
            },
            "required": ["containerfile", "summary"],
            "additionalProperties": false,
        })
    }

    /// MCP tool descriptor for the local suggestion tool (not a bridge verb).
    pub fn suggest_containerfile_tool_json() -> Value {
        json!({
            "name": SUGGEST_CONTAINERFILE_TOOL,
            "description": concat!(
                "Record a complete proposed top-level Containerfile and a short summary ",
                "for human review in this session's data directory. This local tool ",
                "needs no bridge or credential and never modifies host image configuration, ",
                "base profiles, or project files. A human must review it on the host with ",
                "`skybox image diff` and apply it with `skybox image approve`; the next ",
                "launch rebuilds the image and recreates the session container if needed. ",
                "When this container has no known session, the tool returns an error and ",
                "writes nothing."
            ),
            "inputSchema": suggest_containerfile_schema(),
            "annotations": {
                "title": "Suggest a Containerfile change",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": false,
            },
        })
    }
}

pub static CAPABILITIES: &[&Capability] = &[OPEN_PR, LIST_ISSUES, GET_ISSUE, CREATE_ISSUE];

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
        for capability in [OPEN_PR, CREATE_ISSUE] {
            assert_eq!((capability.annotations)()["readOnlyHint"], false);
        }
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

    const DIGEST: &str =
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn local_descriptor(with_base: bool) -> session::ImageDescriptor {
        let mut containerfiles = Vec::new();
        if with_base {
            containerfiles.push(session::ImageContainerfile {
                role: session::ContainerfileRole::Base,
                profile: Some("arch-1".to_owned()),
                path: "/images/bases/arch-1/Containerfile".to_owned(),
                content: Some("FROM scratch\n".to_owned()),
                editable: false,
            });
        }
        containerfiles.push(session::ImageContainerfile {
            role: session::ContainerfileRole::Image,
            profile: None,
            path: "/images/rust/Containerfile".to_owned(),
            content: Some("# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\n".to_owned()),
            editable: true,
        });
        session::ImageDescriptor {
            name: "rust".to_owned(),
            reference: "localhost/skybox/rust:1.2.3".to_owned(),
            kind: session::ImageKind::Containerfile,
            context: Some("/images/rust".to_owned()),
            containerfiles,
            digest: DIGEST.to_owned(),
            suggestion_path: Some("/data/suggestions/containerfile.json".to_owned()),
        }
    }

    #[test]
    fn image_descriptor_round_trips_local_chain_standalone_and_prebuilt() {
        for descriptor in [local_descriptor(true), local_descriptor(false)] {
            let text = session::format_image_descriptor(&descriptor);
            assert_eq!(session::parse_image_descriptor(&text), Ok(descriptor.clone()));
            let value = session::image_descriptor_to_json(&descriptor);
            assert_eq!(value["version"], 1);
            assert_eq!(value["kind"], "containerfile");
            assert_eq!(value["containerfiles"].as_array().unwrap().len(), descriptor.containerfiles.len());
        }

        let prebuilt = session::ImageDescriptor {
            name: "node".to_owned(),
            reference: "docker.io/library/node:24".to_owned(),
            kind: session::ImageKind::Prebuilt,
            context: None,
            containerfiles: Vec::new(),
            digest: DIGEST.to_owned(),
            suggestion_path: None,
        };
        let value = session::image_descriptor_to_json(&prebuilt);
        assert_eq!(value["kind"], "prebuilt");
        assert!(value["context"].is_null());
        assert_eq!(value["containerfiles"], serde_json::json!([]));
        assert!(value["suggestion_path"].is_null());
        assert_eq!(
            session::parse_image_descriptor(&session::format_image_descriptor(&prebuilt)),
            Ok(prebuilt)
        );
    }

    #[test]
    fn image_descriptor_rejects_missing_unknown_and_oversized_fields() {
        let base = session::image_descriptor_to_json(&local_descriptor(true));

        let mut missing = base.clone();
        missing.as_object_mut().unwrap().remove("digest");
        let error = session::parse_image_descriptor(&missing.to_string()).unwrap_err();
        assert!(error.contains("digest") || error.contains("missing"), "{error}");

        let mut unknown = base.clone();
        unknown["extra"] = serde_json::json!(1);
        let error = session::parse_image_descriptor(&unknown.to_string()).unwrap_err();
        assert!(error.contains("unknown field `extra`"), "{error}");

        let mut version = base.clone();
        version["version"] = serde_json::json!(2);
        assert!(session::parse_image_descriptor(&version.to_string())
            .unwrap_err()
            .contains("version"));

        let mut kind = base.clone();
        kind["kind"] = serde_json::json!("vm");
        assert!(session::parse_image_descriptor(&kind.to_string())
            .unwrap_err()
            .contains("unknown image kind"));

        let mut digest = base.clone();
        digest["digest"] = serde_json::json!("abc");
        assert!(session::parse_image_descriptor(&digest.to_string())
            .unwrap_err()
            .contains("digest"));

        let mut oversized = base.clone();
        oversized["containerfiles"][1]["content"] =
            serde_json::json!("x".repeat(session::MAX_CONTAINERFILE_BYTES + 1));
        let error = session::parse_image_descriptor(&oversized.to_string()).unwrap_err();
        assert!(error.contains("exceeds"), "{error}");

        let mut bad_editable = base.clone();
        bad_editable["containerfiles"][0]["editable"] = serde_json::json!(true);
        assert!(session::parse_image_descriptor(&bad_editable.to_string())
            .unwrap_err()
            .contains("editable"));

        let mut prebuilt = base;
        prebuilt["kind"] = serde_json::json!("prebuilt");
        prebuilt["context"] = serde_json::Value::Null;
        assert!(session::parse_image_descriptor(&prebuilt.to_string()).is_err());
    }

    #[test]
    fn suggestions_round_trip_from_descriptor_and_reject_invalid_input() {
        let descriptor = local_descriptor(true);
        let suggestion = session::containerfile_suggestion_from_descriptor(
            &descriptor,
            "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\nRUN true\n",
            "add valid layer",
        )
        .unwrap();
        assert_eq!(suggestion.target.source.as_deref(), Some("/images/rust/Containerfile"));
        let text = session::format_containerfile_suggestion(&suggestion);
        assert_eq!(
            session::parse_containerfile_suggestion(&text),
            Ok(suggestion.clone())
        );
        let value = session::containerfile_suggestion_to_json(&suggestion);
        assert_eq!(value["version"], 1);
        assert_eq!(value["target"]["kind"], "containerfile");

        let prebuilt_descriptor = session::ImageDescriptor {
            name: "node".to_owned(),
            reference: "docker.io/library/node:24".to_owned(),
            kind: session::ImageKind::Prebuilt,
            context: None,
            containerfiles: Vec::new(),
            digest: DIGEST.to_owned(),
            suggestion_path: None,
        };
        let prebuilt = session::containerfile_suggestion_from_descriptor(
            &prebuilt_descriptor,
            "FROM node:24\n",
            "pin extra tool",
        )
        .unwrap();
        assert_eq!(prebuilt.target.source, None);
        assert!(prebuilt.target.kind == session::ImageKind::Prebuilt);

        let mut invalid = session::containerfile_suggestion_to_json(&suggestion);
        invalid["version"] = serde_json::json!(2);
        assert!(session::parse_containerfile_suggestion(&invalid.to_string())
            .unwrap_err()
            .contains("version"));

        let mut unknown = session::containerfile_suggestion_to_json(&suggestion);
        unknown["extra"] = serde_json::json!(true);
        assert!(session::parse_containerfile_suggestion(&unknown.to_string())
            .unwrap_err()
            .contains("unknown field"));

        let mut missing = session::containerfile_suggestion_to_json(&suggestion);
        missing.as_object_mut().unwrap().remove("summary");
        assert!(session::parse_containerfile_suggestion(&missing.to_string()).is_err());

        for bad in ["", "  \n\t"] {
            let mut value = session::containerfile_suggestion_to_json(&suggestion);
            value["containerfile"] = serde_json::json!(bad);
            let error = session::parse_containerfile_suggestion(&value.to_string()).unwrap_err();
            assert!(error.contains("must not be empty"), "{error}");
        }

        let mut oversized = session::containerfile_suggestion_to_json(&suggestion);
        oversized["containerfile"] =
            serde_json::json!("x".repeat(session::MAX_CONTAINERFILE_BYTES + 1));
        assert!(session::parse_containerfile_suggestion(&oversized.to_string())
            .unwrap_err()
            .contains("exceeds"));

        let mut summary = session::containerfile_suggestion_to_json(&suggestion);
        summary["summary"] = serde_json::json!("x".repeat(session::MAX_SUMMARY_BYTES + 1));
        assert!(session::parse_containerfile_suggestion(&summary.to_string())
            .unwrap_err()
            .contains("exceeds"));

        let mut bad_digest = session::containerfile_suggestion_to_json(&suggestion);
        bad_digest["digest"] = serde_json::json!("not-a-digest");
        assert!(session::parse_containerfile_suggestion(&bad_digest.to_string())
            .unwrap_err()
            .contains("digest"));

        let mut prebuilt_target = session::containerfile_suggestion_to_json(&prebuilt);
        prebuilt_target["target"]["source"] = serde_json::json!("/images/node/Containerfile");
        assert!(session::parse_containerfile_suggestion(&prebuilt_target.to_string())
            .unwrap_err()
            .contains("null `source`"));

        let mut local_target = session::containerfile_suggestion_to_json(&suggestion);
        local_target["target"]["source"] = serde_json::Value::Null;
        assert!(session::parse_containerfile_suggestion(&local_target.to_string())
            .unwrap_err()
            .contains("`source`"));

        assert!(session::parse_containerfile_suggestion("not json").is_err());
    }

    #[test]
    fn suggest_containerfile_tool_schema_is_closed_and_local() {
        let tool = session::suggest_containerfile_tool_json();
        assert_eq!(tool["name"], session::SUGGEST_CONTAINERFILE_TOOL);
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        assert_eq!(tool["inputSchema"]["required"], serde_json::json!(["containerfile", "summary"]));
        assert_eq!(tool["annotations"]["readOnlyHint"], false);
        assert_eq!(tool["annotations"]["openWorldHint"], false);
        assert!(tool["description"].as_str().unwrap().contains("human"));
        assert!(INSTRUCTIONS.contains("skybox://containerfile"));
        assert!(INSTRUCTIONS.contains("suggest_containerfile"));
    }
}
