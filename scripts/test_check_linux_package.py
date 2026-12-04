import importlib.util
import json
from pathlib import Path
import stat
import struct
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("check-linux-package.py")
SPEC = importlib.util.spec_from_file_location("check_linux_package", SCRIPT)
assert SPEC and SPEC.loader
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)


def synthetic_elf(*, machine: int = 62, appimage: bool = False) -> bytes:
    data = bytearray(64)
    data[:4] = b"\x7fELF"
    data[4] = 2
    data[5] = 1
    if appimage:
        data[8:11] = b"AI\x02"
    struct.pack_into("<HH", data, 16, 3, machine)
    text = b"synthetic executable code"
    rodata = b"synthetic read-only data"
    names = b"\0.text\0.rodata\0.shstrtab\0"
    text_offset = len(data)
    data.extend(text)
    rodata_offset = len(data)
    data.extend(rodata)
    names_offset = len(data)
    data.extend(names)
    while len(data) % 8:
        data.append(0)
    section_offset = len(data)
    section = struct.Struct("<IIQQQQIIQQ")
    data.extend(section.pack(0, 0, 0, 0, 0, 0, 0, 0, 0, 0))
    data.extend(section.pack(1, 1, 0x6, 0, text_offset, len(text), 0, 0, 16, 0))
    data.extend(section.pack(7, 1, 0x2, 0, rodata_offset, len(rodata), 0, 0, 8, 0))
    data.extend(section.pack(15, 3, 0, 0, names_offset, len(names), 0, 0, 1, 0))
    struct.pack_into("<Q", data, 40, section_offset)
    struct.pack_into("<HHH", data, 58, section.size, 4, 3)
    return bytes(data)


class LinuxPackageVerifierTests(unittest.TestCase):
    def directory(self) -> Path:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        return Path(temporary.name)

    def executable(self, path: Path, content: bytes) -> Path:
        path.write_bytes(content)
        path.chmod(path.stat().st_mode | stat.S_IXUSR)
        return path

    def stage(self, root: Path) -> Path:
        stage = root / "stage"
        stage.mkdir()
        self.executable(stage / "finn-engine", synthetic_elf())
        (stage / "Help.html").write_text("help", encoding="utf-8")
        (stage / "LICENSE.txt").write_text(
            (Path(__file__).resolve().parents[1] / "LICENSE").read_text(encoding="utf-8"), encoding="utf-8"
        )
        (stage / "THIRD-PARTY-NOTICES.txt").write_text(
            "Dependencies for x86_64-unknown-linux-gnu\n", encoding="utf-8"
        )
        (stage / "INTERNAL-ONLY.txt").write_text(
            "Finn Linux beta is an unsigned internal test build.\n", encoding="utf-8"
        )
        return stage

    def test_x86_64_appimage_type_2_is_accepted(self) -> None:
        path = self.executable(self.directory() / "Finn.AppImage", synthetic_elf(appimage=True))
        self.assertEqual(MODULE.require_x86_64_elf(path)["machine"], 62)
        MODULE.require_appimage_type_2(path)

    def test_wrong_architecture_and_appimage_magic_fail_closed(self) -> None:
        root = self.directory()
        wrong_arch = self.executable(root / "arm.AppImage", synthetic_elf(machine=183, appimage=True))
        with self.assertRaisesRegex(ValueError, "not an x86-64"):
            MODULE.require_x86_64_elf(wrong_arch)
        wrong_magic = self.executable(root / "elf", synthetic_elf())
        with self.assertRaisesRegex(ValueError, "not an AppImage type 2"):
            MODULE.require_appimage_type_2(wrong_magic)

    def test_appimage_discovery_requires_one_exact_executable_name(self) -> None:
        root = self.directory()
        bundle = root / "bundle"
        bundle.mkdir()
        expected = self.executable(
            bundle / "Finn_1.0.0_amd64.AppImage", synthetic_elf(appimage=True)
        )
        self.assertEqual(MODULE.find_appimage(bundle, "1.0.0"), expected)

        expected.rename(bundle / "Finn_1.0.0_x86_64.AppImage")
        with self.assertRaisesRegex(ValueError, "Unexpected AppImage filename"):
            MODULE.find_appimage(bundle, "1.0.0")

    def test_staging_inventory_is_strict_and_hashed(self) -> None:
        root = self.directory()
        stage = self.stage(root)
        inventory = MODULE.verify_staging(stage)
        self.assertEqual(set(inventory), MODULE.EXPECTED_RESOURCES)
        self.assertEqual(inventory["finn-engine"]["elf"]["machine"], 62)
        (stage / "unexpected.txt").write_text("unexpected", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "does not match the allowlist"):
            MODULE.verify_staging(stage)

    def test_extracted_resources_must_match_staging_hashes(self) -> None:
        root = self.directory()
        stage = self.stage(root)
        inventory = MODULE.verify_staging(stage)
        extracted = root / "squashfs-root"
        resources = extracted / "usr/lib/Finn"
        resources.mkdir(parents=True)
        for name in MODULE.EXPECTED_RESOURCES:
            target = resources / name
            target.write_bytes((stage / name).read_bytes())
            target.chmod((stage / name).stat().st_mode)
        desktop = extracted / "usr/bin/Finn"
        desktop.parent.mkdir(parents=True)
        self.executable(desktop, synthetic_elf())

        packaged, resolved_desktop, resolved_engine = MODULE.verify_extracted_package(
            extracted, inventory
        )
        self.assertEqual(resolved_desktop, desktop)
        self.assertEqual(resolved_engine, resources / "finn-engine")
        self.assertEqual(packaged["Finn"]["elf"]["machine"], 62)

        (resources / "Help.html").write_text("changed", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "matching staging, found 0"):
            MODULE.verify_extracted_package(extracted, inventory)

    def test_packaging_may_change_engine_metadata_but_not_code_sections(self) -> None:
        root = self.directory()
        stage = self.stage(root)
        inventory = MODULE.verify_staging(stage)
        extracted = root / "squashfs-root"
        resources = extracted / "usr/lib/Finn"
        resources.mkdir(parents=True)
        for name in MODULE.EXPECTED_RESOURCES:
            target = resources / name
            target.write_bytes((stage / name).read_bytes())
            target.chmod((stage / name).stat().st_mode)
        desktop = extracted / "usr/bin/Finn"
        desktop.parent.mkdir(parents=True)
        self.executable(desktop, synthetic_elf())

        engine = resources / "finn-engine"
        engine.write_bytes(engine.read_bytes() + b"packaging metadata")
        packaged, _, _ = MODULE.verify_extracted_package(extracted, inventory)
        self.assertEqual(packaged["finn-engine"]["packaging_transform"], "elf-metadata-only")

        changed = bytearray(engine.read_bytes())
        changed[64] ^= 1
        engine.write_bytes(changed)
        with self.assertRaisesRegex(ValueError, "executable code does not match"):
            MODULE.verify_extracted_package(extracted, inventory)

    def test_extracted_package_rejects_symlink_escape(self) -> None:
        root = self.directory()
        stage = self.stage(root)
        inventory = MODULE.verify_staging(stage)
        extracted = root / "squashfs-root"
        resources = extracted / "usr/lib/Finn"
        resources.mkdir(parents=True)
        for name in MODULE.EXPECTED_RESOURCES:
            target = resources / name
            target.write_bytes((stage / name).read_bytes())
            target.chmod((stage / name).stat().st_mode)
        desktop = extracted / "usr/bin/Finn"
        desktop.parent.mkdir(parents=True)
        self.executable(desktop, synthetic_elf())
        (extracted / "escape").symlink_to("../../outside")

        with self.assertRaisesRegex(ValueError, "unsafe symbolic links"):
            MODULE.verify_extracted_package(extracted, inventory)

    def test_output_is_refused_when_nonempty_and_contains_hash_evidence(self) -> None:
        root = self.directory()
        appimage = self.executable(root / "input.AppImage", synthetic_elf(appimage=True))
        metadata = {
            "product": "Finn",
            "identifier": "org.finnagent.desktop",
            "version": "1.0.0",
            "format": "appimage-type-2",
            "architecture": "x86_64",
        }
        packaged = {
            "Finn": {
                "path": "usr/bin/Finn",
                "bytes": 64,
                "sha256": "a" * 64,
                "elf": {"class": 64, "machine": 62, "type": 3},
            }
        }
        output = root / "delivery"
        report = MODULE.write_delivery(output, appimage, metadata, {}, packaged, "check ok")
        artifact = output / "Finn-1.0.0-linux-x86_64-unsigned-internal.AppImage"
        self.assertEqual(report["appimage"]["sha256"], MODULE.sha256(artifact))
        self.assertIn(artifact.name, (output / "SHA256SUMS.txt").read_text(encoding="utf-8"))
        saved = json.loads((output / "package-verification.json").read_text(encoding="utf-8"))
        self.assertEqual(saved["distribution"], "unsigned-internal-only")
        with self.assertRaisesRegex(ValueError, "not empty"):
            MODULE.write_delivery(output, appimage, metadata, {}, packaged, "check ok")

        linked_output = root / "linked-delivery"
        linked_output.symlink_to(root / "elsewhere", target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "not a regular directory"):
            MODULE.write_delivery(linked_output, appimage, metadata, {}, packaged, "check ok")


if __name__ == "__main__":
    unittest.main()
