import importlib.util
from pathlib import Path
import struct
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("check-windows-package.py")
SPEC = importlib.util.spec_from_file_location("check_windows_package", SCRIPT)
assert SPEC and SPEC.loader
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)


def synthetic_pe(
    *,
    certificate: bool,
    malformed: bool = False,
    imports: tuple[str, ...] = (),
    delay_imports: tuple[str, ...] = (),
) -> bytes:
    pe_offset = 0x80
    optional_size = 0xF0
    section_offset = pe_offset + 24 + optional_size
    raw_offset = 0x200
    raw_size = 0x400
    data = bytearray(raw_offset + raw_size)
    data[:2] = b"MZ"
    struct.pack_into("<I", data, 0x3C, pe_offset)
    data[pe_offset:pe_offset + 4] = b"PE\0\0"
    struct.pack_into("<H", data, pe_offset + 4, 0x8664)
    struct.pack_into("<H", data, pe_offset + 6, 1)
    struct.pack_into("<H", data, pe_offset + 20, optional_size)
    optional_offset = pe_offset + 24
    struct.pack_into("<H", data, optional_offset, 0x20B)
    struct.pack_into("<Q", data, optional_offset + 24, 0x140000000)
    struct.pack_into("<I", data, optional_offset + 60, raw_offset)
    struct.pack_into("<I", data, optional_offset + 108, 16)
    data[section_offset:section_offset + 8] = b".rdata\0\0"
    struct.pack_into("<IIII", data, section_offset + 8, raw_size, 0x1000, raw_size, raw_offset)
    if imports:
        descriptor_size = (len(imports) + 1) * 20
        struct.pack_into("<II", data, optional_offset + 112 + 8, 0x1000, descriptor_size)
        name_offset = raw_offset + descriptor_size
        for index, name in enumerate(imports):
            name_rva = 0x1000 + name_offset - raw_offset
            struct.pack_into("<IIIII", data, raw_offset + index * 20, 0, 0, 0, name_rva, 0)
            encoded = name.encode("ascii") + b"\0"
            data[name_offset:name_offset + len(encoded)] = encoded
            name_offset += len(encoded)
    if delay_imports:
        descriptor_size = (len(delay_imports) + 1) * 32
        descriptor_offset = raw_offset + 0x200
        descriptor_rva = 0x1000 + descriptor_offset - raw_offset
        struct.pack_into(
            "<II", data, optional_offset + 112 + 13 * 8, descriptor_rva, descriptor_size
        )
        name_offset = descriptor_offset + descriptor_size
        for index, name in enumerate(delay_imports):
            name_rva = 0x1000 + name_offset - raw_offset
            struct.pack_into(
                "<IIIIIIII", data, descriptor_offset + index * 32,
                1, name_rva, 0, 0, 0, 0, 0, 0,
            )
            encoded = name.encode("ascii") + b"\0"
            data[name_offset:name_offset + len(encoded)] = encoded
            name_offset += len(encoded)
    if certificate:
        certificate_offset = len(data)
        certificate_size = 16
        struct.pack_into(
            "<II", data, optional_offset + 112 + 4 * 8,
            certificate_offset,
            certificate_size,
        )
        certificate_length = 32 if malformed else certificate_size
        data.extend(struct.pack("<IHH8x", certificate_length, 0x0200, 0x0002))
    return bytes(data)


class PeSignatureTests(unittest.TestCase):
    def write_pe(self, content: bytes) -> Path:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        path = Path(directory.name) / "sample.exe"
        path.write_bytes(content)
        return path

    def test_unsigned_x64_pe_is_not_signed(self) -> None:
        path = self.write_pe(synthetic_pe(certificate=False))
        self.assertEqual(MODULE.pe_machine(path), 0x8664)
        self.assertEqual(MODULE.signature_status(path), "NotSigned")

    def test_certificate_table_is_detected(self) -> None:
        path = self.write_pe(synthetic_pe(certificate=True))
        self.assertEqual(MODULE.signature_status(path), "CertificateTablePresent")

    def test_malformed_certificate_record_fails_closed(self) -> None:
        path = self.write_pe(synthetic_pe(certificate=True, malformed=True))
        with self.assertRaisesRegex(ValueError, "invalid PE certificate record"):
            MODULE.signature_status(path)

    def test_imports_are_read_and_static_crt_policy_accepts_system_dlls(self) -> None:
        path = self.write_pe(synthetic_pe(
            certificate=False,
            imports=("KERNEL32.dll", "ole32.dll"),
        ))
        imports = MODULE.pe_imports(path)
        self.assertEqual(imports, ["kernel32.dll", "ole32.dll"])
        MODULE.assert_static_msvc_crt(path, imports)

    def test_static_crt_policy_accepts_windows_ucrt_contracts(self) -> None:
        path = self.write_pe(synthetic_pe(
            certificate=False,
            imports=("ucrtbase.dll", "api-ms-win-crt-runtime-l1-1-0.dll"),
        ))
        imports = MODULE.pe_imports(path)
        self.assertEqual(MODULE.assert_static_msvc_crt(path, imports), imports)

    def test_static_crt_policy_rejects_vc_redistributable_imports(self) -> None:
        for runtime in (
            "VCRUNTIME140.dll",
            "MSVCP140.dll",
            "MSVCR120.dll",
            "CONCRT140.dll",
            "VCOMP140.dll",
        ):
            with self.subTest(runtime=runtime):
                path = self.write_pe(synthetic_pe(certificate=False, imports=(runtime,)))
                with self.assertRaisesRegex(ValueError, "Visual C\\+\\+ Redistributable"):
                    MODULE.assert_static_msvc_crt(path, MODULE.pe_imports(path))

    def test_static_crt_policy_checks_delay_loaded_imports(self) -> None:
        path = self.write_pe(synthetic_pe(
            certificate=False,
            delay_imports=("VCRUNTIME140_1.dll",),
        ))
        self.assertEqual(MODULE.pe_imports(path), ["vcruntime140_1.dll"])
        with self.assertRaisesRegex(ValueError, "Visual C\\+\\+ Redistributable"):
            MODULE.assert_static_msvc_crt(path, MODULE.pe_imports(path))


if __name__ == "__main__":
    unittest.main()
