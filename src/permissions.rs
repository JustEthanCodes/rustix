//! Allocation-free POSIX-like permission policy used by RWFS and planned VFS layers.
//!
//! Persistent RWFS inodes use this policy for access checks and sticky-directory
//! mutations. Supplementary groups and setuid/setgid are unsupported.

const RWX_MASK: u16 = 0o777;
const STICKY_BIT: u16 = 0o1000;
const MODE_MASK: u16 = RWX_MASK | STICKY_BIT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionError {
    InvalidMode,
    InvalidUmask,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileMode(u16);

impl FileMode {
    pub fn new(bits: u16) -> Result<Self, PermissionError> {
        if bits & !MODE_MASK != 0 {
            return Err(PermissionError::InvalidMode);
        }
        Ok(Self(bits))
    }

    pub const fn bits(self) -> u16 {
        self.0
    }

    pub const fn is_sticky(self) -> bool {
        self.0 & STICKY_BIT != 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileIdentity {
    pub owner_uid: u32,
    pub owner_gid: u32,
    pub mode: FileMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Credentials {
    pub uid: u32,
    pub primary_gid: u32,
}

/// Root identity carried by kernel-created processes and used for
/// kernel-internal filesystem operations (account provisioning, audit).
/// Single definition; `process::ROOT_CREDENTIALS` re-exports this.
pub const ROOT_CREDENTIALS: Credentials = Credentials {
    uid: 0,
    primary_gid: 0,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    Execute,
}

pub fn creation_mode(is_directory: bool, umask: u16) -> Result<FileMode, PermissionError> {
    if umask & !RWX_MASK != 0 {
        return Err(PermissionError::InvalidUmask);
    }
    let base = if is_directory { 0o777 } else { 0o666 };
    FileMode::new(base & !umask)
}

pub fn allows(identity: FileIdentity, credentials: Credentials, access: Access) -> bool {
    let bit = match access {
        Access::Read => 0o4,
        Access::Write => 0o2,
        Access::Execute => 0o1,
    };
    if credentials.uid == 0 {
        return access != Access::Execute || identity.mode.bits() & 0o111 != 0;
    }
    let shift = if credentials.uid == identity.owner_uid {
        6
    } else if credentials.primary_gid == identity.owner_gid {
        3
    } else {
        0
    };
    identity.mode.bits() & (bit << shift) != 0
}

/// Check directory mutation permission and the sticky-directory ownership rule.
pub fn may_remove(directory: FileIdentity, entry: FileIdentity, credentials: Credentials) -> bool {
    if !allows(directory, credentials, Access::Write)
        || !allows(directory, credentials, Access::Execute)
    {
        return false;
    }
    !directory.mode.is_sticky()
        || credentials.uid == 0
        || credentials.uid == directory.owner_uid
        || credentials.uid == entry.owner_uid
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(bits: u16) -> FileMode {
        FileMode::new(bits).unwrap()
    }

    fn credentials(uid: u32, primary_gid: u32) -> Credentials {
        Credentials { uid, primary_gid }
    }

    #[test]
    fn owner_group_and_other_access_bits_are_selected() {
        let file = FileIdentity {
            owner_uid: 10,
            owner_gid: 20,
            mode: mode(0o640),
        };
        assert!(allows(file, credentials(10, 99), Access::Read));
        assert!(allows(file, credentials(11, 20), Access::Read));
        assert!(!allows(file, credentials(11, 20), Access::Write));
        assert!(!allows(file, credentials(12, 21), Access::Read));
    }

    #[test]
    fn root_bypasses_read_write_but_needs_an_execute_bit() {
        let file = FileIdentity {
            owner_uid: 10,
            owner_gid: 20,
            mode: mode(0o600),
        };
        let root = credentials(0, 0);
        assert!(allows(file, root, Access::Read));
        assert!(allows(file, root, Access::Write));
        assert!(!allows(file, root, Access::Execute));
    }

    #[test]
    fn creation_modes_apply_umask_and_reject_sticky_umasks() {
        assert_eq!(creation_mode(false, 0o027).unwrap().bits(), 0o640);
        assert_eq!(creation_mode(true, 0o027).unwrap().bits(), 0o750);
        assert_eq!(
            creation_mode(true, STICKY_BIT),
            Err(PermissionError::InvalidUmask)
        );
    }

    #[test]
    fn sticky_directories_allow_removal_only_to_root_directory_owner_or_entry_owner() {
        let directory = FileIdentity {
            owner_uid: 1,
            owner_gid: 1,
            mode: mode(0o1777),
        };
        let entry = FileIdentity {
            owner_uid: 2,
            owner_gid: 2,
            mode: mode(0o600),
        };
        assert!(may_remove(directory, entry, credentials(0, 0)));
        assert!(may_remove(directory, entry, credentials(1, 1)));
        assert!(may_remove(directory, entry, credentials(2, 2)));
        assert!(!may_remove(directory, entry, credentials(3, 3)));
        let read_only_directory = FileIdentity {
            mode: mode(0o1555),
            ..directory
        };
        assert!(!may_remove(read_only_directory, entry, credentials(2, 2)));
    }

    #[test]
    fn rejects_unsupported_mode_bits() {
        assert_eq!(FileMode::new(0o2777), Err(PermissionError::InvalidMode));
    }
}
