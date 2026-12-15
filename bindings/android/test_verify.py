import struct
import unittest

from verify import ABIS, check_elf


def elf(machine, kind=3):
    data = bytearray(128)
    struct.pack_into(
        "<16sHHIQQQIHHHHHH", data, 0,
        b"\x7fELF\x02\x01\x01", kind, machine, 1, 0, 64, 0, 0, 64, 56, 1, 0, 0, 0,
    )
    struct.pack_into("<II6Q", data, 64, 1, 5, 0, 0, 0, len(data), len(data), 16384)
    return data


class CheckElfTests(unittest.TestCase):
    def test_accepts_shared_objects_for_both_abis(self):
        for abi, (_, machine) in ABIS.items():
            with self.subTest(abi=abi):
                check_elf(elf(machine), machine)

    def test_rejects_executable_for_both_abis(self):
        for abi, (_, machine) in ABIS.items():
            with self.subTest(abi=abi), self.assertRaises(SystemExit):
                check_elf(elf(machine, kind=2), machine)

    def test_rejects_wrong_cpu(self):
        with self.assertRaises(SystemExit):
            check_elf(elf(62), 183)

    def test_rejects_truncated_headers(self):
        data = elf(62)
        for length in (0, 6, 18, 57, 63, 119):
            with self.subTest(length=length), self.assertRaises(SystemExit):
                check_elf(data[:length], 62)

    def test_rejects_malformed_headers(self):
        for field, fmt, offset, value in (
            ("ident version", "B", 6, 0),
            ("ELF version", "I", 20, 0),
            ("ELF header size", "H", 52, 63),
            ("program header offset", "Q", 32, 73),
            ("program header size", "H", 54, 55),
            ("program header count", "H", 56, 2),
        ):
            with self.subTest(field=field), self.assertRaises(SystemExit):
                data = elf(183)
                struct.pack_into("<" + fmt, data, offset, value)
                check_elf(data, 183)

    def test_rejects_program_headers_overlapping_elf_header(self):
        data = elf(62)
        data[63:119] = data[64:120]
        struct.pack_into("<Q", data, 32, 63)
        with self.assertRaises(SystemExit):
            check_elf(data, 62)

    def test_rejects_out_of_bounds_load_segments(self):
        for field, offset, addr, file_size, mem_size in (
            ("file size", 0, 0, 129, 129),
            ("file offset", 16384, 0, 1, 1),
            ("memory size", 0, 0, 128, 127),
        ):
            with self.subTest(field=field), self.assertRaises(SystemExit):
                data = elf(183)
                struct.pack_into("<6Q", data, 72, offset, addr, 0, file_size, mem_size, 16384)
                check_elf(data, 183)

    def test_rejects_out_of_bounds_non_load_segment(self):
        data = elf(62)
        data.extend(bytes(56))
        struct.pack_into("<H", data, 56, 2)
        struct.pack_into("<II6Q", data, 120, 2, 6, 176, 176, 0, 16, 16, 8)
        with self.assertRaises(SystemExit):
            check_elf(data, 62)

    def test_rejects_insufficient_load_alignment(self):
        data = elf(62)
        struct.pack_into("<Q", data, 112, 4096)
        with self.assertRaises(SystemExit):
            check_elf(data, 62)
