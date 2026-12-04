"""Install and verify Finn's unsigned internal Windows x64 NSIS package."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import time
import tomllib

ROOT = Path(__file__).resolve().parents[1]
EXPECTED_RESOURCES = {
    "finn-engine.exe",
    "Help.html",
    "LICENSE.txt",
    "THIRD-PARTY-NOTICES.txt",
    "INTERNAL-ONLY.txt",
}
EXPECTED_EXECUTABLES = {"Finn.exe", "finn-engine.exe", "uninstall.exe"}
FORBIDDEN_SUFFIXES = {".pdb", ".rs", ".map", ".ilk", ".exp", ".lib"}
FORBIDDEN_VC_REDISTRIBUTABLE_PREFIXES = (
    "concrt",
    "msvcp",
    "msvcr",
    "vcomp",
    "vcruntime",
)
WINDOWS_UCRT_IMPORTS = {"ucrtbase.dll"}
WINDOWS_UCRT_PREFIXES = ("api-ms-win-crt-",)
WINDOWS_ENV_ALLOWLIST = {
    "APPDATA",
    "COMSPEC",
    "HOMEDRIVE",
    "HOMEPATH",
    "LOCALAPPDATA",
    "OS",
    "PATH",
    "PATHEXT",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMDATA",
    "PROGRAMW6432",
    "PSMODULEPATH",
    "SYSTEMDRIVE",
    "SYSTEMROOT",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "WINDIR",
}


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def pe_metadata(path: Path) -> tuple[int, int, int]:
    with path.open("rb") as binary:
        file_size = path.stat().st_size
        header = binary.read(64)
        if len(header) != 64 or header[:2] != b"MZ":
            raise ValueError(f"{path} is not a Windows PE executable")
        pe_offset = struct.unpack_from("<I", header, 0x3C)[0]
        if pe_offset < 64 or pe_offset > file_size - 24:
            raise ValueError(f"{path} has an invalid PE header offset")
        binary.seek(pe_offset)
        pe_header = binary.read(24)
        if len(pe_header) != 24 or pe_header[:4] != b"PE\0\0":
            raise ValueError(f"{path} has no valid PE header")
        machine = struct.unpack_from("<H", pe_header, 4)[0]
        optional_size = struct.unpack_from("<H", pe_header, 20)[0]
        optional_header = binary.read(optional_size)
        if len(optional_header) != optional_size or optional_size < 2:
            raise ValueError(f"{path} has a truncated PE optional header")
        magic = struct.unpack_from("<H", optional_header, 0)[0]
        if magic == 0x10B:
            directory_count_offset = 92
            directories_offset = 96
        elif magic == 0x20B:
            directory_count_offset = 108
            directories_offset = 112
        else:
            raise ValueError(f"{path} has an unsupported PE optional-header format")
        certificate_entry_offset = directories_offset + 4 * 8
        if optional_size < certificate_entry_offset + 8:
            raise ValueError(f"{path} has no complete PE certificate-table entry")
        directory_count = struct.unpack_from("<I", optional_header, directory_count_offset)[0]
        if directory_count <= 4:
            raise ValueError(f"{path} omits the PE certificate-table directory")
        certificate_offset, certificate_size = struct.unpack_from(
            "<II", optional_header, certificate_entry_offset
        )
        if bool(certificate_offset) != bool(certificate_size):
            raise ValueError(f"{path} has a malformed PE certificate-table entry")
        if certificate_size:
            if certificate_size < 8 or certificate_offset > file_size - certificate_size:
                raise ValueError(f"{path} has an out-of-bounds PE certificate table")
            binary.seek(certificate_offset)
            certificate_header = binary.read(8)
            if len(certificate_header) != 8:
                raise ValueError(f"{path} has a truncated PE certificate table")
            certificate_length = struct.unpack_from("<I", certificate_header, 0)[0]
            if certificate_length < 8 or certificate_length > certificate_size:
                raise ValueError(f"{path} has an invalid PE certificate record")
        return machine, certificate_offset, certificate_size


def pe_machine(path: Path) -> int:
    return pe_metadata(path)[0]


def pe_imports(path: Path) -> list[str]:
    """Return direct and delay-loaded DLL imports from a bounded PE image."""
    data = path.read_bytes()
    if len(data) < 64 or data[:2] != b"MZ":
        raise ValueError(f"{path} is not a Windows PE executable")
    pe_offset = struct.unpack_from("<I", data, 0x3C)[0]
    if pe_offset < 64 or pe_offset > len(data) - 24 or data[pe_offset:pe_offset + 4] != b"PE\0\0":
        raise ValueError(f"{path} has no valid PE header")

    section_count = struct.unpack_from("<H", data, pe_offset + 6)[0]
    optional_size = struct.unpack_from("<H", data, pe_offset + 20)[0]
    optional_offset = pe_offset + 24
    optional_end = optional_offset + optional_size
    if optional_end > len(data) or optional_size < 2:
        raise ValueError(f"{path} has a truncated PE optional header")
    magic = struct.unpack_from("<H", data, optional_offset)[0]
    if magic == 0x10B:
        image_base = struct.unpack_from("<I", data, optional_offset + 28)[0]
        directory_count_offset = 92
        directories_offset = 96
    elif magic == 0x20B:
        image_base = struct.unpack_from("<Q", data, optional_offset + 24)[0]
        directory_count_offset = 108
        directories_offset = 112
    else:
        raise ValueError(f"{path} has an unsupported PE optional-header format")

    if optional_size < directory_count_offset + 4:
        raise ValueError(f"{path} has no complete PE directory count")
    directory_count = struct.unpack_from("<I", data, optional_offset + directory_count_offset)[0]
    size_of_headers = struct.unpack_from("<I", data, optional_offset + 60)[0]
    section_offset = optional_end
    if section_count > 96 or section_offset + section_count * 40 > len(data):
        raise ValueError(f"{path} has an invalid PE section table")

    sections = []
    for index in range(section_count):
        offset = section_offset + index * 40
        virtual_size, virtual_address, raw_size, raw_offset = struct.unpack_from(
            "<IIII", data, offset + 8
        )
        if raw_offset > len(data) or raw_size > len(data) - raw_offset:
            raise ValueError(f"{path} has an out-of-bounds PE section")
        sections.append((virtual_address, max(virtual_size, raw_size), raw_offset, raw_size))

    def rva_offset(rva: int, length: int = 1) -> int:
        if length < 0:
            raise ValueError(f"{path} requested an invalid PE range")
        if rva < size_of_headers and rva <= len(data) - length:
            return rva
        for virtual_address, virtual_span, raw_offset, raw_size in sections:
            if virtual_address <= rva < virtual_address + virtual_span:
                delta = rva - virtual_address
                if delta > raw_size or length > raw_size - delta:
                    break
                return raw_offset + delta
        raise ValueError(f"{path} contains an unmapped PE relative address")

    def directory(index: int) -> tuple[int, int]:
        if directory_count <= index:
            return (0, 0)
        entry = optional_offset + directories_offset + index * 8
        if entry + 8 > optional_end:
            raise ValueError(f"{path} has a truncated PE data directory")
        return struct.unpack_from("<II", data, entry)

    def read_name(rva: int) -> str:
        offset = rva_offset(rva)
        end = data.find(b"\0", offset, min(len(data), offset + 1024))
        if end < 0:
            raise ValueError(f"{path} contains an unterminated PE import name")
        try:
            return data[offset:end].decode("ascii").lower()
        except UnicodeDecodeError as error:
            raise ValueError(f"{path} contains a non-ASCII PE import name") from error

    imports = set()
    import_rva, import_size = directory(1)
    if bool(import_rva) != bool(import_size):
        raise ValueError(f"{path} has a malformed PE import directory")
    if import_rva:
        offset = rva_offset(import_rva, 20)
        limit = min(4096, import_size // 20 + 1)
        for _ in range(limit):
            if offset + 20 > len(data):
                raise ValueError(f"{path} has a truncated PE import descriptor")
            descriptor = struct.unpack_from("<IIIII", data, offset)
            if descriptor == (0, 0, 0, 0, 0):
                break
            if descriptor[3] == 0:
                raise ValueError(f"{path} has a PE import descriptor without a name")
            imports.add(read_name(descriptor[3]))
            offset += 20
        else:
            raise ValueError(f"{path} has an unterminated PE import directory")

    delay_rva, delay_size = directory(13)
    if bool(delay_rva) != bool(delay_size):
        raise ValueError(f"{path} has a malformed PE delay-import directory")
    if delay_rva:
        offset = rva_offset(delay_rva, 32)
        limit = min(4096, delay_size // 32 + 1)
        for _ in range(limit):
            if offset + 32 > len(data):
                raise ValueError(f"{path} has a truncated PE delay-import descriptor")
            descriptor = struct.unpack_from("<IIIIIIII", data, offset)
            if descriptor == (0, 0, 0, 0, 0, 0, 0, 0):
                break
            attributes, name = descriptor[:2]
            if name == 0:
                raise ValueError(f"{path} has a PE delay-import descriptor without a name")
            name_rva = name if attributes & 1 else name - image_base
            if name_rva <= 0:
                raise ValueError(f"{path} has an invalid PE delay-import name")
            imports.add(read_name(name_rva))
            offset += 32
        else:
            raise ValueError(f"{path} has an unterminated PE delay-import directory")
    return sorted(imports)


def assert_static_msvc_crt(path: Path, imports: list[str]) -> list[str]:
    dynamic = [
        name for name in imports
        if name.startswith(FORBIDDEN_VC_REDISTRIBUTABLE_PREFIXES)
    ]
    if dynamic:
        raise ValueError(
            f"{path} depends on a Visual C++ Redistributable runtime: {', '.join(dynamic)}"
        )
    return sorted(
        name
        for name in imports
        if name in WINDOWS_UCRT_IMPORTS or name.startswith(WINDOWS_UCRT_PREFIXES)
    )


def sanitized_environment(extra: dict[str, str] | None = None) -> dict[str, str]:
    environment = {
        name: value
        for name, value in os.environ.items()
        if name.upper() in WINDOWS_ENV_ALLOWLIST
    }
    if extra:
        environment.update(extra)
    return environment


def powershell_json(script: str, path: Path) -> dict[str, str]:
    environment = sanitized_environment({"FINN_VERIFY_PATH": str(path)})
    output = subprocess.check_output(
        ["powershell", "-NoProfile", "-NonInteractive", "-Command", script],
        text=True,
        env=environment,
        timeout=30,
    )
    return json.loads(output)


def signature_status(path: Path) -> str:
    _, certificate_offset, certificate_size = pe_metadata(path)
    if certificate_offset == 0 and certificate_size == 0:
        return "NotSigned"
    return "CertificateTablePresent"


def version_info(path: Path) -> dict[str, str]:
    return powershell_json(
        "$v = (Get-Item -LiteralPath $env:FINN_VERIFY_PATH).VersionInfo; "
        "@{ productName = $v.ProductName; productVersion = $v.ProductVersion; "
        "fileDescription = $v.FileDescription } | ConvertTo-Json -Compress",
        path,
    )


def verify_configuration() -> dict[str, str]:
    base = json.loads((ROOT / "desktop/src-tauri/tauri.conf.json").read_text(encoding="utf-8"))
    overlay = json.loads(
        (ROOT / "desktop/src-tauri/tauri.windows-internal.conf.json").read_text(encoding="utf-8")
    )
    package = json.loads((ROOT / "desktop/package.json").read_text(encoding="utf-8"))
    with (ROOT / "desktop/src-tauri/Cargo.toml").open("rb") as source:
        native = tomllib.load(source)["package"]
    with (ROOT / ".cargo/config.toml").open("rb") as source:
        cargo_config = tomllib.load(source)

    version = base["version"]
    if base["productName"] != "Finn" or base["identifier"] != "org.finnagent.desktop":
        raise ValueError("Unexpected Tauri product identity")
    if package["version"] != version or native["version"] != version:
        raise ValueError("Desktop package versions do not match Tauri metadata")
    bundle = overlay.get("bundle", {})
    nsis = bundle.get("windows", {}).get("nsis", {})
    if bundle.get("active") is not True or bundle.get("targets") != ["nsis"]:
        raise ValueError("The internal Windows overlay must enable only NSIS")
    if nsis.get("installMode") != "currentUser":
        raise ValueError("The internal NSIS package must install per user")
    if bundle.get("createUpdaterArtifacts") is not False:
        raise ValueError("Internal packages must not create updater artifacts")
    resources = bundle.get("resources", {})
    if set(resources.values()) != EXPECTED_RESOURCES:
        raise ValueError("The internal package resource map does not match the allowlist")
    if resources.get("resources/finn-engine.exe") != "finn-engine.exe":
        raise ValueError("The engine must be bundled under the fixed finn-engine.exe name")
    rustflags = cargo_config.get("target", {}).get("x86_64-pc-windows-msvc", {}).get("rustflags")
    if rustflags != ["-C", "target-feature=+crt-static"]:
        raise ValueError("Windows x64 builds must use Finn's static MSVC CRT policy")
    return {
        "product": base["productName"],
        "identifier": base["identifier"],
        "version": version,
        "format": "nsis",
        "install_mode": "currentUser",
        "architecture": "x86_64",
        "msvc_crt": "static",
        "windows_ucrt": "operating-system",
    }


def verify_staging(stage: Path) -> dict[str, object]:
    inventory_path = stage / "staging-inventory.json"
    if not inventory_path.is_file() or inventory_path.is_symlink():
        raise ValueError("The staging inventory is missing")
    inventory = json.loads(inventory_path.read_text(encoding="utf-8"))
    actual = {path.name for path in stage.iterdir()}
    if actual != EXPECTED_RESOURCES | {"staging-inventory.json"}:
        raise ValueError(f"Unexpected staged resources: {sorted(actual)}")
    if inventory.get("distribution") != "unsigned-internal-only":
        raise ValueError("The stage is not marked unsigned/internal-only")
    for name in EXPECTED_RESOURCES:
        path = stage / name
        expected = inventory.get("files", {}).get(name, {})
        if not path.is_file() or path.is_symlink():
            raise ValueError(f"Invalid staged resource: {name}")
        if expected.get("bytes") != path.stat().st_size or expected.get("sha256") != sha256(path):
            raise ValueError(f"Staging inventory mismatch: {name}")
    if pe_machine(stage / "finn-engine.exe") != 0x8664:
        raise ValueError("The staged engine is not x86-64")
    return inventory


def find_installer(bundle_dir: Path, version: str) -> Path:
    installers = [path for path in bundle_dir.glob("*.exe") if path.is_file()]
    if len(installers) != 1:
        raise ValueError(f"Expected exactly one NSIS installer, found {len(installers)}")
    installer = installers[0]
    expected_name = f"Finn_{version}_x64-setup.exe"
    if installer.name != expected_name:
        raise ValueError(
            f"Unexpected NSIS installer filename: {installer.name!r}; expected {expected_name!r}"
        )
    return installer


def assert_no_build_paths(files: list[Path]) -> None:
    candidates = {
        str(ROOT),
        os.environ.get("GITHUB_WORKSPACE", ""),
        os.environ.get("RUNNER_TEMP", ""),
    }
    markers = []
    for candidate in candidates:
        if not candidate:
            continue
        for slash in {candidate, candidate.replace("\\", "/")}:
            markers.extend([slash.encode(), slash.encode("utf-16-le")])
    for path in files:
        content = path.read_bytes()
        if any(marker and marker in content for marker in markers):
            raise ValueError(f"Packaged file contains a build-machine path: {path}")


def wait_until_removed(paths: list[Path], timeout: float = 30.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if all(not path.exists() for path in paths):
            return
        time.sleep(0.25)
    remaining = [str(path) for path in paths if path.exists()]
    raise ValueError(f"Silent uninstall left package files behind: {remaining}")


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--stage", type=Path, required=True)
    parser.add_argument("--bundle-dir", type=Path, required=True)
    parser.add_argument("--install-dir", type=Path, required=True)
    parser.add_argument("--output-dir", type=Path, required=True)
    args = parser.parse_args()
    if os.name != "nt":
        raise RuntimeError("Windows package verification must run on Windows")

    metadata = verify_configuration()
    stage = args.stage.resolve()
    staging_inventory = verify_staging(stage)
    installer = find_installer(args.bundle_dir.resolve(), metadata["version"])
    if signature_status(installer) != "NotSigned":
        raise ValueError("The internal installer must be unsigned")

    install_dir = args.install_dir.resolve()
    if install_dir.exists():
        raise ValueError(f"Refusing to install over an existing directory: {install_dir}")
    installed = False
    files: list[Path] = []
    installed_inventory: dict[str, dict[str, object]] = {}
    executable_inventory: dict[str, dict[str, object]] = {}
    try:
        subprocess.run(
            [str(installer), "/S", f"/D={install_dir}"],
            check=True,
            timeout=180,
            env=sanitized_environment(),
        )
        installed = True
        expected = {install_dir / name for name in EXPECTED_RESOURCES}
        expected |= {install_dir / "Finn.exe", install_dir / "uninstall.exe"}
        missing = [str(path) for path in sorted(expected) if not path.is_file()]
        if missing:
            raise ValueError(f"Installed package is missing expected files: {missing}")

        installed_entries = sorted(install_dir.rglob("*"))
        if any(path.is_symlink() for path in installed_entries):
            raise ValueError("Installed package contains a symbolic link")
        files = sorted(path for path in install_dir.rglob("*") if path.is_file())
        relative_files = {path.relative_to(install_dir).as_posix() for path in files}
        expected_files = EXPECTED_RESOURCES | {"Finn.exe", "uninstall.exe"}
        if relative_files != expected_files:
            raise ValueError(
                "Installed file set does not match the allowlist: "
                f"{sorted(relative_files)}"
            )
        if any(path.suffix.lower() in FORBIDDEN_SUFFIXES for path in files):
            raise ValueError("Installed package contains source, debug, or link artifacts")
        portable_executables = [
            path for path in files if path.suffix.lower() in {".exe", ".dll"}
        ]
        if {path.relative_to(install_dir).as_posix() for path in portable_executables} \
                != EXPECTED_EXECUTABLES:
            raise ValueError(
                "Installed executable/DLL set does not match the allowlist: "
                f"{[path.name for path in portable_executables]}"
            )
        if pe_machine(install_dir / "Finn.exe") != 0x8664:
            raise ValueError("The installed Finn desktop executable is not x86-64")
        if pe_machine(install_dir / "finn-engine.exe") != 0x8664:
            raise ValueError("The installed Finn engine is not x86-64")

        for path in portable_executables:
            status = signature_status(path)
            if status != "NotSigned":
                raise ValueError(f"Internal package executable is not unsigned: {path} ({status})")
            imports = pe_imports(path)
            os_ucrt_imports = assert_static_msvc_crt(path, imports)
            executable_inventory[path.relative_to(install_dir).as_posix()] = {
                "bytes": path.stat().st_size,
                "sha256": sha256(path),
                "pe_machine": f"0x{pe_machine(path):04x}",
                "signature": status,
                "imports": imports,
                "os_ucrt_imports": os_ucrt_imports,
            }

        desktop_version = version_info(install_dir / "Finn.exe")
        numeric_version = metadata["version"].split("-", 1)[0]
        if desktop_version.get("productName") != "Finn":
            raise ValueError(f"Unexpected installed product name: {desktop_version}")
        if numeric_version not in (desktop_version.get("productVersion") or ""):
            raise ValueError(f"Unexpected installed product version: {desktop_version}")

        assert_no_build_paths(files + [installer])
        check = subprocess.run(
            [str(install_dir / "finn-engine.exe"), "--check"],
            check=True,
            capture_output=True,
            text=True,
            timeout=30,
            env=sanitized_environment(),
        )
        if "OPENROUTER_API_KEY: missing" not in check.stdout + check.stderr:
            raise ValueError("The packaged engine failed its credential-free self-check")
        subprocess.run(
            [sys.executable, str(ROOT / "scripts/check-desktop-protocol.py"),
             str(install_dir / "finn-engine.exe")],
            check=True,
            timeout=90,
            env=sanitized_environment(),
        )
        installed_inventory = {
            path.relative_to(install_dir).as_posix(): {
                "bytes": path.stat().st_size,
                "sha256": sha256(path),
            }
            for path in files
        }
    finally:
        uninstaller = install_dir / "uninstall.exe"
        if installed and uninstaller.is_file():
            subprocess.run(
                [str(uninstaller), "/S"],
                check=True,
                timeout=180,
                env=sanitized_environment(),
            )
            wait_until_removed([
                install_dir / name
                for name in EXPECTED_RESOURCES | {"Finn.exe", "uninstall.exe"}
            ])

    output_dir = args.output_dir.resolve()
    if output_dir.exists() and any(output_dir.iterdir()):
        raise ValueError(f"Artifact output directory is not empty: {output_dir}")
    output_dir.mkdir(parents=True, exist_ok=True)
    artifact_name = f"Finn-{metadata['version']}-windows-x64-unsigned-internal.exe"
    artifact = output_dir / artifact_name
    shutil.copyfile(installer, artifact)
    report = {
        "distribution": "unsigned-internal-only",
        "metadata": metadata,
        "installer": {
            "filename": artifact.name,
            "bytes": artifact.stat().st_size,
            "sha256": sha256(artifact),
            "signature": "NotSigned",
        },
        "staging_inventory": staging_inventory,
        "installed_files": installed_inventory,
        "installed_executables": executable_inventory,
        "checks": {
            "silent_install": True,
            "engine_self_check": True,
            "desktop_protocol": True,
            "silent_uninstall": True,
            "build_paths_absent": True,
            "static_compiler_crt": True,
            "windows_ucrt_from_os": True,
            "no_vc_redistributable_imports": True,
        },
        "limits": (
            "Internal hosted-runner package check only; no signing, public release, "
            "upgrade/repair, clean Windows 11 VM, SmartScreen, Defender, or physical-machine validation."
        ),
    }
    (output_dir / "package-verification.json").write_text(
        json.dumps(report, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
    )
    (output_dir / "SHA256SUMS.txt").write_text(
        f"{sha256(artifact)}  {artifact.name}\n",
        encoding="utf-8",
    )
    (output_dir / "INSTALLED-SHA256SUMS.txt").write_text(
        "".join(
            f"{details['sha256']}  {name}\n"
            for name, details in sorted(installed_inventory.items())
        ),
        encoding="utf-8",
    )
    print(json.dumps(report, indent=2, sort_keys=True))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"Windows package verification failed: {error}", file=sys.stderr)
        raise SystemExit(1) from error
