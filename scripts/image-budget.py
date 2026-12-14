#!/usr/bin/env python3
"""Report embedded/installed payload sizes against kernel budgets.

Milestone 6b, roadmap line 327: the static utility set grows by one
separately linked ELF per tool, all embedded in the init payload and
installed into RWFS /usr/bin at first boot. Every budget below is parsed
from the kernel sources it mirrors, so raising a kernel constant moves
the budget with it instead of silently drifting. Needs a prior target
build (`just build`); payloads land in the rustix-kernel build out dir.

Budgets enforced:
- each installed payload file fits the spawn-by-path staging limit
  (MAX_SPAWN_IMAGE_BYTES in crates/rustix-user/src/lib.rs);
- each payload ELF maps at most MAX_ELF_LOAD_PAGES pages (src/elf.rs),
  including the init carrier itself, which embeds every other payload;
- installed-name inode count plus a provisioning reserve (account
  skeletons, /etc, /var/log, /home/Public) fits RWFS_MAX_INODES
  (src/rwfs.rs);
- sector-rounded installed bytes fit the provisioned RWFS data area
  (scripts/boot.py build_rwfs_image default of 8192 sectors, data from
  LBA 130) with 512 KiB reserved for accounts and user files.
"""

from __future__ import annotations

import glob
import os
import re
import struct
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TARGET = "x86_64-unknown-none"
PAGE = 4096
RWFS_PROVISIONED_SECTORS = 8192  # scripts/boot.py build_rwfs_image default
RWFS_DATA_FIRST_LBA = 130  # roots + two 64-sector metadata banks
RWFS_USER_RESERVE_BYTES = 512 * 1024
PROVISIONING_INODE_RESERVE = 32  # skeletons + /etc + /var/log + /home/Public
# System programs init installs besides the utility crates in build.rs.
SYSTEM_PROGRAMS = ["rustix-shell", "rustix-login", "rustix-userctl", "rustix-hello"]
# Extra install names that reuse another payload's bytes (init copies).
INSTALL_ALIASES = {"[": "rustix-test"}


def source_const(path: Path, name: str) -> int:
    match = re.search(
        rf"\b{name}\b[^=]*=\s*([0-9_]+(?:\s*\*\s*[0-9_]+)*)", path.read_text()
    )
    if match is None:
        raise SystemExit(f"image-budget: {name} not found in {path}")
    value = 1
    for factor in match.group(1).split("*"):
        value *= int(factor.replace("_", ""))
    return value


def utility_crates() -> list[str]:
    build_rs = (ROOT / "build.rs").read_text()
    return re.findall(r'\("rustix_[a-z0-9_]+",\s*"(rustix-[a-z0-9-]+)"\)', build_rs)


def elf_mapped_pages(path: Path) -> int:
    data = path.read_bytes()[:4096]
    if len(data) < 64 or data[:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
        raise SystemExit(f"image-budget: {path} is not a little-endian ELF64")
    phoff = struct.unpack_from("<Q", data, 32)[0]
    phentsize, phnum = struct.unpack_from("<HH", data, 54)
    header = path.read_bytes()[phoff : phoff + phentsize * phnum]
    pages = 0
    for i in range(phnum):
        p_type, _flags, _off, vaddr, _filesz, memsz = struct.unpack_from(
            "<IIQQQQ", header, i * phentsize
        )
        if p_type != 1 or memsz == 0:  # PT_LOAD
            continue
        start = vaddr & ~(PAGE - 1)
        end = (vaddr + memsz + PAGE - 1) & ~(PAGE - 1)
        pages += (end - start) // PAGE
    return pages


def find_payload_dir() -> Path:
    candidates = glob.glob(
        str(ROOT / "target" / TARGET / "release" / "build" / "rustix-kernel-*" / "out")
    )
    with_init = [c for c in candidates if (Path(c) / "rustix-init.elf").is_file()]
    if not with_init:
        raise SystemExit(
            "image-budget: no payload build found; run `just build` first"
        )
    return max(with_init, key=lambda c: os.path.getmtime(Path(c) / "rustix-init.elf"))


def main() -> int:
    payload_dir = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(find_payload_dir())
    spawn_limit = source_const(
        ROOT / "crates" / "rustix-user" / "src" / "lib.rs", "MAX_SPAWN_IMAGE_BYTES"
    )
    elf_page_limit = source_const(ROOT / "src" / "elf.rs", "MAX_ELF_LOAD_PAGES")
    inode_limit = source_const(ROOT / "src" / "rwfs.rs", "RWFS_MAX_INODES")

    installed: list[tuple[str, Path]] = []
    for crate_dir in utility_crates() + SYSTEM_PROGRAMS:
        elf = payload_dir / f"{crate_dir}.elf"
        if not elf.is_file():
            raise SystemExit(f"image-budget: missing payload {elf}; run `just build`")
        installed.append((crate_dir.removeprefix("rustix-"), elf))
    carrier = payload_dir / "rustix-init.elf"

    failures: list[str] = []
    print(f"payload dir: {payload_dir}")
    print(f"{'installed name':<18} {'bytes':>9} {'sectors':>8} {'pages':>6}")
    total_bytes = 0
    total_sector_bytes = 0
    for name, elf in sorted(installed):
        size = elf.stat().st_size
        pages = elf_mapped_pages(elf)
        sectors = (size + 511) // 512
        total_bytes += size
        total_sector_bytes += sectors * 512
        print(f"{name:<18} {size:>9} {sectors:>8} {pages:>6}")
        if size > spawn_limit:
            failures.append(f"{name}: {size} > spawn limit {spawn_limit}")
        if pages > elf_page_limit:
            failures.append(f"{name}: {pages} pages > limit {elf_page_limit}")
    for alias, source_name in INSTALL_ALIASES.items():
        elf = payload_dir / f"{source_name}.elf"
        size = elf.stat().st_size
        sectors = (size + 511) // 512
        total_bytes += size
        total_sector_bytes += sectors * 512
        print(f"{alias:<18} {size:>9} {sectors:>8} {'(alias)':>6}")

    carrier_pages = elf_mapped_pages(carrier)
    carrier_size = carrier.stat().st_size
    print(
        f"{'init (carrier)':<18} {carrier_size:>9} {'':>8} {carrier_pages:>6}"
    )
    if carrier_pages > elf_page_limit:
        failures.append(
            f"rustix-init carrier: {carrier_pages} pages > limit {elf_page_limit}"
        )
    # No spawn-size check on the carrier: the kernel boot path loads the
    # embedded init directly; the 1 MiB staging limit applies to
    # syscall spawn / spawn-by-path images (checked per payload above).

    inode_budget = inode_limit - PROVISIONING_INODE_RESERVE
    inode_need = len(installed) + len(INSTALL_ALIASES)
    data_capacity = (RWFS_PROVISIONED_SECTORS - RWFS_DATA_FIRST_LBA) * 512
    byte_budget = data_capacity - RWFS_USER_RESERVE_BYTES
    print(
        f"installed: {len(installed)} payloads "
        f"({total_bytes} bytes, {total_sector_bytes} sector-rounded)"
    )
    print(
        f"inodes: {inode_need}/{inode_budget} "
        f"(limit {inode_limit} - reserve {PROVISIONING_INODE_RESERVE})"
    )
    print(
        f"data bytes: {total_sector_bytes}/{byte_budget} "
        f"(provisioned data area {data_capacity} - user reserve "
        f"{RWFS_USER_RESERVE_BYTES})"
    )
    print(
        f"carrier pages: {carrier_pages}/{elf_page_limit}; "
        f"spawn limit: {spawn_limit} bytes"
    )
    if inode_need > inode_budget:
        failures.append(f"inodes: {inode_need} > budget {inode_budget}")
    if total_sector_bytes > byte_budget:
        failures.append(
            f"installed bytes: {total_sector_bytes} > budget {byte_budget}"
        )

    if failures:
        print("image-budget FAILED:", file=sys.stderr)
        for failure in failures:
            print(f"  {failure}", file=sys.stderr)
        return 1
    print("image-budget passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
