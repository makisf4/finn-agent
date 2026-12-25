"""Bundle dependency license texts from exact locked Cargo metadata."""
import argparse
import json
from pathlib import Path
import subprocess
import sys

parser = argparse.ArgumentParser()
parser.add_argument("destination", type=Path)
parser.add_argument("--manifest-path", type=Path)
parser.add_argument("--target", action="append", dest="targets")
parser.add_argument(
    "--record-missing",
    action="store_true",
    help="record missing license texts as public-distribution blockers instead of failing",
)
parser.add_argument("--model-files", action="store_true")
args = parser.parse_args()

targets = args.targets or ["aarch64-apple-darwin", "x86_64-apple-darwin"]
cargo_scope = []
if args.manifest_path:
    cargo_scope = ["--manifest-path", str(args.manifest_path.resolve())]

if args.model_files:
    cargo_scope += ["--no-default-features", "--features", "model-files"]

metadata = json.loads(subprocess.check_output(
    ["cargo", "metadata", "--locked", "--format-version", "1", *cargo_scope],
    text=True,
    encoding="utf-8",
))
included = set()
for target in targets:
    tree = subprocess.check_output([
        "cargo", "tree", "--locked", "--target", target,
        "--edges", "normal,build", "--prefix", "none", "--format", "{p}",
        *cargo_scope,
    ], text=True, encoding="utf-8")
    for line in tree.splitlines():
        name, version, *_ = line.split()
        included.add((name, version.removeprefix("v")))
parts = ["Finn includes open-source Rust dependencies.\n"
         "The following package metadata and license/notice texts are retained\n"
         f"from the locked dependency sources for: {', '.join(targets)}.\n"
         "Build dependencies are included conservatively.\n"]
missing = []
retained = 0
for package in sorted(metadata["packages"], key=lambda p: (p["name"], p["version"])):
    if package.get("source") is None:
        continue
    if (package["name"], package["version"]) not in included:
        continue
    retained += 1
    root = Path(package["manifest_path"]).parent
    texts = {path for path in root.iterdir() if path.is_file()
             and path.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "COPYRIGHT"))}
    if package.get("license_file"):
        texts.add(root / package["license_file"])
    parts += ["\n" + "=" * 72 + "\n",
              f"{package['name']} {package['version']}\n",
              f"Declared license: {package.get('license') or 'see license file'}\n",
              f"Source: {package.get('repository') or package.get('source') or 'local'}\n"]
    if not texts:
        missing.append(f"{package['name']} {package['version']}")
    for path in sorted(texts):
        parts += [
            f"\n--- {path.name} ---\n",
            path.read_text(encoding="utf-8", errors="replace"),
            "\n",
        ]
if missing and args.record_missing:
    parts += [
        "\n" + "!" * 72 + "\n",
        "PUBLIC DISTRIBUTION BLOCKED: MISSING DEPENDENCY LICENSE TEXTS\n",
        "This internal evidence file records packages whose published crate did\n",
        "not contain a top-level license text. Resolve every entry before public\n",
        "distribution; a declared SPDX expression is not a substitute here.\n\n",
        *[f"- {package}\n" for package in missing],
    ]
args.destination.parent.mkdir(parents=True, exist_ok=True)
args.destination.write_text("".join(parts), encoding="utf-8")
if missing:
    print("Packages without top-level license texts: " + ", ".join(missing), file=sys.stderr)
    if not args.record_missing:
        sys.exit(1)
print(f"Retained license notices for {retained} locked dependencies")
