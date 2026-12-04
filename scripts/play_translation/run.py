"""Translate a play through Codex CLI, independently of Finn's chat provider."""
import argparse
import fcntl
import json
import os
from pathlib import Path
import re
import signal
import sys
import time
import uuid
import tempfile

# This module also runs from the read-only, signed application bundle.
sys.dont_write_bytecode = True


class JobRecord:
    """One writer per job. Readers always see a whole JSON document."""

    def __init__(self, title, source, output):
        self.directory = Path.home() / "Library/Application Support/Finn/play-jobs"
        self.directory.mkdir(mode=0o700, parents=True, exist_ok=True)
        job_id = str(uuid.uuid4())
        self.path = self.directory / f"{job_id}.json"
        self.lock = (self.directory / f"{job_id}.lock").open("xb")
        try:
            fcntl.flock(self.lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.fields = {
                "version": 1, "id": job_id, "title": title, "source": source, "output": str(output),
                "status": "running", "stage": "extracting", "message": "",
                "chunk": None, "total": None, "attempt": None, "page": None,
                "score": None, "pid": os.getpid(), "started": time.time(),
            }
            self.update(message="Extracting the source text…")
        except BaseException:
            self.lock.close()
            raise

    def update(self, **changes):
        previous = self.fields
        fields = {**previous, **changes, "updated": time.time()}
        # Keep a short progress label; scripts and document text stay in the job folder.
        fields["message"] = " ".join(str(fields["message"]).split())[:500]
        recent = previous.get("recentMessages", [])
        if fields["message"] and (not recent or recent[-1] != fields["message"]):
            fields["recentMessages"] = (recent + [fields["message"]])[-80:]
        with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=self.directory,
                                         prefix=".update-", delete=False) as f:
            pending = Path(f.name)
            try:
                json.dump(fields, f, ensure_ascii=False)
                f.flush()
                os.fsync(f.fileno())
                os.replace(pending, self.path)
                self.fields = fields
            finally:
                pending.unlink(missing_ok=True)

    def close(self):
        # The file remains as a stable lock target; flock is released even on a crash.
        self.lock.close()


def stop(signum, frame):
    raise KeyboardInterrupt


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
    record = JobRecord(title, "file" if args.file else "kindle", job)
    old_handler = signal.signal(signal.SIGTERM, stop)
    try:
        work = job / "input"
        work.mkdir()
        if args.file:
            print("Extracting the source text…", flush=True)
        def report_capture(**fields):
            record.update(**fields)
            print(fields["message"], flush=True)

        text = (intake.extract_file(args.file.resolve(), work, progress=report_capture) if args.file
                else intake.extract_kindle(title, work, progress=report_capture))
        if not isinstance(text, str) or not text.strip():
            raise ValueError("The source contained no readable play text.")
        (job / "original.txt").write_text(text, encoding="utf-8")
        message = "Source saved. Starting Greek translation through Codex CLI…"
        record.update(stage="translating", message=message)
        print(message, flush=True)
        translate.translate_play(text, job, progress=record.update)
        report = json.loads((job / "assessment.json").read_text(encoding="utf-8"))
        if report["status"] == "needs_human_review":
            message = "Draft exported. The assessment lists points that need human review."
            record.update(status="needs_human_review", stage="finished", score=report["score"], message=message)
            print(message, flush=True)
            return 3
        if report["status"] != "passed":
            raise ValueError("The assessment did not return a recognized outcome.")
        message = "Greek translation, notes and quality assessment are ready."
        record.update(status="completed", stage="finished", score=report["score"], message=message)
        print(message, flush=True)
        return 0
    except KeyboardInterrupt:
        record.update(status="cancelled", message="Translation cancelled.")
        print("Translation cancelled.", file=sys.stderr, flush=True)
        return 130
    except Exception as error:
        record.update(status="failed", message=str(error) or type(error).__name__)
        print("Translation stopped: " + str(error), file=sys.stderr, flush=True)
        return 1
    finally:
        signal.signal(signal.SIGTERM, old_handler)
        record.close()



if __name__ == "__main__":
    sys.exit(main())
