"""Local fixtures for the ignored Rust codex_server::tests::loopback_roundtrip test.

Run from src-tauri with:
  cargo test --lib codex_server::tests::loopback_roundtrip -- --ignored --exact

Only the test child sees the temporary HOME and CODEX_HOME. No real key, account,
model provider or desktop controller is needed. Never print HTTP request bodies.
"""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.send_error(404)

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == "/v1/responses":
            self.model(request)
            return
        if self.path not in ("/mcp/1", "/mcp/2"):
            self.server.unexpected = True
            self.send_error(404)
            return
        round_id = self.path[-1]
        if self.headers.get("Authorization") != "Bearer fixture-only-diehao-" + round_id:
            self.server.unexpected = True
            self.send_error(401)
            return
        method = request["method"]
        if "id" not in request:
            self.send_response(202)
            self.end_headers()
            return
        if method == "initialize":
            result = {
                "protocolVersion": request["params"]["protocolVersion"],
                "serverInfo": {"name": "diehao", "version": "1.0.0"},
                "capabilities": {"tools": {}},
            }
        elif method == "tools/list":
            result = {"tools": [{"name": "fixture", "description": "Local test",
                                 "inputSchema": {"type": "object", "properties": {}}}]}
        elif method == "tools/call" and request["params"]["name"] == "fixture":
            self.server.calls.append(round_id)
            result = {"content": [{"type": "text", "text": "verified-" + round_id}], "isError": False}
        elif method == "resources/list":
            result = {"resources": []}
        elif method == "resources/templates/list":
            result = {"resourceTemplates": []}
        else:
            self.server.unexpected = True
            self.send_error(400)
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}).encode())

    def model(self, request):
        self.server.responses += 1
        if request.get("model") != self.server.expected_model:
            self.server.unexpected = True
        turn = str((self.server.responses + 1) // 2)
        if self.server.responses > 4:
            self.server.unexpected = True
            self.send_error(400)
            return
        items = request["input"]
        tools = request.get("tools", [])
        live = any(tool.get("type") == "web_search" and tool.get("external_web_access") is True
                   for tool in tools)
        self.server.live_search.append(live)
        for tool in tools:
            name = tool.get("name", "")
            if name in {"exec_command", "shell", "apply_patch", "view_image"} or "unrelated" in name:
                self.server.unexpected = True
        if turn == "2" and "fixture-prompt-1" not in json.dumps(items):
            self.server.unexpected = True
        if self.server.responses % 2:
            item = {"type": "function_call", "id": "tc" + turn, "call_id": "call" + turn,
                    "namespace": "mcp__diehao", "name": "fixture", "arguments": "{}"}
        else:
            if "verified-" + turn not in json.dumps(items):
                self.server.unexpected = True
            item = {"id": "msg" + turn, "role": "assistant", "type": "message",
                    "content": [{"type": "output_text", "text": "answer-" + turn}],
                    "phase": "final_answer"}
        rid = "resp" + str(self.server.responses)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()

        def emit(kind, **data):
            event = json.dumps({"type": kind, **data})
            self.wfile.write(("data: " + event + "\n\n").encode())

        emit("response.created", response={"id": rid})
        if item["type"] == "message":
            # The provider runs search. A search item must not replace or pollute the reply.
            search = {"type": "web_search_call", "id": "ws" + turn,
                      "action": {"type": "search", "query": "fixture public information"}}
            emit("response.output_item.added", item={**search, "status": "in_progress"})
            emit("response.output_item.done", item={**search, "status": "completed"})
            emit("response.output_item.added", item={**item, "content": []})
            emit("response.output_text.delta", delta="answer-")
            emit("response.output_text.delta", delta=turn)
        else:
            emit("response.output_item.added", item=item)
        emit("response.output_item.done", item=item)
        emit("response.completed", response={"id": rid, "usage": {"input_tokens": 1,
                                                                  "output_tokens": 1,
                                                                  "total_tokens": 2}})


def run(model=None):
    binary = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="diehao-codex-test-") as tmp, \
            ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        home = Path(tmp).resolve()
        project = home / "project"
        project.mkdir()
        url = f"http://127.0.0.1:{server.server_port}"
        # An unrelated MCP entry must never be contacted or exposed to the model.
        config = f'''model_provider="mock_local"
model="gpt-6.3-astra"
web_search="disabled"
[model_providers.mock_local]
name="mock_local"
wire_api="responses"
base_url="{url}/v1"
[mcp_servers.unrelated]
url="{url}/unexpected"
[mcp_servers.unrelated_stdio]
command="{Path(sys.executable).as_posix()}"
args=['-c', 'open("unwanted-mcp-start", "w").close()']
cwd="{project.as_posix()}"
'''
        (home / "config.toml").write_text(config)
        env = {k: os.environ[k] for k in ("PATH", "SYSTEMROOT", "LD_LIBRARY_PATH", "DYLD_FALLBACK_LIBRARY_PATH")
               if k in os.environ}
        env.update(HOME=str(home), CODEX_HOME=str(home), USERPROFILE=str(home),
                   NO_PROXY="*", DIEHAO_TEST_CODEX_URL=url)
        if model:
            env["DIEHAO_TEST_CODEX_MODEL"] = model
        server.expected_model = model or "gpt-6.3-astra"
        server.responses, server.calls, server.unexpected = 0, [], False
        server.live_search = []
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            subprocess.run([str(binary), "--ignored", "--exact", "codex_server::tests::loopback_roundtrip"],
                           cwd=project, env=env, timeout=60, check=True)
        finally:
            server.shutdown()
        assert not (project / "unwanted-mcp-start").exists(), "Unrelated stdio MCP launched"
        assert not server.unexpected and server.calls == ["1", "2"] and server.responses == 4
        assert all(server.live_search), f"Missing live search on start or resume: {server.live_search}"
        assert (home / "config.toml").read_text() == config
        for path in home.rglob("*"):
            if path.is_file() and not path.is_symlink():
                assert b"fixture-only-diehao-" not in path.read_bytes(), "MCP credential persisted"


if __name__ == "__main__":
    run("gpt-5.2")  # explicit model using standard Responses
    run()  # configured model defaulting to Responses Lite
