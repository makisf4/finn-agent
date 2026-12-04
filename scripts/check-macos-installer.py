"""Verify archive bytes and mount the generated DMG read-only for inspection."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import zipfile

parser = argparse.ArgumentParser()
parser.add_argument("directory", type=Path)
args = parser.parse_args()
directory = args.directory.resolve()
app = directory / "Finn.app"
archives = list(directory.glob("Finn-*-local.zip"))
images = list(directory.glob("Finn-*-local.dmg"))
assert len(archives) == len(images) == 1
archive, image = archives[0], images[0]


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


files = [path for path in app.rglob("*") if path.is_file() and not path.is_symlink()]
with zipfile.ZipFile(archive) as package:
    assert package.testzip() is None
    for path in files:
        name = path.relative_to(directory).as_posix()
        assert hashlib.sha256(package.read(name)).hexdigest() == digest(path), name
subprocess.run(["hdiutil", "verify", str(image)], check=True, stdout=subprocess.DEVNULL)
parent = Path(__file__).resolve().parents[1] / "target/macos-installer-check"
parent.mkdir(parents=True, exist_ok=True)
mount = Path(tempfile.mkdtemp(prefix="mount-", dir=parent))
mounted = False
try:
    subprocess.run(["hdiutil", "attach", "-readonly", "-nobrowse", "-noautoopen",
                    "-mountpoint", str(mount), str(image)], check=True, stdout=subprocess.DEVNULL)
    mounted = True
    assert (mount / "Applications").is_symlink()
    assert os.readlink(mount / "Applications") == "/Applications"
    for path in files:
        copied = mount / path.relative_to(directory)
        assert digest(copied) == digest(path), str(copied)
    subprocess.run(["codesign", "--verify", "--deep", "--strict", str(mount / "Finn.app")], check=True)
finally:
    if mounted:
        subprocess.run(["hdiutil", "detach", str(mount)], check=True, stdout=subprocess.DEVNULL)
report = {"checked_files": len(files), "zip_matches_app": True,
          "dmg_matches_app": True, "dmg_checksum_valid": True,
          "applications_drag_target": "/Applications", "mounted_signature_valid": True,
          "artifacts": {path.name: {"bytes": path.stat().st_size, "sha256": digest(path)} for path in [archive, image]},
          "limits": "Archive/read-only mount verification; not installation on a clean or physical Intel Mac, notarization, or Gatekeeper validation."}
(directory / "installer-verification.json").write_text(json.dumps(report, indent=2) + "\n")
print(json.dumps(report, indent=2))
