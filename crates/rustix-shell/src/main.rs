#![no_std]
#![no_main]

//! Rustix userspace shell (Milestone 6b).
//!
//! Drives the shared Crabshell parser grammar: a small set of builtins
//! (`cd`/`pwd`/`write`/`append`/`help`/`clear`, plus explicit
//! unavailable-in-userspace reports for `meminfo`/`ramfs`) implemented over
//! `librustix` syscalls only (no kernel internals), with everything else
//! launched externally. The file-management commands (`ls`/`cat`/`cp`/`mv`/
//! `mkdir`/`touch`/`rm`/`rmdir`) are standalone utility programs in
//! `/usr/bin`, found through the same external path: slash-less names are
//! searched along the login-provided `PATH` (default `/usr/bin` when unset),
//! qualified paths launch directly. Terminal I/O goes through descriptors
//! 0/1 only, so the same loop can later sit on a graphical TTY/PTY behind
//! fd 0/1.

use core::panic::PanicInfo;

librustix::app_entry!(rustix_shell_start);

/// Outcome of one parsed command line in [`execute_builtin`].
enum BuiltinOutcome {
    /// The builtin ran; prompt again.
    Continue,
    /// The line names an external utility (`ls`, `cat`, ...): launch it from
    /// the original text so its own argument parsing applies.
    External,
    /// `exit` was requested with this status.
    Exit(i32),
}

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let user = args.env("USER").unwrap_or("user");
    let mut history = History::new();
    loop {
        print_prompt(user);
        let (line, len) = read_line(&mut history);
        if len == 0 {
            continue;
        }
        history.push(&line[..len]);
        let Ok(text) = core::str::from_utf8(&line[..len]) else {
            let _ = librustix::println!("rustix-shell: input must be valid UTF-8");
            continue;
        };
        if text.trim() == "exit" {
            return 0;
        }
        match crabshell::parse(text) {
            Ok(Some(command)) => match execute_builtin(command) {
                BuiltinOutcome::Exit(code) => return code,
                BuiltinOutcome::External => run_external(text, &args),
                BuiltinOutcome::Continue => {}
            },
            Ok(None) => {}
            Err(crabshell::ParseError::UnknownCommand) => run_external(text, &args),
            Err(error) => {
                let _ = librustix::println!("rustix-shell: {error:?}");
            }
        }
    }
}

fn print_prompt(user: &str) {
    let mut cwd = [0u8; 256];
    let cwd_text = match librustix::process::current_dir(&mut cwd) {
        Ok(len) => core::str::from_utf8(&cwd[..len]).unwrap_or("/"),
        Err(_) => "/",
    };
    let _ = librustix::io::print_to_stdout(format_args!("{}@rustix:", user));
    let _ = librustix::io::write_sanitized_stdout(cwd_text);
    let _ = librustix::io::write_stdout(b"# ");
}

/// Execute one Crabshell-grammar command. File-management commands whose
/// grammar parses but which now live in `/usr/bin` as standalone utilities
/// report [`BuiltinOutcome::External`] so the caller launches them from the
/// original line text (their own argument parsing then applies).
fn execute_builtin(command: crabshell::Command<'_>) -> BuiltinOutcome {
    match command {
        crabshell::Command::Help => {
            print_help();
            BuiltinOutcome::Continue
        }
        crabshell::Command::Clear => {
            let _ = librustix::io::write_stdout(b"\x1b[2J\x1b[H");
            BuiltinOutcome::Continue
        }
        crabshell::Command::Pwd => {
            let mut cwd = [0u8; 256];
            match librustix::process::current_dir(&mut cwd) {
                Ok(len) => {
                    if let Ok(text) = core::str::from_utf8(&cwd[..len]) {
                        let _ = librustix::io::write_sanitized_stdout(text);
                    }
                    let _ = librustix::println!("");
                }
                Err(error) => eprint_error("pwd", error),
            }
            BuiltinOutcome::Continue
        }
        crabshell::Command::Meminfo => {
            let _ = librustix::println!("meminfo: not available in the userspace shell");
            BuiltinOutcome::Continue
        }
        crabshell::Command::Ramfs(_) => {
            let _ = librustix::println!(
                "rustix-shell: the ramfs namespace is kernel-shell only; ordinary paths are persistent"
            );
            BuiltinOutcome::Continue
        }
        // Standalone utilities in /usr/bin (Milestone 6b): the grammar still
        // parses these names, but execution goes through PATH launch.
        crabshell::Command::Ls(_)
        | crabshell::Command::Mkdir(_)
        | crabshell::Command::Touch(_)
        | crabshell::Command::Cat(_)
        | crabshell::Command::Cp { .. }
        | crabshell::Command::Mv { .. }
        | crabshell::Command::Rm(_)
        | crabshell::Command::Rmdir(_) => BuiltinOutcome::External,
        crabshell::Command::Cd(path) => {
            if let Err(error) = librustix::process::chdir(path) {
                eprint_error("cd", error);
            }
            BuiltinOutcome::Continue
        }
        crabshell::Command::Write { path, contents } => {
            match write_file(path, contents.as_bytes(), true) {
                Ok(()) => {
                    let _ = librustix::io::write_sanitized_stdout(path);
                    let _ = librustix::println!(" (persistent file written)");
                }
                Err(error) => eprint_error("write", error),
            }
            BuiltinOutcome::Continue
        }
        crabshell::Command::Append { path, contents } => {
            match append_file(path, contents.as_bytes()) {
                Ok(()) => {}
                Err(error) => eprint_error("append", error),
            }
            BuiltinOutcome::Continue
        }
    }
}

fn write_file(path: &str, contents: &[u8], _truncate: bool) -> Result<(), librustix::Error> {
    let file = librustix::io::open(
        path,
        librustix::io::OpenOptions::new()
            .writable(true)
            .create(true)
            .truncate(true),
    )?;
    let result = file.write_all(contents);
    let _ = file.close();
    result
}

fn append_file(path: &str, contents: &[u8]) -> Result<(), librustix::Error> {
    let file = librustix::io::open(
        path,
        librustix::io::OpenOptions::new()
            .writable(true)
            .create(true),
    )?;
    let result = file
        .seek(librustix::io::SeekFrom::End(0))
        .and_then(|_| file.write_all(contents));
    let _ = file.close();
    result
}

/// External command fallback: argv via Crabshell quoting rules (see
/// `crabshell::split_words`), slash-qualified paths launch directly,
/// slash-less names search `PATH`.
fn run_external(line: &str, args: &librustix::process::InitialArgs<'_>) {
    let mut storage = [[0u8; crabshell::MAX_WORD_BYTES]; crabshell::MAX_WORDS];
    let (words, count) = match crabshell::split_words(line, &mut storage) {
        Ok(split) => split,
        Err(error) => {
            let _ = librustix::println!("rustix-shell: {error:?}");
            return;
        }
    };
    if count == 0 {
        return;
    }
    let program = words[0];
    let argv = &words[..count];
    let envp = args.envp();
    let spawn_and_wait = |candidate: &str| -> Result<i32, librustix::Error> {
        // 4 pages: the ls utility's directory-record parsing peaks past a
        // 2-page (8 KiB) stack (QEMU #PF at CR2 just below the stack base).
        let pid = librustix::process::spawn_path_argv(candidate, argv, envp, 4)?;
        // Blocking wait: the cooperative scheduler runs the child while
        // this parent is parked. Polling try_wait instead would starve
        // the child — user tasks are not timer-preempted while spinning
        // in syscalls (observed: the child never started under a
        // try_wait poll loop in QEMU), so foreground Ctrl-C routing
        // waits for a yield/preemption primitive.
        let (_, status) = librustix::process::wait(pid)?;
        Ok(status)
    };
    if program.contains('/') {
        report_spawn_result(program, spawn_and_wait(program));
        return;
    }
    let path_env = args.env("PATH").unwrap_or("/usr/bin");
    // Probe captures the first candidate's outcome: a successful spawn
    // accepts and its exit status is reported; NoSuchFileOrDirectory continues the
    // search; any other error accepts (stopping the search) and is
    // propagated after search_path returns.
    let mut found_status: Option<i32> = None;
    let mut found_error: Option<librustix::Error> = None;
    let mut storage = [0u8; 256];
    let mut probe = |candidate: &str| match spawn_and_wait(candidate) {
        Ok(status) => {
            found_status = Some(status);
            true
        }
        Err(librustix::Error::NoSuchFileOrDirectory) => false,
        Err(error) => {
            found_error = Some(error);
            true
        }
    };
    let found = librustix::process::search_path(program, path_env, &mut storage, &mut probe);
    if let Some(error) = found_error {
        let _ = librustix::println!("rustix-shell: {program}: {error}");
        return;
    }
    if found.is_some() {
        if let Some(status) = found_status {
            report_exit_status(program, status);
        }
        return;
    }
    let _ = librustix::println!("rustix-shell: command not found: {program}");
}

fn report_spawn_result(program: &str, result: Result<i32, librustix::Error>) {
    match result {
        Ok(status) => report_exit_status(program, status),
        Err(librustix::Error::NoSuchFileOrDirectory) => {
            let _ = librustix::println!("rustix-shell: command not found: {program}");
        }
        Err(error) => {
            let _ = librustix::println!("rustix-shell: {program}: {error}");
        }
    }
}

fn report_exit_status(program: &str, status: i32) {
    if status != 0 {
        let _ = librustix::println!("rustix-shell: {program} exited {status}");
    }
}

fn eprint_error(command: &str, error: librustix::Error) {
    let _ = librustix::eprintln!("rustix-shell: {command}: {error}");
}

const MAX_HISTORY_ENTRIES: usize = 16;
const MAX_LINE_BYTES: usize = 256;

/// Bounded in-memory command history (oldest first). Consecutive
/// duplicates are not stored twice; once full, the oldest entry is
/// dropped. Editing a recalled line does not rewrite its history entry.
struct History {
    lines: [[u8; MAX_LINE_BYTES]; MAX_HISTORY_ENTRIES],
    lens: [usize; MAX_HISTORY_ENTRIES],
    count: usize,
}

impl History {
    const fn new() -> Self {
        Self {
            lines: [[0; MAX_LINE_BYTES]; MAX_HISTORY_ENTRIES],
            lens: [0; MAX_HISTORY_ENTRIES],
            count: 0,
        }
    }

    fn push(&mut self, line: &[u8]) {
        if line.is_empty() {
            return;
        }
        if self.count > 0 {
            let newest = self.count - 1;
            if self.lens[newest] == line.len() && &self.lines[newest][..line.len()] == line {
                return;
            }
        }
        if self.count == MAX_HISTORY_ENTRIES {
            for index in 1..MAX_HISTORY_ENTRIES {
                self.lines[index - 1] = self.lines[index];
                self.lens[index - 1] = self.lens[index];
            }
            self.count = MAX_HISTORY_ENTRIES - 1;
        }
        self.lines[self.count][..line.len()].copy_from_slice(line);
        self.lens[self.count] = line.len();
        self.count += 1;
    }

    /// Entry `steps_back` from the newest (1 = most recent command).
    fn entry(&self, steps_back: usize) -> Option<(&[u8], usize)> {
        if steps_back == 0 || steps_back > self.count {
            return None;
        }
        let index = self.count - steps_back;
        Some((&self.lines[index][..self.lens[index]], self.lens[index]))
    }
}

/// Map an escape-sequence final byte to a history step delta: +1 older
/// (Up / `A`, deeper into history), -1 newer (Down / `B`, back toward the
/// in-progress line), `None` for other sequences.
fn arrow_direction(final_byte: u8) -> Option<i32> {
    match final_byte {
        b'A' => Some(1),
        b'B' => Some(-1),
        _ => None,
    }
}

/// Move the editor's history view by `direction` (+1 older, -1 newer),
/// stashing the in-progress line on the first step away from it. The
/// displayed line is erased with backspaces, replaced, and echoed.
fn recall(
    history: &History,
    line: &mut [u8; MAX_LINE_BYTES],
    len: &mut usize,
    stash: &mut ([u8; MAX_LINE_BYTES], usize),
    steps_back: &mut usize,
    direction: i32,
) {
    let target = (*steps_back as i32 + direction).clamp(0, history.count as i32) as usize;
    if target == *steps_back {
        return;
    }
    if *steps_back == 0 {
        *stash = (*line, *len);
    }
    *steps_back = target;
    for _ in 0..*len {
        let _ = librustix::io::write_stdout(b"\x08 \x08");
    }
    if *steps_back == 0 {
        line[..stash.1].copy_from_slice(&stash.0[..stash.1]);
        *len = stash.1;
    } else if let Some((entry, entry_len)) = history.entry(*steps_back) {
        line[..entry_len].copy_from_slice(entry);
        *len = entry_len;
    }
    let _ = librustix::io::write_stdout(&line[..*len]);
}

/// Minimal line editor over nonblocking fd0 reads: printable echo,
/// backspace erase, Ctrl-C discards the line, Up/Down arrows (CSI or SS3)
/// recall history, other escape sequences consumed silently.
fn read_line(history: &mut History) -> ([u8; MAX_LINE_BYTES], usize) {
    #[derive(PartialEq)]
    enum Escape {
        Normal,
        Esc,
        Csi,
        Ss3,
    }
    let mut escape = Escape::Normal;
    let mut line = [0u8; MAX_LINE_BYTES];
    let mut len = 0usize;
    // History navigation state: how many entries back from the newest the
    // display currently shows (0 = the in-progress line), plus the stash
    // of that in-progress line while navigating.
    let mut steps_back = 0usize;
    let mut stash = ([0u8; MAX_LINE_BYTES], 0usize);
    loop {
        let byte = librustix::io::read_terminal_byte_blocking();
        match escape {
            Escape::Csi => {
                if (0x40..=0x7e).contains(&byte) {
                    escape = Escape::Normal;
                    // ESC [ A / ESC [ B: older / newer history.
                    if let Some(direction) = arrow_direction(byte) {
                        recall(
                            history,
                            &mut line,
                            &mut len,
                            &mut stash,
                            &mut steps_back,
                            direction,
                        );
                    }
                }
                continue;
            }
            Escape::Ss3 => {
                escape = Escape::Normal;
                // ESC O A / ESC O B: same arrow directions in SS3 form.
                if let Some(direction) = arrow_direction(byte) {
                    recall(
                        history,
                        &mut line,
                        &mut len,
                        &mut stash,
                        &mut steps_back,
                        direction,
                    );
                }
                continue;
            }
            Escape::Esc => {
                escape = match byte {
                    b'[' => Escape::Csi,
                    b'O' => Escape::Ss3,
                    0x1b => Escape::Esc,
                    _ => Escape::Normal,
                };
                continue;
            }
            Escape::Normal => {}
        }
        if byte == 0x1b {
            escape = Escape::Esc;
            continue;
        }
        if byte == b'\t' {
            continue;
        }
        match byte {
            b'\r' | b'\n' => {
                let _ = librustix::println!("");
                return (line, len);
            }
            0x03 => {
                let _ = librustix::println!("^C");
                return (line, 0);
            }
            0x08 | 0x7f if len > 0 => {
                len -= 1;
                let _ = librustix::io::write_stdout(b"\x08 \x08");
            }
            0x20..=0x7e if len < line.len() => {
                line[len] = byte;
                len += 1;
                let _ = librustix::io::write_stdout(&line[len - 1..len]);
            }
            _ => {}
        }
    }
}

fn print_help() {
    let _ = librustix::println!("rustix-shell built-ins:");
    let _ = librustix::println!("  help                 show this help");
    let _ = librustix::println!("  clear                clear an ANSI-compatible terminal");
    let _ = librustix::println!("  pwd                  print the current directory");
    let _ = librustix::println!("  cd PATH              change the current directory");
    let _ = librustix::println!("  write PATH TEXT      replace a file's contents");
    let _ = librustix::println!("  append PATH TEXT     append text to a file");
    let _ = librustix::println!("  exit                 leave the shell");
    let _ = librustix::println!("  <program> [args...]  run an external program via PATH search");
    let _ = librustix::println!(
        "  Utilities in /usr/bin: ls cat cp mv mkdir touch rm rmdir echo sudo shutdown reboot userctl"
    );
    let _ = librustix::println!(
        "  More tools: editt head tail wc grep find du stat chmod cksum sha256sum base64"
    );
    let _ = librustix::println!(
        "  env printenv whoami id date uname ps kill test sleep true false pwd"
    );
    let _ = librustix::println!(
        "  Ordinary paths are persistent RWFS; the write/append built-ins take text."
    );
    let _ = librustix::println!(
        "  Up/Down arrows recall history; quotes group words for external commands."
    );
}

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}
