#!/usr/bin/env python3
"""skybox-bridge — the human-owned half of the agent capability bridge.

The agent can edit an exported repository but must not hold a credential that
can push it.  This process runs as *you*, listens on a Unix socket in the
shared coding root, and exposes a deliberately small verb set.  The sandbox
side (`skybox-mcp`) is untrusted transport: it contains no policy and no
credential.

The allowlist is derived from the kernel, not from a state file:

  * a repository is allowed only if it is under a live, idmapped bind mount
    below the coding root (mounting needs root; the agent has no capabilities);
  * the mount's source must be owned by this process's uid (your export);
  * the Git remote is snapshotted when `skybox` records the export, because
    `.git/config` is writable by the agent and therefore cannot pin the
    remote by itself.

The only verb is `open_pr(repo, branch, title, body)`.  Do not add
`gh_api(args)` or `git(args)`: the agent already has arbitrary execution
*inside* the sandbox, and this process must not lend it arbitrary execution
*outside* it.  Every string received here is untrusted: pass it as argv, never
through a shell, and cap its length.

The wire protocol is newline-delimited JSON-RPC 2.0 over the socket.  The
sandbox-side shim answers MCP `initialize`/`tools/list` itself and forwards
only `tools/call`, so this process never needs to be reachable when OpenCode
starts.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import signal
import socket
import stat
import struct
import subprocess
import sys
import time
import traceback
from dataclasses import dataclass

# D4: the package version lives in packaging/PKGBUILD, not here.  The MCP
# implementation version is informational and deliberately not the product
# version.
SERVER_VERSION = "unversioned"

DEFAULT_PROJECTS_ROOT = "/var/lib/opencode-agent/coding"
SOCKET_PREFIX = "bridge-"
SOCKET_SUFFIX = ".sock"

MAX_REQUEST = 1_048_576
MAX_REPO = 4096
MAX_BRANCH = 200
MAX_TITLE = 256
MAX_BODY = 64 * 1024
MAX_URL = 2048

BRANCH_PREFIXES = (
    "feat/",
    "fix/",
    "docs/",
    "chore/",
    "refactor/",
    "test/",
    "perf/",
    "build/",
    "ci/",
    "style/",
)

GIT_SAFE_OPTS = (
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
    "core.askPass=/bin/true",
    "-c",
    "credential.helper=",
    "-c",
    "protocol.ext.allow=never",
    "-c",
    "protocol.file.allow=never",
)

# A branch we are about to push must not be able to carry an option into git.
SAFE_BRANCH_RE = re.compile(r"^[A-Za-z0-9._/-]+$")
PULL_URL_RE = re.compile(r"https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/pull/[0-9]+")
MOUNTINFO_ESCAPE_RE = re.compile(r"\\([0-7]{3})")


class BridgeError(Exception):
    """A refusal or failure that should be shown to the agent."""

    def __init__(self, message: str, *, kind: str = "error", code: int = -32000):
        super().__init__(message)
        self.kind = kind
        self.code = code


# ---------------------------------------------------------------------------
# mountinfo


@dataclass(frozen=True)
class Mount:
    dev: str
    root: str
    mountpoint: str
    fstype: str
    source: str
    options: tuple[str, ...]
    optional: tuple[str, ...]

    @property
    def idmapped(self) -> bool:
        return "idmapped" in self.options or "idmapped" in self.optional


def _unescape_mountinfo(value: str) -> str:
    return MOUNTINFO_ESCAPE_RE.sub(lambda m: chr(int(m.group(1), 8)), value)


def parse_mountinfo(text: str) -> list[Mount]:
    mounts: list[Mount] = []
    for raw in text.splitlines():
        if not raw.strip():
            continue
        pre, sep, post = raw.partition(" - ")
        if not sep:
            continue
        left = pre.split()
        right = post.split()
        if len(left) < 6 or len(right) < 2:
            continue
        mounts.append(
            Mount(
                dev=left[2],
                root=_unescape_mountinfo(left[3]),
                mountpoint=_unescape_mountinfo(left[4]),
                fstype=right[0],
                source=_unescape_mountinfo(right[1]),
                options=tuple(left[5].split(",")),
                optional=tuple(left[6:]),
            )
        )
    return mounts


def read_mountinfo(path: str = "/proc/self/mountinfo") -> list[Mount]:
    with open(path, encoding="utf-8", errors="replace") as fh:
        return parse_mountinfo(fh.read())


def _norm(path: str) -> str:
    return os.path.normpath(path)


def path_is_under(path: str, root: str) -> bool:
    """Lexical containment; does not resolve symlinks."""
    path = _norm(path)
    root = _norm(root)
    try:
        return os.path.commonpath([path, root]) == root
    except ValueError:
        return False


def _source_for_mount(
    mount: Mount, mounts: list[Mount], projects_root: str, uid: int
) -> str | None:
    """Rebuild the host path of a bind mount's source from mountinfo.

    A bind mount keeps the source inode and device, but mountinfo records the
    *filesystem* source (`/dev/...`) and the path relative to that filesystem's
    root.  Combine it with a host mount of the same device whose root is a
    prefix of the bind's root.  The result is verified to be a directory owned
    by `uid`, which is what makes it "our" export.
    """
    candidates: list[tuple[int, str, str]] = []
    for host in mounts:
        if host.dev != mount.dev:
            continue
        if path_is_under(host.mountpoint, projects_root):
            continue
        if not path_is_under(mount.root, host.root):
            continue
        rel = os.path.relpath(mount.root, host.root)
        candidate = (
            host.mountpoint
            if rel == "."
            else os.path.normpath(os.path.join(host.mountpoint, rel))
        )
        if path_is_under(candidate, projects_root):
            continue
        try:
            real = os.path.realpath(candidate)
            st = os.stat(real)
            host_real = os.path.realpath(host.mountpoint)
        except OSError:
            continue
        if not stat.S_ISDIR(st.st_mode) or st.st_uid != uid:
            continue
        if not path_is_under(real, host_real):
            continue
        candidates.append((len(host.root), host.mountpoint, real))
    if not candidates:
        return None
    # Longest root match wins; ties are equivalent (same inode via two mounts).
    candidates.sort(key=lambda item: (item[0], item[1]), reverse=True)
    return candidates[0][2]


def live_export_sources(
    mounts: list[Mount], projects_root: str, uid: int
) -> list[str]:
    out: list[str] = []
    for mount in mounts:
        if not mount.idmapped:
            continue
        if mount.mountpoint == projects_root:
            continue
        if not path_is_under(mount.mountpoint, projects_root):
            continue
        source = _source_for_mount(mount, mounts, projects_root, uid)
        if source is not None:
            out.append(source)
    return out


def find_export_mount(
    repo: str, projects_root: str, mounts: list[Mount]
) -> Mount:
    repo = _norm(repo)
    projects_root = _norm(projects_root)
    if not repos_under(repo, projects_root):
        raise BridgeError(
            f"not a live skybox export: {repo}", kind="not-exported"
        )
    candidates = [
        mount
        for mount in mounts
        if mount.idmapped
        and mount.mountpoint != projects_root
        and path_is_under(mount.mountpoint, projects_root)
        and path_is_under(repo, mount.mountpoint)
    ]
    if not candidates:
        raise BridgeError(
            f"not a live skybox export: {repo}", kind="not-exported"
        )
    return max(candidates, key=lambda mount: len(mount.mountpoint))


def repos_under(path: str, root: str) -> bool:
    path = _norm(path)
    root = _norm(root)
    return path != root and path_is_under(path, root)


def resolve_export(
    repo: str, projects_root: str, mounts: list[Mount], uid: int
) -> tuple[str, str]:
    """Return (source_root, source_path) for an agent-side repository path.

    The agent-side path is resolved lexically against the mountpoint, then the
    host-side result is realpath'd and required to stay under the export root.
    This rejects a symlink inside the export that points at an unexported host
    path.
    """
    mount = find_export_mount(repo, projects_root, mounts)
    source_root = _source_for_mount(mount, mounts, projects_root, uid)
    if source_root is None:
        raise BridgeError(
            f"export is not owned by the bridge user: {mount.mountpoint}",
            kind="not-exported",
        )
    source_root = os.path.realpath(source_root)
    rel = os.path.relpath(_norm(repo), mount.mountpoint)
    source = (
        source_root
        if rel == "."
        else os.path.realpath(os.path.join(source_root, rel))
    )
    if not path_is_under(source, source_root):
        raise BridgeError(
            f"path escapes the export: {repo}", kind="not-exported"
        )
    return source_root, source


# ---------------------------------------------------------------------------
# GitHub remotes


def parse_github_remote(url: str) -> tuple[str, str]:
    """Return (owner, repo) for a GitHub SSH remote, or raise.

    The bridge deliberately pushes only over SSH.  HTTPS would need a
    credential helper, and a repository-controlled helper is another way to
    execute code as the human.
    """
    url = url.strip()
    if not url:
        raise BridgeError("remote.origin.url is empty")
    if len(url) > MAX_URL:
        raise BridgeError("remote.origin.url is too long")
    if url.startswith(("https://", "http://")):
        raise BridgeError(
            "the capability bridge pushes only over SSH; "
            "use an SSH remote for origin"
        )

    patterns = (
        r"^github:([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+?)(?:\.git)?/?$",
        r"^git@github\.com:([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+?)(?:\.git)?/?$",
        r"^ssh://git@github\.com(?::[0-9]+)?/([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+?)(?:\.git)?/?$",
        r"^ssh://(?:git@)?github(?::[0-9]+)?/([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+?)(?:\.git)?/?$",
        r"^git@github:([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+?)(?:\.git)?/?$",
    )
    for pattern in patterns:
        match = re.match(pattern, url)
        if match:
            owner, name = match.groups()
            if (
                owner in (".", "..")
                or name in (".", "..")
                or owner.startswith("-")
                or name.startswith("-")
            ):
                break
            return owner, name
    raise BridgeError("origin is not a GitHub SSH remote")


# ---------------------------------------------------------------------------
# git helpers


def git_env() -> dict[str, str]:
    env = os.environ.copy()
    env.update(
        {
            "GIT_TERMINAL_PROMPT": "0",
            "GIT_ASKPASS": "/bin/true",
            "SSH_ASKPASS": "/bin/true",
            "SSH_ASKPASS_REQUIRE": "never",
        }
    )
    for key in (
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
    ):
        env.pop(key, None)
    return env


def git(
    cwd: str,
    *args: str,
    input_text: str | None = None,
    timeout: int = 120,
) -> subprocess.CompletedProcess[str]:
    argv = ["git", "--no-pager", *GIT_SAFE_OPTS, "-C", cwd, *args]
    try:
        return subprocess.run(
            argv,
            input=input_text,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            env=git_env(),
            timeout=timeout,
            check=False,
        )
    except FileNotFoundError as exc:
        raise BridgeError("git is not installed") from exc
    except subprocess.TimeoutExpired as exc:
        raise BridgeError(f"git {args[0]} timed out") from exc


def git_out(cwd: str, *args: str, timeout: int = 120) -> str:
    proc = git(cwd, *args, timeout=timeout)
    if proc.returncode != 0:
        detail = (proc.stderr or proc.stdout).strip().splitlines()
        message = detail[-1] if detail else f"exit {proc.returncode}"
        raise BridgeError(f"git {args[0]} failed: {message}")
    return proc.stdout.strip()


def _config_pairs(cwd: str, *scope: str) -> set[str]:
    proc = git(cwd, "config", *scope, "-z", "--get-regexp", r"^url\.")
    if proc.returncode not in (0, 1):
        raise BridgeError("could not read git url.* configuration")
    pairs: set[str] = set()
    for record in proc.stdout.split("\0"):
        if not record:
            continue
        key, _, value = record.partition("\n")
        pairs.add(key + "\0" + value)
    return pairs


def reject_local_url_rewrites(cwd: str) -> None:
    """A repository-local `url.*` rewrite is executable authority.

    `url.<base>.insteadOf` applies to a URL we pass to `git push` as well, so a
    malicious `.git/config` could redirect the push (or turn it into `ext::`).
    Allow the human's global/system rewrites, reject anything only the repo
    contributes.
    """
    trusted = _config_pairs(cwd, "--global") | _config_pairs(cwd, "--system")
    effective = _config_pairs(cwd)
    unexpected = effective - trusted
    if unexpected:
        raise BridgeError(
            "refusing a repository-local url.* rewrite; "
            "remove it from .git/config (it can redirect the push)"
        )


def branch_name_is_safe(branch: str) -> bool:
    return (
        isinstance(branch, str)
        and 0 < len(branch) <= MAX_BRANCH
        and not branch.startswith("-")
        and not branch.startswith("/")
        and not branch.endswith("/")
        and SAFE_BRANCH_RE.match(branch) is not None
        and ".." not in branch
        and "@{" not in branch
    )


def validate_branch(branch: str, base: str) -> None:
    if not isinstance(branch, str):
        raise BridgeError("branch must be a string")
    if len(branch) > MAX_BRANCH:
        raise BridgeError("branch is too long")
    if not branch_name_is_safe(branch):
        raise BridgeError(f"invalid branch name: {branch!r}")
    try:
        proc = subprocess.run(
            ["git", "check-ref-format", "--branch", branch],
            capture_output=True,
            text=True,
            env=git_env(),
            timeout=10,
            check=False,
        )
    except FileNotFoundError as exc:
        raise BridgeError("git is not installed") from exc
    if proc.returncode != 0:
        raise BridgeError(f"invalid branch name: {branch!r}")
    if branch == base:
        raise BridgeError("refusing to open a PR from the default branch")
    if not branch.startswith(BRANCH_PREFIXES):
        allowed = ", ".join(BRANCH_PREFIXES)
        raise BridgeError(
            f"branch must start with one of: {allowed}"
        )


def default_branch(cwd: str) -> str:
    proc = git(cwd, "symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD")
    if proc.returncode == 0:
        name = proc.stdout.strip()
        if name.startswith("origin/"):
            name = name[len("origin/") :]
        if branch_name_is_safe(name):
            return name
    for candidate in ("main", "master"):
        probe = git(cwd, "rev-parse", "--verify", "--quiet", f"refs/remotes/origin/{candidate}")
        if probe.returncode == 0:
            return candidate
    return "main"


def _host_export_root(
    path: str, projects_root: str, mounts: list[Mount], uid: int
) -> str | None:
    """Map an agent-side path under a live mount to its host export root.

    Linked worktrees created inside the coding root record the agent-side path
    of their common git dir.  The bridge can still use that if the path is a
    subdirectory of a live export: resolve it through the mount table instead
    of trusting it as a host path.
    """
    if not path_is_under(path, projects_root):
        return None
    try:
        root, _source = resolve_export(path, projects_root, mounts, uid)
    except BridgeError:
        return None
    return os.path.realpath(root)


def _reject_symlinks(root: str, label: str, limit: int = 1_000_000) -> None:
    if not os.path.isdir(root):
        return
    count = 0
    try:
        walker = os.walk(root, followlinks=False)
        for dirpath, dirnames, filenames in walker:
            for name in dirnames + filenames:
                count += 1
                if count > limit:
                    raise BridgeError(
                        f"refusing git {label}: too many entries to validate"
                    )
                path = os.path.join(dirpath, name)
                if os.path.islink(path):
                    rel = os.path.relpath(path, root)
                    raise BridgeError(
                        f"refusing a symlinked git {label} entry: {rel}"
                    )
    except OSError as exc:
        raise BridgeError(f"could not validate git {label}: {exc}") from exc


def reject_git_storage(common: str, gitdir: str) -> None:
    """Refuse a git directory whose object/ref storage can point outside.

    The export is writable by the agent, so `.git` is untrusted input.  A
    symlink (or an alternates file) is enough to make `git` read an unexported
    host repository while running as the human.
    """
    for name in ("objects", "refs", "config", "HEAD", "packed-refs"):
        path = os.path.join(common, name)
        if os.path.islink(path):
            raise BridgeError(f"refusing a symlinked git {name}")
    for name in ("objects/info/alternates", "objects/info/http-alternates"):
        path = os.path.join(common, *name.split("/"))
        if os.path.lexists(path):
            raise BridgeError(
                "refusing a repository with git alternates; "
                "they can read objects outside the export"
            )
    _reject_symlinks(os.path.join(common, "objects"), "objects")
    _reject_symlinks(os.path.join(common, "refs"), "refs")
    if os.path.realpath(gitdir) != os.path.realpath(common):
        for name in ("HEAD", "index", "commondir", "gitdir", "packed-refs"):
            path = os.path.join(gitdir, name)
            if os.path.islink(path):
                raise BridgeError(f"refusing a symlinked worktree git {name}")


def check_git_identity(
    cwd: str,
    source_root: str,
    projects_root: str,
    mounts: list[Mount],
    uid: int,
) -> str:
    """Return the repository toplevel after checking its git dir is exported."""
    top = os.path.realpath(git_out(cwd, "rev-parse", "--show-toplevel"))
    source_root = os.path.realpath(source_root)
    if not path_is_under(top, source_root):
        raise BridgeError("repository root is outside the export")

    common = os.path.realpath(
        git_out(top, "rev-parse", "--path-format=absolute", "--git-common-dir")
    )
    gitdir = os.path.realpath(
        git_out(top, "rev-parse", "--path-format=absolute", "--git-dir")
    )
    if not path_is_under(gitdir, common):
        raise BridgeError("git directory is not under its common directory")

    allowed = [source_root]
    allowed.extend(live_export_sources(mounts, projects_root, uid))
    common_root = _host_export_root(common, projects_root, mounts, uid)
    if common_root is not None:
        allowed.append(common_root)
    check_path = common_root if common_root is not None else common
    if not any(path_is_under(check_path, root) for root in allowed):
        raise BridgeError(
            "git directory is not under an exported repository "
            "(for a linked worktree, export its main checkout too)"
        )
    reject_git_storage(common, gitdir)
    return top


# ---------------------------------------------------------------------------
# capability implementation


@dataclass(frozen=True)
class BridgeContext:
    projects_root: str
    uid: int
    allow_gid: int
    dir_fd: int
    origins_fd: int
    audit_fd: int
    log: "Log"


class Log:
    def __init__(self, fd: int | None = None):
        self.fd = fd

    def __call__(self, message: str) -> None:
        if self.fd is None:
            return
        try:
            os.write(self.fd, (message.rstrip("\n") + "\n").encode("utf-8", "replace"))
        except OSError:
            pass


def _open_dir(dir_fd: int, name: str, *, create: bool = False) -> int:
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC
    try:
        return os.open(name, flags, dir_fd=dir_fd)
    except FileNotFoundError:
        if not create:
            raise
        os.mkdir(name, 0o700, dir_fd=dir_fd)
        return os.open(name, flags, dir_fd=dir_fd)


def _read_json_file(dir_fd: int, name: str) -> dict:
    try:
        fd = os.open(
            name,
            os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC,
            dir_fd=dir_fd,
        )
    except FileNotFoundError as exc:
        raise BridgeError(
            "no recorded origin for this export; re-run `skybox` from the project"
        ) from exc
    with os.fdopen(fd, "r", encoding="utf-8", errors="replace") as fh:
        try:
            value = json.load(fh)
        except (json.JSONDecodeError, UnicodeDecodeError) as exc:
            raise BridgeError("recorded origin is corrupt; re-run `skybox`") from exc
    if not isinstance(value, dict):
        raise BridgeError("recorded origin is corrupt; re-run `skybox`")
    return value


def read_recorded_origin(ctx: BridgeContext, key: str, source_root: str) -> str:
    if not key or "/" in key or key in (".", ".."):
        raise BridgeError("invalid export name; re-run `skybox`")
    value = _read_json_file(ctx.origins_fd, key)
    recorded_source = value.get("source")
    remote = value.get("remote")
    if not isinstance(recorded_source, str) or not isinstance(remote, str):
        raise BridgeError("recorded origin is corrupt; re-run `skybox`")
    if os.path.realpath(recorded_source) != os.path.realpath(source_root):
        raise BridgeError(
            "the export changed since the remote was recorded; re-run `skybox`"
        )
    if not remote:
        raise BridgeError("the export has no origin remote")
    return remote


def audit(ctx: BridgeContext, record: dict) -> None:
    record = dict(record)
    record.setdefault("time", int(time.time()))
    try:
        os.write(
            ctx.audit_fd,
            (json.dumps(record, sort_keys=True, separators=(",", ":")) + "\n").encode(),
        )
    except OSError:
        pass


def _text_value(value: object, name: str, limit: int) -> str:
    if not isinstance(value, str):
        raise BridgeError(f"{name} must be a string")
    if "\x00" in value:
        raise BridgeError(f"{name} contains a NUL byte")
    if len(value.encode("utf-8")) > limit:
        raise BridgeError(f"{name} is longer than {limit} bytes")
    return value


def _check_title(title: str) -> None:
    if not title.strip():
        raise BridgeError("title must not be empty")
    if "\n" in title or "\r" in title:
        raise BridgeError("title must be a single line")


def gh(*args: str, input_text: str | None = None, timeout: int = 300) -> subprocess.CompletedProcess[str]:
    env = os.environ.copy()
    env.update(
        {
            "GH_HOST": "github.com",
            "GH_PROMPT_DISABLED": "1",
            "GH_NO_UPDATE_NOTIFIER": "1",
            "GH_PAGER": "cat",
            "NO_COLOR": "1",
            "CLICOLOR": "0",
            "GIT_TERMINAL_PROMPT": "0",
        }
    )
    try:
        return subprocess.run(
            ["gh", *args],
            input=input_text,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            env=env,
            timeout=timeout,
            check=False,
        )
    except FileNotFoundError as exc:
        raise BridgeError(
            "gh is not installed; install github-cli to open pull requests"
        ) from exc
    except subprocess.TimeoutExpired as exc:
        raise BridgeError("gh timed out") from exc


def _gh_output(proc: subprocess.CompletedProcess[str]) -> str:
    return (proc.stderr or proc.stdout).strip().splitlines()[-1] if (
        proc.stderr or proc.stdout
    ).strip() else f"exit {proc.returncode}"


def open_pr(ctx: BridgeContext, args: dict) -> dict[str, str]:
    if not isinstance(args, dict):
        raise BridgeError("arguments must be an object")
    unknown = set(args) - {"repo", "branch", "title", "body"}
    if unknown:
        raise BridgeError(f"unknown argument(s): {', '.join(sorted(unknown))}")

    repo = _text_value(args.get("repo"), "repo", MAX_REPO)
    branch = _text_value(args.get("branch"), "branch", MAX_BRANCH)
    title = _text_value(args.get("title"), "title", MAX_TITLE)
    body = _text_value(args.get("body"), "body", MAX_BODY)
    _check_title(title)
    if not repo.startswith("/"):
        raise BridgeError("repo must be an absolute agent-side path")

    mounts = read_mountinfo()
    source_root, source = resolve_export(repo, ctx.projects_root, mounts, ctx.uid)
    mount = find_export_mount(repo, ctx.projects_root, mounts)
    recorded = read_recorded_origin(
        ctx, os.path.basename(mount.mountpoint), source_root
    )

    top = check_git_identity(
        source, source_root, ctx.projects_root, mounts, ctx.uid
    )
    base = default_branch(top)
    validate_branch(branch, base)

    # The remote is snapshotted at export time.  `.git/config` is inside the
    # export, so the agent can edit it; the record is in a human-owned
    # directory the agent cannot write.
    current = git(top, "config", "--get-all", "remote.origin.url")
    if current.returncode != 0:
        raise BridgeError("the repository has no origin remote")
    urls = [line for line in current.stdout.splitlines() if line]
    if len(urls) != 1:
        raise BridgeError("the repository has more than one origin URL")
    if urls[0] != recorded:
        raise BridgeError(
            "remote.origin.url changed since the export; re-run `skybox`"
        )
    reject_local_url_rewrites(top)

    expanded = git(top, "remote", "get-url", "origin")
    if expanded.returncode != 0:
        raise BridgeError(f"could not resolve origin: {_gh_output(expanded)}")
    remote_url = expanded.stdout.strip()
    owner, name = parse_github_remote(remote_url)
    slug = f"{owner}/{name}"

    # Check for a working gh credential before the push, so a successful push
    # is not left without a pull request.
    if shutil.which("gh") is None:
        raise BridgeError(
            "gh is not installed; install github-cli to open pull requests"
        )
    auth = gh("auth", "status", "--hostname", "github.com", timeout=30)
    if auth.returncode != 0:
        raise BridgeError(
            "gh is not authenticated for github.com; run `gh auth login` as yourself"
        )

    local_sha = git_out(top, "rev-parse", "--verify", f"refs/heads/{branch}^{{commit}}")
    ls = git(top, "ls-remote", "--heads", remote_url, f"refs/heads/{branch}", timeout=120)
    if ls.returncode != 0:
        raise BridgeError(f"could not read the remote: {_gh_output(ls)}")
    remote_sha = ""
    for line in ls.stdout.splitlines():
        sha, _, ref = line.partition("\t")
        if ref == f"refs/heads/{branch}":
            remote_sha = sha.strip()
            break
    if remote_sha and remote_sha != local_sha:
        raise BridgeError(
            "branch already exists on the remote at a different commit; "
            "the bridge only creates branches it pushed"
        )

    if not remote_sha:
        push = git(
            top,
            "push",
            "--no-verify",
            "--porcelain",
            "--recurse-submodules=no",
            "--no-follow-tags",
            "--signed=no",
            remote_url,
            f"{branch}:refs/heads/{branch}",
            timeout=300,
        )
        if push.returncode != 0:
            raise BridgeError(f"git push failed: {_gh_output(push)}")

    existing = gh(
        "pr",
        "list",
        "--repo",
        slug,
        "--head",
        branch,
        "--state",
        "open",
        "--limit",
        "1",
        "--json",
        "url",
        timeout=60,
    )
    if existing.returncode == 0:
        try:
            rows = json.loads(existing.stdout or "[]")
        except json.JSONDecodeError:
            rows = []
        if isinstance(rows, list) and rows and isinstance(rows[0], dict):
            url = rows[0].get("url")
            if isinstance(url, str) and PULL_URL_RE.fullmatch(url):
                return {"url": url}

    created = gh(
        "pr",
        "create",
        "--repo",
        slug,
        "--head",
        branch,
        "--base",
        base,
        f"--title={title}",
        "--body-file",
        "-",
        input_text=body,
        timeout=120,
    )
    if created.returncode != 0:
        raise BridgeError(f"gh pr create failed: {_gh_output(created)}")
    for line in reversed((created.stdout + "\n" + created.stderr).splitlines()):
        match = PULL_URL_RE.search(line)
        if match:
            return {"url": match.group(0)}
    raise BridgeError("gh pr create did not print a pull-request URL")


# ---------------------------------------------------------------------------
# JSON-RPC / socket server


def _rpc_result(request_id: object, result: dict) -> dict:
    return {"jsonrpc": "2.0", "id": request_id, "result": result}


def _rpc_error(request_id: object, code: int, message: str, data: dict | None = None) -> dict:
    error: dict = {"code": code, "message": message}
    if data is not None:
        error["data"] = data
    return {"jsonrpc": "2.0", "id": request_id, "error": error}


def handle_request(ctx: BridgeContext, request: object) -> dict | None:
    if not isinstance(request, dict):
        return _rpc_error(None, -32600, "invalid request")
    if "id" not in request:
        # Notification: initialized/cancelled/progress need no answer.
        return None
    request_id = request.get("id")
    method = request.get("method")
    if method == "ping":
        return _rpc_result(request_id, {})
    if method != "tools/call":
        return _rpc_error(request_id, -32601, f"method not found: {method!r}")
    params = request.get("params")
    if not isinstance(params, dict):
        return _rpc_error(request_id, -32602, "params must be an object")
    if params.get("name") != "open_pr":
        return _rpc_error(request_id, -32602, "unknown tool")
    args = params.get("arguments")
    if not isinstance(args, dict):
        return _rpc_error(request_id, -32602, "arguments must be an object")

    try:
        result = open_pr(ctx, args)
    except BridgeError as exc:
        audit(
            ctx,
            {
                "ok": False,
                "kind": exc.kind,
                "error": str(exc)[:500],
                "repo": str(args.get("repo", ""))[:MAX_REPO],
                "branch": str(args.get("branch", ""))[:MAX_BRANCH],
            },
        )
        if exc.kind == "not-exported":
            return _rpc_error(
                request_id, exc.code, str(exc), {"skybox": "not-exported"}
            )
        return _rpc_result(
            request_id,
            {
                "content": [{"type": "text", "text": str(exc)}],
                "isError": True,
            },
        )
    except Exception as exc:  # noqa: BLE001 - keep the bridge alive
        audit(ctx, {"ok": False, "kind": "internal", "error": type(exc).__name__})
        ctx.log("unexpected error:\n" + traceback.format_exc())
        return _rpc_result(
            request_id,
            {
                "content": [
                    {
                        "type": "text",
                        "text": "skybox bridge internal error; see the bridge log",
                    }
                ],
                "isError": True,
            },
        )

    audit(
        ctx,
        {
            "ok": True,
            "repo": str(args.get("repo", ""))[:MAX_REPO],
            "branch": str(args.get("branch", ""))[:MAX_BRANCH],
            "url": result.get("url", "")[:MAX_URL],
        },
    )
    return _rpc_result(
        request_id,
        {
            "content": [
                {
                    "type": "text",
                    "text": json.dumps(result, sort_keys=True),
                }
            ],
            "isError": False,
        },
    )


def _peer_uid(conn: socket.socket) -> int | None:
    try:
        raw = conn.getsockopt(
            socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i")
        )
    except OSError:
        return None
    _pid, uid, _gid = struct.unpack("3i", raw)
    return uid


def _serve_connection(ctx: BridgeContext, conn: socket.socket) -> None:
    uid = _peer_uid(conn)
    if uid != ctx.uid:
        ctx.log(f"rejected peer uid {uid!r}; expected {ctx.uid}")
        return
    conn.settimeout(30)
    with conn.makefile("rwb") as stream:
        line = stream.readline(MAX_REQUEST + 1)
        if len(line) > MAX_REQUEST:
            response = _rpc_error(None, -32600, "request too large")
        else:
            try:
                request = json.loads(line)
            except (json.JSONDecodeError, UnicodeDecodeError):
                response = _rpc_error(None, -32700, "parse error")
            else:
                response = handle_request(ctx, request)
        if response is not None:
            stream.write(json.dumps(response, separators=(",", ":")).encode() + b"\n")
            stream.flush()


def _parent_alive(pid: int) -> bool:
    """True while the `skybox` client that started this bridge is alive.

    The bridge is started with `setsid`, so it is reparented to init and cannot
    use getppid().  Watching the recorded PID keeps the default lifetime
    session-bound; `--parent-pid 0` disables the check for a systemd user unit.
    """
    if pid <= 1:
        return True
    try:
        os.stat(f"/proc/{pid}")
    except OSError:
        return False
    return True


def serve(args: argparse.Namespace) -> None:
    socket_path = os.path.abspath(args.socket)
    bridge_dir = os.path.dirname(socket_path)
    name = os.path.basename(socket_path)
    if not (name.startswith(SOCKET_PREFIX) and name.endswith(SOCKET_SUFFIX)):
        raise BridgeError(
            f"socket must be named {SOCKET_PREFIX}<pid>{SOCKET_SUFFIX}"
        )
    try:
        st = os.stat(bridge_dir)
    except OSError as exc:
        raise BridgeError(f"bridge directory is missing: {bridge_dir}") from exc
    if not stat.S_ISDIR(st.st_mode):
        raise BridgeError(f"bridge path is not a directory: {bridge_dir}")
    if st.st_uid != os.getuid():
        raise BridgeError("bridge directory is not owned by the bridge user")
    if st.st_gid != args.allow_gid:
        raise BridgeError(
            "bridge directory must be group-owned by the agent's effective group"
        )
    if stat.S_IMODE(st.st_mode) != 0o750:
        raise BridgeError("bridge directory must have mode 0750")

    dir_fd = os.open(
        bridge_dir,
        os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC,
    )
    try:
        origins_fd = _open_dir(dir_fd, "origins", create=True)
        audit_fd = os.open(
            "audit.log",
            os.O_WRONLY | os.O_CREAT | os.O_APPEND | os.O_NOFOLLOW | os.O_CLOEXEC,
            0o600,
            dir_fd=dir_fd,
        )
    except OSError as exc:
        os.close(dir_fd)
        raise BridgeError(f"could not open bridge state: {exc}") from exc

    log_fd = os.dup(2)
    log = Log(log_fd)
    ctx = BridgeContext(
        projects_root=os.path.normpath(args.projects_root),
        uid=args.allow_uid,
        allow_gid=args.allow_gid,
        dir_fd=dir_fd,
        origins_fd=origins_fd,
        audit_fd=audit_fd,
        log=log,
    )

    server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    bound_ino: int | None = None
    stopping = False

    def stop(_signum: int, _frame: object) -> None:
        nonlocal stopping
        stopping = True
        try:
            server.close()
        except OSError:
            pass

    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    signal.signal(signal.SIGHUP, stop)

    try:
        try:
            os.unlink(socket_path)
        except FileNotFoundError:
            pass
        server.bind(socket_path)
        bound_ino = os.stat(socket_path).st_ino
        os.chmod(socket_path, 0o660)
        os.chown(socket_path, -1, args.allow_gid)
        server.listen(8)
        server.settimeout(2.0)
        log(f"listening on {socket_path} (uid {args.allow_uid})")

        while not stopping:
            if not _parent_alive(args.parent_pid):
                log("skybox client exited; stopping")
                break
            try:
                conn, _addr = server.accept()
            except socket.timeout:
                continue
            except OSError:
                if stopping:
                    break
                continue
            try:
                _serve_connection(ctx, conn)
            except (BrokenPipeError, ConnectionResetError, socket.timeout):
                pass
            except Exception:  # noqa: BLE001 - one client must not kill the bridge
                log("connection error:\n" + traceback.format_exc())
            finally:
                try:
                    conn.close()
                except OSError:
                    pass
    finally:
        try:
            server.close()
        except OSError:
            pass
        if bound_ino is not None:
            try:
                if os.stat(socket_path).st_ino == bound_ino:
                    os.unlink(socket_path)
            except OSError:
                pass
        for fd in (audit_fd, origins_fd, dir_fd, log_fd):
            try:
                os.close(fd)
            except OSError:
                pass


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        prog="skybox-bridge",
        description="human-owned executor for skybox agent capabilities",
    )
    parser.add_argument("--socket", required=True, help="Unix socket path")
    parser.add_argument("--allow-uid", type=int, required=True, help="agent uid")
    parser.add_argument(
        "--allow-gid",
        type=int,
        required=True,
        help="service effective gid (Group=agent-workspace)",
    )
    parser.add_argument(
        "--projects-root", default=DEFAULT_PROJECTS_ROOT, help="skybox coding root"
    )
    parser.add_argument(
        "--parent-pid",
        type=int,
        default=0,
        help="exit when this PID is gone (0 = never; for systemd --user)",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    try:
        serve(args)
    except BridgeError as exc:
        print(f"skybox-bridge: {exc}", file=sys.stderr)
        return 1
    except OSError as exc:
        print(f"skybox-bridge: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
