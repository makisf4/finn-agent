#!/usr/bin/env python3
"""Stage fixed, reviewable resources for Finn's internal Linux package."""

from __future__ import annotations

import argparse
import shutil
import stat
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
RESOURCES = ROOT / "desktop" / "src-tauri" / "resources"


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--engine", type=Path, required=True)
    parser.add_argument("--engine-notices", type=Path, required=True)
    parser.add_argument("--desktop-notices", type=Path, required=True)
    args = parser.parse_args()

    engine = args.engine.resolve(strict=True)
    if not engine.is_file():
        raise SystemExit("engine is not a regular file")

    RESOURCES.mkdir(parents=True, exist_ok=True)
    destination = RESOURCES / "finn-engine"
    shutil.copyfile(engine, destination)
    destination.chmod(destination.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    shutil.copyfile(ROOT / "macos" / "Help.html", RESOURCES / "Help.html")
    shutil.copyfile(ROOT / "LICENSE", RESOURCES / "LICENSE.txt")

    notices = "\n\n".join(
        path.read_text(encoding="utf-8").strip()
        for path in [args.engine_notices, args.desktop_notices]
    )
    (RESOURCES / "THIRD-PARTY-NOTICES.txt").write_text(notices + "\n", encoding="utf-8")
    (RESOURCES / "INTERNAL-ONLY.txt").write_text(
        "Finn Linux beta is an unsigned internal test build.\n"
        "It has not completed public release signing or broad distribution validation.\n",
        encoding="utf-8",
    )


if __name__ == "__main__":
    main()
