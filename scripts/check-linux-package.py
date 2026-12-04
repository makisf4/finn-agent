#!/usr/bin/env python3
"""Extract and verify Finn's unsigned internal Linux x86-64 AppImage."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import tomllib


ROOT = Path(__file__).resolve().parents[1]
EXPECTED_RESOURCES = {
    "finn-engine",
    "Help.html",
    "LICENSE.txt",
    "THIRD-PARTY-NOTICES.txt",
    "INTERNAL-ONLY.txt",
}
FORBIDDEN_SUFFIXES = {".a", ".d", ".map", ".pdb", ".rlib", ".rmeta", ".rs"}
LINUX_ENV_ALLOWLIST = {
    "HOME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "PATH",
    "SSL_CERT_DIR",
    "SSL_CERT_FILE",
    "TEMP",
    "TMP",
    "TMPDIR",
}
ELF_CLASS_64 = 2
ELF_DATA_LITTLE_ENDIAN = 1
ELF_MACHINE_X86_64 = 62
APPIMAGE_TYPE_2 = b"AI\x02"
ENGINE_IDENTITY_SECTIONS = (".text", ".rodata")


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def elf_metadata(path: Path) -> dict[str, int]:
    with path.open("rb") as binary:
        header = binary.read(64)
    if len(header) < 20 or header[:4] != b"\x7fELF":
        raise ValueError(f"{path} is not an ELF executable")
    if header[4] != ELF_CLASS_64:
        raise ValueError(f"{path} is not a 64-bit ELF executable")
    if header[5] != ELF_DATA_LITTLE_ENDIAN:
        raise ValueError(f"{path} is not a little-endian ELF executable")
    elf_type, machine = struct.unpack_from("<HH", header, 16)
    if elf_type not in {2, 3}:
        raise ValueError(f"{path} has unsupported ELF type {elf_type}")
    return {"class": 64, "machine": machine, "type": elf_type}


def require_x86_64_elf(path: Path) -> dict[str, int]:
    metadata = elf_metadata(path)
    if metadata["machine"] != ELF_MACHINE_X86_64:
        raise ValueError(f"{path} is not an x86-64 ELF executable")
    return metadata


def elf_section_inventory(
    path: Path, required: tuple[str, ...]
) -> dict[str, dict[str, object]]:
    """Hash immutable code sections without trusting packaging-mutated ELF metadata."""
    content = path.read_bytes()
    if len(content) < 64 or content[:4] != b"\x7fELF" or content[4:6] != b"\x02\x01":
        raise ValueError(f"{path} is not a supported 64-bit little-endian ELF executable")

    section_offset = struct.unpack_from("<Q", content, 40)[0]
    section_entry_size, section_count, names_index = struct.unpack_from("<HHH", content, 58)
    if section_entry_size < 64 or section_count == 0 or names_index >= section_count:
        raise ValueError(f"{path} has no usable ELF section table")
    table_end = section_offset + section_entry_size * section_count
    if section_offset < 64 or table_end > len(content):
        raise ValueError(f"{path} has an invalid ELF section table")

    def section_header(index: int) -> tuple[int, int, int]:
        offset = section_offset + index * section_entry_size
        name_offset = struct.unpack_from("<I", content, offset)[0]
        data_offset, data_size = struct.unpack_from("<QQ", content, offset + 24)
        if data_offset + data_size > len(content):
            raise ValueError(f"{path} has an out-of-bounds ELF section")
        return name_offset, data_offset, data_size

    _, names_offset, names_size = section_header(names_index)
    names = content[names_offset : names_offset + names_size]
    found: dict[str, dict[str, object]] = {}
    for index in range(section_count):
        name_offset, data_offset, data_size = section_header(index)
        if name_offset >= len(names):
            raise ValueError(f"{path} has an invalid ELF section name")
        name_end = names.find(b"\0", name_offset)
        if name_end < 0:
            raise ValueError(f"{path} has an unterminated ELF section name")
        name = names[name_offset:name_end].decode("ascii", errors="strict")
        if name in required:
            if name in found or data_size == 0:
                raise ValueError(f"{path} has an invalid {name} section")
            data = content[data_offset : data_offset + data_size]
            found[name] = {"bytes": data_size, "sha256": hashlib.sha256(data).hexdigest()}

    missing = sorted(set(required) - set(found))
    if missing:
        raise ValueError(f"{path} is missing required ELF sections: {missing}")
    return found


def require_appimage_type_2(path: Path) -> None:
    with path.open("rb") as binary:
        binary.seek(8)
        magic = binary.read(3)
    if magic != APPIMAGE_TYPE_2:
        raise ValueError(f"{path} is not an AppImage type 2 artifact")


def require_executable(path: Path) -> None:
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"Expected a regular executable file: {path}")
    if path.stat().st_mode & (stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH) == 0:
        raise ValueError(f"File is not executable: {path}")


def sanitized_environment(extra: dict[str, str] | None = None) -> dict[str, str]:
    environment = {
        name: value
        for name, value in os.environ.items()
        if name.upper() in LINUX_ENV_ALLOWLIST
    }
    if extra:
        environment.update(extra)
    return environment


def verify_configuration() -> dict[str, str]:
    base = json.loads((ROOT / "desktop/src-tauri/tauri.conf.json").read_text(encoding="utf-8"))
    overlay = json.loads(
        (ROOT / "desktop/src-tauri/tauri.linux-internal.conf.json").read_text(encoding="utf-8")
    )
    package = json.loads((ROOT / "desktop/package.json").read_text(encoding="utf-8"))
    with (ROOT / "desktop/src-tauri/Cargo.toml").open("rb") as source:
        native = tomllib.load(source)["package"]

    version = base["version"]
    if base["productName"] != "Finn" or base["identifier"] != "org.finnagent.desktop":
        raise ValueError("Unexpected Tauri product identity")
    if package["version"] != version or native["version"] != version:
        raise ValueError("Desktop package versions do not match Tauri metadata")
    bundle = overlay.get("bundle", {})
    if bundle.get("active") is not True or bundle.get("targets") != ["appimage"]:
        raise ValueError("The internal Linux overlay must enable only AppImage")
    if bundle.get("createUpdaterArtifacts") is not False:
        raise ValueError("Internal packages must not create updater artifacts")
    resources = bundle.get("resources", {})
    if set(resources.values()) != EXPECTED_RESOURCES:
        raise ValueError("The internal package resource map does not match the allowlist")
    if resources.get("resources/finn-engine") != "finn-engine":
        raise ValueError("The engine must be bundled under the fixed finn-engine name")
    if bundle.get("licenseFile") != "resources/LICENSE.txt":
        raise ValueError("The package must embed the staged project license")
    return {
        "product": base["productName"],
        "identifier": base["identifier"],
        "version": version,
        "format": "appimage-type-2",
        "architecture": "x86_64",
    }


def verify_staging(stage: Path) -> dict[str, dict[str, object]]:
    if not stage.is_dir() or stage.is_symlink():
        raise ValueError(f"Invalid staging directory: {stage}")
    entries = list(stage.iterdir())
    actual = {path.name for path in entries}
    if actual != EXPECTED_RESOURCES:
        raise ValueError(f"Staged resource set does not match the allowlist: {sorted(actual)}")
    if any(path.is_symlink() or not path.is_file() for path in entries):
        raise ValueError("Staged resources must be regular files without symbolic links")

    engine = stage / "finn-engine"
    require_executable(engine)
    engine_elf = require_x86_64_elf(engine)
    internal_notice = (stage / "INTERNAL-ONLY.txt").read_text(encoding="utf-8")
    if "unsigned internal test build" not in internal_notice.lower():
        raise ValueError("The staged package lacks the unsigned internal-build warning")
    license_text = (stage / "LICENSE.txt").read_text(encoding="utf-8")
    if license_text.strip() != (Path(__file__).resolve().parents[1] / "LICENSE").read_text(encoding="utf-8").strip():
        raise ValueError("The staged project license is not the project MIT license")
    notices = (stage / "THIRD-PARTY-NOTICES.txt").read_text(encoding="utf-8")
    if "x86_64-unknown-linux-gnu" not in notices:
        raise ValueError("Third-party notices do not identify the Linux x86-64 target")

    inventory = {
        path.name: {"bytes": path.stat().st_size, "sha256": sha256(path)}
        for path in sorted(entries)
    }
    inventory["finn-engine"]["elf"] = engine_elf
    inventory["finn-engine"]["identity_sections"] = elf_section_inventory(
        engine, ENGINE_IDENTITY_SECTIONS
    )
    return inventory


def find_appimage(bundle_dir: Path, version: str) -> Path:
    if not bundle_dir.is_dir():
        raise ValueError(f"AppImage bundle directory does not exist: {bundle_dir}")
    artifacts = [path for path in bundle_dir.glob("*.AppImage") if path.is_file()]
    if len(artifacts) != 1:
        raise ValueError(f"Expected exactly one AppImage, found {len(artifacts)}")
    artifact = artifacts[0]
    expected_name = f"Finn_{version}_amd64.AppImage"
    if artifact.name != expected_name:
        raise ValueError(
            f"Unexpected AppImage filename: {artifact.name!r}; expected {expected_name!r}"
        )
    require_executable(artifact)
    require_x86_64_elf(artifact)
    require_appimage_type_2(artifact)
    return artifact


def extract_appimage(appimage: Path, destination: Path) -> Path:
    if destination.exists():
        raise ValueError(f"Refusing to extract over an existing directory: {destination}")
    destination.mkdir(parents=True)
    subprocess.run(
        [str(appimage), "--appimage-extract"],
        cwd=destination,
        check=True,
        timeout=180,
        env=sanitized_environment(),
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        text=True,
    )
    root = destination / "squashfs-root"
    if not root.is_dir() or root.is_symlink():
        raise ValueError("AppImage extraction did not produce a regular squashfs-root directory")
    return root


def find_packaged_file(root: Path, name: str, expected_sha256: str) -> Path:
    candidates = [
        path
        for path in root.rglob(name)
        if path.is_file() and not path.is_symlink() and sha256(path) == expected_sha256
    ]
    if len(candidates) != 1:
        raise ValueError(
            f"Expected exactly one packaged {name} matching staging, found {len(candidates)}"
        )
    return candidates[0]


def find_unique_packaged_file(root: Path, name: str) -> Path:
    candidates = [
        path for path in root.rglob(name) if path.is_file() and not path.is_symlink()
    ]
    if len(candidates) != 1:
        raise ValueError(f"Expected exactly one packaged {name}, found {len(candidates)}")
    return candidates[0]


def verify_extracted_package(
    extracted_root: Path,
    staging_inventory: dict[str, dict[str, object]],
) -> tuple[dict[str, dict[str, object]], Path, Path]:
    symlinks = [path for path in extracted_root.rglob("*") if path.is_symlink()]
    canonical_root = extracted_root.resolve()
    unsafe_symlinks = []
    for path in symlinks:
        target = path.readlink()
        if target.is_absolute():
            unsafe_symlinks.append(path)
            continue
        destination = (path.parent / target).resolve(strict=False)
        if not destination.is_relative_to(canonical_root):
            unsafe_symlinks.append(path)
    if unsafe_symlinks:
        raise ValueError(f"AppImage contains unsafe symbolic links: {unsafe_symlinks}")
    forbidden = [
        path.relative_to(extracted_root).as_posix()
        for path in extracted_root.rglob("*")
        if path.is_file() and path.suffix.lower() in FORBIDDEN_SUFFIXES
    ]
    if forbidden:
        raise ValueError(f"AppImage contains source, debug, or link artifacts: {forbidden}")

    packaged: dict[str, dict[str, object]] = {}
    resolved: dict[str, Path] = {}
    for name in sorted(EXPECTED_RESOURCES - {"finn-engine"}):
        path = find_packaged_file(extracted_root, name, str(staging_inventory[name]["sha256"]))
        resolved[name] = path
        packaged[name] = {
            "path": path.relative_to(extracted_root).as_posix(),
            "bytes": path.stat().st_size,
            "sha256": sha256(path),
        }

    engine = find_unique_packaged_file(extracted_root, "finn-engine")
    require_executable(engine)
    engine_elf = require_x86_64_elf(engine)
    engine_sections = elf_section_inventory(engine, ENGINE_IDENTITY_SECTIONS)
    if engine_sections != staging_inventory["finn-engine"]["identity_sections"]:
        raise ValueError("Packaged finn-engine executable code does not match staging")
    engine_sha256 = sha256(engine)
    staging_engine_sha256 = str(staging_inventory["finn-engine"]["sha256"])
    resolved["finn-engine"] = engine
    packaged["finn-engine"] = {
        "path": engine.relative_to(extracted_root).as_posix(),
        "bytes": engine.stat().st_size,
        "sha256": engine_sha256,
        "staging_sha256": staging_engine_sha256,
        "packaging_transform": (
            "none" if engine_sha256 == staging_engine_sha256 else "elf-metadata-only"
        ),
        "elf": engine_elf,
        "identity_sections": engine_sections,
    }
    desktop = extracted_root / "usr/bin/Finn"
    require_executable(desktop)
    desktop_elf = require_x86_64_elf(desktop)
    packaged["Finn"] = {
        "path": desktop.relative_to(extracted_root).as_posix(),
        "bytes": desktop.stat().st_size,
        "sha256": sha256(desktop),
        "elf": desktop_elf,
    }
    return packaged, desktop, engine


def assert_no_build_paths(files: list[Path]) -> None:
    candidates = {
        str(ROOT),
        os.environ.get("GITHUB_WORKSPACE", ""),
        os.environ.get("RUNNER_TEMP", ""),
    }
    markers = {
        marker.encode()
        for candidate in candidates
        if candidate
        for marker in {candidate, candidate.replace("\\", "/")}
    }
    for path in files:
        content = path.read_bytes()
        if any(marker in content for marker in markers):
            raise ValueError(f"Packaged file contains a build-machine path: {path}")


def verify_engine_runtime(engine: Path) -> str:
    check = subprocess.run(
        [str(engine), "--check"],
        check=True,
        capture_output=True,
        text=True,
        timeout=30,
        env=sanitized_environment(),
    )
    output = check.stdout + check.stderr
    if "OPENROUTER_API_KEY: missing" not in output:
        raise ValueError("The packaged engine failed its credential-free self-check")
    subprocess.run(
        [sys.executable, str(ROOT / "scripts/check-desktop-protocol.py"), str(engine)],
        check=True,
        timeout=90,
        env=sanitized_environment(),
    )
    return output.strip()


def write_delivery(
    output_dir: Path,
    appimage: Path,
    metadata: dict[str, str],
    staging_inventory: dict[str, dict[str, object]],
    packaged_inventory: dict[str, dict[str, object]],
    engine_check: str,
) -> dict[str, object]:
    if os.path.lexists(output_dir):
        if output_dir.is_symlink() or not output_dir.is_dir():
            raise ValueError(f"Artifact output path is not a regular directory: {output_dir}")
        if any(output_dir.iterdir()):
            raise ValueError(f"Artifact output directory is not empty: {output_dir}")
    output_dir.mkdir(parents=True, exist_ok=True)
    artifact_name = f"Finn-{metadata['version']}-linux-x86_64-unsigned-internal.AppImage"
    artifact = output_dir / artifact_name
    shutil.copy2(appimage, artifact)
    artifact.chmod(artifact.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    digest = sha256(artifact)
    report: dict[str, object] = {
        "distribution": "unsigned-internal-only",
        "source_revision": os.environ.get("GITHUB_SHA", "not-recorded-local-build"),
        "metadata": metadata,
        "appimage": {
            "filename": artifact.name,
            "bytes": artifact.stat().st_size,
            "sha256": digest,
            "signature": "not-verified-internal-build",
        },
        "staging_files": staging_inventory,
        "packaged_files": packaged_inventory,
        "checks": {
            "appimage_type_2": True,
            "appimage_extracted_without_fuse": True,
            "non_executable_resource_hashes_match_staging": True,
            "engine_code_sections_match_staging": True,
            "x86_64_elfs": True,
            "engine_self_check": True,
            "desktop_protocol": True,
            "build_paths_absent": True,
        },
        "engine_check": engine_check,
        "limits": (
            "Internal hosted-runner package check only; no signature, public release, "
            "clean-distribution GUI launch, Secret Service, Wayland/X11 matrix, upgrade, "
            "rollback, or physical-machine validation."
        ),
    }
    (output_dir / "package-verification.json").write_text(
        json.dumps(report, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
    )
    (output_dir / "SHA256SUMS.txt").write_text(
        f"{digest}  {artifact.name}\n",
        encoding="utf-8",
    )
    (output_dir / "PACKAGED-SHA256SUMS.txt").write_text(
        "".join(
            f"{details['sha256']}  {details['path']}\n"
            for _, details in sorted(packaged_inventory.items())
        ),
        encoding="utf-8",
    )
    return report


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--stage", type=Path, required=True)
    parser.add_argument("--bundle-dir", type=Path, required=True)
    parser.add_argument("--output-dir", type=Path, required=True)
    args = parser.parse_args()
    if not sys.platform.startswith("linux"):
        raise RuntimeError("Linux package verification must run on Linux")

    metadata = verify_configuration()
    stage = args.stage.resolve()
    staging_inventory = verify_staging(stage)
    appimage = find_appimage(args.bundle_dir.resolve(), metadata["version"])
    with tempfile.TemporaryDirectory(prefix="finn-appimage-") as temporary:
        extracted = extract_appimage(appimage, Path(temporary) / "extract")
        packaged_inventory, desktop, engine = verify_extracted_package(
            extracted, staging_inventory
        )
        files_to_scan = [appimage, desktop, engine]
        files_to_scan.extend(
            extracted / str(details["path"])
            for details in packaged_inventory.values()
        )
        assert_no_build_paths(files_to_scan)
        engine_check = verify_engine_runtime(engine)

    report = write_delivery(
        args.output_dir.resolve(),
        appimage,
        metadata,
        staging_inventory,
        packaged_inventory,
        engine_check,
    )
    print(json.dumps(report, indent=2, sort_keys=True))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"Linux package verification failed: {error}", file=sys.stderr)
        raise SystemExit(1) from error
