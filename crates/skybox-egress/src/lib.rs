//! The only crate that names a remote destination or builds a command line
//! that can leave the machine.
//!
//! `skybox-bridge` is the only binary allowed to depend on this crate. There
//! is no HTTP client here: `git` and `gh` own the network and the credentials,
//! and this crate only decides the argv and the child environment.
//!
//! Every argument is an argv element. There is no `sh -c` here, and no caller
//! string is ever concatenated into a script.
//!
//! See `docs/architecture.md` and D14.

#![forbid(unsafe_code)]

use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, Read, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use skybox_policy::{
    CreateIssuePlan, GetIssuePlan, GithubSshRemote, IssueListPlan, OpenPrPlan, UpdatePrPlan,
};

/// The options from the Python bridge: hooks, filesystem monitor, SSH command,
/// pager, editor, askpass, credential helper, and the `ext::`/`file`
/// protocols are all pinned for the child.
///
/// Askpass uses bare `true` resolved from `PATH`, like `git` and `gh`. Git
/// executes askpass as a single executable path, so `/usr/bin/env true` is
/// not valid, and `/bin/true` is absent on NixOS.
pub const GIT_SAFE_OPTS: &[&str] = &[
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.sshCommand=ssh",
    "-c",
    "core.pager=cat",
    "-c",
    "core.editor=false",
    "-c",
    "core.askPass=true",
    "-c",
    "credential.helper=",
    "-c",
    "protocol.ext.allow=never",
    "-c",
    "protocol.file.allow=never",
];

/// The git child gets no ambient repository configuration and cannot prompt.
const GIT_SET_ENV: &[(&str, &str)] = &[
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_ASKPASS", "true"),
    ("SSH_ASKPASS", "true"),
    ("SSH_ASKPASS_REQUIRE", "never"),
];

/// Variables that would make the child operate on a repository other than
/// the one in `cwd`, or read config we did not inspect.
const GIT_SCRUB_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_QUARANTINE_PATH",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_CONFIG",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
];

/// `gh` is pinned to github.com and cannot prompt, update, page or colour.
const GH_SET_ENV: &[(&str, &str)] = &[
    ("GH_HOST", "github.com"),
    ("GH_PROMPT_DISABLED", "1"),
    ("GH_NO_UPDATE_NOTIFIER", "1"),
    ("GH_PAGER", "cat"),
    ("NO_COLOR", "1"),
    ("CLICOLOR", "0"),
    ("GIT_TERMINAL_PROMPT", "0"),
];

/// Default for a plain `git` read.
pub const GIT_TIMEOUT: Duration = Duration::from_secs(120);
/// `git push` may wait for a slow SSH connection.
pub const PUSH_TIMEOUT: Duration = Duration::from_secs(300);
/// `gh auth status` is local and must not hang.
pub const AUTH_TIMEOUT: Duration = Duration::from_secs(30);
pub const PR_LIST_TIMEOUT: Duration = Duration::from_secs(60);
pub const PR_CREATE_TIMEOUT: Duration = Duration::from_secs(120);
pub const PR_VIEW_TIMEOUT: Duration = Duration::from_secs(60);
pub const PR_EDIT_TIMEOUT: Duration = Duration::from_secs(120);
/// `gh issue list` and `gh issue view` are one read each.
pub const ISSUE_READ_TIMEOUT: Duration = Duration::from_secs(60);
/// `gh issue create` posts one issue.
pub const ISSUE_CREATE_TIMEOUT: Duration = Duration::from_secs(120);
/// `git ls-remote` talks to the recorded remote.
pub const LS_REMOTE_TIMEOUT: Duration = Duration::from_secs(120);

const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// A completed child process. stdout/stderr are UTF-8 lossy, as in Python's
/// `text=True, errors="replace"`.
#[derive(Clone, Debug)]
pub struct Output {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

const SSH_AUTH_FAILURE_MARKERS: &[&str] = &[
    "permission denied (publickey",
    "could not open a connection to your authentication agent",
    "agent refused operation",
    "sign_and_send_pubkey",
    "the agent has no identities",
    "too many authentication failures",
];

fn is_ssh_auth_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    SSH_AUTH_FAILURE_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

fn is_git_remote_boilerplate(line: &str) -> bool {
    let lower = line.trim().trim_end_matches('.').to_ascii_lowercase();
    lower.starts_with("please make sure you have the correct access rights")
        || lower == "and the repository exists"
}

fn is_git_diagnostic_line(line: &str) -> bool {
    let lower = line.trim_start().to_ascii_lowercase();
    lower.starts_with("fatal:")
        || lower.starts_with("error:")
        || lower.starts_with("remote:")
        || lower.starts_with("ssh:")
        || lower.starts_with("git@")
        || lower.contains("permission denied")
        || lower.starts_with("kex_exchange_identification")
}

impl Output {
    pub fn success(&self) -> bool {
        self.status.success()
    }

    /// The last non-empty line of stderr (or of stdout when stderr is empty),
    /// else `exit <code>`. This mirrors the Python `_gh_output` used in the
    /// bridge's failure messages.
    pub fn detail(&self) -> String {
        let text = if self.stderr.is_empty() {
            &self.stdout
        } else {
            &self.stderr
        };
        if text.trim().is_empty() {
            return match self.status.code() {
                Some(code) => format!("exit {code}"),
                None => match self.status.signal() {
                    Some(signal) => format!("exit -{signal}"),
                    None => "exit -1".to_owned(),
                },
            };
        }
        text.lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .map(|line| line.trim().to_owned())
            .unwrap_or_else(|| text.trim().to_owned())
    }

    /// A meaningful line from a failed Git remote command. Drops Git's
    /// generic trailing access boilerplate and prefers SSH authentication
    /// diagnostics, then the first `fatal:`/`error:`/`ssh:`-style line, then
    /// the first remaining line. Falls back to [`Self::detail`] when there is
    /// no diagnostic text at all.
    pub fn remote_detail(&self) -> String {
        let text = if self.stderr.trim().is_empty() {
            &self.stdout
        } else {
            &self.stderr
        };
        let lines: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        if lines.is_empty() {
            return self.detail();
        }
        let meaningful: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|line| !is_git_remote_boilerplate(line))
            .collect();
        if meaningful.is_empty() {
            return self.detail();
        }
        if let Some(line) = meaningful.iter().find(|line| is_ssh_auth_line(line)) {
            return (*line).to_owned();
        }
        if let Some(line) = meaningful.iter().find(|line| is_git_diagnostic_line(line)) {
            return (*line).to_owned();
        }
        meaningful[0].to_owned()
    }

    /// Whether the captured output carries a recognizable OpenSSH
    /// authentication failure (rejected key, unusable/refusing agent, or too
    /// many identities).
    pub fn is_ssh_auth_failure(&self) -> bool {
        let combined = format!("{}\n{}", self.stderr, self.stdout).to_ascii_lowercase();
        SSH_AUTH_FAILURE_MARKERS
            .iter()
            .any(|marker| combined.contains(marker))
    }
}

/// A failure of the executor itself, not a non-zero child exit. A non-zero
/// exit is an [`Output`] the bridge turns into a capability error.
#[derive(Debug)]
pub enum EgressError {
    /// `git` is not installed (or not on `PATH`).
    GitMissing,
    /// `gh` is not installed (or not on `PATH`).
    GhMissing,
    /// The child exceeded its deadline and was killed.
    Timeout {
        program: &'static str,
        /// The git subcommand, so the message can say `git push timed out`.
        argument: Option<String>,
    },
    /// Spawning or waiting for the child failed.
    Io {
        program: &'static str,
        source: io::Error,
    },
}

impl fmt::Display for EgressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GitMissing => f.write_str("git is not installed"),
            Self::GhMissing => {
                f.write_str("gh is not installed; install github-cli to use GitHub capabilities")
            }
            Self::Timeout { program, argument } => match (*program, argument) {
                ("git", Some(argument)) => write!(f, "git {argument} timed out"),
                ("git", None) => f.write_str("git timed out"),
                _ => f.write_str("gh timed out"),
            },
            Self::Io { program, source } => write!(f, "could not run {program}: {source}"),
        }
    }
}

impl std::error::Error for EgressError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Copy the environment, then remove `scrub` and apply `set`.
fn environment(set: &[(&str, &str)], scrub: &[&str]) -> Vec<(OsString, OsString)> {
    let mut environment: Vec<(OsString, OsString)> = env::vars_os().collect();
    environment.retain(|(key, _)| {
        let key = key.as_os_str();
        !scrub.iter().any(|name| key == OsStr::new(name))
            && !set.iter().any(|(name, _)| key == OsStr::new(name))
    });
    environment.extend(
        set.iter()
            .map(|(name, value)| (OsString::from(name), OsString::from(value))),
    );
    environment
}

fn read_async<R>(reader: Option<R>) -> thread::JoinHandle<Vec<u8>>
where
    R: Read + Send + 'static,
{
    thread::spawn(move || {
        let mut buffer = Vec::new();
        if let Some(mut reader) = reader {
            let _ = reader.read_to_end(&mut buffer);
        }
        buffer
    })
}

fn collect(handle: thread::JoinHandle<Vec<u8>>) -> String {
    String::from_utf8_lossy(&handle.join().unwrap_or_default()).into_owned()
}

enum Finished {
    Exited(ExitStatus),
    TimedOut,
    Failed(io::Error),
}

/// Run one child with a deadline, draining stdout and stderr concurrently.
///
/// Readers run on threads so a full pipe cannot deadlock the poll loop. On
/// timeout the child is killed and reaped before its output is collected.
fn run(
    program: &'static str,
    args: &[OsString],
    child_environment: &[(OsString, OsString)],
    input: Option<&str>,
    timeout: Duration,
    timeout_argument: Option<&str>,
    missing: EgressError,
) -> Result<Output, EgressError> {
    let mut command = Command::new(program);
    command
        .args(args)
        .env_clear()
        .envs(child_environment.iter().map(|(key, value)| (key, value)))
        // Python inherited stdin when there was no input; null is deliberate:
        // a child must not be able to read another process's stdin.
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = command.spawn().map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => missing,
        _ => EgressError::Io {
            program,
            source: error,
        },
    })?;

    let stdout_reader = read_async(child.stdout.take());
    let stderr_reader = read_async(child.stderr.take());
    let stdin_writer = input.map(|input| {
        let mut stdin = child.stdin.take();
        let bytes = input.as_bytes().to_vec();
        thread::spawn(move || {
            if let Some(stdin) = stdin.as_mut() {
                let _ = stdin.write_all(&bytes);
            }
        })
    });

    let deadline = Instant::now().checked_add(timeout);
    let finished = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Finished::Exited(status),
            Ok(None) => {
                if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Finished::TimedOut;
                }
                thread::sleep(POLL_INTERVAL);
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                break Finished::Failed(error);
            }
        }
    };

    // On success the child is gone, so the pipe readers reach EOF. On a
    // timeout or wait failure we deliberately do not join them: a killed
    // `git` may have left `ssh` holding the inherited pipes, and the bridge
    // must not wait for that grandchild. Dropping a JoinHandle detaches the
    // thread; it exits when its pipe finally closes.
    match finished {
        Finished::Exited(status) => {
            if let Some(stdin_writer) = stdin_writer {
                let _ = stdin_writer.join();
            }
            Ok(Output {
                status,
                stdout: collect(stdout_reader),
                stderr: collect(stderr_reader),
            })
        }
        Finished::TimedOut => Err(EgressError::Timeout {
            program,
            argument: timeout_argument.map(str::to_owned),
        }),
        Finished::Failed(source) => Err(EgressError::Io { program, source }),
    }
}

/// Run `git` with the pinned options and a scrubbed environment.
///
/// The argv is exactly `git --no-pager <GIT_SAFE_OPTS> -C <cwd> <args>`.
pub fn git(
    cwd: &Path,
    args: &[&str],
    input: Option<&str>,
    timeout: Duration,
) -> Result<Output, EgressError> {
    let mut argv: Vec<OsString> = Vec::with_capacity(GIT_SAFE_OPTS.len() + args.len() + 4);
    argv.push(OsString::from("--no-pager"));
    argv.extend(GIT_SAFE_OPTS.iter().map(OsString::from));
    argv.push(OsString::from("-C"));
    argv.push(cwd.as_os_str().to_owned());
    argv.extend(args.iter().map(OsString::from));

    run(
        "git",
        &argv,
        &environment(GIT_SET_ENV, GIT_SCRUB_ENV),
        input,
        timeout,
        args.first().copied(),
        EgressError::GitMissing,
    )
}

/// Run `gh` pinned to github.com.
pub fn gh(args: &[&str], input: Option<&str>, timeout: Duration) -> Result<Output, EgressError> {
    let argv: Vec<OsString> = args.iter().map(OsString::from).collect();
    run(
        "gh",
        &argv,
        // Python did not scrub GIT_DIR for gh, but gh shells out to git for
        // some commands; the same scrub is strictly narrower.
        &environment(GH_SET_ENV, GIT_SCRUB_ENV),
        input,
        timeout,
        None,
        EgressError::GhMissing,
    )
}

/// Push the plan's branch to the recorded SSH remote.
pub fn push(plan: &OpenPrPlan) -> Result<Output, EgressError> {
    let refspec = plan.refspec();
    git(
        &plan.top,
        &[
            "push",
            "--no-verify",
            "--porcelain",
            "--recurse-submodules=no",
            "--no-follow-tags",
            "--signed=no",
            plan.remote.url.as_str(),
            refspec.as_str(),
        ],
        None,
        PUSH_TIMEOUT,
    )
}

/// Probe the head branch on the recorded remote (`git ls-remote --heads`).
pub fn ls_remote(plan: &OpenPrPlan) -> Result<Output, EgressError> {
    ls_remote_branch(plan, &plan.branch)
}

/// Read the remote's default branch (`HEAD` symref). Unlike the local
/// `refs/remotes/origin/HEAD`, this cannot be changed by editing the export's
/// `.git`.
pub fn ls_remote_default(top: &Path, remote: &GithubSshRemote) -> Result<Output, EgressError> {
    git(
        top,
        &["ls-remote", "--symref", remote.url.as_str(), "HEAD"],
        None,
        LS_REMOTE_TIMEOUT,
    )
}

/// Probe one branch on the recorded remote, for the head and for an explicit
/// base.
pub fn ls_remote_branch(plan: &OpenPrPlan, branch: &str) -> Result<Output, EgressError> {
    ls_remote_branch_at(&plan.top, &plan.remote, branch)
}

/// Probe one branch on the recorded remote without an `OpenPrPlan`, for
/// `edit_pr`'s base check.
pub fn ls_remote_branch_at(
    top: &Path,
    remote: &GithubSshRemote,
    branch: &str,
) -> Result<Output, EgressError> {
    let reference = format!("refs/heads/{branch}");
    git(
        top,
        &[
            "ls-remote",
            "--heads",
            remote.url.as_str(),
            reference.as_str(),
        ],
        None,
        LS_REMOTE_TIMEOUT,
    )
}

/// Check the human's `gh` login before pushing, so a successful push is not
/// left without a pull request.
pub fn auth_status() -> Result<Output, EgressError> {
    gh(
        &["auth", "status", "--hostname", "github.com"],
        None,
        AUTH_TIMEOUT,
    )
}

/// Look for an open pull request for the plan's branch/base pair.
pub fn pr_list(plan: &OpenPrPlan) -> Result<Output, EgressError> {
    let slug = plan.slug();
    gh(
        &[
            "pr",
            "list",
            "--repo",
            slug.as_str(),
            "--head",
            plan.branch.as_str(),
            "--base",
            plan.base.as_str(),
            "--state",
            "open",
            "--limit",
            "1",
            "--json",
            "url",
        ],
        None,
        PR_LIST_TIMEOUT,
    )
}

/// Open PRs whose head is `branch`, for resolving an explicit grant. Fixed
/// fields: the bridge only needs the number, target base and whether the head
/// lives in a fork.
pub fn pr_list_head(remote: &GithubSshRemote, branch: &str) -> Result<Output, EgressError> {
    let slug = remote.slug();
    gh(
        &[
            "pr",
            "list",
            "--repo",
            slug.as_str(),
            "--head",
            branch,
            "--state",
            "open",
            "--limit",
            "10",
            "--json",
            "number,headRefName,baseRefName,isCrossRepository",
        ],
        None,
        PR_LIST_TIMEOUT,
    )
}

/// Create the pull request; the body goes on stdin, never in the argv.
pub fn pr_create(plan: &OpenPrPlan) -> Result<Output, EgressError> {
    let slug = plan.slug();
    let title = format!("--title={}", plan.title);
    gh(
        &[
            "pr",
            "create",
            "--repo",
            slug.as_str(),
            "--head",
            plan.branch.as_str(),
            "--base",
            plan.base.as_str(),
            title.as_str(),
            "--body-file",
            "-",
        ],
        Some(&plan.body),
        PR_CREATE_TIMEOUT,
    )
}

/// The `gh pr view` fields `edit_pr` checks before writing.
const PR_VIEW_FIELDS: &str = "number,url,state,headRefName,baseRefName,isCrossRepository";

/// Read one pull request from the recorded remote.
pub fn pr_view(remote: &GithubSshRemote, number: u64) -> Result<Output, EgressError> {
    let slug = remote.slug();
    let number = number.to_string();
    gh(
        &[
            "pr",
            "view",
            "--repo",
            slug.as_str(),
            number.as_str(),
            "--json",
            PR_VIEW_FIELDS,
        ],
        None,
        PR_VIEW_TIMEOUT,
    )
}

/// Edit the plan's pull request; the body goes on stdin, never in the argv.
pub fn pr_edit(plan: &UpdatePrPlan) -> Result<Output, EgressError> {
    let slug = plan.remote.slug();
    let number = plan.number.to_string();
    let title = plan.title.as_ref().map(|title| format!("--title={title}"));
    let mut arguments: Vec<String> = vec![
        "pr".to_owned(),
        "edit".to_owned(),
        "--repo".to_owned(),
        slug,
        number,
    ];
    if let Some(title) = &title {
        arguments.push(title.clone());
    }
    if plan.body.is_some() {
        arguments.push("--body-file".to_owned());
        arguments.push("-".to_owned());
    }
    if let Some(base) = &plan.base {
        arguments.push("--base".to_owned());
        arguments.push(base.clone());
    }
    let argv: Vec<&str> = arguments.iter().map(String::as_str).collect();
    gh(&argv, plan.body.as_deref(), PR_EDIT_TIMEOUT)
}

/// The `gh issue list` summary fields. Fixed here, never agent-supplied.
const ISSUE_LIST_FIELDS: &str = "number,title,state,url,author,labels,createdAt";
/// The `gh issue view` fields, including the body and the thread.
const ISSUE_VIEW_FIELDS: &str = concat!(
    "number,title,state,url,author,body,labels,",
    "createdAt,updatedAt,comments"
);

/// List issues in the plan's repository.
pub fn issue_list(plan: &IssueListPlan) -> Result<Output, EgressError> {
    let slug = plan.remote.slug();
    let limit = plan.limit.to_string();
    gh(
        &[
            "issue",
            "list",
            "--repo",
            slug.as_str(),
            "--state",
            plan.state.as_str(),
            "--limit",
            limit.as_str(),
            "--json",
            ISSUE_LIST_FIELDS,
        ],
        None,
        ISSUE_READ_TIMEOUT,
    )
}

/// Read one issue, including its body and comments.
pub fn issue_view(plan: &GetIssuePlan) -> Result<Output, EgressError> {
    let slug = plan.remote.slug();
    let number = plan.number.to_string();
    gh(
        &[
            "issue",
            "view",
            "--repo",
            slug.as_str(),
            number.as_str(),
            "--json",
            ISSUE_VIEW_FIELDS,
        ],
        None,
        ISSUE_READ_TIMEOUT,
    )
}

/// Create an issue; the body goes on stdin, never in the argv.
pub fn issue_create(plan: &CreateIssuePlan) -> Result<Output, EgressError> {
    let slug = plan.remote.slug();
    let title = format!("--title={}", plan.title);
    gh(
        &[
            "issue",
            "create",
            "--repo",
            slug.as_str(),
            title.as_str(),
            "--body-file",
            "-",
        ],
        Some(&plan.body),
        ISSUE_CREATE_TIMEOUT,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use skybox_types::{
        Egress, Field, CAPABILITIES, CREATE_ISSUE, EDIT_PR, GET_ISSUE, LIST_ISSUES, OPEN_PR,
    };

    /// One implementation per manifest egress variant. The exhaustive match
    /// is the check: a new [`Egress`] variant stops this file compiling.
    fn implementation(egress: Egress) -> &'static str {
        match egress {
            Egress::GitPushSsh => "push() uses GIT_SAFE_OPTS and the recorded SSH URL",
            Egress::GithubApi => "gh() is pinned to github.com with prompts disabled",
        }
    }

    #[test]
    fn every_declared_egress_variant_has_an_implementation() {
        for capability in CAPABILITIES {
            for egress in capability.egress {
                assert!(!implementation(*egress).is_empty());
            }
        }
    }

    #[test]
    fn the_open_pr_manifest_matches_the_implemented_egress_set() {
        assert_eq!(OPEN_PR.egress.len(), 2);
        assert!(OPEN_PR.egress.contains(&Egress::GitPushSsh));
        assert!(OPEN_PR.egress.contains(&Egress::GithubApi));

        // `repo` is an agent-side path and never leaves the machine.
        assert!(OPEN_PR.outbound.contains(&Field::Branch));
        assert!(OPEN_PR.outbound.contains(&Field::Base));
        assert!(OPEN_PR.outbound.contains(&Field::Title));
        assert!(OPEN_PR.outbound.contains(&Field::Body));
        assert!(!OPEN_PR.outbound.contains(&Field::Repo));
    }

    #[test]
    fn edit_pr_uses_only_the_github_api_and_sends_its_own_fields() {
        assert_eq!(EDIT_PR.egress, &[Egress::GithubApi]);
        assert!(EDIT_PR.outbound.contains(&Field::PrNumber));
        assert!(EDIT_PR.outbound.contains(&Field::Title));
        assert!(EDIT_PR.outbound.contains(&Field::Body));
        assert!(EDIT_PR.outbound.contains(&Field::Base));
        assert!(!EDIT_PR.outbound.contains(&Field::Repo));
    }

    #[test]
    fn issue_capabilities_use_only_the_github_api_and_send_their_own_fields() {
        for capability in [LIST_ISSUES, GET_ISSUE, CREATE_ISSUE] {
            assert_eq!(capability.egress, &[Egress::GithubApi]);
            assert!(!capability.outbound.contains(&Field::Repo));
        }
        assert!(LIST_ISSUES.outbound.contains(&Field::IssueState));
        assert!(LIST_ISSUES.outbound.contains(&Field::Limit));
        assert!(GET_ISSUE.outbound.contains(&Field::IssueNumber));
        assert!(CREATE_ISSUE.outbound.contains(&Field::Title));
        assert!(CREATE_ISSUE.outbound.contains(&Field::Body));
    }

    #[test]
    fn safe_options_are_the_python_list() {
        assert_eq!(
            GIT_SAFE_OPTS,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.sshCommand=ssh",
                "-c",
                "core.pager=cat",
                "-c",
                "core.editor=false",
                "-c",
                "core.askPass=true",
                "-c",
                "credential.helper=",
                "-c",
                "protocol.ext.allow=never",
                "-c",
                "protocol.file.allow=never",
            ]
        );
    }

    #[test]
    fn detail_prefers_the_last_stderr_line() {
        use std::os::unix::process::ExitStatusExt;

        let output = |stdout: &str, stderr: &str, code: i32| Output {
            status: ExitStatus::from_raw(code << 8),
            stdout: stdout.to_owned(),
            stderr: stderr.to_owned(),
        };
        assert_eq!(
            output("out\n", "first\nerror: nope\n", 1).detail(),
            "error: nope"
        );
        assert_eq!(output("last out\n", "", 1).detail(), "last out");
        // Python picks stderr when it is non-empty even if it is whitespace,
        // then falls back to the exit code.
        assert_eq!(output("last out\n", "  \n", 1).detail(), "exit 1");
        assert_eq!(output("", "", 3).detail(), "exit 3");
    }

    #[test]
    fn remote_detail_keeps_the_ssh_diagnostic_and_drops_git_boilerplate() {
        use std::os::unix::process::ExitStatusExt;

        let output = |stdout: &str, stderr: &str, code: i32| Output {
            status: ExitStatus::from_raw(code << 8),
            stdout: stdout.to_owned(),
            stderr: stderr.to_owned(),
        };
        let boilerplate = "\nfatal: Could not read from remote repository.\n\nPlease make sure you have the correct access rights\nand the repository exists.\n";

        let publickey = output(
            "",
            &format!("git@github.com: Permission denied (publickey).{boilerplate}"),
            128,
        );
        assert_eq!(
            publickey.remote_detail(),
            "git@github.com: Permission denied (publickey)."
        );
        assert!(publickey.is_ssh_auth_failure());

        let missing_agent = output(
            "",
            &format!("ssh: Could not open a connection to your authentication agent.{boilerplate}"),
            128,
        );
        assert_eq!(
            missing_agent.remote_detail(),
            "ssh: Could not open a connection to your authentication agent."
        );
        assert!(missing_agent.is_ssh_auth_failure());

        for line in [
            "sign_and_send_pubkey: signing failed for ED25519 key: agent refused operation",
            "The agent has no identities.",
            "Too many authentication failures",
        ] {
            let failure = output("", line, 128);
            assert_eq!(failure.remote_detail(), line);
            assert!(failure.is_ssh_auth_failure(), "{line}");
        }

        let dns = output(
            "To github.com:owner/repo.git\n ! [rejected] feat/thing -> feat/thing (fetch first)\n",
            "error: failed to push some refs to 'github.com:owner/repo.git'\n",
            1,
        );
        assert_eq!(
            dns.remote_detail(),
            "error: failed to push some refs to 'github.com:owner/repo.git'"
        );
        assert!(!dns.is_ssh_auth_failure());

        let connection = output(
            "",
            &format!("ssh: connect to host github.com port 22: Connection refused{boilerplate}"),
            128,
        );
        assert_eq!(
            connection.remote_detail(),
            "ssh: connect to host github.com port 22: Connection refused"
        );
        assert!(!connection.is_ssh_auth_failure());

        let only_boilerplate = output(
            "",
            "Please make sure you have the correct access rights\nand the repository exists.\n",
            1,
        );
        assert_eq!(
            only_boilerplate.remote_detail(),
            "and the repository exists."
        );
        assert!(!only_boilerplate.is_ssh_auth_failure());
    }
}
