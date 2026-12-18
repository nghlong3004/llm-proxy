#!/usr/bin/env python3
"""Explicitly authorized live Codex smoke. Uses real quota; never part of offline gates.

Build: cargo build --release --locked --example codex-live-gateway
Run: python3 -I scripts/check-codex-live.py --allow-live --state-dir STATE --model MODEL

The example hosts a random loopback listener using the normal account adapter,
without restarting services or changing saved configuration. This script uses
an empty disposable CLI home/workspace and only fixed public prompts/fixture data.
Optional --client-config copies boolean feature flags only, never credentials,
plugins, MCP servers, instructions, or conversation history. No payloads are logged.
"""
import argparse
import collections
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import runpy
import selectors
import shutil
import signal
import subprocess
import tempfile
import threading
import tomllib
from urllib.error import HTTPError
from urllib.parse import urlsplit
from urllib.request import Request

ROOT = Path(__file__).resolve().parents[1]
H = runpy.run_path(str(ROOT / "scripts/check-codex-responses.py"))
HTTP = H["HTTP"]
MAX_BODY = 32 * 1024 * 1024
QUOTA_CODES = {"subscription_quota_exhausted", "no_usable_account"}
BLOCKED_CODES = QUOTA_CODES | {"upstream_model_not_available"}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def run(args):
    features = {}
    if args.client_config:
        features = tomllib.loads(args.client_config.read_text()).get("features", {})
        require(isinstance(features, dict) and all(
            isinstance(v, bool) and k.isascii() and k.replace("_", "").isalnum()
            for k, v in features.items()
        ), "invalid_boolean_feature")
    client_model = args.client_model or args.model
    gateway = subprocess.Popen(
        [str(args.gateway), "--allow-live", str(args.state_dir), args.model, client_model],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True,
    )
    relay = None
    results = []
    try:
        with selectors.DefaultSelector() as ready:
            ready.register(gateway.stdout, selectors.EVENT_READ)
            require(bool(ready.select(timeout=15)), "live_gateway_startup_timeout")
        base = gateway.stdout.readline().strip()
        target = urlsplit(base)
        require(target.hostname == "127.0.0.1" and target.port, "live_gateway_not_ready")
        observed = {"requests": 0, "types": collections.Counter(), "errors": [],
                    "cipher_replays": 0, "batches": [], "namespace_groups": []}

        class Relay(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def do_POST(self):
                length = int(self.headers.get("content-length", "0"))
                if not 0 < length <= MAX_BODY or self.path != "/v1/responses":
                    self.send_error(400)
                    return
                data = self.rfile.read(length)
                body = json.loads(data)
                items = body.get("input", [])
                if isinstance(items, str):
                    items = []
                batches = [i["tools"] for i in items if i.get("type") == "additional_tools"]
                observed["batches"].append(len(batches))
                observed["namespace_groups"].append([
                    [t.get("name") for t in batch if t.get("type") == "namespace"]
                    for batch in batches
                ])
                observed["cipher_replays"] += sum(
                    bool(i.get("encrypted_content")) for i in items if i.get("type") == "reasoning"
                )
                observed["requests"] += 1
                headers = {k: v for k, v in self.headers.items()
                           if k.lower() not in ("host", "connection", "content-length")}
                conn = http.client.HTTPConnection(target.hostname, target.port, timeout=args.timeout)
                try:
                    conn.request("POST", self.path, data, headers)
                    upstream = conn.getresponse()
                    error = None
                    if upstream.status != 200:
                        error = json.loads(upstream.read(MAX_BODY))
                        code = error.get("error", {}).get("code", "unknown_error")
                        observed["errors"].append(code)
                    self.send_response(upstream.status)
                    self.send_header("content-type", upstream.getheader("content-type", "application/json"))
                    self.send_header("connection", "close")
                    self.end_headers()
                    if error is not None:
                        self.wfile.write(json.dumps(error).encode())
                    elif body.get("stream"):
                        for line in upstream:
                            if line.startswith(b"data: "):
                                event = json.loads(line[6:])
                                ty = event.get("type", "")
                                observed["types"][ty] += 1
                                if ty == "response.output_item.done":
                                    item = event.get("item", {})
                                    observed["types"]["item:" + item.get("type", "")] += 1
                                    if item.get("name"):
                                        observed["types"]["tool:" + item["name"]] += 1
                                if ty == "response.failed":
                                    observed["errors"].append(event.get("response", {}).get("error", {}).get("code", "response_failed"))
                            self.wfile.write(line)
                            self.wfile.flush()
                    else:
                        self.wfile.write(upstream.read(MAX_BODY))
                except (BrokenPipeError, ConnectionResetError):
                    pass
                finally:
                    self.close_connection = True
                    conn.close()

        relay = ThreadingHTTPServer(("127.0.0.1", 0), Relay)
        thread = threading.Thread(target=relay.serve_forever, daemon=True)
        thread.start()
        proxy = f"http://127.0.0.1:{relay.server_port}/v1"
        for scenario in args.cases:
            if QUOTA_CODES.intersection(observed["errors"]):
                result = {"case": scenario, "result": "BLOCKED", "reason": "quota_exhausted_in_previous_case", "requests": 0}
                results.append(result)
                print(json.dumps(result), flush=True)
                continue
            before = observed["requests"]
            observed["types"].clear()
            observed["errors"].clear()
            observed["cipher_replays"] = 0
            observed["batches"].clear()
            observed["namespace_groups"].clear()
            try:
                if scenario == "reasoning":
                    tools = [{"type": "function", "name": "smoke_sum", "parameters": {
                        "type": "object", "properties": {"a": {"type": "integer"}, "b": {"type": "integer"}},
                        "required": ["a", "b"], "additionalProperties": False,
                    }}]
                    question = {"role": "user", "content": "Use smoke_sum once with a=173 and b=289; after receiving its output, reply with that number."}
                    body = {"model": args.model, "input": [question], "tools": tools,
                            "tool_choice": "required", "include": ["reasoning.encrypted_content"],
                            "reasoning": {"effort": "high", "summary": "auto"}}
                    if args.lane == "lite":
                        body.pop("tools")
                        body["input"].insert(0, {"type": "additional_tools", "role": "developer", "tools": tools})
                    def post_json(value):
                        request = Request(proxy + "/responses", data=json.dumps(value).encode(),
                                          headers={"content-type": "application/json"})
                        with HTTP.open(request, timeout=args.timeout) as response:
                            return json.loads(response.read(MAX_BODY))
                    first = post_json(body)
                    calls = [i for i in first.get("output", []) if i.get("type") == "function_call"]
                    require(len(calls) == 1 and calls[0]["name"] == "smoke_sum", "missing_reasoning_tool_call")
                    require(json.loads(calls[0]["arguments"]) == {"a": 173, "b": 289}, "changed_reasoning_tool_arguments")
                    signed = [i for i in first["output"] if i.get("type") == "reasoning" and i.get("encrypted_content")]
                    require(bool(signed), "no_live_encrypted_reasoning_returned")
                    require(all(i["encrypted_content"].startswith("llmp:codex:v1:") for i in signed), "unsigned_reasoning_returned")
                    body["input"].extend(first["output"])
                    body["input"].append({"type": "function_call_output", "call_id": calls[0]["call_id"], "output": "462"})
                    body["tool_choice"] = "none"
                    second = post_json(body)
                    require(second["status"] == "completed" and "462" in json.dumps(second["output"]), "reasoning_replay_not_completed")
                    require(observed["cipher_replays"] > 0, "no_signed_replay_sent")
                elif scenario in ("json", "sse", "namespace"):
                    body = {"model": args.model, "input": "Reply exactly LIVE_TEXT_OK. Do not use tools.",
                            "stream": scenario == "sse"}
                    if args.lane == "lite":
                        body["input"] = [{"type": "additional_tools", "role": "developer", "tools": []},
                                         {"role": "user", "content": body["input"]}]
                    if scenario == "namespace":
                        tools = [{"type": "namespace", "name": "functions", "description": "Public smoke",
                                  "tools": [{"type": "function", "name": name, "parameters": {"type": "object", "properties": {}}}]}
                                 for name in ("fixture_read", "fixture_write")]
                        if args.lane == "lite":
                            body["input"][0]["tools"] = tools
                        else:
                            body["tools"] = tools
                    request = Request(proxy + "/responses", data=json.dumps(body).encode(),
                                      headers={"content-type": "application/json"})
                    with HTTP.open(request, timeout=args.timeout) as response:
                        data = response.read(MAX_BODY)
                    require(b"LIVE_TEXT_OK" in data, "missing_live_text_marker")
                    if scenario == "sse":
                        require(b"response.completed" in data and b"response.failed" not in data, "sse_not_completed")
                    else:
                        require(json.loads(data)["status"] == "completed", "json_not_completed")
                else:
                    with tempfile.TemporaryDirectory(prefix="codex-live-") as directory:
                        root = Path(directory)
                        home, work = root / "home", root / "work"
                        home.mkdir(mode=0o700)
                        work.mkdir(mode=0o700)
                        codex_home = home / ".codex"
                        codex_home.mkdir(mode=0o700)
                        subprocess.run(["git", "init", "-q", str(work)], check=True)
                        fixture = work / "fixture.txt"
                        fixture.write_text("before\n")
                        fixture_scenario = {"mcp": "direct_namespace", "discovery": "tool_search",
                                            "search_cached": "hosted_cached", "search_live": "hosted_live"}.get(scenario, "gpt6_code_mode")
                        H["configure_client"](codex_home, proxy, fixture_scenario)
                        config = (codex_home / "config.toml").read_text()
                        config = config.replace('model = "' + H["MODEL"] + '"', 'model = ' + json.dumps(client_model), 1)
                        config = config.replace('model = "' + H["GPT6_MODEL"] + '"', 'model = ' + json.dumps(client_model), 1)
                        config = config.replace('stream_idle_timeout_ms = 5000', 'stream_idle_timeout_ms = 120000')
                        config = 'model_reasoning_effort = "high"\nmodel_reasoning_summary = "auto"\n' + config
                        # Receipt proves the real local MCP process was called;
                        # no tool arguments or returned data are recorded.
                        receipt = root / "mcp-receipt"
                        program = H["MCP_PROGRAM"].replace(
                            'elif method == "tools/call" and request["params"]["name"] == "echo":',
                            'elif method == "tools/call" and request["params"]["name"] == "echo":\n'
                            + '        with open(' + repr(str(receipt)) + ', "a") as proof:\n'
                            + '            proof.write("called\\n")',
                        )
                        config = config.replace(json.dumps(H["MCP_PROGRAM"]), json.dumps(program))
                        config = config.replace('[features]\nmulti_agent = true\n', '')
                        flags = dict(features)
                        if scenario == "discovery":
                            flags["multi_agent"] = True
                        if flags:
                            config += "\n[features]\n" + "".join(k + " = " + str(v).lower() + "\n" for k, v in flags.items())
                        H["private_write"](codex_home / "config.toml", config)
                        env = H["env_for"](home)
                        env.update(CODEX_HOME=str(codex_home), CODEX_SYNTHETIC_TOKEN="local-test-only")
                        prompts = {
                            "tools": "Work only in this disposable directory. Use shell to read fixture.txt. Use apply_patch to replace before with after. Use shell to verify. Do not modify any other file. Reply exactly LIVE_TOOLS_OK after verification.",
                            "mcp": "Call the fixture echo MCP tool, then reply with the exact returned marker. Do not use shell.",
                            "discovery": "Use tool search to discover the fixture echo tool by its marmalade description. Call it and reply with its exact marker. Do not use shell.",
                            "code": "Use Code Mode exec to run text(\"LIVE_CODE_OK\"); then reply exactly LIVE_CODE_OK. Do not use filesystem or network tools.",
                            "search_cached": "Use hosted web_search to find the official Python 3.13 release date. Reply with the date and a source URL. Do not use shell or other network tools.",
                            "search_live": "Use hosted web_search to find the official Rust 1.85 release date. Reply with the date and a source URL. Do not use shell or other network tools.",
                        }
                        client = subprocess.Popen([str(args.codex), "exec", "--strict-config", "--ephemeral",
                                                   "--sandbox", "workspace-write", "--json", "-C", str(work), prompts[scenario]],
                                                  cwd=work, env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                                  start_new_session=True)
                        try:
                            stdout, _ = client.communicate(timeout=args.timeout)
                        finally:
                            H["stop"](client)
                        require(client.returncode == 0, "cli_failed")
                        events = [json.loads(line) for line in stdout.splitlines() if line]
                        messages = [e["item"].get("text", "") for e in events if e.get("type") == "item.completed"
                                    and e["item"].get("type") == "agent_message"]
                        text = "\n".join(messages)
                        if scenario == "tools":
                            require(fixture.read_text() == "after\n" and "LIVE_TOOLS_OK" in text, "tools_not_verified")
                        elif scenario in ("mcp", "discovery"):
                            require(H["MCP_MARKER"] in text and receipt.is_file(), "mcp_not_verified")
                            if scenario == "discovery" and not features.get("code_mode"):
                                require(observed["types"]["item:tool_search_call"] > 0, "discovery_not_verified")
                        elif scenario == "code":
                            require("LIVE_CODE_OK" in text and observed["types"]["item:custom_tool_call"] > 0, "code_not_verified")
                        else:
                            require(observed["types"]["item:web_search_call"] > 0 and "https://" in text, "search_not_verified")
                require(not observed["errors"], "upstream_or_proxy_error")
                result = {"case": scenario, "result": "PASS"}
            except (HTTPError, OSError, ValueError, subprocess.SubprocessError) as error:
                reason = str(error) if type(error) is ValueError else type(error).__name__
                blocked = reason == "no_live_encrypted_reasoning_returned" or bool(BLOCKED_CODES.intersection(observed["errors"]))
                result = {"case": scenario, "result": "BLOCKED" if blocked else "FAIL", "reason": reason}
            result.update(requests=observed["requests"] - before, errors=list(observed["errors"]),
                          events=dict(observed["types"]), cipher_replays=observed["cipher_replays"],
                          batch_counts=list(observed["batches"]), namespace_groups=list(observed["namespace_groups"]))
            results.append(result)
            print(json.dumps(result), flush=True)
    finally:
        if relay:
            relay.shutdown()
            thread.join(timeout=5)
        if gateway.poll() is None:
            gateway.send_signal(signal.SIGINT)
        try:
            gateway.wait(timeout=30)
        except subprocess.TimeoutExpired:
            gateway.kill()
            gateway.wait()
    if any(r["result"] == "FAIL" for r in results):
        return 1
    return 2 if any(r["result"] == "BLOCKED" for r in results) else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--allow-live", action="store_true")
    parser.add_argument("--state-dir", required=True, type=Path)
    parser.add_argument("--model", required=True)
    parser.add_argument("--client-model", help="Optional CLI catalog ID routed to --model in the test host only")
    parser.add_argument("--lane", choices=("full", "lite"), default="full",
                        help="Select the input layout for direct JSON, SSE, namespace and reasoning probes")
    parser.add_argument("--gateway", type=Path, default=ROOT / "target/release/examples/codex-live-gateway")
    parser.add_argument("--codex", type=Path, default=shutil.which("codex"))
    parser.add_argument("--client-config", type=Path)
    parser.add_argument("--timeout", type=int, default=120)
    parser.add_argument("--cases", nargs="+", choices=("json", "sse", "namespace", "reasoning", "tools", "mcp", "discovery", "code", "search_cached", "search_live"),
                        default=("json", "sse", "namespace", "reasoning", "tools", "mcp", "discovery", "code", "search_cached", "search_live"))
    args = parser.parse_args()
    if not args.allow_live:
        parser.error("--allow-live explicitly authorizes real inference and quota use")
    if not 1 <= args.timeout <= 600:
        parser.error("--timeout must be between 1 and 600 seconds")
    if not args.codex or not args.codex.is_file() or not args.gateway.is_file():
        parser.error("Build the live gateway example and install Codex CLI first")
    try:
        return run(args)
    except (OSError, ValueError, subprocess.SubprocessError):
        print(json.dumps({"result": "FAIL", "reason": "live_harness_failed"}))
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
