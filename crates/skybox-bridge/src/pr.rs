//! `open_pr` and `edit_pr`: provenance-gated PR creation, update and edits.

use std::path::Path;

use serde_json::{json, Value};
use skybox_egress::{EgressError, Output};
use skybox_policy::{
    branch_name_is_safe, check_title, is_pull_request_url, parse_pr_number, pull_request_number,
    require_edit_field, text_value, validate_base_with_ref_check, validate_branch_syntax,
    validate_branch_with_ref_check, validate_granted_branch, GithubSshRemote, OpenPrPlan, Refusal,
    UpdatePrPlan, MAX_BODY, MAX_BRANCH, MAX_TITLE,
};
use skybox_state::{PrRecord, PushRecord};

use crate::repo::validated_git_remote;
use crate::{
    git_out, reject_unknown, repo_argument, resolve_recorded, CapabilityError, Context,
    CHECK_REF_TIMEOUT,
};

pub(crate) fn open_pr(context: &Context, arguments: &Value) -> Result<Value, CapabilityError> {
    let Some(arguments) = arguments.as_object() else {
        return Err(Refusal::refused("arguments must be an object").into());
    };
    reject_unknown(arguments, &["repo", "branch", "base", "title", "body"])?;

    let repo = repo_argument(arguments)?;
    let branch = text_value(
        arguments.get("branch").unwrap_or(&Value::Null),
        "branch",
        MAX_BRANCH,
    )?;
    let requested_base = match arguments.get("base") {
        Some(value) => Some(text_value(value, "base", MAX_BRANCH)?),
        None => None,
    };
    let title = text_value(
        arguments.get("title").unwrap_or(&Value::Null),
        "title",
        MAX_TITLE,
    )?;
    let body = text_value(
        arguments.get("body").unwrap_or(&Value::Null),
        "body",
        MAX_BODY,
    )?;
    check_title(&title)?;

    let resolved = resolve_recorded(context, &repo)?;
    let git = validated_git_remote(&resolved)?;

    // Check for a working gh credential before the push, so a successful push
    // is not left without a pull request.
    match skybox_egress::auth_status() {
        Ok(output) if output.success() => {}
        Ok(_) => {
            return Err(Refusal::refused(
                "gh is not authenticated for github.com; run `gh auth login` as yourself",
            )
            .into());
        }
        Err(EgressError::GhMissing) => {
            return Err(Refusal::refused(
                "gh is not installed; install github-cli to use GitHub capabilities",
            )
            .into());
        }
        Err(err) => return Err(Refusal::refused(err.to_string()).into()),
    }

    // Fully validate the branch name before any remote probe uses it. The
    // agent-prefix rule is applied after a grant can exempt the branch.
    let ref_check = check_ref_format(&git.top, &branch)?;
    validate_branch_syntax(&branch, ref_check)?;

    let default = remote_default_branch(&git.top, &git.remote)?;
    if branch == default {
        return Err(Refusal::refused("refusing to push to the default branch").into());
    }

    // Serialize the authoritative probe, validation, push and record writes for
    // this branch. Without provenance state only a brand-new branch can work.
    let _push_lock = match context.provenance.as_ref() {
        Some(state) => Some(
            state
                .lock_push(&git.remote.owner, &git.remote.repo, &branch)
                .map_err(|err| CapabilityError::internal("state", err.to_string()))?,
        ),
        None => None,
    };

    let listing = skybox_egress::ls_remote_branch_at(&git.top, &git.remote, &branch)
        .map_err(|err| CapabilityError::Refused(Refusal::refused(err.to_string())))?;
    if !listing.success() {
        return Err(remote_failure(&listing, "could not read the remote").into());
    }
    let remote_sha = remote_head(&listing, &branch);
    let recorded_push = context
        .provenance
        .as_ref()
        .and_then(|state| state.read_push(&git.remote.owner, &git.remote.repo, &branch));
    let ownership = branch_ownership(
        context,
        &git.remote,
        &branch,
        remote_sha.as_deref(),
        recorded_push.as_ref(),
        requested_base.as_deref(),
    )?;
    let grant = ownership.grant();

    let base = match &requested_base {
        Some(base) => {
            if let Some(grant) = grant {
                if grant.base != *base {
                    return Err(Refusal::refused(format!(
                        "the granted pull request targets {}; pass base {}",
                        grant.base, grant.base
                    ))
                    .into());
                }
            }
            let ref_check = check_ref_format(&git.top, base)?;
            validate_base_with_ref_check(base, &branch, ref_check)?;
            base.clone()
        }
        None => match grant {
            Some(grant) => {
                validate_base_with_ref_check(&grant.base, &branch, true)?;
                grant.base.clone()
            }
            None => default.clone(),
        },
    };
    if grant.is_some() {
        validate_granted_branch(&branch, &base, &default, true)?;
    } else {
        validate_branch_with_ref_check(&branch, &base, true)?;
    }

    let commit = git_out(
        &git.top,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/heads/{branch}^{{commit}}"),
        ],
    )?;
    let plan = OpenPrPlan {
        source_root: resolved.source_root,
        source: resolved.source,
        top: git.top,
        remote: git.remote,
        branch,
        base,
        commit,
        title,
        body,
    };

    // A base is only a target: it is never pushed. Explicit bases (and a base
    // derived from a granted PR) must already exist on the recorded remote.
    if requested_base.is_some() || grant.is_some() {
        let listing = skybox_egress::ls_remote_branch(&plan, &plan.base)
            .map_err(|err| CapabilityError::Refused(Refusal::refused(err.to_string())))?;
        if !listing.success() {
            return Err(remote_failure(&listing, "could not read the remote").into());
        }
        if remote_head(&listing, &plan.base).is_none() {
            return Err(Refusal::refused(format!(
                "base branch does not exist on the remote: {}",
                plan.base
            ))
            .into());
        }
    }

    let is_granted = matches!(ownership, Ownership::Granted(_));
    let bridge_owned = ownership.is_bridge_owned();
    let mut pushed = false;
    match ownership {
        Ownership::New => {
            push(&plan)?;
            pushed = true;
        }
        Ownership::Owned => {
            if remote_sha.as_deref() != Some(plan.commit.as_str()) {
                push(&plan)?;
                pushed = true;
            }
        }
        Ownership::Granted(grant) => {
            if remote_sha.as_deref() != Some(plan.commit.as_str()) {
                let still_allowed = context.provenance.as_ref().is_some_and(|state| {
                    state.is_allowed(&plan.remote.owner, &plan.remote.repo, grant.number)
                });
                if !still_allowed {
                    return Err(Refusal::refused(format!(
                        "the grant for pull request #{} was revoked",
                        grant.number
                    ))
                    .into());
                }
                push(&plan)?;
                pushed = true;
            }
        }
        Ownership::Unowned => {
            let state = if remote_sha.as_deref() == Some(plan.commit.as_str()) {
                "branch already exists on the remote and was not pushed by the bridge; \
                 push a new branch or ask the human to grant its pull request with `skybox allow-pr`"
            } else {
                "branch already exists on the remote at a different commit and was not \
                 pushed by the bridge; push a new branch or ask the human to grant its \
                 pull request with `skybox allow-pr`"
            };
            return Err(Refusal::refused(state).into());
        }
    }

    if pushed && bridge_owned {
        record_push(context, &plan);
    }

    if let Ok(existing) = skybox_egress::pr_list(&plan) {
        if existing.success() {
            let rows: Value =
                serde_json::from_str(&existing.stdout).unwrap_or_else(|_| Value::Array(Vec::new()));
            if let Some(url) = rows
                .get(0)
                .and_then(|row| row.get("url"))
                .and_then(Value::as_str)
            {
                if is_pull_request_url(url) {
                    if bridge_owned {
                        record_pr(context, &plan, url);
                    }
                    return Ok(json!({"url": url}));
                }
            }
        }
    }

    // A granted branch already has its PR. If it is no longer open (a race, or
    // it was closed between the grant probe and here), do not create a second
    // PR from the human's branch.
    if is_granted {
        return Err(Refusal::refused(
            "the granted pull request is not open; reopen it or grant another PR",
        )
        .into());
    }

    let created = skybox_egress::pr_create(&plan)
        .map_err(|err| CapabilityError::Refused(Refusal::refused(err.to_string())))?;
    if !created.success() {
        return Err(Refusal::refused(format!("gh pr create failed: {}", created.detail())).into());
    }
    let combined = format!("{}\n{}", created.stdout, created.stderr);
    let url = combined
        .lines()
        .rev()
        .find_map(skybox_policy::find_pull_request_url);
    match url {
        Some(url) => {
            record_pr(context, &plan, &url);
            Ok(json!({"url": url}))
        }
        None => Err(Refusal::refused("gh pr create did not print a pull-request URL").into()),
    }
}

pub(crate) fn edit_pr(context: &Context, arguments: &Value) -> Result<Value, CapabilityError> {
    let Some(arguments) = arguments.as_object() else {
        return Err(Refusal::refused("arguments must be an object").into());
    };
    reject_unknown(arguments, &["repo", "number", "title", "body", "base"])?;

    let repo = repo_argument(arguments)?;
    let number = parse_pr_number(arguments.get("number").unwrap_or(&Value::Null))?;
    let title = match arguments.get("title") {
        Some(value) => {
            let title = text_value(value, "title", MAX_TITLE)?;
            check_title(&title)?;
            Some(title)
        }
        None => None,
    };
    let body = match arguments.get("body") {
        Some(value) => Some(text_value(value, "body", MAX_BODY)?),
        None => None,
    };
    let base = match arguments.get("base") {
        Some(value) => Some(text_value(value, "base", MAX_BRANCH)?),
        None => None,
    };
    require_edit_field(title.is_some(), body.is_some(), base.is_some())?;
    let Some(state) = context.provenance.as_ref() else {
        return Err(Refusal::refused(
            "the capability provenance state is unavailable; restart `skybox --bridge`",
        )
        .into());
    };

    let resolved = resolve_recorded(context, &repo)?;
    let git = validated_git_remote(&resolved)?;

    // Provenance: a PR the bridge opened, or one the human explicitly granted.
    // The repository comes from the recorded remote, so a grant cannot be
    // pointed at another repository.
    let record = state.read_pr(&git.remote.owner, &git.remote.repo, number);
    let allowed = state.is_allowed(&git.remote.owner, &git.remote.repo, number);
    if record.is_none() && !allowed {
        return Err(Refusal::refused(format!(
            "pull request #{number} was not opened by the bridge; the human can allow it \
             with `skybox allow-pr {number}`"
        ))
        .into());
    }

    let viewed = skybox_egress::pr_view(&git.remote, number)
        .map_err(|err| CapabilityError::Refused(Refusal::refused(err.to_string())))?;
    if !viewed.success() {
        return Err(Refusal::refused(format!("gh pr view failed: {}", viewed.detail())).into());
    }
    let info: Value = serde_json::from_str(&viewed.stdout)
        .map_err(|_| Refusal::refused("gh pr view did not return JSON"))?;
    let Some(info) = info.as_object() else {
        return Err(Refusal::refused("gh pr view did not return a JSON object").into());
    };
    if info.get("number").and_then(Value::as_u64) != Some(number) {
        return Err(Refusal::refused("gh pr view returned a different pull request").into());
    }
    let state_name = info
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if state_name != "OPEN" {
        return Err(Refusal::refused("pull request is not open").into());
    }
    match info.get("isCrossRepository").and_then(Value::as_bool) {
        Some(true) => {
            return Err(Refusal::refused(
                "pull request comes from a fork; the bridge only edits same-repository pull requests",
            )
            .into());
        }
        Some(false) => {}
        None => {
            return Err(Refusal::refused(
                "gh pr view did not report whether the pull request is from a fork",
            )
            .into());
        }
    }
    let head = info
        .get("headRefName")
        .and_then(Value::as_str)
        .ok_or_else(|| Refusal::refused("gh pr view did not return a head branch"))?
        .to_owned();
    let url = info
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| Refusal::refused("gh pr view did not return a URL"))?;
    if !is_pull_request_url(url) {
        return Err(Refusal::refused("gh pr view returned an invalid pull-request URL").into());
    }
    if let Some(record) = &record {
        if record.head != head {
            return Err(Refusal::refused(
                "the pull request head changed since the bridge opened it",
            )
            .into());
        }
    }

    if let Some(base) = &base {
        let ref_check = check_ref_format(&git.top, base)?;
        validate_base_with_ref_check(base, &head, ref_check)?;
        let listing = skybox_egress::ls_remote_branch_at(&git.top, &git.remote, base)
            .map_err(|err| CapabilityError::Refused(Refusal::refused(err.to_string())))?;
        if !listing.success() {
            return Err(remote_failure(&listing, "could not read the remote").into());
        }
        if remote_head(&listing, base).is_none() {
            return Err(Refusal::refused(format!(
                "base branch does not exist on the remote: {base}"
            ))
            .into());
        }
    }

    let plan = UpdatePrPlan {
        remote: git.remote,
        number,
        title,
        body,
        base,
    };
    let edited = skybox_egress::pr_edit(&plan)
        .map_err(|err| CapabilityError::Refused(Refusal::refused(err.to_string())))?;
    if !edited.success() {
        return Err(Refusal::refused(format!("gh pr edit failed: {}", edited.detail())).into());
    }
    Ok(json!({"number": number, "url": url}))
}

fn check_ref_format(top: &Path, branch: &str) -> Result<bool, CapabilityError> {
    match skybox_egress::git(
        top,
        &["check-ref-format", "--branch", branch],
        None,
        CHECK_REF_TIMEOUT,
    ) {
        Ok(output) => Ok(output.success()),
        Err(err) => Err(Refusal::refused(err.to_string()).into()),
    }
}

fn push(plan: &OpenPrPlan) -> Result<(), CapabilityError> {
    let output = skybox_egress::push(plan)
        .map_err(|err| CapabilityError::Refused(Refusal::refused(err.to_string())))?;
    if !output.success() {
        return Err(remote_failure(&output, "git push failed").into());
    }
    Ok(())
}

/// Format a failed Git remote command for the agent. SSH authentication
/// failures need a host-side key fix; other failures keep their context plus
/// the meaningful Git diagnostic instead of trailing access boilerplate.
fn remote_failure(output: &Output, context: &str) -> Refusal {
    let detail = output.remote_detail();
    if output.is_ssh_auth_failure() {
        Refusal::refused(format!(
            "SSH authentication to github.com failed: {detail}; ensure your SSH key is loaded in the host ssh-agent (for example, run `ssh-add` on the host) and retry"
        ))
    } else {
        Refusal::refused(format!("{context}: {detail}"))
    }
}

/// The SHA of `branch` in a `git ls-remote --heads` listing, if present.
fn remote_head(listing: &Output, branch: &str) -> Option<String> {
    let reference = format!("refs/heads/{branch}");
    listing.stdout.lines().find_map(|line| {
        let (sha, name) = line.split_once('\t')?;
        (name == reference).then(|| sha.trim().to_owned())
    })
}

/// An open PR whose head is the requested branch and whose number the human
/// granted.
#[derive(Clone, Debug, PartialEq, Eq)]
struct GrantedPr {
    number: u64,
    base: String,
}

enum Ownership {
    New,
    Owned,
    Granted(GrantedPr),
    Unowned,
}

impl Ownership {
    fn is_bridge_owned(&self) -> bool {
        matches!(self, Self::New | Self::Owned)
    }

    fn grant(&self) -> Option<&GrantedPr> {
        match self {
            Self::Granted(grant) => Some(grant),
            _ => None,
        }
    }
}

fn branch_ownership(
    context: &Context,
    remote: &GithubSshRemote,
    branch: &str,
    remote_sha: Option<&str>,
    recorded_push: Option<&PushRecord>,
    requested_base: Option<&str>,
) -> Result<Ownership, CapabilityError> {
    let Some(remote_sha) = remote_sha else {
        return Ok(Ownership::New);
    };
    if recorded_push.is_some_and(|record| record.sha == remote_sha) {
        return Ok(Ownership::Owned);
    }
    Ok(match granted_pr(context, remote, branch, requested_base)? {
        Some(grant) => Ownership::Granted(grant),
        None => Ownership::Unowned,
    })
}

/// Resolve a branch to an open PR whose number the human granted.
fn granted_pr(
    context: &Context,
    remote: &GithubSshRemote,
    branch: &str,
    requested_base: Option<&str>,
) -> Result<Option<GrantedPr>, CapabilityError> {
    let Some(state) = context.provenance.as_ref() else {
        return Ok(None);
    };
    let output = skybox_egress::pr_list_head(remote, branch)
        .map_err(|err| CapabilityError::Refused(Refusal::refused(err.to_string())))?;
    if !output.success() {
        return Err(Refusal::refused(format!(
            "could not read the pull requests for this branch: {}",
            output.detail()
        ))
        .into());
    }
    let rows: Value = serde_json::from_str(&output.stdout)
        .map_err(|_| Refusal::refused("gh pr list did not return JSON"))?;
    let Some(rows) = rows.as_array() else {
        return Err(Refusal::refused("gh pr list did not return a JSON array").into());
    };
    let mut granted = Vec::new();
    for row in rows {
        let (Some(number), Some(base), Some(head)) = (
            row.get("number").and_then(Value::as_u64),
            row.get("baseRefName").and_then(Value::as_str),
            row.get("headRefName").and_then(Value::as_str),
        ) else {
            continue;
        };
        if head != branch {
            continue;
        }
        if row.get("isCrossRepository").and_then(Value::as_bool) != Some(false) {
            continue;
        }
        if state.is_allowed(&remote.owner, &remote.repo, number) {
            granted.push(GrantedPr {
                number,
                base: base.to_owned(),
            });
        }
    }
    if granted.is_empty() {
        return Ok(None);
    }

    if let Some(requested) = requested_base {
        if let Some(pr) = granted.iter().find(|pr| pr.base.as_str() == requested) {
            return Ok(Some(pr.clone()));
        }
        let bases = granted
            .iter()
            .map(|pr| pr.base.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(Refusal::refused(format!(
            "the granted pull request targets {bases}; pass one of those as base"
        ))
        .into());
    }

    let mut bases: Vec<&str> = granted.iter().map(|pr| pr.base.as_str()).collect();
    bases.sort_unstable();
    bases.dedup();
    if bases.len() == 1 {
        Ok(Some(granted.remove(0)))
    } else {
        Err(Refusal::refused(format!(
            "several granted pull requests for this branch target different bases ({}); pass base",
            bases.join(", ")
        ))
        .into())
    }
}

/// Remember the commit the bridge pushed for this branch. A failed write fails
/// safe: the next update sees a stale record and refuses rather than rewriting
/// an unproven branch.
fn record_push(context: &Context, plan: &OpenPrPlan) {
    let Some(state) = context.provenance.as_ref() else {
        return;
    };
    let record = PushRecord {
        owner: plan.remote.owner.clone(),
        repo: plan.remote.repo.clone(),
        branch: plan.branch.clone(),
        sha: plan.commit.clone(),
    };
    let _ = state.write_push(&record);
}

/// Record the PR the bridge created or found, so `edit_pr` can recognize it.
fn record_pr(context: &Context, plan: &OpenPrPlan, url: &str) {
    let Some(state) = context.provenance.as_ref() else {
        return;
    };
    let Some(number) = pull_request_number(url) else {
        return;
    };
    let record = PrRecord {
        owner: plan.remote.owner.clone(),
        repo: plan.remote.repo.clone(),
        number,
        head: plan.branch.clone(),
    };
    let _ = state.write_pr(&record);
}

/// The remote's default branch, from `git ls-remote --symref <remote> HEAD`.
/// The local `origin/HEAD` is inside the export and therefore agent-writable;
/// "never push the default branch" needs the remote's answer.
fn remote_default_branch(top: &Path, remote: &GithubSshRemote) -> Result<String, Refusal> {
    let output = skybox_egress::ls_remote_default(top, remote)
        .map_err(|err| Refusal::refused(err.to_string()))?;
    if !output.success() {
        return Err(remote_failure(&output, "could not read the remote"));
    }
    output
        .stdout
        .lines()
        .find_map(|line| {
            let rest = line.strip_prefix("ref: refs/heads/")?;
            let (name, target) = rest.split_once('\t')?;
            (target.trim() == "HEAD" && branch_name_is_safe(name)).then(|| name.to_owned())
        })
        .ok_or_else(|| Refusal::refused("could not determine the remote default branch"))
}
