"""Offline regression checks for the Codex translation and editorial review workflow."""
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import zipfile
from xml.etree import ElementTree as ET

from scripts.play_translation import translate


FAKE = r'''#!/usr/bin/env python3
import json, os, sys
from pathlib import Path

args = sys.argv[1:]
assert args[-1] == '-' and '--ignore-user-config' in args and '--ephemeral' in args
assert 'model_provider="openai"' in args
assert "OPENROUTER_API_KEY" not in os.environ
assert not any("OPENAI_BASE_URL" == name for name in os.environ)
prompt = sys.stdin.read()
job = json.loads(prompt.split("Return only the requested JSON.\n", 1)[1])
stage, data = job["stage"], job["data"]
state = Path(__file__).parent
mode = (state / "mode").read_text()
with (state / "events").open("a") as out:
    print(stage, file=out)
if stage == "translate":
    translations = {"Scene I": "Σκηνή Α΄", "ANN: Stop.": "ΑΝΝΑ: Στάσου.",
                    "BEN: Not yet.": "ΜΠΕΝ: Όχι ακόμα."}
    items = [{"id": u["id"], "greek": translations[u["text"]]} for u in data["source"]]
    if mode == "persistently_missing" or (mode == "omit_first" and data["previous"] is None):
        items.pop()
    answer = {"units": items, "notes": [{"id": "u2", "original": "Stop.", "greek": "Στάσου.",
                                        "explanation": "Το ρήμα απευθύνεται σε ένα πρόσωπο."}],
              "choices": [{"original":"ANN", "greek":"ΑΝΝΑ"}]}
else:
    p = data["passages"][0]
    issue = {"chunk": p["chunk"], "id": "u2", "kind": "wrong_speaker", "blocking": False,
             "evidence": "Διαφορετικός ομιλητής.", "correction": "Διόρθωσε το όνομα."}
    issues = []
    score = 99
    if mode == "low":
        score = 94
    if mode == "blocking" or (mode == "global" and stage == "consistency" and
                              (state / "events").read_text().splitlines().count("consistency") == 1):
        issues = [issue]
    answer = {"score": score, "reasoning":"Ελέγχθηκαν οι ατάκες και οι σκηνικές οδηγίες.",
              "issues":issues}
Path(args[args.index("-o") + 1]).write_text(json.dumps(answer))
'''


class TranslationTests(unittest.TestCase):
    def run_pipeline(self, mode):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        job = Path(temp.name)
        codex = job / "codex"
        codex.write_text(FAKE)
        codex.chmod(0o700)
        (job / "mode").write_text(mode)
        source = "Scene I\nANN: Stop.\nBEN: Not yet."
        with patch.dict(os.environ, {"OPENROUTER_API_KEY": "synthetic", "OPENAI_BASE_URL": "invalid"}):
            progress = []
            translate.translate_play(source, job, codex=str(codex), progress=lambda **v: progress.append(v))
        self.assertEqual(progress[0]["stage"], "translating")
        self.assertEqual(progress[-1]["stage"], "exporting")
        self.assertEqual(progress[-1]["score"], json.loads((job / "assessment.json").read_text())["score"])
        self.assertTrue(all(v["total"] == 1 for v in progress))
        attempts = [v["attempt"] for v in progress if v["stage"] == "translating"]
        self.assertEqual(attempts, list(range(1, len(attempts) + 1)))
        self.assertTrue(any(v["stage"] == "reviewing" and v["score"] is not None for v in progress))
        self.assertTrue(any(v["stage"] == "consistency" for v in progress))
        self.assertEqual((job / "original.txt").read_text(), source)
        self.assertIn("Στάσου", (job / "notes.txt").read_text())
        assessment = (job / "assessment.txt").read_text()
        self.assertIn("Τελικός έλεγχος συνοχής", assessment)
        self.assertIn("στόχος 95/100", assessment)
        snapshots = list((job / "work").glob("translation-*/chunk-0001.json"))
        self.assertEqual(len(snapshots), 1)
        self.assertEqual(json.loads(snapshots[0].read_text())["source"][-1]["text"], "BEN: Not yet.")
        with zipfile.ZipFile(job / "translation.docx") as docx:
            text = ET.fromstring(docx.read("word/document.xml"))
            content = "".join(text.itertext())
            if mode == "persistently_missing":
                self.assertIn("BEN: Not yet.", content)
                self.assertIn("Εκκρεμεί μετάφραση", content)
                self.assertIn("BEN: Not yet.", assessment)
            else:
                self.assertIn("ΜΠΕΝ: Όχι ακόμα.", content)
        return json.loads((job / "assessment.json").read_text()), (job / "events").read_text().splitlines()

    def test_missing_line_is_repaired_even_when_model_claims_99(self):
        report, calls = self.run_pipeline("omit_first")
        self.assertEqual(report["status"], "passed")
        self.assertEqual(calls, ["translate", "assess", "translate", "assess", "consistency"])
        self.assertEqual(report["chunks"][0]["attempts"][0]["issues"][-1]["kind"], "omission")

    def test_wrong_speaker_cannot_pass_even_above_threshold(self):
        report, calls = self.run_pipeline("blocking")
        self.assertEqual(report["status"], "needs_human_review")
        self.assertEqual(calls.count("translate"), 1 + translate.MAX_REVISIONS)

    def test_below_threshold_triggers_revisions_then_human_review(self):
        report, calls = self.run_pipeline("low")
        self.assertEqual(report["score"], 94)
        self.assertEqual(report["status"], "needs_human_review")
        self.assertEqual(calls.count("translate"), 1 + translate.MAX_REVISIONS)

    def test_global_pass_can_reopen_a_passing_scene(self):
        report, calls = self.run_pipeline("global")
        self.assertEqual(report["status"], "passed")
        self.assertEqual(calls, ["translate", "assess", "consistency", "translate", "assess", "consistency"])

    def test_heading_and_multiline_turn_stay_together(self):
        chunks = translate.chunks_for("Act I\nANN: The door\nis open.\n\nScene II\nBEN: Yes.")
        self.assertEqual([[u["text"] for u in c] for c in chunks],
                         [["Act I", "ANN: The door\nis open."], ["Scene II", "BEN: Yes."]])
        self.assertEqual(chunks[1][0]["gap"], 1)

    def test_missing_unit_is_retained_and_flagged_for_human_review(self):
        report, _ = self.run_pipeline("persistently_missing")
        self.assertEqual(report["status"], "needs_human_review")

    def test_substantial_untranslated_dialogue_is_blocked(self):
        text = "ANN: There is a time and a place for everything."
        draft = {"units": [{"id": "u1", "greek": text}], "notes": []}
        self.assertTrue(translate.structural_issues(1, [{"id": "u1", "text": text}], draft))

    def test_existing_delivery_is_never_replaced(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp)
            (path / "translation.docx").write_bytes(b"existing")
            with self.assertRaises(FileExistsError):
                translate.translate_play("Act I", path)
            self.assertEqual((path / "translation.docx").read_bytes(), b"existing")


if __name__ == "__main__":
    unittest.main()
