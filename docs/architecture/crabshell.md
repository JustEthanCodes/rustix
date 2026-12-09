# Crabshell and the early RAM filesystem

Crabshell is Rustix's first command-line interface. The current implementation is a **kernel-mode bootstrap shell** attached to COM1, not a separate user process. Its command parser is isolated in a separate crate so the same grammar can later be reused by a graphical terminal frontend or by a userspace terminal application.

## Crate boundary

- `crates/crabshell` is an allocation-free `no_std` Rust library. It parses a borrowed command line into a `Command` value and performs no I/O, filesystem access, scheduling, or privilege changes.
- `src/shell.rs` adapts the parser to the kernel serial driver, provides a small line editor, implements commands, and owns the current working-directory node.
- `src/vfs.rs` is a fixed-capacity in-memory filesystem used by the early shell. It is not a disk filesystem and is not persistent.

This is a useful separation now: future terminal frontends can reuse parsing without importing kernel hardware or filesystem code. A future user-mode Crabshell should keep its frontend/parser layer but execute operations through a documented syscall/VFS interface; it must not link the kernel's internal filesystem as a privilege shortcut.

## Build and run

```sh
just test
just image
just smoke
just run
```

`just run` starts a headless q35 QEMU machine under OVMF, connects the guest serial port to the current terminal, and attaches `target/rustix-persistent.img`. On first run, the script creates this dedicated image exclusively and provisions its empty RWFS volume; it never reformats an existing image. Use `Ctrl+C` in the host terminal to stop QEMU. The boot image is `target/rustix.iso`.

The kernel welcomes the user in `/home/rustix`. Standard paths and commands (`ls`, `cd`, `write`, `cat`, etc.) operate on the volatile RAM filesystem. The separate `pfs` commands operate on the persistent RWFS root when `just run` attached and mounted its QEMU disk. Without that disk or a valid volume, boot continues with the RAM shell and reports persistent storage as unavailable. The initial RAM namespace contains `/bin`, `/dev`, `/etc`, `/home/rustix`, `/tmp`, and `/var`; `/etc/motd` explains the distinction. Milestone 6 plans to reverse this default in the userspace shell — RWFS for ordinary paths, the retained volatile `RamFs` reached only through an explicit planned `ramfs` command namespace — so this RAM-first split is transitional, not the target shell contract; the transitional `pfs` namespace is removed when the default flips, not kept as an alias.

## Commands

| Command | Behavior |
|---|---|
| `help` | List available commands and limits. |
| `clear` | Send the ANSI clear-screen/home sequence. |
| `pwd` | Print the absolute working directory. |
| `ls [PATH]` | List a directory; a file path prints that file's name and size. Defaults to the current directory. |
| `cd PATH` | Change to an existing directory. Supports absolute and relative paths, `.`, and `..`. |
| `mkdir PATH` | Create one directory; its parent must already exist. |
| `touch PATH` | Create an empty file, or leave an existing file unchanged. |
| `write PATH TEXT` | Create a file if needed and replace its contents with the remaining line. Matching outer single or double quotes around the text are removed. |
| `append PATH TEXT` | Create a file if needed and append the remaining line. |
| `cp SOURCE DEST` | Copy a file; an existing destination file is replaced. If DEST is an existing directory, the file is copied into it under the source's base name. |
| `mv SOURCE DEST` | Move/rename a file. If DEST is an existing directory, the file is moved into it under the source's base name. Existing targets are never overwritten. |
| `cat PATH` | Print a UTF-8 text file. Binary data is not displayed. |
| `rm PATH` | Remove a file. Directories are rejected; a trailing `/` requires a directory operand. |
| `rmdir PATH` | Remove an empty RAM directory other than the current directory. |
| `pfs status` / `pfs info` | Report whether persistent RWFS is mounted and writable (or read-only recovery / stale, remounting first when stale). |
| `pfs ls` | List the persistent volume root. |
| `pfs cat NAME` | Print a UTF-8 persistent root file up to 4096 bytes. |
| `pfs write NAME TEXT` | Create or atomically replace a persistent root file. |
| `pfs mkdir NAME` | Create a persistent root directory. |
| `pfs rm NAME` / `pfs rmdir NAME` | Remove a persistent root file / empty directory. |

Example:

```text
root@rustix:/home/rustix# mkdir notes
root@rustix:/home/rustix# write notes/hello.txt "hello from Rustix"
root@rustix:/home/rustix# cat notes/hello.txt
hello from Rustix
root@rustix:/home/rustix# cd ..
root@rustix:/home# pwd
/home
```

The grammar intentionally does not yet support quoted paths, escaped paths, variables, pipes, redirection, globbing, command substitution, history, or a process launcher. `pfs` currently accepts one root-level name rather than a filesystem path. Input is a single ASCII line (up to 256 bytes) from COM1's bounded IRQ queue, with polling fallback; PS/2 IRQ bytes are reported as raw scancodes rather than translated into characters. A scancode diagnostic redraws the prompt and any partially typed line.

## RAM filesystem contract

- The root plus at most 31 live entries fit in the fixed 32-node table.
- Path components are limited to 31 UTF-8 bytes; file contents are limited to 1024 bytes each.
- Paths may be absolute or relative and support repeated `/`, `.`, and `..`.
- A trailing `/` on a path operand demands a directory, following POSIX `ENOTDIR` semantics: `file/` never resolves to a regular file, and a trailing separator on a nonexistent destination is an error, not an implicit directory.
- `write` replaces a file; `append` adds bytes; `touch` never truncates. Oversized path-based writes and appends, and appends that would exceed the 1024-byte limit, fail before creating a missing file or mutating existing contents.
- `cp` copies files and replaces an existing destination file; with an existing directory as DEST, the file is copied into it. `mv` moves files only and refuses to overwrite an existing destination; with an existing directory as DEST, the file is moved into it. `rm` handles files only. `rmdir` refuses non-empty directories and the current directory.
- Filesystem allocation is fixed-capacity; errors are reported rather than allocating a heap.
- Every RAM file and directory disappears when the machine resets. RAMFS itself has no block device, journaling, metadata persistence, permission model, links, or concurrent access.

## Initial read-only filesystem backend contract

`src/vfs.rs` defines an allocation-free `ReadOnlyFilesystem` interface independent of an on-disk format. A backend supplies an opaque root/node ID, child lookup, kind-and-size metadata, bounded directory batches copied into caller-owned buffers, and offset-based reads. A read may be short; zero with a non-empty buffer means EOF. Backend node IDs are meaningful only with the backend that issued them.

The volatile `RamFs` implements this interface as the first test backend. Its backend IDs carry a slot generation, so removing an entry invalidates its prior ID even if that fixed-capacity slot is reused. `Vfs` is a bounded mount router: it supports up to eight immutably borrowed mounts, requires `/` first and existing directory mountpoints thereafter, and selects the longest matching mount path. Paths must be absolute, are limited to 256 bytes, normalize repeated `/`, `.` and `..`, and preserve trailing-slash directory checks. Generic VFS names are limited to 255 UTF-8 bytes; the RAMFS backend retains its narrower 31-byte names. Mounts cannot be removed, keeping returned mount-scoped node handles stable.

`ReadOnlyDescriptorTable` is a separate fixed 16-slot contract, reserving descriptor numbers 0–2 and opening files from 3 upward. Each open starts at offset zero; separate opens have independent offsets; `dup` shares the open-file description and offset; reads advance by the returned byte count; and close releases one descriptor reference. It has no seek, write, child-inheritance, console-stream integration, or syscall wiring. Crabshell keeps its standard writable RAMFS commands and adds the separate root-only-name `pfs` interface to RWFS for the QEMU interactive boot; neither the generic VFS nor process syscalls mount RWFS. ROFS remains a read-only test image and is not wired into Crabshell. See [storage.md](storage.md) for the QEMU-only driver and provisioning constraints.

## Tests and limitations

Host-side tests cover path traversal, file create/write/append/copy/move/remove, entry kinds, path rendering, directory emptiness, capacity failures without namespace mutation, and the parser's syntax/arity. The read-only backend and mount router are tested for lookup errors, metadata, longest-prefix routing, normalized paths, mountpoint and capacity errors, bounded directory batches, partial reads/EOF, and stale node IDs after slot reuse. Descriptor tests cover table exhaustion, independent opens, shared duplicate offsets, close, and slot reuse. Tests also cover trailing-separator `ENOTDIR` semantics, `cp`/`mv` into existing directories, and cumulative-capacity prechecks on append. The automated QEMU smoke test checks that the serial shell reaches its prompt; `just input-smoke` additionally exercises UART/PS/2 IRQ wakeup and raw scancode reporting. A separate manual `just run` session exercised `help`, `ls`, `meminfo`, `mkdir`, `cd`, `touch`, `write`, `append`, `cat`, `cp`, `mv`, `rm`, `rmdir`, and `pwd`; `cat` returned the appended text, `cp` replaced an existing destination with source contents, `rmdir` refused a nonempty directory, and `pwd` returned to `/home/rustix` after cleanup. The unsupported `memtest` command produced the expected unknown-command response. These checks do not emulate reboot persistence, exhaustively test shell interactions, or prove isolation. Since the shell runs in ring 0, a parser or filesystem bug can panic the entire kernel. This implementation must not be presented as a secure or POSIX-compliant shell.
