"""Stage the fixed, allowlisted resources for Finn's internal Windows package."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
FIXED_DESTINATION = (ROOT / "desktop/src-tauri/resources").resolve()
EXPECTED_FILES = {
    "finn-engine.exe",
    "Help.html",
    "LICENSE.txt",
    "THIRD-PARTY-NOTICES.txt",
    "INTERNAL-ONLY.txt",
    "staging-inventory.json",
}


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def pe_machine(path: Path) -> int:
    with path.open("rb") as binary:
        header = binary.read(64)
        if len(header) != 64 or header[:2] != b"MZ":
            raise ValueError(f"{path} is not a Windows PE executable")
        pe_offset = struct.unpack_from("<I", header, 0x3C)[0]
        binary.seek(pe_offset)
        if binary.read(4) != b"PE\0\0":
            raise ValueError(f"{path} has no valid PE header")
        machine_bytes = binary.read(2)
        if len(machine_bytes) != 2:
            raise ValueError(f"{path} has a truncated PE header")
        return struct.unpack("<H", machine_bytes)[0]


WINDOWS_ENV_ALLOWLIST = {
    "APPDATA",
    "COMSPEC",
    "HOMEDRIVE",
    "HOMEPATH",
    "LOCALAPPDATA",
    "OS",
    "PATH",
    "PATHEXT",
    "PROGRAMDATA",
    "SYSTEMDRIVE",
    "SYSTEMROOT",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "WINDIR",
}


def sanitized_environment() -> dict[str, str]:
    return {
        name: value
        for name, value in os.environ.items()
        if name.upper() in WINDOWS_ENV_ALLOWLIST
    }


def validate_engine(engine: Path) -> str:
    if engine.name.lower() != "finn.exe" or not engine.is_file() or engine.is_symlink():
        raise ValueError("Expected the release engine executable named finn.exe")
    if pe_machine(engine) != 0x8664:
        raise ValueError("The staged Finn engine must be an x86-64 PE executable")
    if os.name != "nt":
        raise RuntimeError("Windows package resources must be staged on Windows")
    check = subprocess.run(
        [str(engine), "--check"],
        check=True,
        capture_output=True,
        text=True,
        env=sanitized_environment(),
        timeout=30,
    )
    output = check.stdout + check.stderr
    if "OPENROUTER_API_KEY: missing" not in output:
        raise ValueError("The release engine did not pass its credential-free self-check")
    return output


def require_notice(path: Path) -> str:
    if not path.is_file() or path.is_symlink():
        raise ValueError(f"Missing generated dependency notice: {path}")
    text = path.read_text(encoding="utf-8")
    if len(text) < 1000:
        raise ValueError(f"Dependency notice is unexpectedly small: {path}")
    return text


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--engine", type=Path, required=True)
    parser.add_argument("--engine-notices", type=Path, required=True)
    parser.add_argument("--desktop-notices", type=Path, required=True)
    parser.add_argument("--destination", type=Path, required=True)
    args = parser.parse_args()

    destination = args.destination.resolve()
    if destination != FIXED_DESTINATION:
        raise ValueError(f"Windows package resources must be staged at {FIXED_DESTINATION}")
    destination.mkdir(parents=True, exist_ok=True)
    invalid_existing = [
        path.name for path in destination.iterdir()
        if path.is_symlink() or not path.is_file()
    ]
    if invalid_existing:
        raise ValueError(f"Invalid entries already exist in the package stage: {invalid_existing}")
    unexpected = {
        path.name for path in destination.iterdir()
        if path.name not in EXPECTED_FILES
    }
    if unexpected:
        raise ValueError(f"Unexpected files already exist in the package stage: {sorted(unexpected)}")

    engine = args.engine.resolve()
    check_output = validate_engine(engine)
    engine_notices = require_notice(args.engine_notices.resolve())
    desktop_notices = require_notice(args.desktop_notices.resolve())

    shutil.copyfile(engine, destination / "finn-engine.exe")
    shutil.copyfile(ROOT / "macos/Help.html", destination / "Help.html")
    shutil.copyfile(ROOT / "LICENSE", destination / "LICENSE.txt")
    (destination / "THIRD-PARTY-NOTICES.txt").write_text(
        "Finn engine dependency notices\n"
        "================================\n\n"
        + engine_notices
        + "\n\nFinn desktop shell dependency notices\n"
        + "=====================================\n\n"
        + desktop_notices,
        encoding="utf-8",
    )
    (destination / "INTERNAL-ONLY.txt").write_text(
        "UNSIGNED INTERNAL TEST BUILD\n\n"
        "This installer is generated only for Finn engineering verification.\n"
        "This installer is unsigned. Finn is licensed under MIT.\n"
        "Retain the project license and third-party notices with redistributions.\n",
        encoding="utf-8",
    )

    staged = sorted(
        path for path in destination.iterdir()
        if path.name != "staging-inventory.json"
    )
    if {path.name for path in staged} != EXPECTED_FILES - {"staging-inventory.json"}:
        raise ValueError("The package stage does not match the fixed resource allowlist")
    if any(path.is_symlink() or not path.is_file() for path in staged):
        raise ValueError("Every staged resource must be a regular file")
    inventory = {
        "distribution": "unsigned-internal-only",
        "architecture": "x86_64",
        "engine_self_check": check_output.strip(),
        "files": {
            path.name: {"bytes": path.stat().st_size, "sha256": sha256(path)}
            for path in staged
        },
    }
    (destination / "staging-inventory.json").write_text(
        json.dumps(inventory, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(inventory, indent=2, sort_keys=True))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"Windows package staging failed: {error}", file=sys.stderr)
        raise SystemExit(1) from error
