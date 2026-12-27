#!/usr/bin/env python3
"""Verify Linux x86-64 ELF ABI baseline (GLIBC/GCC/GLIBCXX/CXXABI, DT_NEEDED, ISA).

Intended dynamic dependencies for pyro's Linux x86-64 release binary:
  - libc.so.6, libm.so.6, libdl.so.2, librt.so.1, libpthread.so.0,
    libgcc_s.so.1, ld-linux-x86-64.so.2
  (libdl/librt/libpthread are standard glibc companion SONAMEs on glibc < 2.34
   and remain provided as compatibility stubs on glibc >= 2.34.)
Windowing/input libraries (X11, Wayland, xkbcommon) are loaded dynamically via dlopen,
and native dialogs use xdg-desktop-portal over D-Bus rather than linking GTK3.
GLIBCXX/CXXABI ceilings are checked numerically if libstdc++.so.6 is ever permitted,
rather than imposing a blanket prohibition.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from typing import Iterable, Optional

DEFAULT_ALLOWED_NEEDED = (
    "libc.so.6",
    "libm.so.6",
    "libdl.so.2",
    "librt.so.1",
    "libpthread.so.0",
    "libgcc_s.so.1",
    "ld-linux-x86-64.so.2",
    # Linked dynamically by alsa-sys (cpal, default `audio` feature).
    # Links cleanly on manylinux2014 (glibc 2.17); if no device/ALSA backend
    # exists at runtime, pyro.sound fails open (available() == false).
    "libasound.so.2",
)


def parse_version(version_str: str) -> tuple[int, ...]:
    """Parse dotted numeric version string into a normalized int tuple.

    Trailing zeros are stripped so '2.28.0' == '2.28', while '2.9' < '2.28' < '2.28.1'.
    """
    raw = version_str.strip()
    if not raw:
        raise ValueError("empty version string")
    parts = [int(p) for p in raw.split(".")]
    while len(parts) > 1 and parts[-1] == 0:
        parts.pop()
    return tuple(parts)


def parse_needed(readelf_d: str) -> list[str]:
    """Extract DT_NEEDED shared library names from `readelf -dW` output."""
    pattern = re.compile(r"\(NEEDED\)\s+Shared library:\s+\[([^\]]+)\]")
    needed: list[str] = []
    for line in readelf_d.splitlines():
        m = pattern.search(line)
        if m:
            needed.append(m.group(1))
    return needed


def parse_version_needs(readelf_v: str) -> list[tuple[str, str, bool]]:
    """Parse `.gnu.version_r` entries from `readelf -VW` output.

    Returns (library, version_name, is_weak) tuples.
    """
    results: list[tuple[str, str, bool]] = []
    in_section = False
    current_lib: Optional[str] = None
    file_re = re.compile(r"\bFile:\s+(\S+)")
    name_re = re.compile(r"\bName:\s+(\S+)\s+Flags:\s+(.*?)\s+Version:\s+\d+")

    for line in readelf_v.splitlines():
        stripped = line.strip()
        if "section '" in stripped and "contains" in stripped:
            if ".gnu.version_r" in stripped:
                in_section = True
                current_lib = None
            elif in_section:
                break
            continue
        if not in_section:
            continue

        file_match = file_re.search(line)
        if file_match:
            current_lib = file_match.group(1)
            continue

        name_match = name_re.search(line)
        if name_match and current_lib is not None:
            ver_name = name_match.group(1)
            flags_str = name_match.group(2)
            is_weak = bool(re.search(r"\bWEAK\b", flags_str, re.IGNORECASE))
            results.append((current_lib, ver_name, is_weak))

    return results


def parse_isa_needed(readelf_n: str) -> list[str]:
    """Extract x86-64-vN ISA levels from `readelf -nW` GNU property notes."""
    tokens: list[str] = []
    for line in readelf_n.splitlines():
        if "x86 ISA needed:" in line:
            tokens.extend(re.findall(r"x86-64-v\d+", line))
    return tokens


def check_abi(
    readelf_d: str,
    readelf_v: str,
    readelf_n: str = "",
    max_glibc: str = "2.17",
    max_gcc: str = "4.2.0",
    max_glibcxx: str = "3.4.19",
    max_cxxabi: str = "1.3.7",
    allowed_needed: Optional[Iterable[str]] = DEFAULT_ALLOWED_NEEDED,
    forbid_isa_v2: bool = True,
) -> list[str]:
    """Validate ELF dynamic dependencies, hard symbol versions, and x86-64 ISA baseline."""
    violations: list[str] = []
    needed = parse_needed(readelf_d)
    version_needs = parse_version_needs(readelf_v)

    if not needed:
        violations.append("no DT_NEEDED entries parsed from readelf -dW")
    if not version_needs:
        violations.append("no .gnu.version_r entries parsed from readelf -VW")

    if allowed_needed is not None:
        allowed_set = set(allowed_needed)
        for lib in needed:
            if lib not in allowed_set:
                violations.append(f"unexpected DT_NEEDED library: {lib}")

    limits = {
        "GLIBC_": parse_version(max_glibc),
        "GCC_": parse_version(max_gcc),
        "GLIBCXX_": parse_version(max_glibcxx),
        "CXXABI_": parse_version(max_cxxabi),
    }
    raw_limits = {
        "GLIBC_": max_glibc,
        "GCC_": max_gcc,
        "GLIBCXX_": max_glibcxx,
        "CXXABI_": max_cxxabi,
    }

    for lib, ver_name, is_weak in version_needs:
        if is_weak:
            continue
        for prefix, limit_tuple in limits.items():
            if ver_name.startswith(prefix):
                suffix = ver_name[len(prefix):]
                try:
                    ver_tuple = parse_version(suffix)
                except ValueError:
                    violations.append(
                        f"non-numeric hard version requirement {ver_name} in {lib}"
                    )
                    break
                if ver_tuple > limit_tuple:
                    violations.append(
                        f"hard version requirement {ver_name} ({lib}) exceeds baseline {prefix}{raw_limits[prefix]}"
                    )
                break

    if forbid_isa_v2 and readelf_n:
        for isa in parse_isa_needed(readelf_n):
            m = re.search(r"x86-64-v(\d+)$", isa)
            if m and int(m.group(1)) >= 2:
                violations.append(
                    f"forbidden x86-64 ISA requirement: {isa} (baseline must remain x86-64 v1)"
                )

    return violations


def run_readelf(binary: str, flag: str) -> str:
    proc = subprocess.run(
        ["readelf", flag, binary],
        capture_output=True,
        text=True,
        check=True,
    )
    return proc.stdout


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="Check Linux x86-64 ELF ABI baseline.")
    parser.add_argument("binary", help="Path to ELF binary")
    parser.add_argument("--max-glibc", default="2.17")
    parser.add_argument("--max-gcc", default="4.2.0")
    parser.add_argument("--max-glibcxx", default="3.4.19")
    parser.add_argument("--max-cxxabi", default="1.3.7")
    parser.add_argument(
        "--allow-needed",
        default=",".join(DEFAULT_ALLOWED_NEEDED),
        help="Comma-separated DT_NEEDED allowlist (pass empty string to skip DT_NEEDED check)",
    )
    parser.add_argument("--allow-isa-v2", action="store_true")
    args = parser.parse_args(argv)

    allowed = (
        None
        if args.allow_needed.strip() == ""
        else tuple(s.strip() for s in args.allow_needed.split(",") if s.strip())
    )

    readelf_d = run_readelf(args.binary, "-dW")
    readelf_v = run_readelf(args.binary, "-VW")
    readelf_n = run_readelf(args.binary, "-nW")

    violations = check_abi(
        readelf_d=readelf_d,
        readelf_v=readelf_v,
        readelf_n=readelf_n,
        max_glibc=args.max_glibc,
        max_gcc=args.max_gcc,
        max_glibcxx=args.max_glibcxx,
        max_cxxabi=args.max_cxxabi,
        allowed_needed=allowed,
        forbid_isa_v2=not args.allow_isa_v2,
    )

    needed = parse_needed(readelf_d)
    hard_glibc = [
        v for _, v, w in parse_version_needs(readelf_v) if not w and v.startswith("GLIBC_")
    ]
    max_hard = (
        max(hard_glibc, key=lambda s: parse_version(s[len("GLIBC_"):]))
        if hard_glibc
        else "none"
    )

    if violations:
        print(f"ABI CHECK FAILED for {args.binary}:", file=sys.stderr)
        for item in violations:
            print(f"  - {item}", file=sys.stderr)
        return 1

    print(
        f"ABI CHECK PASSED for {args.binary}: "
        f"DT_NEEDED={needed}, max_hard_glibc={max_hard}, limit=GLIBC_{args.max_glibc}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
