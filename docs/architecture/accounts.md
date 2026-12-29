# Local accounts and credentials on RWFS

Milestone 6b stores local accounts on the persistent RWFS volume. This
document is the format contract for the account files; login, `sudo`, and
`userctl` are implemented through the kernel-mediated mechanisms described
at the end. Accounts provisioned at first boot start with **disabled**
passwords until a password is set through the root-only `set_password`
syscall (22).

## Files

| Path | Mode | Owner | Contents |
| --- | --- | --- | --- |
| `/etc/passwd` | `0644` | root | Readable account metadata, one line per account. |
| `/etc/shadow` | `0600` | root | Password state per account; never world-readable. |
| `/home/<name>/` | `0700` | the account | Private home directory (see skeleton below). |
| `/root/` | `0700` | root | Root's home directory. |

`/etc` and `/home` are root-owned directories (`0755`). Password hashes only
ever live in `/etc/shadow`; `/etc/passwd` carries an `x` placeholder in the
password field position of the v1 line format below, mirroring Unix
custom, and never a hash.

## `/etc/passwd` format (v1)

One account per line, LF-terminated, at most 16 accounts, each line at most
255 bytes:

```text
name:x:uid:gid:admin:home:shell
root:x:0:0:1:/root:/usr/bin/rustix-shell
rustix:x:1000:1000:1:/home/rustix:/usr/bin/rustix-shell
```

- `name`: 1–32 bytes of `[a-z0-9_-]`, unique.
- `uid`/`gid`: decimal `u32`. UID/GID 0 is root; 1–999 are reserved for
  future system/service accounts; regular users start at **1000** and are
  allocated the lowest unused ID ≥ 1000 (`next_id`). Each account's primary
  group initially equals its UID.
- `admin`: `1` for administrators (may use `sudo_exec`, syscall 26),
  `0` otherwise. The first regular account is created as an administrator.
- `home`: absolute normalized path (`/home/<name>` for regular users).
- `shell`: absolute path of the login shell program; the userspace shell
  built in M6b is installed by init as `/usr/bin/rustix-shell`, and login
  execs this field after `chdir` to the account's home.

Duplicate names or UIDs, malformed fields, or bad homes reject the whole
file (`AccountsError`) — account loading fails closed rather than guessing.

## `/etc/shadow` format (v1)

One entry per account, same order as `/etc/passwd` when provisioned:

```text
name:state:salt_hex:hash_hex
```

- `state` is `!` (disabled: no password can authenticate) or `set`.
- For `set`, `salt_hex` is 32 lowercase hex chars (16-byte salt from the
  kernel CSPRNG) and `hash_hex` is 64 lowercase hex chars (32-byte output
  of PBKDF2-HMAC-SHA256 with 600,000 iterations — the v1 `set` parameters,
  recorded in code as `PASSWORD_KDF_ITERATIONS`).
- For `!`, salt and hash fields are empty.

**No plaintext passwords are ever stored**, and shadow updates go through
RWFS whole-file replacement, so a crash during an update leaves either the
old or the new file — never a torn one.

Password hashing is implemented in `accounts.rs` (`set_password` /
`verify_password`, constant-time comparison, 1–128-byte passwords) with
SHA-256/HMAC/PBKDF2 written in-tree — no new dependencies — and pinned by
FIPS/RFC known-answer tests. PBKDF2-HMAC-SHA256 at 600k iterations was
chosen over Argon2id for v1 because it is memoryless and therefore fits
kernel dispatch (current heap is ~1 MiB), while a memory-hard Argon2id
needs a frame-backed scratch allocation designed for the dispatch context;
if that lands, it will use a new `set2` shadow state token rather than
reinterpreting `set`, and parameters can then be raised without ambiguity.
Provisioning writes only `!` entries; passwords are set afterwards through
the root-only `set_password` syscall (see below), so a freshly provisioned
account cannot authenticate until an administrator sets its password.

## First-boot provisioning

`accounts::ensure_default_accounts` runs at boot immediately after a
successful RWFS mount (QEMU `qemu-storage` path):

1. If `/etc/passwd` already exists, provisioning is a no-op
   (`AlreadyProvisioned`) — existing account files are never overwritten,
   reformatted, or auto-repaired.
2. Otherwise it creates, as root: `/etc` (0755), `/home` (0755), `/root`
   (0700), the two default account lines (`root` disabled, plus the first
   regular administrator `rustix` UID/GID 1000, also disabled), and
   `/home/rustix` (0700) with the standard skeleton subdirectories
   `Apps`, `Desktop`, `Documents`, `Downloads`, `Pictures`, `Videos`,
   `.bin`, `.config`, `.local` (all 0700), plus `/var/log` (0755) for the
   sudo audit log — 18 of RWFS's 128 inodes.
3. Every creation is an individual RWFS checkpoint commit, so an
   interrupted provisioning resumes by creating only what is missing
   (`ensure_dir`/`ensure_file` skip existing entries).
4. Provisioning failure is reported on the serial console and boot
   continues with the existing volume state; the account loader fails
   closed on missing/malformed files.

The account-creation/sudo integration exercise is gated by the explicit
`probe-account-sudo` feature and runs only in the disposable QEMU SDK storage
smoke. It is not part of the ordinary init path and never creates or resets a
known-password account on a normal boot.

## Kernel-mediated credential verification (implemented)

The login prompt is an unprivileged userspace program (`crates/rustix-login`)
that never reads `/etc/shadow` itself. The implemented mechanism:

- `verify_credentials` (syscall 21) takes username + password candidate
  from the login process, reads `/etc/passwd` + `/etc/shadow` **in the
  kernel**, verifies the PBKDF2 hash, applies the failure-delay policy
  (per-username counters in kernel dispatch; increasing spin delays from
  the third failure — tick-based delays replace the spin when login runs
  in a scheduled context), and on success returns the account's UID/GID
  **and adopts that identity as the caller's recorded credentials** in
  the same kernel operation, so password proof and identity transition
  are atomic from the caller's perspective. Direct `root` authentication
  always fails (`-EACCES`); `root` exists in the files for service
  ownership and future recovery.
- The login program then execs the target program by path with the
  verified identity already in effect (exec preserves credentials), so
  the session runs as the authenticated user — proven in `just
  login-smoke`: after verification the login process's own attempt to
  open `/etc/shadow` is denied (0600 root-owned), while the exec'd
  sample runs normally. Interim limitation: the kernel-launched login
  process itself starts with root credentials (it is the trusted boot
  process, like init), so before a successful verify it could read the
  shadow file; dropping the pre-auth login identity to an unprivileged
  placeholder is future hardening.
- `set_password` (syscall 22, root callers only) is the kernel primitive
  for setting passwords: kernel-generated CSPRNG salt, atomic shadow
  replacement.
- `sudo`/`userctl` authorization reuses the same kernel-side pattern
  (implemented): `sudo_exec` (syscall 26) verifies the invoking
  administrator's password in-kernel (shared failure counters/delays),
  appends an audit line to `/var/log/sudo.log` (uid + command path +
  result only — never argv or passwords; audit failure aborts the
  elevation), then execs an absolute trusted path (`/usr/bin/...` or
  `/bin/...` only) with root credentials, restoring the caller's
  identity if the exec fails to load. Account lifecycle operations
  (`create_account`/`remove_account`/`set_account_admin`, syscalls
  23–25) are root-only kernel operations on the formats above; the
  `rustix-userctl` program is their user-facing driver. RWFS has no
  setuid/setgid bits to lean on, so elevation exists only inside these
  kernel-mediated paths.

Filesystem dispatch authorizes every operation with the calling process's
recorded credentials, exactly as RWFS permissions enforce them.

Note: the kernel (ring-0) shell intentionally runs as root
(`SHELL_CREDENTIALS` in `src/shell.rs`) and never passes through accounts;
the login-delay fallback to the kernel shell therefore lands as root. This
is an explicit decision under the documented ring-0 non-isolation policy,
not an authenticated login.

## Account recovery policy (M6b decision; media mechanics are Milestone 11)

The recovery design decided here, with the media mechanics deferred to
the Milestone 11 installer/boot layout:

- Designated, administrator-controlled recovery media boots a separate
  recovery environment that mounts the RWFS volume and resets any local
  account — including an administrator account — through the existing
  root-only `set_password` primitive (syscall 22), run in the recovery
  environment's trusted boot context the way init/login already run as
  the trusted boot processes.
- The initial design has **no separate recovery secret**: possession of
  the media is the authority. Losing control of the media is therefore
  equivalent to losing every account, by design.
- Recovery media by itself does **not** protect against physical
  attackers: anyone who can boot alternate media or read the disk
  directly can read or replace files offline, and Rustix has no disk
  encryption or secure boot yet (both are Milestone 11). The media must
  be physically controlled like a root password written down.
- There is deliberately **no recovery backdoor reachable from a normal
  boot**: normal login still refuses direct root authentication and
  `set_password` stays root-only, so no unauthenticated reset path
  exists in the installed system. In particular, no boot-mode flag or
  alternate-boot password bypass will be added until the installer
  defines what booting the recovery environment physically means.
