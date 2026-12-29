#!/usr/bin/env python3
"""Build a pinned Limine hybrid ISO and smoke-test it in QEMU.

Only Python's standard library is required. The Limine binary archive is kept
under target/ and checked against the SHA-256 published for the pinned release.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import select
import shutil
import socket
import stat
import subprocess
import sys
import tempfile
import time
import urllib.request
import zipfile
import zlib
from collections.abc import Callable
from pathlib import Path, PurePosixPath
from typing import BinaryIO

ROOT = Path(__file__).resolve().parents[1]
# RUSTIX_TARGET_DIR isolates boot artifacts (ISO, serial logs, disk images,
# OVMF temp dirs) so `verify-parallel` workers can run concurrently; it defaults
# to the shared target/ directory used by every serial workflow.
TARGET_DIR = Path(os.environ.get("RUSTIX_TARGET_DIR", ROOT / "target")).resolve()
# CARGO_TARGET_DIR is honored by cargo itself; mirroring it here keeps the
# expected kernel ELF path consistent with wherever the build actually landed.
CARGO_TARGET_DIR = Path(os.environ.get("CARGO_TARGET_DIR", TARGET_DIR)).resolve()
# The pinned Limine tool cache stays shared across workdirs: it is read-only
# after the first verified extraction and must not be duplicated per worker.
TOOLS_DIR = ROOT / "target" / "tools"
LIMINE_VERSION = "12.9.3"
LIMINE_ARCHIVE_NAME = "limine-binary.zip"
# Provenance: SHA-256 of limine-binary.zip v12.9.3 as published for the
# upstream v12.9.3 release (cross-checked against the GitHub release API
# digest at pin time; the release is marked immutable upstream). The archive
# is re-hashed before extraction and on every cache hit, and the extracted
# host tool's hash is recorded in the completion marker and re-verified on
# hits; any mismatch discards the cache. The upstream PGP signature
# (limine-binary.zip.sig) is NOT verified by this script; verify it out-of-band
# whenever the pin is bumped.
LIMINE_ARCHIVE_SHA256 = "1bdbbcda650c5dba9b1eca5833d598137bf11bd6289bc89b6bcc4f8f112fa676"
# Hard cap on the download so a hostile/broken mirror cannot fill the disk;
# the real archive is far smaller than this bound.
LIMINE_ARCHIVE_MAX_BYTES = 64 * 1024 * 1024
LIMINE_ARCHIVE_URL = (
    "https://github.com/Limine-Bootloader/Limine/releases/download/"
    f"v{LIMINE_VERSION}/{LIMINE_ARCHIVE_NAME}"
)
KERNEL = CARGO_TARGET_DIR / "x86_64-unknown-none" / "release" / "rustix"
# LBA of the original /etc/shadow data extent written by the deterministic
# RWFS prepare probe; the power-cut smoke verifies that committed sector stays intact.
RWFS_POWER_CUT_PRIOR_SHADOW_DATA_LBA = 131
ISO_ROOT = TARGET_DIR / "rustix-iso-root"
ISO_PATH = TARGET_DIR / "rustix.iso"

REQUIRED_LIMINE_FILES = (
    "limine-bios.sys",
    "limine-bios-cd.bin",
    "limine-uefi-cd.bin",
    "BOOTX64.EFI",
)


class BuildError(RuntimeError):
    """An actionable error while preparing or testing the boot image."""


def require_tool(name: str) -> str:
    path = shutil.which(name)
    if path is None:
        raise BuildError(f"required tool '{name}' was not found on PATH")
    return path


def display_path(path: Path) -> str:
    """Repo-relative display path when possible; absolute path otherwise.

    Success messages must not crash when RUSTIX_TARGET_DIR points outside
    the repository (the old unconditional ``relative_to(ROOT)`` raised
    ``ValueError`` after the smoke had already passed).
    """
    try:
        return str(path.relative_to(ROOT))
    except ValueError:
        return str(path)


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def safe_extract(archive: zipfile.ZipFile, destination: Path) -> None:
    root = destination.resolve()
    for member in archive.infolist():
        name = PurePosixPath(member.filename)
        mode = member.external_attr >> 16
        if not name.parts or name.is_absolute() or ".." in name.parts or ":" in name.parts[0]:
            raise BuildError(f"unsafe path in Limine archive: {member.filename}")
        if stat.S_ISLNK(mode):
            raise BuildError(f"symlink in Limine archive is not allowed: {member.filename}")
        output = (destination / Path(*name.parts)).resolve()
        if output != root and root not in output.parents:
            raise BuildError(f"archive member escapes extraction directory: {member.filename}")
    archive.extractall(destination)


def _cached_limine_tool(extracted: Path) -> Path | None:
    try:
        if sys.platform == "win32":
            return next(iter(sorted(extracted.rglob("limine.exe"))), None)
        cached_source = next(iter(sorted(extracted.rglob("limine.c"))), None)
        return None if cached_source is None else cached_source.with_name("limine")
    except OSError:
        return None


def ensure_limine() -> tuple[Path, Path]:
    # Serialize cache population across concurrent invocations (e.g. two
    # verify-parallel runs or a manual build racing a smoke): the cache is
    # shared under target/tools even in per-worker isolated target dirs.
    # Windows has no fcntl; there the atomic replace below still prevents a
    # torn archive, and extraction races degrade to a re-extract next run.
    TOOLS_DIR.mkdir(parents=True, exist_ok=True)
    try:
        import fcntl
    except ImportError:
        return _ensure_limine()
    with (TOOLS_DIR / ".limine-cache.lock").open("a+") as lock_file:
        fcntl.flock(lock_file.fileno(), fcntl.LOCK_EX)
        try:
            return _ensure_limine()
        finally:
            fcntl.flock(lock_file.fileno(), fcntl.LOCK_UN)


def _ensure_limine() -> tuple[Path, Path]:
    cache = TOOLS_DIR / f"limine-{LIMINE_VERSION}"
    archive_path = TOOLS_DIR / LIMINE_ARCHIVE_NAME
    extracted = cache / "archive"
    complete_marker = cache / ".complete"
    cache.mkdir(parents=True, exist_ok=True)
    extracted.mkdir(parents=True, exist_ok=True)

    if complete_marker.is_file():
        cached_tool = _cached_limine_tool(extracted)
        # A cache hit is trusted only after re-verifying BOTH hashes: the
        # pinned archive hash and the host tool hash recorded in the marker
        # at extraction time. (The marker previously was an empty touch()
        # file and hits returned unverified, contradicting the pin comment.)
        if (
            cached_tool is not None
            and cached_tool.is_file()
            and archive_path.is_file()
            and sha256(archive_path) == LIMINE_ARCHIVE_SHA256
            and complete_marker.read_text(encoding="ascii").strip()
            == sha256(cached_tool)
        ):
            return cached_tool, extracted
        # Stale/tampered/incompletely-verified cache: discard the extracted
        # tree and rebuild from the (re-verified below) archive.
        print("Discarding unverified Limine tool cache; re-extracting...")
        shutil.rmtree(cache, ignore_errors=True)
        cache.mkdir(parents=True, exist_ok=True)
        extracted.mkdir(parents=True, exist_ok=True)

    if not archive_path.is_file() or sha256(archive_path) != LIMINE_ARCHIVE_SHA256:
        print(f"Downloading Limine {LIMINE_VERSION} binary release...")
        request = urllib.request.Request(
            LIMINE_ARCHIVE_URL,
            headers={"User-Agent": "Rustix-OS-build/0.1"},
        )
        # Download to a per-process temp file and atomically replace, so a
        # concurrent or interrupted run never observes a torn archive; cap
        # the size so a bad mirror cannot fill the disk.
        temp_path = TOOLS_DIR / f".{LIMINE_ARCHIVE_NAME}.tmp{os.getpid()}"
        try:
            with urllib.request.urlopen(request, timeout=60) as response, temp_path.open(
                "wb"
            ) as output:
                downloaded = 0
                while True:
                    chunk = response.read(1024 * 1024)
                    if not chunk:
                        break
                    downloaded += len(chunk)
                    if downloaded > LIMINE_ARCHIVE_MAX_BYTES:
                        raise BuildError(
                            f"Limine archive exceeds the {LIMINE_ARCHIVE_MAX_BYTES}-byte download cap"
                        )
                    output.write(chunk)
            os.replace(temp_path, archive_path)
        except BuildError:
            temp_path.unlink(missing_ok=True)
            raise
        except Exception as error:
            temp_path.unlink(missing_ok=True)
            raise BuildError(f"could not download pinned Limine release: {error}") from error

    actual_hash = sha256(archive_path)
    if actual_hash != LIMINE_ARCHIVE_SHA256:
        archive_path.unlink(missing_ok=True)
        raise BuildError(
            "Limine archive SHA-256 mismatch: "
            f"expected {LIMINE_ARCHIVE_SHA256}, got {actual_hash}"
        )

    try:
        with zipfile.ZipFile(archive_path) as archive:
            safe_extract(archive, extracted)
    except (OSError, zipfile.BadZipFile) as error:
        raise BuildError(f"could not extract the pinned Limine archive: {error}") from error

    def find_asset(name: str) -> Path:
        matches = sorted(extracted.rglob(name))
        if not matches:
            raise BuildError(f"Limine {LIMINE_VERSION} archive is missing {name}")
        return matches[0]

    if sys.platform == "win32":
        limine_tool = find_asset("limine.exe")
    else:
        limine_source = find_asset("limine.c")
        limine_tool = limine_source.with_name("limine")
        if not limine_tool.is_file():
            compiler = require_tool("cc")
            print("Building Limine host utility from the pinned source...")
            subprocess.run(
                [
                    compiler,
                    "-g",
                    "-O2",
                    "-pipe",
                    "-std=c99",
                    "-D_FILE_OFFSET_BITS=64",
                    limine_source.name,
                    "-o",
                    str(limine_tool),
                ],
                cwd=limine_source.parent,
                check=True,
            )
        limine_tool.chmod(
            limine_tool.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH
        )
    # Record the verified host-tool hash; cache hits must reproduce it.
    complete_marker.write_text(sha256(limine_tool) + "\n", encoding="ascii")
    return limine_tool, extracted


def build_rofs_image(path: Path) -> None:
    """Write the deterministic eight-sector M5a read-only filesystem fixture."""
    sector_size = 512
    image = bytearray(8 * sector_size)
    inode_count = 4
    inode_table = memoryview(image)[sector_size : sector_size + inode_count * 64]

    def write_inode(index: int, kind: int, parent: int, name: bytes,
                    data_lba: int = 0, size: int = 0, data_blocks: int = 0) -> None:
        start = index * 64
        inode = inode_table[start : start + 64]
        inode[0] = kind
        inode[1] = len(name)
        inode[2:4] = parent.to_bytes(2, "little")
        inode[4 : 4 + len(name)] = name
        inode[36:44] = data_lba.to_bytes(8, "little")
        inode[44:52] = size.to_bytes(8, "little")
        inode[52:56] = data_blocks.to_bytes(4, "little")
        inode[60:64] = zlib.crc32(inode[:60]).to_bytes(4, "little")

    write_inode(0, 1, 0, b"/")
    write_inode(1, 1, 0, b"docs")
    write_inode(2, 2, 1, b"note", 2, 600, 2)
    write_inode(3, 0, 0, b"")
    image[2 * sector_size : 3 * sector_size] = b"a" * sector_size
    image[3 * sector_size : 4 * sector_size] = b"b" * sector_size

    superblock = memoryview(image)[:sector_size]
    superblock[:8] = b"RUSTIXFS"
    superblock[8:10] = (1).to_bytes(2, "little")
    superblock[10:12] = sector_size.to_bytes(2, "little")
    superblock[16:24] = (8).to_bytes(8, "little")
    superblock[24:32] = (1).to_bytes(8, "little")
    superblock[32:36] = inode_count.to_bytes(4, "little")
    superblock[36:40] = (64).to_bytes(4, "little")
    superblock[40:44] = zlib.crc32(inode_table).to_bytes(4, "little")
    superblock[44:48] = zlib.crc32(superblock[:44]).to_bytes(4, "little")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(image)
    print(f"Created deterministic read-only ROFS fixture: {display_path(path)}")


def build_rwfs_image(path: Path, sector_count: int = 8192) -> None:
    # 8192 sectors (4 MiB) matches the login/power smokes: the embedded
    # utility set init installs at first boot is ~1.4 MiB sector-rounded
    # (see scripts/image-budget.py), which no longer fits a 1 MiB volume.
    # Existing smaller images are never reformatted in place.
    """Create a new blank volume; callers must never use this on an existing disk."""
    sector_size = 512
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("xb") as image:
        image.write(bytes(sector_size * sector_count))
    print(f"Created new blank {sector_count}-sector RWFS image: {display_path(path)}")


def rwfs_device_arguments(path: Path) -> tuple[str, ...]:
    return (
        "-drive",
        f"file={path},format=raw,if=none,id=rustix-disk",
        "-device",
        "virtio-blk-pci,drive=rustix-disk,disable-modern=on,queue-size=8",
    )


def build_image() -> None:
    if not KERNEL.is_file():
        raise BuildError("kernel ELF not found; run 'just build' first")
    xorriso = require_tool("xorriso")
    limine_tool, limine_root = ensure_limine()

    shutil.rmtree(ISO_ROOT, ignore_errors=True)
    boot_dir = ISO_ROOT / "boot" / "limine"
    efi_dir = ISO_ROOT / "EFI" / "BOOT"
    boot_dir.mkdir(parents=True)
    efi_dir.mkdir(parents=True)
    shutil.copy2(KERNEL, ISO_ROOT / "boot" / "rustix")
    shutil.copy2(ROOT / "limine.conf", ISO_ROOT / "limine.conf")

    for name in REQUIRED_LIMINE_FILES:
        source = next(iter(sorted(limine_root.rglob(name))), None)
        if source is None:
            raise BuildError(f"Limine archive is missing required file {name}")
        if name == "BOOTX64.EFI":
            shutil.copy2(source, efi_dir / name)
        else:
            shutil.copy2(source, boot_dir / name)

    ISO_PATH.parent.mkdir(parents=True, exist_ok=True)
    xorriso_command = [
        xorriso,
        "-as",
        "mkisofs",
        "-R",
        "-r",
        "-J",
        "-b",
        "boot/limine/limine-bios-cd.bin",
        "-no-emul-boot",
        "-boot-load-size",
        "4",
        "-boot-info-table",
        "-hfsplus",
        "-apm-block-size",
        "2048",
        "--efi-boot",
        "boot/limine/limine-uefi-cd.bin",
        "-efi-boot-part",
        "--efi-boot-image",
        "--protective-msdos-label",
        str(ISO_ROOT),
        "-o",
        str(ISO_PATH),
    ]
    subprocess.run(xorriso_command, cwd=ROOT, check=True)
    subprocess.run([str(limine_tool), "bios-install", str(ISO_PATH)], cwd=ROOT, check=True)
    print(f"Created hybrid BIOS/UEFI image: {display_path(ISO_PATH)}")


def find_ovmf_firmware() -> tuple[Path, Path | None]:
    """Find a known installed OVMF/edk2 image or CODE/VARS pair."""
    directories = (
        Path("/usr/share/ovmf"),
        Path("/usr/share/OVMF"),
        Path("/usr/share/qemu"),
        Path("/usr/share/edk2/ovmf"),
        # macOS QEMU packages (MacPorts/Homebrew) ship edk2 firmware here.
        Path("/opt/local/share/qemu"),
        Path("/opt/homebrew/share/qemu"),
    )
    combined_names = ("OVMF.fd", "ovmf.fd")
    for directory in directories:
        for name in combined_names:
            firmware = directory / name
            if firmware.is_file():
                return firmware.resolve(), None

    for directory in directories:
        for suffix in ("", "_4M"):
            code = directory / f"OVMF_CODE{suffix}.fd"
            variables = directory / f"OVMF_VARS{suffix}.fd"
            if code.is_file() and variables.is_file():
                return code.resolve(), variables.resolve()

    # QEMU's bundled edk2 firmware uses edk2-<arch>-{code,vars}.fd names and
    # only ships an i386 VARS template even for the x86_64 image.
    for directory in directories:
        for code_name in ("edk2-x86_64-code.fd", "edk2-i386-code.fd"):
            code = directory / code_name
            if not code.is_file():
                continue
            for vars_name in ("edk2-x86_64-vars.fd", "edk2-i386-vars.fd"):
                variables = directory / vars_name
                if variables.is_file():
                    return code.resolve(), variables.resolve()

    raise BuildError(
        "OVMF firmware was not found in standard system locations; "
        "install the 'ovmf' package (for example, 'sudo apt install ovmf') "
        "or a QEMU package that bundles edk2 firmware"
    )


def smoke_test(
    timeout: int,
    *,
    firmware_arguments: tuple[str, ...] = (),
    additional_expected: tuple[str, ...] = (),
    device_arguments: tuple[str, ...] = (),
    uefi: bool = False,
    cpu_model: str | None = None,
    expect_prompt: bool = True,
    kill_on_markers: bool = False,
) -> None:
    qemu = require_tool("qemu-system-x86_64")
    if not ISO_PATH.is_file():
        raise BuildError("boot image not found; run 'just image' first")

    serial_log = TARGET_DIR / "rustix-qemu-serial.log"
    serial_log.parent.mkdir(parents=True, exist_ok=True)
    serial_log.unlink(missing_ok=True)
    serial_path = serial_log.as_posix()
    if "," in serial_path:
        raise BuildError(
            "serial log path must not contain ',': " + serial_path
        )
    serial_device = "file:" + serial_path
    command = [
        qemu,
        "-machine",
        "q35",
        "-m",
        "256M",
        "-cdrom",
        str(ISO_PATH),
        "-boot",
        "d",
        "-display",
        "none",
        "-monitor",
        "none",
        "-serial",
        serial_device,
        "-no-reboot",
        "-no-shutdown",
    ]
    if cpu_model is not None:
        command.extend(["-cpu", cpu_model])
    command.extend(device_arguments)
    command.extend(firmware_arguments)

    expected = (
        "Rustix kernel: x86_64 Rust bootstrap",
        "bundled init ELF validated: entry=",
        "kernel HHDM aliases validated: text/rodata R/NX, data RW/NX, PAT preserved",
        "page-table transition passed:",
        "kernel heap probe passed: bootstrap exhaustion, frame-backed growth, reuse",
    )
    if expect_prompt:
        expected += ("crabshell: ready (", "root@rustix:/home/rustix# ")
    expected += additional_expected
    tlb_flush_markers = (
        "page-table transition: global TLB flushed via CR4.PGE toggle",
        "page-table transition: CR4.PGE clear; CR3 reload flushed active translations",
    )

    # The kernel idles at the shell prompt after printing its markers, so QEMU
    # would otherwise run until the timeout on every smoke. Poll the serial log
    # and stop as soon as the expected state is reached; selected crash probes
    # deliberately hard-kill QEMU at their marker instead of allowing cleanup.
    process = subprocess.Popen(command, cwd=ROOT)
    deadline = time.monotonic() + timeout
    markers_found = False
    self_exited = False
    while time.monotonic() < deadline:
        if process.poll() is not None:
            self_exited = True
            break
        if serial_log.exists():
            output = serial_log.read_text(encoding="latin-1")
            if all(marker in output for marker in expected) and any(
                marker in output for marker in tlb_flush_markers
            ):
                markers_found = True
                break
        time.sleep(0.2)

    if markers_found and kill_on_markers:
        process.kill()
        process.wait()
    elif markers_found:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
    elif self_exited:
        pass
    else:
        process.kill()
        process.wait()

    if self_exited and process.returncode != 0:
        details = serial_log.read_text(encoding="latin-1") if serial_log.exists() else ""
        raise BuildError(
            f"QEMU exited with status {process.returncode} before the smoke-test timeout.\n"
            f"Serial output:\n{details}"
        )
    output = serial_log.read_text(encoding="latin-1") if serial_log.exists() else ""
    missing = [marker for marker in expected if marker not in output]
    if not any(marker in output for marker in tlb_flush_markers):
        missing.append("a page-table transition TLB invalidation marker")
    if missing:
        raise BuildError(
            "QEMU did not reach the expected kernel state; missing serial markers: "
            + ", ".join(repr(marker) for marker in missing)
            + f"\nSerial output:\n{output or '<empty>'}"
        )

    label = "UEFI boot" if uefi else "boot"
    print(f"QEMU {label} smoke test passed (bounded to {timeout}s).")
    print(f"Captured serial log: {display_path(serial_log)}")


def uefi_smoke_test(
    timeout: int,
    extra_expected: tuple[str, ...] = (),
    device_arguments: tuple[str, ...] = (),
    cpu_model: str | None = None,
    *,
    expect_prompt: bool = True,
    kill_on_markers: bool = False,
) -> None:
    firmware, variables_template = find_ovmf_firmware()
    expected_madt = (
        "ACPI MADT copied: LAPIC=0xfee00000, 1 local APICs, "
        "1 I/O APICs, 5 overrides"
    )
    expected_mcfg = "all windows passed physical-width and memory-map validation"
    expected_pci = "PCI enumeration completed:"

    if variables_template is None:
        smoke_test(
            timeout,
            firmware_arguments=("-bios", str(firmware)),
            additional_expected=(
                expected_madt,
                expected_mcfg,
                expected_pci,
                "timer IRQ path passed: 3 ticks, EOI acknowledged",
                *extra_expected,
            ),
            device_arguments=device_arguments,
            uefi=True,
            cpu_model=cpu_model,
            expect_prompt=expect_prompt,
            kill_on_markers=kill_on_markers,
        )
        return

    TARGET_DIR.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="ovmf-", dir=TARGET_DIR) as temporary_directory:
        variables_copy = Path(temporary_directory) / "OVMF_VARS.fd"
        shutil.copyfile(variables_template, variables_copy)
        smoke_test(
            timeout,
            firmware_arguments=(
                "-drive",
                f"if=pflash,format=raw,readonly=on,file={firmware}",
                "-drive",
                f"if=pflash,format=raw,file={variables_copy}",
            ),
            additional_expected=(
                expected_madt,
                expected_mcfg,
                expected_pci,
                "timer IRQ path passed: 3 ticks, EOI acknowledged",
                *extra_expected,
            ),
            device_arguments=device_arguments,
            uefi=True,
            cpu_model=cpu_model,
            expect_prompt=expect_prompt,
            kill_on_markers=kill_on_markers,
        )


def acpi_power_smoke_test(timeout: int, operation: str) -> None:
    if operation not in ("shutdown", "reboot"):
        raise BuildError(f"unsupported ACPI power operation: {operation}")
    qemu = require_tool("qemu-system-x86_64")
    if not ISO_PATH.is_file():
        raise BuildError("boot image not found; run 'just image' first")

    firmware, variables_template = find_ovmf_firmware()
    serial_log = TARGET_DIR / f"rustix-acpi-{operation}-serial.log"
    serial_log.parent.mkdir(parents=True, exist_ok=True)
    serial_log.unlink(missing_ok=True)
    serial_path = serial_log.as_posix()
    if "," in serial_path:
        raise BuildError("serial log path must not contain ',': " + serial_path)

    command = [
        qemu,
        "-machine",
        "q35",
        "-m",
        "256M",
        "-cdrom",
        str(ISO_PATH),
        "-boot",
        "d",
        "-display",
        "none",
        "-monitor",
        "none",
        "-serial",
        "file:" + serial_path,
        "-no-reboot",
    ]

    def run_qemu(firmware_arguments: tuple[str, ...]) -> subprocess.CompletedProcess[bytes]:
        return subprocess.run(
            [*command, *firmware_arguments], cwd=ROOT, timeout=timeout, check=False
        )

    try:
        if variables_template is None:
            result = run_qemu(("-bios", str(firmware)))
        else:
            TARGET_DIR.mkdir(parents=True, exist_ok=True)
            with tempfile.TemporaryDirectory(prefix="ovmf-acpi-", dir=TARGET_DIR) as temporary_directory:
                variables_copy = Path(temporary_directory) / "OVMF_VARS.fd"
                shutil.copyfile(variables_template, variables_copy)
                result = run_qemu(
                    (
                        "-drive",
                        f"if=pflash,format=raw,readonly=on,file={firmware}",
                        "-drive",
                        f"if=pflash,format=raw,file={variables_copy}",
                    )
                )
    except subprocess.TimeoutExpired as error:
        output = serial_log.read_text(encoding="latin-1") if serial_log.exists() else ""
        raise BuildError(
            f"QEMU did not exit after the ACPI {operation} request within {timeout}s.\n"
            f"Serial output:\n{output or '<empty>'}"
        ) from error

    output = serial_log.read_text(encoding="latin-1") if serial_log.exists() else ""
    if result.returncode != 0:
        raise BuildError(
            f"QEMU exited with status {result.returncode} during the ACPI {operation} smoke.\n"
            f"Serial output:\n{output or '<empty>'}"
        )

    expected = (
        "Rustix kernel: x86_64 Rust bootstrap",
        "ACPI power controls validated:",
        f"ACPI {operation} probe: requesting",
    )
    missing = [marker for marker in expected if marker not in output]
    if missing:
        raise BuildError(
            f"QEMU exited without completing the ACPI {operation} path; missing serial markers: "
            + ", ".join(repr(marker) for marker in missing)
            + f"\nSerial output:\n{output or '<empty>'}"
        )
    print(f"QEMU ACPI {operation} smoke passed; the guest transition exited QEMU.")
    print(f"Captured serial log: {display_path(serial_log)}")


def acpi_power_smoke_workflow(timeout: int, operation: str) -> None:
    failure: BuildError | OSError | subprocess.SubprocessError | None = None
    try:
        build_kernel((f"probe-acpi-{operation}",), no_default_features=True)
        build_image()
        acpi_power_smoke_test(timeout, operation)
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        failure = error

    try:
        restore_default_image()
    except (BuildError, OSError, subprocess.SubprocessError) as restore_error:
        if failure is not None:
            raise BuildError(
                f"ACPI {operation} smoke failed ({failure}); restoring the default image "
                f"also failed ({restore_error})"
            ) from restore_error
        raise

    if failure is not None:
        raise BuildError(
            f"ACPI {operation} smoke failed; the default release image was restored: {failure}"
        ) from failure
    print(f"Restored the default release kernel and ISO after the ACPI {operation} smoke.")


def input_smoke_test(timeout: int) -> None:
    qemu = require_tool("qemu-system-x86_64")
    if not ISO_PATH.is_file():
        raise BuildError("boot image not found; build the default image first")
    firmware, variables_template = find_ovmf_firmware()
    serial_log = TARGET_DIR / "rustix-qemu-input.log"
    serial_log.parent.mkdir(parents=True, exist_ok=True)
    serial_log.unlink(missing_ok=True)

    # Keep the QMP Unix socket on the host filesystem; WSL /mnt/c does not
    # support AF_UNIX socket paths.
    with tempfile.TemporaryDirectory(prefix="input-smoke-") as temporary_directory:
        temporary = Path(temporary_directory)
        qmp_path = temporary / "qmp.sock"
        with socket.socket() as reservation:
            reservation.bind(("127.0.0.1", 0))
            serial_port = reservation.getsockname()[1]

        firmware_arguments: list[str]
        if variables_template is None:
            firmware_arguments = ["-bios", str(firmware)]
        else:
            variables_copy = temporary / "OVMF_VARS.fd"
            shutil.copyfile(variables_template, variables_copy)
            firmware_arguments = [
                "-drive",
                f"if=pflash,format=raw,readonly=on,file={firmware}",
                "-drive",
                f"if=pflash,format=raw,file={variables_copy}",
            ]

        command = [
            qemu,
            "-machine",
            "q35",
            "-m",
            "256M",
            "-cdrom",
            str(ISO_PATH),
            "-boot",
            "d",
            "-display",
            "none",
            "-monitor",
            "none",
            "-serial",
            f"tcp:127.0.0.1:{serial_port},server=on,wait=off",
            "-qmp",
            f"unix:{qmp_path},server=on,wait=off",
            "-no-reboot",
            "-no-shutdown",
            *firmware_arguments,
        ]
        process = subprocess.Popen(
            command,
            cwd=ROOT,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        serial_connection: socket.socket | None = None
        qmp_connection: socket.socket | None = None
        serial_output = bytearray()
        qmp_buffer = bytearray()

        def connect_until_ready(address: str | tuple[str, int], family: int) -> socket.socket:
            deadline = time.monotonic() + timeout
            while time.monotonic() < deadline:
                if process.poll() is not None:
                    raise BuildError(f"QEMU exited early with status {process.returncode}")
                connection = socket.socket(family, socket.SOCK_STREAM)
                connection.settimeout(0.2)
                try:
                    connection.connect(address)
                    connection.setblocking(False)
                    return connection
                except OSError:
                    connection.close()
                    time.sleep(0.05)
            raise BuildError("timed out connecting to QEMU serial/QMP sockets")

        def read_qmp_message(deadline: float) -> dict[str, object]:
            connection = qmp_connection
            if connection is None:
                raise BuildError("QMP connection is not ready")
            while b"\n" not in qmp_buffer:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise BuildError("timed out waiting for a QMP response")
                ready, _, _ = select.select([connection], [], [], remaining)
                if not ready:
                    raise BuildError("timed out waiting for a QMP response")
                chunk = connection.recv(4096)
                if not chunk:
                    raise BuildError("QEMU closed its QMP connection")
                qmp_buffer.extend(chunk)
            line, _, rest = qmp_buffer.partition(b"\n")
            qmp_buffer[:] = rest
            return json.loads(line)

        def qmp_execute(name: str, arguments: dict[str, object] | None = None) -> object:
            connection = qmp_connection
            if connection is None:
                raise BuildError("QMP connection is not ready")
            request: dict[str, object] = {"execute": name}
            if arguments is not None:
                request["arguments"] = arguments
            connection.sendall(json.dumps(request).encode("ascii") + b"\n")
            deadline = time.monotonic() + 3
            while time.monotonic() < deadline:
                response = read_qmp_message(deadline)
                if "error" in response:
                    raise BuildError(f"QMP {name} failed: {response['error']}")
                if "return" in response:
                    return response["return"]
            raise BuildError(f"timed out executing QMP command {name}")

        def wait_for_serial(marker: str, deadline: float, start_at: int = 0) -> int:
            connection = serial_connection
            if connection is None:
                raise BuildError("serial connection is not ready")
            encoded_marker = marker.encode("latin-1")
            while encoded_marker not in serial_output[start_at:]:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise BuildError(f"timed out waiting for serial marker {marker!r}")
                ready, _, _ = select.select([connection], [], [], min(remaining, 0.25))
                if not ready:
                    if process.poll() is not None:
                        raise BuildError(f"QEMU exited early with status {process.returncode}")
                    continue
                chunk = connection.recv(4096)
                if not chunk:
                    raise BuildError("QEMU closed its serial connection")
                serial_output.extend(chunk)
            return serial_output.index(encoded_marker, start_at) + len(encoded_marker)

        try:
            serial_connection = connect_until_ready(("127.0.0.1", serial_port), socket.AF_INET)
            qmp_connection = connect_until_ready(str(qmp_path), socket.AF_UNIX)
            qmp_connection.setblocking(False)
            greeting = read_qmp_message(time.monotonic() + 3)
            if "QMP" not in greeting:
                raise BuildError("QEMU returned an invalid QMP greeting")
            qmp_execute("qmp_capabilities")

            deadline = time.monotonic() + timeout
            offset = wait_for_serial("root@rustix:/home/rustix# ", deadline)
            serial_connection.sendall(b"help\r")
            offset = wait_for_serial("Crabshell commands:", deadline, offset)
            offset = wait_for_serial("root@rustix:/home/rustix# ", deadline, offset)
            serial_connection.sendall(b"pw")
            offset = wait_for_serial("pw", deadline, offset)
            qmp_execute("human-monitor-command", {"command-line": "sendkey a"})
            offset = wait_for_serial(
                "PS/2 raw scancode IRQ: 0x1e\r\nroot@rustix:/home/rustix# pw",
                deadline,
                offset,
            )
            qmp_execute("human-monitor-command", {"command-line": "sendkey up"})
            offset = wait_for_serial(
                "PS/2 raw scancode IRQ: 0xe0\r\nroot@rustix:/home/rustix# pw",
                deadline,
                offset,
            )
            serial_connection.sendall(b"d\r")
            wait_for_serial("/home/rustix\r\nroot@rustix:/home/rustix# ", deadline, offset)

            output = serial_output.decode("latin-1")
            expected = (
                "timer IRQ path passed: 3 ticks, EOI acknowledged",
                "interrupt-driven input: UART RX ready, PS/2 raw scancodes ready",
                "kernel shell thread runtime: cooperative input wait",
                "kernel heap probe passed: bootstrap exhaustion, frame-backed growth, reuse",
                "Crabshell commands:",
                "PS/2 raw scancode IRQ: 0x1e\r\nroot@rustix:/home/rustix# pw",
                "PS/2 raw scancode IRQ: 0xe0\r\nroot@rustix:/home/rustix# pw",
                "/home/rustix\r\nroot@rustix:/home/rustix# ",
            )
            missing = [marker for marker in expected if marker not in output]
            if missing:
                raise BuildError(
                    "QEMU input smoke missed serial markers: "
                    + ", ".join(repr(marker) for marker in missing)
                )
            print("QEMU UART IRQ, PS/2 IRQ, and scheduler-backed input smoke passed.")
        finally:
            serial_log.write_bytes(serial_output)
            if serial_connection is not None:
                serial_connection.close()
            if qmp_connection is not None:
                qmp_connection.close()
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=3)

    print(f"Captured input serial log: {display_path(serial_log)}")


def fault_smoke_test(kind: str, timeout: int) -> None:
    qemu = require_tool("qemu-system-x86_64")
    if not ISO_PATH.is_file():
        raise BuildError("boot image not found; build the fault-injection image first")

    serial_log = TARGET_DIR / f"rustix-qemu-fault-{kind}.log"
    serial_log.parent.mkdir(parents=True, exist_ok=True)
    serial_log.unlink(missing_ok=True)
    # Absolute path with the same comma guard as smoke_test: a comma in a
    # relative segment would corrupt QEMU's file: device parsing, and a
    # relative path breaks when RUSTIX_TARGET_DIR is outside the repo.
    serial_path = serial_log.as_posix()
    if "," in serial_path:
        raise BuildError("serial log path must not contain ',': " + serial_path)
    serial_device = "file:" + serial_path
    command = [
        qemu,
        "-machine",
        "q35",
        "-m",
        "256M",
        "-cdrom",
        str(ISO_PATH),
        "-boot",
        "d",
        "-display",
        "none",
        "-monitor",
        "none",
        "-serial",
        serial_device,
        "-no-reboot",
        "-no-shutdown",
    ]

    timed_out = False
    try:
        result = subprocess.run(command, cwd=ROOT, timeout=timeout, check=False)
    except subprocess.TimeoutExpired:
        timed_out = True
        result = None

    output = serial_log.read_text(encoding="latin-1") if serial_log.exists() else ""
    if kind == "page-fault":
        expected = (
            "fault injection: triggering page fault at 0x00000000deadbeef",
            "FATAL EXCEPTION: vector 14 (page fault)",
            "page fault address (CR2): 0x00000000deadbeef",
        )
    elif kind == "invalid-opcode":
        expected = (
            "fault injection: triggering invalid opcode with ud2",
            "FATAL EXCEPTION: vector 6 (invalid opcode)",
        )
    elif kind == "general-protection":
        expected = (
            "fault injection: triggering general protection with invalid DS selector",
            "FATAL EXCEPTION: vector 13 (general protection fault)",
        )
    elif kind == "divide-error":
        expected = (
            "fault injection: triggering divide error with a zero divisor",
            "FATAL EXCEPTION: vector 0 (divide error)",
        )
    else:
        raise BuildError(f"unsupported fault-injection test: {kind}")

    missing = [marker for marker in expected if marker not in output]
    if missing:
        raise BuildError(
            f"QEMU did not report the expected {kind} exception; missing serial markers: "
            + ", ".join(repr(marker) for marker in missing)
            + f"\nSerial output:\n{output or '<empty>'}"
        )
    if "root@rustix:/home/rustix# " in output:
        raise BuildError(f"kernel reached the shell after {kind} injection\nSerial output:\n{output}")
    if "fault injection unexpectedly returned" in output:
        raise BuildError(f"{kind} instruction returned instead of faulting\nSerial output:\n{output}")
    if not timed_out:
        status = result.returncode if result is not None else "unknown"
        raise BuildError(
            f"QEMU did not remain halted after {kind} (exit status {status})\n"
            f"Serial output:\n{output}"
        )

    print(f"QEMU {kind} fault-injection test passed (halt observed within {timeout}s).")
    print(f"Captured serial log: {display_path(serial_log)}")


def build_kernel(
    features: tuple[str, ...] = (),
    no_default_features: bool = False,
    *,
    thin_lto: bool = True,
) -> None:
    command = [
        "cargo",
        "build",
        "--locked",
        "--release",
        "--target",
        "x86_64-unknown-none",
    ]
    if thin_lto:
        # Smoke/probe kernels don't need fat LTO or single-CGU codegen; relaxing
        # both cuts each variant build several-fold. Probe variants boot only
        # in their own smoke, so the faster-but-different codegen artifacts are
        # acceptable there. The default image that `just build`/`just image`
        # (and verify-parallel's parent) produce must stay on the release
        # profile exactly, so callers pass thin_lto=False for it.
        command.extend(
            [
                "--config",
                'profile.release.lto="thin"',
                "--config",
                "profile.release.codegen-units=16",
            ]
        )
    if no_default_features:
        command.append("--no-default-features")
    if features:
        command.extend(["--features", ",".join(features)])
    subprocess.run(command, cwd=ROOT, check=True)


def restore_default_image() -> None:
    """Rebuild the default kernel and ISO when a smoke workflow finishes.

    Isolated ``verify-parallel`` workers set ``RUSTIX_SKIP_RESTORE`` because the
    parent already produced the default image and per-worker restores would be
    redundant duplicate builds.
    """
    if os.environ.get("RUSTIX_SKIP_RESTORE") == "1":
        return
    build_kernel()
    build_image()


def frame_smoke_workflow(timeout: int) -> None:
    failure: BuildError | OSError | subprocess.SubprocessError | None = None
    try:
        build_kernel(("probe-hhdm-frame",), no_default_features=True)
        build_image()
        smoke_test(timeout)
        serial_log = TARGET_DIR / "rustix-qemu-serial.log"
        output = serial_log.read_text(encoding="latin-1") if serial_log.exists() else ""
        markers = (
            "HHDM frame probe passed: wrote, read, cleared, and reclaimed one frame",
            "inherited root HHDM probe passed: read 512 entries",
            "candidate inherited-root clone probe passed:",
            "candidate page-table probe passed: mapped, walked, unmapped, and released",
        )
        missing = [marker for marker in markers if marker not in output]
        if missing:
            raise BuildError(
                "QEMU did not report successful HHDM access probes; missing markers: "
                + ", ".join(repr(marker) for marker in missing)
                + f"\nSerial output:\n{output}"
            )
        print("QEMU HHDM, inherited-mapping, cloned-root, and candidate-map probes passed.")
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        failure = error

    try:
        restore_default_image()
    except (BuildError, OSError, subprocess.SubprocessError) as restore_error:
        if failure is not None:
            raise BuildError(
                f"HHDM frame workflow failed ({failure}); restoring the default image "
                f"also failed ({restore_error})"
            ) from restore_error
        raise

    if failure is not None:
        raise BuildError(
            f"HHDM frame workflow failed; the default release image was restored: {failure}"
        ) from failure
    print("Restored the default release kernel and ISO after the HHDM frame probe.")


def storage_smoke_workflow(timeout: int, *, writable: bool = False) -> None:
    failure: BuildError | OSError | subprocess.SubprocessError | None = None
    try:
        feature = "probe-storage-write" if writable else "probe-storage"
        build_kernel((feature,), no_default_features=True)
        build_image()
        disk_image = TARGET_DIR / "rustix-rofs-smoke.img"
        build_rofs_image(disk_image)
        readonly_option = "" if writable else ",readonly=on"
        device_arguments = (
            "-drive",
            f"file={disk_image},format=raw,if=none,id=rustix-disk{readonly_option}",
            "-device",
            "virtio-blk-pci,drive=rustix-disk,disable-modern=on,queue-size=8",
        )
        expected = (
            "M5a storage error path passed: unsupported request returned device failure",
            "M5a storage timeout path passed: reset confirmed before DMA frame reclaim",
            "M5a storage smoke passed: virtio-blk DMA, ROFS mount, /docs/note lookup/read, device error, timeout reset, and frame reclaim",
        )
        if writable:
            expected += ("M5b storage write/flush probe passed: sector 7 read back after flush",)
        else:
            expected += ("M5a storage write protection passed: read-only device rejected writes",)
        uefi_smoke_test(timeout, expected, device_arguments)
        if writable:
            with disk_image.open("rb") as image:
                image.seek(7 * 512)
                if image.read(512) != bytes([0x5A]) * 512:
                    raise BuildError("sector 7 did not persist the expected write")
            print("M5b write/flush smoke confirmed sector 7 in the image after QEMU stopped.")
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        failure = error

    try:
        restore_default_image()
    except (BuildError, OSError, subprocess.SubprocessError) as restore_error:
        if failure is not None:
            raise BuildError(
                f"storage smoke failed ({failure}); restoring the default image also failed ({restore_error})"
            ) from restore_error
        raise

    if failure is not None:
        raise BuildError(
            f"storage smoke failed; the default release image was restored: {failure}"
        ) from failure
    print("Restored the default release kernel and ISO after the storage smoke.")


def rwfs_storage_smoke_workflow(timeout: int) -> None:
    failure: BuildError | OSError | subprocess.SubprocessError | None = None
    disk_image = TARGET_DIR / "rustix-rwfs-smoke.img"
    expected_contents = b"new credential data"
    try:
        disk_image.unlink(missing_ok=True)
        build_rwfs_image(disk_image)
        device_arguments = rwfs_device_arguments(disk_image)
        build_kernel(("probe-storage-rwfs-prepare",), no_default_features=True)
        build_image()
        uefi_smoke_test(
            timeout,
            ("M5b RWFS prepare passed: committed /etc/shadow generation 4",),
            device_arguments,
        )

        with disk_image.open("rb") as image:
            image.seek(0)
            if image.read(8) != b"RUSTIXW1":
                raise BuildError("the first RWFS boot did not persist a committed root record")

        build_kernel(("probe-storage-rwfs-verify",), no_default_features=True)
        build_image()
        uefi_smoke_test(
            timeout,
            ("M5b RWFS reboot/remount verified: /etc/shadow generation 4",),
            device_arguments,
        )
        with disk_image.open("rb") as image:
            image.seek(RWFS_POWER_CUT_PRIOR_SHADOW_DATA_LBA * 512)
            expected_sector = expected_contents + bytes(512 - len(expected_contents))
            if image.read(512) != expected_sector:
                raise BuildError("the replaced /etc/shadow data extent did not persist after reboot")
        print("M5b RWFS QEMU two-boot remount and raw-image persistence checks passed.")
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        failure = error

    try:
        restore_default_image()
    except (BuildError, OSError, subprocess.SubprocessError) as restore_error:
        if failure is not None:
            raise BuildError(
                f"RWFS storage smoke failed ({failure}); restoring the default image also failed ({restore_error})"
            ) from restore_error
        raise

    if failure is not None:
        raise BuildError(
            f"RWFS storage smoke failed; the default release image was restored: {failure}"
        ) from failure
    print("Restored the default release kernel and ISO after the RWFS smoke.")


def rwfs_power_loss_smoke_workflow(timeout: int) -> None:
    failure: BuildError | OSError | subprocess.SubprocessError | None = None
    disk_image = TARGET_DIR / "rustix-rwfs-powercut-smoke.img"
    expected_contents = b"new credential data"
    try:
        disk_image.unlink(missing_ok=True)
        build_rwfs_image(disk_image)
        device_arguments = rwfs_device_arguments(disk_image)

        build_kernel(("probe-storage-rwfs-prepare",), no_default_features=True)
        build_image()
        uefi_smoke_test(
            timeout,
            ("M5b RWFS prepare passed: committed /etc/shadow generation 4",),
            device_arguments,
        )

        build_kernel(("probe-storage-rwfs-powercut",), no_default_features=True)
        build_image()
        uefi_smoke_test(
            timeout,
            ("M7 RWFS power-cut point reached: new root record write is not issued",),
            device_arguments,
            expect_prompt=False,
            kill_on_markers=True,
        )

        build_kernel(("probe-storage-rwfs-verify",), no_default_features=True)
        build_image()
        uefi_smoke_test(
            timeout,
            ("M5b RWFS reboot/remount verified: /etc/shadow generation 4",),
            device_arguments,
        )
        with disk_image.open("rb") as image:
            image.seek(RWFS_POWER_CUT_PRIOR_SHADOW_DATA_LBA * 512)
            expected_sector = expected_contents + bytes(512 - len(expected_contents))
            if image.read(512) != expected_sector:
                raise BuildError("the prior /etc/shadow data extent changed during the interrupted replacement")
        print("M7 RWFS abrupt QEMU interruption recovered the old committed generation and contents.")
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        failure = error

    try:
        restore_default_image()
    except (BuildError, OSError, subprocess.SubprocessError) as restore_error:
        if failure is not None:
            raise BuildError(
                f"RWFS power-loss smoke failed ({failure}); restoring the default image also failed ({restore_error})"
            ) from restore_error
        raise

    if failure is not None:
        raise BuildError(
            f"RWFS power-loss smoke failed; the default release image was restored: {failure}"
        ) from failure
    print("Restored the default release kernel and ISO after the RWFS power-loss smoke.")


def run_qemu_persistent_shell(
    disk_image: Path,
    firmware: Path,
    variables_template: Path | None,
    commands: tuple[tuple[str, str | None], ...],
    timeout: int,
    *,
    interrupt_command: str | None = None,
    interrupt_ready_marker: str | None = None,
    login_credentials: tuple[str, str] | None = None,
    cpu_max: bool = False,
) -> str:
    if not ISO_PATH.is_file():
        raise BuildError("boot image not found for the persistent shell smoke")
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as reservation:
        reservation.bind(("127.0.0.1", 0))
        port = reservation.getsockname()[1]

    command = [require_tool("qemu-system-x86_64"), "-machine", "q35", "-m", "256M"]
    if cpu_max:
        command.extend(("-cpu", "max"))
    command.extend(
        (
            "-cdrom",
            str(ISO_PATH),
            "-boot",
            "d",
            "-display",
            "none",
            "-monitor",
            "none",
            "-chardev",
            f"socket,id=serial0,host=127.0.0.1,port={port},server=on,wait=off",
            "-serial",
            "chardev:serial0",
            "-no-reboot",
            "-no-shutdown",
            *rwfs_device_arguments(disk_image),
        )
    )

    def run_with_firmware(arguments: tuple[str, ...]) -> str:
        process = subprocess.Popen(
            [*command, *arguments], cwd=ROOT, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
        )
        connection: socket.socket | None = None
        output = bytearray()
        search_offset = 0
        try:
            connect_deadline = time.monotonic() + timeout
            while time.monotonic() < connect_deadline:
                if process.poll() is not None:
                    raise BuildError(f"QEMU exited before opening its serial socket ({process.returncode})")
                try:
                    connection = socket.create_connection(("127.0.0.1", port), timeout=0.25)
                    break
                except OSError:
                    time.sleep(0.05)
            if connection is None:
                raise BuildError(f"QEMU serial socket was not available within {timeout}s")
            connection.settimeout(0.1)

            def wait_for(marker: str) -> None:
                nonlocal search_offset
                deadline = time.monotonic() + timeout
                encoded = marker.encode("ascii")
                match = output.find(encoded, search_offset)
                while match < 0 and time.monotonic() < deadline:
                    if process.poll() is not None:
                        raise BuildError(
                            f"QEMU exited while waiting for {marker!r} ({process.returncode})"
                        )
                    try:
                        chunk = connection.recv(4096)
                    except TimeoutError:
                        continue
                    if not chunk:
                        time.sleep(0.05)
                        continue
                    output.extend(chunk)
                    match = output.find(encoded, search_offset)
                if match < 0:
                    raise BuildError(
                        f"QEMU serial output missed {marker!r}:\n{output.decode('latin-1')}"
                    )
                search_offset = match + len(encoded)

            if login_credentials is None:
                prompt = "root@rustix:/home/rustix# "
            else:
                wait_for("rustix-init: account password set for rustix")
                wait_for("rustix login: ")
                connection.sendall(login_credentials[0].encode("ascii") + b"\r")
                wait_for("Password: ")
                connection.sendall(login_credentials[1].encode("ascii") + b"\r")
                wait_for("login: verified uid 1000")
                prompt = "rustix@rustix:/home/rustix# "
            wait_for(prompt)
            decoded = output.decode("latin-1")
            expected_boot_markers = ["RWFS mounted: generation"]
            if login_credentials is None:
                expected_boot_markers.append(
                    "crabshell: ready (standard paths are persistent RWFS; ramfs uses volatile RAM)"
                )
            else:
                expected_boot_markers.append("login: shadow read denied for uid 1000")
            for marker in expected_boot_markers:
                if marker not in decoded:
                    raise BuildError(f"normal boot missed {marker!r}:\n{decoded}")
            for line, expected in commands:
                connection.sendall(line.encode("ascii") + b"\r")
                wait_for(line)
                if line == interrupt_command:
                    if interrupt_ready_marker is None:
                        raise BuildError("Ctrl+C smoke command requires a foreground readiness marker")
                    wait_for(interrupt_ready_marker)
                    connection.sendall(b"\x03")
                    wait_for("^C")
                if expected is not None:
                    wait_for(expected)
                wait_for(prompt)
            return output.decode("latin-1")
        finally:
            if connection is not None:
                connection.close()
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=3)

    if variables_template is None:
        return run_with_firmware(("-bios", str(firmware)))
    TARGET_DIR.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="ovmf-rwfs-shell-", dir=TARGET_DIR) as directory:
        variables_copy = Path(directory) / "OVMF_VARS.fd"
        shutil.copyfile(variables_template, variables_copy)
        return run_with_firmware(
            (
                "-drive",
                f"if=pflash,format=raw,readonly=on,file={firmware}",
                "-drive",
                f"if=pflash,format=raw,file={variables_copy}",
            )
        )


def rwfs_boot_smoke_workflow(timeout: int) -> None:
    failure: BuildError | OSError | subprocess.SubprocessError | None = None
    disk_image = TARGET_DIR / "rustix-rwfs-boot-smoke.img"
    try:
        disk_image.unlink(missing_ok=True)
        build_rwfs_image(disk_image)
        device_arguments = rwfs_device_arguments(disk_image)
        build_kernel(("probe-storage-rwfs-format",), no_default_features=True)
        build_image()
        uefi_smoke_test(
            timeout,
            ("RWFS provision passed: newly created blank QEMU disk formatted",),
            device_arguments,
        )

        build_kernel(("qemu-storage",))
        build_image()
        firmware, variables_template = find_ovmf_firmware()
        first_boot = run_qemu_persistent_shell(
            disk_image,
            firmware,
            variables_template,
            (
                ("write reboot-note.txt persistent-through-cold-restart", "(persistent file written)"),
                ("cat reboot-note.txt", "\r\npersistent-through-cold-restart\r\n"),
                ("pwd", "/home/rustix\r\n"),
                # The explicit ramfs namespace is the volatile backend: the
                # file exists this boot, and must be gone after the restart
                # below (contrast with the RWFS note above).
                ("ramfs write volatile-note.txt gone-after-restart", "(ramfs file written)"),
                ("ramfs cat volatile-note.txt", "gone-after-restart"),
            ),
            timeout,
        )
        second_boot = run_qemu_persistent_shell(
            disk_image,
            firmware,
            variables_template,
            (
                ("ramfs cat volatile-note.txt", "crabshell: path not found"),
                ("cat reboot-note.txt", "\r\npersistent-through-cold-restart\r\n"),
            ),
            timeout,
        )

        def mounted_generation(output: str) -> int | None:
            marker = "RWFS mounted: generation "
            start = output.find(marker)
            if start < 0:
                return None
            digits = ""
            for char in output[start + len(marker):]:
                if not char.isdigit():
                    break
                digits += char
            return int(digits) if digits else None

        # Exact generation numbers are no longer asserted: the init
        # filesystem round also commits to this volume during normal boot
        # now, so generations advance by more than the shell's own writes.
        first_generation = mounted_generation(first_boot)
        second_generation = mounted_generation(second_boot)
        if first_generation is None or second_generation is None:
            raise BuildError("normal boots did not report a mounted RWFS generation")
        if second_generation <= first_generation:
            raise BuildError("normal boot did not remount a newer RWFS generation after the shell write")
        print("Normal Crabshell ordinary-path write/read survived a cold QEMU process restart and RWFS remount, while ramfs contents did not.")
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        failure = error

    try:
        restore_default_image()
    except (BuildError, OSError, subprocess.SubprocessError) as restore_error:
        if failure is not None:
            raise BuildError(
                f"normal-boot RWFS smoke failed ({failure}); restoring the default image also failed ({restore_error})"
            ) from restore_error
        raise

    if failure is not None:
        raise BuildError(
            f"normal-boot RWFS smoke failed; the default release image was restored: {failure}"
        ) from failure
    print("Restored the default release kernel and ISO after the normal-boot RWFS smoke.")


def shell_pipeline_smoke_workflow(timeout: int) -> None:
    """Exercise userspace pipelines, redirection, foreground Ctrl+C, and recovery."""
    failure: BuildError | OSError | subprocess.SubprocessError | None = None
    disk_image = TARGET_DIR / "rustix-shell-pipeline-smoke.img"
    try:
        disk_image.unlink(missing_ok=True)
        build_rwfs_image(disk_image)
        device_arguments = rwfs_device_arguments(disk_image)
        build_kernel(("probe-storage-rwfs-format",), no_default_features=True)
        build_image()
        uefi_smoke_test(
            timeout,
            ("RWFS provision passed: newly created blank QEMU disk formatted",),
            device_arguments,
        )

        build_kernel(("probe-login", "qemu-storage"))
        build_image()
        firmware, variables_template = find_ovmf_firmware()
        output = run_qemu_persistent_shell(
            disk_image,
            firmware,
            variables_template,
            (
                ("echo M7_PIPELINE_PROOF | cat -", "M7_PIPELINE_PROOF"),
                ("echo M7_REDIRECTION_PROOF > m7-pipeline.txt", None),
                ("cat m7-pipeline.txt", "M7_REDIRECTION_PROOF"),
                ("echo M7_APPEND_PROOF >> m7-pipeline.txt", None),
                (
                    "cat m7-pipeline.txt",
                    "M7_REDIRECTION_PROOF\nM7_APPEND_PROOF",
                ),
                ("stat /usr/bin/editt", "size:"),
                (
                    "cat - < /usr/bin/editt | cat - > m7-pipeline-large.txt",
                    None,
                ),
                (
                    "sha256sum /usr/bin/editt m7-pipeline-large.txt",
                    "m7-pipeline-large.txt",
                ),
                (
                    "cat /usr/bin/editt | true",
                    "cat: /usr/bin/editt: broken pipe",
                ),
                ("sleep --verbose 30", "rustix-shell: sleep exited 130"),
                ("pwd", "\n/home/rustix\n"),
            ),
            timeout,
            interrupt_command="sleep --verbose 30",
            interrupt_ready_marker="sleep: started",
            login_credentials=("rustix", "rustix-dev"),
            cpu_max=True,
        )
        size_label = "size: "
        size_start = output.find(size_label)
        size_end = output.find(" bytes", size_start)
        if size_start < 0 or size_end < 0:
            raise BuildError("the large pipeline fixture did not report its file size")
        try:
            source_size = int(output[size_start + len(size_label):size_end])
        except ValueError as error:
            raise BuildError("the large pipeline fixture reported an invalid file size") from error
        if source_size <= 4096:
            raise BuildError(f"the large pipeline fixture is only {source_size} bytes, not larger than pipe capacity")

        hashes: dict[str, str] = {}
        for line in output.splitlines():
            for path in ("/usr/bin/editt", "m7-pipeline-large.txt"):
                suffix = f"  {path}"
                if line.endswith(suffix):
                    digest = line[:-len(suffix)]
                    if len(digest) == 64 and all(char in "0123456789abcdef" for char in digest):
                        hashes[path] = digest
        source_hash = hashes.get("/usr/bin/editt")
        copy_hash = hashes.get("m7-pipeline-large.txt")
        if source_hash is None or copy_hash is None or source_hash != copy_hash:
            raise BuildError(
                f"large pipeline output checksum mismatch: {hashes!r}\nSerial transcript:\n{output}"
            )
        if "rustix-shell: sleep exited 130" not in output:
            raise BuildError("foreground Ctrl+C did not report the sleep child's status 130")
        if "adopted orphan process resources reclaimed: pid=" not in output:
            raise BuildError("the smoke did not observe supervisor cleanup of the adopted orphan")
        unexpected_shell_output = [
            line
            for line in output.splitlines()
            if line.startswith("rustix-shell:") and line != "rustix-shell: sleep exited 130"
        ]
        unexpected_cat_output = [
            line
            for line in output.splitlines()
            if line.startswith("cat:") and line != "cat: /usr/bin/editt: broken pipe"
        ]
        unexpected_shell_output.extend(unexpected_cat_output)
        if unexpected_shell_output:
            raise BuildError(
                "userspace pipeline or redirection reported an error:\n"
                + "\n".join(unexpected_shell_output)
                + "\nSerial transcript:\n"
                + output
            )
        print("QEMU userspace pipeline, redirection, foreground Ctrl+C, child status, and shell recovery smoke passed.")
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        failure = error

    try:
        restore_default_image()
    except (BuildError, OSError, subprocess.SubprocessError) as restore_error:
        if failure is not None:
            raise BuildError(
                f"userspace shell pipeline smoke failed ({failure}); restoring the default image also failed ({restore_error})"
            ) from restore_error
        raise

    if failure is not None:
        raise BuildError(
            f"userspace shell pipeline smoke failed; the default release image was restored: {failure}"
        ) from failure
    print("Restored the default release kernel and ISO after the userspace shell pipeline smoke.")


def random_smoke_workflow(timeout: int) -> None:
    failure: BuildError | OSError | subprocess.SubprocessError | None = None
    try:
        build_kernel(("probe-csprng",), no_default_features=True)
        build_image()
        smoke_test(
            timeout,
            additional_expected=(
                "CSPRNG initialized: ChaCha20 seeded from RDSEED",
                "CSPRNG probe passed: generated 32 bytes",
            ),
            device_arguments=("-cpu", "max"),
        )
        print("QEMU RDSEED-backed CSPRNG smoke passed.")
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        failure = error

    try:
        restore_default_image()
    except (BuildError, OSError, subprocess.SubprocessError) as restore_error:
        if failure is not None:
            raise BuildError(
                f"CSPRNG smoke failed ({failure}); restoring the default image also failed ({restore_error})"
            ) from restore_error
        raise

    if failure is not None:
        raise BuildError(
            f"CSPRNG smoke failed; the default release image was restored: {failure}"
        ) from failure
    print("Restored the default release kernel and ISO after the CSPRNG smoke.")


def process_smoke_workflow(timeout: int) -> None:
    failure: BuildError | OSError | subprocess.SubprocessError | None = None
    try:
        build_kernel(("probe-user-process",))
        build_image()
        smoke_test(timeout)
        serial_log = TARGET_DIR / "rustix-qemu-serial.log"
        output = serial_log.read_text(encoding="latin-1") if serial_log.exists() else ""
        markers = (
            "bundled init ELF validated:",
            "Ring 3 entry stack validated: pid=1,",
            "rustix-init: hello from ring 3",
            "rustix-init: invalid user buffer returned EFAULT",
            "rustix-init: spawn copied user ELF and enforced task capacity",
            "rustix-child: real child entered ring 3 with zeroed two-page stack and is exiting",
            "rustix-init: blocking wait copied child status 7 after EFAULT retry",
            "rustix-init: heap Vec and Box round-trip ok",
            "rustix-init: multi-page mmap zero/write/unmap ok",
            "rustix-spawner: nested spawn/wait reuse passed five rounds",
            "rustix-spawner: leaving one orphan for kernel reap",
            "rustix-init: nested spawn and slot reuse verified",
            "adopted orphan process resources reclaimed: pid=",
            "rustix-exec: pre-exec image running",
            "rustix-exec: failed exec left original image usable",
            "rustix-exec: replacement image entered ring 3 with zeroed stack",
            "rustix-init: exec replacement and old-image reclamation verified",
            "rustix-hello: standalone SDK application entered ring 3",
            "rustix-hello: SDK print, allocator, and ABI checks passed",
            "rustix-init: standalone SDK sample spawned, waited, and reaped",
            "rustix-init: SDK filesystem launch skipped (no persistent volume)",
            "init process exited with status 42 and was reaped by kernel wait",
            "Ring 3 init passed: write/EFAULT/blocking child wait/exit syscalls, kernel wait, and process-root teardown",
        )
        missing = [marker for marker in markers if marker not in output]
        if missing:
            raise BuildError(
                "QEMU did not report successful process-root validation; missing serial markers: "
                + ", ".join(repr(marker) for marker in missing)
                + f"\nSerial output:\n{output}"
            )
        child_marker = "rustix-child: real child entered ring 3 with zeroed two-page stack and is exiting"
        # Three init children + five spawner reuse rounds + one orphan.
        if output.count(child_marker) != 9:
            raise BuildError(
                "QEMU did not execute all nine spawned children with two-page stacks"
                + f"\nSerial output:\n{output}"
            )
        reclaimed_marker = "spawned process root reclaimed after wait: pid="
        # Three init children + five spawner rounds + the spawner itself + the
        # exec tester + the standalone SDK sample; the orphan is reaped by the
        # kernel supervisor after the runtime drains, not through a user wait.
        if output.count(reclaimed_marker) != 11:
            raise BuildError(
                "QEMU did not reclaim all eleven waited child roots as their waits succeeded"
                + f"\nSerial output:\n{output}"
            )
        print("QEMU Ring 3 init spawn-capacity, nested spawn, slot reuse, exec, wait/reap, and root reclamation passed.")
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        failure = error

    try:
        restore_default_image()
    except (BuildError, OSError, subprocess.SubprocessError) as restore_error:
        if failure is not None:
            raise BuildError(
                f"process-root workflow failed ({failure}); restoring the default image "
                f"also failed ({restore_error})"
            ) from restore_error
        raise

    if failure is not None:
        raise BuildError(
            f"process-root workflow failed; the default release image was restored: {failure}"
        ) from failure
    print("Restored the default release kernel and ISO after the Ring 3 init test.")


def rustz_smoke_workflow(timeout: int) -> None:
    """Boot an opt-in init build that runs rustz-compiled samples and then runs
    the Rustix-targeted rustz compiler itself on Rustix against a disposable
    RWFS volume, executing the ELF it produces."""
    failure: BuildError | OSError | subprocess.SubprocessError | None = None
    disk_image = TARGET_DIR / "rustix-rustz-smoke.img"
    try:
        disk_image.unlink(missing_ok=True)
        build_rwfs_image(disk_image, sector_count=8192)
        device_arguments = rwfs_device_arguments(disk_image)
        # Provision the disposable root volume first (same pattern as
        # sdk-fs-smoke/diskutil-smoke).
        build_kernel(("probe-storage-rwfs-format",), no_default_features=True)
        build_image()
        uefi_smoke_test(
            timeout,
            ("RWFS provision passed: newly created blank QEMU disk formatted",),
            device_arguments=device_arguments,
        )

        build_kernel(("qemu-storage", "probe-rustz"))
        build_image()
        uefi_smoke_test(
            timeout,
            (
                "rustz: hello from ring 3",
                "rustz: static mut str ok",
                "rustz: structs ok",
                "rustz: match ok",
                "rustz: enum str ok",
                "rustz: struct abi ok",
                "rustz: nested patterns and if let ok",
                "rustz: array str ok",
                "rustz: arrays ok",
                "rustz: refs and slices ok",
                "rustz: number=12345",
                "rustz: negative=-42",
                "rustz: min=-9223372036854775808",
                "rustz: zero=0",
                "rustz: loops and formatting ok",
                "rustz: modules ok",
                "rustz: generics ok",
                "rustz: external module ok",
                "rustz: aggregate consts and array patterns ok",
                "rustz: traits and methods ok",
                "rustz: Self, defaults, and associated functions ok",
                "rustz: format=-42 hex=ff upper=FF bin=101 oct=10 bool=true text=ok",
                "rustz: narrow=ff wide=ffffffffffffffff braces={} ok",
                "rustz: format intrinsic ok",
                "rustz: generic impls ok",
                "rustz: trait objects ok",
                "rustz: subset checks passed",
                "rustix-init: rustz-compiled sample spawned, waited, and exited 42",
                "rustix-init: rustz bounds-check sample trapped with status 134",
                "/rustz/input.rs -> /rustz/output",
                "rustz on rustix: compiled on rustix",
                "rustz on rustix: format=42 hex=ff",
                "rustix-init: rustz compiled and ran a program on rustix (exit 42)",
                "error: expected `i64`, found `bool`",
                " --> /rustz/bad.rs:2:17",
                "rustix-init: rustz rejected an invalid program on rustix (exit 1)",
                "Ring 3 init passed: write/EFAULT/blocking child wait/exit syscalls, kernel wait, and process-root teardown",
            ),
            device_arguments=device_arguments,
        )
        serial_log = TARGET_DIR / "rustix-qemu-serial.log"
        output = serial_log.read_text(encoding="latin-1") if serial_log.exists() else ""
        if "rustz: bounds sample did not trap" in output:
            raise BuildError(
                "the out-of-bounds rustz sample reached its success path instead of trapping"
            )
        print("QEMU rustz-compiled Ring 3 sample and on-Rustix compiler run passed.")
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        failure = error

    try:
        restore_default_image()
    except (BuildError, OSError, subprocess.SubprocessError) as restore_error:
        if failure is not None:
            raise BuildError(
                f"rustz sample workflow failed ({failure}); restoring the default image "
                f"also failed ({restore_error})"
            ) from restore_error
        raise

    if failure is not None:
        raise BuildError(
            f"rustz sample workflow failed; the default release image was restored: {failure}"
        ) from failure
    print("Restored the default release kernel and ISO after the rustz sample test.")


def sdk_fs_smoke_workflow(timeout: int) -> None:
    """ABI v1.2 filesystem launch: init writes the SDK sample to RWFS with
    open/write and spawns it by path on the first boot; a second boot against
    the same volume spawns the persisted file directly."""
    failure: BuildError | OSError | subprocess.SubprocessError | None = None
    disk_image = TARGET_DIR / "rustix-sdk-fs-smoke.img"
    try:
        disk_image.unlink(missing_ok=True)
        # Chunked writes on append-only RWFS consume sectors quadratically;
        # the small default volume fills before the shell install lands.
        build_rwfs_image(disk_image, sector_count=8192)
        device_arguments = rwfs_device_arguments(disk_image)
        build_kernel(("probe-storage-rwfs-format",), no_default_features=True)
        build_image()
        uefi_smoke_test(
            timeout,
            ("RWFS provision passed: newly created blank QEMU disk formatted",),
            device_arguments,
        )

        # Normal userspace boot with the account/sudo integration probe enabled
        # only for this disposable QEMU storage smoke.
        build_kernel(("qemu-storage", "probe-account-sudo"))
        build_image()
        uefi_smoke_test(
            timeout,
            (
                "rustix-init: SDK sample written to persistent storage via open/write",
                "rustix-hello: argv1=from-path",
                "rustix-hello: env HELLO_FS=1",
                "rustix-init: SDK sample spawned by path with argv from persistent storage",
                "rustix-init: SDK sample launched by executable search",
                "rustix-hello: argv1=via-exec",
                "rustix-init: SDK sample exec-by-path replacement verified",
                "rustix-init: chdir/getcwd and relative open verified",
                "rustix-init: userctl created account alice",
                "rustix-hello-sudo: wrong password denied",
                "rustix-hello: argv1=via-sudo",
                "rustix-init: sudo exec verified",
                "rustix-init: sudo audit log verified",
                "rustix-init: pipe data path verified",
                "rustix-init: signal delivery verified",
                "Ring 3 init passed: write/EFAULT/blocking child wait/exit syscalls, kernel wait, and process-root teardown",
                "normal-boot userspace passed: init ran, exited, and was reaped before the shell",
            ),
            device_arguments,
            cpu_model="max",
        )
        build_kernel(("qemu-storage", "probe-account-sudo"))
        build_image()
        uefi_smoke_test(
            timeout,
            (
                "rustix-init: SDK sample spawned by path from existing persistent file",
                "rustix-hello: argv1=from-path",
                "rustix-init: SDK sample launched by executable search",
                "rustix-init: SDK sample exec-by-path replacement verified",
                "rustix-init: chdir/getcwd and relative open verified",
                "rustix-init: userctl created account alice",
                "rustix-init: sudo exec verified",
                "rustix-init: sudo audit log verified",
                "rustix-init: pipe data path verified",
                "rustix-init: signal delivery verified",
                "Ring 3 init passed: write/EFAULT/blocking child wait/exit syscalls, kernel wait, and process-root teardown",
                "normal-boot userspace passed: init ran, exited, and was reaped before the shell",
            ),
            device_arguments,
            cpu_model="max",
        )
        print("QEMU SDK filesystem launch (open/write, spawn by path, cold-restart persistence) passed.")
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        failure = error

    try:
        restore_default_image()
    except (BuildError, OSError, subprocess.SubprocessError) as restore_error:
        if failure is not None:
            raise BuildError(
                f"SDK filesystem-launch workflow failed ({failure}); restoring the default image "
                f"also failed ({restore_error})"
            ) from restore_error
        raise

    if failure is not None:
        raise BuildError(
            f"SDK filesystem-launch workflow failed; the default release image was restored: {failure}"
        ) from failure
    print("Restored the default release kernel and ISO after the SDK filesystem-launch test.")


def reserve_socket_port() -> int:
    """Reserve a loopback TCP port for QEMU's serial socket server.

    The reservation socket is closed before QEMU binds the port, exactly
    as the inline blocks this replaces did (TCP reservation is kept as-is;
    a Unix-socket serial is out of scope without QEMU validation).
    """
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as reservation:
        reservation.bind(("127.0.0.1", 0))
        return reservation.getsockname()[1]


def socket_serial_arguments(port: int) -> tuple[str, ...]:
    return (
        "-chardev",
        f"socket,id=serial0,host=127.0.0.1,port={port},server=on,wait=off",
        "-serial",
        "chardev:serial0",
    )


def socket_serial_qemu_command(
    qemu: str,
    port: int,
    firmware_arguments: tuple[str, ...],
    device_arguments: tuple[str, ...] = (),
    *,
    cpu_max: bool = False,
    no_reboot_no_shutdown: bool = True,
) -> list[str]:
    """QEMU argv for the serial-socket workflows, in the former inline order."""
    command = [qemu, "-machine", "q35", "-m", "256M"]
    if cpu_max:
        # RDSEED for the kernel CSPRNG: set_password fails closed without
        # entropy, as random-smoke already requires.
        command.extend(["-cpu", "max"])
    command.extend(
        [
            "-cdrom",
            str(ISO_PATH),
            "-boot",
            "d",
            "-display",
            "none",
            "-monitor",
            "none",
            *socket_serial_arguments(port),
        ]
    )
    if no_reboot_no_shutdown:
        command.extend(["-no-reboot", "-no-shutdown"])
    command.extend(device_arguments)
    command.extend(firmware_arguments)
    return command


class SerialSession:
    """One QEMU process's serial socket: connect poll, cursor waits, cleanup.

    `wait_for` advances `search_offset` past each matched marker; the
    login/power/login-delay workflows already behaved this way, and fd0
    previously rescanned from offset 0 (which could stale-match an
    earlier marker). `deadline` is the absolute session deadline the
    former inline loops shared between connecting and every wait.
    """

    def __init__(self, process: subprocess.Popen[bytes], deadline: float) -> None:
        self.process = process
        self.deadline = deadline
        self.connection: socket.socket | None = None
        self.output = bytearray()
        self.search_offset = 0

    def connect(self, port: int) -> None:
        while self.connection is None:
            if self.process.poll() is not None:
                raise BuildError(f"QEMU exited early with status {self.process.returncode}")
            try:
                self.connection = socket.create_connection(("127.0.0.1", port), timeout=0.25)
            except OSError:
                if time.monotonic() >= self.deadline:
                    raise BuildError("timed out connecting to the QEMU serial socket")
                time.sleep(0.05)
        assert self.connection is not None
        self.connection.settimeout(0.1)

    def wait_for(self, marker: str) -> None:
        assert self.connection is not None
        encoded = marker.encode("latin-1")
        while True:
            found = self.output.find(encoded, self.search_offset)
            if found >= 0:
                self.search_offset = found + len(encoded)
                return
            if self.process.poll() is not None:
                raise BuildError(
                    f"QEMU exited while waiting for {marker!r} ({self.process.returncode}):\n"
                    + self.output.decode("latin-1")
                )
            if time.monotonic() >= self.deadline:
                raise BuildError(
                    f"timed out waiting for {marker!r}:\n" + self.output.decode("latin-1")
                )
            try:
                chunk = self.connection.recv(4096)
            except TimeoutError:
                continue
            if chunk:
                self.output.extend(chunk)

    def send_line(self, line: str) -> None:
        assert self.connection is not None
        self.connection.sendall(line.encode("ascii") + b"\r")

    def finish(self, log_path: Path) -> None:
        """Former inline `finally` cleanup: close, terminate, write the log."""
        if self.connection is not None:
            self.connection.close()
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(timeout=3)
        log_path.write_bytes(bytes(self.output))


def run_with_ovmf_firmware(
    firmware: Path,
    variables_template: Path | None,
    prefix: str,
    run: Callable[[tuple[str, ...]], None],
) -> None:
    """Run `run` with `-bios` firmware, or a writable OVMF vars copy."""
    if variables_template is None:
        run(("-bios", str(firmware)))
        return
    TARGET_DIR.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=prefix, dir=TARGET_DIR) as directory:
        variables_copy = Path(directory) / "OVMF_VARS.fd"
        shutil.copyfile(variables_template, variables_copy)
        run(
            (
                "-drive",
                f"if=pflash,format=raw,readonly=on,file={firmware}",
                "-drive",
                f"if=pflash,format=raw,file={variables_copy}",
            )
        )


def fd0_smoke_workflow(timeout: int) -> None:
    """Descriptor 0 terminal input: the probe-fd0-input init variant reads
    one line from fd0 and echoes it; this workflow supplies the line over
    the serial socket once init announces it is reading."""
    failure: BuildError | OSError | subprocess.SubprocessError | None = None
    try:
        build_kernel(("probe-fd0-input",))
        build_image()
        qemu = require_tool("qemu-system-x86_64")
        port = reserve_socket_port()
        command = socket_serial_qemu_command(qemu, port, ())
        process = subprocess.Popen(command, cwd=ROOT, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        session = SerialSession(process, time.monotonic() + timeout)
        try:
            session.connect(port)
            connection = session.connection
            wait_for = session.wait_for

            wait_for("rustix-init: reading terminal input on descriptor 0")
            assert connection is not None
            connection.sendall(b"hello-fd0\r")
            wait_for("rustix-init: fd0 read: hello-fd0")
            wait_for("normal-boot userspace passed: init ran, exited, and was reaped before the shell")
            wait_for("root@rustix:/home/rustix# ")
            print("QEMU descriptor-0 terminal input read passed.")
        finally:
            session.finish(TARGET_DIR / "rustix-fd0-serial.log")
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        failure = error

    try:
        restore_default_image()
    except (BuildError, OSError, subprocess.SubprocessError) as restore_error:
        if failure is not None:
            raise BuildError(
                f"descriptor-0 workflow failed ({failure}); restoring the default image "
                f"also failed ({restore_error})"
            ) from restore_error
        raise

    if failure is not None:
        raise BuildError(
            f"descriptor-0 workflow failed; the default release image was restored: {failure}"
        ) from failure
    print("Restored the default release kernel and ISO after the descriptor-0 test.")


def login_smoke_workflow(timeout: int) -> None:
    """Kernel-mediated login: init sets the rustix password, spawns the
    login program, and this workflow drives wrong-then-right passwords over
    the serial socket; login verifies via the kernel, adopts uid 1000,
    loses shadow access, and execs the installed SDK sample."""
    failure: BuildError | OSError | subprocess.SubprocessError | None = None
    disk_image = TARGET_DIR / "rustix-login-smoke.img"
    try:
        disk_image.unlink(missing_ok=True)
        build_rwfs_image(disk_image, sector_count=8192)
        device_arguments = rwfs_device_arguments(disk_image)
        build_kernel(("probe-storage-rwfs-format",), no_default_features=True)
        build_image()
        uefi_smoke_test(
            timeout,
            ("RWFS provision passed: newly created blank QEMU disk formatted",),
            device_arguments,
        )
        build_kernel(("probe-login", "qemu-storage"))
        build_image()
        qemu = require_tool("qemu-system-x86_64")
        firmware, variables_template = find_ovmf_firmware()

        def run(firmware_arguments: tuple[str, ...]) -> None:
            port = reserve_socket_port()
            command = socket_serial_qemu_command(
                qemu, port, firmware_arguments, device_arguments, cpu_max=True
            )
            process = subprocess.Popen(command, cwd=ROOT, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            session = SerialSession(process, time.monotonic() + timeout)
            try:
                session.connect(port)
                connection = session.connection
                output = session.output
                wait_for = session.wait_for
                send_line = session.send_line

                wait_for("rustix-init: account password set for rustix")
                wait_for("rustix login: ")
                send_line("rustix")
                wait_for("Password: ")
                send_line("wrong")
                wait_for("login: incorrect password")
                wait_for("rustix login: ")
                send_line("rustix")
                wait_for("Password: ")
                send_line("rustix-dev")
                wait_for("login: verified uid 1000")
                wait_for("login: shadow read denied for uid 1000")
                wait_for("rustix@rustix:/home/rustix# ")
                send_line("pwd")
                wait_for("\n/home/rustix\n")
                wait_for("rustix@rustix:/home/rustix# ")
                send_line("write demo.txt hello-shell")
                wait_for("(persistent file written)")
                wait_for("rustix@rustix:/home/rustix# ")
                send_line("cat demo.txt")
                wait_for("hello-shell")
                wait_for("rustix@rustix:/home/rustix# ")
                # Milestone 6b utilities: ls/cat/cp/mv/mkdir/touch/rm/rmdir/
                # echo are external programs in /usr/bin found via PATH (the
                # shell parses these names, then delegates to run_external).
                # A prompt-only wait would miss a nonzero utility exit (the
                # shell prints `rustix-shell: {program} exited {status}`),
                # so expect_clean_prompt captures the segment since the
                # command was sent (segment_start is session.search_offset
                # taken just before send_line) and rejects any "exited"
                # line in it; expect_failed_prompt is the inverse, used to
                # prove removed paths are really gone after rm/rmdir.
                def expect_clean_prompt(segment_start: int) -> None:
                    wait_for("rustix@rustix:/home/rustix# ")
                    segment = bytes(
                        session.output[segment_start : session.search_offset]
                    ).decode("latin-1")
                    if "exited" in segment:
                        raise BuildError(
                            "utility command exited nonzero:\n"
                            + segment
                            + "\nSerial output:\n"
                            + session.output.decode("latin-1")
                        )

                def expect_failed_prompt(program: str, segment_start: int) -> None:
                    wait_for("rustix@rustix:/home/rustix# ")
                    segment = bytes(
                        session.output[segment_start : session.search_offset]
                    ).decode("latin-1")
                    if f"rustix-shell: {program} exited" not in segment:
                        raise BuildError(
                            f"expected {program} to fail for a removed path:\n"
                            + segment
                            + "\nSerial output:\n"
                            + session.output.decode("latin-1")
                        )

                segment_start = session.search_offset
                send_line("ls")
                wait_for("demo.txt")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("echo utility-ok")
                wait_for("utility-ok")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("mkdir subdir")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("cp demo.txt subdir/copied.txt")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("cat subdir/copied.txt")
                wait_for("hello-shell")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("mv subdir/copied.txt moved.txt")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("ls moved.txt")
                wait_for("moved.txt (")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("rm moved.txt")
                expect_clean_prompt(segment_start)
                # Absence check: the removed file must really be gone.
                segment_start = session.search_offset
                send_line("cat moved.txt")
                wait_for("cat: moved.txt:")
                expect_failed_prompt("cat", segment_start)
                segment_start = session.search_offset
                send_line("rmdir subdir")
                expect_clean_prompt(segment_start)
                # Absence check: the removed directory must really be gone.
                segment_start = session.search_offset
                send_line("ls subdir")
                wait_for("ls: subdir:")
                expect_failed_prompt("ls", segment_start)
                segment_start = session.search_offset
                send_line("touch made.txt")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("ls made.txt")
                wait_for("made.txt (0 bytes)")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("rm made.txt")
                expect_clean_prompt(segment_start)
                # Absence check: the removed file must really be gone.
                segment_start = session.search_offset
                send_line("cat made.txt")
                wait_for("cat: made.txt:")
                expect_failed_prompt("cat", segment_start)
                # Quoting: split_words groups "a b" as one argument, so echo
                # prints `a b c` (unquoted splitting would print `"a b" c`).
                segment_start = session.search_offset
                send_line('echo "a b" c')
                wait_for("a b c")
                expect_clean_prompt(segment_start)
                # History: Up-arrow recalls the previous line (`pwd`), and
                # Enter re-executes it, producing the path a second time.
                send_line("pwd")
                wait_for("\n/home/rustix\n")
                wait_for("rustix@rustix:/home/rustix# ")
                assert connection is not None
                connection.sendall(b"\x1b[A\r")
                wait_for("\n/home/rustix\n")
                wait_for("rustix@rustix:/home/rustix# ")
                send_line("rustix-hello via-shell")
                wait_for("rustix-hello: argv1=via-shell")
                wait_for("rustix@rustix:/home/rustix# ")
                # ABI 1.10 utility set: editt creates the multi-line fixture
                # the file tools then operate on, followed by one round per
                # new tool. Expected checksums are for the exact bytes
                # "alpha\nbeta\ngamma\n" (17 bytes).
                def segment_text(start: int) -> str:
                    return bytes(session.output[start:session.search_offset]).decode("latin-1")

                assert connection is not None
                segment_start = session.search_offset
                send_line("editt notes.txt")
                wait_for("editt: notes.txt")
                connection.sendall(b"alpha\r")
                wait_for("alpha")
                connection.sendall(b"beta\r")
                wait_for("beta")
                connection.sendall(b"gamma\r")
                wait_for("gamma")
                connection.sendall(b"\x13")  # ^S save
                wait_for("saved")
                connection.sendall(b"\x18")  # ^X exit (unmodified after save)
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("cat notes.txt")
                wait_for("alpha")
                wait_for("gamma")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("head -n 2 notes.txt")
                wait_for("beta")
                expect_clean_prompt(segment_start)
                if "gamma" in segment_text(segment_start):
                    raise BuildError("head -n 2 printed past the second line")
                segment_start = session.search_offset
                send_line("tail -n 1 notes.txt")
                wait_for("gamma")
                expect_clean_prompt(segment_start)
                if "alpha" in segment_text(segment_start):
                    raise BuildError("tail -n 1 printed before the last line")
                segment_start = session.search_offset
                send_line("wc notes.txt")
                wait_for("3 3 17 notes.txt")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("grep beta notes.txt")
                wait_for("beta")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("grep -n gamma notes.txt")
                wait_for("3:gamma")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("grep -i BETA notes.txt")
                wait_for("beta")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("grep zzz notes.txt")
                expect_failed_prompt("grep", segment_start)
                segment_start = session.search_offset
                send_line("cksum notes.txt")
                wait_for("1253032073 17 notes.txt")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("sha256sum notes.txt")
                wait_for("4fdbc441ea7b546100e086ac1e4fc5ae6749b7314311c99db05be450eca12996")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("base64 notes.txt")
                wait_for("YWxwaGEKYmV0YQpnYW1tYQo=")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("write enc.txt YWxwaGEKYmV0YQpnYW1tYQo=")
                wait_for("(persistent file written)")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("base64 -d enc.txt")
                wait_for("alpha")
                wait_for("gamma")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("mkdir tree")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("mkdir tree/sub")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("touch tree/sub/deep.txt")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("find tree")
                wait_for("tree/sub/deep.txt")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("find tree -name deep.txt")
                wait_for("tree/sub/deep.txt")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("du tree")
                wait_for("tree")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("stat notes.txt")
                wait_for("size: 17 bytes")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("chmod 600 notes.txt")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("stat notes.txt")
                wait_for("0o600")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("chmod 644 notes.txt")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("touch prot.txt")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("chmod 000 prot.txt")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("cat prot.txt")
                wait_for("cat: prot.txt:")
                expect_failed_prompt("cat", segment_start)
                segment_start = session.search_offset
                send_line("chmod 644 prot.txt")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("test -f notes.txt")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("test -d notes.txt")
                expect_failed_prompt("test", segment_start)
                segment_start = session.search_offset
                send_line("[ -f notes.txt ]")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("test -s notes.txt")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("env")
                wait_for("PATH=")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("printenv USER")
                expect_clean_prompt(segment_start)
                if "\nrustix\n" not in segment_text(segment_start):
                    raise BuildError("printenv USER did not print rustix")
                segment_start = session.search_offset
                send_line("printenv NOPE_XYZ_1")
                expect_failed_prompt("printenv", segment_start)
                segment_start = session.search_offset
                send_line("whoami")
                expect_clean_prompt(segment_start)
                if "\nrustix\n" not in segment_text(segment_start):
                    raise BuildError("whoami did not print rustix")
                segment_start = session.search_offset
                send_line("id")
                wait_for("uid=1000(rustix) gid=1000(rustix)")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("date")
                wait_for("UTC")
                expect_clean_prompt(segment_start)
                if str(time.localtime().tm_year) not in segment_text(segment_start):
                    raise BuildError("date did not print the current year")
                segment_start = session.search_offset
                send_line("date +%s")
                expect_clean_prompt(segment_start)
                if not any(
                    line.isdigit() and len(line) >= 9
                    for line in segment_text(segment_start).splitlines()
                ):
                    raise BuildError("date +%s did not print Unix seconds")
                segment_start = session.search_offset
                send_line("uname -a")
                wait_for("Rustix rustix ")
                expect_clean_prompt(segment_start)
                # The release/version fields track the syscall ABI, which
                # bumps independently of this script; require the shape
                # (sysname nodename release cooperative-version machine)
                # without pinning a version number.
                uname_segment = segment_text(segment_start)
                if "cooperative-" not in uname_segment or " x86_64" not in uname_segment:
                    raise BuildError(f"uname -a printed an unexpected format:\n{uname_segment}")
                segment_start = session.search_offset
                send_line("ps")
                wait_for("PID PPID STAT")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("true")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("false")
                expect_failed_prompt("false", segment_start)
                segment_start = session.search_offset
                send_line("sleep 0")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("kill 999999")
                wait_for("kill: 999999:")
                expect_failed_prompt("kill", segment_start)
                segment_start = session.search_offset
                send_line("/usr/bin/pwd")
                wait_for("\n/home/rustix\n")
                expect_clean_prompt(segment_start)
                # Directory move through the rename syscall (mv refused
                # directories under the old copy+unlink implementation).
                segment_start = session.search_offset
                send_line("mkdir d1")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("mv d1 d2")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("ls d2")
                wait_for("(empty)")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("rmdir d2")
                expect_clean_prompt(segment_start)
                # editt edit round: insert ZZ at the top, erase it, save,
                # exit; the file must be byte-identical afterwards.
                segment_start = session.search_offset
                send_line("editt notes.txt")
                wait_for("editt: notes.txt")
                connection.sendall(b"ZZ")
                wait_for("ZZ")
                connection.sendall(b"\x7f")
                wait_for("Zalpha")
                connection.sendall(b"\x7f")
                wait_for("alpha")
                connection.sendall(b"\x13")
                wait_for("saved")
                connection.sendall(b"\x18")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("cksum notes.txt")
                wait_for("1253032073 17 notes.txt")
                expect_clean_prompt(segment_start)
                # editt unsaved-exit round: type Q, ^X, answer n; the file
                # must not gain the Q.
                segment_start = session.search_offset
                send_line("editt notes.txt")
                wait_for("editt: notes.txt")
                connection.sendall(b"Q")
                wait_for("Qalpha")
                connection.sendall(b"\x18")
                wait_for("Save modified buffer?")
                connection.sendall(b"n")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("cat notes.txt")
                wait_for("alpha")
                expect_clean_prompt(segment_start)
                if "Qalpha" in segment_text(segment_start):
                    raise BuildError("editt saved a discarded buffer")
                send_line("exit")
                wait_for("rustix-init: login verified identity and execed SDK sample")
                wait_for("normal-boot userspace passed: init ran, exited, and was reaped before the shell")
                wait_for("root@rustix:/home/rustix# ")
                if "rustix-dev" in output.decode("latin-1").split("login: verified")[0].split("Password: ")[-1]:
                    raise BuildError("password was echoed back on the terminal")
                print("QEMU kernel-mediated login (wrong then correct password, uid adoption, shadow denial) passed.")
            finally:
                session.finish(TARGET_DIR / "rustix-login-serial.log")

        run_with_ovmf_firmware(firmware, variables_template, "ovmf-login-", run)
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        failure = error

    try:
        restore_default_image()
    except (BuildError, OSError, subprocess.SubprocessError) as restore_error:
        if failure is not None:
            raise BuildError(
                f"login workflow failed ({failure}); restoring the default image "
                f"also failed ({restore_error})"
            ) from restore_error
        raise

    if failure is not None:
        raise BuildError(
            f"login workflow failed; the default release image was restored: {failure}"
        ) from failure
    print("Restored the default release kernel and ISO after the login test.")


def diskutil_device_arguments(root_image: Path, data_image: Path) -> tuple[str, ...]:
    """Two whole-disk virtio-blk devices; PCI order follows -device order,
    so disk0 is the boot root and disk1 the blank data volume."""
    return rwfs_device_arguments(root_image) + (
        "-drive",
        f"file={data_image},format=raw,if=none,id=rustix-data",
        "-device",
        "virtio-blk-pci,drive=rustix-data,disable-modern=on,queue-size=8",
    )


def diskutil_smoke_workflow(timeout: int) -> None:
    """Multi-disk diskutil (ABI 1.12) end to end: a uid-1000 login session
    lists and inspects both virtio-blk devices, is denied `format` without
    confirmation and as non-root, then `sudo diskutil` formats the blank
    second disk, mounts it at an existing directory, and proves file I/O
    routes to that volume; a mounted disk refuses reformatting."""
    failure: BuildError | OSError | subprocess.SubprocessError | None = None
    root_image = TARGET_DIR / "rustix-diskutil-smoke.img"
    data_image = TARGET_DIR / "rustix-diskutil-data.img"
    try:
        root_image.unlink(missing_ok=True)
        data_image.unlink(missing_ok=True)
        build_rwfs_image(root_image, sector_count=8192)
        # The data disk stays blank: the smoke formats it in-guest through
        # the disk_format syscall rather than on the host.
        with data_image.open("xb") as image:
            image.write(bytes(512 * 2048))
        device_arguments = diskutil_device_arguments(root_image, data_image)
        # Provision only the root image first, on a single-disk boot.
        build_kernel(("probe-storage-rwfs-format",), no_default_features=True)
        build_image()
        uefi_smoke_test(
            timeout,
            ("RWFS provision passed: newly created blank QEMU disk formatted",),
            rwfs_device_arguments(root_image),
        )
        build_kernel(("probe-login", "qemu-storage"))
        build_image()
        qemu = require_tool("qemu-system-x86_64")
        firmware, variables_template = find_ovmf_firmware()

        def run(firmware_arguments: tuple[str, ...]) -> None:
            port = reserve_socket_port()
            command = socket_serial_qemu_command(
                qemu, port, firmware_arguments, device_arguments, cpu_max=True
            )
            process = subprocess.Popen(
                command, cwd=ROOT, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
            )
            session = SerialSession(process, time.monotonic() + timeout)
            try:
                session.connect(port)
                wait_for = session.wait_for
                send_line = session.send_line

                wait_for("rustix-init: account password set for rustix")
                wait_for("rustix login: ")
                send_line("rustix")
                wait_for("Password: ")
                send_line("rustix-dev")
                wait_for("login: verified uid 1000")
                wait_for("rustix@rustix:/home/rustix# ")

                # Same prompt-segment helpers as the login smoke: a bare
                # prompt wait would miss a nonzero utility exit.
                def expect_clean_prompt(segment_start: int) -> None:
                    wait_for("rustix@rustix:/home/rustix# ")
                    segment = bytes(
                        session.output[segment_start : session.search_offset]
                    ).decode("latin-1")
                    if "exited" in segment:
                        raise BuildError(
                            "utility command exited nonzero:\n"
                            + segment
                            + "\nSerial output:\n"
                            + session.output.decode("latin-1")
                        )

                def expect_failed_prompt(program: str, segment_start: int) -> None:
                    wait_for("rustix@rustix:/home/rustix# ")
                    segment = bytes(
                        session.output[segment_start : session.search_offset]
                    ).decode("latin-1")
                    if f"rustix-shell: {program} exited" not in segment:
                        raise BuildError(
                            f"expected {program} to fail:\n"
                            + segment
                            + "\nSerial output:\n"
                            + session.output.decode("latin-1")
                        )

                # list/info are unprivileged: both disks are visible, disk0
                # is the mounted boot root, disk1 is still blank.
                segment_start = session.search_offset
                send_line("diskutil list")
                # Wait in serial order: disk0's line carries "state mounted",
                # disk1's carries "state unformatted".
                wait_for("disk0:")
                wait_for("state mounted")
                wait_for("disk1:")
                wait_for("state unformatted")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("diskutil info disk1")
                wait_for("filesystem: none")
                wait_for("state: unformatted")
                wait_for("mountpoint: -")
                expect_clean_prompt(segment_start)
                # Missing --yes is a usage error; the destructive syscall is
                # never reached.
                segment_start = session.search_offset
                send_line("diskutil format disk1 rwfs")
                expect_failed_prompt("diskutil", segment_start)
                # Non-root format is denied by the kernel, not the CLI.
                segment_start = session.search_offset
                send_line("diskutil format disk1 rwfs --yes")
                wait_for("permission denied")
                expect_failed_prompt("diskutil", segment_start)
                # Root format through sudo (password re-verified in-kernel).
                segment_start = session.search_offset
                send_line("sudo diskutil format disk1 rwfs --yes")
                wait_for("[sudo] password for rustix: ")
                send_line("rustix-dev")
                wait_for("disk1 formatted as rwfs")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("diskutil info disk1")
                wait_for("filesystem: rwfs")
                wait_for("state: formatted-unmounted")
                expect_clean_prompt(segment_start)
                # Mount requires an existing directory; create one in the
                # user's home, then mount through sudo.
                segment_start = session.search_offset
                send_line("mkdir mnt")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("sudo diskutil mount disk1 /home/rustix/mnt")
                wait_for("[sudo] password for rustix: ")
                send_line("rustix-dev")
                wait_for("disk1 mounted at /home/rustix/mnt")
                expect_clean_prompt(segment_start)
                # A fresh RWFS root is root:root 0755; relax it through the
                # mount so the unprivileged session can write below.
                segment_start = session.search_offset
                send_line("sudo chmod 777 /home/rustix/mnt")
                wait_for("[sudo] password for rustix: ")
                send_line("rustix-dev")
                expect_clean_prompt(segment_start)
                # File I/O through the mount routes to disk1's volume.
                segment_start = session.search_offset
                send_line("write mnt/hello.txt hello-disk")
                wait_for("(persistent file written)")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("cat mnt/hello.txt")
                wait_for("hello-disk")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("ls mnt")
                wait_for("hello.txt")
                expect_clean_prompt(segment_start)
                segment_start = session.search_offset
                send_line("diskutil info disk1")
                wait_for("state: mounted")
                wait_for("mountpoint: /home/rustix/mnt")
                expect_clean_prompt(segment_start)
                # A mounted disk cannot be reformatted (no unmount yet).
                segment_start = session.search_offset
                send_line("sudo diskutil format disk1 rwfs --yes")
                wait_for("[sudo] password for rustix: ")
                send_line("rustix-dev")
                wait_for("device busy")
                # The shell reports the sudo wrapper's exit status.
                expect_failed_prompt("sudo", segment_start)
                # The boot root is mounted too: same rejection for disk0.
                segment_start = session.search_offset
                send_line("sudo diskutil format disk0 rwfs --yes")
                wait_for("[sudo] password for rustix: ")
                send_line("rustix-dev")
                wait_for("device busy")
                expect_failed_prompt("sudo", segment_start)
                send_line("exit")
                wait_for("normal-boot userspace passed: init ran, exited, and was reaped before the shell")
                wait_for("root@rustix:/home/rustix# ")
                print("QEMU diskutil smoke passed: list/info, non-root and confirmation denials, format, mount, routed file I/O, busy reformat rejection.")
            finally:
                session.finish(TARGET_DIR / "rustix-diskutil-serial.log")

        run_with_ovmf_firmware(firmware, variables_template, "ovmf-diskutil-", run)
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        failure = error

    try:
        restore_default_image()
    except (BuildError, OSError, subprocess.SubprocessError) as restore_error:
        if failure is not None:
            raise BuildError(
                f"diskutil workflow failed ({failure}); restoring the default image "
                f"also failed ({restore_error})"
            ) from restore_error
        raise

    if failure is not None:
        raise BuildError(
            f"diskutil workflow failed; the default release image was restored: {failure}"
        ) from failure
    print("Restored the default release kernel and ISO after the diskutil test.")


def power_smoke_workflow(timeout: int) -> None:
    """Root-only power_control (syscall 32) end to end: a uid-1000 login
    session is denied a direct `shutdown`, writes a marker to RWFS, then
    `sudo reboot` (password re-verified in-kernel) flushes and resets the
    platform. The second boot reaches init again on the same socket and reads
    the marker back from the same disk; a second run proves `sudo shutdown`
    makes QEMU exit via ACPI S5."""
    failure: BuildError | OSError | subprocess.SubprocessError | None = None
    disk_image = TARGET_DIR / "rustix-power-smoke.img"
    try:
        disk_image.unlink(missing_ok=True)
        # Three boots share this disk (reboot phase boots twice); account
        # rounds rewrite passwd/shadow per boot on append-only RWFS.
        build_rwfs_image(disk_image, sector_count=16384)
        device_arguments = rwfs_device_arguments(disk_image)
        build_kernel(("probe-storage-rwfs-format",), no_default_features=True)
        build_image()
        uefi_smoke_test(
            timeout,
            ("RWFS provision passed: newly created blank QEMU disk formatted",),
            device_arguments,
        )
        build_kernel(("probe-login", "qemu-storage"))
        build_image()
        qemu = require_tool("qemu-system-x86_64")
        firmware, variables_template = find_ovmf_firmware()

        def run(firmware_arguments: tuple[str, ...], phase: str) -> None:
            port = reserve_socket_port()
            # No -no-reboot/-no-shutdown: the guest must be able to reset
            # (phase "reboot") and to power off (phase "shutdown").
            command = socket_serial_qemu_command(
                qemu,
                port,
                firmware_arguments,
                device_arguments,
                cpu_max=True,
                no_reboot_no_shutdown=False,
            )
            process = subprocess.Popen(command, cwd=ROOT, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            session = SerialSession(process, time.monotonic() + timeout)
            try:
                session.connect(port)
                output = session.output
                wait_for = session.wait_for
                send_line = session.send_line

                def drive_login(*, wait_for_init_marker: bool = True) -> None:
                    if wait_for_init_marker:
                        wait_for("rustix-init: account password set for rustix")
                    wait_for("rustix login: ")
                    send_line("rustix")
                    wait_for("Password: ")
                    send_line("rustix-dev")
                    wait_for("login: verified uid 1000")
                    wait_for("rustix@rustix:/home/rustix# ")

                drive_login()
                if phase == "reboot":
                    # Direct power control is root-only: uid 1000 is denied.
                    send_line("shutdown")
                    wait_for("shutdown: permission denied")
                    wait_for("rustix@rustix:/home/rustix# ")
                    send_line(
                        "echo M7_POWER_REBOOT_PROOF > /home/rustix/m7-power-reboot.txt"
                    )
                    wait_for("rustix@rustix:/home/rustix# ")
                    send_line("cat /home/rustix/m7-power-reboot.txt")
                    wait_for("M7_POWER_REBOOT_PROOF")
                    wait_for("rustix@rustix:/home/rustix# ")
                    send_line("sudo reboot")
                    wait_for("[sudo] password for rustix: ")
                    send_line("rustix-dev")
                    wait_for("power control: reboot requested by root")
                    # The FADT reset restarts the guest on the same socket:
                    # init's marker appears again, and RWFS must still expose
                    # the file written before the transition.
                    wait_for("rustix-init: account password set for rustix")
                    drive_login(wait_for_init_marker=False)
                    send_line("cat /home/rustix/m7-power-reboot.txt")
                    wait_for("M7_POWER_REBOOT_PROOF")
                    wait_for("rustix@rustix:/home/rustix# ")
                elif phase == "shutdown":
                    send_line("sudo shutdown")
                    wait_for("[sudo] password for rustix: ")
                    send_line("rustix-dev")
                    wait_for("power control: shutdown requested by root")
                    # ACPI S5 must make QEMU exit on its own.
                    shutdown_deadline = time.monotonic() + 30
                    while process.poll() is None:
                        if time.monotonic() >= shutdown_deadline:
                            raise BuildError(
                                "QEMU did not exit after the shutdown request:\n"
                                + output.decode("latin-1")
                            )
                        time.sleep(0.1)
                    if process.returncode != 0:
                        raise BuildError(
                            f"QEMU exited with status {process.returncode} after the shutdown request"
                        )
                else:
                    raise BuildError(f"unknown power-smoke phase {phase!r}")
            finally:
                session.finish(TARGET_DIR / f"rustix-power-{phase}-serial.log")

        run_with_ovmf_firmware(
            firmware, variables_template, "ovmf-power-", lambda fw_args: run(fw_args, "reboot")
        )
        run_with_ovmf_firmware(
            firmware, variables_template, "ovmf-power-", lambda fw_args: run(fw_args, "shutdown")
        )
        print(
            "QEMU root-only power control (denied direct shutdown, RWFS persistence across sudo reboot, "
            "sudo shutdown S5 exit) passed."
        )
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        failure = error

    try:
        restore_default_image()
    except (BuildError, OSError, subprocess.SubprocessError) as restore_error:
        if failure is not None:
            raise BuildError(
                f"power workflow failed ({failure}); restoring the default image "
                f"also failed ({restore_error})"
            ) from restore_error
        raise

    if failure is not None:
        raise BuildError(
            f"power workflow failed; the default release image was restored: {failure}"
        ) from failure
    print("Restored the default release kernel and ISO after the power test.")


def login_delay_smoke_workflow(timeout: int) -> None:
    """Login-app attempt exhaustion and init fallback (not kernel delay timing).

    Proves the login *app* exhausts its 3 attempts and init falls back to
    the kernel shell: exactly three prompts, no verification success, then
    init's failure path back to the kernel shell. The kernel escalating
    delay policy is covered by host tests (LoginFailureTable in
    src/accounts.rs), not by this smoke's timing (the delay is far shorter
    than one PBKDF2 verification under emulation)."""
    failure: BuildError | OSError | subprocess.SubprocessError | None = None
    disk_image = TARGET_DIR / "rustix-login-delay-smoke.img"
    try:
        disk_image.unlink(missing_ok=True)
        build_rwfs_image(disk_image, sector_count=8192)
        device_arguments = rwfs_device_arguments(disk_image)
        build_kernel(("probe-storage-rwfs-format",), no_default_features=True)
        build_image()
        uefi_smoke_test(
            timeout,
            ("RWFS provision passed: newly created blank QEMU disk formatted",),
            device_arguments,
        )
        build_kernel(("probe-login", "qemu-storage"))
        build_image()
        qemu = require_tool("qemu-system-x86_64")
        firmware, variables_template = find_ovmf_firmware()

        def run(firmware_arguments: tuple[str, ...]) -> None:
            port = reserve_socket_port()
            command = socket_serial_qemu_command(
                qemu, port, firmware_arguments, device_arguments, cpu_max=True
            )
            process = subprocess.Popen(command, cwd=ROOT, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            session = SerialSession(process, time.monotonic() + timeout)
            try:
                session.connect(port)
                output = session.output
                wait_for = session.wait_for
                send_line = session.send_line

                wait_for("rustix-init: account password set for rustix")
                # Exactly three attempts: the login program exits after the
                # third failure instead of prompting a fourth time. The
                # cursor-advancing waits make each iteration consume the
                # next prompt occurrence. This asserts attempt exhaustion
                # and init fallback only, not kernel delay timing (see the
                # workflow docstring).
                for _attempt in range(3):
                    wait_for("rustix login: ")
                    send_line("rustix")
                    wait_for("Password: ")
                    send_line("wrong")
                    wait_for("login: incorrect password")
                # Login exited nonzero; init's wait validation fails and
                # normal boot falls back to the kernel shell.
                wait_for("normal-boot userspace launch failed")
                wait_for("root@rustix:/home/rustix# ")
                if "login: verified" in output.decode("latin-1"):
                    raise BuildError("a wrong password was accepted during the delay test")
                print("QEMU failed-login attempts (three attempts, then init fallback to the kernel shell) passed.")
            finally:
                session.finish(TARGET_DIR / "rustix-login-delay-serial.log")

        run_with_ovmf_firmware(firmware, variables_template, "ovmf-login-delay-", run)
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        failure = error

    try:
        restore_default_image()
    except (BuildError, OSError, subprocess.SubprocessError) as restore_error:
        if failure is not None:
            raise BuildError(
                f"login-delay workflow failed ({failure}); restoring the default image "
                f"also failed ({restore_error})"
            ) from restore_error
        raise

    if failure is not None:
        raise BuildError(
            f"login-delay workflow failed; the default release image was restored: {failure}"
        ) from failure
    print("Restored the default release kernel and ISO after the login-delay test.")


def userspace_failure_smoke_workflow(timeout: int) -> None:
    failure: BuildError | OSError | subprocess.SubprocessError | None = None
    try:
        build_kernel(("probe-userspace-launch-failure",))
        build_image()
        smoke_test(timeout)
        serial_log = TARGET_DIR / "rustix-qemu-serial.log"
        output = serial_log.read_text(encoding="latin-1") if serial_log.exists() else ""
        marker = (
            "normal-boot userspace launch failed: injected userspace launch failure "
            "after root creation; continuing to Crabshell"
        )
        if marker not in output:
            raise BuildError(
                "QEMU did not report the normal-boot userspace failure policy; "
                f"missing serial marker {marker!r}\nSerial output:\n{output}"
            )
        if "normal-boot userspace passed" in output:
            raise BuildError(
                "QEMU reported userspace success despite the injected launch failure"
                + f"\nSerial output:\n{output}"
            )
        print("QEMU normal-boot userspace failure policy passed: reported and fell back to the shell.")
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        failure = error

    try:
        restore_default_image()
    except (BuildError, OSError, subprocess.SubprocessError) as restore_error:
        if failure is not None:
            raise BuildError(
                f"userspace-failure workflow failed ({failure}); restoring the default image "
                f"also failed ({restore_error})"
            ) from restore_error
        raise

    if failure is not None:
        raise BuildError(
            f"userspace-failure workflow failed; the default release image was restored: {failure}"
        ) from failure
    print("Restored the default release kernel and ISO after the userspace failure-policy test.")


def user_fault_smoke_workflow(timeout: int) -> None:
    failure: BuildError | OSError | subprocess.SubprocessError | None = None
    probes = (
        ("probe-user-fault", 6, "invalid opcode", False),
        ("probe-user-page-fault", 14, "page fault", False),
        ("probe-user-general-protection", 13, "general protection fault", False),
        ("probe-user-divide-error", 0, "divide error", False),
        ("probe-user-invalid-syscall-return", 13, "invalid syscall return", True),
    )
    try:
        for feature, vector, name, invalid_return in probes:
            build_kernel((feature,))
            build_image()
            smoke_test(timeout)
            serial_log = TARGET_DIR / "rustix-qemu-serial.log"
            output = serial_log.read_text(encoding="latin-1") if serial_log.exists() else ""
            diagnostic_marker = (
                "USER SYSCALL RETURN FRAME: invalid; terminating process"
                if invalid_return
                else f"USER EXCEPTION: vector {vector} ({name})"
            )
            markers = (
                diagnostic_marker,
                f"user fault vector {vector} exited with status {128 + vector} and was reaped by kernel wait",
                "Ring 3 user fault passed: process exited, was waited on, and its root was torn down",
            )
            if vector == 14 and not invalid_return:
                markers += ("user page fault address (CR2): 0x00007fffffffe000",)
            missing = [marker for marker in markers if marker not in output]
            if missing:
                raise BuildError(
                    f"QEMU user vector {vector} did not complete process teardown; missing markers: "
                    + ", ".join(repr(marker) for marker in missing)
                    + f"\nSerial output:\n{output}"
                )
            print(f"QEMU user-mode {name} termination and teardown passed.")
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        failure = error

    try:
        restore_default_image()
    except (BuildError, OSError, subprocess.SubprocessError) as restore_error:
        if failure is not None:
            raise BuildError(
                f"user-fault workflow failed ({failure}); restoring the default image "
                f"also failed ({restore_error})"
            ) from restore_error
        raise

    if failure is not None:
        raise BuildError(
            f"user-fault workflow failed; the default release image was restored: {failure}"
        ) from failure
    print("Restored the default release kernel and ISO after the user-fault matrix.")


def active_map_smoke_workflow(timeout: int) -> None:
    failure: BuildError | OSError | subprocess.SubprocessError | None = None
    try:
        build_kernel(("probe-active-mapping",), no_default_features=True)
        build_image()
        smoke_test(timeout)
        serial_log = TARGET_DIR / "rustix-qemu-serial.log"
        output = serial_log.read_text(encoding="latin-1") if serial_log.exists() else ""
        marker = "active mapping probe passed: mapped, accessed, unmapped, reclaimed frame"
        if marker not in output:
            raise BuildError(
                "QEMU did not report successful active mapping; "
                f"missing serial marker {marker!r}\nSerial output:\n{output}"
            )
        print("QEMU active owned-page mapping/unmapping probe passed.")
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        failure = error

    try:
        restore_default_image()
    except (BuildError, OSError, subprocess.SubprocessError) as restore_error:
        if failure is not None:
            raise BuildError(
                f"active mapping workflow failed ({failure}); restoring the default image "
                f"also failed ({restore_error})"
            ) from restore_error
        raise

    if failure is not None:
        raise BuildError(
            f"active mapping workflow failed; the default release image was restored: {failure}"
        ) from failure
    print("Restored the default release kernel and ISO after the active mapping probe.")


def thread_smoke_workflow(timeout: int) -> None:
    failure: BuildError | OSError | subprocess.SubprocessError | None = None
    try:
        build_kernel(("probe-kernel-threads",), no_default_features=True)
        build_image()
        uefi_smoke_test(
            timeout,
            (
                            "IRQ-save lock path passed: prior IF state preserved",
                            "cooperative thread path passed: yield, event wakeup, timed sleep, stack guards",
                            "timer preemption path passed: non-yielding workers and FPU state survived",
                        ),
        )
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        failure = error

    try:
        restore_default_image()
    except (BuildError, OSError, subprocess.SubprocessError) as restore_error:
        if failure is not None:
            raise BuildError(
                f"thread smoke failed ({failure}); restoring the default image "
                f"also failed ({restore_error})"
            ) from restore_error
        raise

    if failure is not None:
        raise BuildError(
            f"thread smoke failed; the default release image was restored: {failure}"
        ) from failure
    print("Restored the default release kernel and ISO after the thread smoke.")


def fault_smoke_workflow(timeout: int) -> None:
    tests = (
        ("page-fault", "inject-page-fault"),
        ("general-protection", "inject-general-protection"),
        ("invalid-opcode", "inject-invalid-opcode"),
        ("divide-error", "inject-divide-error"),
    )
    failure: BuildError | OSError | subprocess.SubprocessError | None = None
    try:
        for kind, feature in tests:
            build_kernel((feature,), no_default_features=True)
            build_image()
            fault_smoke_test(kind, timeout)
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        failure = error

    try:
        restore_default_image()
    except (BuildError, OSError, subprocess.SubprocessError) as restore_error:
        if failure is not None:
            raise BuildError(
                f"fault-injection workflow failed ({failure}); restoring the default image "
                f"also failed ({restore_error})"
            ) from restore_error
        raise

    if failure is not None:
        raise BuildError(
            f"fault-injection workflow failed; the default release image was restored: {failure}"
        ) from failure
    print("Restored the default release kernel and ISO after fault-injection tests.")


# Smoke subcommands run by `verify-parallel`. This mirrors the QEMU portion of
# `just verify`; fmt/test/check stay in the just recipe.
VERIFY_PARALLEL_JOBS = (
    "smoke",
    "uefi-smoke",
    "storage-smoke",
    "storage-rwfs-powercut-smoke",
    "storage-boot-smoke",
    "shell-pipeline-smoke",
    "active-map-smoke",
    "thread-smoke",
    "input-smoke",
    "fault-smoke",
    "process-smoke",
    "rustz-smoke",
    "sdk-fs-smoke",
    "fd0-smoke",
    "login-smoke",
    "diskutil-smoke",
    "power-smoke",
    "login-delay-smoke",
    "userspace-failure-smoke",
    "user-fault-smoke",
    "acpi-shutdown-smoke",
    "acpi-reboot-smoke",
)

# These jobs only boot the already-built default ISO; the parent copies it into
# their isolated workdir instead of letting each one rebuild the kernel.
VERIFY_PARALLEL_DEFAULT_IMAGE_JOBS = frozenset({"smoke", "uefi-smoke", "input-smoke"})


def verify_parallel(max_jobs: int) -> int:
    """Run every QEMU smoke concurrently, each in an isolated workdir.

    Each worker gets its own RUSTIX_TARGET_DIR (ISO, serial logs, disk images)
    and CARGO_TARGET_DIR so concurrent cargo builds and QEMU instances cannot
    clobber each other. Workers set RUSTIX_SKIP_RESTORE because the parent
    builds the default image once up front.
    """
    script = Path(__file__).resolve()
    work_root = ROOT / "target" / "verify"

    # Build the default image once with the exact release profile `just
    # build`/`just image` produce (no thin-LTO overrides): the default-image
    # jobs reuse it, and it leaves a usable ISO behind exactly like the
    # serial restore path does. Probe workers keep thin LTO for speed.
    build_kernel(thin_lto=False)
    build_image()
    ensure_limine()

    pending = list(VERIFY_PARALLEL_JOBS)
    running: dict[str, tuple[subprocess.Popen[bytes], Path, BinaryIO]] = {}
    failures: list[str] = []

    def launch(name: str) -> None:
        workdir = work_root / name
        workdir.mkdir(parents=True, exist_ok=True)
        if name in VERIFY_PARALLEL_DEFAULT_IMAGE_JOBS:
            shutil.copy2(ISO_PATH, workdir / "rustix.iso")
        env = dict(os.environ)
        env["RUSTIX_TARGET_DIR"] = str(workdir)
        env["CARGO_TARGET_DIR"] = str(workdir / "cargo-target")
        env["RUSTIX_SKIP_RESTORE"] = "1"
        log_path = workdir / "verify.log"
        log_file = log_path.open("wb")
        process = subprocess.Popen(
            [sys.executable, str(script), name],
            cwd=ROOT,
            env=env,
            stdout=log_file,
            stderr=subprocess.STDOUT,
        )
        running[name] = (process, log_path, log_file)
        print(f"[verify-parallel] started {name} (pid {process.pid})", flush=True)

    try:
        while pending or running:
            while pending and len(running) < max(1, max_jobs):
                launch(pending.pop(0))
            time.sleep(0.5)
            finished = [name for name, (proc, _, _) in running.items() if proc.poll() is not None]
            for name in finished:
                process, log_path, log_file = running.pop(name)
                log_file.close()
                if process.returncode == 0:
                    print(f"[verify-parallel] {name}: PASS", flush=True)
                else:
                    failures.append(name)
                    print(
                        f"[verify-parallel] {name}: FAIL (exit {process.returncode}); "
                        f"log: {log_path}",
                        flush=True,
                    )
    except BaseException:
        # KeyboardInterrupt or any launch/poll failure: never leave worker
        # builds/QEMU instances orphaned behind us.
        for process, _, _ in running.values():
            process.terminate()
        for process, _, log_file in running.values():
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
            log_file.close()
        raise

    if failures:
        print(
            "verify-parallel failed: " + ", ".join(failures),
            file=sys.stderr,
        )
        return 1
    print("verify-parallel passed: all QEMU smokes succeeded.")
    return 0


def run_interactive() -> None:
    qemu = require_tool("qemu-system-x86_64")
    disk_image = TARGET_DIR / "rustix-persistent.img"
    if disk_image.is_symlink():
        raise BuildError("refusing to attach a symlink as the persistent QEMU disk")
    created_image = not disk_image.exists()
    if not created_image and not disk_image.is_file():
        raise BuildError("persistent QEMU disk path exists but is not a regular file")
    if created_image:
        build_rwfs_image(disk_image)
    device_arguments = rwfs_device_arguments(disk_image)

    try:
        if created_image:
            # Only this path provisions media: it just created the dedicated file
            # with exclusive creation, and RWFS independently rejects nonzero roots.
            build_kernel(("probe-storage-rwfs-format",), no_default_features=True)
            build_image()
            uefi_smoke_test(
                30,
                ("RWFS provision passed: newly created blank QEMU disk formatted",),
                device_arguments,
            )
        build_kernel(("qemu-storage",))
        build_image()
        if not ISO_PATH.is_file():
            raise BuildError("boot image could not be built for interactive QEMU run")
        firmware, variables_template = find_ovmf_firmware()
        command = [
            qemu,
            "-machine",
            "q35",
            "-m",
            "256M",
            "-cdrom",
            str(ISO_PATH),
            "-boot",
            "d",
            "-display",
            "none",
            "-monitor",
            "none",
            "-serial",
            "stdio",
            "-no-reboot",
            "-no-shutdown",
            *device_arguments,
        ]
        if variables_template is None:
            result = subprocess.run([*command, "-bios", str(firmware)], cwd=ROOT, check=False)
        else:
            TARGET_DIR.mkdir(parents=True, exist_ok=True)
            with tempfile.TemporaryDirectory(prefix="ovmf-run-", dir=TARGET_DIR) as temporary_directory:
                variables_copy = Path(temporary_directory) / "OVMF_VARS.fd"
                shutil.copyfile(variables_template, variables_copy)
                result = subprocess.run(
                    [
                        *command,
                        "-drive",
                        f"if=pflash,format=raw,readonly=on,file={firmware}",
                        "-drive",
                        f"if=pflash,format=raw,file={variables_copy}",
                    ],
                    cwd=ROOT,
                    check=False,
                )
        if result.returncode != 0:
            raise BuildError(f"QEMU exited with status {result.returncode}")
    except KeyboardInterrupt:
        print("Stopping interactive QEMU session.")
    finally:
        restore_default_image()
    print(f"Persistent QEMU disk retained at {display_path(disk_image)}")


def run_debug() -> None:
    qemu = require_tool("qemu-system-x86_64")
    if not ISO_PATH.is_file():
        raise BuildError("boot image not found; run 'just debug-image' first")

    command = [
        qemu,
        "-machine",
        "q35",
        "-m",
        "256M",
        "-cdrom",
        str(ISO_PATH),
        "-boot",
        "d",
        "-display",
        "none",
        "-monitor",
        "none",
        "-serial",
        "stdio",
        "-gdb",
        "tcp:127.0.0.1:1234",
        "-S",
        "-no-reboot",
        "-no-shutdown",
    ]
    print("QEMU is paused; GDB stub listening on 127.0.0.1:1234.", flush=True)
    print("Attach with the Rustix: QEMU (CodeLLDB) debug configuration.", flush=True)
    result = subprocess.run(command, cwd=ROOT, check=False)
    if result.returncode != 0:
        raise BuildError(f"QEMU exited with status {result.returncode}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)
    subparsers.add_parser("image", help="create a pinned Limine BIOS/UEFI hybrid ISO")
    smoke = subparsers.add_parser("smoke", help="boot the ISO and check its serial output")
    smoke.add_argument("--timeout", type=int, default=20, help="QEMU time limit in seconds")
    uefi_smoke = subparsers.add_parser(
        "uefi-smoke", help="boot the ISO with installed OVMF firmware and check ACPI"
    )
    uefi_smoke.add_argument("--timeout", type=int, default=20, help="QEMU time limit in seconds")
    wall_clock_smoke = subparsers.add_parser(
        "wall-clock-smoke", help="verify CMOS RTC wall-clock reporting under OVMF"
    )
    wall_clock_smoke.add_argument("--timeout", type=int, default=20, help="QEMU time limit in seconds")
    acpi_shutdown_smoke = subparsers.add_parser(
        "acpi-shutdown-smoke", help="verify ACPI S5 shutdown through OVMF and QEMU"
    )
    acpi_shutdown_smoke.add_argument("--timeout", type=int, default=20, help="QEMU time limit in seconds")
    acpi_reboot_smoke = subparsers.add_parser(
        "acpi-reboot-smoke", help="verify the validated FADT reset path through OVMF and QEMU"
    )
    acpi_reboot_smoke.add_argument("--timeout", type=int, default=20, help="QEMU time limit in seconds")
    frame_smoke = subparsers.add_parser(
        "frame-smoke", help="probe HHDM access and an inactive candidate root in QEMU"
    )
    frame_smoke.add_argument("--timeout", type=int, default=20, help="QEMU time limit in seconds")
    storage_smoke = subparsers.add_parser(
        "storage-smoke", help="test QEMU virtio-blk DMA and a read-only ROFS mount under OVMF"
    )
    storage_smoke.add_argument("--timeout", type=int, default=40, help="QEMU time limit in seconds")
    storage_write_smoke = subparsers.add_parser(
        "storage-write-smoke", help="test QEMU virtio-blk write/flush on a disposable ROFS fixture"
    )
    storage_write_smoke.add_argument("--timeout", type=int, default=40, help="QEMU time limit in seconds")
    storage_rwfs_smoke = subparsers.add_parser(
        "storage-rwfs-smoke", help="test RWFS replacement across two OVMF boots on one disposable disk"
    )
    storage_rwfs_smoke.add_argument("--timeout", type=int, default=30, help="per-boot QEMU time limit in seconds")
    storage_rwfs_powercut_smoke = subparsers.add_parser(
        "storage-rwfs-powercut-smoke",
        help="hard-stop QEMU before RWFS root commit and verify remount recovery",
    )
    storage_rwfs_powercut_smoke.add_argument(
        "--timeout", type=int, default=30, help="per-boot QEMU time limit in seconds"
    )
    storage_boot_smoke = subparsers.add_parser(
        "storage-boot-smoke", help="verify normal QEMU boots mount a persistent RWFS volume"
    )
    storage_boot_smoke.add_argument("--timeout", type=int, default=30, help="per-boot QEMU time limit in seconds")
    shell_pipeline_smoke = subparsers.add_parser(
        "shell-pipeline-smoke", help="verify userspace pipelines, redirection, foreground Ctrl+C, and recovery"
    )
    shell_pipeline_smoke.add_argument("--timeout", type=int, default=180, help="per-boot QEMU time limit in seconds")
    random_smoke = subparsers.add_parser(
        "random-smoke", help="test the RDSEED-backed CSPRNG under QEMU's max CPU model"
    )
    random_smoke.add_argument("--timeout", type=int, default=20, help="QEMU time limit in seconds")
    process_smoke = subparsers.add_parser(
        "process-smoke", help="run bundled init in Ring 3 and verify syscall/wait/teardown"
    )
    process_smoke.add_argument("--timeout", type=int, default=20, help="QEMU time limit in seconds")
    rustz_smoke = subparsers.add_parser(
        "rustz-smoke", help="run rustz-compiled samples and the rustz compiler on Rustix"
    )
    rustz_smoke.add_argument("--timeout", type=int, default=90, help="QEMU time limit in seconds")
    sdk_fs_smoke = subparsers.add_parser(
        "sdk-fs-smoke", help="verify ABI v1.2 open/write/spawn-by-path launch from persistent RWFS"
    )
    # Account/sudo rounds run several 600k-iteration PBKDF2 hashes under
    # TCG emulation; the usual 30s per-boot budget is too tight.
    sdk_fs_smoke.add_argument("--timeout", type=int, default=90, help="per-boot QEMU time limit in seconds")
    fd0_smoke = subparsers.add_parser(
        "fd0-smoke", help="verify descriptor 0 terminal-input reads from a Ring 3 process"
    )
    fd0_smoke.add_argument("--timeout", type=int, default=30, help="QEMU time limit in seconds")
    login_smoke = subparsers.add_parser(
        "login-smoke", help="verify kernel-mediated login, credential adoption, and exec of the sample"
    )
    # 600k-iteration PBKDF2 x3 under TCG emulation needs well over the
    # usual 30s smoke budget; the deadline covers the whole login boot.
    login_smoke.add_argument("--timeout", type=int, default=120, help="per-boot QEMU time limit in seconds")
    diskutil_smoke = subparsers.add_parser(
        "diskutil-smoke", help="verify multi-disk diskutil: list/info, sudo format/mount, routed file I/O"
    )
    # PBKDF2 login plus four sudo password re-verifications under TCG
    # emulation need well over the usual 30s smoke budget.
    diskutil_smoke.add_argument("--timeout", type=int, default=180, help="per-boot QEMU time limit in seconds")
    power_smoke = subparsers.add_parser(
        "power-smoke", help="verify root-only power_control: denied direct shutdown, sudo reboot reset, sudo shutdown exit"
    )
    # Two boots with PBKDF2 logins plus a guest reset in between; the
    # deadline covers each run's whole session.
    power_smoke.add_argument("--timeout", type=int, default=180, help="per-run QEMU time limit in seconds")
    login_delay_smoke = subparsers.add_parser(
        "login-delay-smoke", help="verify login app exhausts three attempts, then init fallback to the kernel shell"
    )
    # Boot plus init rounds plus three PBKDF2 verifications under TCG.
    login_delay_smoke.add_argument("--timeout", type=int, default=180, help="per-run QEMU time limit in seconds")
    userspace_failure_smoke = subparsers.add_parser(
        "userspace-failure-smoke",
        help="inject a normal-boot userspace launch failure and verify the shell fallback",
    )
    userspace_failure_smoke.add_argument("--timeout", type=int, default=20, help="QEMU time limit in seconds")
    user_fault_smoke = subparsers.add_parser(
        "user-fault-smoke", help="test Ring 3 #PF/#GP/#UD/#DE termination and process teardown"
    )
    user_fault_smoke.add_argument("--timeout", type=int, default=20, help="QEMU time limit in seconds")
    active_map_smoke = subparsers.add_parser(
        "active-map-smoke", help="probe active owned-page mapping in QEMU, then restore the image"
    )
    active_map_smoke.add_argument("--timeout", type=int, default=20, help="QEMU time limit in seconds")
    thread_smoke = subparsers.add_parser(
        "thread-smoke", help="test cooperative and timer-preemptive kernel threads with OVMF, then restore the default image"
    )
    thread_smoke.add_argument("--timeout", type=int, default=20, help="QEMU time limit in seconds")
    input_smoke = subparsers.add_parser(
        "input-smoke", help="test UART and PS/2 IRQ input waking the shell with OVMF"
    )
    input_smoke.add_argument("--timeout", type=int, default=30, help="QEMU time limit in seconds")
    fault_smoke = subparsers.add_parser(
        "fault-smoke", help="test fatal exceptions in QEMU, then restore the default image"
    )
    fault_smoke.add_argument("--timeout", type=int, default=10, help="per-test QEMU time limit")
    verify_parallel_parser = subparsers.add_parser(
        "verify-parallel",
        help="run every QEMU smoke concurrently, each in an isolated workdir",
    )
    verify_parallel_parser.add_argument(
        "--jobs",
        type=int,
        # Each worker runs cargo plus QEMU (~256 MiB guest RAM); keep the
        # default conservative for memory-constrained machines.
        default=min(os.cpu_count() or 4, 4),
        help="maximum concurrent smoke workers (default: 4)",
    )
    subparsers.add_parser("run", help="run the ISO with an interactive serial terminal")
    subparsers.add_parser("debug", help="run the ISO paused with a loopback GDB stub")
    args = parser.parse_args()

    try:
        if args.command == "image":
            build_image()
        elif args.command == "run":
            run_interactive()
        elif args.command == "debug":
            run_debug()
        elif args.command == "frame-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            frame_smoke_workflow(args.timeout)
        elif args.command == "storage-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            storage_smoke_workflow(args.timeout)
        elif args.command == "storage-write-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            storage_smoke_workflow(args.timeout, writable=True)
        elif args.command == "storage-rwfs-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            rwfs_storage_smoke_workflow(args.timeout)
        elif args.command == "storage-rwfs-powercut-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            rwfs_power_loss_smoke_workflow(args.timeout)
        elif args.command == "storage-boot-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            rwfs_boot_smoke_workflow(args.timeout)
        elif args.command == "shell-pipeline-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            shell_pipeline_smoke_workflow(args.timeout)
        elif args.command == "random-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            random_smoke_workflow(args.timeout)
        elif args.command == "process-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            process_smoke_workflow(args.timeout)
        elif args.command == "rustz-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            rustz_smoke_workflow(args.timeout)
        elif args.command == "sdk-fs-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            sdk_fs_smoke_workflow(args.timeout)
        elif args.command == "fd0-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            fd0_smoke_workflow(args.timeout)
        elif args.command == "login-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            login_smoke_workflow(args.timeout)
        elif args.command == "diskutil-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            diskutil_smoke_workflow(args.timeout)
        elif args.command == "power-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            power_smoke_workflow(args.timeout)
        elif args.command == "login-delay-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            login_delay_smoke_workflow(args.timeout)
        elif args.command == "userspace-failure-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            userspace_failure_smoke_workflow(args.timeout)
        elif args.command == "user-fault-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            user_fault_smoke_workflow(args.timeout)
        elif args.command == "active-map-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            active_map_smoke_workflow(args.timeout)
        elif args.command == "thread-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            thread_smoke_workflow(args.timeout)
        elif args.command == "input-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            input_smoke_test(args.timeout)
        elif args.command == "fault-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            fault_smoke_workflow(args.timeout)
        elif args.command == "wall-clock-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            uefi_smoke_test(args.timeout, ("wall clock available: CMOS RTC (UTC assumed)",))
        elif args.command == "acpi-shutdown-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            acpi_power_smoke_workflow(args.timeout, "shutdown")
        elif args.command == "acpi-reboot-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            acpi_power_smoke_workflow(args.timeout, "reboot")
        elif args.command == "verify-parallel":
            if args.jobs <= 0:
                raise BuildError("--jobs must be a positive number of workers")
            return verify_parallel(args.jobs)
        elif args.command == "uefi-smoke":
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            uefi_smoke_test(
                args.timeout,
                ("normal-boot userspace passed: init ran, exited, and was reaped before the shell",),
            )
        else:
            if args.timeout <= 0:
                raise BuildError("--timeout must be a positive number of seconds")
            smoke_test(
                args.timeout,
                additional_expected=(
                    "normal-boot userspace passed: init ran, exited, and was reaped before the shell",
                ),
            )
    except (BuildError, OSError, subprocess.CalledProcessError) as error:
        print(f"Rustix boot workflow failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
