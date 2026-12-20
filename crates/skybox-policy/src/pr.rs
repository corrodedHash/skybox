//! Pull-request edit policy: the number and the "at least one field" rule.
//!
//! Provenance (whether this PR may be edited at all) lives in the bridge,
//! because it reads human-owned state; base validation needs `git` probes and
//! is therefore split between this pure part and the bridge.

use serde_json::Value;

use crate::{Refusal, MAX_ISSUE_NUMBER};

/// `number` is required and must be a positive JSON integer.
pub fn parse_pr_number(value: &Value) -> Result<u64, Refusal> {
    match value.as_u64() {
        Some(0) | None => Err(Refusal::refused("number must be a positive integer")),
        Some(number) if number > MAX_ISSUE_NUMBER => Err(Refusal::refused(format!(
            "number must be an integer between 1 and {MAX_ISSUE_NUMBER}"
        ))),
        Some(number) => Ok(number),
    }
}

/// An edit with no fields would run `gh pr edit` with nothing to change.
pub fn require_edit_field(title: bool, body: bool, base: bool) -> Result<(), Refusal> {
    if title || body || base {
        Ok(())
    } else {
        Err(Refusal::refused(
            "edit_pr requires at least one of title, body or base",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn number_is_a_positive_integer_within_range() {
        assert_eq!(parse_pr_number(&json!(1)).unwrap(), 1);
        assert_eq!(parse_pr_number(&json!(1234)).unwrap(), 1234);
        assert_eq!(
            parse_pr_number(&json!(MAX_ISSUE_NUMBER)).unwrap(),
            MAX_ISSUE_NUMBER
        );
        for value in [json!(0), json!(-1), json!(1.5), json!("7"), json!(null)] {
            assert_eq!(
                parse_pr_number(&value).unwrap_err().message,
                "number must be a positive integer"
            );
        }
        assert_eq!(
            parse_pr_number(&json!(MAX_ISSUE_NUMBER + 1))
                .unwrap_err()
                .message,
            format!("number must be an integer between 1 and {MAX_ISSUE_NUMBER}")
        );
    }

    #[test]
    fn an_edit_must_change_something() {
        assert!(require_edit_field(true, false, false).is_ok());
        assert!(require_edit_field(false, true, false).is_ok());
        assert!(require_edit_field(false, false, true).is_ok());
        assert_eq!(
            require_edit_field(false, false, false).unwrap_err().message,
            "edit_pr requires at least one of title, body or base"
        );
    }
}
