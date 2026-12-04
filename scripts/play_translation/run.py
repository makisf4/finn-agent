"""Translate a play through Codex CLI, independently of Finn's chat provider."""
import argparse
import json
import os
from pathlib import Path
import re
import sys
import subprocess
from xml.etree import ElementTree
from zipfile import BadZipFile
import tempfile

# This module also runs from the read-only, signed application bundle.
sys.dont_write_bytecode = True


def main():
    parser = argparse.ArgumentParser(description=__doc__, prog="finn translate-play")
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--file", type=Path, help="Local play file (TXT, Markdown, DOCX, PDF, Pages, RTF or ODT)")
    source.add_argument("--kindle", metavar="TITLE", help="Title in the Mac Kindle library")
    parser.add_argument("--output", required=True, type=Path, help="Parent folder for the new translation")
    args = parser.parse_args()
    title = args.file.stem if args.file else args.kindle.strip()
    if not title or any(ord(char) < 32 for char in title):
        parser.error("Provide a title or a filename without control characters.")
    if args.file and not args.file.exists():
        parser.error("The specified source does not exist.")
    if not args.output.is_dir():
        parser.error("Choose an existing output folder.")

    # Neither the source reader nor its helpers need Finn's cloud credentials.
    for key in list(os.environ):
        if key.startswith('OPENROUTER_') or key == 'OPENAI_API_KEY':
            del os.environ[key]

    import intake
    import translate

    if sys.platform == "darwin" and not sys.stdin.isatty() and os.getpgrp() != os.getpid():
        os.setpgid(0, 0)
    os.umask(0o077)
    safe_title = re.sub(r"[^\w.-]+", "-", title)[:40].strip(".-") or "play"
    job = Path(tempfile.mkdtemp(prefix=safe_title + "-el-", dir=args.output.resolve()))
    print("Output folder: " + str(job), flush=True)
    work = job / "input"
    work.mkdir()
    print("Extracting the source text…", flush=True)
    try:
        text = (intake.extract_file(args.file.resolve(), work) if args.file
                else intake.extract_kindle(title, work))
        if not isinstance(text, str) or not text.strip():
            raise ValueError("The source contained no readable play text.")
        (job / "original.txt").write_text(text, encoding="utf-8")
        print("Source saved. Starting Greek translation through Codex CLI…", flush=True)
        translate.translate_play(text, job)
        report = json.loads((job / "assessment.json").read_text(encoding="utf-8"))
        if report["status"] == "needs_human_review":
            print("Draft exported. The assessment lists points that need human review.", flush=True)
            return 3
        if report["status"] != "passed":
            raise ValueError("The assessment did not return a recognized outcome.")
        print("Greek translation, notes and quality assessment are ready.", flush=True)
        return 0
    except (OSError, RuntimeError, ValueError, KeyError, BadZipFile,
            ElementTree.ParseError, subprocess.SubprocessError) as error:
        print("Translation stopped: " + str(error), file=sys.stderr, flush=True)
        return 1


if __name__ == "__main__":
    sys.exit(main())
