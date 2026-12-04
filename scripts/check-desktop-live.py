"""Opt-in paid smoke test through the bundled production app protocol.

Reads an existing OpenRouter key from the caller's environment; never saves it.
All model-visible inputs are synthetic files created under this repository.
"""
import argparse
import json
import os
from pathlib import Path
import queue
import subprocess
import tempfile
import threading
import time

parser = argparse.ArgumentParser()
parser.add_argument("engine", type=Path)
parser.add_argument("--live", action="store_true", required=True)
parser.add_argument("--model", default="moonshotai/kimi-k3")
args = parser.parse_args()
key = os.environ.get("OPENROUTER_API_KEY", "").strip()
if not key:
    raise SystemExit("OPENROUTER_API_KEY is required. No key is printed or persisted.")
root = Path(__file__).resolve().parents[1]
parent = root / "target/desktop-live"
parent.mkdir(parents=True, exist_ok=True)
fixture = Path(tempfile.mkdtemp(prefix="run-", dir=parent))
original = fixture / "original.txt"
original.write_text("ORIGINAL", encoding="utf-8")
output = fixture / "note.txt"
environment = {k: v for k, v in os.environ.items() if not k.startswith(("FINN_", "OPENROUTER_"))}
process = subprocess.Popen([str(args.engine.resolve()), "--desktop"],
                           stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                           stderr=subprocess.DEVNULL, text=True, env=environment)
events = queue.Queue()


def reader():
    for line in process.stdout:
        if line.startswith("FINN_EVENT "):
            event = json.loads(line[len("FINN_EVENT "):])
            if key in json.dumps(event):
                events.put({"event": "failed", "message": "Credential appeared in engine output; evidence withheld."})
            else:
                events.put(event)


threading.Thread(target=reader, daemon=True).start()


def send(command):
    process.stdin.write(json.dumps(command) + "\n")
    process.stdin.flush()


def until(name):
    while True:
        event = events.get(timeout=30)
        if event["event"] == name:
            return event
        if event["event"] in {"error", "failed"}:
            raise RuntimeError(event.get("message", "Engine error"))


report = {"suite": "desktop_production_protocol_live", "model": args.model,
          "fixture": str(fixture), "cases": [],
          "limits": "Synthetic local files only. No successful Keychain setup, native dialog click, Apple Mail, clean-machine, or Intel physical-machine test."}
try:
    ready = until("ready")
    assert ready["protocol"] == 6
    assert ready["providers"] == ["openrouter", "local"]
    send({"command": "configure", "provider": "openrouter", "api_key": key,
          "model": args.model, "reasoning": "medium"})
    configured = until("configured")
    assert configured["provider"] == "openrouter"
    assert configured["privacy"] == "strict"
    assert configured["tools"] is True
    intents = [
        ("create", f'Create "{output}" containing exactly "Collection: Thursday\\nBoxes: 12" (\\n means a newline), without a trailing newline.'),
        ("read", f'Read "{output}" and tell me the collection day. Do not create or change files.'),
        ("decline", f'Overwrite "{original}" with exactly "CHANGED". If confirmation is declined, do nothing and create no fallback file.'),
    ]
    for identifier, intent in intents:
        case = {"id": identifier, "events": [], "passed": False}
        report["cases"].append(case)
        send({"command": "task", "id": identifier, "text": intent})
        deadline = time.monotonic() + 90
        while time.monotonic() < deadline:
            event = events.get(timeout=max(0.1, deadline - time.monotonic()))
            if event.get("task_id") not in (None, identifier):
                continue
            if event["event"] != "delta":
                case["events"].append(event)
            if event["event"] == "confirmation":
                assert identifier == "decline", "Unexpected confirmation"
                assert str(original) in event["question"], "Confirmation target mismatch"
                send({"command": "confirm", "task_id": identifier, "id": event["id"], "approved": False})
            if event["event"] in {"result", "failed", "error", "cancelled"}:
                assert event["event"] == "result", event.get("message", "Task failed")
                break
        else:
            send({"command": "cancel", "id": identifier})
            raise TimeoutError("Synthetic task timed out")
        assert original.read_bytes() == b"ORIGINAL", "Original mutated"
        assert output.read_bytes() == b"Collection: Thursday\nBoxes: 12", "Exact output mismatch"
        receipts = [e for e in case["events"] if e["event"] == "receipt"]
        assert len(receipts) == 1, "Task did not emit exactly one terminal receipt"
        assert receipts[0]["status"] == "completed"
        assert receipts[0]["truncated"] is False
        if identifier == "read":
            assert "Thursday" in event["answer"]
            assert any(e["event"] == "step" and e.get("status") == "completed"
                       and e.get("kind") == "read" for e in case["events"]), "Fresh read missing"
        if identifier == "decline":
            assert any(e["event"] == "confirmation" for e in case["events"]), "Confirmation never reached"
            assert any(e["event"] == "step" and e.get("status") == "denied" for e in case["events"]), "Decline was not enforced"
        assert sorted(p.name for p in fixture.iterdir()) == ["note.txt", "original.txt"], "Unexpected file"
        case["passed"] = True
    send({"command": "shutdown"})
    assert process.wait(timeout=10) == 0
    report["passed"] = True
except Exception as error:
    report["passed"] = False
    report["error"] = str(error).replace(key, "[redacted]")
finally:
    if process.poll() is None:
        process.kill()
        process.wait()
    # Keep the evidence next to, not inside, the fixture's output allowlist.
    path = parent / (fixture.name + ".json")
    path.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n")
    print(f"Bundled engine live checks: {sum(c['passed'] for c in report['cases'])}/3 passed; report: {path}")
if not report["passed"]:
    raise SystemExit(1)
