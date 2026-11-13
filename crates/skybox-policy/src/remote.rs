//! GitHub SSH remote parsing.
//!
//! The bridge deliberately pushes only over SSH. HTTPS would need a
//! credential helper, and a repository-controlled helper is another way to
//! execute code as the human.

use crate::Refusal;
use crate::MAX_URL;

/// A validated GitHub SSH remote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GithubSshRemote {
    pub owner: String,
    pub repo: String,
    /// The trimmed URL as it was passed in.
    pub url: String,
}

impl GithubSshRemote {
    /// `owner/repo`, the `--repo` argument for `gh`.
    pub fn slug(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-')
}

/// Split the path part of a remote into `(owner, repo)`.
///
/// This is the Rust equivalent of
/// `([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+?)(?:\.git)?/?$`, including its
/// non-greedy repository group: at most one `.git` suffix and one trailing
/// slash are stripped, and neither side may be empty.
fn split_owner_repo(tail: &str) -> Option<(String, String)> {
    let tail = tail.strip_suffix('/').unwrap_or(tail);
    let tail = tail.strip_suffix(".git").unwrap_or(tail);
    let (owner, repo) = tail.split_once('/')?;
    if owner.is_empty() || repo.is_empty() || repo.contains('/') {
        return None;
    }
    if !owner.bytes().all(is_name_byte) || !repo.bytes().all(is_name_byte) {
        return None;
    }
    Some((owner.to_owned(), repo.to_owned()))
}

/// Strip the optional `:port` and the required `/` after the SSH host.
fn strip_ssh_port(tail: &str) -> Option<&str> {
    if let Some(rest) = tail.strip_prefix(':') {
        let digits = rest
            .as_bytes()
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if digits == 0 {
            return None;
        }
        rest[digits..].strip_prefix('/')
    } else {
        tail.strip_prefix('/')
    }
}

/// Return `(owner, repo)` for a GitHub SSH remote, or refuse.
///
/// Accepted forms are exactly the ones the Python bridge accepts:
///
/// ```text
/// github:owner/repo(.git)(/)
/// git@github.com:owner/repo(.git)(/)
/// ssh://git@github.com(:port)?/owner/repo(.git)(/)
/// ssh://(git@)?github(:port)?/owner/repo(.git)(/)
/// git@github:owner/repo(.git)(/)
/// ```
pub fn parse_github_remote(url: &str) -> Result<GithubSshRemote, Refusal> {
    let url = url.trim();
    if url.is_empty() {
        return Err(Refusal::refused("remote.origin.url is empty"));
    }
    if url.len() > MAX_URL {
        return Err(Refusal::refused("remote.origin.url is too long"));
    }
    if url.starts_with("https://") || url.starts_with("http://") {
        return Err(Refusal::refused(
            "the capability bridge requires a GitHub SSH remote; use an SSH remote for origin",
        ));
    }

    let tail = if let Some(tail) = url.strip_prefix("git@github.com:") {
        Some(tail)
    } else if let Some(tail) = url.strip_prefix("git@github:") {
        Some(tail)
    } else if let Some(tail) = url.strip_prefix("ssh://git@github.com") {
        strip_ssh_port(tail)
    } else if let Some(tail) = url.strip_prefix("ssh://git@github") {
        strip_ssh_port(tail)
    } else if let Some(tail) = url.strip_prefix("ssh://github") {
        strip_ssh_port(tail)
    } else {
        url.strip_prefix("github:")
    };

    let Some((owner, repo)) = tail.and_then(split_owner_repo) else {
        return Err(Refusal::refused("origin is not a GitHub SSH remote"));
    };
    // A repository path must not be able to look like an option or a parent
    // directory to a later command.
    if owner == "."
        || repo == "."
        || owner == ".."
        || repo == ".."
        || owner.starts_with('-')
        || repo.starts_with('-')
    {
        return Err(Refusal::refused("origin is not a GitHub SSH remote"));
    }
    Ok(GithubSshRemote {
        owner,
        repo,
        url: url.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_every_github_ssh_form() {
        for url in [
            "github:owner/repo.git",
            "git@github.com:owner/repo.git",
            "ssh://git@github.com/owner/repo.git",
            "ssh://git@github.com:22/owner/repo.git",
            "ssh://git@github/owner/repo.git",
            "git@github:owner/repo",
        ] {
            let remote = parse_github_remote(url).unwrap_or_else(|err| panic!("{url}: {err}"));
            assert_eq!(remote.owner, "owner", "{url}");
            assert_eq!(remote.repo, "repo", "{url}");
            assert_eq!(remote.slug(), "owner/repo");
            assert_eq!(remote.url, url);
        }
    }

    #[test]
    fn accepts_optional_git_suffix_and_trailing_slash() {
        for url in [
            "github:owner/repo",
            "github:owner/repo/",
            "git@github.com:owner/repo.git/",
            "ssh://github/owner/repo.git/",
            "ssh://github:22/owner/repo",
        ] {
            let remote = parse_github_remote(url).unwrap();
            assert_eq!(remote.slug(), "owner/repo", "{url}");
        }
    }

    #[test]
    fn trims_surrounding_whitespace() {
        let remote = parse_github_remote("  git@github.com:owner/repo.git\n").unwrap();
        assert_eq!(remote.slug(), "owner/repo");
        assert_eq!(remote.url, "git@github.com:owner/repo.git");
    }

    #[test]
    fn rejects_https_and_non_github() {
        for url in [
            "https://github.com/owner/repo.git",
            "http://github.com/owner/repo.git",
            "git@gitlab.com:owner/repo.git",
            "https://example.com/owner/repo",
            "ssh://github.com/owner/repo.git",
            "git://github.com/owner/repo.git",
            "github.com:owner/repo",
        ] {
            assert!(parse_github_remote(url).is_err(), "{url} was accepted");
        }
    }

    #[test]
    fn rejects_traversal_and_option_like_paths() {
        for url in [
            "github:../repo",
            "github:owner/..",
            "github:./repo",
            "github:owner/.",
            "github:-owner/repo",
            "github:owner/-repo",
            "git@github.com:-owner/repo",
            "git@github.com:owner/-repo",
        ] {
            assert!(parse_github_remote(url).is_err(), "{url} was accepted");
        }
    }

    #[test]
    fn rejects_empty_long_and_extra_path_segments() {
        assert_eq!(
            parse_github_remote("").unwrap_err().message,
            "remote.origin.url is empty"
        );
        let long = format!("github:owner/{}", "a".repeat(MAX_URL));
        assert_eq!(
            parse_github_remote(&long).unwrap_err().message,
            "remote.origin.url is too long"
        );
        for url in [
            "github:owner/repo/extra",
            "git@github.com:owner/repo/extra",
            "github:owner",
            "github:/repo",
            "ssh://git@github.com:/owner/repo",
            "ssh://git@github.com:abc/owner/repo",
        ] {
            assert!(parse_github_remote(url).is_err(), "{url} was accepted");
        }
    }

    #[test]
    fn https_refusal_mentions_ssh() {
        let refusal = parse_github_remote("https://github.com/owner/repo").unwrap_err();
        assert!(refusal
            .message
            .starts_with("the capability bridge requires a GitHub SSH remote"));
    }
}
