#!/usr/bin/env python3
"""Fixture tests for tools/check_linux_abi.py."""

from __future__ import annotations

import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from check_linux_abi import (  # noqa: E402
    DEFAULT_ALLOWED_NEEDED,
    check_abi,
    parse_isa_needed,
    parse_needed,
    parse_version,
    parse_version_needs,
)

EL7_READELF_D = """
Dynamic section at offset 0x1000 contains 20 entries:
  Tag        Type                         Name/Value
 0x0000000000000001 (NEEDED)             Shared library: [libdl.so.2]
 0x0000000000000001 (NEEDED)             Shared library: [libgcc_s.so.1]
 0x0000000000000001 (NEEDED)             Shared library: [librt.so.1]
 0x0000000000000001 (NEEDED)             Shared library: [libpthread.so.0]
 0x0000000000000001 (NEEDED)             Shared library: [libm.so.6]
 0x0000000000000001 (NEEDED)             Shared library: [libc.so.6]
 0x0000000000000001 (NEEDED)             Shared library: [ld-linux-x86-64.so.2]
"""

EL7_READELF_V = """
Version symbols section '.gnu.version' contains 10 entries:
  000:   0 (*local*)       2 (GLIBC_2.2.5)

Version needs section '.gnu.version_r' contains 7 entries:
 Addr: 0x0000000000001000  Offset: 0x00001000  Link: 6 (.dynstr)
  000000: Version: 1  File: libdl.so.2  Cnt: 1
  0x0010:   Name: GLIBC_2.2.5  Flags: none  Version: 3
  0x0020: Version: 1  File: libgcc_s.so.1  Cnt: 2
  0x0030:   Name: GCC_3.0  Flags: none  Version: 4
  0x0040:   Name: GCC_4.2.0  Flags: none  Version: 5
  0x0050: Version: 1  File: librt.so.1  Cnt: 1
  0x0060:   Name: GLIBC_2.2.5  Flags: none  Version: 6
  0x0070: Version: 1  File: libpthread.so.0  Cnt: 2
  0x0080:   Name: GLIBC_2.2.5  Flags: none  Version: 7
  0x0090:   Name: GLIBC_2.12  Flags: none  Version: 8
  0x00a0: Version: 1  File: libm.so.6  Cnt: 1
  0x00b0:   Name: GLIBC_2.2.5  Flags: none  Version: 9
  0x00c0: Version: 1  File: libc.so.6  Cnt: 4
  0x00d0:   Name: GLIBC_2.9  Flags: none  Version: 10
  0x00e0:   Name: GLIBC_2.17  Flags: none  Version: 11
  0x00f0:   Name: GLIBC_2.28  Flags: WEAK  Version: 12
  0x0100:   Name: GLIBC_2.39  Flags: WEAK  Version: 13
  0x0110: Version: 1  File: ld-linux-x86-64.so.2  Cnt: 1
  0x0120:   Name: GLIBC_2.3  Flags: none  Version: 14
"""

V0618_REGRESSION_READELF_V = """
Version needs section '.gnu.version_r' contains 2 entries:
  000000: Version: 1  File: libm.so.6  Cnt: 2
  0x0010:   Name: GLIBC_2.2.5  Flags: none  Version: 10
  0x0020:   Name: GLIBC_2.43  Flags: none  Version: 30
  0x0030: Version: 1  File: libc.so.6  Cnt: 3
  0x0040:   Name: GLIBC_2.34  Flags: none  Version: 2
  0x0050:   Name: GLIBC_2.38  Flags: none  Version: 33
  0x0060:   Name: GLIBC_2.39  Flags: WEAK  Version: 23
"""

ISA_BASELINE_NOTE = """
Displaying notes found in: .note.gnu.property
  Owner                Data size        Description
  GNU                  0x00000020       NT_GNU_PROPERTY_TYPE_0
      Properties: x86 ISA needed: x86-64-baseline
"""

ISA_V2_NOTE = """
Displaying notes found in: .note.gnu.property
  Owner                Data size        Description
  GNU                  0x00000020       NT_GNU_PROPERTY_TYPE_0
      Properties: x86 ISA needed: x86-64-baseline, x86-64-v2
"""


class TestCheckLinuxAbi(unittest.TestCase):
    def test_numeric_version_ordering(self) -> None:
        self.assertLess(parse_version("2.9"), parse_version("2.17"))
        self.assertEqual(parse_version("2.17"), parse_version("2.17.0"))
        self.assertLess(parse_version("2.17"), parse_version("2.17.1"))
        self.assertLess(parse_version("2.17.1"), parse_version("2.28"))
        self.assertLess(parse_version("2.28"), parse_version("2.100"))
        self.assertLess(parse_version("2.43"), parse_version("3.0"))

    def test_glibc217_fixture_passes_with_weak_newer_refs(self) -> None:
        self.assertEqual(
            parse_needed(EL7_READELF_D),
            [
                "libdl.so.2",
                "libgcc_s.so.1",
                "librt.so.1",
                "libpthread.so.0",
                "libm.so.6",
                "libc.so.6",
                "ld-linux-x86-64.so.2",
            ],
        )
        entries = parse_version_needs(EL7_READELF_V)
        self.assertIn(("libc.so.6", "GLIBC_2.39", True), entries)
        self.assertIn(("libc.so.6", "GLIBC_2.17", False), entries)
        self.assertEqual(check_abi(EL7_READELF_D, EL7_READELF_V, ISA_BASELINE_NOTE), [])

    def test_rejects_v0618_hard_glibc_regression_and_ignores_weak(self) -> None:
        violations = check_abi(EL7_READELF_D, V0618_REGRESSION_READELF_V)
        self.assertTrue(any("GLIBC_2.43" in v and "libm.so.6" in v for v in violations))
        self.assertTrue(any("GLIBC_2.38" in v and "libc.so.6" in v for v in violations))
        self.assertTrue(any("GLIBC_2.34" in v and "libc.so.6" in v for v in violations))
        self.assertFalse(any("GLIBC_2.39" in v for v in violations))

    def test_rejects_hard_glibc_218_under_217_floor(self) -> None:
        v218 = (
            "Version needs section '.gnu.version_r' contains 1 entries:\n"
            "  000000: Version: 1  File: libc.so.6  Cnt: 1\n"
            "  0x0010:   Name: GLIBC_2.18  Flags: none  Version: 2\n"
        )
        violations = check_abi(EL7_READELF_D, v218)
        self.assertTrue(any("GLIBC_2.18" in v for v in violations))
        self.assertEqual(check_abi(EL7_READELF_D, v218, max_glibc="2.28"), [])

    def test_rejects_unexpected_dt_needed(self) -> None:
        bad_d = EL7_READELF_D + " 0x0000000000000001 (NEEDED) Shared library: [libgtk-3.so.0]\n"
        violations = check_abi(bad_d, EL7_READELF_V)
        self.assertTrue(any("libgtk-3.so.0" in v for v in violations))

    def test_glibcxx_numeric_ceiling_without_blanket_ban(self) -> None:
        cpp_d = EL7_READELF_D + " 0x0000000000000001 (NEEDED) Shared library: [libstdc++.so.6]\n"
        allowed = (*DEFAULT_ALLOWED_NEEDED, "libstdc++.so.6")
        ok_v = EL7_READELF_V + (
            "  0x0130: Version: 1  File: libstdc++.so.6  Cnt: 2\n"
            "  0x0140:   Name: GLIBCXX_3.4.19  Flags: none  Version: 15\n"
            "  0x0150:   Name: CXXABI_1.3.7  Flags: none  Version: 16\n"
        )
        self.assertEqual(check_abi(cpp_d, ok_v, allowed_needed=allowed), [])

        bad_v = EL7_READELF_V + (
            "  0x0130: Version: 1  File: libstdc++.so.6  Cnt: 1\n"
            "  0x0140:   Name: GLIBCXX_3.4.25  Flags: none  Version: 15\n"
        )
        violations = check_abi(cpp_d, bad_v, allowed_needed=allowed)
        self.assertTrue(any("GLIBCXX_3.4.25" in v for v in violations))
        self.assertEqual(
            check_abi(cpp_d, bad_v, max_glibcxx="3.4.25", allowed_needed=allowed),
            [],
        )

    def test_isa_baseline_check(self) -> None:
        self.assertEqual(parse_isa_needed(ISA_BASELINE_NOTE), [])
        self.assertEqual(parse_isa_needed(ISA_V2_NOTE), ["x86-64-v2"])
        violations = check_abi(EL7_READELF_D, EL7_READELF_V, ISA_V2_NOTE)
        self.assertTrue(any("x86-64-v2" in v for v in violations))

    def test_rejects_empty_readelf_or_private_glibc(self) -> None:
        self.assertTrue(check_abi("", ""))
        private_v = (
            "Version needs section '.gnu.version_r' contains 1 entries:\n"
            "  000000: Version: 1  File: libc.so.6  Cnt: 1\n"
            "  0x0010:   Name: GLIBC_PRIVATE  Flags: none  Version: 2\n"
        )
        violations = check_abi(EL7_READELF_D, private_v)
        self.assertTrue(any("GLIBC_PRIVATE" in v for v in violations))


if __name__ == "__main__":
    unittest.main()
