#!/usr/bin/env python3
"""Run Codex CLI 0.175.0, 0.178.0 or 0.179.0 against a proxy and synthetic Responses backend.

    unshare -Urn sh -c 'ip link set lo up && exec python3 -I scripts/check-codex-responses.py'

Use --stub-only to test the CLI's wire contract without a built proxy, --binary
for a different build, --websocket to exercise the WebSocket on both hops (requires websockets 15),
or --code-mode for an additional opt-in custom-tool test.
The script requires a loopback-only network namespace.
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
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.request import ProxyHandler, Request, build_opener
import uuid


ROOT = Path(__file__).resolve().parents[1]
MODEL = "gpt-5.5"
GPT6_MODEL = "gpt-6.2-sol"
CLIENT_TOKEN = "synthetic-client-only"
UPSTREAM_TOKEN = "synthetic-upstream-only"
FALLBACK_TOKEN = "synthetic-fallback-only"
MARKER = "CODEX_RESPONSES_SMOKE_DONE"
PATCH = "*** Begin Patch\n*** Update File: fixture.txt\n@@\n-before\n+after\n*** End Patch"
REASONING = {"type": "reasoning", "id": "rs_fixture", "summary": [],
             "encrypted_content": "synthetic-reasoning-only"}
MCP_NAMESPACE = "mcp__fixture"
MCP_DESCRIPTION = "Return the synthetic marmalade marker."
MCP_MARKER = "MCP_FIXTURE_MARKER"
MCP_SCHEMA = {"type": "object", "properties": {}, "additionalProperties": False}
# Codex, not the mock Responses server or proxy, invokes this read-only stdio tool.
# Keep its code independent of model-generated values and of the repository worktree.
MCP_PROGRAM = f'''\
import json
import sys

for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method = request["method"]
    response = {{"jsonrpc": "2.0", "id": request["id"]}}
    if method == "initialize":
        result = {{"protocolVersion": request["params"]["protocolVersion"],
                  "capabilities": {{"tools": {{}}}}, "serverInfo": {{"name": "fixture", "version": "1"}}}}
    elif method == "tools/list":
        result = {{"tools": [{{"name": "echo", "description": {MCP_DESCRIPTION!r},
                             "inputSchema": {MCP_SCHEMA!r}, "annotations": {{"readOnlyHint": True}}}}]}}
    elif method == "tools/call" and request["params"]["name"] == "echo":
        result = {{"content": [{{"type": "text", "text": {MCP_MARKER!r}}}]}}
    else:
        response["error"] = {{"code": -32601, "message": "Unexpected fixture method"}}
        print(json.dumps(response), flush=True)
        continue
    print(json.dumps({{**response, "result": result}}), flush=True)
'''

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


def install_accounts(state):
    (state / "credentials").mkdir(mode=0o700)
    accounts = []
    for name, token in (("first", UPSTREAM_TOKEN), ("second", FALLBACK_TOKEN)):
        account, generation = str(uuid.uuid4()), str(uuid.uuid4())
        subject = f"mock-user-{name}"
        accounts.append({
            "provider": "codex", "id": account, "name": name,
            "subject": subject, "workspace": "mock-workspace",
            "generation": generation, "status": {"kind": "available"},
        })
        private_write(state / "credentials" / f"{account}-{generation}.json", json.dumps({
            "access_token": token, "refresh_token": "synthetic-refresh-only",
            "id_token": None, "expires_at": int(time.time()) + 3600,
            "subject": subject, "account_id": "mock-workspace", "generation": generation,
        }))
    private_write(state / "accounts.json", json.dumps({
        "version": 1, "active": {"codex": accounts[0]["id"]}, "accounts": accounts,
    }))


def configure_client(codex_home, base, scenario, websocket=False):
    # Use the pinned CLI's built-in model catalog in every scenario.
    features = {
        "tools_agent_disabled": "[features]\nmulti_agent = false\n",
        "tool_search": "[features]\nmulti_agent = true\n",
    }.get(scenario, "")
    mcp = ""
    if scenario in ("tool_search", "direct_namespace"):
        mcp = f'''
[mcp_servers.fixture]
command = {json.dumps(sys.executable)}
args = ["-I", "-c", {json.dumps(MCP_PROGRAM)}]
required = true
startup_timeout_sec = 5
tool_timeout_sec = 5
default_tools_approval_mode = "approve"
'''
        if scenario == "direct_namespace":
            mcp += 'omit_tools_from = ["deferred"]\n'
    search_mode = {
        "hosted_cached": "cached", "hosted_live": "live", "gpt6_code_mode": "live",
    }.get(scenario, "disabled")
    model = GPT6_MODEL if scenario.startswith("gpt6_") else MODEL
    private_write(codex_home / "config.toml", f'''model = "{model}"
model_provider = "mock"
web_search = "{search_mode}"
approval_policy = "never"

{features}
[analytics]
enabled = false

[model_providers.mock]
name = "Local Responses Fixture"
base_url = "{base}"
env_key = "CODEX_SYNTHETIC_TOKEN"
wire_api = "responses"
requires_openai_auth = false
supports_websockets = {str(websocket).lower()}
request_max_retries = 0
stream_max_retries = {1 if scenario in ("gpt6_quota", "upgrade_retry", "early_close") and websocket else 0}
stream_idle_timeout_ms = 5000
{mcp}''')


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
    return response_events(f"tools_{index}", item, initial, [delta], reasoning)


SEARCH_CALL = {"type": "tool_search_call", "id": "tsc_fixture", "call_id": "call_search",
               "status": "completed", "execution": "client", "arguments": {"query": "marmalade", "limit": 1}}
NAMESPACE_CALL = {"type": "function_call", "id": "fc_echo", "call_id": "call_echo", "status": "completed",
                  "namespace": MCP_NAMESPACE, "name": "echo", "arguments": "{}"}
CODE_MARKER = "SYNTHETIC_CODE_MODE_MARKER"
CODE_CALL = {"type": "custom_tool_call", "id": "ctc_code", "call_id": "call_code", "status": "completed",
             "name": "exec", "input": f'text("{CODE_MARKER}");'}


WEB_SEARCH_CALL = {"type": "web_search_call", "id": "ws_fixture", "status": "completed",
                   "action": {"type": "search", "query": "synthetic fixture"}}
WEB_CITATION = {"type": "url_citation", "url": "https://example.invalid/fixture", "title": "Fixture",
                "start_index": 0, "end_index": 6}


def hosted_search_events(index):
    if index == 0:
        # A local read makes the CLI replay the search item on its next request.
        events = fixture_events(0)
        for event in events[1:-1]:
            event["output_index"] += 1
        events[1:1] = [
            {"type": "response.output_item.added", "output_index": 0,
             "item": {"type": "web_search_call", "id": WEB_SEARCH_CALL["id"], "status": "in_progress"}},
            {"type": "response.output_item.done", "output_index": 0, "item": WEB_SEARCH_CALL},
        ]
        events[-1]["response"]["output"].insert(0, WEB_SEARCH_CALL)
        return events
    item = {"type": "message", "id": "msg_search", "role": "assistant", "status": "completed",
            "content": [{"type": "output_text", "text": MARKER, "annotations": [WEB_CITATION]}]}
    deltas = [
        {"type": "response.output_text.delta", "content_index": 0, "delta": MARKER},
        {"type": "response.output_text.annotation.added", "content_index": 0, "annotation_index": 0,
         "annotation": WEB_CITATION},
    ]
    return response_events("hosted_search", item, {"content": []}, deltas, [])


def namespace_events(index, search):
    if search and index == 0:
        return response_events("search", SEARCH_CALL, {"arguments": {}}, [], [])
    if index == int(search):
        deltas = [{"type": "response.function_call_arguments.delta", "delta": chunk} for chunk in "{}"]
        return response_events("echo", NAMESPACE_CALL, {"arguments": ""}, deltas, [])
    return fixture_events(3)


def code_mode_events(index, reasoning):
    if index:
        return fixture_events(3)
    delta = {"type": "response.custom_tool_call_input.delta", "delta": CODE_CALL["input"]}
    events = response_events("code", CODE_CALL, {"input": ""}, [delta], [REASONING] if reasoning else [])
    if reasoning:
        # Only the first completed item should be replayed on the next turn.
        events[1]["item"]["encrypted_content"] = "synthetic-draft"
        events[-1]["response"]["output"][0] = {**REASONING, "encrypted_content": "synthetic-snapshot"}
    return events


def response_events(response_id, item, initial, deltas, reasoning):
    output_index = len(reasoning)
    response = {"id": f"resp_mock_{response_id}", "object": "response", "status": "completed", "model": MODEL,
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
        *({**delta, "item_id": item["id"], "output_index": output_index} for delta in deltas),
        {"type": "response.output_item.done", "output_index": output_index, "item": item},
        {"type": "response.completed", "response": response},
    ]


def output_has_text(output, text):
    return isinstance(output, list) and any(
        item.get("type") == "input_text" and item.get("text") == text for item in output
    )


def stop(process):
    if process is None or process.poll() is not None:
        return
    os.killpg(process.pid, signal.SIGINT)
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        os.killpg(process.pid, signal.SIGKILL)
        process.wait(timeout=5)


def run(binary, codex, timeout, code_mode, websocket):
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
                require(not self.path.endswith("/compact"), "unexpected_native_compaction_endpoint")
                require(self.path == expected_path, "unexpected_upstream_path")
                require(not self.headers.get("upgrade"), "unexpected_websocket_upgrade")
                require(self.headers.get("authorization") == f"Bearer {auth}", "wrong_upstream_credential")
                length = int(self.headers.get("content-length", 0))
                require(0 < length <= MAX_BODY, "invalid_mock_body_size")
                body = json.loads(self.rfile.read(length))
                events = self.events(body)
                if events is None:
                    self.reply(503, {"error": {"message": "Synthetic upstream unavailable"}})
                    return
                stream = "".join(f"data: {json.dumps(event)}\n\n" for event in events).encode()
                self.reply(200, stream, "text/event-stream")
            except ValueError as error:
                message = str(error) if type(error) is ValueError else "invalid_mock_json"
                failures.append(message)
                self.reply(500, {"error": {"message": "Mock assertion failed"}})
            except (KeyError, TypeError, OSError) as error:
                failures.append(type(error).__name__)

        def events(self, body):
            nonlocal auth
            index = observed["attempts"]
            observed["attempts"] += 1
            scenario = observed["scenario"]
            expected_model = GPT6_MODEL if scenario.startswith("gpt6_") else MODEL
            require(body.get("model") == expected_model and body.get("stream") is True
                    and body.get("store") is False, "wrong_model_or_mode")
            require(not any(item["type"] == "compaction_trigger" for item in body["input"]),
                    "unexpected_native_compaction_trigger")
            session = self.headers.get("session-id")
            require(session and self.headers.get("x-codex-window-id") == f"{session}:0", "missing_session_headers")
            require(body.get("prompt_cache_key") == session, "cache_key_disagrees_with_session")
            require(self.headers.get("thread-id") == session, "missing_codex_thread_header")
            if binary is not None:
                require("x-codex-turn-metadata" not in self.headers, "client_turn_metadata_leaked")
                require("x-codex-beta-features" not in self.headers, "codex_beta_features_leaked")
                selector = self.headers.get("x-openai-internal-codex-responses-lite")
                expected_lite = scenario.startswith("gpt6_")
                require(selector == ("true" if expected_lite else None), "wrong_lite_selector")
                require("client_metadata" not in body, "client_metadata_leaked")
            if scenario.startswith("gpt6_"):
                prefixes = [item for item in body["input"] if item["type"] == "additional_tools"]
                require(len(prefixes) == 1 and body["input"][0] is prefixes[0]
                        and prefixes[0]["role"] == "developer" and "tools" not in body,
                        "unexpected_gpt6_tool_prefix")
                body["tools"] = prefixes[0]["tools"]
                require(body.get("reasoning", {}).get("context") == "all_turns",
                        "gpt6_reasoning_context_changed")
            if scenario in ("tools", "tools_agent_disabled", "raw_compaction_probe"):
                require(not any(t.get("type") == "web_search" for t in body.get("tools", [])),
                        "unexpected_hosted_search")
            if scenario == "http_error":
                return None
            if scenario == "upgrade_retry":
                sessions.append(session)
                events = fixture_events(3)
            elif scenario == "early_close":
                return []
            elif scenario == "dropped_stream":
                events = fixture_events(3)[:3]
            elif scenario == "raw_compaction_probe":
                require(body.get("future_option") == {"version": 2}, "unknown_option_dropped")
                require(body["input"][-1] == {"type": "future_item", "extension": [1, 2]}, "unknown_item_changed")
                require(not self.headers.get("cookie"), "client_cookie_leaked")
                output = [item for item in body["input"] if item["type"] == "function_call_output"]
                require(len(output) == 1 and output[0].get("output") == COMPACTABLE, "native_tool_output_compacted")
                events = fixture_events(3)
            elif scenario in ("hosted_cached", "hosted_live"):
                search = [tool for tool in body["tools"] if tool["type"] == "web_search"]
                require(search == [{"type": "web_search", "external_web_access": scenario == "hosted_live",
                                    "search_content_types": ["text", "image"]}],
                        "hosted_search_mode_changed")
                require(index < 2, "unexpected_hosted_search_retry")
                if index == 1:
                    history = [item for item in body["input"] if item["type"] == "web_search_call"]
                    require(history == [WEB_SEARCH_CALL], "hosted_search_history_changed")
                sessions.append(session)
                events = hosted_search_events(index)
            elif scenario in ("tool_search", "direct_namespace"):
                search = scenario == "tool_search"
                self.check_namespace(body, index, search)
                sessions.append(session)
                events = namespace_events(index, search)
            elif scenario == "gpt6_quota":
                sessions.append(session)
                self.check_code_mode(body, min(index, 1))
                if index == 1:
                    # Exhaust A on the tool result, before any public output for this request.
                    require(not websocket or body.get("previous_response_id"), "missing_socket_delta")
                    require(any(item.get("encrypted_content") == REASONING["encrypted_content"]
                                for item in body["input"]), "missing_first_account_reasoning")
                    observed["history"] = [item for item in body["input"] if item["type"] != "reasoning"]
                    auth = FALLBACK_TOKEN
                    return [{"type": "response.failed", "response": {
                        "error": {"code": "usage_limit_reached", "resets_in_seconds": 3600}
                    }}]
                if index == 2:
                    require(self.headers.get("authorization") == f"Bearer {FALLBACK_TOKEN}",
                            "wrong_fallback_account")
                    require("previous_response_id" not in body and body["input"] == observed.pop("history"),
                            "changed_fallback_history")
                events = code_mode_events(index, True)
            elif scenario in ("code_mode", "gpt6_code_mode"):
                self.check_code_mode(body, index)
                sessions.append(session)
                if scenario == "gpt6_code_mode":
                    replay = [{key: item.get(key) for key in REASONING} for item in body["input"]
                              if item["type"] == "reasoning"]
                    require(replay == ([REASONING] if index else []), "code_mode_reasoning_replay_changed")
                events = code_mode_events(index, scenario == "gpt6_code_mode")
            else:
                # 0.178.0 and 0.179.0 still declare Tool Search with multi_agent disabled.
                search = scenario != "tools_agent_disabled" or version in ("codex-cli 0.178.0", "codex-cli 0.179.0")
                self.check_tools(body, index, search)
                sessions.append(session)
                events = fixture_events(index)
            for event in events:
                if "response" in event:
                    event["response"]["model"] = expected_model
            return events

        def check_search_declaration(self, tools, expected):
            search = [tool for tool in tools if tool["type"] == "tool_search"]
            require(len(search) == int(expected), "unexpected_tool_search_declaration_count")
            if expected:
                tool = search[0]
                schema = tool["parameters"]
                require(tool.get("execution") == "client" and tool.get("description")
                        and schema.get("type") == "object" and schema.get("required") == ["query"]
                        and schema.get("additionalProperties") is False
                        and {key: item["type"] for key, item in schema["properties"].items()}
                        == {"query": "string", "limit": "number"}, "wrong_tool_search_schema")

        def check_namespace(self, body, index, search):
            # Search results stay in the transcript; they are not promoted into top-level tools.
            require(index < 2 + int(search), "unexpected_namespace_retry")
            tools = body["tools"]
            self.check_search_declaration(tools, True)
            top_level = [tool for tool in tools if tool["type"] == "namespace" and tool.get("name") == MCP_NAMESPACE]
            history = [item for item in body["input"] if item["type"] in (
                "tool_search_call", "tool_search_output", "function_call", "function_call_output",
            )]
            require(len(history) == 2 * index, "namespace_replay_count_mismatch")
            if search:
                require(not top_level, "deferred_namespace_exposed_top_level")
                if index == 0:
                    return
                call, result = history[:2]
                require(all(call.get(key) == val for key, val in SEARCH_CALL.items()), "search_call_changed")
                require(result["type"] == "tool_search_output" and result.get("call_id") == SEARCH_CALL["call_id"]
                        and result.get("status") == "completed" and result.get("execution") == "client"
                        and result["id"].startswith("tso_"), "wrong_tool_search_output")
                if index == 1:
                    observed["search_output_id"] = result["id"]
                else:
                    require(result["id"] == observed["search_output_id"], "search_output_id_changed")
                self.check_echo_tool(result["tools"], deferred=True)
                history = history[2:]
            else:
                self.check_echo_tool(top_level, deferred=False)
            if history:
                call, result = history
                fields = ("type", "id", "name", "namespace", "call_id", "arguments")
                require(all(call.get(key) == NAMESPACE_CALL[key] for key in fields), "namespace_call_changed")
                require(result["type"] == "function_call_output" and result.get("call_id") == NAMESPACE_CALL["call_id"]
                        and output_has_text(result["output"], MCP_MARKER), "wrong_namespaced_tool_result")

        def check_code_mode(self, body, index):
            require(index < 2, "unexpected_code_mode_retry")
            tools = {
                (child["type"], child.get("name"))
                for tool in body["tools"]
                for child in (tool["tools"] if tool["type"] == "namespace" and tool["name"] == "functions" else [tool])
            }
            require(("custom", "exec") in tools and ("function", "wait") in tools, "code_mode_tools_missing")
            history = [item for item in body["input"] if item["type"] in ("custom_tool_call", "custom_tool_call_output")]
            require(len(history) == 2 * index, "code_mode_history_count_mismatch")
            if index:
                call, result = history
                require(all(call.get(key) == val for key, val in CODE_CALL.items()), "code_mode_call_changed")
                require(result["type"] == "custom_tool_call_output" and result.get("call_id") == CODE_CALL["call_id"]
                        and result["id"].startswith("ctco_")
                        and output_has_text(result["output"], CODE_MARKER), "wrong_code_mode_result")

        def check_echo_tool(self, tools, deferred):
            require(len(tools) == 1 and tools[0]["type"] == "namespace" and tools[0].get("name") == MCP_NAMESPACE
                    and tools[0].get("description") and len(tools[0]["tools"]) == 1, "wrong_mcp_namespace")
            child = tools[0]["tools"][0]
            require(child["type"] == "function" and child.get("name") == "echo"
                    and child.get("description") == MCP_DESCRIPTION and child.get("strict") is False
                    and child.get("defer_loading", False) is deferred
                    and child.get("parameters") == MCP_SCHEMA, "wrong_namespace_child")

        def check_tools(self, body, index, search):
            require(index < 4, "fixture_exceeded_four_requests")
            self.check_search_declaration(body["tools"], search)
            tools = {tool["name"]: tool for tool in body["tools"] if tool["type"] != "tool_search"}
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

    class SocketMock(Mock):
        def __init__(self, connection):
            from websockets.exceptions import ConnectionClosed
            self.headers = connection.request.headers
            try:
                require(connection.request.path == expected_path, "unexpected_socket_path")
                require(self.headers.get("authorization") == f"Bearer {auth}", "wrong_socket_credential")
                require(self.headers.get("openai-beta") == "responses_websockets=2026-02-06", "wrong_socket_beta")
                previous, history, tools = None, [], None
                for message in connection:
                    body = json.loads(message)
                    require(body["type"] == "response.create", "wrong_socket_event")
                    if "previous_response_id" in body:
                        require(previous and body["previous_response_id"] == previous, "stale_socket_history")
                        # Only the mock backend reconstructs history for the shared fixture checks.
                        body["input"] = history + body["input"]
                        if tools is not None:
                            body.setdefault("tools", tools)
                    if body.get("generate") is False:
                        previous = "resp_warmup"
                        history, tools = body["input"], body.get("tools")
                        for kind in ("created", "completed"):
                            connection.send(json.dumps({"type": f"response.{kind}",
                                                        "response": {"id": previous, "output": []}}))
                        continue
                    tools = body.get("tools")
                    events = self.events(body)
                    if observed["scenario"] == "early_close":
                        connection.close(code=1011, reason="PRIVATE_CLOSE_FIXTURE")
                        return
                    if events is None:
                        connection.send(json.dumps({"type": "error", "status": 503, "error": {"type": "server_error"}}))
                        return
                    history = list(body["input"])
                    for event in events:
                        connection.send(json.dumps(event))
                        if event["type"] == "response.output_item.done":
                            history.append(event["item"])
                    if observed["scenario"] == "dropped_stream":
                        connection.close(code=1011, reason="PRIVATE_CLOSE_FIXTURE")
                        return
                    if events[-1]["type"] == "response.failed":
                        return
                    previous = events[-1]["response"]["id"]
            except ConnectionClosed:
                # Client disconnect cancels the provider connection immediately.
                return
            except (ValueError, KeyError, TypeError) as error:
                failures.append(str(error) if type(error) is ValueError else type(error).__name__)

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
        if websocket:
            from websockets.sync.server import serve

            def reject_first_upgrade(connection, _request):
                if observed["scenario"] == "upgrade_retry":
                    observed["upgrades"] += 1
                    if observed["upgrades"] == 1:
                        return connection.respond(503, "Temporary fixture outage")
                return None

            backend = serve(SocketMock, "127.0.0.1", 0, max_size=MAX_BODY,
                            process_request=reject_first_upgrade)
        else:
            backend = ThreadingHTTPServer(("127.0.0.1", 0), Mock)
        with backend as mock:
            server_thread = threading.Thread(target=mock.serve_forever, daemon=True)
            server_thread.start()
            try:
                base = f"http://127.0.0.1:{mock.socket.getsockname()[1]}"
                if binary is not None:
                    install_accounts(state)
                    private_write(state / "config.toml", f'''default_provider = "codex"
listen_address = "127.0.0.1"
[models."{MODEL}"]
[providers.codex]
endpoint = "{base}/responses"
account_endpoint = "{base}"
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
                environment.update({"CODEX_HOME": str(codex_home), "CODEX_SYNTHETIC_TOKEN": CLIENT_TOKEN})
                version = subprocess.run([str(codex), "--version"], cwd=work, env=environment,
                                         capture_output=True, text=True, timeout=5, check=True).stdout.strip()
                require(version in ("codex-cli 0.175.0", "codex-cli 0.178.0", "codex-cli 0.179.0"), "unsupported_codex_client_version")
                command = [str(codex), "exec", "--strict-config", "--ephemeral", "--sandbox", "workspace-write",
                           "--json", "-C", str(work)]
                tool_prompt = "Read fixture.txt, replace before with after, and verify by reading it again."
                prompts = {
                    "gpt6_code_mode": "Return the marker from the harmless Code Mode example.",
                    "direct_namespace": "Use the synthetic echo tool to read its marker.",
                    "tool_search": "Find and use the synthetic echo tool to read its marker.",
                    "code_mode": "Return the marker from the harmless Code Mode example.",
                    "hosted_cached": "Search for the synthetic fixture.",
                    "hosted_live": "Search for the synthetic fixture.",
                }
                workflows = {"tools": 4, "tools_agent_disabled": 4, "direct_namespace": 2, "tool_search": 3,
                             "hosted_cached": 2, "hosted_live": 2,
                             "gpt6_code_mode": 2}
                if code_mode:
                    workflows["code_mode"] = 2
                if binary is not None and version == "codex-cli 0.179.0":
                    workflows["gpt6_quota"] = 3
                    prompts["gpt6_quota"] = prompts["gpt6_code_mode"]
                terminal_cases = ["http_error", "dropped_stream"]
                if websocket and version == "codex-cli 0.179.0":
                    workflows["upgrade_retry"] = 1
                    terminal_cases.append("early_close")
                for scenario in (*workflows, *terminal_cases):
                    observed.update(scenario=scenario, attempts=0, upgrades=0)
                    sessions.clear()
                    configure_client(codex_home, base + "/v1", scenario, websocket)
                    fixture.write_text("before\n", encoding="utf-8")
                    features = ["--enable", "code_mode"] if scenario == "code_mode" else []
                    client = subprocess.Popen([*command, *features, prompts.get(scenario, tool_prompt)], cwd=work,
                                              env=environment, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                              stderr=subprocess.DEVNULL, start_new_session=True)
                    try:
                        stdout, _ = client.communicate(timeout=timeout)
                    finally:
                        stop(client)
                    require(not failures, failures[0] if failures else "mock_failed")
                    attempts[scenario] = observed["attempts"]
                    if scenario in workflows:
                        events = [json.loads(line) for line in stdout.splitlines() if line]
                        completed = [event["item"] for event in events if event.get("type") == "item.completed"]
                        final_message = any(item.get("type") == "agent_message" and item.get("text") == MARKER
                                            for item in completed)
                        require(client.returncode == 0 and final_message,
                                f"{scenario}_incomplete_after_{observed['attempts']}_upstream_requests")
                        if scenario in ("tools", "tools_agent_disabled"):
                            require(fixture.read_text(encoding="utf-8") == "after\n", "fixture_was_not_patched")
                        elif scenario in ("direct_namespace", "tool_search"):
                            actual = [item for item in completed if item.get("type") == "mcp_tool_call"]
                            require(len(actual) == 1 and actual[0].get("status") == "completed"
                                    and actual[0].get("server") == "fixture" and actual[0].get("tool") == "echo",
                                    "codex_did_not_complete_namespaced_mcp_call")
                        elif scenario in ("hosted_cached", "hosted_live"):
                            search = [item for item in completed if item.get("type") == "web_search"]
                            require(len(search) == 1 and search[0].get("action") == WEB_SEARCH_CALL["action"],
                                    "codex_did_not_complete_hosted_search")
                        require(observed["attempts"] == workflows[scenario], scenario + "_request_count_mismatch")
                        if scenario == "upgrade_retry":
                            require(observed["upgrades"] == 2, "unexpected_upgrade_count")
                        require(len(set(sessions)) == 1, scenario + "_session_not_stable")
                    else:
                        require(client.returncode != 0 and observed["attempts"] == 1, scenario + "_was_not_terminal")
                if binary is not None:
                    if websocket:
                        # A CLI fallback to HTTP must not count as WebSocket coverage.
                        records = (state / "logs/proxy.jsonl").read_text().splitlines()
                        completed = sum(1 for record in map(json.loads, records)
                                        if record.get("fields", {}).get("route") == "openai_responses_ws"
                                        and record["fields"].get("event") == "request_completed")
                        # The quota rejection is an upstream attempt, not a completed turn.
                        expected = sum(workflows.values()) - int("gpt6_quota" in workflows)
                        require(completed == expected, "websocket_turn_count_mismatch")
                        require(not any("PRIVATE_CLOSE_FIXTURE" in line for line in records),
                                "close_reason_leaked")
                        summary = subprocess.run(
                            [str(binary), "--state-dir", str(state), "logs", "--json",
                             "--client", "codex", "--errors", "--model", MODEL],
                            env=environment, cwd=work, capture_output=True, check=True, timeout=timeout,
                        )
                        errors = list(map(json.loads, summary.stdout.splitlines()))
                        if "upgrade_retry" in workflows:
                            require(any(row["upstream_status"] == 503 and not row["committed"]
                                        and row["attempts"][-1]["attempt_dispatches"] == 0
                                        for row in errors), "missing_failed_upgrade")
                        closed = [row for row in errors if row.get("websocket_close_code") == 1011]
                        commits = [True, False] if "early_close" in terminal_cases else [True]
                        require([row["committed"] for row in closed] == commits
                                and all(row["actual_model"] == MODEL
                                        and row["attempts"][-1]["attempt_dispatches"] == 1
                                        and row["error"]["code"] == "upstream_transport_error"
                                        for row in closed),
                                "websocket_close_metadata_mismatch")
                    observed.update(scenario="raw_compaction_probe", attempts=0)
                    # The command in this synthetic history is never executed.
                    body = {
                        "model": MODEL, "stream": True, "store": False,
                        "future_option": {"version": 2},
                        "input": [
                            {"type": "function_call", "name": "Bash", "call_id": "call_compaction",
                             "arguments": '{"command":"cargo test"}'},
                            {"type": "function_call_output", "call_id": "call_compaction", "output": COMPACTABLE},
                            {"type": "future_item", "extension": [1, 2]},
                        ],
                    }
                    headers = {"session-id": "compaction-fixture", "authorization": "Bearer synthetic-not-upstream",
                               "cookie": "synthetic=not-upstream", "x-codex-beta-features": "synthetic-unsupported"}
                    if websocket:
                        from websockets.sync.client import connect
                        uri = base.replace("http://", "ws://") + "/v1/responses"
                        with connect(uri, additional_headers=headers, proxy=None, open_timeout=timeout) as client:
                            client.send(json.dumps({"type": "response.create", **body}))
                            for _ in range(32):
                                frame = json.loads(client.recv(timeout=timeout))
                                if frame["type"] in ("response.completed", "error"):
                                    break
                            require(frame["type"] == "response.completed" and MARKER in json.dumps(frame),
                                    "socket_compaction_probe_incomplete")
                    else:
                        headers["content-type"] = "application/json"
                        request = Request(base + "/v1/responses", data=json.dumps(body).encode(), headers=headers)
                        with HTTP.open(request, timeout=timeout) as reply:
                            require(MARKER.encode() in reply.read(MAX_BODY), "compaction_probe_incomplete")
                    require(not failures and observed["attempts"] == 1, "compaction_probe_failed")
                    attempts["raw_compaction_probe"] = observed["attempts"]
            finally:
                stop(proxy)
                mock.shutdown()
                server_thread.join(timeout=5)
    print(json.dumps({"result": "PASS", "client": version, "mode": "stub" if binary is None else "proxy",
                      "attempts": attempts, "websocket": websocket, "live_upstream_verified": False}))
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--codex", type=Path, default=shutil.which("codex"))
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/llm-proxy")
    parser.add_argument("--stub-only", action="store_true")
    parser.add_argument("--websocket", action="store_true", help="Run WebSocket on both hops (Python websockets 15)")
    parser.add_argument("--code-mode", action="store_true", help="Also test the pinned CLI’s experimental Code Mode")
    parser.add_argument("--timeout", type=int, metavar="SECONDS", default=20)
    args = parser.parse_args()
    if args.stub_only and args.websocket:
        parser.error("--websocket requires the proxy")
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
        return run(None if args.stub_only else args.binary.resolve(), args.codex.resolve(),
                   args.timeout, args.code_mode, args.websocket)
    except ModuleNotFoundError as error:
        if args.websocket and error.name.startswith("websockets"):
            print(json.dumps({"result": "BLOCKED", "reason": "install_websockets_15_for_socket_smoke"}))
            return 2
        raise
    except (KeyError, OSError, subprocess.SubprocessError, ValueError) as error:
        reason = str(error) if type(error) is ValueError else type(error).__name__
        print(json.dumps({"result": "FAIL", "reason": reason}))
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
