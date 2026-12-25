"""Offline desktop protocol test for the macOS model-files build."""
from pathlib import Path
import runpy
import shutil
import sys
import tempfile
import threading
import uuid
from http.server import ThreadingHTTPServer
from zipfile import ZipFile

helpers = runpy.run_path(str(Path(__file__).with_name("check-desktop-resume.py")))
tool_call = helpers["tool_call"]
samples = {
    "xlsx": ("from openpyxl import Workbook\nw=Workbook()\nw.active['A1']=42\nw.save(output)",
             "from openpyxl import load_workbook\nassert load_workbook(inputs[0]).active['A1'].value==42"),
    "docx": ("from docx import Document\nd=Document()\nd.add_paragraph('Καλημέρα')\nd.save(output)",
             "from docx import Document\nassert Document(inputs[0]).paragraphs[0].text=='Καλημέρα'"),
    "pptx": ("from pptx import Presentation\np=Presentation()\np.slides.add_slide(p.slide_layouts[0])\np.save(output)",
             "from pptx import Presentation\nassert len(Presentation(inputs[0]).slides)==1"),
    "pdf": ("from reportlab.pdfgen.canvas import Canvas\nc=Canvas(output)\nc.drawString(42,500,'Finn')\nc.save()",
            "from pypdf import PdfReader\nassert 'Finn' in PdfReader(inputs[0]).pages[0].extract_text()"),
}


class ScriptedModel:
    def __init__(self, ext):
        self.ext, self.errors, self.turn = ext, [], 0
        self.path = "Desktop/demo." + ext

    def respond(self, request, tools):
        self.turn += 1
        assert not set(tools).intersection({"document_create", "spreadsheet_update", "artifact_read", "pdf_transform_pages"})
        code, verify = samples[self.ext]
        if self.turn == 1:
            assert "file_generate" in tools, list(tools)
            return tool_call("file_generate", {"paths": [], "path": self.path, "code": code,
                                               "verify": verify + "\nprint('OK')"})
        reply = request["messages"][-1]["content"]
        if self.turn == 2:
            assert "created" in reply and "sha256" in reply, reply
            assert "file_analyze" in tools
            return tool_call("file_analyze", {"paths": [self.path], "code": verify + "\nprint('verified')"})
        assert self.turn == 3 and "verified" in reply, reply
        return {"content": "Verified."}


def check(binary):
    with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer(("127.0.0.1", 0), helpers["Provider"]) as server:
        home = Path(tmp).resolve()
        (home / "Desktop").mkdir()
        location = Path("Library/Application Support/FinnFileRuntime-v1")
        shutil.copytree(Path.home() / location, home / location, symlinks=True)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            for ext in samples:
                model = server.scenario = ScriptedModel(ext)
                with helpers["engine_run"](binary, home, server.server_port) as engine:
                    engine.send(command="task", id="file", chat=str(uuid.uuid4()),
                                text=f"Δημιούργησε στην επιφάνεια εργασίας το {model.path} και έλεγξέ το.")
                    event = engine.until("result", "failed", "error")
                    assert event["event"] == "result" and model.turn == 3, (model.errors, event)
                    file = home / model.path
                    if ext == "pdf":
                        assert file.read_bytes().startswith(b"%PDF-")
                    else:
                        with ZipFile(file) as package:
                            assert package.testzip() is None
                    print(ext, "verified", file.stat().st_size, "bytes")
        finally:
            server.shutdown()


if __name__ == "__main__":
    check(Path(sys.argv[1]).resolve())
