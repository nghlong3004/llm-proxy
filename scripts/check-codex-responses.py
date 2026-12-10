#!/usr/bin/env python3
"""Run real Codex CLI 0.175.0 against a proxy and synthetic Responses backend.

    unshare -Urn sh -c 'ip link set lo up && exec python3 -I scripts/check-codex-responses.py'

Use --stub-only to test the CLI's wire contract without a built proxy, or --binary
for a different build. The script requires a loopback-only network namespace.
No production settings, credentials, provider, or repository worktree are used.
"""

import argparse
import json
import os
from pathlib import Path
import shutil
import signal
import socket
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.request import ProxyHandler, Request, build_opener
import uuid


ROOT = Path(__file__).resolve().parents[1]
MODEL = "gpt-5.5"
CLIENT_TOKEN = "synthetic-client-only"
UPSTREAM_TOKEN = "synthetic-upstream-only"
MARKER = "CODEX_RESPONSES_SMOKE_DONE"
PATCH = "*** Begin Patch\n*** Update File: fixture.txt\n@@\n-before\n+after\n*** End Patch"
REASONING = {"type": "reasoning", "id": "rs_fixture", "summary": [],
             "encrypted_content": "synthetic-reasoning-only"}
HTTP = build_opener(ProxyHandler({}))
MAX_BODY = 1024 * 1024
COMPACTABLE = (
    "running 16 tests\n"
    + "".join(f"test fixture::case_{i} ... ok\n" for i in range(16))
    + "test result: ok. 16 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n"
)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def private_write(path, data):
    path.write_text(data, encoding="utf-8")
    path.chmod(0o600)


def env_for(home):
    return {
        "HOME": str(home), "PATH": "/usr/bin:/bin", "TERM": "dumb", "LANG": "C.UTF-8",
        "XDG_CONFIG_HOME": str(home / ".config"), "XDG_CACHE_HOME": str(home / ".cache"),
        "XDG_DATA_HOME": str(home / ".local/share"), "XDG_STATE_HOME": str(home / ".local/state"),
        "GIT_CONFIG_NOSYSTEM": "1",
    }


def install_account(state):
    account, generation = str(uuid.uuid4()), str(uuid.uuid4())
    (state / "credentials").mkdir(mode=0o700)
    private_write(state / "accounts.json", json.dumps({
        "version": 1, "active": {"codex": account}, "accounts": [{
            "provider": "codex", "id": account, "name": "mock-only",
            "subject": "mock-user", "workspace": "mock-workspace",
            "generation": generation, "status": {"kind": "available"},
        }],
    }))
    private_write(state / "credentials" / f"{account}-{generation}.json", json.dumps({
        "access_token": UPSTREAM_TOKEN, "refresh_token": "synthetic-refresh-only",
        "id_token": None, "expires_at": int(time.time()) + 3600,
        "subject": "mock-user", "account_id": "mock-workspace", "generation": generation,
    }))


def configure_client(codex_home, base):
    # Minimal local fixture for the pinned schema, not a downloaded model catalog:
    # https://github.com/openai/codex/blob/rust-v0.175.0/codex-rs/protocol/src/openai_models.rs
    # The stock catalog advertises tool_search, outside this smoke's tool scope.
    catalog = codex_home / "models.json"
    private_write(catalog, json.dumps({"models": [{
        "slug": MODEL, "display_name": "Local Fixture", "base_instructions": "Use only the disposable fixture.",
        "supported_reasoning_levels": [{"effort": "medium", "description": "Fixture"}],
        "default_reasoning_level": "medium", "shell_type": "unified_exec", "visibility": "list",
        "supported_in_api": True, "priority": 0, "support_verbosity": True, "default_verbosity": "low",
        "truncation_policy": {"mode": "tokens", "limit": 10000}, "experimental_supported_tools": [],
        "supports_parallel_tool_calls": True, "apply_patch_tool_type": "freeform", "supports_search_tool": False,
        "use_responses_lite": False,
    }]}))
    private_write(codex_home / "config.toml", f'''model = "{MODEL}"
model_catalog_json = {json.dumps(str(catalog))}
model_provider = "mock"
web_search = "disabled"

[features]
multi_agent = false

[analytics]
enabled = false

[model_providers.mock]
name = "Local Responses Fixture"
base_url = "{base}"
env_key = "CODEX_SYNTHETIC_TOKEN"
wire_api = "responses"
requires_openai_auth = false
supports_websockets = false
request_max_retries = 0
stream_max_retries = 0
stream_idle_timeout_ms = 5000
''')


def fixture_events(index):
    prompt = {"cmd": "/bin/cat fixture.txt", "login": False}
    completed = {"status": "completed"}
    if index == 1:
        item = {**completed, "id": "ctc_patch", "call_id": "call_patch", "type": "custom_tool_call",
                "name": "apply_patch", "input": PATCH}
        initial, delta = {"input": ""}, {"type": "response.custom_tool_call_input.delta", "delta": PATCH}
    elif index < 3:
        suffix = "read" if index == 0 else "check"
        arguments = json.dumps(prompt)
        item = {**completed, "id": "fc_" + suffix, "call_id": "call_" + suffix, "type": "function_call",
                "name": "exec_command", "arguments": arguments}
        initial, delta = {"arguments": ""}, {"type": "response.function_call_arguments.delta", "delta": arguments}
    else:
        item = {**completed, "id": "msg_final", "type": "message", "role": "assistant",
                "content": [{"type": "output_text", "annotations": [], "text": MARKER}]}
        initial, delta = {"content": []}, {"type": "response.output_text.delta", "content_index": 0, "delta": MARKER}
    reasoning = [REASONING] if index == 0 else []
    output_index = len(reasoning)
    response = {"id": f"resp_mock_{index}", "object": "response", "status": "completed", "model": MODEL,
                "output": [*reasoning, item], "usage": {"input_tokens": 12, "output_tokens": 3, "total_tokens": 15}}
    reasoning_events = []
    if reasoning:
        reasoning_events = [
            {"type": "response.output_item.added", "output_index": 0,
             "item": {"type": "reasoning", "id": REASONING["id"], "summary": []}},
            {"type": "response.output_item.done", "output_index": 0, "item": REASONING},
        ]
    return [
        {"type": "response.created", "response": {**response, "status": "in_progress", "output": []}},
        *reasoning_events,
        {"type": "response.output_item.added", "output_index": output_index,
         "item": {**item, **initial, "status": "in_progress"}},
        {**delta, "item_id": item["id"], "output_index": output_index},
        {"type": "response.output_item.done", "output_index": output_index, "item": item},
        {"type": "response.completed", "response": response},
    ]


def stop(process):
    if process is None or process.poll() is not None:
        return
    os.killpg(process.pid, signal.SIGINT)
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        os.killpg(process.pid, signal.SIGKILL)
        process.wait(timeout=5)


def run(binary, codex, timeout):
    sessions, failures = [], []
    observed = {"scenario": "tools", "attempts": 0}
    auth = CLIENT_TOKEN if binary is None else UPSTREAM_TOKEN
    expected_path = "/v1/responses" if binary is None else "/responses"

    class Mock(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def reply(self, status, value, content_type="application/json"):
            body = value if isinstance(value, bytes) else json.dumps(value).encode()
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            failures.append("unexpected_get_or_websocket_upgrade")
            self.reply(404, {"error": {"message": "Unexpected GET"}})

        def do_POST(self):
            try:
                index = observed["attempts"]
                observed["attempts"] += 1
                require(self.path == expected_path, "unexpected_upstream_path")
                require(not self.headers.get("upgrade"), "unexpected_websocket_upgrade")
                require(self.headers.get("authorization") == f"Bearer {auth}", "wrong_upstream_credential")
                length = int(self.headers.get("content-length", 0))
                require(0 < length <= MAX_BODY, "invalid_mock_body_size")
                body = json.loads(self.rfile.read(length))
                require(body.get("model") == MODEL and body.get("stream") is True
                        and body.get("store") is False, "wrong_model_or_mode")
                session = self.headers.get("session-id")
                require(session and self.headers.get("x-codex-window-id") == f"{session}:0", "missing_session_headers")
                require(body.get("prompt_cache_key") == session, "cache_key_disagrees_with_session")
                if binary is None:
                    require(self.headers.get("thread-id") == session, "missing_codex_thread_header")
                else:
                    require("x-codex-turn-metadata" not in self.headers, "client_turn_metadata_leaked")
                    require("x-codex-turn-metadata" not in body.get("client_metadata", {}), "client_metadata_leaked")
                scenario = observed["scenario"]
                if scenario == "http_error":
                    self.reply(503, {"error": {"message": "Synthetic upstream unavailable"}})
                    return
                if scenario == "dropped_stream":
                    events = fixture_events(3)[:3]
                elif scenario == "raw_compaction_probe":
                    output = [item for item in body["input"] if item["type"] == "function_call_output"]
                    require(len(output) == 1 and output[0].get("output") == COMPACTABLE, "native_tool_output_compacted")
                    events = fixture_events(3)
                else:
                    self.check_tools(body, index)
                    sessions.append(session)
                    events = fixture_events(index)
                stream = "".join(f"data: {json.dumps(event)}\n\n" for event in events).encode()
                self.reply(200, stream, "text/event-stream")
            except ValueError as error:
                message = str(error) if type(error) is ValueError else "invalid_mock_json"
                failures.append(message)
                self.reply(500, {"error": {"message": "Mock assertion failed"}})
            except (KeyError, TypeError, OSError) as error:
                failures.append(type(error).__name__)

        def check_tools(self, body, index):
            require(index < 4, "fixture_exceeded_four_requests")
            tools = {tool.get("name"): tool for tool in body["tools"]}
            require(all(tool["type"] in ("function", "custom") for tool in tools.values()), "unsupported_tool_sent")
            require(tools["exec_command"]["parameters"]["required"] == ["cmd"], "command_schema_missing")
            grammar = tools["apply_patch"]["format"]
            require(grammar["type"] == "grammar" and grammar["syntax"] == "lark"
                    and "*** Begin Patch" in grammar["definition"], "patch_grammar_missing")
            types_and_markers = [
                ("function_call_output", "call_read", "\nbefore\n"),
                ("custom_tool_call_output", "call_patch", "M fixture.txt"),
                ("function_call_output", "call_check", "\nafter\n"),
            ]
            history = body["input"]
            require(body.get("include") == ["reasoning.encrypted_content"], "encrypted_reasoning_not_requested")
            if binary is None:
                require(all(item.get("content") is None for item in history if item["type"] == "reasoning"),
                        "unexpected_codex_reasoning_content")
            reasoning = [{key: item.get(key) for key in REASONING} for item in history if item["type"] == "reasoning"]
            require(reasoning == ([REASONING] if index else []), "encrypted_reasoning_replay_mismatch")
            expected_calls = [fixture_events(i)[-2]["item"] for i in range(index)]
            calls = [item for item in history if item["type"] in ("function_call", "custom_tool_call")]
            require(len(calls) == index, "call_history_count_mismatch")
            for actual, expected in zip(calls, expected_calls):
                fields = ("type", "id", "name", "call_id", "input" if "input" in expected else "arguments")
                require(all(actual.get(key) == expected[key] for key in fields), "call_history_changed")
            results = [item for item in history if item["type"] in ("function_call_output", "custom_tool_call_output")]
            require(len(results) == index, "tool_history_count_mismatch")
            for item, (kind, call_id, marker) in zip(results, types_and_markers):
                require(item["type"] == kind and item["call_id"] == call_id and marker in item["output"], "wrong_tool_result")

    with tempfile.TemporaryDirectory(prefix="llm-proxy-codex-responses-") as folder:
        root = Path(folder)
        state, home, work, codex_home = [root / name for name in ("state", "home", "work", "codex")]
        for path in (state, home, work, codex_home):
            path.mkdir(mode=0o700)
        environment = env_for(home)
        subprocess.run(["/usr/bin/git", "init", "-q", str(work)], env=environment, cwd=root, check=True, timeout=5)
        fixture = work / "fixture.txt"
        fixture.write_text("before\n", encoding="utf-8")
        proxy = None
        attempts = {}
        with ThreadingHTTPServer(("127.0.0.1", 0), Mock) as mock:
            server_thread = threading.Thread(target=mock.serve_forever, daemon=True)
            server_thread.start()
            try:
                base = f"http://127.0.0.1:{mock.server_port}"
                if binary is not None:
                    install_account(state)
                    private_write(state / "config.toml", f'''default_model = "{MODEL}"
default_provider = "codex"
listen_address = "127.0.0.1"
codex_endpoint = "{base}/responses"
codex_account_endpoint = "{base}"

[tool_result_compaction]
enabled = true

[models."{MODEL}"]
responses_lite = false
''')
                    with socket.socket() as probe:
                        probe.bind(("127.0.0.1", 0))
                        port = probe.getsockname()[1]
                    base = f"http://127.0.0.1:{port}"
                    proxy = subprocess.Popen([str(binary), "--state-dir", str(state), "serve", "--listen-port", str(port)],
                                             cwd=work, env=environment, stdout=subprocess.DEVNULL,
                                             stderr=subprocess.DEVNULL, start_new_session=True)
                    deadline = time.monotonic() + 10
                    while True:
                        require(proxy.poll() is None, "isolated_proxy_exited")
                        try:
                            with HTTP.open(base + "/health", timeout=1):
                                break
                        except OSError:
                            require(time.monotonic() < deadline, "isolated_proxy_not_ready")
                            time.sleep(0.05)
                    with HTTP.open(base + "/v1/models", timeout=2) as reply:
                        catalog = json.loads(reply.read(MAX_BODY))
                    require(any(item.get("id") == MODEL for item in catalog.get("data", [])), "model_not_listed")
                configure_client(codex_home, base + "/v1")
                environment.update({"CODEX_HOME": str(codex_home), "CODEX_SYNTHETIC_TOKEN": CLIENT_TOKEN})
                version = subprocess.run([str(codex), "--version"], cwd=work, env=environment,
                                         capture_output=True, text=True, timeout=5, check=True).stdout.strip()
                require(version == "codex-cli 0.175.0", "unsupported_codex_client_version")
                command = [str(codex), "exec", "--strict-config", "--ephemeral", "--sandbox", "workspace-write",
                           "--json", "-C", str(work), "Read fixture.txt, replace before with after, and verify by reading it again."]
                for scenario in ("tools", "http_error", "dropped_stream"):
                    observed.update(scenario=scenario, attempts=0)
                    client = subprocess.Popen(command, cwd=work, env=environment, stdin=subprocess.DEVNULL,
                                              stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, start_new_session=True)
                    try:
                        stdout, _ = client.communicate(timeout=timeout)
                    finally:
                        stop(client)
                    require(not failures, failures[0] if failures else "mock_failed")
                    attempts[scenario] = observed["attempts"]
                    if scenario == "tools":
                        events = [json.loads(line) for line in stdout.splitlines() if line]
                        final_message = any(event.get("type") == "item.completed"
                                            and event.get("item", {}).get("type") == "agent_message"
                                            and event["item"].get("text") == MARKER for event in events)
                        require(client.returncode == 0 and final_message,
                                f"codex_tool_turn_incomplete_after_{observed['attempts']}_upstream_requests")
                        require(fixture.read_text(encoding="utf-8") == "after\n", "fixture_was_not_patched")
                        require(observed["attempts"] == 4 and len(set(sessions)) == 1, "fixture_session_not_stable")
                    else:
                        require(client.returncode != 0 and observed["attempts"] == 1, scenario + "_was_not_terminal")
                if binary is not None:
                    observed.update(scenario="raw_compaction_probe", attempts=0)
                    # This tool history is data only; neither the smoke nor the proxy runs Cargo.
                    request = Request(base + "/v1/responses", data=json.dumps({
                        "model": MODEL, "stream": True, "store": False,
                        "input": [
                            {"type": "function_call", "name": "Bash", "call_id": "call_compaction",
                             "arguments": '{"command":"cargo test"}'},
                            {"type": "function_call_output", "call_id": "call_compaction", "output": COMPACTABLE},
                        ],
                    }).encode(), headers={"content-type": "application/json", "session-id": "compaction-fixture"})
                    with HTTP.open(request, timeout=timeout) as reply:
                        require(MARKER.encode() in reply.read(MAX_BODY), "compaction_probe_incomplete")
                    require(not failures and observed["attempts"] == 1, "compaction_probe_failed")
                    attempts["raw_compaction_probe"] = observed["attempts"]
            finally:
                stop(proxy)
                mock.shutdown()
                server_thread.join(timeout=5)
    print(json.dumps({"result": "PASS", "client": version, "mode": "stub" if binary is None else "proxy",
                      "attempts": attempts, "live_upstream_verified": False}))
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--codex", type=Path, default=shutil.which("codex"))
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/llm-proxy")
    parser.add_argument("--stub-only", action="store_true")
    parser.add_argument("--timeout", type=int, metavar="SECONDS", default=20)
    args = parser.parse_args()
    if not 1 <= args.timeout <= 120:
        parser.error("timeout must be between 1 and 120 seconds")
    blockers = {
        "loopback_only_network_required": {name for _, name in socket.if_nameindex()} != {"lo"},
        "codex_executable_missing": not args.codex or not args.codex.is_file(),
        "proxy_executable_missing": not args.stub_only and not args.binary.is_file(),
    }
    for reason, blocked in blockers.items():
        if blocked:
            print(json.dumps({"result": "BLOCKED", "reason": reason}))
            return 2
    try:
        return run(None if args.stub_only else args.binary.resolve(), args.codex.resolve(), args.timeout)
    except (KeyError, OSError, subprocess.SubprocessError, ValueError) as error:
        reason = str(error) if type(error) is ValueError else type(error).__name__
        print(json.dumps({"result": "FAIL", "reason": reason}))
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
