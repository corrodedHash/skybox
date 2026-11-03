#!/usr/bin/env python3
"""skybox-mcp — the sandbox-side, untrusted half of the capability bridge.

OpenCode starts this process as `opencode-agent` when the *server* starts,
which can be before any `skybox` session exists.  It therefore answers MCP
`initialize` and `tools/list` on its own and connects to the bridge lazily on
`tools/call`.  It contains no credentials and no policy: the bridge validates
every call.

If no bridge is listening it advertises the tool anyway and returns a clean
tool error when called.  That is why a bare `socat STDIO UNIX-CONNECT:...` is
not enough.
"""

from __future__ import annotations

import json
import os
import socket
import stat
import sys

# D4: the package version lives in packaging/PKGBUILD; this is not it.
SERVER_VERSION = "unversioned"
DEFAULT_BRIDGES = "/var/lib/opencode-agent/coding/.bridges"
SOCKET_SUFFIX = ".sock"
MAX_RESPONSE = 1_048_576

SUPPORTED_PROTOCOLS = {
    "2024-11-05",
    "2025-03-26",
    "2025-06-18",
    "2025-11-25",
}
DEFAULT_PROTOCOL = "2025-06-18"

INSTRUCTIONS = (
    "The skybox capability bridge can push a branch from an exported repository "
    "and open a pull request using the human's own credentials. It is a narrow "
    "bridge, not a general GitHub client: only `open_pr` is available, only "
    "repository paths under a live skybox export are accepted, and the branch "
    "must use an allowed prefix and not already exist at a different commit."
)

TOOL = {
    "name": "open_pr",
    "description": (
        "Push a local branch from an exported repository and open a GitHub pull "
        "request. `repo` is the agent-side path (the current workspace or a "
        "subdirectory of it), not the host path. The bridge pushes with the "
        "human's SSH credentials and creates the PR with their `gh` login. "
        "The branch must start with feat/, fix/, docs/, chore/, refactor/, "
        "test/, perf/, build/, ci/ or style/; it must not be the default branch; "
        "and it must not already exist on the remote at a different commit. "
        "Returns the pull-request URL."
    ),
    "inputSchema": {
        "type": "object",
        "properties": {
            "repo": {
                "type": "string",
                "description": (
                    "Absolute agent-side path of the exported repository, "
                    "usually the current workspace."
                ),
                "maxLength": 4096,
            },
            "branch": {
                "type": "string",
                "description": "Local branch to push (not the default branch).",
                "maxLength": 200,
            },
            "title": {
                "type": "string",
                "description": "Pull-request title (single line).",
                "maxLength": 256,
            },
            "body": {
                "type": "string",
                "description": "Pull-request body in Markdown.",
                "maxLength": 65536,
            },
        },
        "required": ["repo", "branch", "title", "body"],
        "additionalProperties": False,
    },
    "annotations": {
        "title": "Open a pull request",
        "readOnlyHint": False,
        "destructiveHint": False,
        "idempotentHint": False,
        "openWorldHint": True,
    },
}


class ToolError(Exception):
    """A tool-level failure shown to the model."""


class BridgeUnavailable(Exception):
    """Connection failure; another bridge may still serve the request."""


def bridge_sockets(root: str) -> list[str]:
    try:
        entries = list(os.scandir(root))
    except OSError:
        return []
    paths: list[str] = []
    for entry in entries:
        try:
            if entry.is_dir(follow_symlinks=False):
                try:
                    children = list(os.scandir(entry.path))
                except OSError:
                    continue
                for child in children:
                    if child.name.endswith(SOCKET_SUFFIX) and stat.S_ISSOCK(
                        child.stat(follow_symlinks=False).st_mode
                    ):
                        paths.append(child.path)
            elif entry.name.endswith(SOCKET_SUFFIX) and stat.S_ISSOCK(
                entry.stat(follow_symlinks=False).st_mode
            ):
                paths.append(entry.path)
        except OSError:
            continue
    return sorted(paths)


class BridgeClient:
    def __init__(self, root: str | None = None):
        self.root = (
            root
            or os.environ.get("SKYBOX_BRIDGES")
            or DEFAULT_BRIDGES
        )

    def call(self, arguments: dict) -> dict:
        paths = bridge_sockets(self.root)
        if not paths:
            raise ToolError(
                "no skybox bridge for this session — run `skybox` from the "
                "project checkout to expose it"
            )
        not_exported: list[str] = []
        unavailable: list[str] = []
        for path in paths:
            try:
                response = self._rpc(
                    path,
                    {
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "tools/call",
                        "params": {"name": "open_pr", "arguments": arguments},
                    },
                )
            except BridgeUnavailable as exc:
                unavailable.append(f"{os.path.dirname(path)}: {exc}")
                continue
            except ToolError:
                raise
            error = response.get("error")
            if isinstance(error, dict):
                data = error.get("data")
                if isinstance(data, dict) and data.get("skybox") == "not-exported":
                    not_exported.append(str(error.get("message", "")))
                    continue
                raise ToolError(str(error.get("message", "skybox bridge error")))
            result = response.get("result")
            if not isinstance(result, dict):
                raise ToolError("skybox bridge returned no result")
            if result.get("isError"):
                raise ToolError(_content_text(result) or "skybox bridge failed")
            return result
        if unavailable and not not_exported:
            raise ToolError(
                "no running skybox bridge for this session — run `skybox` from "
                "the project checkout"
            )
        raise ToolError(
            "this repository is not a live skybox export; run `skybox` from the "
            "project checkout"
        )

    def _rpc(self, path: str, request: dict) -> dict:
        payload = (json.dumps(request, separators=(",", ":")) + "\n").encode()
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
                sock.settimeout(2)
                sock.connect(path)
                sock.settimeout(600)
                sock.sendall(payload)
                chunks: list[bytes] = []
                total = 0
                while True:
                    data = sock.recv(65536)
                    if not data:
                        break
                    total += len(data)
                    if total > MAX_RESPONSE:
                        raise ToolError("skybox bridge response is too large")
                    chunks.append(data)
                    if b"\n" in data:
                        break
        except TimeoutError as exc:
            raise BridgeUnavailable("timed out") from exc
        except OSError as exc:
            raise BridgeUnavailable(str(exc)) from exc
        raw = b"".join(chunks).split(b"\n", 1)[0]
        if not raw:
            raise BridgeUnavailable("bridge closed the connection")
        try:
            response = json.loads(raw.decode("utf-8", "replace"))
        except json.JSONDecodeError as exc:
            raise ToolError("skybox bridge sent invalid JSON") from exc
        if not isinstance(response, dict):
            raise ToolError("skybox bridge sent an invalid response")
        return response


def _content_text(result: dict) -> str:
    content = result.get("content")
    if not isinstance(content, list):
        return ""
    parts = [
        item.get("text", "")
        for item in content
        if isinstance(item, dict) and item.get("type") == "text"
    ]
    return "\n".join(part for part in parts if isinstance(part, str))


def _result(request_id: object, value: dict) -> dict:
    return {"jsonrpc": "2.0", "id": request_id, "result": value}


def _error(request_id: object, code: int, message: str) -> dict:
    return {
        "jsonrpc": "2.0",
        "id": request_id,
        "error": {"code": code, "message": message},
    }


def handle_request(request: object, client: BridgeClient) -> dict | None:
    if not isinstance(request, dict):
        return _error(None, -32600, "invalid request")
    if "id" not in request:
        return None
    request_id = request.get("id")
    method = request.get("method")

    if method == "initialize":
        params = request.get("params")
        requested = params.get("protocolVersion") if isinstance(params, dict) else None
        version = requested if requested in SUPPORTED_PROTOCOLS else DEFAULT_PROTOCOL
        return _result(
            request_id,
            {
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": False}},
                "serverInfo": {"name": "skybox", "version": SERVER_VERSION},
                "instructions": INSTRUCTIONS,
            },
        )
    if method == "ping":
        return _result(request_id, {})
    if method == "tools/list":
        return _result(request_id, {"tools": [TOOL]})
    if method == "tools/call":
        params = request.get("params")
        if not isinstance(params, dict):
            return _error(request_id, -32602, "params must be an object")
        if params.get("name") != "open_pr":
            return _error(request_id, -32602, "unknown tool")
        arguments = params.get("arguments")
        if not isinstance(arguments, dict):
            return _error(request_id, -32602, "arguments must be an object")
        try:
            result = client.call(arguments)
        except ToolError as exc:
            return _result(
                request_id,
                {
                    "content": [{"type": "text", "text": str(exc)}],
                    "isError": True,
                },
            )
        if not isinstance(result, dict):
            return _result(
                request_id,
                {
                    "content": [
                        {
                            "type": "text",
                            "text": "skybox bridge returned an invalid result",
                        }
                    ],
                    "isError": True,
                },
            )
        return _result(request_id, result)
    if method == "resources/list":
        return _result(request_id, {"resources": []})
    if method == "prompts/list":
        return _result(request_id, {"prompts": []})
    if method == "notifications/initialized":
        return None
    return _error(request_id, -32601, f"method not found: {method!r}")


def _write(response: object) -> None:
    sys.stdout.write(json.dumps(response, separators=(",", ":")) + "\n")
    sys.stdout.flush()


def main() -> int:
    client = BridgeClient()
    for line in sys.stdin:
        if not line.strip():
            continue
        try:
            request = json.loads(line)
        except json.JSONDecodeError:
            _write(_error(None, -32700, "parse error"))
            continue
        if isinstance(request, list):
            responses = [
                response
                for item in request
                if (response := handle_request(item, client)) is not None
            ]
            if responses:
                _write(responses)
            continue
        response = handle_request(request, client)
        if response is not None:
            _write(response)
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except BrokenPipeError:
        raise SystemExit(0)
