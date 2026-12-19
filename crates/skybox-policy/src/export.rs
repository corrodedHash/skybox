//! Session export policy: containment in the host-recorded allowlist of
//! project paths, realpath checks that reject symlink escapes, and the git
//! identity checks for the exported project.
//!
//! This module only reads the filesystem (`canonicalize`, `read_to_string`,
//! `symlink_metadata`); it never spawns a process.

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::Refusal;

/// Lexically normalize a path: collapse `.` and `..`, repeated separators and
/// a trailing slash, like Python's `os.path.normpath`.
///
/// `..` never climbs above the root, matching `normpath("/../a") == "/a"`.
pub fn normalize_path(path: &Path) -> PathBuf {
    let mut components: Vec<Component<'_>> = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => components.push(Component::Prefix(prefix)),
            Component::RootDir => components.push(Component::RootDir),
            Component::CurDir => {}
            Component::ParentDir => match components.last() {
                Some(Component::Normal(_)) => {
                    components.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                _ => components.push(Component::ParentDir),
            },
            Component::Normal(name) => components.push(Component::Normal(name)),
        }
    }
    if components.is_empty() {
        return PathBuf::from(".");
    }
    let mut normalized = PathBuf::new();
    for component in components {
        normalized.push(component.as_os_str());
    }
    normalized
}

/// Lexical containment; does not resolve symlinks.
pub fn path_is_under(path: &Path, root: &Path) -> bool {
    let path = normalize_path(path);
    let root = normalize_path(root);
    if path.is_absolute() != root.is_absolute() {
        return false;
    }
    let path_components: Vec<Component<'_>> = path.components().collect();
    let root_components: Vec<Component<'_>> = root.components().collect();
    path_components.starts_with(&root_components)
}

/// A path strictly below `root`, not `root` itself.
pub fn repos_under(path: &Path, root: &Path) -> bool {
    let path = normalize_path(path);
    let root = normalize_path(root);
    path != root && path_is_under(&path, &root)
}

/// One resolved export: the canonical project root and the canonical path
/// inside it requested as `repo`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedExport {
    pub root: PathBuf,
    pub path: PathBuf,
}

/// The deepest allowed root that contains `repo` lexically.
fn matching_allowed_root<'a>(repo: &Path, allowed: &'a [PathBuf]) -> Option<&'a Path> {
    allowed
        .iter()
        .filter(|root| root.is_absolute() && path_is_under(repo, root))
        .max_by_key(|root| normalize_path(root).components().count())
        .map(PathBuf::as_path)
}

/// Parse a linked worktree's `.git` file (`gitdir: <path>`). The path may be
/// relative to the worktree.
fn parse_worktree_gitdir(contents: &str, worktree: &Path) -> Option<PathBuf> {
    let value = contents
        .lines()
        .find_map(|line| line.strip_prefix("gitdir:"))?
        .trim();
    if value.is_empty() {
        return None;
    }
    let path = Path::new(value);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        worktree.join(path)
    };
    Some(normalize_path(&path))
}

/// Resolve a worktree git directory's `commondir` file, falling back to the
/// git directory itself when there is no readable `commondir`.
fn common_gitdir_path(gitdir: &Path) -> PathBuf {
    match fs::read_to_string(gitdir.join("commondir")) {
        Ok(contents) => {
            let value = contents.trim();
            if value.is_empty() {
                return gitdir.to_path_buf();
            }
            let path = Path::new(value);
            let common = if path.is_absolute() {
                path.to_path_buf()
            } else {
                gitdir.join(path)
            };
            normalize_path(&common)
        }
        Err(_) => gitdir.to_path_buf(),
    }
}

/// If `gitdir` belongs to a worktree of one of the allowed project roots,
/// return that allowed root (normalized as recorded).
fn worktree_allowed_root(gitdir: &Path, allowed: &[PathBuf]) -> Option<PathBuf> {
    let gitdir_norm = normalize_path(gitdir);
    let common_norm = common_gitdir_path(&gitdir_norm);
    let gitdir_real = fs::canonicalize(&gitdir_norm).ok();
    let common_real = gitdir_real.as_ref().map(|real| {
        let common = common_gitdir_path(real);
        fs::canonicalize(&common).unwrap_or(common)
    });

    for root in allowed {
        if !root.is_absolute() {
            continue;
        }
        let root_norm = normalize_path(root);
        let root_real = fs::canonicalize(root).ok();

        let mut candidates: Vec<&Path> = vec![&root_norm];
        if let Some(real) = &root_real {
            if real != &root_norm {
                candidates.push(real);
            }
        }

        for candidate_root in candidates {
            let worktrees = candidate_root.join(".git").join("worktrees");
            let git_common = candidate_root.join(".git");

            let lexical_match = (gitdir_norm != worktrees
                && path_is_under(&gitdir_norm, &worktrees))
                || path_is_under(&common_norm, &git_common);
            let real_match = gitdir_real.as_ref().is_some_and(|real| {
                (real != &worktrees && path_is_under(real, &worktrees))
                    || common_real
                        .as_ref()
                        .is_some_and(|common| path_is_under(common, &git_common))
            });
            if lexical_match || real_match {
                return Some(root_norm);
            }
        }
    }
    None
}

/// An actionable suffix when an outside path is a worktree of an allowed
/// project, or a generic worktree hint when the path only looks like one.
fn worktree_hint(path: &Path, allowed: &[PathBuf]) -> Option<String> {
    let path = normalize_path(path);
    let mut saw_git_file = false;
    for ancestor in path.ancestors() {
        let Ok(contents) = fs::read_to_string(ancestor.join(".git")) else {
            continue;
        };
        let Some(gitdir) = parse_worktree_gitdir(&contents, ancestor) else {
            continue;
        };
        saw_git_file = true;
        if let Some(root) = worktree_allowed_root(&gitdir, allowed) {
            return Some(format!(
                "this is a git worktree, not an exported project; pass the exported project {} \
                 as `repo` and the worktree's branch name as `branch`",
                root.display()
            ));
        }
    }
    let in_worktrees_dir = path
        .components()
        .any(|component| component.as_os_str() == std::ffi::OsStr::new("worktrees"));
    if saw_git_file || in_worktrees_dir {
        Some(
            "this is a git worktree, not an exported project; pass the exported project \
             as `repo` and the worktree's branch name as `branch`"
                .to_owned(),
        )
    } else {
        None
    }
}

fn not_exported_message(
    repo: &Path,
    hint_path: &Path,
    allowed: &[PathBuf],
    detail: Option<String>,
) -> String {
    let mut message = format!("not an exported skybox project: {}", repo.display());
    if let Some(detail) = detail {
        message.push_str(" (");
        message.push_str(&detail);
        message.push(')');
    }
    if let Some(hint) = worktree_hint(hint_path, allowed) {
        message.push_str(" — ");
        message.push_str(&hint);
    }
    message
}

/// Resolve an agent-side repository path against the session's exported
/// project allowlist.
///
/// `allowed` holds the canonical exported project paths recorded by the host
/// launcher. The requested path must be absolute, normalize to a component-wise
/// descendant (or equal) of an allowed root, and still resolve there after
/// following symlinks. Returns the canonical realpaths of the matching project
/// root and the requested path.
pub fn resolve_export(repo: &Path, allowed: &[PathBuf]) -> Result<ResolvedExport, Refusal> {
    if !repo.is_absolute() {
        return Err(Refusal::not_exported(format!(
            "not an exported skybox project: {}",
            repo.display()
        )));
    }

    let repo_norm = normalize_path(repo);
    let Some(root) = matching_allowed_root(&repo_norm, allowed) else {
        return Err(Refusal::not_exported(not_exported_message(
            repo, &repo_norm, allowed, None,
        )));
    };

    let root_real = fs::canonicalize(root).map_err(|err| {
        Refusal::not_exported(not_exported_message(
            repo,
            &repo_norm,
            allowed,
            Some(format!(
                "could not resolve the exported project root {}: {err}",
                root.display()
            )),
        ))
    })?;
    let path = fs::canonicalize(&repo_norm).map_err(|err| {
        Refusal::not_exported(not_exported_message(
            repo,
            &repo_norm,
            allowed,
            Some(format!("could not resolve path: {err}")),
        ))
    })?;
    if !path_is_under(&path, &root_real) {
        return Err(Refusal::not_exported(not_exported_message(
            repo,
            &path,
            allowed,
            Some(format!(
                "path escapes the exported project {}",
                root_real.display()
            )),
        )));
    }
    Ok(ResolvedExport {
        root: root_real,
        path,
    })
}

/// Canonical realpaths of the absolute allowed roots.
fn canonical_allowed_roots(allowed: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for root in allowed {
        if !root.is_absolute() {
            continue;
        }
        if let Ok(real) = fs::canonicalize(root) {
            if !roots.contains(&real) {
                roots.push(real);
            }
        }
    }
    roots
}

/// Check that a repository toplevel and its git directory are inside the
/// session's exported project(s).
///
/// `top`, `common` and `gitdir` are the raw outputs of `git rev-parse`
/// (`--show-toplevel`, `--git-common-dir`, `--git-dir`), which the bridge
/// obtains through the egress crate. Returns the realpath'd toplevel.
pub fn check_git_identity(
    top: &Path,
    common: &Path,
    gitdir: &Path,
    allowed: &[PathBuf],
) -> Result<PathBuf, Refusal> {
    let top = fs::canonicalize(top)
        .map_err(|err| Refusal::refused(format!("could not resolve the repository root: {err}")))?;
    let common = fs::canonicalize(common).map_err(|err| {
        Refusal::refused(format!("could not resolve the git common directory: {err}"))
    })?;
    let gitdir = fs::canonicalize(gitdir)
        .map_err(|err| Refusal::refused(format!("could not resolve the git directory: {err}")))?;

    let allowed_roots = canonical_allowed_roots(allowed);
    if !allowed_roots.iter().any(|root| path_is_under(&top, root)) {
        return Err(Refusal::refused(
            "repository root is outside the exported project",
        ));
    }
    if !allowed_roots
        .iter()
        .any(|root| path_is_under(&common, root))
    {
        return Err(Refusal::refused(
            "git directory is not under an exported project \
             (for a linked worktree, export its main checkout too)",
        ));
    }
    if !path_is_under(&gitdir, &common) {
        return Err(Refusal::refused(
            "git directory is not under its common directory",
        ));
    }
    crate::git::reject_git_storage(&common, &gitdir)?;
    Ok(top)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RefusalKind;
    use std::os::unix::fs::symlink;

    fn canonical(path: &Path) -> PathBuf {
        fs::canonicalize(path).unwrap()
    }

    fn make_project(parent: &Path, name: &str) -> PathBuf {
        let project = parent.join(name);
        fs::create_dir_all(&project).unwrap();
        project
    }

    fn make_git_dir(project: &Path) -> PathBuf {
        let git = project.join(".git");
        fs::create_dir_all(git.join("objects/info")).unwrap();
        fs::create_dir_all(git.join("refs/heads")).unwrap();
        fs::write(git.join("config"), "").unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        git
    }

    fn make_worktree(base: &Path, project_root: &Path, name: &str) -> PathBuf {
        let worktree = base.join("sessions/session-id/worktrees").join(name);
        fs::create_dir_all(worktree.join("src/deep")).unwrap();
        let gitdir = project_root.join(".git/worktrees").join(name);
        fs::create_dir_all(&gitdir).unwrap();
        fs::write(gitdir.join("commondir"), "../..\n").unwrap();
        fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", gitdir.display()),
        )
        .unwrap();
        worktree
    }

    #[test]
    fn path_is_under_root() {
        assert!(path_is_under(Path::new("/a/b"), Path::new("/")));
        assert!(path_is_under(Path::new("/a/b"), Path::new("/a")));
        assert!(!path_is_under(Path::new("/ab"), Path::new("/a")));
        assert!(!path_is_under(Path::new("/a"), Path::new("/a/b")));
        assert!(path_is_under(Path::new("/a/b/../c"), Path::new("/a")));
        assert!(!path_is_under(Path::new("/a/../../b"), Path::new("/a")));
    }

    #[test]
    fn normalize_matches_normpath() {
        assert_eq!(normalize_path(Path::new("/a//b/")), PathBuf::from("/a/b"));
        assert_eq!(normalize_path(Path::new("/a/./b")), PathBuf::from("/a/b"));
        assert_eq!(normalize_path(Path::new("/../a")), PathBuf::from("/a"));
        assert_eq!(normalize_path(Path::new("")), PathBuf::from("."));
    }

    #[test]
    fn accepts_project_root_and_subdirectory() {
        let temp = tempfile::tempdir().unwrap();
        let project = make_project(temp.path(), "project");
        fs::create_dir_all(project.join("sub")).unwrap();
        let allowed = vec![canonical(&project)];

        let resolved = resolve_export(&project, &allowed).unwrap();
        assert_eq!(resolved.root, canonical(&project));
        assert_eq!(resolved.path, canonical(&project));

        let resolved = resolve_export(&project.join("sub"), &allowed).unwrap();
        assert_eq!(resolved.root, canonical(&project));
        assert_eq!(resolved.path, canonical(&project.join("sub")));

        let resolved = resolve_export(&project.join("sub").join(".."), &allowed).unwrap();
        assert_eq!(resolved.root, canonical(&project));
        assert_eq!(resolved.path, canonical(&project));
    }

    #[test]
    fn multiple_allowed_projects_pick_the_right_root() {
        let temp = tempfile::tempdir().unwrap();
        let one = make_project(temp.path(), "one");
        let two = make_project(temp.path(), "two");
        fs::create_dir_all(two.join("sub")).unwrap();
        let allowed = vec![canonical(&one), canonical(&two)];

        let resolved = resolve_export(&two.join("sub"), &allowed).unwrap();
        assert_eq!(resolved.root, canonical(&two));
        assert_eq!(resolved.path, canonical(&two.join("sub")));

        let resolved = resolve_export(&one, &allowed).unwrap();
        assert_eq!(resolved.root, canonical(&one));
        assert_eq!(resolved.path, canonical(&one));
    }

    #[test]
    fn deepest_allowed_project_wins_for_nested_roots() {
        let temp = tempfile::tempdir().unwrap();
        let parent = make_project(temp.path(), "parent");
        let child = make_project(&parent, "child");
        fs::create_dir_all(child.join("sub")).unwrap();
        let allowed = vec![canonical(&parent), canonical(&child)];

        let resolved = resolve_export(&child.join("sub"), &allowed).unwrap();
        assert_eq!(resolved.root, canonical(&child));
        assert_eq!(resolved.path, canonical(&child.join("sub")));

        let resolved = resolve_export(&parent, &allowed).unwrap();
        assert_eq!(resolved.root, canonical(&parent));
    }

    #[test]
    fn rejects_outside_path() {
        let temp = tempfile::tempdir().unwrap();
        let project = make_project(temp.path(), "project");
        let outside = make_project(temp.path(), "outside");
        let allowed = vec![canonical(&project)];

        let refusal = resolve_export(&outside, &allowed).unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::NotExported);
        assert!(refusal.message.starts_with(&format!(
            "not an exported skybox project: {}",
            outside.display()
        )));
        assert!(!refusal.message.contains("git worktree"));
    }

    #[test]
    fn rejects_sibling_prefix_path() {
        let temp = tempfile::tempdir().unwrap();
        let project = make_project(temp.path(), "foo");
        let sibling = make_project(temp.path(), "foobar");
        let allowed = vec![canonical(&project)];

        let refusal = resolve_export(&sibling, &allowed).unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::NotExported);
        assert!(refusal
            .message
            .starts_with("not an exported skybox project:"));
    }

    #[test]
    fn rejects_relative_and_empty_paths() {
        let temp = tempfile::tempdir().unwrap();
        let project = make_project(temp.path(), "project");
        let allowed = vec![canonical(&project)];

        for path in [Path::new(""), Path::new("relative/project"), Path::new(".")] {
            let refusal = resolve_export(path, &allowed).unwrap_err();
            assert_eq!(refusal.kind, RefusalKind::NotExported);
            assert_eq!(
                refusal.message,
                format!("not an exported skybox project: {}", path.display())
            );
        }
    }

    #[test]
    fn rejects_a_missing_path_and_a_missing_allowed_root() {
        let temp = tempfile::tempdir().unwrap();
        let project = make_project(temp.path(), "project");
        let allowed = vec![canonical(&project)];

        let missing = project.join("missing");
        let refusal = resolve_export(&missing, &allowed).unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::NotExported);
        assert!(refusal.message.starts_with(&format!(
            "not an exported skybox project: {}",
            missing.display()
        )));

        let missing_root = temp.path().join("missing-root");
        let refusal = resolve_export(&missing_root.join("repo"), &[missing_root]).unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::NotExported);
        assert!(refusal
            .message
            .starts_with("not an exported skybox project:"));
    }

    #[test]
    fn rejects_traversal_escaping_the_allowed_root() {
        let temp = tempfile::tempdir().unwrap();
        let project = make_project(temp.path(), "project");
        let outside = make_project(temp.path(), "outside");
        let allowed = vec![canonical(&project)];

        let traversal = project.join("..").join("outside");
        assert_eq!(canonical(&traversal), canonical(&outside));
        let refusal = resolve_export(&traversal, &allowed).unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::NotExported);
        assert!(refusal.message.starts_with(&format!(
            "not an exported skybox project: {}",
            traversal.display()
        )));
    }

    #[test]
    fn rejects_a_symlink_escaping_the_project() {
        let temp = tempfile::tempdir().unwrap();
        let project = make_project(temp.path(), "project");
        let secret = make_project(temp.path(), "secret");
        symlink(&secret, project.join("escape")).unwrap();
        let allowed = vec![canonical(&project)];

        let refusal = resolve_export(&project.join("escape"), &allowed).unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::NotExported);
        assert!(refusal
            .message
            .starts_with("not an exported skybox project:"));
        assert!(refusal.message.contains("escapes the exported project"));
    }

    #[test]
    fn accepts_a_symlink_inside_the_project_with_canonical_result() {
        let temp = tempfile::tempdir().unwrap();
        let project = make_project(temp.path(), "project");
        fs::create_dir_all(project.join("real/deep")).unwrap();
        symlink(project.join("real"), project.join("alias")).unwrap();
        let allowed = vec![canonical(&project)];

        let resolved = resolve_export(&project.join("alias/deep"), &allowed).unwrap();
        assert_eq!(resolved.root, canonical(&project));
        assert_eq!(resolved.path, canonical(&project.join("real/deep")));
    }

    #[test]
    fn symlinked_allowed_root_returns_canonical_root_and_path() {
        let temp = tempfile::tempdir().unwrap();
        let project = make_project(temp.path(), "project");
        fs::create_dir_all(project.join("sub")).unwrap();
        let alias = temp.path().join("alias");
        symlink(&project, &alias).unwrap();
        let allowed = vec![alias.clone()];

        let resolved = resolve_export(&alias.join("sub"), &allowed).unwrap();
        assert_eq!(resolved.root, canonical(&project));
        assert_eq!(resolved.path, canonical(&project.join("sub")));
    }

    #[test]
    fn worktree_refusal_names_the_exported_project() {
        let temp = tempfile::tempdir().unwrap();
        let project = make_project(temp.path(), "project");
        let root = canonical(&project);
        let worktree = make_worktree(temp.path(), &root, "feature");
        let allowed = vec![root.clone()];

        let refusal = resolve_export(&worktree, &allowed).unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::NotExported);
        assert_eq!(
            refusal.message,
            format!(
                "not an exported skybox project: {} — this is a git worktree, not an \
                 exported project; pass the exported project {} as `repo` and the \
                 worktree's branch name as `branch`",
                worktree.display(),
                root.display()
            )
        );
    }

    #[test]
    fn worktree_subdirectory_gets_the_same_hint() {
        let temp = tempfile::tempdir().unwrap();
        let project = make_project(temp.path(), "project");
        let root = canonical(&project);
        let worktree = make_worktree(temp.path(), &root, "feature");
        let subdirectory = worktree.join("src/deep");
        let allowed = vec![root.clone()];

        let refusal = resolve_export(&subdirectory, &allowed).unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::NotExported);
        assert!(refusal.message.starts_with(&format!(
            "not an exported skybox project: {}",
            subdirectory.display()
        )));
        assert!(refusal
            .message
            .contains("this is a git worktree, not an exported project"));
        assert!(refusal.message.contains(&format!(
            "pass the exported project {} as `repo` and the worktree's branch name as `branch`",
            root.display()
        )));
    }

    #[test]
    fn worktree_with_commondir_under_allowed_git_gets_the_hint() {
        let temp = tempfile::tempdir().unwrap();
        let project = make_project(temp.path(), "project");
        let root = canonical(&project);
        let worktree = temp.path().join("custom/worktree");
        fs::create_dir_all(&worktree).unwrap();
        let gitdir = temp.path().join("custom-gitdir");
        fs::create_dir_all(&gitdir).unwrap();
        fs::write(
            gitdir.join("commondir"),
            format!("{}\n", root.join(".git").display()),
        )
        .unwrap();
        fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", gitdir.display()),
        )
        .unwrap();
        let allowed = vec![root.clone()];

        let refusal = resolve_export(&worktree, &allowed).unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::NotExported);
        assert!(refusal.message.contains(&format!(
            "pass the exported project {} as `repo`",
            root.display()
        )));
    }

    #[test]
    fn relative_worktree_gitdir_is_resolved_from_the_worktree() {
        let temp = tempfile::tempdir().unwrap();
        let project = make_project(temp.path(), "project");
        let root = canonical(&project);
        let worktree = make_worktree(temp.path(), &root, "feature");
        let absolute_gitdir = root.join(".git/worktrees/feature");
        let relative = pathdiff(&worktree, &absolute_gitdir);
        fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", relative.display()),
        )
        .unwrap();
        let allowed = vec![root.clone()];

        let refusal = resolve_export(&worktree.join("src"), &allowed).unwrap_err();
        assert!(refusal.message.contains(&format!(
            "pass the exported project {} as `repo`",
            root.display()
        )));
    }

    fn pathdiff(from: &Path, to: &Path) -> PathBuf {
        let from: Vec<_> = from.components().collect();
        let to: Vec<_> = to.components().collect();
        let common = from
            .iter()
            .zip(&to)
            .take_while(|(left, right)| left == right)
            .count();
        let mut relative = PathBuf::new();
        for _ in common..from.len() {
            relative.push("..");
        }
        for component in &to[common..] {
            relative.push(component.as_os_str());
        }
        relative
    }

    #[test]
    fn directory_named_worktrees_without_git_still_refuses() {
        let temp = tempfile::tempdir().unwrap();
        let project = make_project(temp.path(), "project");
        let allowed = vec![canonical(&project)];
        let lost = temp.path().join("sessions/id/worktrees/lost/src");
        fs::create_dir_all(&lost).unwrap();

        let refusal = resolve_export(&lost, &allowed).unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::NotExported);
        assert!(refusal.message.starts_with(&format!(
            "not an exported skybox project: {}",
            lost.display()
        )));
        assert!(refusal.message.contains("git worktree"));
    }

    #[test]
    fn accepts_a_normal_git_identity() {
        let temp = tempfile::tempdir().unwrap();
        let project = make_project(temp.path(), "project");
        let git = make_git_dir(&project);
        let allowed = vec![canonical(&project)];

        let top = check_git_identity(&project, &git, &git, &allowed).unwrap();
        assert_eq!(top, canonical(&project));
    }

    #[test]
    fn multiple_allowed_projects_accept_git_identity_in_any_of_them() {
        let temp = tempfile::tempdir().unwrap();
        let one = make_project(temp.path(), "one");
        let two = make_project(temp.path(), "two");
        let git = make_git_dir(&two);
        let allowed = vec![canonical(&one), canonical(&two)];

        let top = check_git_identity(&two, &git, &git, &allowed).unwrap();
        assert_eq!(top, canonical(&two));
    }

    #[test]
    fn rejects_gitdir_outside_common() {
        let temp = tempfile::tempdir().unwrap();
        let project = make_project(temp.path(), "project");
        let git = make_git_dir(&project);
        let outside = make_project(temp.path(), "outside");
        let allowed = vec![canonical(&project)];

        let refusal = check_git_identity(&project, &git, &outside, &allowed).unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::Refused);
        assert_eq!(
            refusal.message,
            "git directory is not under its common directory"
        );
    }

    #[test]
    fn rejects_toplevel_outside_the_exported_project() {
        let temp = tempfile::tempdir().unwrap();
        let project = make_project(temp.path(), "project");
        let git = make_git_dir(&project);
        let outside = make_project(temp.path(), "outside");
        let allowed = vec![canonical(&project)];

        let refusal = check_git_identity(&outside, &git, &git, &allowed).unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::Refused);
        assert_eq!(
            refusal.message,
            "repository root is outside the exported project"
        );
    }

    #[test]
    fn rejects_common_outside_the_exported_project() {
        let temp = tempfile::tempdir().unwrap();
        let project = make_project(temp.path(), "project");
        let outside = make_project(temp.path(), "outside");
        let allowed = vec![canonical(&project)];

        let refusal = check_git_identity(&project, &outside, &outside, &allowed).unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::Refused);
        assert_eq!(
            refusal.message,
            "git directory is not under an exported project \
             (for a linked worktree, export its main checkout too)"
        );
    }

    #[test]
    fn maps_missing_git_inputs_to_refusals() {
        let temp = tempfile::tempdir().unwrap();
        let project = make_project(temp.path(), "project");
        let git = make_git_dir(&project);
        let missing = temp.path().join("missing");
        let allowed = vec![canonical(&project)];

        let refusal = check_git_identity(&missing, &git, &git, &allowed).unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::Refused);
        assert!(refusal
            .message
            .starts_with("could not resolve the repository root:"));

        let refusal = check_git_identity(&project, &missing, &git, &allowed).unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::Refused);
        assert!(refusal
            .message
            .starts_with("could not resolve the git common directory:"));

        let refusal = check_git_identity(&project, &git, &missing, &allowed).unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::Refused);
        assert!(refusal
            .message
            .starts_with("could not resolve the git directory:"));
    }

    #[test]
    fn propagates_git_storage_refusals() {
        let temp = tempfile::tempdir().unwrap();
        let project = make_project(temp.path(), "project");
        let git = make_git_dir(&project);
        let secret = make_project(temp.path(), "secret");
        fs::remove_dir_all(git.join("objects")).unwrap();
        symlink(&secret, git.join("objects")).unwrap();
        let allowed = vec![canonical(&project)];

        let refusal = check_git_identity(&project, &git, &git, &allowed).unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::Refused);
        assert_eq!(refusal.message, "refusing a symlinked git objects");
    }
}
