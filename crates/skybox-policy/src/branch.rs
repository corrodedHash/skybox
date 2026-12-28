//! Branch policy: the lexical half. `git check-ref-format --branch` is run by
//! the bridge (it spawns a process), and its result is passed to
//! [`validate_branch_with_ref_check`].

use crate::Refusal;
use crate::MAX_BRANCH;
use skybox_types::BRANCH_PREFIXES;

/// `^[A-Za-z0-9._/-]+$`: a branch that cannot carry an option or a shell word
/// into a later command.
fn is_safe_branch_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'/' | b'-')
}

/// The pure predicate behind [`validate_branch`].
pub fn branch_name_is_safe(branch: &str) -> bool {
    0 < branch.chars().count()
        && branch.chars().count() <= MAX_BRANCH
        && !branch.starts_with('-')
        && !branch.starts_with('/')
        && !branch.ends_with('/')
        && branch.bytes().all(is_safe_branch_byte)
        && !branch.contains("..")
        && !branch.contains("@{")
}

/// Validate a branch without the `git check-ref-format` step.
pub fn validate_branch(branch: &str, base: &str) -> Result<(), Refusal> {
    validate_branch_checks(branch, base, None)
}

/// Validate a branch's lexical and `git check-ref-format` syntax, without the
/// base or agent-prefix rules. Remote probes use this before resolving a grant.
pub fn validate_branch_syntax(branch: &str, ref_format_ok: bool) -> Result<(), Refusal> {
    check_branch_name(branch, Some(ref_format_ok))
}

/// Validate a branch, including the bridge's `git check-ref-format --branch`
/// result. `ref_format_ok == false` keeps the Python message.
pub fn validate_branch_with_ref_check(
    branch: &str,
    base: &str,
    ref_format_ok: bool,
) -> Result<(), Refusal> {
    validate_branch_checks(branch, base, Some(ref_format_ok))
}

fn check_branch_name(branch: &str, ref_format_ok: Option<bool>) -> Result<(), Refusal> {
    if branch.chars().count() > MAX_BRANCH {
        return Err(Refusal::refused("branch is too long"));
    }
    if !branch_name_is_safe(branch) || ref_format_ok == Some(false) {
        return Err(invalid_branch(branch));
    }
    Ok(())
}

fn validate_branch_checks(
    branch: &str,
    base: &str,
    ref_format_ok: Option<bool>,
) -> Result<(), Refusal> {
    check_branch_name(branch, ref_format_ok)?;
    if branch == base {
        return Err(Refusal::refused(
            "refusing to open a PR from the default branch",
        ));
    }
    if !BRANCH_PREFIXES
        .iter()
        .any(|prefix| branch.starts_with(prefix))
    {
        let allowed = BRANCH_PREFIXES.join(", ");
        return Err(Refusal::refused(format!(
            "branch must start with one of: {allowed}"
        )));
    }
    Ok(())
}

fn invalid_branch(branch: &str) -> Refusal {
    // Python uses `!r`; `{:?}` keeps the same intent (safe escaping) with
    // double quotes instead of single quotes.
    Refusal::refused(format!("invalid branch name: {branch:?}"))
}

/// Validate the head of a PR the human explicitly granted.
///
/// The agent-prefix convention exists so branches the *agent* creates are
/// named for review. A granted PR already has a human-chosen branch and an
/// open PR, so the prefix no longer applies. The default branch is still
/// refused: appending to it is a merge, not a PR update.
pub fn validate_granted_branch(
    branch: &str,
    base: &str,
    default_branch: &str,
    ref_format_ok: bool,
) -> Result<(), Refusal> {
    check_branch_name(branch, Some(ref_format_ok))?;
    if branch == base {
        return Err(Refusal::refused(
            "a pull request cannot target its own branch",
        ));
    }
    if branch == default_branch {
        return Err(Refusal::refused("refusing to push to the default branch"));
    }
    Ok(())
}

/// Validate a pull-request base without the `git check-ref-format` step.
///
/// Unlike the head branch, an explicit base is never pushed: it only has to
/// exist on the recorded remote. The default branch is therefore allowed and
/// the head-branch prefix convention does not apply.
pub fn validate_base(base: &str, head: &str) -> Result<(), Refusal> {
    validate_base_checks(base, head, None)
}

/// Validate a pull-request base, including the bridge's
/// `git check-ref-format --branch` result.
pub fn validate_base_with_ref_check(
    base: &str,
    head: &str,
    ref_format_ok: bool,
) -> Result<(), Refusal> {
    validate_base_checks(base, head, Some(ref_format_ok))
}

fn validate_base_checks(
    base: &str,
    head: &str,
    ref_format_ok: Option<bool>,
) -> Result<(), Refusal> {
    if base.chars().count() > MAX_BRANCH {
        return Err(Refusal::refused("base branch is too long"));
    }
    if !branch_name_is_safe(base) || ref_format_ok == Some(false) {
        return Err(Refusal::refused(format!(
            "invalid base branch name: {base:?}"
        )));
    }
    if base == head {
        return Err(Refusal::refused(
            "a pull request cannot target its own branch",
        ));
    }
    Ok(())
}

/// The default branch from the bridge's git probes.
///
/// `symbolic_ref` is the stdout of
/// `git symbolic-ref --quiet --short refs/remotes/origin/HEAD` on success.
/// The fallback order is symbolic ref, `main`, `master`, `main`, as in the
/// Python bridge.
pub fn choose_default_branch(
    symbolic_ref: Option<&str>,
    has_main: bool,
    has_master: bool,
) -> String {
    if let Some(name) = symbolic_ref {
        let name = name.trim();
        let name = name.strip_prefix("origin/").unwrap_or(name);
        if branch_name_is_safe(name) {
            return name.to_owned();
        }
    }
    if has_main {
        return "main".to_owned();
    }
    if has_master {
        return "master".to_owned();
    }
    "main".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_every_allowed_prefix() {
        for prefix in BRANCH_PREFIXES {
            let branch = format!("{prefix}agent-capabilities");
            validate_branch(&branch, "main").unwrap_or_else(|err| panic!("{branch}: {err}"));
            validate_branch_with_ref_check(&branch, "main", true).unwrap();
        }
    }

    #[test]
    fn rejects_the_default_branch() {
        let refusal = validate_branch("main", "main").unwrap_err();
        assert_eq!(
            refusal.message,
            "refusing to open a PR from the default branch"
        );
    }

    #[test]
    fn rejects_an_unprefixed_branch() {
        let refusal = validate_branch("topic/thing", "main").unwrap_err();
        assert!(refusal
            .message
            .starts_with("branch must start with one of:"));
        assert!(refusal.message.contains("feat/"));
    }

    #[test]
    fn a_granted_branch_needs_no_agent_prefix() {
        validate_granted_branch("topic/thing", "main", "main", true).unwrap();
        validate_granted_branch("release-1.2", "main", "main", true).unwrap();
    }

    #[test]
    fn a_granted_branch_still_cannot_be_the_default_or_the_base() {
        assert_eq!(
            validate_granted_branch("main", "release", "main", true)
                .unwrap_err()
                .message,
            "refusing to push to the default branch"
        );
        assert_eq!(
            validate_granted_branch("topic/thing", "topic/thing", "main", true)
                .unwrap_err()
                .message,
            "a pull request cannot target its own branch"
        );
        assert!(validate_granted_branch("topic/thing", "main", "main", false).is_err());
    }

    #[test]
    fn rejects_option_like_and_malformed_names() {
        for branch in [
            "-feat/x",
            "/feat/x",
            "feat/x/",
            "feat/x..y",
            "feat/x@{y}",
            "feat/x y",
            "feat/x\ny",
            "feat/x\x7f",
            "feat/x;rm",
            "",
        ] {
            assert!(
                validate_branch(branch, "main").is_err(),
                "{branch:?} was accepted"
            );
        }
    }

    #[test]
    fn rejects_a_name_longer_than_the_limit() {
        let branch = format!("feat/{}", "a".repeat(MAX_BRANCH));
        let refusal = validate_branch(&branch, "main").unwrap_err();
        assert_eq!(refusal.message, "branch is too long");
        // Exactly at the limit is still fine.
        let branch = format!("feat/{}", "a".repeat(MAX_BRANCH - "feat/".len()));
        validate_branch(&branch, "main").unwrap();
    }

    #[test]
    fn uses_the_git_ref_check_result() {
        let refusal = validate_branch_with_ref_check("feat/ok", "main", false).unwrap_err();
        assert!(refusal.message.starts_with("invalid branch name:"));
        let refusal = validate_branch_syntax("feat/ok", false).unwrap_err();
        assert!(refusal.message.starts_with("invalid branch name:"));
        validate_branch_syntax("topic/no-prefix", true).unwrap();
    }

    #[test]
    fn a_base_may_be_the_default_or_any_safe_existing_name() {
        validate_base("main", "feat/child").unwrap();
        validate_base("develop", "feat/child").unwrap();
        validate_base("release/2.0", "fix/child").unwrap();
        validate_base_with_ref_check("feat/parent", "feat/child", true).unwrap();
    }

    #[test]
    fn a_base_cannot_be_the_head() {
        let refusal = validate_base("feat/same", "feat/same").unwrap_err();
        assert_eq!(
            refusal.message,
            "a pull request cannot target its own branch"
        );
    }

    #[test]
    fn a_base_is_a_safe_ref_but_has_no_prefix_rule() {
        for base in ["-main", "/main", "main/", "ma..in", "main@{x}", "ma in", ""] {
            assert!(
                validate_base(base, "feat/child").is_err(),
                "{base:?} was accepted"
            );
        }
        validate_base("main", "feat/child").unwrap();
        let refusal = validate_base_with_ref_check("feat/ok", "feat/child", false).unwrap_err();
        assert!(refusal.message.starts_with("invalid base branch name:"));
    }

    #[test]
    fn chooses_the_symbolic_default() {
        assert_eq!(
            choose_default_branch(Some("origin/develop\n"), true, true),
            "develop"
        );
        assert_eq!(
            choose_default_branch(Some("origin/main\n"), false, false),
            "main"
        );
    }

    #[test]
    fn falls_back_to_main_then_master() {
        assert_eq!(choose_default_branch(None, true, true), "main");
        assert_eq!(choose_default_branch(None, false, true), "master");
        assert_eq!(choose_default_branch(None, false, false), "main");
        // An unsafe or empty symbolic ref is ignored.
        assert_eq!(
            choose_default_branch(Some("origin/-bad\n"), false, true),
            "master"
        );
        assert_eq!(choose_default_branch(Some("  "), true, false), "main");
    }

    #[test]
    fn safety_allows_dots_inside_the_name() {
        assert!(branch_name_is_safe("feat/v1.2.3"));
        assert!(!branch_name_is_safe("feat/v1..2"));
        assert!(!branch_name_is_safe("feat/"));
        assert!(!branch_name_is_safe(""));
    }
}
