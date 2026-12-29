use super::*;
use crate::block::{BlockDevice, BlockGeometry, BlockIoError, WritableBlockDevice};
use crate::crypto::{generate_salt, Sha256};

const TEST_DISK_SECTORS: usize = 160;

struct MemoryDisk {
    sectors: [[u8; crate::rwfs::RWFS_SECTOR_SIZE]; TEST_DISK_SECTORS],
    stable: [[u8; crate::rwfs::RWFS_SECTOR_SIZE]; TEST_DISK_SECTORS],
}

fn empty_disk() -> MemoryDisk {
    MemoryDisk {
        sectors: [[0; crate::rwfs::RWFS_SECTOR_SIZE]; TEST_DISK_SECTORS],
        stable: [[0; crate::rwfs::RWFS_SECTOR_SIZE]; TEST_DISK_SECTORS],
    }
}

impl BlockDevice for MemoryDisk {
    fn geometry(&self) -> BlockGeometry {
        BlockGeometry::new(
            crate::rwfs::RWFS_SECTOR_SIZE as u32,
            TEST_DISK_SECTORS as u64,
            crate::rwfs::RWFS_SECTOR_SIZE as u32,
        )
        .unwrap()
    }

    unsafe fn read_blocks_unchecked(
        &mut self,
        lba: u64,
        output: &mut [u8],
    ) -> Result<(), BlockIoError> {
        let start = lba as usize;
        for (index, chunk) in output
            .chunks_exact_mut(crate::rwfs::RWFS_SECTOR_SIZE)
            .enumerate()
        {
            chunk.copy_from_slice(&self.sectors[start + index]);
        }
        Ok(())
    }
}

impl WritableBlockDevice for MemoryDisk {
    fn is_write_protected(&self) -> bool {
        false
    }

    fn supports_flush(&self) -> bool {
        true
    }

    unsafe fn write_blocks_unchecked(
        &mut self,
        lba: u64,
        input: &[u8],
    ) -> Result<(), BlockIoError> {
        let start = lba as usize;
        for (index, chunk) in input
            .chunks_exact(crate::rwfs::RWFS_SECTOR_SIZE)
            .enumerate()
        {
            self.sectors[start + index].copy_from_slice(chunk);
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), BlockIoError> {
        self.stable = self.sectors;
        Ok(())
    }
}

fn read_account_file(fs: &mut Rwfs<MemoryDisk>, path: &str) -> ([u8; 1024], usize) {
    let node = fs
        .resolve_path("/", path, ROOT_CREDENTIALS)
        .expect("account file resolves");
    let mut buffer = [0u8; 1024];
    let len = fs
        .read_file(node, ROOT_CREDENTIALS, 0, &mut buffer)
        .expect("account file reads");
    (buffer, len)
}

#[test]
fn passwd_format_parse_roundtrip_and_lookup() {
    let (accounts, count) = default_accounts().unwrap();
    let mut buffer = [0u8; 1024];
    let len = format_passwd(&accounts[..count], &mut buffer).unwrap();
    assert_eq!(
        &buffer[..len],
        b"root:x:0:0:1:/root:/usr/bin/rustix-shell\n\
              rustix:x:1000:1000:1:/home/rustix:/usr/bin/rustix-shell\n"
    );
    let table = AccountTable::parse(&buffer[..len]).unwrap();
    assert_eq!(table.len(), 2);
    let rustix = table.find_by_name("rustix").unwrap();
    assert_eq!(rustix.uid, 1000);
    assert_eq!(rustix.file_credentials().primary_gid, 1000);
    assert!(rustix.administrator);
    assert_eq!(table.find_by_uid(0).unwrap().name(), "root");
    assert_eq!(table.next_id(), Some(1001));
    assert!(table.find_by_name("missing").is_none());
    assert!(AccountTable::parse(b"").unwrap().is_empty());
}

#[test]
fn passwd_parser_rejects_malformed_and_duplicate_records() {
    for (contents, expected) in [
        (&b"rustix:x:1000\n"[..], AccountsError::InvalidPasswd),
        (
            &b"rustix:x:abc:1000:1:/home/rustix:/bin/sh\n"[..],
            AccountsError::InvalidPasswd,
        ),
        (
            &b"rustix:x:1000:1000:2:/home/rustix:/bin/sh\n"[..],
            AccountsError::InvalidPasswd,
        ),
        (
            &b"Rustix:x:1000:1000:1:/home/rustix:/bin/sh\n"[..],
            AccountsError::InvalidPasswd,
        ),
        (
            &b"rustix:x:1000:1000:1:relative:/bin/sh\n"[..],
            AccountsError::InvalidPasswd,
        ),
        (
            &b"rustix:y:1000:1000:1:/home/rustix:/bin/sh\n"[..],
            AccountsError::InvalidPasswd,
        ),
        (
            &b"rustix:x:1000:1000:1:/home/rustix:/bin/sh\nrustix:x:1001:1001:0:/home/r2:/bin/sh\n"
                [..],
            AccountsError::InvalidPasswd,
        ),
        (
            &b"rustix:x:1000:1000:1:/home/rustix:/bin/sh\nother:x:1000:1000:0:/home/o:/bin/sh\n"[..],
            AccountsError::InvalidPasswd,
        ),
    ] {
        assert_eq!(
            AccountTable::parse(contents),
            Err(expected),
            "contents {contents:?} must be rejected"
        );
    }
}

#[test]
fn shadow_format_parse_roundtrip_and_rejects_bad_hex() {
    let entries = [
        ShadowEntry::disabled("root").unwrap(),
        ShadowEntry::new(
            "rustix",
            PasswordState::Set {
                salt: [0xab; 16],
                hash: [0xcd; 32],
            },
        )
        .unwrap(),
    ];
    let mut buffer = [0u8; 512];
    let len = format_shadow(&entries, &mut buffer).unwrap();
    let table = ShadowTable::parse(&buffer[..len]).unwrap();
    assert_eq!(
        table.find_by_name("root").unwrap().state,
        PasswordState::Disabled
    );
    assert_eq!(
        table.find_by_name("rustix").unwrap().state,
        PasswordState::Set {
            salt: [0xab; 16],
            hash: [0xcd; 32],
        }
    );
    for contents in [
        &b"rustix:set:zz:00\n"[..],
        &b"rustix:locked::\n"[..],
        &b"rustix:!::extra\n"[..],
        &b"rustix:set:0011:22\n"[..],
    ] {
        assert_eq!(
            ShadowTable::parse(contents),
            Err(AccountsError::InvalidShadow),
            "contents {contents:?} must be rejected"
        );
    }
}

#[test]
fn provisioning_creates_defaults_idempotently_and_persists() {
    let mut fs = crate::rwfs::format_rwfs(empty_disk()).unwrap();
    assert_eq!(
        ensure_default_accounts(&mut fs).unwrap(),
        ProvisionOutcome::ProvisionedDefault
    );
    let generation = fs.generation();

    let (passwd, len) = read_account_file(&mut fs, "/etc/passwd");
    let table = AccountTable::parse(&passwd[..len]).unwrap();
    assert_eq!(table.find_by_name("rustix").unwrap().uid, 1000);
    let (shadow, len) = read_account_file(&mut fs, "/etc/shadow");
    let shadow_table = ShadowTable::parse(&shadow[..len]).unwrap();
    assert_eq!(
        shadow_table.find_by_name("rustix").unwrap().state,
        PasswordState::Disabled
    );

    let etc = fs.resolve_path("/", "/etc", ROOT_CREDENTIALS).unwrap();
    let passwd_node = fs.lookup(etc, "passwd", ROOT_CREDENTIALS).unwrap();
    assert_eq!(
        fs.metadata(passwd_node).unwrap().identity.mode.bits(),
        0o644
    );
    let shadow_node = fs.lookup(etc, "shadow", ROOT_CREDENTIALS).unwrap();
    assert_eq!(
        fs.metadata(shadow_node).unwrap().identity.mode.bits(),
        0o600
    );
    let home = fs
        .resolve_path("/", "/home/rustix", ROOT_CREDENTIALS)
        .unwrap();
    assert_eq!(fs.metadata(home).unwrap().identity.mode.bits(), 0o700);
    for subdir in HOME_SUBDIRECTORIES {
        let node = fs.lookup(home, subdir, ROOT_CREDENTIALS).unwrap();
        assert_eq!(
            fs.metadata(node).unwrap().kind,
            RwfsNodeKind::Directory,
            "{subdir} must be a directory"
        );
    }

    // Second run is a no-op: no new checkpoint generation.
    assert_eq!(
        ensure_default_accounts(&mut fs).unwrap(),
        ProvisionOutcome::AlreadyProvisioned
    );
    assert_eq!(fs.generation(), generation);

    // Provisioned layout survives remount from the stable device image.
    let mut disk = fs.into_device();
    disk.sectors = disk.stable;
    let mut remounted = crate::rwfs::mount_rwfs(disk).unwrap();
    assert_eq!(
        ensure_default_accounts(&mut remounted).unwrap(),
        ProvisionOutcome::AlreadyProvisioned
    );
    let (passwd, len) = read_account_file(&mut remounted, "/etc/passwd");
    assert!(AccountTable::parse(&passwd[..len])
        .unwrap()
        .find_by_name("rustix")
        .is_some());
}

fn hex32(bytes: &[u8; 32]) -> [u8; 64] {
    let mut out = [0u8; 64];
    encode_hex(bytes, &mut out);
    out
}

#[test]
fn sha256_matches_fips_known_answers() {
    assert_eq!(
        &hex32(&Sha256::digest(b"")),
        b"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        &hex32(&Sha256::digest(b"abc")),
        b"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        &hex32(&Sha256::digest(
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
        )),
        b"248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    let mut hasher = Sha256::new();
    for chunk in [b"a".as_slice(), b"bcdbcdecdefdefg".as_slice()] {
        hasher.update(chunk);
    }
    hasher.update(b"efghfghighijhijkijkljklmklmnlmnomnopnopq");
    assert_eq!(
        &hex32(&hasher.finalize()),
        b"248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
}

#[test]
fn pbkdf2_hmac_sha256_matches_published_vectors() {
    // Published PBKDF2-HMAC-SHA256 vectors: P="password", S="salt", dkLen=32.
    assert_eq!(
        &hex32(&pbkdf2_hmac_sha256(b"password", b"salt", 1)),
        b"120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
    );
    assert_eq!(
        &hex32(&pbkdf2_hmac_sha256(b"password", b"salt", 2)),
        b"ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
    );
    assert_eq!(
        &hex32(&pbkdf2_hmac_sha256(b"password", b"salt", 4096)),
        b"c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"
    );
}

#[test]
fn set_and_verify_password_roundtrip_and_rejections() {
    let mut entry = ShadowEntry::disabled("rustix").unwrap();
    assert!(!verify_password_iterations(&entry, b"correct horse", 2));
    set_password_iterations(&mut entry, b"correct horse", [7u8; 16], 2).unwrap();
    assert!(verify_password_iterations(&entry, b"correct horse", 2));
    assert!(!verify_password_iterations(&entry, b"correct horsf", 2));
    assert!(!verify_password_iterations(&entry, b"", 2));
    assert_eq!(
        set_password_iterations(&mut entry, b"", [7u8; 16], 2),
        Err(AccountsError::InvalidPassword)
    );
    let long = [b'x'; MAX_PASSWORD_BYTES + 1];
    assert_eq!(
        set_password_iterations(&mut entry, &long, [7u8; 16], 2),
        Err(AccountsError::InvalidPassword)
    );
    let mut other = ShadowEntry::disabled("rustix").unwrap();
    set_password_iterations(&mut other, b"correct horse", [8u8; 16], 2).unwrap();
    assert_ne!(entry.state, other.state);
    let mut zero_fill = |salt: &mut [u8; 16]| {
        salt.fill(0);
        Ok(())
    };
    assert_eq!(
        generate_salt(&mut zero_fill),
        Err(AccountsError::EntropyUnavailable)
    );
}

#[test]
fn create_remove_and_admin_toggle_accounts_on_volume() {
    let mut fs = crate::rwfs::format_rwfs(empty_disk()).unwrap();
    ensure_default_accounts(&mut fs).unwrap();

    // Reserved explicit UID and duplicates are rejected before writes.
    assert_eq!(
        create_account_iterations(&mut fs, "svc", None, 500, false, [1u8; 16], 2),
        Err(AccountsError::InvalidId)
    );
    assert_eq!(
        create_account_iterations(&mut fs, "rustix", None, 0, false, [1u8; 16], 2),
        Err(AccountsError::DuplicateAccount)
    );

    let alice =
        create_account_iterations(&mut fs, "alice", Some(b"alice-dev"), 0, true, [5u8; 16], 2)
            .unwrap();
    assert_eq!(alice.uid, 1001);
    assert!(alice.administrator);
    // Home skeleton exists and is private.
    let home = fs
        .resolve_path("/", "/home/alice", ROOT_CREDENTIALS)
        .unwrap();
    assert_eq!(fs.metadata(home).unwrap().identity.mode.bits(), 0o700);
    assert_eq!(fs.metadata(home).unwrap().identity.owner_uid, 1001);
    assert_eq!(fs.metadata(home).unwrap().identity.owner_gid, 1001);
    let (passwd, shadow, _, _) = read_account_tables(&mut fs).unwrap();
    assert!(authenticate_iterations(&passwd, &shadow, "alice", b"alice-dev", 2).is_ok());

    // Admin toggle persists through the file format.
    set_account_admin_on_fs(&mut fs, "alice", false).unwrap();
    let (passwd, _, _, _) = read_account_tables(&mut fs).unwrap();
    assert!(!passwd.find_by_name("alice").unwrap().administrator);
    set_account_admin_on_fs(&mut fs, "alice", true).unwrap();

    // Removal disables authentication but preserves the home directory.
    remove_account_on_fs(&mut fs, "alice").unwrap();
    let (passwd, shadow, _, _) = read_account_tables(&mut fs).unwrap();
    assert!(passwd.find_by_name("alice").is_none());
    assert_eq!(
        authenticate_iterations(&passwd, &shadow, "alice", b"alice-dev", 2),
        Err(AccountsError::NoSuchAccount)
    );
    assert!(fs
        .resolve_path("/", "/home/alice", ROOT_CREDENTIALS)
        .is_ok());
    assert_eq!(
        remove_account_on_fs(&mut fs, "alice"),
        Err(AccountsError::NoSuchAccount)
    );
    assert_eq!(
        remove_account_on_fs(&mut fs, "root"),
        Err(AccountsError::PermissionDenied)
    );
    assert_eq!(
        set_account_admin_on_fs(&mut fs, "missing", true),
        Err(AccountsError::NoSuchAccount)
    );
}

#[test]
fn public_directory_appears_with_second_account_sticky_and_system_dirs_root_owned() {
    let mut fs = crate::rwfs::format_rwfs(empty_disk()).unwrap();
    ensure_default_accounts(&mut fs).unwrap();
    let rustix_creds = Credentials {
        uid: 1000,
        primary_gid: 1000,
    };
    // Fresh provisioning: no /home/Public yet (only root + rustix),
    // but /usr, /usr/bin, /usr/Apps exist root-owned 0755 and a
    // normal user cannot write into /usr/bin or /etc.
    assert_eq!(
        fs.resolve_path("/", "/home/Public", ROOT_CREDENTIALS),
        Err(CheckpointError::NotFound)
    );
    for dir in ["/usr", "/usr/bin", "/usr/Apps", "/etc"] {
        let node = fs.resolve_path("/", dir, ROOT_CREDENTIALS).unwrap();
        let identity = fs.metadata(node).unwrap().identity;
        assert_eq!(identity.mode.bits(), 0o755, "{dir}");
        assert_eq!(identity.owner_uid, 0, "{dir}");
    }
    let usr_bin = fs.resolve_path("/", "/usr/bin", ROOT_CREDENTIALS).unwrap();
    assert_eq!(
        fs.create_file(usr_bin, "evil", rustix_creds, 0o022, b"x"),
        Err(CheckpointError::PermissionDenied)
    );
    let etc = fs.resolve_path("/", "/etc", ROOT_CREDENTIALS).unwrap();
    assert_eq!(
        fs.create_file(etc, "evil", rustix_creds, 0o022, b"x"),
        Err(CheckpointError::PermissionDenied)
    );

    // Second regular account (alice) creates /home/Public 01777 root.
    create_account_iterations(&mut fs, "alice", None, 0, false, [3u8; 16], 2).unwrap();
    let public = fs
        .resolve_path("/", "/home/Public", ROOT_CREDENTIALS)
        .unwrap();
    let identity = fs.metadata(public).unwrap().identity;
    assert_eq!(identity.mode.bits(), 0o1777);
    assert_eq!(identity.owner_uid, 0);
    assert_eq!(identity.owner_gid, 0);

    // Any user may add a file; sticky semantics bar other users
    // from removing it, while the owner (and root) may.
    let alice_creds = Credentials {
        uid: 1001,
        primary_gid: 1001,
    };
    let note = fs
        .create_file(public, "note", rustix_creds, 0o022, b"hello")
        .unwrap();
    assert_eq!(
        fs.remove(note, alice_creds),
        Err(CheckpointError::PermissionDenied)
    );
    fs.remove(note, rustix_creds).unwrap();

    // A third account leaves the existing directory untouched.
    create_account_iterations(&mut fs, "bob", None, 0, false, [4u8; 16], 2).unwrap();
    let identity = fs
        .metadata(
            fs.resolve_path("/", "/home/Public", ROOT_CREDENTIALS)
                .unwrap(),
        )
        .unwrap()
        .identity;
    assert_eq!(identity.mode.bits(), 0o1777);
}

#[test]
fn authenticate_and_set_shadow_password_on_volume() {
    let mut fs = crate::rwfs::format_rwfs(empty_disk()).unwrap();
    ensure_default_accounts(&mut fs).unwrap();
    // Disabled provisioned account can never authenticate.
    let (passwd, shadow, _, _) = read_account_tables(&mut fs).unwrap();
    assert_eq!(
        authenticate_iterations(&passwd, &shadow, "rustix", b"anything", 2),
        Err(AccountsError::PermissionDenied)
    );

    set_shadow_password_iterations(&mut fs, "rustix", b"dev-pass", [9u8; 16], 2).unwrap();
    let (passwd, shadow, _, _) = read_account_tables(&mut fs).unwrap();
    let account = authenticate_iterations(&passwd, &shadow, "rustix", b"dev-pass", 2)
        .expect("correct password authenticates");
    assert_eq!(account.uid, 1000);
    assert_eq!(account.file_credentials().primary_gid, 1000);
    assert_eq!(
        authenticate_iterations(&passwd, &shadow, "rustix", b"wrong", 2),
        Err(AccountsError::PermissionDenied)
    );
    assert_eq!(
        authenticate_iterations(&passwd, &shadow, "missing", b"dev-pass", 2),
        Err(AccountsError::NoSuchAccount)
    );
    // Direct root authentication is refused even with a set password.
    set_shadow_password_iterations(&mut fs, "root", b"root-pass", [3u8; 16], 2).unwrap();
    let (passwd, shadow, _, _) = read_account_tables(&mut fs).unwrap();
    assert_eq!(
        authenticate_iterations(&passwd, &shadow, "root", b"root-pass", 2),
        Err(AccountsError::PermissionDenied)
    );
    assert_eq!(
        set_shadow_password_iterations(&mut fs, "missing", b"x", [1u8; 16], 2),
        Err(AccountsError::NoSuchAccount)
    );
}

#[test]
fn login_failure_table_counts_resets_and_evicts_round_robin() {
    let mut table = LoginFailureTable::new();
    assert_eq!(table.record_failure(b"alice"), 1);
    assert_eq!(table.record_failure(b"alice"), 2);
    assert_eq!(table.record_failure(b"alice"), 3);
    assert_eq!(table.count_for(b"alice"), 3);
    assert_eq!(table.count_for(b"bob"), 0);
    table.reset(b"alice");
    assert_eq!(table.count_for(b"alice"), 0);

    // Delay policy: none below 3 failures, shift 20 at 3, capped at 26.
    assert_eq!(login_delay_shift(0), None);
    assert_eq!(login_delay_shift(2), None);
    assert_eq!(login_delay_shift(3), Some(20));
    assert_eq!(login_delay_shift(9), Some(26));
    assert_eq!(login_delay_shift(100), Some(26));

    // The 9th distinct name evicts the oldest slot (round-robin).
    let mut table = LoginFailureTable::new();
    for index in 0..8 {
        let name = [b'u', b'0' + index];
        assert_eq!(table.record_failure(&name), 1);
    }
    assert_eq!(table.record_failure(b"u8"), 1);
    assert_eq!(table.count_for(b"u0"), 0);
    assert_eq!(table.count_for(b"u8"), 1);
    assert_eq!(table.record_failure(b"u0"), 1);
    assert_eq!(table.count_for(b"u1"), 0);
}

#[test]
fn can_sudo_requires_administrator_and_verified_password() {
    let admin = Account::new("alice", 1000, 1000, true, "/home/alice", "/bin/sh").unwrap();
    let plain = Account::new("bob", 1001, 1001, false, "/home/bob", "/bin/sh").unwrap();
    assert!(can_sudo(Some(&admin), true));
    assert!(!can_sudo(Some(&admin), false));
    assert!(!can_sudo(Some(&plain), true));
    assert!(!can_sudo(None, true));
}

#[test]
fn sudo_audit_line_format_is_exact() {
    let mut buffer = [0u8; 128];
    let len = format_sudo_audit_line(1000, "/usr/bin/cat", true, &mut buffer).unwrap();
    assert_eq!(&buffer[..len], b"uid=1000 cmd=/usr/bin/cat result=ok\n");
    let len = format_sudo_audit_line(0, "/bin/echo", false, &mut buffer).unwrap();
    assert_eq!(&buffer[..len], b"uid=0 cmd=/bin/echo result=fail\n");
    assert_eq!(
        format_sudo_audit_line(1000, "/usr/bin/cat", true, &mut [0u8; 8]),
        Err(AccountsError::BufferTooSmall)
    );
}

#[test]
fn passwd_parser_enforces_account_capacity() {
    let mut contents = [0u8; ACCOUNT_FILE_CAPACITY];
    let mut len = 0usize;
    for index in 0..MAX_ACCOUNTS {
        // Manual rendering: "user{i}:x:{1000+i}:{1000+i}:0:/home/u{i}:/bin/sh\n"
        let mut line = [0u8; 64];
        let mut at = 0usize;
        fn push_bytes(bytes: &[u8], line: &mut [u8; 64], at: &mut usize) {
            line[*at..*at + bytes.len()].copy_from_slice(bytes);
            *at += bytes.len();
        }
        fn push_number(mut value: usize, line: &mut [u8; 64], at: &mut usize) {
            let mut digits = [0u8; 8];
            let mut count = 0usize;
            loop {
                digits[count] = b'0' + (value % 10) as u8;
                count += 1;
                value /= 10;
                if value == 0 {
                    break;
                }
            }
            for digit in digits[..count].iter().rev() {
                line[*at] = *digit;
                *at += 1;
            }
        }
        push_bytes(b"user", &mut line, &mut at);
        push_number(index, &mut line, &mut at);
        push_bytes(b":x:", &mut line, &mut at);
        push_number(1000 + index, &mut line, &mut at);
        push_bytes(b":", &mut line, &mut at);
        push_number(1000 + index, &mut line, &mut at);
        push_bytes(b":0:/home/u", &mut line, &mut at);
        push_number(index, &mut line, &mut at);
        push_bytes(b":/bin/sh\n", &mut line, &mut at);
        contents[len..len + at].copy_from_slice(&line[..at]);
        len += at;
    }
    assert_eq!(
        AccountTable::parse(&contents[..len]).unwrap().len(),
        MAX_ACCOUNTS
    );
    let extra = b"overflow:x:2000:2000:0:/home/o:/bin/sh\n";
    contents[len..len + extra.len()].copy_from_slice(extra);
    assert_eq!(
        AccountTable::parse(&contents[..len + extra.len()]),
        Err(AccountsError::InvalidPasswd)
    );
}

#[test]
fn create_account_rejects_out_of_policy_password_lengths() {
    let mut fs = crate::rwfs::format_rwfs(empty_disk()).unwrap();
    ensure_default_accounts(&mut fs).unwrap();
    assert_eq!(
        create_account_iterations(&mut fs, "emptypw", Some(b""), 0, false, [1u8; 16], 2),
        Err(AccountsError::InvalidPassword)
    );
    let oversized = [b'x'; MAX_PASSWORD_BYTES + 1];
    assert_eq!(
        create_account_iterations(&mut fs, "bigpw", Some(&oversized), 0, false, [1u8; 16], 2),
        Err(AccountsError::InvalidPassword)
    );
    let at_max = [b'y'; MAX_PASSWORD_BYTES];
    assert!(
        create_account_iterations(&mut fs, "maxpw", Some(&at_max), 0, false, [1u8; 16], 2).is_ok()
    );
    // A NULL password creates a disabled account that can never verify.
    create_account_iterations(&mut fs, "nopw", None, 0, false, [1u8; 16], 2).unwrap();
    let (passwd, shadow, _, _) = read_account_tables(&mut fs).unwrap();
    assert_eq!(
        authenticate_iterations(&passwd, &shadow, "nopw", b"anything", 2),
        Err(AccountsError::PermissionDenied)
    );
}

#[test]
fn authenticate_distinguishes_missing_shadow_entry() {
    let passwd = AccountTable::parse(b"alice:x:1000:1000:0:/home/alice:/bin/sh\n").unwrap();
    let shadow = ShadowTable::parse(b"").unwrap();
    assert_eq!(
        authenticate_iterations(&passwd, &shadow, "alice", b"dev-pass", 2),
        Err(AccountsError::NoSuchAccount)
    );
}

#[test]
fn recorded_kdf_cost_is_the_documented_value() {
    // Guards the security parameter against silent drift; the expensive
    // 600k-iteration paths themselves are covered at iterations=2 above
    // plus published vectors, so this test stays fast.
    assert_eq!(PASSWORD_KDF_ITERATIONS, 600_000);
    assert_eq!(MIN_PASSWORD_BYTES, 1);
    assert_eq!(MAX_PASSWORD_BYTES, 128);
}
