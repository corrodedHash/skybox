//! Bounds for untrusted strings and the pull-request URL check.

use serde_json::Value;

use crate::Refusal;

/// Bound a string in bytes, as the Python `_text_value` did.
pub fn check_text(value: &str, name: &str, limit: usize) -> Result<(), Refusal> {
    if value.contains('\0') {
        return Err(Refusal::refused(format!("{name} contains a NUL byte")));
    }
    if value.len() > limit {
        return Err(Refusal::refused(format!(
            "{name} is longer than {limit} bytes"
        )));
    }
    Ok(())
}

/// Extract a bounded string from a JSON argument.
pub fn text_value(value: &Value, name: &str, limit: usize) -> Result<String, Refusal> {
    let Some(value) = value.as_str() else {
        return Err(Refusal::refused(format!("{name} must be a string")));
    };
    check_text(value, name, limit)?;
    Ok(value.to_owned())
}

/// A title is one non-blank line: it is interpolated into an argv element and
/// written to the PR.
pub fn check_title(title: &str) -> Result<(), Refusal> {
    if title.trim().is_empty() {
        return Err(Refusal::refused("title must not be empty"));
    }
    if title.contains('\n') || title.contains('\r') {
        return Err(Refusal::refused("title must be a single line"));
    }
    Ok(())
}

const PULL_URL_PREFIX: &str = "https://github.com/";

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-')
}

/// Where the regex
/// `https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/<kind>/[0-9]+`
/// would end, starting at the beginning of `candidate`.
///
/// Like the regex, this accepts a prefix of a longer string: a trailing `:`
/// or word character after the digits is outside the match.
fn github_item_url_end(candidate: &str, kind: &str) -> Option<usize> {
    let rest = candidate.strip_prefix(PULL_URL_PREFIX)?;
    let bytes = rest.as_bytes();
    let mut index = 0;
    for _ in 0..2 {
        let start = index;
        while index < bytes.len() && is_name_byte(bytes[index]) {
            index += 1;
        }
        if index == start || bytes.get(index) != Some(&b'/') {
            return None;
        }
        index += 1;
    }
    let marker = format!("{kind}/");
    if !rest[index..].starts_with(&marker) {
        return None;
    }
    index += marker.len();
    let digits = index;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    if index == digits {
        return None;
    }
    Some(PULL_URL_PREFIX.len() + index)
}

fn pull_request_url_end(candidate: &str) -> Option<usize> {
    github_item_url_end(candidate, "pull")
}

fn issue_url_end(candidate: &str) -> Option<usize> {
    github_item_url_end(candidate, "issues")
}

fn find_url(text: &str, end: fn(&str) -> Option<usize>) -> Option<String> {
    for line in text.lines() {
        let mut from = 0;
        while let Some(offset) = line[from..].find(PULL_URL_PREFIX) {
            let start = from + offset;
            if let Some(end) = end(&line[start..]) {
                return Some(line[start..start + end].to_owned());
            }
            from = start + 1;
        }
    }
    None
}

/// The full-match equivalent of
/// `https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/pull/[0-9]+`.
pub fn is_pull_request_url(url: &str) -> bool {
    pull_request_url_end(url) == Some(url.len())
}

/// The number at the end of a valid pull-request URL.
pub fn pull_request_number(url: &str) -> Option<u64> {
    if !is_pull_request_url(url) {
        return None;
    }
    url.rsplit('/').next()?.parse().ok()
}

/// The full-match equivalent of
/// `https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/issues/[0-9]+`.
pub fn is_issue_url(url: &str) -> bool {
    issue_url_end(url) == Some(url.len())
}

/// Find the first pull-request URL in `text`, the way `PULL_URL_RE.search`
/// does over a `gh` output line.
pub fn find_pull_request_url(text: &str) -> Option<String> {
    find_url(text, pull_request_url_end)
}

/// Find the first issue URL in `gh issue create` output.
pub fn find_issue_url(text: &str) -> Option<String> {
    find_url(text, issue_url_end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MAX_TITLE;
    use serde_json::json;

    #[test]
    fn bounds_json_strings() {
        assert_eq!(
            text_value(&json!(7), "repo", 10).unwrap_err().message,
            "repo must be a string"
        );
        assert_eq!(
            text_value(&json!("a\0b"), "repo", 10).unwrap_err().message,
            "repo contains a NUL byte"
        );
        assert_eq!(
            text_value(&json!("abcdefghijk"), "repo", 10)
                .unwrap_err()
                .message,
            "repo is longer than 10 bytes"
        );
        assert_eq!(text_value(&json!("ok"), "repo", 10).unwrap(), "ok");
    }

    #[test]
    fn bounds_by_utf8_bytes_not_characters() {
        // Three two-byte characters: six bytes, three chars.
        assert!(check_text("ééé", "title", 5).is_err());
        assert!(check_text("ééé", "title", 6).is_ok());
    }

    #[test]
    fn title_is_one_non_blank_line() {
        assert_eq!(
            check_title("   ").unwrap_err().message,
            "title must not be empty"
        );
        assert_eq!(
            check_title("a\nb").unwrap_err().message,
            "title must be a single line"
        );
        assert_eq!(
            check_title("a\rb").unwrap_err().message,
            "title must be a single line"
        );
        check_title("A normal title").unwrap();
        check_title(&"a".repeat(MAX_TITLE)).unwrap();
    }

    #[test]
    fn recognises_pull_request_urls() {
        assert!(is_pull_request_url("https://github.com/owner/repo/pull/7"));
        assert!(is_pull_request_url(
            "https://github.com/o.w-n_er/r.e-p_o/pull/123"
        ));
        for url in [
            "http://github.com/owner/repo/pull/7",
            "https://github.com/owner/repo/pull/",
            "https://github.com/owner/repo/pull/7/files",
            "https://github.com/owner/repo/issues/7",
            "https://github.com/owner/repo/pull/7e",
            "https://gitlab.com/owner/repo/pull/7",
        ] {
            assert!(!is_pull_request_url(url), "{url} was accepted");
        }
    }

    #[test]
    fn reads_the_number_from_a_pull_request_url() {
        assert_eq!(
            pull_request_number("https://github.com/owner/repo/pull/7"),
            Some(7)
        );
        assert_eq!(
            pull_request_number("https://github.com/owner/repo/pull/7/files"),
            None
        );
        assert_eq!(
            pull_request_number("https://github.com/owner/repo/issues/7"),
            None
        );
    }

    #[test]
    fn recognises_issue_urls() {
        assert!(is_issue_url("https://github.com/owner/repo/issues/7"));
        for url in [
            "http://github.com/owner/repo/issues/7",
            "https://github.com/owner/repo/issues/",
            "https://github.com/owner/repo/issues/7/comments",
            "https://github.com/owner/repo/pull/7",
            "https://github.com/owner/repo/issues/7e",
            "https://gitlab.com/owner/repo/issues/7",
        ] {
            assert!(!is_issue_url(url), "{url} was accepted");
        }
    }

    #[test]
    fn finds_a_url_inside_gh_output() {
        let output = "Creating pull request for feat/x into main in owner/repo\n\
                      https://github.com/owner/repo/pull/42\n";
        assert_eq!(
            find_pull_request_url(output).as_deref(),
            Some("https://github.com/owner/repo/pull/42")
        );
        assert_eq!(
            find_pull_request_url("see (https://github.com/owner/repo/pull/42).").as_deref(),
            Some("https://github.com/owner/repo/pull/42")
        );
        // `re.search` matches a prefix of a longer token; a trailing colon or
        // word character does not invalidate the URL.
        assert_eq!(
            find_pull_request_url("url: https://github.com/owner/repo/pull/42:").as_deref(),
            Some("https://github.com/owner/repo/pull/42")
        );
        assert_eq!(find_pull_request_url("no url here"), None);
    }

    #[test]
    fn finds_issue_urls_inside_gh_output() {
        assert_eq!(
            find_issue_url("https://github.com/owner/repo/issues/42\n").as_deref(),
            Some("https://github.com/owner/repo/issues/42")
        );
        assert_eq!(
            find_issue_url("Created issue: (https://github.com/owner/repo/issues/42).").as_deref(),
            Some("https://github.com/owner/repo/issues/42")
        );
        assert_eq!(find_issue_url("no url here"), None);
    }
}
