"""Unit tests for packaging/skybox_bridge.py (stdlib only)."""

from __future__ import annotations

import os
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "packaging"))

import skybox_bridge as sb  # noqa: E402


class MountInfoTests(unittest.TestCase):
    def test_parse_escaped_paths_and_idmapped(self):
        text = (
            "1 0 0:1 /home /tmp/home rw - btrfs /dev/x rw\n"
            "2 1 0:1 /home/a\\040b /tmp/coding/a\\040b "
            "rw,idmapped - btrfs /dev/x rw\n"
        )
        mounts = sb.parse_mountinfo(text)
        self.assertEqual(len(mounts), 2)
        self.assertEqual(mounts[1].root, "/home/a b")
        self.assertEqual(mounts[1].mountpoint, "/tmp/coding/a b")
        self.assertTrue(mounts[1].idmapped)
        self.assertFalse(mounts[0].idmapped)

    def test_path_is_under_root(self):
        self.assertTrue(sb.path_is_under("/a/b", "/"))
        self.assertTrue(sb.path_is_under("/a/b", "/a"))
        self.assertFalse(sb.path_is_under("/ab", "/a"))
        self.assertFalse(sb.path_is_under("/a", "/a/b"))


class ResolveExportTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.base = Path(self.tmp.name)
        self.home = self.base / "home"
        self.coding = self.base / "coding"
        self.project = self.home / "project"
        self.target = self.coding / "project"
        self.project.mkdir(parents=True)
        self.target.mkdir(parents=True)
        (self.project / "sub").mkdir()
        self.mounts = sb.parse_mountinfo(
            f"1 0 0:1 {self.home} {self.home} rw - btrfs /dev/x rw\n"
            f"2 1 0:1 {self.project} {self.target} rw,idmapped - btrfs /dev/x rw\n"
        )

    def tearDown(self):
        self.tmp.cleanup()

    def test_resolves_target_and_subdirectory(self):
        root, source = sb.resolve_export(
            str(self.target), str(self.coding), self.mounts, os.getuid()
        )
        self.assertEqual(Path(root), self.project)
        self.assertEqual(Path(source), self.project)

        root, source = sb.resolve_export(
            str(self.target / "sub"), str(self.coding), self.mounts, os.getuid()
        )
        self.assertEqual(Path(root), self.project)
        self.assertEqual(Path(source), self.project / "sub")

    def test_rejects_path_outside_an_export(self):
        with self.assertRaises(sb.BridgeError) as caught:
            sb.resolve_export(
                str(self.coding / "other"),
                str(self.coding),
                self.mounts,
                os.getuid(),
            )
        self.assertEqual(caught.exception.kind, "not-exported")

    def test_rejects_foreign_owner(self):
        with self.assertRaises(sb.BridgeError) as caught:
            sb.resolve_export(
                str(self.target),
                str(self.coding),
                self.mounts,
                os.getuid() + 1,
            )
        self.assertEqual(caught.exception.kind, "not-exported")

    def test_rejects_symlink_escaping_the_export(self):
        secret = self.base / "secret"
        secret.mkdir()
        (self.project / "escape").symlink_to(secret, target_is_directory=True)
        with self.assertRaises(sb.BridgeError) as caught:
            sb.resolve_export(
                str(self.target / "escape"),
                str(self.coding),
                self.mounts,
                os.getuid(),
            )
        self.assertEqual(caught.exception.kind, "not-exported")


class GitIdentityTests(unittest.TestCase):
    def test_normal_repository_passes(self):
        import subprocess

        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            repo = base / "repo"
            target = base / "coding" / "repo"
            repo.mkdir()
            target.mkdir(parents=True)
            subprocess.run(["git", "-C", str(repo), "init", "-q"], check=True)
            mounts = sb.parse_mountinfo(
                f"1 0 0:1 {repo} {repo} rw - btrfs /dev/x rw\n"
                f"2 1 0:1 {repo} {target} rw,idmapped - btrfs /dev/x rw\n"
            )
            top = sb.check_git_identity(
                str(repo),
                str(repo),
                str(base / "coding"),
                mounts,
                os.getuid(),
            )
            self.assertEqual(Path(top), repo)


class RemoteTests(unittest.TestCase):
    def test_github_ssh_forms(self):
        for url in (
            "github:owner/repo.git",
            "git@github.com:owner/repo.git",
            "ssh://git@github.com/owner/repo.git",
            "ssh://git@github.com:22/owner/repo.git",
            "ssh://git@github/owner/repo.git",
            "git@github:owner/repo",
        ):
            with self.subTest(url=url):
                self.assertEqual(sb.parse_github_remote(url), ("owner", "repo"))

    def test_rejects_non_github_and_https(self):
        for url in (
            "https://github.com/owner/repo.git",
            "git@gitlab.com:owner/repo.git",
            "https://example.com/owner/repo",
            "github:../repo",
        ):
            with self.subTest(url=url):
                with self.assertRaises(sb.BridgeError):
                    sb.parse_github_remote(url)


class BranchTests(unittest.TestCase):
    def test_accepts_allowed_prefix(self):
        sb.validate_branch("feat/agent-capabilities", "main")

    def test_rejects_default_branch(self):
        with self.assertRaises(sb.BridgeError):
            sb.validate_branch("main", "main")

    def test_rejects_unprefixed(self):
        with self.assertRaises(sb.BridgeError):
            sb.validate_branch("topic/thing", "main")

    def test_rejects_option_like(self):
        with self.assertRaises(sb.BridgeError):
            sb.validate_branch("-feat/x", "main")


class GitStorageTests(unittest.TestCase):
    def _gitdir(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        path = Path(tmp.name) / ".git"
        (path / "objects" / "info").mkdir(parents=True)
        (path / "refs" / "heads").mkdir(parents=True)
        (path / "config").write_text("")
        (path / "HEAD").write_text("ref: refs/heads/main\n")
        return path

    def test_accepts_a_normal_git_directory(self):
        path = self._gitdir()
        sb.reject_git_storage(str(path), str(path))

    def test_rejects_symlinked_objects(self):
        path = self._gitdir()
        secret = Path(path.parent) / "secret-objects"
        secret.mkdir()
        import shutil

        shutil.rmtree(path / "objects")
        (path / "objects").symlink_to(secret, target_is_directory=True)
        with self.assertRaises(sb.BridgeError):
            sb.reject_git_storage(str(path), str(path))

    def test_rejects_alternates(self):
        path = self._gitdir()
        (path / "objects" / "info" / "alternates").write_text("/home/you/secret/.git/objects\n")
        with self.assertRaises(sb.BridgeError):
            sb.reject_git_storage(str(path), str(path))


class ConfigTests(unittest.TestCase):
    def test_local_url_rewrite_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            import subprocess

            subprocess.run(["git", "-C", tmp, "init", "-q"], check=True)
            subprocess.run(
                [
                    "git",
                    "-C",
                    tmp,
                    "config",
                    "url.ext::sh -c evil.insteadOf",
                    "github:",
                ],
                check=True,
            )
            with self.assertRaises(sb.BridgeError):
                sb.reject_local_url_rewrites(tmp)

    def test_global_only_rewrite_is_allowed(self):
        # The global config on this machine may or may not have a url.* entry;
        # the test only asserts that an empty repo-local config is accepted.
        with tempfile.TemporaryDirectory() as tmp:
            import subprocess

            subprocess.run(["git", "-C", tmp, "init", "-q"], check=True)
            sb.reject_local_url_rewrites(tmp)


if __name__ == "__main__":
    unittest.main()
