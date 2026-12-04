"""Offline checks against the production desktop engine; no real API key."""

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import platform
import queue
import subprocess
import threading
import time

parser = argparse.ArgumentParser()
parser.add_argument("engine", type=Path)
parser.add_argument(
    "--intel",
    action="store_true",
    help="Run Intel slice through Rosetta on Apple Silicon",
)
parser.add_argument(
    "--timeout",
    type=float,
    default=10.0,
    help="Maximum seconds to wait for each protocol event",
)
args = parser.parse_args()


class LocalProviderHandler(BaseHTTPRequestHandler):
    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        request = json.loads(self.rfile.read(length))
        assert self.path == "/v1/chat/completions"
        assert request["stream"] is True
        assert "provider" not in request
        assert "reasoning" not in request
        assert self.headers.get("Authorization") is None
        nonce = None
        for tool in request.get("tools", []):
            function = tool.get("function", {})
            if function.get("name") == "finn_preflight_echo":
                nonce = function["parameters"]["properties"]["nonce"]["const"]
                break
        if nonce is None:
            events = [
                {"id": "cancel-race", "choices": [{"delta": {"content": "unused"}}]},
                {"id": "cancel-race", "choices": [{"delta": {}, "finish_reason": "stop"}]},
            ]
        else:
            events = [
                {"id": "preflight", "choices": [{"delta": {"tool_calls": [{
                    "index": 0,
                    "id": "call_preflight",
                    "type": "function",
                    "function": {
                        "name": "finn_preflight_echo",
                        "arguments": json.dumps({"nonce": nonce}),
                    },
                }]}}]},
                {"id": "preflight", "choices": [{"delta": {}, "finish_reason": "tool_calls"}]},
            ]
        body = "".join(f"data: {json.dumps(event)}\n\n" for event in events)
        body += "data: [DONE]\n\n"
        encoded = body.encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(encoded)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(encoded)

    def log_message(self, *_):
        pass


local_provider = ThreadingHTTPServer(("127.0.0.1", 0), LocalProviderHandler)
local_provider_thread = threading.Thread(target=local_provider.serve_forever, daemon=True)
local_provider_thread.start()
local_base_url = f"http://127.0.0.1:{local_provider.server_port}/v1"

engine = args.engine.resolve()
if not engine.is_file():
    parser.error(f"engine does not exist: {engine}")
if args.timeout <= 0:
    parser.error("--timeout must be greater than zero")

environment = {
    key: value
    for key, value in os.environ.items()
    if not key.upper().startswith(("FINN_", "OPENROUTER_"))
}
environment["NO_COLOR"] = "1"

command = [str(engine), "--desktop"]
if args.intel:
    if platform.system() != "Darwin":
        parser.error("--intel is only supported on macOS with Rosetta")
    command = ["/usr/bin/arch", "-x86_64", *command]

process = subprocess.Popen(
    command,
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
    encoding="utf-8",
    errors="replace",
    env=environment,
)
events: queue.Queue = queue.Queue()
reader_errors: queue.Queue = queue.Queue()
captured_output = []
output_lock = threading.Lock()


def stdout_reader():
    try:
        for line in process.stdout:
            with output_lock:
                captured_output.append(("stdout", line))
            if line.startswith("FINN_EVENT "):
                events.put(json.loads(line[len("FINN_EVENT "):]))
    except (UnicodeError, json.JSONDecodeError) as error:
        reader_errors.put(error)


def stderr_reader():
    try:
        for line in process.stderr:
            with output_lock:
                captured_output.append(("stderr", line))
    except UnicodeError as error:
        reader_errors.put(error)


stdout_thread = threading.Thread(target=stdout_reader, daemon=True)
stderr_thread = threading.Thread(target=stderr_reader, daemon=True)
stdout_thread.start()
stderr_thread.start()


def send(command):
    assert process.stdin is not None
    process.stdin.write(json.dumps(command) + "\n")
    process.stdin.flush()


def until(name):
    deadline = time.monotonic() + args.timeout
    while True:
        if not reader_errors.empty():
            raise reader_errors.get_nowait()
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise AssertionError(f"Timed out waiting for desktop event {name!r}")
        try:
            event = events.get(timeout=remaining)
        except queue.Empty as error:
            raise AssertionError(
                f"Timed out waiting for desktop event {name!r}"
            ) from error
        assert "test-fake-key" not in json.dumps(event), "Credential leaked in event"
        if event["event"] == name:
            return event


try:
    ready = until("ready")
    assert ready["protocol"] == 6
    assert ready["assistant_models"][0] == "moonshotai/kimi-k3"
    assert all("/" in model for model in ready["assistant_models"])
    assert ready["providers"] == ["openrouter", "local"]
    send({"command": "configure", "provider": "openrouter", "api_key": "",
          "model": "moonshotai/kimi-k3", "reasoning": "medium"})
    assert "key" in until("error")["message"].lower()
    # Exercise credential non-disclosure without contacting OpenRouter: the
    # engine reads this nonempty synthetic key, then rejects the image model at
    # its local configuration boundary before constructing a provider request.
    send({"command": "configure", "provider": "openrouter", "api_key": "test-fake-key",
          "model": "openai/gpt-image-2.5-sunburst", "reasoning": "medium"})
    assert "assistant model" in until("error")["message"].lower()
    send({"command": "configure", "provider": "local", "base_url": local_base_url,
          "model": "qwen3:8b", "vision": False})
    configured = until("configured")
    assert configured["provider"] == "local"
    assert configured["model"] == "qwen3:8b"
    assert configured["reasoning"] == "not_requested"
    assert configured["privacy"] == "local_loopback"
    assert configured["tools"] is True
    assert configured["vision"] == "not_declared"
    send({"command": "task", "id": "offline-cancel", "text": "Explain what you can do."})
    assert until("started")["task_id"] == "offline-cancel"
    send({"command": "cancel", "id": "offline-cancel"})
    receipt = until("receipt")
    assert receipt["task_id"] == "offline-cancel"
    assert receipt["status"] == "cancelled"
    assert receipt["steps"] == []
    assert receipt["truncated"] is False
    assert until("cancelled")["task_id"] == "offline-cancel"
    send({"command": "cancel", "id": "offline-cancel"})
    send({"command": "confirm", "task_id": "offline-cancel", "id": 99, "approved": True})
    send({"command": "reset"})
    until("reset")
    send({"command": "shutdown"})
    # Keep stdin open here. A previous implementation blocked shutdown on its
    # stdin reader, so closing the pipe before wait() would hide that regression.
    assert process.wait(timeout=args.timeout) == 0
    stdout_thread.join(timeout=1)
    stderr_thread.join(timeout=1)
    assert not stdout_thread.is_alive(), "stdout reader did not finish"
    assert not stderr_thread.is_alive(), "stderr reader did not finish"
    assert reader_errors.empty(), "Protocol output reader failed"
    with output_lock:
        output = "".join(line for _, line in captured_output)
    assert "test-fake-key" not in output, "Credential leaked in process output"
    print("Production desktop protocol: startup, provider discovery, rejected cloud configurations, local tool preflight, configuration, cancellation, reset, shutdown, and rejected-configuration credential non-disclosure passed.")
finally:
    local_provider.shutdown()
    local_provider.server_close()
    local_provider_thread.join(timeout=1)
    if process.poll() is None:
        process.kill()
        process.wait()
