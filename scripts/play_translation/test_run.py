"""Registry and runner state transitions using isolated job folders and stub providers."""
from contextlib import ExitStack, redirect_stderr, redirect_stdout
import fcntl
import io
import json
import os
from pathlib import Path
import signal
import sys
import tempfile
import unittest
from unittest.mock import patch
from types import SimpleNamespace
import uuid

from scripts.play_translation import run


class RegistryTests(unittest.TestCase):
    def setUp(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        self.root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        stack.enter_context(patch.object(Path, "home", return_value=self.root))
        stack.enter_context(patch.dict(os.environ))
        stack.enter_context(patch.object(sys, "platform", "linux"))
        stack.enter_context(patch.object(os, "umask"))
        self.registry = self.root / "Library/Application Support/Finn/play-jobs"

    def test_record_atomic_and_locked_while_live(self):
        r = run.JobRecord("Δοκιμή", "file", self.root)
        self.addCleanup(r.close)
        original = r.path.open()
        self.addCleanup(original.close)
        data = json.load(original)
        self.assertEqual(data["id"], str(uuid.UUID(r.path.stem)))
        self.assertEqual(data["status"], "running")
        with r.path.with_suffix(".lock").open("rb") as probe:
            with self.assertRaises(BlockingIOError):
                fcntl.flock(probe, fcntl.LOCK_SH | fcntl.LOCK_NB)
            r.update(stage="reviewing", chunk=2, total=3, attempt=1)
            self.assertNotEqual(os.fstat(original.fileno()).st_ino, r.path.stat().st_ino)
            self.assertEqual(json.loads(r.path.read_text())["chunk"], 2)
            self.assertEqual(r.path.stat().st_mode & 0o777, 0o600)
            r.close()
            fcntl.flock(probe, fcntl.LOCK_SH | fcntl.LOCK_NB)

    def workflow(self, outcome, kindle=False):
        def read():
            path, = self.registry.glob("*.json")
            return json.loads(path.read_text())

        def extract(source, work, *, progress):
            self.assertEqual(read()["stage"], "extracting")
            self.assertTrue(work.is_dir())
            progress(page=1, message="Reading page")
            if outcome == "extract_error":
                raise ValueError("Unreadable page")
            return "Play text."

        def translate(text, job, *, progress):
            self.assertEqual(read()["stage"], "translating")
            self.assertEqual((job / "original.txt").read_text(), text)
            progress(stage="reviewing", chunk=1, total=2, attempt=3, message="Comparing")
            if outcome == "cancel":
                os.kill(os.getpid(), signal.SIGTERM)
            if outcome == "translate_error":
                raise ValueError("Codex stopped")
            (job / "assessment.json").write_text(json.dumps({"status": outcome, "score": 96}))

        modules = {"intake": SimpleNamespace(extract_file=extract, extract_kindle=extract),
                   "translate": SimpleNamespace(translate_play=translate)}
        file = self.root / "test.txt"
        file.write_text("Play text.")
        source = ["--kindle", "A Play"] if kindle else ["--file", str(file)]
        with patch.dict(sys.modules, modules), patch.object(sys, "argv", ["run", *source, "--output", str(self.root)]):
            with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                code = run.main()
        record = read()
        self.assertEqual(record["source"], "kindle" if kindle else "file")
        self.assertEqual(record["page"], 1)
        self.assertIn("Reading page", record["recentMessages"])
        self.assertEqual(record["recentMessages"][-1], record["message"])
        return code, record

    def test_passed_file(self):
        code, r = self.workflow("passed")
        self.assertEqual((code, r["status"], r["stage"], r["score"]), (0, "completed", "finished", 96))

    def test_review_kindle(self):
        code, r = self.workflow("needs_human_review", kindle=True)
        self.assertEqual((code, r["status"], r["stage"]), (3, "needs_human_review", "finished"))

    def test_extraction_error(self):
        code, r = self.workflow("extract_error")
        self.assertEqual((code, r["status"], r["stage"], r["message"]), (1, "failed", "extracting", "Unreadable page"))

    def test_translation_error_preserves_stage(self):
        code, r = self.workflow("translate_error")
        self.assertEqual((code, r["status"], r["stage"], r["attempt"]), (1, "failed", "reviewing", 3))

    def test_cancelled(self):
        code, r = self.workflow("cancel")
        self.assertEqual((code, r["status"], r["stage"]), (130, "cancelled", "reviewing"))
