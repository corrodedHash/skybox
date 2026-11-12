//! Issue read/create plans and their request validation.
//!
//! Issues are read from and created in the remote recorded when `skybox`
//! exported the project. That is the same remote `open_pr` uses, so editing
//! `.git/config` cannot redirect an issue to another repository.

use serde_json::Value;

use crate::remote::GithubSshRemote;
use crate::{Refusal, DEFAULT_ISSUE_LIMIT, MAX_ISSUE_LIMIT};

/// The `gh issue list --state` value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueState {
    Open,
    Closed,
    All,
}

impl IssueState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::All => "all",
        }
    }
}

/// Everything `list_issues` needs after the policy checks passed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueListPlan {
    pub remote: GithubSshRemote,
    pub state: IssueState,
    pub limit: u64,
}

/// Everything `get_issue` needs after the policy checks passed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GetIssuePlan {
    pub remote: GithubSshRemote,
    pub number: u64,
}

/// Everything `create_issue` needs after the policy checks passed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateIssuePlan {
    pub remote: GithubSshRemote,
    pub title: String,
    pub body: String,
}

/// `state` is optional and defaults to `open`.
pub fn parse_issue_state(value: Option<&Value>) -> Result<IssueState, Refusal> {
    match value {
        None => Ok(IssueState::Open),
        Some(value) => match value.as_str() {
            Some("open") => Ok(IssueState::Open),
            Some("closed") => Ok(IssueState::Closed),
            Some("all") => Ok(IssueState::All),
            _ => Err(Refusal::refused("state must be open, closed or all")),
        },
    }
}

/// `limit` is optional and defaults to 30; it must be a JSON integer.
pub fn parse_issue_limit(value: Option<&Value>) -> Result<u64, Refusal> {
    match value {
        None => Ok(DEFAULT_ISSUE_LIMIT),
        Some(value) => match value.as_u64() {
            Some(limit) if (1..=MAX_ISSUE_LIMIT).contains(&limit) => Ok(limit),
            _ => Err(Refusal::refused(format!(
                "limit must be an integer between 1 and {MAX_ISSUE_LIMIT}"
            ))),
        },
    }
}

/// `number` is required and must be a positive JSON integer.
pub fn parse_issue_number(value: &Value) -> Result<u64, Refusal> {
    match value.as_u64() {
        Some(number) if number >= 1 => Ok(number),
        _ => Err(Refusal::refused("number must be a positive integer")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn state_defaults_to_open_and_accepts_the_three_values() {
        assert_eq!(parse_issue_state(None).unwrap(), IssueState::Open);
        assert_eq!(
            parse_issue_state(Some(&json!("open"))).unwrap(),
            IssueState::Open
        );
        assert_eq!(
            parse_issue_state(Some(&json!("closed"))).unwrap(),
            IssueState::Closed
        );
        assert_eq!(
            parse_issue_state(Some(&json!("all"))).unwrap(),
            IssueState::All
        );
        for value in [json!("OPEN"), json!("merged"), json!(1)] {
            assert_eq!(
                parse_issue_state(Some(&value)).unwrap_err().message,
                "state must be open, closed or all"
            );
        }
    }

    #[test]
    fn limit_is_an_integer_in_range() {
        assert_eq!(parse_issue_limit(None).unwrap(), DEFAULT_ISSUE_LIMIT);
        assert_eq!(parse_issue_limit(Some(&json!(1))).unwrap(), 1);
        assert_eq!(
            parse_issue_limit(Some(&json!(MAX_ISSUE_LIMIT))).unwrap(),
            MAX_ISSUE_LIMIT
        );
        for value in [
            json!(0),
            json!(MAX_ISSUE_LIMIT + 1),
            json!(-1),
            json!(1.5),
            json!("10"),
            json!(null),
        ] {
            assert_eq!(
                parse_issue_limit(Some(&value)).unwrap_err().message,
                format!("limit must be an integer between 1 and {MAX_ISSUE_LIMIT}")
            );
        }
    }

    #[test]
    fn issue_number_is_a_positive_integer() {
        assert_eq!(parse_issue_number(&json!(1)).unwrap(), 1);
        assert_eq!(parse_issue_number(&json!(42)).unwrap(), 42);
        for value in [json!(0), json!(-1), json!(1.5), json!("7"), json!(null)] {
            assert_eq!(
                parse_issue_number(&value).unwrap_err().message,
                "number must be a positive integer"
            );
        }
    }
}
