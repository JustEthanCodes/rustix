//! Local account storage formats and first-boot provisioning on RWFS.
//!
//! The on-disk contract is documented in `docs/architecture/accounts.md`:
//! `/etc/passwd` (mode 0644) and `/etc/shadow` (mode 0600, root-owned),
//! plus per-user home directories. This module owns the bounded v1 line
//! formats, their parsers, ID allocation, and the idempotent provisioning
//! that creates the default administrator account on a fresh volume.
//! Password hashing is PBKDF2-HMAC-SHA256 at the recorded cost
//! (`PASSWORD_KDF_ITERATIONS`; primitives live in `crate::crypto`).
//! Provisioned entries start disabled (`!`) until an administrator sets a
//! password through `set_shadow_password`.

use crate::crypto::{constant_time_eq, pbkdf2_hmac_sha256};
use crate::permissions::{Credentials, ROOT_CREDENTIALS};
use crate::rwfs::{CheckpointError, Rwfs, RwfsNode, RwfsNodeKind};

pub const MAX_ACCOUNTS: usize = 32;
/// Bounded size of one whole `/etc/passwd` file. A worst-case line is
/// 32 (name) + 10 (uid) + 10 (gid) + 1 (admin) + 128 (home) + 64 (shell)
/// + separators/placeholder/LF = 253 bytes; budget 256 per account.
pub const ACCOUNT_FILE_CAPACITY: usize = MAX_ACCOUNTS * 256;
/// Bounded size of one whole `/etc/shadow` file. A worst-case line is
/// 32 (name) + 3 (state) + 32 (salt hex) + 64 (hash hex) + separators/LF
/// = 137 bytes; budget 144 per account.
pub const SHADOW_FILE_CAPACITY: usize = MAX_ACCOUNTS * 144;
pub const MAX_ACCOUNT_NAME_BYTES: usize = 32;
pub const MAX_ACCOUNT_HOME_BYTES: usize = 128;
pub const MAX_ACCOUNT_SHELL_BYTES: usize = 64;
/// First regular-user UID/GID (0 is root, 1..=999 reserved for services).
pub const FIRST_REGULAR_ID: u32 = 1000;
/// Name of the first regular account, created as an administrator.
pub const DEFAULT_ADMIN_NAME: &str = "rustix";
/// Planned userspace shell path recorded for every provisioned account.
pub const DEFAULT_SHELL_PATH: &str = "/usr/bin/rustix-shell";
/// Subdirectories created inside every provisioned home (mode 0700).
pub const HOME_SUBDIRECTORIES: [&str; 9] = [
    "Apps",
    "Desktop",
    "Documents",
    "Downloads",
    "Pictures",
    "Videos",
    ".bin",
    ".config",
    ".local",
];

// Root credentials for kernel-internal store operations come from the
// single definition in `crate::permissions` (imported at module top).

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccountsError {
    Filesystem(CheckpointError),
    InvalidPasswd,
    InvalidShadow,
    InvalidPassword,
    DuplicateAccount,
    NoSuchAccount,
    PermissionDenied,
    BufferTooSmall,
    EntropyUnavailable,
    /// Explicit uid in the reserved range (1..1000) on create.
    InvalidId,
    /// Account store files exceed the bounded read window.
    StoreTooLarge,
    /// Account table or uid space is exhausted.
    AccountsFull,
}

impl From<CheckpointError> for AccountsError {
    fn from(error: CheckpointError) -> Self {
        Self::Filesystem(error)
    }
}

/// One parsed `/etc/passwd` record. Fixed buffers keep the table
/// allocation-free; names/homes/shells are length-prefixed byte strings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Account {
    name: [u8; MAX_ACCOUNT_NAME_BYTES],
    name_len: usize,
    pub uid: u32,
    pub gid: u32,
    pub administrator: bool,
    home: [u8; MAX_ACCOUNT_HOME_BYTES],
    home_len: usize,
    shell: [u8; MAX_ACCOUNT_SHELL_BYTES],
    shell_len: usize,
}

impl Account {
    pub fn new(
        name: &str,
        uid: u32,
        gid: u32,
        administrator: bool,
        home: &str,
        shell: &str,
    ) -> Result<Self, AccountsError> {
        let mut account = Account {
            name: [0; MAX_ACCOUNT_NAME_BYTES],
            name_len: 0,
            uid,
            gid,
            administrator,
            home: [0; MAX_ACCOUNT_HOME_BYTES],
            home_len: 0,
            shell: [0; MAX_ACCOUNT_SHELL_BYTES],
            shell_len: 0,
        };
        // Validate before copying (as `ShadowEntry::new` does): after this,
        // `copy_field`'s length check cannot fail.
        validate_account_name(name.as_bytes())?;
        validate_account_home(home.as_bytes())?;
        validate_account_shell(shell.as_bytes())?;
        account.name_len = copy_field(
            &mut account.name,
            name.as_bytes(),
            AccountsError::InvalidPasswd,
        )?;
        account.home_len = copy_field(
            &mut account.home,
            home.as_bytes(),
            AccountsError::InvalidPasswd,
        )?;
        account.shell_len = copy_field(
            &mut account.shell,
            shell.as_bytes(),
            AccountsError::InvalidPasswd,
        )?;
        Ok(account)
    }

    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("")
    }

    pub fn home(&self) -> &str {
        core::str::from_utf8(&self.home[..self.home_len]).unwrap_or("")
    }

    pub fn shell(&self) -> &str {
        core::str::from_utf8(&self.shell[..self.shell_len]).unwrap_or("")
    }

    /// Filesystem credentials for this account. Deliberately carries only
    /// uid/primary gid: `administrator` is an account-store policy flag,
    /// not a file-access input, and is dropped here on purpose.
    pub fn file_credentials(&self) -> Credentials {
        Credentials {
            uid: self.uid,
            primary_gid: self.gid,
        }
    }
}

fn copy_field(
    destination: &mut [u8],
    source: &[u8],
    error: AccountsError,
) -> Result<usize, AccountsError> {
    if source.len() > destination.len() {
        return Err(error);
    }
    destination[..source.len()].copy_from_slice(source);
    Ok(source.len())
}

fn validate_account_name(name: &[u8]) -> Result<(), AccountsError> {
    if name.is_empty()
        || name.len() > MAX_ACCOUNT_NAME_BYTES
        || !name.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'_' || *byte == b'-'
        })
    {
        return Err(AccountsError::InvalidPasswd);
    }
    Ok(())
}

fn validate_account_home(home: &[u8]) -> Result<(), AccountsError> {
    if crate::process::validate_absolute_normalized_path(home, MAX_ACCOUNT_HOME_BYTES) {
        Ok(())
    } else {
        Err(AccountsError::InvalidPasswd)
    }
}

fn validate_account_shell(shell: &[u8]) -> Result<(), AccountsError> {
    if shell.is_empty()
        || shell.len() > MAX_ACCOUNT_SHELL_BYTES
        || shell[0] != b'/'
        || shell.contains(&0)
    {
        return Err(AccountsError::InvalidPasswd);
    }
    Ok(())
}

/// Bounded parsed `/etc/passwd` table.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AccountTable {
    accounts: [Account; MAX_ACCOUNTS],
    count: usize,
}

impl AccountTable {
    pub const fn empty() -> Self {
        Self {
            accounts: [Account {
                name: [0; MAX_ACCOUNT_NAME_BYTES],
                name_len: 0,
                uid: 0,
                gid: 0,
                administrator: false,
                home: [0; MAX_ACCOUNT_HOME_BYTES],
                home_len: 0,
                shell: [0; MAX_ACCOUNT_SHELL_BYTES],
                shell_len: 0,
            }; MAX_ACCOUNTS],
            count: 0,
        }
    }

    pub fn parse(contents: &[u8]) -> Result<Self, AccountsError> {
        let mut table = Self::empty();
        table.parse_into(contents)?;
        Ok(table)
    }

    /// Parse into caller-provided storage, resetting the table first.
    /// Kernel dispatch uses this instead of [`Self::parse`] so the
    /// table is not also materialized as a second stack frame inside
    /// `parse` (the entry-stack overflow in the login smoke).
    pub fn parse_into(&mut self, contents: &[u8]) -> Result<(), AccountsError> {
        *self = Self::empty();
        let table = self;
        for line in contents.split(|byte| *byte == b'\n') {
            if line.is_empty() {
                continue;
            }
            if table.count >= MAX_ACCOUNTS {
                return Err(AccountsError::InvalidPasswd);
            }
            let (fields, field_count) = split_fields(line);
            if field_count != 7 {
                return Err(AccountsError::InvalidPasswd);
            }
            // name:x:uid:gid:admin:home:shell
            if fields[1] != b"x" {
                return Err(AccountsError::InvalidPasswd);
            }
            let uid = parse_decimal(fields[2]).ok_or(AccountsError::InvalidPasswd)?;
            let gid = parse_decimal(fields[3]).ok_or(AccountsError::InvalidPasswd)?;
            let administrator = match fields[4] {
                b"0" => false,
                b"1" => true,
                _ => return Err(AccountsError::InvalidPasswd),
            };
            let name = core::str::from_utf8(fields[0]).map_err(|_| AccountsError::InvalidPasswd)?;
            let home = core::str::from_utf8(fields[5]).map_err(|_| AccountsError::InvalidPasswd)?;
            let shell =
                core::str::from_utf8(fields[6]).map_err(|_| AccountsError::InvalidPasswd)?;
            let account = Account::new(name, uid, gid, administrator, home, shell)?;
            if table.accounts[..table.count]
                .iter()
                .any(|existing| existing.uid == uid || existing.name() == name)
            {
                return Err(AccountsError::InvalidPasswd);
            }
            table.accounts[table.count] = account;
            table.count += 1;
        }
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn accounts(&self) -> &[Account] {
        &self.accounts[..self.count]
    }

    pub fn find_by_name(&self, name: &str) -> Option<&Account> {
        self.accounts()
            .iter()
            .find(|account| account.name() == name)
    }

    pub fn find_by_uid(&self, uid: u32) -> Option<&Account> {
        self.accounts().iter().find(|account| account.uid == uid)
    }

    /// Lowest unused regular ID at or above `FIRST_REGULAR_ID`.
    pub fn next_id(&self) -> Option<u32> {
        let mut candidate = FIRST_REGULAR_ID;
        while self.find_by_uid(candidate).is_some() {
            candidate = candidate.checked_add(1)?;
        }
        Some(candidate)
    }
}

/// Password state for one shadow entry. `Set` stores the raw salt/output
/// bytes; hex encoding lives only in the file format.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PasswordState {
    Disabled,
    Set { salt: [u8; 16], hash: [u8; 32] },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShadowEntry {
    name: [u8; MAX_ACCOUNT_NAME_BYTES],
    name_len: usize,
    pub state: PasswordState,
}

impl ShadowEntry {
    pub fn new(name: &str, state: PasswordState) -> Result<Self, AccountsError> {
        validate_account_name(name.as_bytes())?;
        let mut entry = ShadowEntry {
            name: [0; MAX_ACCOUNT_NAME_BYTES],
            name_len: 0,
            state,
        };
        entry.name_len = copy_field(
            &mut entry.name,
            name.as_bytes(),
            AccountsError::InvalidShadow,
        )?;
        Ok(entry)
    }

    pub fn disabled(name: &str) -> Result<Self, AccountsError> {
        Self::new(name, PasswordState::Disabled)
    }

    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShadowTable {
    entries: [ShadowEntry; MAX_ACCOUNTS],
    count: usize,
}

const EMPTY_SHADOW_ENTRY: ShadowEntry = ShadowEntry {
    name: [0; MAX_ACCOUNT_NAME_BYTES],
    name_len: 0,
    state: PasswordState::Disabled,
};

impl ShadowTable {
    pub const fn empty() -> Self {
        Self {
            entries: [EMPTY_SHADOW_ENTRY; MAX_ACCOUNTS],
            count: 0,
        }
    }

    pub fn parse(contents: &[u8]) -> Result<Self, AccountsError> {
        let mut table = Self::empty();
        table.parse_into(contents)?;
        Ok(table)
    }

    /// Parse into caller-provided storage, resetting the table first.
    /// See `AccountTable::parse_into` for why dispatch avoids `parse`.
    pub fn parse_into(&mut self, contents: &[u8]) -> Result<(), AccountsError> {
        *self = Self::empty();
        let table = self;
        for line in contents.split(|byte| *byte == b'\n') {
            if line.is_empty() {
                continue;
            }
            if table.count >= MAX_ACCOUNTS {
                return Err(AccountsError::InvalidShadow);
            }
            // name:state:salt_hex:hash_hex
            let (fields, field_count) = split_fields(line);
            if field_count != 4 {
                return Err(AccountsError::InvalidShadow);
            }
            let name = core::str::from_utf8(fields[0]).map_err(|_| AccountsError::InvalidShadow)?;
            let state = if fields[1] == b"!" {
                if !fields[2].is_empty() || !fields[3].is_empty() {
                    return Err(AccountsError::InvalidShadow);
                }
                PasswordState::Disabled
            } else if fields[1] == b"set" {
                PasswordState::Set {
                    salt: decode_hex::<16>(fields[2]).ok_or(AccountsError::InvalidShadow)?,
                    hash: decode_hex::<32>(fields[3]).ok_or(AccountsError::InvalidShadow)?,
                }
            } else {
                return Err(AccountsError::InvalidShadow);
            };
            let entry = ShadowEntry::new(name, state)?;
            if table.entries[..table.count]
                .iter()
                .any(|existing| existing.name() == name)
            {
                return Err(AccountsError::InvalidShadow);
            }
            table.entries[table.count] = entry;
            table.count += 1;
        }
        Ok(())
    }

    pub fn entries(&self) -> &[ShadowEntry] {
        &self.entries[..self.count]
    }

    pub fn find_by_name(&self, name: &str) -> Option<&ShadowEntry> {
        self.entries().iter().find(|entry| entry.name() == name)
    }
}

/// Split one line on `:` into at most 7 fields, returning the fields and
/// the true count (which may exceed 7, in which case extras are dropped
/// but counted so callers can reject the line).
fn split_fields<'a>(line: &'a [u8]) -> ([&'a [u8]; 7], usize) {
    let mut fields: [&'a [u8]; 7] = [&[]; 7];
    let mut count = 0usize;
    let mut start = 0usize;
    for index in 0..=line.len() {
        if index == line.len() || line[index] == b':' {
            if count < fields.len() {
                fields[count] = &line[start..index];
            }
            count += 1;
            start = index + 1;
        }
    }
    (fields, count)
}

fn parse_decimal(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() {
        return None;
    }
    let mut value: u32 = 0;
    for byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(u32::from(byte - b'0'))?;
    }
    Some(value)
}

fn decode_hex<const N: usize>(bytes: &[u8]) -> Option<[u8; N]> {
    if bytes.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for (index, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
        let hi = hex_value(pair[0])?;
        let lo = hex_value(pair[1])?;
        out[index] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

struct ArrayWriter<'a> {
    buffer: &'a mut [u8],
    len: usize,
}

impl core::fmt::Write for ArrayWriter<'_> {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        let bytes = text.as_bytes();
        if self.len + bytes.len() > self.buffer.len() {
            return Err(core::fmt::Error);
        }
        self.buffer[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        Ok(())
    }
}

/// Serialize accounts in `/etc/passwd` v1 format into a caller buffer.
pub fn format_passwd(accounts: &[Account], buffer: &mut [u8]) -> Result<usize, AccountsError> {
    let mut writer = ArrayWriter { buffer, len: 0 };
    for account in accounts {
        core::fmt::write(
            &mut writer,
            format_args!(
                "{}:x:{}:{}:{}:{}:{}\n",
                account.name(),
                account.uid,
                account.gid,
                if account.administrator { 1 } else { 0 },
                account.home(),
                account.shell()
            ),
        )
        .map_err(|_| AccountsError::BufferTooSmall)?;
    }
    Ok(writer.len)
}

/// Serialize shadow entries in `/etc/shadow` v1 format into a caller buffer.
pub fn format_shadow(entries: &[ShadowEntry], buffer: &mut [u8]) -> Result<usize, AccountsError> {
    let mut writer = ArrayWriter { buffer, len: 0 };
    let mut hex = [0u8; 64];
    for entry in entries {
        match entry.state {
            PasswordState::Disabled => {
                core::fmt::write(&mut writer, format_args!("{}:!::\n", entry.name()))
                    .map_err(|_| AccountsError::BufferTooSmall)?;
            }
            PasswordState::Set { salt, hash } => {
                encode_hex(&salt, &mut hex[..32]);
                let salt_hex =
                    core::str::from_utf8(&hex[..32]).map_err(|_| AccountsError::BufferTooSmall)?;
                core::fmt::write(
                    &mut writer,
                    format_args!("{}:set:{}:", entry.name(), salt_hex),
                )
                .map_err(|_| AccountsError::BufferTooSmall)?;
                encode_hex(&hash, &mut hex[..64]);
                let hash_hex =
                    core::str::from_utf8(&hex[..64]).map_err(|_| AccountsError::BufferTooSmall)?;
                core::fmt::write(&mut writer, format_args!("{hash_hex}\n"))
                    .map_err(|_| AccountsError::BufferTooSmall)?;
            }
        }
    }
    Ok(writer.len)
}

fn encode_hex(bytes: &[u8], out: &mut [u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for (index, byte) in bytes.iter().enumerate() {
        out[index * 2] = HEX[(byte >> 4) as usize];
        out[index * 2 + 1] = HEX[(byte & 0xf) as usize];
    }
}

/// The two accounts provisioned on a fresh volume: disabled root plus the
/// first regular administrator.
pub fn default_accounts() -> Result<([Account; 2], usize), AccountsError> {
    Ok((
        [
            Account::new("root", 0, 0, true, "/root", DEFAULT_SHELL_PATH)?,
            Account::new(
                DEFAULT_ADMIN_NAME,
                FIRST_REGULAR_ID,
                FIRST_REGULAR_ID,
                true,
                "/home/rustix",
                DEFAULT_SHELL_PATH,
            )?,
        ],
        2,
    ))
}

pub fn default_shadow_entries() -> Result<([ShadowEntry; 2], usize), AccountsError> {
    Ok((
        [
            ShadowEntry::disabled("root")?,
            ShadowEntry::disabled(DEFAULT_ADMIN_NAME)?,
        ],
        2,
    ))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProvisionOutcome {
    AlreadyProvisioned,
    ProvisionedDefault,
}

/// Create the default account layout on a fresh RWFS volume. Idempotent:
/// an existing `/etc/passwd` is never touched, and interrupted provisioning
/// resumes by creating only missing entries (each creation is its own
/// RWFS checkpoint commit).
pub fn ensure_default_accounts<D: crate::block::WritableBlockDevice>(
    fs: &mut Rwfs<D>,
) -> Result<ProvisionOutcome, AccountsError> {
    let root = fs.root_node();
    if let Ok(etc) = fs.lookup(root, "etc", ROOT_CREDENTIALS)
        && fs.lookup(etc, "passwd", ROOT_CREDENTIALS).is_ok()
    {
        return Ok(ProvisionOutcome::AlreadyProvisioned);
    }
    let etc = ensure_dir(fs, root, "etc", 0o022)?;
    let home_root = ensure_dir(fs, root, "home", 0o022)?;
    // System directories are root-owned 0755: normal users may read and
    // execute from them but cannot write (RWFS permission checks).
    let usr = ensure_dir(fs, root, "usr", 0o022)?;
    let _usr_bin = ensure_dir(fs, usr, "bin", 0o022)?;
    let _usr_apps = ensure_dir(fs, usr, "Apps", 0o022)?;
    let _root_home = ensure_dir(fs, root, "root", 0o077)?;
    let var = ensure_dir(fs, root, "var", 0o022)?;
    let _log = ensure_dir(fs, var, "log", 0o022)?;
    let (accounts, account_count) = default_accounts()?;
    let mut passwd = [0u8; 1024];
    let passwd_len = format_passwd(&accounts[..account_count], &mut passwd)?;
    ensure_file(fs, etc, "passwd", 0o022, &passwd[..passwd_len])?;
    let (shadow, shadow_count) = default_shadow_entries()?;
    let mut shadow_bytes = [0u8; 1024];
    let shadow_len = format_shadow(&shadow[..shadow_count], &mut shadow_bytes)?;
    ensure_file(fs, etc, "shadow", 0o077, &shadow_bytes[..shadow_len])?;
    let _user_home = ensure_home_skeleton(
        fs,
        home_root,
        DEFAULT_ADMIN_NAME,
        FIRST_REGULAR_ID,
        FIRST_REGULAR_ID,
    )?;
    Ok(ProvisionOutcome::ProvisionedDefault)
}

fn ensure_dir<D: crate::block::WritableBlockDevice>(
    fs: &mut Rwfs<D>,
    parent: RwfsNode,
    name: &str,
    umask: u16,
) -> Result<RwfsNode, AccountsError> {
    match fs.lookup(parent, name, ROOT_CREDENTIALS) {
        Ok(node) => {
            if fs.metadata(node)?.kind != RwfsNodeKind::Directory {
                return Err(CheckpointError::NotDirectory.into());
            }
            Ok(node)
        }
        Err(CheckpointError::NotFound) => {
            Ok(fs.create_directory(parent, name, ROOT_CREDENTIALS, umask)?)
        }
        Err(error) => Err(error.into()),
    }
}

/// Ensure `/home/Public` exists as a root-owned sticky shared directory
/// (mode 01777): every user may read and add files, and RWFS sticky
/// semantics restrict removal/rename to the entry owner or root.
/// Created when the second regular account is added.
fn ensure_public_directory<D: crate::block::WritableBlockDevice>(
    fs: &mut Rwfs<D>,
    home_root: RwfsNode,
) -> Result<RwfsNode, AccountsError> {
    let node = ensure_dir(fs, home_root, "Public", 0o022)?;
    let identity = fs.metadata(node)?.identity;
    if identity.mode.bits() != 0o1777 || identity.owner_uid != 0 || identity.owner_gid != 0 {
        // 0o1777 is within the accepted mask, so construction cannot fail.
        let mode =
            crate::permissions::FileMode::new(0o1777).map_err(|_| AccountsError::InvalidPasswd)?;
        fs.set_mode(node, ROOT_CREDENTIALS, mode)?;
        fs.set_owner(node, ROOT_CREDENTIALS, 0, 0)?;
    }
    Ok(node)
}

fn ensure_file<D: crate::block::WritableBlockDevice>(
    fs: &mut Rwfs<D>,
    parent: RwfsNode,
    name: &str,
    umask: u16,
    contents: &[u8],
) -> Result<RwfsNode, AccountsError> {
    match fs.lookup(parent, name, ROOT_CREDENTIALS) {
        Ok(node) => {
            if fs.metadata(node)?.kind != RwfsNodeKind::File {
                return Err(CheckpointError::IsDirectory.into());
            }
            Ok(node)
        }
        Err(CheckpointError::NotFound) => {
            Ok(fs.create_file(parent, name, ROOT_CREDENTIALS, umask, contents)?)
        }
        Err(error) => Err(error.into()),
    }
}

/// Recorded password-state token conflict guard: shadow `set` entries are
/// always PBKDF2-HMAC-SHA256 with `PASSWORD_KDF_ITERATIONS` iterations
/// (see `docs/architecture/accounts.md` for the Argon2id future path).
pub const PASSWORD_KDF_ITERATIONS: u32 = 600_000;
/// Accepted password byte-length range (empty and oversized are rejected
/// at set time and never verify).
pub const MIN_PASSWORD_BYTES: usize = 1;
pub const MAX_PASSWORD_BYTES: usize = 128;

/// Set `entry` to a fresh salted hash of `password`. The caller supplies a
/// CSPRNG-generated salt (see `generate_salt`); this function never invents
/// entropy itself. Empty or oversized passwords are rejected.
pub fn set_password(
    entry: &mut ShadowEntry,
    password: &[u8],
    salt: [u8; 16],
) -> Result<(), AccountsError> {
    set_password_iterations(entry, password, salt, PASSWORD_KDF_ITERATIONS)
}

fn set_password_iterations(
    entry: &mut ShadowEntry,
    password: &[u8],
    salt: [u8; 16],
    iterations: u32,
) -> Result<(), AccountsError> {
    if password.len() < MIN_PASSWORD_BYTES || password.len() > MAX_PASSWORD_BYTES {
        return Err(AccountsError::InvalidPassword);
    }
    entry.state = PasswordState::Set {
        salt,
        hash: pbkdf2_hmac_sha256(password, &salt, iterations),
    };
    Ok(())
}

/// Verify `password` against a shadow entry in constant time (for equal
/// lengths). Disabled entries and out-of-policy passwords never verify.
pub fn verify_password(entry: &ShadowEntry, password: &[u8]) -> bool {
    verify_password_iterations(entry, password, PASSWORD_KDF_ITERATIONS)
}

fn verify_password_iterations(entry: &ShadowEntry, password: &[u8], iterations: u32) -> bool {
    if password.len() < MIN_PASSWORD_BYTES || password.len() > MAX_PASSWORD_BYTES {
        return false;
    }
    let PasswordState::Set { salt, hash } = entry.state else {
        return false;
    };
    let candidate = pbkdf2_hmac_sha256(password, &salt, iterations);
    constant_time_eq(&candidate, &hash)
}

/// Authenticate `name`/`password` against parsed tables at the recorded
/// v1 cost. `NoSuchAccount` covers unknown names and passwd entries with
/// no shadow record; `PermissionDenied` covers wrong/disabled passwords
/// and direct-root attempts (recovery is a separate future path). Callers
/// map these to distinct errnos, so the failure kind is not collapsed.
pub fn authenticate(
    passwd: &AccountTable,
    shadow: &ShadowTable,
    name: &str,
    password: &[u8],
) -> Result<Account, AccountsError> {
    authenticate_iterations(passwd, shadow, name, password, PASSWORD_KDF_ITERATIONS)
}

fn authenticate_iterations(
    passwd: &AccountTable,
    shadow: &ShadowTable,
    name: &str,
    password: &[u8],
    iterations: u32,
) -> Result<Account, AccountsError> {
    if name == "root" {
        return Err(AccountsError::PermissionDenied);
    }
    let account = passwd
        .find_by_name(name)
        .ok_or(AccountsError::NoSuchAccount)?;
    let entry = shadow
        .find_by_name(name)
        .ok_or(AccountsError::NoSuchAccount)?;
    if verify_password_iterations(entry, password, iterations) {
        Ok(*account)
    } else {
        Err(AccountsError::PermissionDenied)
    }
}

/// Whether `sudo_exec` may elevate: the account exists, is an
/// administrator, and its password just verified.
pub fn can_sudo(account: Option<&Account>, password_verified: bool) -> bool {
    password_verified && account.is_some_and(|account| account.administrator)
}

/// Bounded per-username verification-failure table for login delay policy.
/// Round-robin eviction: the 9th distinct name replaces the oldest slot
/// (cursor order), which resets that name's accumulated count — a known,
/// accepted limit of the bounded v1 table. Pure logic (no spin delays);
/// the dispatcher applies `login_delay_shift` counts itself.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LoginFailureTable {
    entries: [LoginFailureEntry; 8],
    cursor: usize,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct LoginFailureEntry {
    name: [u8; 32],
    name_len: u8,
    count: u32,
}

const LOGIN_FAILURE_EMPTY: LoginFailureEntry = LoginFailureEntry {
    name: [0; 32],
    name_len: 0,
    count: 0,
};

impl LoginFailureTable {
    pub const fn new() -> Self {
        Self {
            entries: [LOGIN_FAILURE_EMPTY; 8],
            cursor: 0,
        }
    }

    fn slot_for(&self, name: &[u8]) -> Option<usize> {
        let key_len = name.len().min(32);
        self.entries.iter().position(|entry| {
            entry.name_len as usize == key_len && entry.name[..key_len] == name[..key_len]
        })
    }

    /// Record one failed verification for `name`; returns the new count.
    pub fn record_failure(&mut self, name: &[u8]) -> u32 {
        let key_len = name.len().min(32);
        let slot = self.slot_for(name).unwrap_or_else(|| {
            let slot = self.cursor % self.entries.len();
            self.cursor = self.cursor.wrapping_add(1);
            self.entries[slot] = LOGIN_FAILURE_EMPTY;
            slot
        });
        let entry = &mut self.entries[slot];
        entry.name[..key_len].copy_from_slice(&name[..key_len]);
        entry.name_len = key_len as u8;
        entry.count = entry.count.saturating_add(1);
        entry.count
    }

    /// Clear the failure count for `name` (successful verification).
    pub fn reset(&mut self, name: &[u8]) {
        let key_len = name.len().min(32);
        for entry in &mut self.entries {
            if entry.name_len as usize == key_len && entry.name[..key_len] == name[..key_len] {
                entry.count = 0;
            }
        }
    }

    pub fn count_for(&self, name: &[u8]) -> u32 {
        self.slot_for(name)
            .map(|slot| self.entries[slot].count)
            .unwrap_or(0)
    }
}

/// Spin-loop shift for a failure count: no delay below 3 failures, then
/// `20 + (count - 3)` capped at shift 26.
pub const fn login_delay_shift(count: u32) -> Option<u32> {
    if count < 3 {
        None
    } else {
        let over = count - 3;
        Some(20 + if over > 6 { 6 } else { over })
    }
}

/// Format one sudo audit line (`uid=<n> cmd=<path> result=ok|fail\n`) into
/// `buffer`, returning the byte length. The command path is the only
/// caller-controlled data logged — never argv or passwords.
pub fn format_sudo_audit_line(
    uid: u32,
    path: &str,
    succeeded: bool,
    buffer: &mut [u8],
) -> Result<usize, AccountsError> {
    let mut len = 0usize;
    let mut push = |bytes: &[u8]| -> Result<(), AccountsError> {
        if len + bytes.len() > buffer.len() {
            return Err(AccountsError::BufferTooSmall);
        }
        buffer[len..len + bytes.len()].copy_from_slice(bytes);
        len += bytes.len();
        Ok(())
    };
    push(b"uid=")?;
    let mut digits = [0u8; 10];
    let mut value = uid;
    let mut digit_count = 0usize;
    loop {
        digits[digit_count] = b'0' + (value % 10) as u8;
        digit_count += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    for index in (0..digit_count).rev() {
        let digit = [digits[index]];
        push(&digit)?;
    }
    push(b" cmd=")?;
    push(path.as_bytes())?;
    push(if succeeded {
        b" result=ok\n".as_slice()
    } else {
        b" result=fail\n".as_slice()
    })?;
    Ok(len)
}

/// Append one audit line to `/var/log/sudo.log` on the mounted volume,
/// creating the file (mode 0644) if needed. `staging` is caller-owned
/// scratch at least as large as the resulting log; whole-file replacement
/// goes through it, as RWFS append is replacement-based.
pub fn append_sudo_audit<D: crate::block::WritableBlockDevice>(
    fs: &mut Rwfs<D>,
    uid: u32,
    path: &str,
    succeeded: bool,
    staging: &mut [u8],
) -> Result<(), AccountsError> {
    let log_dir = fs.resolve_path("/", "/var/log", ROOT_CREDENTIALS)?;
    let node = match fs.lookup(log_dir, "sudo.log", ROOT_CREDENTIALS) {
        Ok(node) => node,
        Err(CheckpointError::NotFound) => {
            fs.create_file(log_dir, "sudo.log", ROOT_CREDENTIALS, 0o644, b"")?
        }
        Err(error) => return Err(AccountsError::Filesystem(error)),
    };
    let mut line = [0u8; 512];
    let line_len = format_sudo_audit_line(uid, path, succeeded, &mut line)?;
    let size = fs.metadata(node)?.size as usize;
    if size > 900_000 {
        return Err(AccountsError::StoreTooLarge);
    }
    if size + line_len > staging.len() {
        return Err(AccountsError::BufferTooSmall);
    }
    let read = fs.read_file(node, ROOT_CREDENTIALS, 0, &mut staging[..size])?;
    if read != size {
        return Err(AccountsError::StoreTooLarge);
    }
    staging[size..size + line_len].copy_from_slice(&line[..line_len]);
    fs.replace_file(node, ROOT_CREDENTIALS, &staging[..size + line_len])?;
    Ok(())
}

/// Read and parse `/etc/passwd` + `/etc/shadow` with root credentials,
/// returning the parsed tables and both file nodes for atomic replacement.
pub fn read_account_tables<D: crate::block::WritableBlockDevice>(
    fs: &mut Rwfs<D>,
) -> Result<(AccountTable, ShadowTable, RwfsNode, RwfsNode), AccountsError> {
    let root = fs.root_node();
    // Only a genuinely missing store path is `NoSuchAccount`; other lookup
    // failures mean a corrupt volume and stay visible as filesystem errors.
    let missing_or_fs = |error: CheckpointError| match error {
        CheckpointError::NotFound => AccountsError::NoSuchAccount,
        other => AccountsError::Filesystem(other),
    };
    let etc = fs
        .lookup(root, "etc", ROOT_CREDENTIALS)
        .map_err(missing_or_fs)?;
    let passwd_node = fs
        .lookup(etc, "passwd", ROOT_CREDENTIALS)
        .map_err(missing_or_fs)?;
    let shadow_node = fs
        .lookup(etc, "shadow", ROOT_CREDENTIALS)
        .map_err(missing_or_fs)?;
    let mut passwd_bytes = [0u8; ACCOUNT_FILE_CAPACITY];
    let passwd_len = fs
        .read_file(passwd_node, ROOT_CREDENTIALS, 0, &mut passwd_bytes)
        .map_err(AccountsError::Filesystem)?;
    let mut shadow_bytes = [0u8; SHADOW_FILE_CAPACITY];
    let shadow_len = fs
        .read_file(shadow_node, ROOT_CREDENTIALS, 0, &mut shadow_bytes)
        .map_err(AccountsError::Filesystem)?;
    // read_file returns a short count only at EOF; a full buffer means the
    // file may be larger than the bounded read window — fail closed.
    if passwd_len == passwd_bytes.len() || shadow_len == shadow_bytes.len() {
        return Err(AccountsError::StoreTooLarge);
    }
    // Parse into locals (not via `parse`, which would materialize a
    // second full table frame) — this runs on the bounded syscall
    // entry stack.
    let mut passwd_table = AccountTable::empty();
    passwd_table.parse_into(&passwd_bytes[..passwd_len])?;
    let mut shadow_table = ShadowTable::empty();
    shadow_table.parse_into(&shadow_bytes[..shadow_len])?;
    Ok((passwd_table, shadow_table, passwd_node, shadow_node))
}

/// Set `name`'s password on the mounted volume (root credentials; the
/// caller is responsible for authorizing the request). The shadow file is
/// replaced atomically through RWFS whole-file replacement.
pub fn set_shadow_password<D: crate::block::WritableBlockDevice>(
    fs: &mut Rwfs<D>,
    name: &str,
    password: &[u8],
    salt: [u8; 16],
) -> Result<(), AccountsError> {
    set_shadow_password_iterations(fs, name, password, salt, PASSWORD_KDF_ITERATIONS)
}

fn set_shadow_password_iterations<D: crate::block::WritableBlockDevice>(
    fs: &mut Rwfs<D>,
    name: &str,
    password: &[u8],
    salt: [u8; 16],
    iterations: u32,
) -> Result<(), AccountsError> {
    let (passwd, mut shadow, _passwd_node, shadow_node) = read_account_tables(fs)?;
    if passwd.find_by_name(name).is_none() {
        return Err(AccountsError::NoSuchAccount);
    }
    let Some(entry) = shadow
        .entries
        .iter_mut()
        .take(shadow.count)
        .find(|existing| existing.name() == name)
    else {
        return Err(AccountsError::NoSuchAccount);
    };
    set_password_iterations(entry, password, salt, iterations)?;
    let mut contents = [0u8; SHADOW_FILE_CAPACITY];
    let len = format_shadow(&shadow.entries[..shadow.count], &mut contents)?;
    fs.replace_file(shadow_node, ROOT_CREDENTIALS, &contents[..len])
        .map_err(AccountsError::Filesystem)
}

fn ensure_home_skeleton<D: crate::block::WritableBlockDevice>(
    fs: &mut Rwfs<D>,
    home_root: RwfsNode,
    name: &str,
    owner_uid: u32,
    owner_gid: u32,
) -> Result<RwfsNode, AccountsError> {
    // Homes are created with root credentials (the parent /home is not
    // user-writable), then chowned to the account owner.
    let home = ensure_dir(fs, home_root, name, 0o077)?;
    fs.set_owner(home, ROOT_CREDENTIALS, owner_uid, owner_gid)?;
    for subdir in HOME_SUBDIRECTORIES {
        let node = ensure_dir(fs, home, subdir, 0o077)?;
        fs.set_owner(node, ROOT_CREDENTIALS, owner_uid, owner_gid)?;
    }
    Ok(home)
}

/// Create an account on the mounted volume (root credentials; the caller
/// authorizes). `uid == 0` requests automatic allocation at the lowest
/// free regular ID; explicit UIDs below `FIRST_REGULAR_ID` are reserved
/// and rejected. `password == None` creates a disabled account. Creates
/// the home skeleton first (an inode-exhaustion failure then leaves only
/// orphan directories, never a half-created account), then writes passwd,
/// then shadow; every step is an individual RWFS commit, and any
/// interruption fails closed (a passwd entry without shadow cannot
/// authenticate). Adding the second regular account also creates
/// `/home/Public` (see `ensure_public_directory`).
pub fn create_account_on_fs<D: crate::block::WritableBlockDevice>(
    fs: &mut Rwfs<D>,
    name: &str,
    password: Option<&[u8]>,
    uid: u32,
    administrator: bool,
    salt: [u8; 16],
) -> Result<Account, AccountsError> {
    create_account_iterations(
        fs,
        name,
        password,
        uid,
        administrator,
        salt,
        PASSWORD_KDF_ITERATIONS,
    )
}

fn create_account_iterations<D: crate::block::WritableBlockDevice>(
    fs: &mut Rwfs<D>,
    name: &str,
    password: Option<&[u8]>,
    requested_uid: u32,
    administrator: bool,
    salt: [u8; 16],
    iterations: u32,
) -> Result<Account, AccountsError> {
    if let Some(password) = password
        && (password.is_empty() || password.len() > MAX_PASSWORD_BYTES)
    {
        return Err(AccountsError::InvalidPassword);
    }
    // Length guard only: `Account::new` below runs the full validation, and
    // this bound keeps the home-path derivation under its buffer size.
    if name.len() > MAX_ACCOUNT_NAME_BYTES {
        return Err(AccountsError::InvalidPasswd);
    }
    let (mut passwd, mut shadow, passwd_node, shadow_node) = read_account_tables(fs)?;
    if passwd.find_by_name(name).is_some() || shadow.find_by_name(name).is_some() {
        return Err(AccountsError::DuplicateAccount);
    }
    let uid = if requested_uid == 0 {
        passwd.next_id().ok_or(AccountsError::AccountsFull)?
    } else if requested_uid < FIRST_REGULAR_ID {
        return Err(AccountsError::InvalidId);
    } else if passwd.find_by_uid(requested_uid).is_some() {
        return Err(AccountsError::DuplicateAccount);
    } else {
        requested_uid
    };
    let mut home_bytes = [0u8; MAX_ACCOUNT_HOME_BYTES];
    home_bytes[..6].copy_from_slice(b"/home/");
    home_bytes[6..6 + name.len()].copy_from_slice(name.as_bytes());
    let home = core::str::from_utf8(&home_bytes[..6 + name.len()])
        .map_err(|_| AccountsError::InvalidPasswd)?;
    let account = Account::new(name, uid, uid, administrator, home, DEFAULT_SHELL_PATH)?;
    let state = match password {
        None => PasswordState::Disabled,
        Some(password) => PasswordState::Set {
            salt,
            hash: pbkdf2_hmac_sha256(password, &salt, iterations),
        },
    };
    let entry = ShadowEntry::new(name, state)?;
    if passwd.count >= MAX_ACCOUNTS || shadow.count >= MAX_ACCOUNTS {
        return Err(AccountsError::AccountsFull);
    }
    // Skeleton first: creating ~11 inodes is the step that can run the
    // volume out of inodes, and it must fail before any account record
    // exists. An orphan skeleton from a later failure is harmless —
    // creation is idempotent and a retry reuses it.
    let home_root = ensure_dir(fs, fs.root_node(), "home", 0o022)?;
    ensure_home_skeleton(fs, home_root, name, uid, uid)?;
    let creates_second_regular = passwd.accounts[..passwd.count]
        .iter()
        .any(|existing| existing.uid != 0);
    if creates_second_regular {
        ensure_public_directory(fs, home_root)?;
    }
    passwd.accounts[passwd.count] = account;
    passwd.count += 1;
    let mut contents = [0u8; ACCOUNT_FILE_CAPACITY];
    let len = format_passwd(&passwd.accounts[..passwd.count], &mut contents)?;
    fs.replace_file(passwd_node, ROOT_CREDENTIALS, &contents[..len])
        .map_err(AccountsError::Filesystem)?;
    shadow.entries[shadow.count] = entry;
    shadow.count += 1;
    let len = format_shadow(&shadow.entries[..shadow.count], &mut contents)?;
    fs.replace_file(shadow_node, ROOT_CREDENTIALS, &contents[..len])
        .map_err(AccountsError::Filesystem)?;
    Ok(account)
}

/// Remove an account's passwd+shadow entries. The home directory is
/// preserved (removal disables login; it does not delete files). Root
/// cannot be removed.
pub fn remove_account_on_fs<D: crate::block::WritableBlockDevice>(
    fs: &mut Rwfs<D>,
    name: &str,
) -> Result<(), AccountsError> {
    let (passwd, shadow, passwd_node, shadow_node) = read_account_tables(fs)?;
    let Some(index) = passwd
        .accounts()
        .iter()
        .position(|account| account.name() == name)
    else {
        return Err(AccountsError::NoSuchAccount);
    };
    if passwd.accounts()[index].uid == 0 {
        return Err(AccountsError::PermissionDenied);
    }
    let mut remaining_passwd = [passwd.accounts()[0]; MAX_ACCOUNTS];
    let mut remaining_count = 0usize;
    for (position, account) in passwd.accounts().iter().enumerate() {
        if position != index {
            remaining_passwd[remaining_count] = *account;
            remaining_count += 1;
        }
    }
    let mut contents = [0u8; ACCOUNT_FILE_CAPACITY];
    let len = format_passwd(&remaining_passwd[..remaining_count], &mut contents)?;
    fs.replace_file(passwd_node, ROOT_CREDENTIALS, &contents[..len])
        .map_err(AccountsError::Filesystem)?;
    let mut remaining_shadow = [EMPTY_SHADOW_ENTRY; MAX_ACCOUNTS];
    let mut shadow_count = 0usize;
    for entry in shadow.entries() {
        if entry.name() != name {
            remaining_shadow[shadow_count] = *entry;
            shadow_count += 1;
        }
    }
    let len = format_shadow(&remaining_shadow[..shadow_count], &mut contents)?;
    fs.replace_file(shadow_node, ROOT_CREDENTIALS, &contents[..len])
        .map_err(AccountsError::Filesystem)
}

/// Grant or revoke administrator status in `/etc/passwd`.
pub fn set_account_admin_on_fs<D: crate::block::WritableBlockDevice>(
    fs: &mut Rwfs<D>,
    name: &str,
    administrator: bool,
) -> Result<(), AccountsError> {
    let (mut passwd, _shadow, passwd_node, _shadow_node) = read_account_tables(fs)?;
    let Some(account) = passwd
        .accounts
        .iter_mut()
        .take(passwd.count)
        .find(|account| account.name() == name)
    else {
        return Err(AccountsError::NoSuchAccount);
    };
    account.administrator = administrator;
    let mut contents = [0u8; ACCOUNT_FILE_CAPACITY];
    let len = format_passwd(&passwd.accounts[..passwd.count], &mut contents)?;
    fs.replace_file(passwd_node, ROOT_CREDENTIALS, &contents[..len])
        .map_err(AccountsError::Filesystem)
}

#[cfg(test)]
#[path = "accounts/tests.rs"]
mod tests;
