//! Kernel-side Crabshell frontend: serial input, prompts, and RAM-filesystem commands.

use crabshell::{parse, Command, ParseError, PersistentCommand, MAX_LINE_LENGTH};
use rustix_kernel::permissions::Credentials;
use rustix_kernel::rwfs::{CheckpointError, Rwfs, RwfsNodeKind};
use rustix_kernel::vfs::{EntryKind, FsError, RamFs, MAX_PATH_CAPACITY};

use crate::arch::x86_64::serial;
use rustix_kernel::frame::FrameAllocator;
use rustix_kernel::memory::MemoryMap;

/// Run Crabshell forever on the bootstrap CPU.
pub fn run(
    filesystem: &mut RamFs,
    mut cwd: usize,
    memory_map: &MemoryMap,
    frame_allocator: *const FrameAllocator,
    runtime: *mut (),
    mut persistent_filesystem: Option<&mut Rwfs<crate::arch::x86_64::virtio_blk::VirtioBlkDevice>>,
) -> ! {
    if persistent_filesystem.is_some() {
        crate::kprintln!(
            "crabshell: ready (standard paths are volatile RAM; pfs uses persistent RWFS)"
        );
    } else {
        crate::kprintln!("crabshell: ready (volatile RAM filesystem; persistent RWFS unavailable)");
    }
    print_motd(filesystem, cwd);

    let mut input = [0u8; MAX_LINE_LENGTH];
    let mut reported_input_wait = false;
    loop {
        print_prompt(filesystem, cwd);
        let length = read_line(
            &mut input,
            filesystem,
            cwd,
            runtime,
            &mut reported_input_wait,
        );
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
            Ok(Some(command)) => execute(
                command,
                filesystem,
                &mut cwd,
                memory_map,
                frame_allocator,
                &mut persistent_filesystem,
            ),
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

fn print_prompt(filesystem: &RamFs, cwd: usize) {
    let mut path = [0u8; MAX_PATH_CAPACITY];
    match filesystem.write_path(cwd, &mut path) {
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
    filesystem: &RamFs,
    cwd: usize,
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
                        print_prompt(filesystem, cwd);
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
    filesystem: &mut RamFs,
    cwd: &mut usize,
    memory_map: &MemoryMap,
    frame_allocator: *const FrameAllocator,
    persistent_filesystem: &mut Option<&mut Rwfs<crate::arch::x86_64::virtio_blk::VirtioBlkDevice>>,
) {
    match command {
        Command::Pfs(command) => execute_persistent(command, persistent_filesystem),
        Command::Help => print_help(),
        Command::Clear => serial::print(format_args!("\x1b[2J\x1b[H")),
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
        Command::Cat(path) => match filesystem.resolve(*cwd, path) {
            Ok(node) => match filesystem.read_file(node) {
                Ok(bytes) => match core::str::from_utf8(bytes) {
                    Ok(text) => print_file_contents(text),
                    Err(_) => crate::kprintln!("crabshell: binary file display is not supported"),
                },
                Err(error) => report_fs_error(error),
            },
            Err(error) => report_fs_error(error),
        },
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

/// Run one `pfs` command, remounting first if a previous commit error
/// latched the handle stale, and again afterwards if this command's commit
/// failed — a transient I/O error must not disable persistent storage for
/// the rest of the session.
fn execute_persistent(
    command: PersistentCommand<'_>,
    filesystem: &mut Option<&mut Rwfs<crate::arch::x86_64::virtio_blk::VirtioBlkDevice>>,
) {
    if filesystem.as_deref().is_some_and(|fs| fs.stale()) {
        remount_persistent(filesystem);
    }
    execute_persistent_inner(command, filesystem.as_deref_mut());
    if filesystem.as_deref().is_some_and(|fs| fs.stale()) {
        crate::kprintln!("crabshell: persistent RWFS went stale; remounting");
        remount_persistent(filesystem);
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

fn execute_persistent_inner(
    command: PersistentCommand<'_>,
    filesystem: Option<&mut Rwfs<crate::arch::x86_64::virtio_blk::VirtioBlkDevice>>,
) {
    let Some(filesystem) = filesystem else {
        crate::kprintln!("crabshell: persistent RWFS is unavailable (start with `just run` to attach the QEMU disk)");
        return;
    };
    let credentials = Credentials {
        uid: 0,
        primary_gid: 0,
    };
    let root = filesystem.root_node();
    match command {
        PersistentCommand::Status => crate::kprintln!(
            "persistent RWFS: mounted, generation {}, {}",
            filesystem.generation(),
            if filesystem.stale() {
                "stale (remount required)"
            } else if filesystem.writable() {
                "writable"
            } else {
                "read-only recovery"
            }
        ),
        PersistentCommand::Ls => {
            let mut count = 0;
            for ordinal in 0..rustix_kernel::rwfs::RWFS_MAX_INODES {
                match filesystem.directory_entry(root, ordinal, credentials) {
                    Ok(Some(entry)) => {
                        count += 1;
                        let name = match core::str::from_utf8(&entry.name[..entry.name_len]) {
                            Ok(name) => name,
                            Err(_) => {
                                crate::kprintln!(
                                    "crabshell: persistent directory contains an invalid name"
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
        PersistentCommand::Cat(name) => {
            let node = match filesystem.lookup(root, name, credentials) {
                Ok(node) => node,
                Err(error) => {
                    report_persistent_error(error);
                    return;
                }
            };
            let metadata = match filesystem.metadata(node) {
                Ok(metadata) if metadata.kind == RwfsNodeKind::File => metadata,
                Ok(_) => {
                    crate::kprintln!("crabshell: pfs cat requires a file");
                    return;
                }
                Err(error) => {
                    report_persistent_error(error);
                    return;
                }
            };
            const DISPLAY_CAPACITY: usize = 4096;
            if metadata.size > DISPLAY_CAPACITY as u64 {
                crate::kprintln!(
                    "crabshell: pfs cat is limited to {} bytes",
                    DISPLAY_CAPACITY
                );
                return;
            }
            let mut bytes = [0u8; DISPLAY_CAPACITY];
            let read = match filesystem.read_file(node, credentials, 0, &mut bytes) {
                Ok(read) => read,
                Err(error) => {
                    report_persistent_error(error);
                    return;
                }
            };
            match core::str::from_utf8(&bytes[..read]) {
                Ok(text) => print_file_contents(text),
                Err(_) => crate::kprintln!("crabshell: binary file display is not supported"),
            }
        }
        PersistentCommand::Write { name, contents } => {
            match filesystem.lookup(root, name, credentials) {
                Ok(node) => match filesystem.replace_file(node, credentials, contents.as_bytes()) {
                    Ok(()) => crate::kprintln!("persistent file replaced: {}", name),
                    Err(error) => report_persistent_error(error),
                },
                Err(CheckpointError::NotFound) => match filesystem.create_file(
                    root,
                    name,
                    credentials,
                    0o022,
                    contents.as_bytes(),
                ) {
                    Ok(_) => crate::kprintln!("persistent file created: {}", name),
                    Err(error) => report_persistent_error(error),
                },
                Err(error) => report_persistent_error(error),
            }
        }
        PersistentCommand::Mkdir(name) => {
            match filesystem.create_directory(root, name, credentials, 0o022) {
                Ok(_) => crate::kprintln!("persistent directory created: {}/", name),
                Err(error) => report_persistent_error(error),
            }
        }
        PersistentCommand::Rm(name) => {
            remove_persistent_entry(filesystem, name, credentials, false)
        }
        PersistentCommand::Rmdir(name) => {
            remove_persistent_entry(filesystem, name, credentials, true)
        }
    }
}

fn remove_persistent_entry(
    filesystem: &mut Rwfs<crate::arch::x86_64::virtio_blk::VirtioBlkDevice>,
    name: &str,
    credentials: Credentials,
    require_directory: bool,
) {
    let node = match filesystem.lookup(filesystem.root_node(), name, credentials) {
        Ok(node) => node,
        Err(error) => {
            report_persistent_error(error);
            return;
        }
    };
    match filesystem.metadata(node) {
        Ok(metadata) if (metadata.kind == RwfsNodeKind::Directory) == require_directory => {
            if let Err(error) = filesystem.remove(node, credentials) {
                report_persistent_error(error);
            }
        }
        Ok(_) => crate::kprintln!("crabshell: pfs rm/rmdir operand has the wrong kind"),
        Err(error) => report_persistent_error(error),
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

fn print_motd(filesystem: &RamFs, cwd: usize) {
    if let Ok(node) = filesystem.resolve(cwd, "/etc/motd") {
        if let Ok(bytes) = filesystem.read_file(node) {
            if let Ok(text) = core::str::from_utf8(bytes) {
                print_file_contents(text);
            }
        }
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
    crate::kprintln!("  rmdir PATH            remove an empty RAM directory");
    crate::kprintln!("  pfs status|info       report persistent disk mount state");
    crate::kprintln!("  pfs ls                list persistent volume root");
    crate::kprintln!("  pfs cat NAME          print a persistent text file (up to 4096 bytes)");
    crate::kprintln!("  pfs write NAME TEXT   create or atomically replace a persistent root file");
    crate::kprintln!("  pfs mkdir NAME        create a persistent root directory");
    crate::kprintln!("  pfs rm NAME           remove a persistent root file");
    crate::kprintln!("  pfs rmdir NAME        remove an empty persistent root directory");
    crate::kprintln!("  write/append accept a quoted or unquoted text remainder.");
    crate::kprintln!("  RAM filesystem: 31 entries plus root; files up to 1024 bytes.");
    crate::kprintln!("  pfs volume: 64 inode slots; fixed 32-byte names; data is append-only.");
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
