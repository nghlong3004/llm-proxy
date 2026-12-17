#!/usr/bin/env python3
"""Test the live smoke's reporting/early-stop logic locally, without any account or inference."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
GATEWAY = '''import json
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer

class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['content-length'])))
        if sys.argv[2] == 'quota':
            status = 429
            value = {'error': {'code': 'subscription_quota_exhausted'}}
        else:
            status = 200
            value = {'status': 'completed', 'output': [
                {'type': 'message', 'content': [{'type': 'output_text', 'text': 'LIVE_TEXT_OK'}]}
            ]}
            if body.get('tool_choice') == 'required':
                value['output'] = [{'type': 'function_call', 'name': 'smoke_sum',
                                   'call_id': 'fixture', 'arguments': '{"a":173,"b":289}'}]
        data = json.dumps(value).encode()
        if body.get('stream') and status == 200:
            data = b'data: ' + json.dumps({'type': 'response.completed', 'response': value}).encode() + b'\\n\\n'
        self.send_response(status)
        self.send_header('content-length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)

server = HTTPServer(('127.0.0.1', 0), Handler)
print('http://127.0.0.1:' + str(server.server_port), flush=True)
try:
    server.serve_forever()
except KeyboardInterrupt:
    pass
'''


def main():
    with tempfile.TemporaryDirectory(prefix="live-harness-offline-") as directory:
        gateway = Path(directory) / "gateway"
        gateway.write_text("#!" + sys.executable + " -I\n" + GATEWAY)
        gateway.chmod(0o700)
        for mode, cases in [("success", ["json", "sse", "namespace", "reasoning"]),
                            ("quota", ["json", "sse", "namespace"])]:
            result = subprocess.run([
                sys.executable, "-I", str(ROOT / "scripts/check-codex-live.py"),
                "--allow-live", "--state-dir", mode, "--model", "fixture",
                "--gateway", str(gateway), "--codex", sys.executable, "--cases", *cases,
            ], cwd=directory, capture_output=True, text=True, timeout=45, check=False)
            rows = [json.loads(line) for line in result.stdout.splitlines()]
            if result.returncode != 2 or len(rows) != len(cases):
                raise RuntimeError("Wrong blocked exit code or missing case results")
            if mode == "success":
                if [row["result"] for row in rows] != ["PASS", "PASS", "PASS", "BLOCKED"]:
                    raise RuntimeError("Missing reasoning incorrectly classified")
            elif not all(row["result"] == "BLOCKED" for row in rows) or sum(row["requests"] for row in rows) != 1:
                raise RuntimeError("Quota did not block the first case and skip all subsequent requests")
            print(json.dumps({"result": "PASS", "case": mode, "live_upstream_verified": False}))


if __name__ == "__main__":
    main()
