"""Inspect the actual bundle before calling it an installable artifact."""
import argparse
import json
import plistlib
from pathlib import Path
import subprocess
import tomllib

parser = argparse.ArgumentParser()
parser.add_argument("app", type=Path)
parser.add_argument("--arch", choices=["arm64", "x86_64", "universal"], required=True)
parser.add_argument("--status", choices=["local-testing-only", "signed-not-notarized", "notarized"], required=True)
args = parser.parse_args()
app = args.app.resolve()
info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
with (Path(__file__).resolve().parents[1] / "Cargo.toml").open("rb") as source:
    expected_release_version = tomllib.load(source)["package"]["version"]
assert info["CFBundleIdentifier"] == "org.finnagent.desktop"
assert info["CFBundleShortVersionString"] == expected_release_version.split("-", 1)[0]
assert str(info["CFBundleVersion"]).isdigit() and int(info["CFBundleVersion"]) > 0
assert info["FinnReleaseVersion"] == expected_release_version
assert info["LSMinimumSystemVersion"] == "13.0"
assert info["NSAppleEventsUsageDescription"]
assert (app / "Contents/Resources/Finn.icns").is_file()
assert (app / "Contents/Resources/Help.html").is_file()
assert (app / "Contents/Resources/THIRD-PARTY-NOTICES.txt").stat().st_size > 1000
for module in ("run.py", "intake.py", "translate.py"):
    assert (app / "Contents/Resources/play_translation" / module).is_file()
architectures = {}
for executable in ["Finn", "finn-engine", "play-intake"]:
    path = app / "Contents/MacOS" / executable
    values = subprocess.check_output(["lipo", "-archs", str(path)], text=True).split()
    expected = {"arm64", "x86_64"} if args.arch == "universal" else {args.arch}
    assert set(values) == expected, (executable, values)
    architectures[executable] = values
    for architecture in expected:
        build = subprocess.check_output(["vtool", "-arch", architecture, "-show-build", str(path)], text=True)
        assert "minos 13.0" in build, (executable, architecture, build)
    libraries = subprocess.check_output(["otool", "-L", str(path)], text=True)
    assert "/opt/homebrew" not in libraries and "/usr/local/" not in libraries, libraries
subprocess.run(["codesign", "--verify", "--deep", "--strict", str(app)], check=True)
check = subprocess.check_output([str(app / "Contents/MacOS/finn-engine"), "--check"], text=True,
                                env={"HOME": str(Path.home()), "PATH": "/usr/bin:/bin"})
assert "OPENROUTER_API_KEY: missing" in check
report = {"app": str(app), "version": info["FinnReleaseVersion"],
          "apple_marketing_version": info["CFBundleShortVersionString"],
          "apple_build_version": info["CFBundleVersion"],
          "minimum_macos": info["LSMinimumSystemVersion"], "architectures": architectures,
          "distribution_status": args.status, "engine_check": check,
          "limits": "Bundle/signature inspection is not UI, live-provider, clean-machine, or Intel runtime validation."}
(app.parent / "bundle-verification.json").write_text(json.dumps(report, indent=2) + "\n")
print(json.dumps(report, indent=2))
