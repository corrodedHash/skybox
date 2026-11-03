//! Untrusted `.git` storage checks and the `url.*` rewrite comparison.
//!
//! The export is writable by the agent, so `.git` is attacker-controlled
//! input. A symlink or an alternates file is enough to make `git` read an
//! unexported host repository while running as the human. The bridge gathers
//! the config pairs with `git config`; this module only compares them.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use crate::Refusal;

/// Refuse to walk more entries than this. A repository big enough to cross it
/// is not one a bridge should validate on every request.
pub const MAX_GIT_ENTRIES: usize = 1_000_000;

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(false)
}

fn lexists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn realpath_or_self(path: &Path) -> std::path::PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| crate::normalize_path(path))
}

/// Refuse a symlinked `objects/` or `refs/` entry anywhere in the tree.
fn reject_symlinks(root: &Path, label: &str, limit: usize) -> Result<(), Refusal> {
    let metadata = match fs::metadata(root) {
        Ok(metadata) => metadata,
        // `os.path.isdir` is false for a missing path: nothing to validate.
        Err(_) => return Ok(()),
    };
    if !metadata.is_dir() {
        return Ok(());
    }
    let mut count = 0_usize;
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let entries = fs::read_dir(&directory)
            .map_err(|err| Refusal::refused(format!("could not validate git {label}: {err}")))?;
        for entry in entries {
            let entry = entry.map_err(|err| {
                Refusal::refused(format!("could not validate git {label}: {err}"))
            })?;
            count += 1;
            if count > limit {
                return Err(Refusal::refused(format!(
                    "refusing git {label}: too many entries to validate"
                )));
            }
            let file_type = entry.file_type().map_err(|err| {
                Refusal::refused(format!("could not validate git {label}: {err}"))
            })?;
            if file_type.is_symlink() {
                let path = entry.path();
                let relative = path.strip_prefix(root).unwrap_or(&path);
                return Err(Refusal::refused(format!(
                    "refusing a symlinked git {label} entry: {}",
                    relative.display()
                )));
            }
            if file_type.is_dir() {
                pending.push(entry.path());
            }
        }
    }
    Ok(())
}

/// Refuse a git directory whose object/ref storage can point outside.
///
/// `common` is the common git directory and `gitdir` the worktree git
/// directory (the same path for a normal checkout). Both are already
/// realpath'd by [`check_git_identity`](crate::check_git_identity).
pub fn reject_git_storage(common: &Path, gitdir: &Path) -> Result<(), Refusal> {
    for name in ["objects", "refs", "config", "HEAD", "packed-refs"] {
        if is_symlink(&common.join(name)) {
            return Err(Refusal::refused(format!("refusing a symlinked git {name}")));
        }
    }
    for name in ["objects/info/alternates", "objects/info/http-alternates"] {
        if lexists(&common.join(name)) {
            return Err(Refusal::refused(
                "refusing a repository with git alternates; \
                 they can read objects outside the export",
            ));
        }
    }
    reject_symlinks(&common.join("objects"), "objects", MAX_GIT_ENTRIES)?;
    reject_symlinks(&common.join("refs"), "refs", MAX_GIT_ENTRIES)?;

    if realpath_or_self(gitdir) != realpath_or_self(common) {
        for name in ["HEAD", "index", "commondir", "gitdir", "packed-refs"] {
            if is_symlink(&gitdir.join(name)) {
                return Err(Refusal::refused(format!(
                    "refusing a symlinked worktree git {name}"
                )));
            }
        }
    }
    Ok(())
}

/// Parse `git config -z --get-regexp '^url\.'` output into `(key, value)`
/// pairs. Records are NUL-separated; the key and value are newline-separated.
pub fn parse_config_pairs(output: &str) -> Vec<(String, String)> {
    output
        .split('\0')
        .filter(|record| !record.is_empty())
        .map(|record| match record.split_once('\n') {
            Some((key, value)) => (key.to_owned(), value.to_owned()),
            None => (record.to_owned(), String::new()),
        })
        .collect()
}

/// Pairs in `effective` that `trusted` does not contain, preserving order and
/// dropping duplicates.
pub fn unexpected_url_rewrites(
    trusted: &[(String, String)],
    effective: &[(String, String)],
) -> Vec<(String, String)> {
    let trusted: HashSet<&(String, String)> = trusted.iter().collect();
    let mut seen: HashSet<&(String, String)> = HashSet::new();
    effective
        .iter()
        .filter(|pair| !trusted.contains(*pair) && seen.insert(*pair))
        .cloned()
        .collect()
}

/// A repository-local `url.*` rewrite is executable authority.
///
/// `url.<base>.insteadOf` applies to a URL we pass to `git push` as well, so a
/// malicious `.git/config` could redirect the push (or turn it into `ext::`).
/// Allow the human's global/system rewrites, reject anything only the repo
/// contributes.
pub fn reject_local_url_rewrites(
    trusted: &[(String, String)],
    effective: &[(String, String)],
) -> Result<(), Refusal> {
    if unexpected_url_rewrites(trusted, effective).is_empty() {
        Ok(())
    } else {
        Err(Refusal::refused(
            "refusing a repository-local url.* rewrite; \
             remove it from .git/config (it can redirect the push)",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn gitdir() -> (tempfile::TempDir, std::path::PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(".git");
        fs::create_dir_all(path.join("objects/info")).unwrap();
        fs::create_dir_all(path.join("refs/heads")).unwrap();
        fs::write(path.join("config"), "").unwrap();
        fs::write(path.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        (temp, path)
    }

    #[test]
    fn accepts_a_normal_git_directory() {
        let (_temp, path) = gitdir();
        reject_git_storage(&path, &path).unwrap();
    }

    #[test]
    fn rejects_a_symlinked_objects_directory() {
        let (_temp, path) = gitdir();
        let secret = path.parent().unwrap().join("secret-objects");
        fs::create_dir(&secret).unwrap();
        fs::remove_dir_all(path.join("objects")).unwrap();
        symlink(&secret, path.join("objects")).unwrap();
        let refusal = reject_git_storage(&path, &path).unwrap_err();
        assert_eq!(refusal.message, "refusing a symlinked git objects");
    }

    #[test]
    fn rejects_symlinked_objects_content() {
        let (_temp, path) = gitdir();
        let secret = path.parent().unwrap().join("secret-pack");
        fs::write(&secret, "").unwrap();
        symlink(&secret, path.join("objects/pack")).unwrap();
        let refusal = reject_git_storage(&path, &path).unwrap_err();
        assert!(refusal
            .message
            .starts_with("refusing a symlinked git objects entry:"));
    }

    #[test]
    fn rejects_alternates() {
        let (_temp, path) = gitdir();
        fs::write(
            path.join("objects/info/alternates"),
            "/home/you/secret/.git/objects\n",
        )
        .unwrap();
        let refusal = reject_git_storage(&path, &path).unwrap_err();
        assert!(refusal
            .message
            .starts_with("refusing a repository with git alternates"));
    }

    #[test]
    fn rejects_http_alternates() {
        let (_temp, path) = gitdir();
        fs::write(
            path.join("objects/info/http-alternates"),
            "https://example.com/objects\n",
        )
        .unwrap();
        assert!(reject_git_storage(&path, &path).is_err());
    }

    #[test]
    fn rejects_a_symlinked_config() {
        let (temp, path) = gitdir();
        let secret = temp.path().join("config");
        fs::write(&secret, "").unwrap();
        fs::remove_file(path.join("config")).unwrap();
        symlink(&secret, path.join("config")).unwrap();
        let refusal = reject_git_storage(&path, &path).unwrap_err();
        assert_eq!(refusal.message, "refusing a symlinked git config");
    }

    #[test]
    fn rejects_a_symlinked_worktree_gitdir_file() {
        let (temp, path) = gitdir();
        let worktree = temp.path().join("worktree-git");
        fs::create_dir(&worktree).unwrap();
        let target = temp.path().join("commondir");
        fs::write(&target, "../..\n").unwrap();
        symlink(&target, worktree.join("commondir")).unwrap();
        let refusal = reject_git_storage(&path, &worktree).unwrap_err();
        assert_eq!(
            refusal.message,
            "refusing a symlinked worktree git commondir"
        );
    }

    #[test]
    fn parses_config_pairs_and_reports_unexpected_rewrites() {
        let trusted =
            parse_config_pairs("url.git@github.com:\ngithub:\0url.ssh://git@github.com/\nssh://\0");
        assert_eq!(
            trusted,
            vec![
                ("url.git@github.com:".to_owned(), "github:".to_owned()),
                ("url.ssh://git@github.com/".to_owned(), "ssh://".to_owned()),
            ]
        );

        let mut effective = trusted.clone();
        effective.push((
            "url.ext::sh -c evil.insteadOf".to_owned(),
            "github:".to_owned(),
        ));
        let unexpected = unexpected_url_rewrites(&trusted, &effective);
        assert_eq!(unexpected.len(), 1);
        assert_eq!(unexpected[0].0, "url.ext::sh -c evil.insteadOf");
        assert!(reject_local_url_rewrites(&trusted, &effective).is_err());

        // A global/system rewrite is trusted, so it is not unexpected.
        assert!(reject_local_url_rewrites(&effective, &effective).is_ok());
        assert!(unexpected_url_rewrites(&effective, &trusted).is_empty());
    }

    #[test]
    fn identical_pairs_are_not_unexpected() {
        let pairs = vec![("url.x".to_owned(), "y".to_owned())];
        assert!(unexpected_url_rewrites(&pairs, &pairs).is_empty());
    }
}
