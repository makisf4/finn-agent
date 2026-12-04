"""Local document extraction and capture of the visible Kindle reader on macOS."""
import json
import re
import shutil
import subprocess
import sys
import time
import zipfile
from pathlib import Path
from xml.etree import ElementTree as ET

MAX_BYTES = 100 * 1024 * 1024
MAX_SCREENS = 5000
NAMESPACE = "{http://schemas.openxmlformats.org/wordprocessingml/2006/main}"
COUNTER = re.compile(r"(page|σελίδα|location|θέση)\s+(\d[\d,]*)\s*(?:of|από|/)\s*(\d[\d,]*)", re.I)
KINDLE_ID = "com.amazon.Lassen"


def run(arguments, *, timeout=120):
    try:
        result = subprocess.run([str(x) for x in arguments], stdin=subprocess.DEVNULL,
                                capture_output=True, timeout=timeout, check=False)
    except subprocess.TimeoutExpired as e:
        raise ValueError(f"{Path(str(arguments[0])).name} timed out during source intake.") from e
    if result.returncode:
        reason = result.stderr.decode("utf-8", "replace").strip()[-1500:]
        raise ValueError(reason or f"{Path(str(arguments[0])).name} failed during source intake.")
    return result.stdout


def native_helper(work):
    folder = Path(__file__).resolve().parent
    if folder.parent.name == "Resources" and folder.parent.parent.name == "Contents":
        helper = folder.parent.parent / "MacOS/play-intake"
        if not helper.is_file():
            raise ValueError("This Finn installation is missing its native source reader.")
        return helper
    helper = work / "play-intake"
    if not helper.exists():
        if sys.platform != "darwin":
            raise ValueError("PDF/OCR and Kindle source intake require macOS.")
        run(["/usr/bin/xcrun", "swiftc", "-swift-version", "5", "-module-cache-path",
             work / "swift-cache", folder / "PlayIntake.swift", "-o", helper], timeout=300)
    return helper


def read_docx(path):
    parts = []
    with zipfile.ZipFile(path) as book:
        if len(book.infolist()) > 10000 or sum(item.file_size for item in book.infolist()) > 250 * 1024**2:
            raise ValueError("DOCX exceeds the expanded package limit.")
        for name in ("word/document.xml", "word/footnotes.xml", "word/endnotes.xml"):
            if name not in book.namelist():
                if name == "word/document.xml":
                    raise ValueError("The DOCX has no main document.")
                continue
            data = book.read(name)
            if b"<!DOCTYPE" in data or b"<!ENTITY" in data:
                raise ValueError("Unexpected XML declarations in DOCX.")
            root = ET.fromstring(data)
            # Visit visible runs in reading order, including tables and text boxes.
            def visit(e):
                tag = e.tag.removeprefix(NAMESPACE)
                if tag in {"del", "moveFrom", "instrText", "delText", "rPr", "pPr"}:
                    return
                if tag == "t":
                    parts.append(e.text or "")
                elif tag == "tab":
                    parts.append("\t")
                elif tag in {"br", "cr"}:
                    parts.append("\n")
                elif tag == "noBreakHyphen":
                    parts.append("‑")
                else:
                    for child in e:
                        visit(child)
                    if tag == "p":
                        parts.append("\n")
            visit(root)
    return "".join(parts)


PAGES_EXPORT = '''
on run argv
    set src to POSIX file (item 1 of argv)
    set dst to POSIX file (item 2 of argv)
    tell application id "com.apple.iWork.Pages"
        set doc to open src
        try
            export doc to dst as PDF
        on error why number code
            close doc saving no
            error why number code
        end try
        close doc saving no
    end tell
end run
'''


def extract_file(path: Path, work: Path) -> str:
    path, work = Path(path).resolve(strict=True), Path(work)
    work.mkdir(parents=True, exist_ok=True)
    suffix = path.suffix.casefold()
    if path.is_file() and path.stat().st_size > MAX_BYTES:
        raise ValueError("Source exceeds the 100 MB file limit.")
    if suffix == ".pages":
        # Pages opens only a private copy; the user's open document is untouched.
        copy = work / "document.pages"
        if path.is_dir():
            total = 0
            for item in path.rglob("*"):
                if item.is_symlink():
                    raise ValueError("Unexpected symbolic link in Pages package.")
                if item.is_file():
                    total += item.stat().st_size
                    if total > MAX_BYTES:
                        raise ValueError("Pages package exceeds 100 MB.")
            shutil.copytree(path, copy)
        else:
            shutil.copyfile(path, copy)
        exported = work / "pages-export.pdf"
        run(["/usr/bin/osascript", "-e", PAGES_EXPORT, str(copy), str(exported)], timeout=180)
        text = extract_file(exported, work)
    elif not path.is_file():
        raise ValueError("Select a regular source document.")
    elif suffix in {".txt", ".md"}:
        data = path.read_bytes()
        encoding = "utf-16" if data.startswith((b"\xff\xfe", b"\xfe\xff")) else "utf-8-sig"
        try:
            text = data.decode(encoding)
        except UnicodeDecodeError as e:
            raise ValueError("Save the text as UTF-8 or UTF-16 and retry.") from e
    elif suffix == ".docx":
        text = read_docx(path)
    elif suffix == ".pdf":
        helper = native_helper(work)
        # Keep individual extracted pages, including partial output from a failed OCR run.
        record = work / "pdf-pages.jsonl"
        with record.open("wb") as ledger:
            result = subprocess.run([str(helper), "pdf", str(path)], stdin=subprocess.DEVNULL,
                                    stdout=ledger, stderr=subprocess.PIPE, timeout=3600)
        if result.returncode:
            raise ValueError(result.stderr.decode("utf-8", "replace").strip() or "Error reading PDF pages.")
        pages = [json.loads(row) for row in record.read_text("utf-8").splitlines()]
        if not pages or any(p["page"] != i or p["total"] != len(pages) for i, p in enumerate(pages, 1)):
            raise ValueError("Incomplete PDF extraction. Check pdf-pages.jsonl.")
        text = "\n\n".join(p["text"] for p in pages)
    elif suffix in {".rtf", ".odt"}:
        text = run(["/usr/bin/textutil", "-convert", "txt", "-encoding", "UTF-8", "-stdout", path]).decode("utf-8")
    else:
        raise ValueError("Supported sources: PDF, DOCX, TXT, Markdown, Pages, RTF and ODT.")
    text = text.replace("\r\n", "\n").replace("\r", "\n").strip()
    if not text or "\0" in text:
        raise ValueError("Source has no readable text or contains unexpected binary data.")
    return text


def position(label):
    m = COUNTER.fullmatch(label.strip())
    if not m:
        return None
    kind = "location" if m[1].casefold() in {"location", "θέση"} else "page"
    pair = tuple(int(n.replace(",", "")) for n in m.groups()[1:])
    return (*pair, kind) if 1 <= pair[0] <= pair[1] else None


def read_screen(helper, title, target):
    def state():
        return json.loads(run([helper, "kindle-state", title], timeout=15))
    before = state()
    run(["/usr/sbin/screencapture", "-x", "-o", "-l", str(before["window"]), target], timeout=15)
    after = state()
    if before != after:
        raise ValueError("The reader changed during capture. Inspect the partial capture and retry.")
    rows = json.loads(run([helper, "ocr", target], timeout=30))
    counters = set()
    hundred = False
    for label in before["counters"]:
        match = COUNTER.match(label.strip())
        if match:
            counters.add(position(match.group()))
            hundred |= bool(re.search(r"\b100\s*%", label))
    # Locate the reader toolbar using the displayed title. Vision can confuse 0 and O.
    def title_key(value):
        return value.casefold().replace("0", "o").strip()
    titles = {title_key(title), title_key(title.split(" (")[0])}
    toolbar = [r["top"] for r in rows if r["top"] < .12 and title_key(r["text"]) in titles]
    body = []
    for row in rows:
        line = row["text"].strip()
        if not line:
            continue
        chrome = row["top"] < .12 or row["top"] > .82
        if chrome:
            match = COUNTER.search(line)
            if match:
                counters.add(position(match.group()))
                hundred |= bool(re.search(r"\b100\s*%", line))
                continue
            if re.fullmatch(r"\d{1,3}\s*%", line):
                hundred |= bool(re.fullmatch(r"100\s*%", line))
                continue
            if (title_key(line) in titles or line.casefold() in {"kindle", "amazon kindle"}
                    or any(abs(row["top"] - top) < .008 for top in toolbar)
                    or (row["top"] > .82 and row.get("left", 0) > .85
                        and re.fullmatch(r"back(?: to [\d,]+)?|to [\d,]+", line, re.I))
                    or (row["top"] > .95 and line.isdecimal())):
                continue
        body.append(line)
    if len(counters) != 1 or None in counters:
        raise ValueError("Show a single Kindle page with one unambiguous Page or Location counter and its total.")
    if not body:
        raise ValueError("No readable page text. Check the screenshot, permissions and reader view.")
    n, total, kind = counters.pop()
    return n, total, "\n".join(body), before["end"], hundred, kind


def capture_book(title, work, capture, advance, go_to_start, previous, *, wait=time.sleep):
    """Advance exactly once per stable screen. Archive evidence before assembling source."""
    folder = work / "kindle-pages"
    folder.mkdir()
    manifest = folder / "pages.jsonl"
    probe = folder / "current.png"
    def stable():
        previous = None
        for _ in range(5):
            current = capture(probe)
            if current == previous:
                return current
            previous = current
            wait(.25)
        raise ValueError("The Kindle page did not settle. Partial screenshots were retained.")
    go_to_start()
    wait(.7)
    first = stable()
    # Some Kindle editions treat Home as the beginning of a chapter. Walk
    # backwards if necessary, including earlier screenfuls on printed page 1.
    for _ in range(MAX_SCREENS):
        previous()
        wait(.6)
        probe_first = stable()
        if probe_first[:3] == first[:3] and probe_first[5] == first[5]:
            if first[0] != 1:
                raise ValueError("Could not verify the beginning. Show the first page or location of the requested edition and retry.")
            break
        if (probe_first[1] != first[1] or probe_first[5] != first[5] or probe_first[0] > first[0]
                or (first[5] == "page" and first[0] - probe_first[0] > 1)):
            raise ValueError("Kindle changed pagination while seeking the beginning.")
        first = probe_first
    else:
        raise ValueError("Could not establish the first Kindle screen.")
    total = first[1]
    chunks, seen = [], set()
    current = first
    with manifest.open("x", encoding="utf-8") as audit:
        for index in range(1, MAX_SCREENS + 1):
            page, denominator, text, disabled, hundred, kind = current
            key = page, " ".join(text.split())
            if key in seen or denominator != total:
                raise ValueError("Duplicate page or a changed page count. See partial capture.")
            seen.add(key)
            png = folder / f"{index:04d}.png"
            shutil.copyfile(probe, png)
            chunks.append(text)
            audit.write(json.dumps({"screen": index, kind: page, "total": total,
                                    "image": png.name, "text": text}, ensure_ascii=False) + "\n")
            audit.flush()
            if disabled and (page == total or kind == "location"):
                return "\n\n".join(chunks)
            if disabled:
                raise ValueError("Kindle reached the end before the advertised final page.")
            advance()
            wait(.35)
            # A stalled keypress or transition must never count as a new page.
            for _ in range(4):
                nxt = stable()
                if nxt[:3] != current[:3] or nxt[5] != kind:
                    break
                wait(.4)
            else:
                if (page == total or kind == "location") and (nxt[3] or (hundred and nxt[4])):
                    return "\n\n".join(chunks)
                raise ValueError("Kindle did not advance or confirm its final page. Partial capture retained.")
            if (nxt[5] != kind or nxt[1] != total or nxt[0] < page
                    or (kind == "page" and nxt[0] > page + 1)):
                raise ValueError(f"Page sequence changed from {page}/{total} to {nxt[0]}/{nxt[1]}. Partial capture retained.")
            current = nxt
    raise ValueError("Capture limit reached before the end of the book.")


def extract_kindle(title: str, work: Path) -> str:
    title = title.strip()
    if not title or len(title) > 400 or any(ord(c) < 32 for c in title):
        raise ValueError("Enter the exact Kindle book title.")
    work = Path(work)
    work.mkdir(parents=True, exist_ok=True)
    helper = native_helper(work)
    run(["/usr/bin/open", "-b", KINDLE_ID])
    time.sleep(1)
    run([helper, "kindle-open", title], timeout=45)
    time.sleep(.8)
    return capture_book(title, work, lambda p: read_screen(helper, title, p),
                        lambda: run([helper, "kindle-next", title], timeout=15),
                        lambda: run([helper, "kindle-begin", title], timeout=15),
                        lambda: run([helper, "kindle-previous", title], timeout=15))
