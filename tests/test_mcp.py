"""Unit tests for packaging/skybox_mcp.py (stdlib only)."""

from __future__ import annotations

import json
import os
import socket
import sys
import tempfile
import threading
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "packaging"))

import skybox_mcp as mcp  # noqa: E402


class FakeClient:
    def __init__(self, result=None, error=None):
        self.result = result
        self.error = error
        self.seen = None

    def call(self, arguments):
        self.seen = arguments
        if self.error is not None:
            raise mcp.ToolError(self.error)
        return self.result


class JsonRpcTests(unittest.TestCase):
    def test_initialize_echoes_requested_protocol(self):
        response = mcp.handle_request(
            {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {"protocolVersion": "2025-11-25"},
            },
            FakeClient(),
        )
        self.assertEqual(response["result"]["protocolVersion"], "2025-11-25")
        self.assertIn("tools", response["result"]["capabilities"])

    def test_tools_list_works_without_a_bridge(self):
        response = mcp.handle_request(
            {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
            FakeClient(),
        )
        self.assertEqual(response["result"]["tools"][0]["name"], "open_pr")

    def test_tool_call_returns_url(self):
        client = FakeClient(
            result={
                "content": [
                    {"type": "text", "text": '{"url":"https://github.com/o/r/pull/1"}'}
                ],
                "isError": False,
            }
        )
        response = mcp.handle_request(
            {
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {"name": "open_pr", "arguments": {"repo": "/x"}},
            },
            client,
        )
        self.assertFalse(response["result"]["isError"])
        self.assertIn("pull/1", response["result"]["content"][0]["text"])

    def test_tool_error_is_a_result_not_a_transport_error(self):
        response = mcp.handle_request(
            {
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {"name": "open_pr", "arguments": {}},
            },
            FakeClient(error="nope"),
        )
        self.assertTrue(response["result"]["isError"])
        self.assertEqual(response["result"]["content"][0]["text"], "nope")

    def test_unknown_tool_is_a_protocol_error(self):
        response = mcp.handle_request(
            {
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {"name": "gh_api", "arguments": {}},
            },
            FakeClient(),
        )
        self.assertEqual(response["error"]["code"], -32602)


class BridgeSocketTests(unittest.TestCase):
    def _server(self, handler):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        user_dir = Path(tmp.name) / str(os.getuid())
        user_dir.mkdir()
        path = user_dir / "bridge-1.sock"
        server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        server.bind(str(path))
        server.listen(1)
        self.addCleanup(server.close)

        def run():
            try:
                conn, _ = server.accept()
            except OSError:
                return
            with conn:
                data = b""
                while b"\n" not in data:
                    chunk = conn.recv(65536)
                    if not chunk:
                        return
                    data += chunk
                request = json.loads(data.split(b"\n", 1)[0])
                conn.sendall(json.dumps(handler(request)).encode() + b"\n")

        thread = threading.Thread(target=run, daemon=True)
        thread.start()
        self.addCleanup(thread.join, 1)
        return tmp.name

    def test_forwards_to_bridge(self):
        def handler(request):
            self.assertEqual(request["method"], "tools/call")
            self.assertEqual(request["params"]["name"], "open_pr")
            return {
                "jsonrpc": "2.0",
                "id": request["id"],
                "result": {
                    "content": [{"type": "text", "text": '{"url":"u"}'}],
                    "isError": False,
                },
            }

        root = self._server(handler)
        result = mcp.BridgeClient(root=root).call({"repo": "/x"})
        self.assertEqual(result["content"][0]["text"], '{"url":"u"}')

    def test_not_exported_means_no_live_export(self):
        def handler(request):
            return {
                "jsonrpc": "2.0",
                "id": request["id"],
                "error": {
                    "code": -32000,
                    "message": "not a live skybox export",
                    "data": {"skybox": "not-exported"},
                },
            }

        root = self._server(handler)
        with self.assertRaises(mcp.ToolError) as caught:
            mcp.BridgeClient(root=root).call({"repo": "/x"})
        self.assertIn("live skybox export", str(caught.exception))

    def test_no_bridge_is_a_clean_error(self):
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaises(mcp.ToolError) as caught:
                mcp.BridgeClient(root=tmp).call({"repo": "/x"})
            self.assertIn("no skybox bridge", str(caught.exception))


if __name__ == "__main__":
    unittest.main()
