"""Standard library coverage tests with an independent, simulated paged reader."""
import json
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import intake


class Reader:
    def __init__(self, pages):
        self.pages = pages
        self.i = len(pages) - 1
        self.work = tempfile.TemporaryDirectory()
        self.path = Path(self.work.name)

    def capture(self, file):
        p = self.pages[self.i]
        file.write_bytes(p[2].encode())
        return p if len(p) == 6 else (*p, "page")

    def begin(self):
        self.i = 0

    def previous(self):
        self.i = max(0, self.i - 1)

    def next(self):
        self.i = min(self.i + 1, len(self.pages) - 1)

    def extract(self):
        return intake.capture_book("Play", self.path, self.capture, self.next, self.begin,
                                   self.previous, wait=lambda _: None)


class IntakeTests(unittest.TestCase):
    def test_txt_preserves_greek_and_docx_runs_and_breaks(self):
        with tempfile.TemporaryDirectory() as d:
            folder = Path(d)
            script = "ΑΝΝΑ\nΜην ανοίξεις."
            txt = folder / "scene.txt"
            txt.write_bytes(script.encode("utf-16"))
            self.assertEqual(intake.extract_file(txt, folder), script)
            doc = folder / "scene.docx"
            with zipfile.ZipFile(doc, "w") as archive:
                archive.writestr("word/document.xml", '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>ΑΝΝΑ</w:t><w:br/><w:t>Μην </w:t></w:r><w:r><w:t>ανοίξεις.</w:t></w:r><w:del><w:r><w:t>omitted</w:t></w:r></w:del></w:p></w:body></w:document>')
            self.assertEqual(intake.extract_file(doc, folder), script)

    def test_distinct_screens_on_same_printed_page(self):
        reader = Reader([(1, 2, "First line", False, False), (1, 2, "Second line", False, False),
                         (2, 2, "Third line", True, True)])
        self.addCleanup(reader.work.cleanup)
        self.assertEqual(reader.extract(), "First line\n\nSecond line\n\nThird line")
        audit = (reader.path / "kindle-pages/pages.jsonl").read_text().splitlines()
        self.assertEqual([json.loads(r)["page"] for r in audit], [1, 1, 2])

    def test_gap_duplicate_stall_and_missing_start_preserve_partial(self):
        for frames, expected in [
            ([(1, 3, "A", False, False), (3, 3, "C", True, True)], "sequence"),
            ([(1, 2, "A", False, False), (1, 2, "B", False, False), (1, 2, "A", False, False)], "Duplicate"),
            ([(1, 2, "A", False, False)], "did not advance"),
            ([(2, 3, "B", False, False)], "beginning"),
            ([(1, 3, "A", True, False)], "before the advertised"),
        ]:
            with self.subTest(expected):
                reader = Reader(frames)
                self.addCleanup(reader.work.cleanup)
                with self.assertRaisesRegex(ValueError, expected):
                    reader.extract()
                self.assertTrue((reader.path / "kindle-pages/current.png").is_file())

    def test_location_screen_turns(self):
        reader = Reader([(1, 640, "Opening", False, False, "location"),
                         (42, 640, "Scene", False, False, "location"),
                         (634, 640, "Curtain", True, False, "location")])
        self.addCleanup(reader.work.cleanup)
        reader.begin = lambda: None  # Home may leave us in the last chapter
        self.assertEqual(reader.extract(), "Opening\n\nScene\n\nCurtain")
        rows = (reader.path / "kindle-pages/pages.jsonl").read_text().splitlines()
        self.assertEqual([json.loads(r)["location"] for r in rows], [1, 42, 634])

    def test_verified_cover_converts_from_location_to_printed_page(self):
        reader = Reader([(1, 644, "Cover", False, False, "location"),
                         (1, 61, "Opening", False, False), (2, 61, "Scene", False, False)])
        self.addCleanup(reader.work.cleanup)
        progress = []
        def capture(path):
            if reader.i == 2:
                raise intake.EndSheet()
            return reader.capture(path)
        with self.assertRaisesRegex(ValueError, "before the advertised end"):
            intake.capture_book("Play", reader.path, capture, reader.next,
                                lambda: (reader.begin() or True), self.fail, wait=lambda _: None,
                                progress=lambda **kw: progress.append(kw))
        self.assertEqual([p["page"] for p in progress], [1, 2])
        rows = (reader.path / "kindle-pages/pages.jsonl").read_text().splitlines()
        self.assertEqual([json.loads(r)["total"] for r in rows], [644, 61])

    def test_confirmed_play_ending_and_recommendation_sheet(self):
        reader = Reader([(1, 3, "Cover", False, False), (2, 3, "Darkness.\nThe End.", False, False),
                         (3, 3, "This is a review sheet.", False, False)])
        self.addCleanup(reader.work.cleanup)
        def capture(path):
            if reader.i == 2:
                raise intake.EndSheet()
            return reader.capture(path)
        result = intake.capture_book("Play", reader.path, capture, reader.next,
                                     lambda: (reader.begin() or True), self.fail, wait=lambda _: None)
        self.assertEqual(result, "Cover\n\nDarkness.\nThe End.")
        self.assertTrue((reader.path / "kindle-pages/end-of-play.txt").exists())

    def test_stale_frames_never_resend_page_turn(self):
        reader = Reader([(1, 2, "One", False, False), (2, 2, "Two", True, True)])
        self.addCleanup(reader.work.cleanup)
        turns = []
        stale = [True, True]
        def capture(path):
            if turns and stale:
                stale.pop()
                if not stale:
                    raise intake.ChangedScreen("turning")
            elif turns:
                reader.i = 1
            return reader.capture(path)
        result = intake.capture_book("Play", reader.path, capture, lambda: turns.append(1),
                                     lambda: (reader.begin() or True), self.fail, wait=lambda _: None)
        self.assertEqual(result, "One\n\nTwo")
        self.assertEqual(len(turns), 1)

    def test_location_footer(self):
        footer = "Location 42 of 640 · 1 minute left in chapter · 2%"
        state = json.dumps({"window": 2, "counters": [footer], "end": False}).encode()
        lines = json.dumps([{"text": "Curtain", "top": .4}, {"text": footer, "top": .91}]).encode()
        with patch.object(intake, "run", side_effect=[state, b"", state, lines]):
            self.assertEqual(intake.read_screen("helper", "Play", "output.png"),
                             (42, 640, "Curtain", False, False, "location"))

    def test_short_title_excludes_full_edition_header_only_from_chrome(self):
        state = json.dumps({"window": 2, "counters": ["Location 1 of 5"], "end": False}).encode()
        lines = json.dumps([{"text": "THE RIVER (NHB MODERN PLAYS BOOK O)", "top": .08},
                            {"text": "The River", "top": .4},
                            {"text": "The River Runs", "top": .41}]).encode()
        with patch.object(intake, "run", side_effect=[state, b"", state, lines]):
            self.assertEqual(intake.read_screen("helper", "The River", "output.png")[2],
                             "The River\nThe River Runs")

    def test_ocr_and_accessible_page_counter_must_agree(self):
        state = json.dumps({"window": 2, "counters": ["Page 1 of 5"], "end": False}).encode()
        lines = json.dumps([{"text": "ANNA", "top": .4}, {"text": "Page 3 of 5", "top": .93}]).encode()
        with patch.object(intake, "run", side_effect=[state, b"", state, lines]):
            with self.assertRaisesRegex(ValueError, "unambiguous"):
                intake.read_screen("helper", "Play", "output.png")


if __name__ == "__main__":
    unittest.main()
