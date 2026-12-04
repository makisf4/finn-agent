"""Offline restart regression for the production Finn desktop protocol."""

import argparse
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import queue
import subprocess
import sys
import tempfile
import threading
import time
import uuid


TIMEOUT = 15
ORIGINAL = (
    "Create Desktop/first.txt containing exactly FIRST and Desktop/second.txt "
    "containing exactly SECOND. Create the first file before the second."
)
CONTINUE = "συνέχισε"


def tool_call(name, arguments):
    return {"tool_calls": [{"index": 0, "id": f"call_{uuid.uuid4().hex}",
                            "type": "function", "function": {
                                "name": name, "arguments": json.dumps(arguments)}}]}


class Provider(BaseHTTPRequestHandler):
    def do_POST(self):
        try:
            request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            tools = {t["function"]["name"]: t["function"] for t in request.get("tools", [])}
            if "finn_preflight_echo" in tools:
                nonce = tools["finn_preflight_echo"]["parameters"]["properties"]["nonce"]["const"]
                delta = tool_call("finn_preflight_echo", {"nonce": nonce})
            else:
                delta = self.server.scenario.respond(request, tools)
                if delta is None:  # Engine exited while waiting for the next answer.
                    return
            reason = "tool_calls" if "tool_calls" in delta else "stop"
            chunks = [{"delta": delta}, {"delta": {}, "finish_reason": reason}]
            body = "".join("data: " + json.dumps({"id": "test", "choices": [chunk]}) + "\n\n"
                           for chunk in chunks) + "data: [DONE]\n\n"
            data = body.encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        except Exception as error:
            self.server.scenario.errors.append(str(error) or repr(error))
            self.send_error(500)

    def log_message(self, *_):
        pass


class Scenario:
    def __init__(self):
        self.restarted = False
        self.saw_first_result = threading.Event()
        self.stopped = threading.Event()
        self.requests = []
        self.errors = []

    def respond(self, request, tools):
        self.requests.append(request)
        if request["messages"][-1]["role"] == "tool":
            if self.restarted:
                return {"content": "first.txt had already been verified. Created second.txt."}
            self.saw_first_result.set()
            assert self.stopped.wait(TIMEOUT), "First engine did not stop in time"
            return None
        name, content = ("second", "SECOND") if self.restarted else ("first", "FIRST")
        assert "write_file" in tools, "write_file unavailable"
        return tool_call("write_file", {"path": f"Desktop/{name}.txt",
                                         "content": content, "overwrite": False})


class Engine:
    def __init__(self, process):
        self.process = process
        self.events = queue.Queue()
        self.reader = threading.Thread(target=self.read, daemon=True)
        self.reader.start()

    def read(self):
        for line in self.process.stdout:
            if line.startswith("FINN_EVENT "):
                self.events.put(json.loads(line.removeprefix("FINN_EVENT ")))
        self.events.put({"event": "EOF"})

    def send(self, **command):
        self.process.stdin.write(json.dumps(command) + "\n")
        self.process.stdin.flush()

    def until(self, *expected):
        deadline = time.monotonic() + TIMEOUT
        while True:
            event = self.events.get(timeout=max(0, deadline - time.monotonic()))
            if event["event"] in expected:
                return event
            if event["event"] in ("failed", "error", "confirmation", "EOF"):
                raise AssertionError(f"Unexpected desktop event while awaiting {expected}: {event}")


@contextmanager
def engine_run(binary, fixture, port):
    # All user-data locations in the child point inside this isolated fixture.
    env = {k: v for k, v in os.environ.items()
           if k.upper() in {"PATH", "SYSTEMROOT", "WINDIR", "TMP", "TEMP", "TMPDIR", "LANG"}}
    env.update(HOME=str(fixture), USERPROFILE=str(fixture),
               XDG_DATA_HOME=str(fixture / "data"), LOCALAPPDATA=str(fixture / "data"),
               NO_PROXY="127.0.0.1", no_proxy="127.0.0.1")
    with subprocess.Popen([binary, "--desktop"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          text=True, encoding="utf-8", cwd=fixture, env=env) as process:
        engine = Engine(process)
        try:
            engine.until("ready")
            engine.send(command="configure", provider="local", model="resume-test",
                        base_url=f"http://127.0.0.1:{port}/v1", vision=False)
            engine.until("configured")
            yield engine
        finally:
            if process.poll() is None:
                process.kill()
            process.wait(timeout=TIMEOUT)
            engine.reader.join(timeout=TIMEOUT)


def run_case(binary, altered):
    state = Scenario()
    with tempfile.TemporaryDirectory(prefix="finn-resume-") as directory, \
            ThreadingHTTPServer(("127.0.0.1", 0), Provider) as server:
        server.scenario = state
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            fixture = Path(directory).resolve()
            desktop = fixture / "Desktop"
            desktop.mkdir()
            first, second = desktop / "first.txt", desktop / "second.txt"
            chat = str(uuid.uuid4())
            with engine_run(binary, fixture, server.server_port) as engine:
                engine.send(command="task", id="original", chat=chat, text=ORIGINAL)
                assert state.saw_first_result.wait(TIMEOUT), f"No completed first tool: {state.errors}"
                assert first.read_bytes() == b"FIRST" and not second.exists()
                # Kill the actual worker while its next provider call is outstanding.
            state.stopped.set()
            if altered:
                first.write_bytes(b"EDITS")
            original_stat = first.stat()
            state.restarted = True
            request_count = len(state.requests)
            boundary = str(uuid.uuid4())
            suite_data = (fixture / "Library/Application Support/FinnAgent"
                          if sys.platform == "darwin" else fixture / "data/FinnAgent")
            conversations = suite_data / "Conversations"
            conversations.mkdir(parents=True, exist_ok=True)
            messages = [
                {"id": str(uuid.uuid4()), "role": "user", "text": ORIGINAL},
                {"id": str(uuid.uuid4()), "role": "assistant",
                 "text": "Task interrupted before completion.", "receiptStatus": "failed"},
                {"id": boundary, "role": "user", "text": CONTINUE},
            ]
            (conversations / f"{chat}.json").write_text(json.dumps({"id": chat, "messages": messages}))
            with engine_run(binary, fixture, server.server_port) as engine:
                engine.send(command="resume_task", id="follow-up", chat=chat, boundary=boundary,
                            text=CONTINUE)
                event = engine.until("result", "failed", "error")
                if altered:
                    assert event["event"] == "failed", event
                    assert not second.exists() and first.read_bytes() == b"EDITS"
                    assert len(state.requests) == request_count, "Conflict reached the provider"
                    assert "first.txt" in str(event), event
                else:
                    assert event["event"] == "result", event
                    assert first.read_bytes() == b"FIRST" and second.read_bytes() == b"SECOND"
                    assert len(state.requests) > request_count, "No resumed model request"
                    user_messages = [m["content"] for m in state.requests[request_count]["messages"]
                                     if m["role"] == "user"]
                    resumed = user_messages[-1]
                    for label, expected in [("Verified completed files: ", first),
                                            ("Remaining files: ", second)]:
                        paths = next(line[len(label):] for line in resumed.splitlines()
                                     if line.startswith(label))
                        assert json.loads(paths) == [str(expected)], resumed
                    finished_count = len(state.requests)
                    engine.send(command="task", id="repeat", chat=chat, text=CONTINUE)
                    replay = engine.until("result", "failed", "error")
                    assert replay["event"] == "result" and replay["tool_calls"] == 0, replay
                    assert len(state.requests) == finished_count, "Completed task reached provider"
                assert (original_stat.st_ino, original_stat.st_mtime_ns) == (
                    first.stat().st_ino, first.stat().st_mtime_ns)
                assert not state.errors, state.errors
        finally:
            state.stopped.set()
            server.shutdown()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("engine", type=Path)
    binary = parser.parse_args().engine.resolve()
    for changed in [False, True]:
        run_case(binary, changed)
    print("Desktop restart passed: completed output retained, remaining file created, manual edit detected.")
