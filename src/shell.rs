//! Kernel-side Crabshell frontend: serial input, prompts, and filesystem commands.
//!
//! Ordinary paths default to persistent RWFS when a volume is mounted
//! (the Milestone 6 default flip); the volatile RamFs remains available
//! through the explicit `ramfs` namespace and as the labelled no-volume
//! fallback. The transitional `pfs` namespace has been removed.

use crabshell::{parse, Command, ParseError, RamfsCommand, MAX_LINE_LENGTH};
use rustix_kernel::permissions::Credentials;
use rustix_kernel::rwfs::{CheckpointError, Rwfs, RwfsNode, RwfsNodeKind};
use rustix_kernel::vfs::{EntryKind, FsError, RamFs, MAX_PATH_CAPACITY, ROOT_NODE};

use crate::arch::x86_64::serial;
use rustix_kernel::frame::FrameAllocator;
use rustix_kernel::memory::MemoryMap;

type PersistentFs<'a> = Option<&'a mut Rwfs<crate::arch::x86_64::virtio_blk::VirtioBlkDevice>>;

/// Shell workspace state: the volatile RamFs (explicit `ramfs` namespace
/// and no-volume fallback) plus, when mounted, the persistent RWFS that
/// backs ordinary paths. Each backend keeps its own current directory.
struct ShellState<'a> {
    ram: &'a mut RamFs,
    ram_cwd: usize,
    persistent: PersistentFs<'a>,
    rw_cwd: [u8; rustix_kernel::process::MAX_PROCESS_CWD_BYTES + 1],
    rw_cwd_len: usize,
}

impl ShellState<'_> {
    fn rw_cwd_str(&self) -> &str {
        core::str::from_utf8(&self.rw_cwd[..self.rw_cwd_len]).unwrap_or("/")
    }

    fn set_rw_cwd(&mut self, normalized: &[u8]) {
        self.rw_cwd[..normalized.len()].copy_from_slice(normalized);
        self.rw_cwd_len = normalized.len();
    }
}

const SHELL_CREDENTIALS: Credentials = Credentials {
    uid: 0,
    primary_gid: 0,
};

/// Run Crabshell forever on the bootstrap CPU.
pub fn run(
    filesystem: &mut RamFs,
    cwd: usize,
    memory_map: &MemoryMap,
    frame_allocator: *const FrameAllocator,
    runtime: *mut (),
    persistent_filesystem: PersistentFs<'_>,
) -> ! {
    let mut state = ShellState {
        ram: filesystem,
        ram_cwd: cwd,
        persistent: persistent_filesystem,
        rw_cwd: [0; rustix_kernel::process::MAX_PROCESS_CWD_BYTES + 1],
        rw_cwd_len: 1,
    };
    state.rw_cwd[0] = b'/';
    if let Some(fs) = state.persistent.as_deref_mut() {
        crate::kprintln!(
            "crabshell: ready (standard paths are persistent RWFS; ramfs uses volatile RAM)"
        );
        // Start ordinary navigation in the provisioned admin home when it
        // exists (fresh volumes), else at the RWFS root.
        if fs
            .resolve_path("/", "/home/rustix", SHELL_CREDENTIALS)
            .is_ok()
        {
            state.set_rw_cwd(b"/home/rustix");
        }
    } else {
        crate::kprintln!("crabshell: ready (volatile RAM filesystem; persistent RWFS unavailable)");
    }
    print_motd(&mut state);

    let mut input = [0u8; MAX_LINE_LENGTH];
    let mut reported_input_wait = false;
    loop {
        print_prompt(&state);
        let length = read_line(&mut input, &state, runtime, &mut reported_input_wait);
        if length == 0 {
            continue;
        }

        let line = match core::str::from_utf8(&input[..length]) {
            Ok(line) => line,
            Err(_) => {
                crate::kprintln!("crabshell: input must be valid UTF-8");
                continue;
            }
        };

        match parse(line) {
            Ok(Some(command)) => execute(command, &mut state, memory_map, frame_allocator),
            Ok(None) => {}
            Err(error) => print_parse_error(error),
        }
    }
}

/// Print display text with terminal control characters replaced by `.`.
///
/// Stored names/paths may contain bytes the line editor would never type
/// (control characters are legal in RWFS/RAMFS component names); file
/// contents already get this treatment in `print_file_contents`, and names
/// shown in prompts/listings must get it too so a crafted volume cannot
/// inject escape sequences into the operator's terminal.
fn print_sanitized_text(text: &str) {
    for character in text.chars() {
        if character.is_control() && character != '\t' {
            serial::print(format_args!("."));
        } else {
            serial::print(format_args!("{}", character));
        }
    }
}

fn print_prompt(state: &ShellState<'_>) {
    if state.persistent.is_some() {
        serial::print(format_args!("root@rustix:"));
        print_sanitized_text(state.rw_cwd_str());
        serial::print(format_args!("# "));
        return;
    }
    let mut path = [0u8; MAX_PATH_CAPACITY];
    match state.ram.write_path(state.ram_cwd, &mut path) {
        Ok(length) => match core::str::from_utf8(&path[..length]) {
            Ok(path) => {
                serial::print(format_args!("root@rustix:"));
                print_sanitized_text(path);
                serial::print(format_args!("# "));
            }
            Err(_) => serial::print(format_args!("root@rustix:/?# ")),
        },
        Err(_) => serial::print(format_args!("root@rustix:/?# ")),
    }
}

fn read_line(
    input: &mut [u8; MAX_LINE_LENGTH],
    state: &ShellState<'_>,
    runtime: *mut (),
    reported_input_wait: &mut bool,
) -> usize {
    // Escape-sequence state for terminal keys (arrows/Home/End/Delete send
    // ESC [ ... or ESC O ...). Sequence bytes must be consumed silently
    // instead of being inserted into the command line as literal text.
    #[derive(PartialEq)]
    enum EscapeState {
        Normal,
        Esc,
        Csi,
        Ss3,
    }
    let mut escape = EscapeState::Normal;
    let mut length = 0;
    loop {
        let byte = match serial::try_read_byte() {
            Some(byte) => byte,
            None => {
                if let Some(scancode) = crate::arch::x86_64::keyboard::try_read_irq_scancode() {
                    if scancode == 0xe0 || scancode & 0x80 == 0 {
                        serial::print(format_args!(
                            "\r\nPS/2 raw scancode IRQ: {:#04x}\r\n",
                            scancode
                        ));
                        print_prompt(state);
                        for &byte in &input[..length] {
                            serial::print(format_args!("{}", byte as char));
                        }
                    }
                    continue;
                }
                if runtime.is_null() {
                    core::hint::spin_loop();
                } else {
                    if !*reported_input_wait {
                        crate::kprintln!("kernel shell thread runtime: cooperative input wait");
                        *reported_input_wait = true;
                    }
                    crate::kernel_threads::wait_for_input(runtime);
                }
                continue;
            }
        };

        match escape {
            EscapeState::Csi => {
                // Consume through the final byte (0x40..=0x7e) of the sequence.
                if (0x40..=0x7e).contains(&byte) {
                    escape = EscapeState::Normal;
                }
                continue;
            }
            EscapeState::Ss3 => {
                escape = EscapeState::Normal;
                continue;
            }
            EscapeState::Esc => {
                escape = match byte {
                    b'[' => EscapeState::Csi,
                    b'O' => EscapeState::Ss3,
                    0x1b => EscapeState::Esc,
                    _ => EscapeState::Normal,
                };
                continue;
            }
            EscapeState::Normal => {}
        }
        if byte == 0x1b {
            escape = EscapeState::Esc;
            continue;
        }
        if byte == b'\t' {
            // Ignore Tab silently rather than storing it (the parser splits
            // on spaces) or ringing the bell for a common key.
            continue;
        }

        match byte {
            b'\r' | b'\n' => {
                crate::kprintln!();
                return length;
            }
            0x03 => {
                crate::kprintln!("^C");
                return 0;
            }
            0x08 | 0x7f if length > 0 => {
                length -= 1;
                serial::print(format_args!("\x08 \x08"));
            }
            0x20..=0x7e if length < input.len() => {
                input[length] = byte;
                length += 1;
                serial::print(format_args!("{}", byte as char));
            }
            0x20..=0x7e => serial::print(format_args!("\x07")),
            // Audibly reject bytes outside the printable range instead of
            // silently dropping them from the line.
            _ => serial::print(format_args!("\x07")),
        }
    }
}

fn execute(
    command: Command<'_>,
    state: &mut ShellState<'_>,
    memory_map: &MemoryMap,
    frame_allocator: *const FrameAllocator,
) {
    match command {
        Command::Ramfs(command) => execute_ramfs_namespace(command, state),
        Command::Help => print_help(),
        Command::Clear => serial::print(format_args!("\x1b[2J\x1b[H")),
        Command::Meminfo => {
            if frame_allocator.is_null() {
                crate::kprintln!("physical frames: frame allocator is unavailable");
                return;
            }
            // SAFETY: The sole shell thread reads frame counts on the bootstrap
            // CPU; the allocator is never mutated from an IRQ or another thread.
            let allocator = unsafe { &*frame_allocator };
            let managed = allocator.managed_frames();
            let free = allocator.free_frames();
            crate::kprintln!("usable RAM: {} bytes", memory_map.usable_bytes());
            crate::kprintln!(
                "physical frames: {} managed, {} free, {} allocated",
                managed,
                free,
                managed.saturating_sub(free)
            );
        }
        ordinary => {
            if state.persistent.is_some() {
                if state.persistent.as_deref().is_some_and(|fs| fs.stale()) {
                    remount_persistent(&mut state.persistent);
                }
                execute_rwfs_ordinary(ordinary, state);
                if state.persistent.as_deref().is_some_and(|fs| fs.stale()) {
                    crate::kprintln!("crabshell: persistent RWFS went stale; remounting");
                    remount_persistent(&mut state.persistent);
                }
            } else {
                execute_ramfs_ordinary(ordinary, state);
            }
        }
    }
}

fn execute_ramfs_ordinary(command: Command<'_>, state: &mut ShellState<'_>) {
    let ShellState {
        ram: filesystem,
        ram_cwd: cwd,
        ..
    } = state;
    match command {
        Command::Ramfs(_) | Command::Help | Command::Clear | Command::Meminfo => {
            unreachable!("dispatched by execute()")
        }
        Command::Pwd => {
            let mut path = [0u8; MAX_PATH_CAPACITY];
            match filesystem.write_path(*cwd, &mut path) {
                Ok(length) => match core::str::from_utf8(&path[..length]) {
                    Ok(path) => {
                        print_sanitized_text(path);
                        crate::kprintln!();
                    }
                    Err(_) => crate::kprintln!("crabshell: could not display current path"),
                },
                Err(error) => report_fs_error(error),
            }
        }
        Command::Ls(path) => {
            let directory = match path {
                Some(path) => match filesystem.resolve(*cwd, path) {
                    Ok(node) => node,
                    Err(error) => {
                        report_fs_error(error);
                        return;
                    }
                },
                None => *cwd,
            };
            list_directory(filesystem, directory);
        }
        Command::Cd(path) => match filesystem.resolve(*cwd, path) {
            Ok(node) => match filesystem.kind(node) {
                Ok(EntryKind::Directory) => *cwd = node,
                Ok(EntryKind::File) => report_fs_error(FsError::NotDirectory),
                Err(error) => report_fs_error(error),
            },
            Err(error) => report_fs_error(error),
        },
        Command::Mkdir(path) => match filesystem.create_dir_path(*cwd, path) {
            Ok(_) => {}
            Err(error) => report_fs_error(error),
        },
        Command::Touch(path) => match filesystem.open_or_create_file(*cwd, path) {
            Ok(_) => {}
            Err(error) => report_fs_error(error),
        },
        Command::Write { path, contents } => {
            if let Err(error) = filesystem.write_file_path(*cwd, path, contents.as_bytes()) {
                report_fs_error(error);
            }
        }
        Command::Append { path, contents } => {
            if let Err(error) = filesystem.append_file_path(*cwd, path, contents.as_bytes()) {
                report_fs_error(error);
            }
        }
        Command::Cp {
            source,
            destination,
        } => match filesystem.copy_file_path(*cwd, source, destination) {
            Ok(()) => {}
            Err(error) => report_fs_error(error),
        },
        Command::Mv {
            source,
            destination,
        } => match filesystem.move_file_path(*cwd, source, destination) {
            Ok(()) => {}
            Err(error) => report_fs_error(error),
        },
        Command::Cat(path) => ramfs_cat(filesystem, *cwd, path),
        Command::Rm(path) => match filesystem.remove_file_path(*cwd, path) {
            Ok(()) => {}
            Err(error) => report_fs_error(error),
        },
        Command::Rmdir(path) => match filesystem.resolve(*cwd, path) {
            Ok(node) if node == *cwd => {
                crate::kprintln!("crabshell: cannot remove the current directory");
            }
            Ok(node) => match filesystem.remove_dir(node) {
                Ok(()) => {}
                Err(error) => report_fs_error(error),
            },
            Err(error) => report_fs_error(error),
        },
    }
}

/// Run one explicit `ramfs` namespace command against the volatile RamFs
/// root. This mirrors the former `pfs` grammar inverted: ordinary paths
/// are persistent now, and RamFs is reached only on purpose here.
fn execute_ramfs_namespace(command: RamfsCommand<'_>, state: &mut ShellState<'_>) {
    let filesystem = &mut *state.ram;
    match command {
        RamfsCommand::Status => {
            crate::kprintln!("ramfs: mounted, volatile (contents lost on reboot)");
        }
        RamfsCommand::Ls => list_directory(filesystem, ROOT_NODE),
        RamfsCommand::Cat(name) => ramfs_cat(filesystem, ROOT_NODE, name),
        RamfsCommand::Write { name, contents } => {
            match filesystem.write_file_path(ROOT_NODE, name, contents.as_bytes()) {
                Ok(()) => {
                    print_sanitized_text(name);
                    crate::kprintln!(" (ramfs file written)");
                }
                Err(error) => report_fs_error(error),
            }
        }
        RamfsCommand::Mkdir(name) => match filesystem.create_dir(ROOT_NODE, name) {
            Ok(_) => {
                print_sanitized_text(name);
                crate::kprintln!("/ (ramfs directory created)");
            }
            Err(error) => report_fs_error(error),
        },
        RamfsCommand::Rm(name) => match filesystem.resolve(ROOT_NODE, name) {
            Ok(node) => match filesystem.kind(node) {
                Ok(EntryKind::File) => {
                    if let Err(error) = filesystem.remove_file(node) {
                        report_fs_error(error);
                    }
                }
                Ok(EntryKind::Directory) => {
                    crate::kprintln!("crabshell: ramfs rm requires a file")
                }
                Err(error) => report_fs_error(error),
            },
            Err(error) => report_fs_error(error),
        },
        RamfsCommand::Rmdir(name) => match filesystem.resolve(ROOT_NODE, name) {
            Ok(node) => match filesystem.kind(node) {
                Ok(EntryKind::Directory) => {
                    if let Err(error) = filesystem.remove_dir(node) {
                        report_fs_error(error);
                    }
                }
                Ok(EntryKind::File) => {
                    crate::kprintln!("crabshell: ramfs rmdir requires a directory")
                }
                Err(error) => report_fs_error(error),
            },
            Err(error) => report_fs_error(error),
        },
    }
}

const RWFS_CAT_CAPACITY: usize = 8192;

fn rw_resolve(
    fs: &Rwfs<crate::arch::x86_64::virtio_blk::VirtioBlkDevice>,
    cwd: &str,
    path: &str,
) -> Result<RwfsNode, CheckpointError> {
    fs.resolve_path(cwd, path, SHELL_CREDENTIALS)
}

fn rw_read_limited(
    fs: &mut Rwfs<crate::arch::x86_64::virtio_blk::VirtioBlkDevice>,
    node: RwfsNode,
    capacity: usize,
) -> Result<([u8; RWFS_CAT_CAPACITY], usize), CheckpointError> {
    let mut buffer = [0u8; RWFS_CAT_CAPACITY];
    let read = fs.read_file(node, SHELL_CREDENTIALS, 0, &mut buffer[..capacity])?;
    Ok((buffer, read))
}

/// Fetch metadata for `node` as the RWFS command arms repeatedly did:
/// directories and metadata errors are reported, and files over
/// `RWFS_CAT_CAPACITY` are reported with the caller's command-specific
/// limit message. `None` means the arm should return.
fn rw_require_bounded_file(
    fs: &Rwfs<crate::arch::x86_64::virtio_blk::VirtioBlkDevice>,
    node: RwfsNode,
    verb: &str,
    unit: &str,
) -> Option<rustix_kernel::rwfs::RwfsNodeMetadata> {
    let metadata = match fs.metadata(node) {
        Ok(metadata) if metadata.kind == RwfsNodeKind::File => metadata,
        Ok(_) => {
            report_persistent_error(CheckpointError::IsDirectory);
            return None;
        }
        Err(error) => {
            report_persistent_error(error);
            return None;
        }
    };
    if metadata.size > RWFS_CAT_CAPACITY as u64 {
        crate::kprintln!(
            "crabshell: {verb} is limited to {capacity}{unit}",
            capacity = RWFS_CAT_CAPACITY,
        );
        return None;
    }
    Some(metadata)
}

/// Resolve, read, and print a RamFs file (shared by the ordinary and
/// `ramfs` namespace `cat` arms, which differ only in start node).
fn ramfs_cat(filesystem: &RamFs, cwd: usize, path: &str) {
    match filesystem.resolve(cwd, path) {
        Ok(node) => match filesystem.read_file(node) {
            Ok(bytes) => match core::str::from_utf8(bytes) {
                Ok(text) => print_file_contents(text),
                Err(_) => crate::kprintln!("crabshell: binary file display is not supported"),
            },
            Err(error) => report_fs_error(error),
        },
        Err(error) => report_fs_error(error),
    }
}

fn rw_basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Ordinary commands against persistent RWFS (the default when mounted).
/// Mirrors the RamFs command semantics; write is atomic whole-file
/// replacement through RWFS, append is bounded read-modify-replace.
fn execute_rwfs_ordinary(command: Command<'_>, state: &mut ShellState<'_>) {
    let ShellState {
        persistent,
        rw_cwd: cwd,
        rw_cwd_len: cwd_len,
        ..
    } = state;
    let Some(fs) = persistent.as_deref_mut() else {
        return;
    };
    let cwd_str = core::str::from_utf8(&cwd[..*cwd_len]).unwrap_or("/");
    match command {
        Command::Ramfs(_) | Command::Help | Command::Clear | Command::Meminfo => {
            unreachable!("dispatched by execute()")
        }
        Command::Pwd => {
            print_sanitized_text(cwd_str);
            crate::kprintln!();
        }
        Command::Ls(path) => {
            let target = path.unwrap_or(".");
            let node = match rw_resolve(fs, cwd_str, target) {
                Ok(node) => node,
                Err(error) => {
                    report_persistent_error(error);
                    return;
                }
            };
            match fs.metadata(node) {
                Ok(metadata) if metadata.kind == RwfsNodeKind::File => {
                    print_sanitized_text(rw_basename(target));
                    crate::kprintln!(" ({} bytes)", metadata.size);
                }
                Ok(_) => {
                    let mut count = 0;
                    for ordinal in 0..rustix_kernel::rwfs::RWFS_MAX_INODES {
                        match fs.directory_entry(node, ordinal, SHELL_CREDENTIALS) {
                            Ok(Some(entry)) => {
                                count += 1;
                                let name = match core::str::from_utf8(&entry.name[..entry.name_len])
                                {
                                    Ok(name) => name,
                                    Err(_) => {
                                        crate::kprintln!(
                                            "crabshell: directory contains an invalid name"
                                        );
                                        return;
                                    }
                                };
                                if entry.metadata.kind == RwfsNodeKind::Directory {
                                    print_sanitized_text(name);
                                    crate::kprintln!("/");
                                } else {
                                    print_sanitized_text(name);
                                    crate::kprintln!("  {} bytes", entry.metadata.size);
                                }
                            }
                            Ok(None) => break,
                            Err(error) => {
                                report_persistent_error(error);
                                return;
                            }
                        }
                    }
                    if count == 0 {
                        crate::kprintln!("(empty)");
                    }
                }
                Err(error) => report_persistent_error(error),
            }
        }
        Command::Cd(path) => {
            let node = match rw_resolve(fs, cwd_str, path) {
                Ok(node) => node,
                Err(error) => {
                    report_persistent_error(error);
                    return;
                }
            };
            match fs.metadata(node) {
                Ok(metadata) if metadata.kind == RwfsNodeKind::Directory => {
                    match rustix_kernel::process::normalize_cwd(cwd_str.as_bytes(), path.as_bytes())
                    {
                        Ok((buffer, len)) => {
                            cwd[..len].copy_from_slice(&buffer[..len]);
                            *cwd_len = len;
                        }
                        Err(_) => crate::kprintln!("crabshell: invalid path"),
                    }
                }
                Ok(_) => report_persistent_error(CheckpointError::NotDirectory),
                Err(error) => report_persistent_error(error),
            }
        }
        Command::Mkdir(path) => match fs.resolve_parent(cwd_str, path, SHELL_CREDENTIALS) {
            Ok((parent, name)) => {
                if let Err(error) = fs.create_directory(parent, name, SHELL_CREDENTIALS, 0o022) {
                    report_persistent_error(error);
                }
            }
            Err(error) => report_persistent_error(error),
        },
        Command::Touch(path) => match rw_resolve(fs, cwd_str, path) {
            Ok(node) => {
                if fs
                    .metadata(node)
                    .is_ok_and(|metadata| metadata.kind == RwfsNodeKind::Directory)
                {
                    report_persistent_error(CheckpointError::IsDirectory);
                }
            }
            Err(CheckpointError::NotFound) => {
                match fs.resolve_parent(cwd_str, path, SHELL_CREDENTIALS) {
                    Ok((parent, name)) => {
                        if let Err(error) =
                            fs.create_file(parent, name, SHELL_CREDENTIALS, 0o022, b"")
                        {
                            report_persistent_error(error);
                        }
                    }
                    Err(error) => report_persistent_error(error),
                }
            }
            Err(error) => report_persistent_error(error),
        },
        Command::Write { path, contents } => match rw_resolve(fs, cwd_str, path) {
            // `replace_file` re-checks kind/access itself (IsDirectory for dirs).
            Ok(node) => match fs.replace_file(node, SHELL_CREDENTIALS, contents.as_bytes()) {
                Ok(()) => {
                    print_sanitized_text(path);
                    crate::kprintln!(" (persistent file written)");
                }
                Err(error) => report_persistent_error(error),
            },
            Err(CheckpointError::NotFound) => {
                match fs.resolve_parent(cwd_str, path, SHELL_CREDENTIALS) {
                    Ok((parent, name)) => match fs.create_file(
                        parent,
                        name,
                        SHELL_CREDENTIALS,
                        0o022,
                        contents.as_bytes(),
                    ) {
                        Ok(_) => {
                            print_sanitized_text(path);
                            crate::kprintln!(" (persistent file written)");
                        }
                        Err(error) => report_persistent_error(error),
                    },
                    Err(error) => report_persistent_error(error),
                }
            }
            Err(error) => report_persistent_error(error),
        },
        Command::Append { path, contents } => {
            let node = match rw_resolve(fs, cwd_str, path) {
                Ok(node) => node,
                Err(CheckpointError::NotFound) => {
                    // Append creates the file, like the RamFs backend.
                    match fs.resolve_parent(cwd_str, path, SHELL_CREDENTIALS) {
                        Ok((parent, name)) => match fs.create_file(
                            parent,
                            name,
                            SHELL_CREDENTIALS,
                            0o022,
                            contents.as_bytes(),
                        ) {
                            Ok(_) => return,
                            Err(error) => {
                                report_persistent_error(error);
                                return;
                            }
                        },
                        Err(error) => {
                            report_persistent_error(error);
                            return;
                        }
                    }
                }
                Err(error) => {
                    report_persistent_error(error);
                    return;
                }
            };
            let metadata = match rw_require_bounded_file(fs, node, "append", "-byte files") {
                Some(metadata) => metadata,
                None => return,
            };
            let (mut buffer, len) = match rw_read_limited(fs, node, metadata.size as usize) {
                Ok(value) => value,
                Err(error) => {
                    report_persistent_error(error);
                    return;
                }
            };
            if len + contents.len() > buffer.len() {
                crate::kprintln!(
                    "crabshell: append is limited to {}-byte files",
                    RWFS_CAT_CAPACITY
                );
                return;
            }
            buffer[len..len + contents.len()].copy_from_slice(contents.as_bytes());
            if let Err(error) =
                fs.replace_file(node, SHELL_CREDENTIALS, &buffer[..len + contents.len()])
            {
                report_persistent_error(error);
            }
        }
        Command::Cat(path) => {
            let node = match rw_resolve(fs, cwd_str, path) {
                Ok(node) => node,
                Err(error) => {
                    report_persistent_error(error);
                    return;
                }
            };
            let metadata = match rw_require_bounded_file(fs, node, "cat", " bytes") {
                Some(metadata) => metadata,
                None => return,
            };
            match rw_read_limited(fs, node, metadata.size as usize) {
                Ok((buffer, len)) => match core::str::from_utf8(&buffer[..len]) {
                    Ok(text) => print_file_contents(text),
                    Err(_) => crate::kprintln!("crabshell: binary file display is not supported"),
                },
                Err(error) => report_persistent_error(error),
            }
        }
        Command::Cp {
            source,
            destination,
        } => {
            let src = match rw_resolve(fs, cwd_str, source) {
                Ok(node) => node,
                Err(error) => {
                    report_persistent_error(error);
                    return;
                }
            };
            let metadata = match rw_require_bounded_file(fs, src, "cp", "-byte files") {
                Some(metadata) => metadata,
                None => return,
            };
            let (buffer, len) = match rw_read_limited(fs, src, metadata.size as usize) {
                Ok(value) => value,
                Err(error) => {
                    report_persistent_error(error);
                    return;
                }
            };
            rw_write_path(
                fs,
                cwd_str,
                destination,
                rw_basename(source),
                &buffer[..len],
            );
        }
        Command::Mv {
            source,
            destination,
        } => {
            let src = match rw_resolve(fs, cwd_str, source) {
                Ok(node) => node,
                Err(error) => {
                    report_persistent_error(error);
                    return;
                }
            };
            let metadata = match rw_require_bounded_file(fs, src, "mv", "-byte files") {
                Some(metadata) => metadata,
                None => return,
            };
            let dest_node = match rw_resolve(fs, cwd_str, destination) {
                Ok(node) => Some(node),
                Err(CheckpointError::NotFound) => None,
                Err(error) => {
                    report_persistent_error(error);
                    return;
                }
            };
            if let Some(dest) = dest_node
                && fs
                    .metadata(dest)
                    .is_ok_and(|metadata| metadata.kind == RwfsNodeKind::File)
            {
                report_persistent_error(CheckpointError::AlreadyExists);
                return;
            }
            let (buffer, len) = match rw_read_limited(fs, src, metadata.size as usize) {
                Ok(value) => value,
                Err(error) => {
                    report_persistent_error(error);
                    return;
                }
            };
            if rw_write_path(
                fs,
                cwd_str,
                destination,
                rw_basename(source),
                &buffer[..len],
            ) {
                if let Err(error) = fs.remove(src, SHELL_CREDENTIALS) {
                    report_persistent_error(error);
                }
            }
        }
        Command::Rm(path) => {
            let node = match rw_resolve(fs, cwd_str, path) {
                Ok(node) => node,
                Err(error) => {
                    report_persistent_error(error);
                    return;
                }
            };
            match fs.metadata(node) {
                Ok(metadata) if metadata.kind == RwfsNodeKind::File => {
                    if let Err(error) = fs.remove(node, SHELL_CREDENTIALS) {
                        report_persistent_error(error);
                    }
                }
                Ok(_) => report_persistent_error(CheckpointError::IsDirectory),
                Err(error) => report_persistent_error(error),
            }
        }
        Command::Rmdir(path) => {
            let node = match rw_resolve(fs, cwd_str, path) {
                Ok(node) => node,
                Err(error) => {
                    report_persistent_error(error);
                    return;
                }
            };
            let normalized =
                rustix_kernel::process::normalize_cwd(cwd_str.as_bytes(), path.as_bytes());
            let is_cwd = normalized.as_ref().is_ok_and(|(_, len)| {
                *len == *cwd_len && normalized.as_ref().unwrap().0[..*len] == cwd[..*cwd_len]
            });
            if is_cwd {
                crate::kprintln!("crabshell: cannot remove the current directory");
                return;
            }
            match fs.metadata(node) {
                Ok(metadata) if metadata.kind == RwfsNodeKind::Directory => {
                    if let Err(error) = fs.remove(node, SHELL_CREDENTIALS) {
                        report_persistent_error(error);
                    }
                }
                Ok(_) => report_persistent_error(CheckpointError::NotDirectory),
                Err(error) => report_persistent_error(error),
            }
        }
    }
}

/// Write `contents` to `destination` (creating or replacing), resolving a
/// directory destination to `<destination>/<basename>`. Returns success.
fn rw_write_path(
    fs: &mut Rwfs<crate::arch::x86_64::virtio_blk::VirtioBlkDevice>,
    cwd: &str,
    destination: &str,
    basename: &str,
    contents: &[u8],
) -> bool {
    let mut joined = [0u8; 512];
    let mut target: &[u8] = destination.as_bytes();
    if let Ok(node) = rw_resolve(fs, cwd, destination)
        && fs
            .metadata(node)
            .is_ok_and(|metadata| metadata.kind == RwfsNodeKind::Directory)
    {
        let Some(len) = rustix_kernel::process::join_path_into(
            destination.as_bytes(),
            basename.as_bytes(),
            &mut joined,
        ) else {
            report_persistent_error(CheckpointError::InvalidName);
            return false;
        };
        target = &joined[..len];
    }
    let Ok(target) = core::str::from_utf8(target) else {
        report_persistent_error(CheckpointError::InvalidName);
        return false;
    };
    match rw_resolve(fs, cwd, target) {
        Ok(node) => match fs.replace_file(node, SHELL_CREDENTIALS, contents) {
            Ok(()) => true,
            Err(error) => {
                report_persistent_error(error);
                false
            }
        },
        Err(CheckpointError::NotFound) => match fs.resolve_parent(cwd, target, SHELL_CREDENTIALS) {
            Ok((parent, name)) => {
                match fs.create_file(parent, name, SHELL_CREDENTIALS, 0o022, contents) {
                    Ok(_) => true,
                    Err(error) => {
                        report_persistent_error(error);
                        false
                    }
                }
            }
            Err(error) => {
                report_persistent_error(error);
                false
            }
        },
        Err(error) => {
            report_persistent_error(error);
            false
        }
    }
}

fn remount_persistent(
    filesystem: &mut Option<&mut Rwfs<crate::arch::x86_64::virtio_blk::VirtioBlkDevice>>,
) {
    let Some(filesystem) = filesystem.as_deref_mut() else {
        return;
    };
    match filesystem.try_remount() {
        Ok(()) => crate::kprintln!(
            "persistent RWFS remounted: generation {}, {}",
            filesystem.generation(),
            if filesystem.writable() {
                "writable"
            } else {
                "read-only recovery"
            }
        ),
        Err(error) => crate::kprintln!(
            "crabshell: persistent RWFS remount failed (still stale): {:?}",
            error
        ),
    }
}

fn report_persistent_error(error: CheckpointError) {
    crate::kprintln!("crabshell: persistent RWFS operation failed: {:?}", error);
}

fn list_directory(filesystem: &RamFs, directory: usize) {
    match filesystem.kind(directory) {
        Ok(EntryKind::File) => match filesystem.entry(directory) {
            Ok(entry) => {
                print_sanitized_text(entry.name);
                crate::kprintln!(" ({} bytes)", entry.size);
            }
            Err(error) => report_fs_error(error),
        },
        Err(error) => report_fs_error(error),
        Ok(EntryKind::Directory) => match filesystem.child_count(directory) {
            Ok(0) => crate::kprintln!("(empty)"),
            Ok(count) => {
                for index in 0..count {
                    let Some(entry) = filesystem.child_at(directory, index) else {
                        crate::kprintln!("crabshell: directory changed while listing");
                        return;
                    };
                    match entry.kind {
                        EntryKind::Directory => {
                            print_sanitized_text(entry.name);
                            crate::kprintln!("/");
                        }
                        EntryKind::File => {
                            print_sanitized_text(entry.name);
                            crate::kprintln!("  {} bytes", entry.size);
                        }
                    }
                }
            }
            Err(error) => report_fs_error(error),
        },
    }
}

fn print_file_contents(text: &str) {
    // An empty file has no lines; without this guard the split below yields
    // one empty segment and the trailing-newline logic prints a blank line.
    if text.is_empty() {
        return;
    }
    for (index, line) in text.split('\n').enumerate() {
        if index != 0 {
            serial::print(format_args!("\r\n"));
        }
        let line = line.strip_suffix('\r').unwrap_or(line);
        // Never emit raw terminal control bytes from file contents; map them to
        // a printable placeholder so a file cannot inject escape sequences.
        print_sanitized_text(line);
    }
    if !text.ends_with('\n') {
        crate::kprintln!();
    }
}

fn print_motd(state: &mut ShellState<'_>) {
    if let Some(fs) = state.persistent.as_deref_mut() {
        if let Ok(node) = fs.resolve_path("/", "/etc/motd", SHELL_CREDENTIALS)
            && let Ok(metadata) = fs.metadata(node)
            && metadata.kind == RwfsNodeKind::File
            && metadata.size <= RWFS_CAT_CAPACITY as u64
        {
            let mut buffer = [0u8; RWFS_CAT_CAPACITY];
            if let Ok(len) = fs.read_file(node, SHELL_CREDENTIALS, 0, &mut buffer)
                && let Ok(text) = core::str::from_utf8(&buffer[..len])
            {
                print_file_contents(text);
            }
        }
        return;
    }
    if let Ok(node) = state.ram.resolve(state.ram_cwd, "/etc/motd")
        && let Ok(bytes) = state.ram.read_file(node)
        && let Ok(text) = core::str::from_utf8(bytes)
    {
        print_file_contents(text);
    }
}

fn print_help() {
    crate::kprintln!("Crabshell commands:");
    crate::kprintln!("  help                 show this help");
    crate::kprintln!("  clear                clear an ANSI-compatible terminal");
    crate::kprintln!("  pwd                  print the current directory");
    crate::kprintln!("  meminfo              show validated memory and frame counts");
    crate::kprintln!("  ls [PATH]            list a directory or file");
    crate::kprintln!("  cd PATH              change the current directory");
    crate::kprintln!("  mkdir PATH            create a directory");
    crate::kprintln!("  touch PATH            create an empty file");
    crate::kprintln!("  write PATH TEXT       replace a file's contents");
    crate::kprintln!("  append PATH TEXT      append text to a file");
    crate::kprintln!("  cp SOURCE DEST        copy a file; if DEST is a directory, copy inside it");
    crate::kprintln!("  mv SOURCE DEST        move/rename; if DEST is a directory, move inside it");
    crate::kprintln!("  cat PATH              print a text file");
    crate::kprintln!("  rm PATH               remove a file");
    crate::kprintln!("  rmdir PATH            remove an empty directory");
    crate::kprintln!("  ramfs status|info     report volatile RAM filesystem state");
    crate::kprintln!("  ramfs ls              list the RAM root directory");
    crate::kprintln!("  ramfs cat NAME        print a RAM text file");
    crate::kprintln!("  ramfs write NAME TEXT create or replace a RAM root file");
    crate::kprintln!("  ramfs mkdir NAME        create a RAM root directory");
    crate::kprintln!("  ramfs rm NAME           remove a RAM root file");
    crate::kprintln!("  ramfs rmdir NAME        remove an empty RAM root directory");
    crate::kprintln!("  write/append accept a quoted or unquoted text remainder.");
    crate::kprintln!("  Ordinary paths are persistent RWFS when a disk is mounted; RAM filesystem: 31 entries plus root; files up to 1024 bytes.");
    crate::kprintln!(
        "  Persistent volume: 64 inode slots; fixed 32-byte names; data is append-only."
    );
}

fn print_parse_error(error: ParseError) {
    match error {
        ParseError::UnknownCommand => crate::kprintln!("crabshell: unknown command (try 'help')"),
        ParseError::MissingArgument => crate::kprintln!("crabshell: missing path argument"),
        ParseError::MissingText => {
            crate::kprintln!("crabshell: missing text (usage: write PATH TEXT)")
        }
        ParseError::TooManyArguments => crate::kprintln!("crabshell: too many arguments"),
        ParseError::UnterminatedQuote => crate::kprintln!("crabshell: unterminated text quote"),
        ParseError::WordTooLong => crate::kprintln!("crabshell: word too long"),
    }
}

fn report_fs_error(error: FsError) {
    let message = match error {
        FsError::InvalidPath => "invalid path",
        FsError::InvalidName => "invalid file name",
        FsError::NameTooLong => "file name is too long (maximum 31 UTF-8 bytes)",
        FsError::AlreadyExists => "an entry with that name already exists",
        FsError::NotFound => "path not found",
        FsError::NotDirectory => "a path component is not a directory",
        FsError::IsDirectory => "operation requires a file, not a directory",
        FsError::DirectoryNotEmpty => "directory is not empty",
        FsError::NoSpace => "RAM filesystem is full",
        FsError::NodeIdExhausted => "filesystem node identifier space is exhausted",
        FsError::FileTooLarge => "file exceeds the 1024-byte limit",
        FsError::RootOperation => "operation is not permitted on the root directory",
        FsError::BufferTooSmall => "path exceeds the display buffer",
        FsError::PathTooLong => "path exceeds the VFS path limit",
        FsError::MountTableFull => "VFS mount table is full",
        FsError::BadFileDescriptor => "bad file descriptor",
        FsError::DescriptorTableFull => "VFS descriptor table is full",
        FsError::OffsetOverflow => "file offset overflow",
        FsError::Io => "filesystem I/O failed",
        FsError::InvalidBackendResponse => "filesystem returned an invalid response",
    };
    crate::kprintln!("crabshell: {}", message);
}
