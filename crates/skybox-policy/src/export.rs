//! Export resolution: the live-mount allowlist, lexical containment, and the
//! realpath checks that make the mount table mean what it says.
//!
//! This module only reads the filesystem (`realpath`, `stat`,
//! `symlink_metadata`); it never spawns a process.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use crate::mountinfo::Mount;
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

/// Lexical `relpath` for already-normalized absolute paths.
fn relative_path(path: &Path, start: &Path) -> PathBuf {
    let path = normalize_path(path);
    let start = normalize_path(start);
    let path_components: Vec<Component<'_>> = path.components().collect();
    let start_components: Vec<Component<'_>> = start.components().collect();
    let common = path_components
        .iter()
        .zip(&start_components)
        .take_while(|(left, right)| left == right)
        .count();
    let mut relative = PathBuf::new();
    for _ in common..start_components.len() {
        relative.push("..");
    }
    for component in &path_components[common..] {
        relative.push(component.as_os_str());
    }
    if relative.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        relative
    }
}

/// `os.path.realpath`: resolve symlinks, and keep the lexical tail of a path
/// that does not exist yet (a symlink cannot exist in that tail either).
fn realpath(path: &Path) -> io::Result<PathBuf> {
    match fs::canonicalize(path) {
        Ok(real) => Ok(real),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let normalized = normalize_path(path);
            let mut ancestor = normalized.clone();
            let mut tail: Vec<OsString> = Vec::new();
            loop {
                if fs::symlink_metadata(&ancestor).is_ok() {
                    let mut real = fs::canonicalize(&ancestor)?;
                    for part in tail.iter().rev() {
                        real.push(part);
                    }
                    return Ok(normalize_path(&real));
                }
                match ancestor.file_name() {
                    Some(name) => {
                        tail.push(name.to_os_string());
                        if !ancestor.pop() {
                            return Err(err);
                        }
                    }
                    None => return Err(err),
                }
            }
        }
        Err(err) => Err(err),
    }
}

/// Rebuild the host path of a bind mount's source from mountinfo.
///
/// A bind mount keeps the source inode and device, but mountinfo records the
/// *filesystem* source (`/dev/...`) and the path relative to that filesystem's
/// root. Combine it with a host mount of the same device whose root is a
/// prefix of the bind's root.
///
/// This is the display-side resolution: with `owner = None` it does not check
/// who owns the source. [`source_for_mount`] passes the bridge user's uid,
/// which is what makes an export "ours".
fn source_candidate(
    mount: &Mount,
    mounts: &[Mount],
    projects_root: &Path,
    owner: Option<u32>,
) -> Option<PathBuf> {
    let projects_root = normalize_path(projects_root);
    let mut candidates: Vec<(usize, PathBuf, PathBuf)> = Vec::new();
    for host in mounts {
        if host.dev != mount.dev {
            continue;
        }
        if path_is_under(&host.mountpoint, &projects_root) {
            continue;
        }
        if !path_is_under(&mount.root, &host.root) {
            continue;
        }
        let relative = relative_path(&mount.root, &host.root);
        let candidate = if relative == Path::new(".") {
            host.mountpoint.clone()
        } else {
            normalize_path(&host.mountpoint.join(&relative))
        };
        if path_is_under(&candidate, &projects_root) {
            continue;
        }
        let Ok(real) = fs::canonicalize(&candidate) else {
            continue;
        };
        let Ok(metadata) = fs::metadata(&real) else {
            continue;
        };
        let Ok(host_real) = fs::canonicalize(&host.mountpoint) else {
            continue;
        };
        if !metadata.is_dir() || owner.is_some_and(|uid| metadata.uid() != uid) {
            continue;
        }
        if !path_is_under(&real, &host_real) {
            continue;
        }
        candidates.push((
            host.root.to_string_lossy().chars().count(),
            host.mountpoint.clone(),
            real,
        ));
    }
    // Longest root match wins; ties are equivalent (same inode via two
    // mounts). `reverse=True` in Python: the larger tuple sorts first.
    candidates.sort_by(|left, right| (right.0, &right.1).cmp(&(left.0, &left.1)));
    candidates
        .into_iter()
        .next()
        .map(|(_root_len, _mountpoint, real)| real)
}

/// Rebuild the host path of a bind mount's source and require it to be a
/// directory owned by `uid`, which is what makes it our export.
pub fn source_for_mount(
    mount: &Mount,
    mounts: &[Mount],
    projects_root: &Path,
    uid: u32,
) -> Option<PathBuf> {
    source_candidate(mount, mounts, projects_root, Some(uid))
}

/// One live export under the coding root, as `skybox list` shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Export {
    /// The agent-side mountpoint (`coding/<name>`).
    pub mountpoint: PathBuf,
    /// The host directory it exports, when the mount table lets us rebuild it.
    pub source: Option<PathBuf>,
}

/// Every live idmapped export under `projects_root`, sorted by mountpoint.
///
/// Entries whose source cannot be resolved are kept: they are still open, and
/// the human needs to see (and be able to close) them. Ownership is not a
/// filter here; that check belongs to [`live_export_sources`], which decides
/// what a capability may write to.
pub fn live_exports(mounts: &[Mount], projects_root: &Path) -> Vec<Export> {
    let projects_root = normalize_path(projects_root);
    let mut exports: Vec<Export> = mounts
        .iter()
        .filter(|mount| mount.idmapped())
        .filter(|mount| normalize_path(&mount.mountpoint) != projects_root)
        .filter(|mount| path_is_under(&mount.mountpoint, &projects_root))
        .map(|mount| Export {
            mountpoint: mount.mountpoint.clone(),
            source: source_candidate(mount, mounts, &projects_root, None),
        })
        .collect();
    exports.sort_by(|left, right| left.mountpoint.cmp(&right.mountpoint));
    // Mount propagation can expose the same export with several mount IDs;
    // one line per project is what the human asked for.
    exports.dedup_by(|later, earlier| later.mountpoint == earlier.mountpoint);
    exports
}

/// Host-side sources of every live idmapped export under `projects_root`.
pub fn live_export_sources(mounts: &[Mount], projects_root: &Path, uid: u32) -> Vec<PathBuf> {
    let projects_root = normalize_path(projects_root);
    let mut sources = Vec::new();
    for mount in mounts {
        if !mount.idmapped() {
            continue;
        }
        if normalize_path(&mount.mountpoint) == projects_root {
            continue;
        }
        if !path_is_under(&mount.mountpoint, &projects_root) {
            continue;
        }
        if let Some(source) = source_for_mount(mount, mounts, &projects_root, uid) {
            sources.push(source);
        }
    }
    sources
}

/// The exported checkout that owns a worktree under `coding/worktrees/`, if the
/// worktree's `.git` file points into a live export.
fn worktree_main_checkout(repo: &Path, projects_root: &Path, mounts: &[Mount]) -> Option<PathBuf> {
    let worktrees = normalize_path(&projects_root.join("worktrees"));
    let repo = normalize_path(repo);
    if repo == worktrees || !path_is_under(&repo, &worktrees) {
        return None;
    }

    let mut current = repo.as_path();
    while path_is_under(current, &worktrees) && normalize_path(current) != worktrees {
        if let Ok(contents) = fs::read_to_string(current.join(".git")) {
            if let Some(gitdir) = worktree_gitdir(&contents, current) {
                return mounts
                    .iter()
                    .filter(|mount| {
                        mount.idmapped()
                            && normalize_path(&mount.mountpoint) != normalize_path(projects_root)
                            && path_is_under(&mount.mountpoint, projects_root)
                            && path_is_under(&gitdir, &mount.mountpoint)
                    })
                    .max_by_key(|mount| mount.mountpoint.to_string_lossy().chars().count())
                    .map(|mount| mount.mountpoint.clone());
            }
        }
        match current.parent() {
            Some(parent) => current = parent,
            None => break,
        }
    }
    None
}

/// Parse a linked worktree's `.git` file (`gitdir: <path>`). The path may be
/// relative to the worktree.
fn worktree_gitdir(contents: &str, worktree: &Path) -> Option<PathBuf> {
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

/// An actionable suffix for a path under `coding/worktrees/`, which is the
/// agent's scratch space, never an export (D13).
fn worktree_hint(repo: &Path, projects_root: &Path, mounts: &[Mount]) -> Option<String> {
    let worktrees = normalize_path(&projects_root.join("worktrees"));
    let repo = normalize_path(repo);
    if repo == worktrees || !path_is_under(&repo, &worktrees) {
        return None;
    }
    let main = worktree_main_checkout(&repo, projects_root, mounts);
    Some(match main {
        Some(main) => format!(
            "this is a git worktree, not an export; pass the exported main checkout {} \
             as `repo` and the worktree's branch name as `branch`",
            main.display()
        ),
        None => "this is a git worktree, not an export; pass the exported main checkout \
                 as `repo` and the worktree's branch name as `branch`"
            .to_owned(),
    })
}

/// The deepest live idmapped mount that contains `repo`.
pub fn find_export_mount<'a>(
    repo: &Path,
    projects_root: &Path,
    mounts: &'a [Mount],
) -> Result<&'a Mount, Refusal> {
    let repo = normalize_path(repo);
    let projects_root = normalize_path(projects_root);
    let not_exported = || {
        let mut message = format!("not a live skybox export: {}", repo.display());
        if let Some(hint) = worktree_hint(&repo, &projects_root, mounts) {
            message.push_str(" — ");
            message.push_str(&hint);
        }
        Refusal::not_exported(message)
    };
    if !repos_under(&repo, &projects_root) {
        return Err(not_exported());
    }
    mounts
        .iter()
        .filter(|mount| {
            mount.idmapped()
                && normalize_path(&mount.mountpoint) != projects_root
                && path_is_under(&mount.mountpoint, &projects_root)
                && path_is_under(&repo, &mount.mountpoint)
        })
        .max_by_key(|mount| mount.mountpoint.to_string_lossy().chars().count())
        .ok_or_else(not_exported)
}

/// Return `(source_root, source_path)` for an agent-side repository path.
///
/// The agent-side path is resolved lexically against the mountpoint, then the
/// host-side result is realpath'd and required to stay under the export root.
/// This rejects a symlink inside the export that points at an unexported host
/// path.
pub fn resolve_export(
    repo: &Path,
    projects_root: &Path,
    mounts: &[Mount],
    uid: u32,
) -> Result<(PathBuf, PathBuf), Refusal> {
    let repo = normalize_path(repo);
    let mount = find_export_mount(&repo, projects_root, mounts)?;
    let source_root = source_for_mount(mount, mounts, projects_root, uid).ok_or_else(|| {
        Refusal::not_exported(format!(
            "export is not owned by the bridge user: {}",
            mount.mountpoint.display()
        ))
    })?;
    let source_root = realpath(&source_root).map_err(|err| {
        Refusal::not_exported(format!("could not resolve the export source: {err}"))
    })?;
    let relative = relative_path(&repo, &mount.mountpoint);
    let source = if relative == Path::new(".") {
        source_root.clone()
    } else {
        realpath(&source_root.join(&relative)).map_err(|err| {
            Refusal::not_exported(format!("could not resolve the requested path: {err}"))
        })?
    };
    if !path_is_under(&source, &source_root) {
        return Err(Refusal::not_exported(format!(
            "path escapes the export: {}",
            repo.display()
        )));
    }
    Ok((source_root, source))
}

/// Map an agent-side path under a live mount to its host export root.
///
/// Linked worktrees created inside the coding root record the agent-side path
/// of their common git dir. The bridge can still use that if the path is a
/// subdirectory of a live export: resolve it through the mount table instead
/// of trusting it as a host path.
pub fn host_export_root(
    path: &Path,
    projects_root: &Path,
    mounts: &[Mount],
    uid: u32,
) -> Option<PathBuf> {
    if !path_is_under(path, projects_root) {
        return None;
    }
    let (root, _source) = resolve_export(path, projects_root, mounts, uid).ok()?;
    Some(root)
}

/// Check that a repository toplevel and its git directory are inside the
/// export.
///
/// `top`, `common` and `gitdir` are the raw outputs of `git rev-parse`
/// (`--show-toplevel`, `--git-common-dir`, `--git-dir`), which the bridge
/// obtains through the egress crate. Returns the realpath'd toplevel.
pub fn check_git_identity(
    top: &Path,
    common: &Path,
    gitdir: &Path,
    source_root: &Path,
    projects_root: &Path,
    mounts: &[Mount],
    uid: u32,
) -> Result<PathBuf, Refusal> {
    let top = realpath(top)
        .map_err(|err| Refusal::refused(format!("could not resolve the repository root: {err}")))?;
    let source_root = realpath(source_root)
        .map_err(|err| Refusal::refused(format!("could not resolve the export root: {err}")))?;
    if !path_is_under(&top, &source_root) {
        return Err(Refusal::refused("repository root is outside the export"));
    }

    let common = realpath(common).map_err(|err| {
        Refusal::refused(format!("could not resolve the git common directory: {err}"))
    })?;
    let gitdir = realpath(gitdir)
        .map_err(|err| Refusal::refused(format!("could not resolve the git directory: {err}")))?;
    if !path_is_under(&gitdir, &common) {
        return Err(Refusal::refused(
            "git directory is not under its common directory",
        ));
    }

    let mut allowed = vec![source_root];
    allowed.extend(live_export_sources(mounts, projects_root, uid));
    let common_root = host_export_root(&common, projects_root, mounts, uid);
    let check_path = common_root.clone().unwrap_or_else(|| common.clone());
    if !allowed.iter().any(|root| path_is_under(&check_path, root)) {
        return Err(Refusal::refused(
            "git directory is not under an exported repository \
             (for a linked worktree, export its main checkout too)",
        ));
    }
    crate::git::reject_git_storage(&common, &gitdir)?;
    Ok(top)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mountinfo::parse_mountinfo;
    use std::os::unix::fs::symlink;

    fn uid_of(path: &Path) -> u32 {
        fs::metadata(path).unwrap().uid()
    }

    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf, Vec<Mount>) {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let home = base.join("home");
        let coding = base.join("coding");
        let project = home.join("project");
        let target = coding.join("project");
        fs::create_dir_all(project.join("sub")).unwrap();
        fs::create_dir_all(&target).unwrap();
        let mounts = parse_mountinfo(&format!(
            "1 0 0:1 {home} {home} rw - btrfs /dev/x rw\n\
             2 1 0:1 {project} {target} rw,idmapped - btrfs /dev/x rw\n",
            home = home.display(),
            project = project.display(),
            target = target.display(),
        ));
        (temp, coding, project, target, mounts)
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
    fn resolves_target_and_subdirectory() {
        let (_temp, coding, project, target, mounts) = fixture();
        let uid = uid_of(&project);
        let project = fs::canonicalize(&project).unwrap();

        let (root, source) = resolve_export(&target, &coding, &mounts, uid).unwrap();
        assert_eq!(root, project);
        assert_eq!(source, project);

        let (root, source) = resolve_export(&target.join("sub"), &coding, &mounts, uid).unwrap();
        assert_eq!(root, project);
        assert_eq!(source, project.join("sub"));
    }

    #[test]
    fn rejects_a_path_outside_an_export() {
        let (_temp, coding, _project, _target, mounts) = fixture();
        let refusal =
            resolve_export(&coding.join("other"), &coding, &mounts, uid_of(&coding)).unwrap_err();
        assert_eq!(refusal.kind, crate::RefusalKind::NotExported);
        assert!(refusal.message.starts_with("not a live skybox export:"));
        assert!(!refusal.message.contains("git worktree"));
    }

    #[test]
    fn a_worktree_refusal_names_the_exported_main_checkout() {
        let (_temp, coding, _project, target, mounts) = fixture();
        let worktree = coding.join("worktrees/feature");
        fs::create_dir_all(worktree.join("sub")).unwrap();
        fs::write(
            worktree.join(".git"),
            format!("gitdir: {}/.git/worktrees/feature\n", target.display()),
        )
        .unwrap();

        let refusal = resolve_export(&worktree, &coding, &mounts, uid_of(&coding)).unwrap_err();
        assert_eq!(refusal.kind, crate::RefusalKind::NotExported);
        assert!(refusal.message.contains("git worktree, not an export"));
        assert!(refusal.message.contains(&target.display().to_string()));
        assert!(refusal.message.contains("worktree's branch name"));
    }

    #[test]
    fn a_worktree_subdirectory_gets_the_same_hint() {
        let (_temp, coding, _project, target, mounts) = fixture();
        let worktree = coding.join("worktrees/feature");
        fs::create_dir_all(worktree.join("src/deep")).unwrap();
        fs::write(
            worktree.join(".git"),
            format!("gitdir: {}/.git/worktrees/feature\n", target.display()),
        )
        .unwrap();

        let refusal = resolve_export(
            &worktree.join("src/deep"),
            &coding,
            &mounts,
            uid_of(&coding),
        )
        .unwrap_err();
        assert!(refusal.message.contains("git worktree, not an export"));
        assert!(refusal.message.contains(&target.display().to_string()));
    }

    #[test]
    fn a_worktree_without_a_readable_git_file_still_gets_the_generic_hint() {
        let (_temp, coding, _project, _target, mounts) = fixture();
        let worktree = coding.join("worktrees/lost");
        fs::create_dir_all(&worktree).unwrap();

        let refusal = resolve_export(&worktree, &coding, &mounts, uid_of(&coding)).unwrap_err();
        assert!(refusal.message.contains("git worktree, not an export"));
        assert!(refusal.message.contains("exported main checkout"));
    }

    #[test]
    fn rejects_the_coding_root_itself() {
        let (_temp, coding, _project, _target, mounts) = fixture();
        let refusal = resolve_export(&coding, &coding, &mounts, uid_of(&coding)).unwrap_err();
        assert_eq!(refusal.kind, crate::RefusalKind::NotExported);
    }

    #[test]
    fn rejects_a_foreign_owner() {
        let (_temp, coding, project, target, mounts) = fixture();
        let foreign = uid_of(&project).wrapping_add(1);
        let refusal = resolve_export(&target, &coding, &mounts, foreign).unwrap_err();
        assert_eq!(refusal.kind, crate::RefusalKind::NotExported);
        assert!(refusal
            .message
            .starts_with("export is not owned by the bridge user:"));
    }

    #[test]
    fn rejects_a_symlink_escaping_the_export() {
        let (temp, coding, project, target, mounts) = fixture();
        let secret = temp.path().join("secret");
        fs::create_dir(&secret).unwrap();
        symlink(&secret, project.join("escape")).unwrap();
        let refusal =
            resolve_export(&target.join("escape"), &coding, &mounts, uid_of(&project)).unwrap_err();
        assert_eq!(refusal.kind, crate::RefusalKind::NotExported);
        assert!(refusal.message.starts_with("path escapes the export:"));
    }

    #[test]
    fn find_export_mount_picks_the_deepest_mount() {
        let (temp, coding, project, target, mounts) = fixture();
        let nested = project.join("nested");
        fs::create_dir(&nested).unwrap();
        let nested_target = target.join("nested");
        fs::create_dir(&nested_target).unwrap();
        let mut mounts = mounts;
        mounts.push(
            parse_mountinfo(&format!(
                "3 1 0:1 {nested} {nested_target} rw,idmapped - btrfs /dev/x rw\n",
                nested = nested.display(),
                nested_target = nested_target.display(),
            ))
            .remove(0),
        );
        let found = find_export_mount(&nested_target, &coding, &mounts).unwrap();
        assert_eq!(found.mountpoint, nested_target);
        assert_eq!(
            find_export_mount(&target, &coding, &mounts)
                .unwrap()
                .mountpoint,
            target
        );
        let _ = temp;
    }

    #[test]
    fn live_sources_lists_only_our_exports() {
        let (_temp, coding, project, _target, mounts) = fixture();
        let sources = live_export_sources(&mounts, &coding, uid_of(&project));
        assert_eq!(sources, vec![fs::canonicalize(&project).unwrap()]);
        assert!(live_export_sources(&mounts, &coding, uid_of(&project) + 1).is_empty());
    }

    #[test]
    fn live_exports_lists_targets_and_their_sources() {
        let (_temp, coding, project, target, mounts) = fixture();
        let exports = live_exports(&mounts, &coding);
        assert_eq!(
            exports,
            vec![Export {
                mountpoint: target,
                source: Some(fs::canonicalize(&project).unwrap()),
            }]
        );
    }

    #[test]
    fn live_exports_skips_the_root_and_plain_mounts() {
        let (temp, coding, _project, target, mounts) = fixture();
        let plain = coding.join("plain");
        fs::create_dir(&plain).unwrap();
        let mut mounts = mounts;
        mounts.push(
            parse_mountinfo(&format!(
                "3 1 0:1 {plain} {plain} rw - btrfs /dev/x rw\n",
                plain = plain.display(),
            ))
            .remove(0),
        );
        let exports = live_exports(&mounts, &coding);
        assert_eq!(exports.len(), 1);
        assert_eq!(exports[0].mountpoint, target);
        let _ = temp;
    }

    #[test]
    fn live_exports_deduplicates_propagated_mounts() {
        let (_temp, coding, _project, _target, mounts) = fixture();
        let project = coding.join("project");
        let mut mounts = mounts;
        mounts.push(
            parse_mountinfo(&format!(
                "3 2 0:1 {project} {project} rw,idmapped - btrfs /dev/x rw\n",
                project = project.display(),
            ))
            .remove(0),
        );
        assert_eq!(live_exports(&mounts, &coding).len(), 1);
    }

    #[test]
    fn accepts_a_normal_git_identity() {
        let (_temp, coding, project, _target, mounts) = fixture();
        let git = project.join(".git");
        fs::create_dir_all(git.join("objects/info")).unwrap();
        fs::create_dir_all(git.join("refs/heads")).unwrap();
        fs::write(git.join("config"), "").unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let top = check_git_identity(
            &project,
            &git,
            &git,
            &project,
            &coding,
            &mounts,
            uid_of(&project),
        )
        .unwrap();
        assert_eq!(top, fs::canonicalize(&project).unwrap());
    }

    #[test]
    fn rejects_a_gitdir_outside_the_export() {
        let (temp, coding, project, _target, mounts) = fixture();
        let outside = temp.path().join("outside-git");
        fs::create_dir_all(outside.join("objects")).unwrap();
        fs::create_dir_all(outside.join("refs")).unwrap();
        fs::write(outside.join("config"), "").unwrap();
        fs::write(outside.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let refusal = check_git_identity(
            &project,
            &outside,
            &outside,
            &project,
            &coding,
            &mounts,
            uid_of(&project),
        )
        .unwrap_err();
        assert!(refusal
            .message
            .starts_with("git directory is not under an exported repository"));
    }

    #[test]
    fn rejects_a_toplevel_outside_the_export() {
        let (temp, coding, project, _target, mounts) = fixture();
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let refusal = check_git_identity(
            &outside,
            &outside,
            &outside,
            &project,
            &coding,
            &mounts,
            uid_of(&project),
        )
        .unwrap_err();
        assert_eq!(refusal.message, "repository root is outside the export");
    }
}
