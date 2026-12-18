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

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_shell_start);

/// Outcome of one parsed command line in [`execute_builtin`].
enum BuiltinOutcome {
    /// The builtin ran; prompt again.
    Continue,
    /// The line names an external utility (`ls`, `cat`, ...): launch it from
    /// the original text so its own argument parsing applies.
    External,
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
        // Pipelines/redirection are recognized on the tagged split
        // before grammar parse (the grammar has no operators, so a
        // piped `cat` line would otherwise fail arity checks) — but
        // only for external commands; builtin-only names with operators
        // are a syntax error rather than a silent external launch.
        match classify_operators(text) {
            LineFlow::Pipeline => {
                run_pipeline_line(text, &args);
                continue;
            }
            LineFlow::BuiltinWithOperators => {
                let _ = librustix::println!(
                    "rustix-shell: syntax error: pipelines and redirection apply to external commands only"
                );
                continue;
            }
            LineFlow::Normal => {}
        }
        match crabshell::parse(text) {
            Ok(Some(command)) => match execute_builtin(command) {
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
        // Foreground group of one, so the ^C poll in
        // `wait_foreground_group` can SIGINT it. The child has not run
        // yet (cooperative scheduling: it starts when this shell parks
        // in the wait loop's sleep), so grouping it now is race-free.
        // If grouping fails the wait loop still SIGINTs the pid
        // directly, so ^C keeps working.
        let group =
            librustix::process::set_process_group(pid, librustix::process::ProcessId::ANY).ok();
        let mut pids = [Some(pid)];
        let mut statuses = [0i32];
        wait_foreground_group(group, &mut pids, &mut statuses)?;
        Ok(statuses[0])
    };
    if program.contains('/') {
        report_spawn_result(program, spawn_and_wait(program));
        return;
    }
    let path_env = args.env("PATH").unwrap_or("/usr/bin");
    // Probe captures the first candidate's outcome: a successful spawn
    // accepts and its exit status is reported. Not-found, found-but-not-
    // executable (PermissionDenied), and found-but-a-directory
    // (IsDirectory) continue the search, remembering the first such
    // error in execvp precedence order (PermissionDenied outranks
    // IsDirectory) so an exhausted search reports why the found name
    // could not launch instead of a bare "command not found". Any other
    // error accepts (stopping the search) and is propagated after
    // search_path returns.
    let mut found_status: Option<i32> = None;
    let mut found_error: Option<librustix::Error> = None;
    let mut deferred_error: Option<librustix::Error> = None;
    let mut storage = [0u8; 256];
    let mut probe = |candidate: &str| match spawn_and_wait(candidate) {
        Ok(status) => {
            found_status = Some(status);
            true
        }
        Err(librustix::Error::NoSuchFileOrDirectory) => false,
        Err(error @ (librustix::Error::PermissionDenied | librustix::Error::IsDirectory)) => {
            let outranks = matches!(deferred_error, None | Some(librustix::Error::IsDirectory))
                && matches!(error, librustix::Error::PermissionDenied);
            if deferred_error.is_none() || outranks {
                deferred_error = Some(error);
            }
            false
        }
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
    if found.is_none() {
        if let Some(error) = deferred_error {
            let _ = librustix::println!("rustix-shell: {program}: {error}");
            return;
        }
    }
    if found.is_some() {
        if let Some(status) = found_status {
            report_exit_status(program, status);
        }
        return;
    }
    let _ = librustix::println!("rustix-shell: command not found: {program}");
}

/// How a line relates to shell operators (`|`, `<`, `>`, `>>`, `2>`,
/// `2>>` as whole unquoted words), decided on the tagged split so
/// quoted operator text stays data.
enum LineFlow {
    Normal,
    Pipeline,
    BuiltinWithOperators,
}

fn classify_operators(line: &str) -> LineFlow {
    let mut storage = [[0u8; crabshell::MAX_WORD_BYTES]; crabshell::MAX_WORDS];
    let mut quoted = [false; crabshell::MAX_WORDS];
    let Ok((words, count)) = crabshell::split_words_tagged(line, &mut storage, &mut quoted) else {
        // Let the normal parse/run path report the syntax error.
        return LineFlow::Normal;
    };
    let has_operator =
        words[..count]
            .iter()
            .zip(quoted[..count].iter())
            .any(|(word, was_quoted)| {
                !was_quoted && matches!(*word, "|" | "<" | ">" | ">>" | "2>" | "2>>")
            });
    if !has_operator || count == 0 {
        return LineFlow::Normal;
    }
    let builtin_only = matches!(
        words[0],
        "cd" | "pwd" | "write" | "append" | "help" | "clear" | "exit" | "meminfo" | "ramfs"
    );
    if builtin_only {
        LineFlow::BuiltinWithOperators
    } else {
        LineFlow::Pipeline
    }
}

/// Park-reap loop for foreground children: reap each member by its own
/// pid (a pid-specific `try_wait` can never consume a sibling's
/// status), translate a queued terminal `^C` into SIGINT to the
/// foreground process group — or to each remaining member directly
/// when no group was formed — then sleep one tick so the cooperative
/// scheduler runs the children (a bare spin would starve them — user
/// tasks are not preempted while spinning in syscalls; the sleep
/// syscall is the yield). The kernel `terminal_ctrl_c_pending` poll
/// consumes only `^C` bytes, so foreground stdin (e.g. `editt`, `cat`)
/// is intact. A reap failure drops that member's slot (so the loop
/// cannot wedge) and is reported after every member has been reaped.
fn wait_foreground_group(
    foreground_group: Option<librustix::process::ProcessId>,
    pids: &mut [Option<librustix::process::ProcessId>],
    statuses: &mut [i32],
) -> Result<(), librustix::Error> {
    let mut reap_error = None;
    loop {
        if pids.iter().all(Option::is_none) {
            break;
        }
        for index in 0..pids.len() {
            let Some(pid) = pids[index] else {
                continue;
            };
            match librustix::process::try_wait(pid) {
                Ok(Some((reaped, status))) if reaped == pid => {
                    pids[index] = None;
                    statuses[index] = status;
                }
                Ok(Some(_)) => {
                    pids[index] = None;
                    statuses[index] = -1;
                    reap_error.get_or_insert(librustix::Error::Unknown(-1));
                }
                Ok(None) => {}
                Err(error) => {
                    // The member is gone from the waiter's view but its
                    // status is unknown; record a failure sentinel and
                    // keep draining the rest of the pipeline.
                    pids[index] = None;
                    statuses[index] = -1;
                    reap_error.get_or_insert(error);
                }
            }
        }
        if pids.iter().all(Option::is_none) {
            break;
        }
        if matches!(librustix::io::terminal_ctrl_c_pending(), Ok(true)) {
            let _ = librustix::println!("^C");
            // Signal the group when one was formed, and every pending
            // member directly as well: delivery is bitmask-idempotent,
            // and per-pid SIGINT still reaches a stage whose
            // `set_process_group` failed and left it in the shell's
            // group.
            if let Some(group) = foreground_group {
                let _ = librustix::process::kill_process_group(
                    group,
                    librustix::process::Signal::Interrupt,
                );
            }
            for pid in pids.iter().flatten() {
                let _ = librustix::process::kill(*pid, librustix::process::Signal::Interrupt);
            }
        }
        let _ = librustix::process::sleep_nanos(10_000_000);
    }
    match reap_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

const MAX_PIPELINE_STAGES: usize = 8;

#[derive(Clone, Copy)]
struct PipelineStage<'a> {
    argv: [&'a str; crabshell::MAX_WORDS],
    argc: usize,
    input: Option<&'a str>,
    output: Option<(&'a str, bool)>,
    error_output: Option<(&'a str, bool)>,
}

impl<'a> PipelineStage<'a> {
    const fn empty() -> Self {
        Self {
            argv: [""; crabshell::MAX_WORDS],
            argc: 0,
            input: None,
            output: None,
            error_output: None,
        }
    }
}

fn parse_pipeline<'a>(
    words: &[&'a str],
    quoted: &[bool],
) -> Result<([PipelineStage<'a>; MAX_PIPELINE_STAGES], usize), &'static str> {
    let mut stages = [PipelineStage::empty(); MAX_PIPELINE_STAGES];
    let mut stage_count = 1usize;
    let mut index = 0usize;
    // Helper closures cannot borrow stages mutably across the loop
    // cleanly, so stage assembly is inline below.
    while index < words.len() {
        let word = words[index];
        let was_quoted = quoted[index];
        let operator = if was_quoted {
            None
        } else {
            match word {
                "|" => Some(0),
                "<" => Some(1),
                ">" => Some(2),
                ">>" => Some(3),
                "2>" => Some(4),
                "2>>" => Some(5),
                _ => None,
            }
        };
        match operator {
            Some(0) => {
                if stages[stage_count - 1].argc == 0 {
                    return Err("empty pipeline stage");
                }
                if stage_count == MAX_PIPELINE_STAGES {
                    return Err("pipeline has too many stages");
                }
                stages[stage_count] = PipelineStage::empty();
                stage_count += 1;
                index += 1;
            }
            Some(kind) => {
                index += 1;
                if index >= words.len() {
                    return Err("redirection operators require a target file");
                }
                let target = words[index];
                index += 1;
                let stage = &mut stages[stage_count - 1];
                match kind {
                    1 => {
                        if stage.input.is_some() {
                            return Err("multiple input redirections");
                        }
                        stage.input = Some(target);
                    }
                    2 | 3 => {
                        if stage.output.is_some() {
                            return Err("multiple output redirections");
                        }
                        stage.output = Some((target, kind == 3));
                    }
                    _ => {
                        if stage.error_output.is_some() {
                            return Err("multiple error redirections");
                        }
                        stage.error_output = Some((target, kind == 5));
                    }
                }
            }
            None => {
                let stage = &mut stages[stage_count - 1];
                if stage.argc >= crabshell::MAX_WORDS {
                    return Err("too many words in one stage");
                }
                stage.argv[stage.argc] = word;
                stage.argc += 1;
                index += 1;
            }
        }
    }
    if stages[stage_count - 1].argc == 0 {
        return Err("empty pipeline stage");
    }
    Ok((stages, stage_count))
}

fn push_remap(remaps: &mut [(u64, u64); 8], count: &mut usize, source: u64, target: u64) {
    debug_assert!(*count < remaps.len());
    if *count < remaps.len() {
        remaps[*count] = (source, target);
        *count += 1;
    }
}

/// Launch one pipeline stage: slash-qualified directly, slash-less via
/// the login `PATH` search (found-but-not-executable/directory
/// candidates are skipped and remembered execvp-style, mirroring
/// `run_external`).
fn launch_stage(
    program: &str,
    argv: &[&str],
    envp: &[&str],
    remaps: &[(u64, u64)],
    path_env: &str,
) -> Result<librustix::process::ProcessId, librustix::Error> {
    use librustix::process::ProcessId;
    // 4 pages: same stack floor as `run_external` (ls peaks past 2).
    let spawn = |candidate: &str| {
        match librustix::process::spawn_path_argv_remap_close_unmapped(
            candidate, argv, envp, 4, remaps,
        ) {
            // Kernels that reported ABI 1.11 before syscall 50 existed
            // answer ENOSYS; fall back to syscall 48, which preserves
            // unrelated inherited descriptors. run_pipeline_line keeps
            // every descriptor the child must not hold out of its table.
            Err(librustix::Error::NoSys) => {
                librustix::process::spawn_path_argv_remap(candidate, argv, envp, 4, remaps)
            }
            result => result,
        }
    };
    if program.contains('/') {
        return spawn(program);
    }
    let mut launched: Option<ProcessId> = None;
    let mut deferred: Option<librustix::Error> = None;
    let mut other_error: Option<librustix::Error> = None;
    let mut storage = [0u8; 256];
    let mut probe = |candidate: &str| match spawn(candidate) {
        Ok(pid) => {
            launched = Some(pid);
            true
        }
        Err(librustix::Error::NoSuchFileOrDirectory) => false,
        Err(error @ (librustix::Error::PermissionDenied | librustix::Error::IsDirectory)) => {
            let outranks = matches!(deferred, None | Some(librustix::Error::IsDirectory))
                && matches!(error, librustix::Error::PermissionDenied);
            if deferred.is_none() || outranks {
                deferred = Some(error);
            }
            false
        }
        Err(error) => {
            other_error = Some(error);
            true
        }
    };
    let _ = librustix::process::search_path(program, path_env, &mut storage, &mut probe);
    if let Some(error) = other_error {
        return Err(error);
    }
    match launched {
        Some(pid) => Ok(pid),
        None => Err(deferred.unwrap_or(librustix::Error::NoSuchFileOrDirectory)),
    }
}

/// Run a pipeline/redirection line (external commands only): stage 1's
/// stdout feeds stage 2's stdin through a kernel pipe, and so on;
/// `<`/`>`/`>>`/`2>`/`2>>` redirect a stage's standard descriptors to
/// files (redirection applied after the pipe ends wins). All stages
/// run in one process group led by the first stage, so `^C` SIGINTs
/// the whole pipeline. The reported status is the last stage's
/// (no pipefail in v1).
fn run_pipeline_line(line: &str, args: &librustix::process::InitialArgs<'_>) {
    use librustix::process::ProcessId;
    let mut storage = [[0u8; crabshell::MAX_WORD_BYTES]; crabshell::MAX_WORDS];
    let mut quoted = [false; crabshell::MAX_WORDS];
    let (words, count) = match crabshell::split_words_tagged(line, &mut storage, &mut quoted) {
        Ok(split) => split,
        Err(error) => {
            let _ = librustix::println!("rustix-shell: {error:?}");
            return;
        }
    };
    let (stages, stage_count) = match parse_pipeline(&words[..count], &quoted[..count]) {
        Ok(parsed) => parsed,
        Err(message) => {
            let _ = librustix::println!("rustix-shell: syntax error: {message}");
            return;
        }
    };
    let envp = args.envp();
    let path_env = args.env("PATH").unwrap_or("/usr/bin");
    let mut pids: [Option<ProcessId>; MAX_PIPELINE_STAGES] = [None; MAX_PIPELINE_STAGES];
    let mut statuses = [0i32; MAX_PIPELINE_STAGES];
    // The resolved foreground process group (the first stage's pid),
    // or None when its `set_process_group` failed — the wait loop then
    // signals members individually on ^C.
    let mut foreground_group: Option<ProcessId> = None;
    let mut pending_read: Option<librustix::io::File> = None;
    let mut failure: Option<(usize, librustix::Error)> = None;

    for index in 0..stage_count {
        let stage = &stages[index];
        let is_last = index + 1 == stage_count;
        // Pipe to the next stage (created before opening this stage's
        // redirections so failure cleanup closes everything held).
        let mut next_read: Option<librustix::io::File> = None;
        let mut next_write: Option<librustix::io::File> = None;
        if !is_last {
            match librustix::io::pipe() {
                Ok((read, write)) => {
                    next_read = Some(read);
                    next_write = Some(write);
                }
                Err(error) => {
                    failure = Some((index, error));
                    break;
                }
            }
        }
        // This stage's redirection files, opened in the shell and
        // inherited by the child through the remap below. Applied
        // after the pipe ends, so a file redirection wins over the
        // pipe for its descriptor.
        let mut input_file: Option<librustix::io::File> = None;
        let mut output_file: Option<librustix::io::File> = None;
        let mut error_file: Option<librustix::io::File> = None;
        let mut open_error: Option<librustix::Error> = None;
        if let Some(path) = stage.input {
            match librustix::io::open(path, librustix::io::OpenOptions::new()) {
                Ok(file) => input_file = Some(file),
                Err(error) => open_error = Some(error),
            }
        }
        if open_error.is_none() {
            if let Some((path, append)) = stage.output {
                let options = librustix::io::OpenOptions::new()
                    .writable(true)
                    .create(true)
                    .truncate(!append)
                    .append(append);
                match librustix::io::open(path, options) {
                    Ok(file) => output_file = Some(file),
                    Err(error) => open_error = Some(error),
                }
            }
        }
        if open_error.is_none() {
            if let Some((path, append)) = stage.error_output {
                let options = librustix::io::OpenOptions::new()
                    .writable(true)
                    .create(true)
                    .truncate(!append)
                    .append(append);
                match librustix::io::open(path, options) {
                    Ok(file) => error_file = Some(file),
                    Err(error) => open_error = Some(error),
                }
            }
        }
        if let Some(error) = open_error {
            if let Some(file) = input_file {
                let _ = file.close();
            }
            if let Some(file) = output_file {
                let _ = file.close();
            }
            if let Some(file) = error_file {
                let _ = file.close();
            }
            if let Some(read) = next_read.take() {
                let _ = read.close();
            }
            if let Some(write) = next_write.take() {
                let _ = write.close();
            }
            failure = Some((index, error));
            break;
        }

        // A `>`/`>>` stdout redirection overrides the pipe end: the next
        // stage's pipe then has no writer and must see EOF. Close the
        // shell's write copy before spawn so kernels without syscall 50
        // (which preserve unrelated inherited descriptors) cannot leak
        // it into the child and delay that EOF until this stage exits.
        if output_file.is_some() {
            if let Some(write) = next_write.take() {
                let _ = write.close();
            }
        }
        // Mirror case for `<` stdin redirection: the previous stage's
        // pipe read end is overridden, so the child must not inherit it
        // either — a leaked read end would leave that pipe looking
        // drained-capable while nobody reads it, hanging the previous
        // stage on a full pipe instead of failing it like syscall 50.
        if input_file.is_some() {
            if let Some(previous) = pending_read.take() {
                let _ = previous.close();
            }
        }

        let mut remaps = [(0u64, 0u64); 8];
        let mut remap_count = 0usize;
        if let Some(previous) = &pending_read {
            push_remap(&mut remaps, &mut remap_count, previous.descriptor(), 0);
        }
        if let Some(write) = &next_write {
            push_remap(&mut remaps, &mut remap_count, write.descriptor(), 1);
        }
        if let Some(file) = &input_file {
            push_remap(&mut remaps, &mut remap_count, file.descriptor(), 0);
        }
        if let Some(file) = &output_file {
            push_remap(&mut remaps, &mut remap_count, file.descriptor(), 1);
        }
        if let Some(file) = &error_file {
            push_remap(&mut remaps, &mut remap_count, file.descriptor(), 2);
        }
        // Every parent descriptor open at spawn is inherited, so without
        // this pair the child would also keep this pipe's read end at its
        // original descriptor — a live reader that keeps this stage's
        // writer from observing EPIPE once the next stage exits. Repoint
        // that inherited slot at the write-side description (an extra
        // reference released at process exit). Under syscall 50 the slot
        // is a remap target and survives close_unmapped, so the child
        // keeps a write-side duplicate either way; harmless, since every
        // reference closes with the process.
        if let Some(read) = &next_read
            && let Some(write_side) = next_write.as_ref().or(output_file.as_ref())
        {
            push_remap(
                &mut remaps,
                &mut remap_count,
                write_side.descriptor(),
                read.descriptor(),
            );
        }
        let argv = &stage.argv[..stage.argc];
        let launched = launch_stage(argv[0], argv, envp, &remaps[..remap_count], path_env);

        // The child inherited its ends through the remap; close the
        // shell's copies now (even on failure, which aborts the line).
        if let Some(file) = input_file {
            let _ = file.close();
        }
        if let Some(file) = output_file {
            let _ = file.close();
        }
        if let Some(file) = error_file {
            let _ = file.close();
        }
        if let Some(previous) = pending_read.take() {
            let _ = previous.close();
        }
        match launched {
            Ok(pid) => {
                pids[index] = Some(pid);
                match foreground_group {
                    None if index == 0 => {
                        // First stage leads the group; a failure leaves
                        // it in the shell's group and the wait loop's
                        // per-pid ^C fallback covers it.
                        foreground_group =
                            librustix::process::set_process_group(pid, ProcessId::ANY).ok();
                    }
                    Some(group) => {
                        let _ = librustix::process::set_process_group(pid, group);
                    }
                    None => {}
                }
                if let Some(read) = next_read.take() {
                    // Shell keeps only the read end for the next stage;
                    // closing its write copy now is what lets the next
                    // stage observe EOF when this stage exits.
                    if let Some(write) = next_write.take() {
                        let _ = write.close();
                    }
                    pending_read = Some(read);
                }
            }
            Err(error) => {
                if let Some(read) = next_read.take() {
                    let _ = read.close();
                }
                if let Some(write) = next_write.take() {
                    let _ = write.close();
                }
                failure = Some((index, error));
                break;
            }
        }
    }
    if let Some(previous) = pending_read.take() {
        let _ = previous.close();
    }

    if let Some((stage_index, error)) = failure {
        // Abort the line: kill and reap any stages already launched.
        // Per-pid kills cover stages that never joined the group.
        if let Some(group) = foreground_group {
            let _ = librustix::process::kill_process_group(group, librustix::process::Signal::Kill);
        }
        for pid in pids.iter().flatten() {
            let _ = librustix::process::kill(*pid, librustix::process::Signal::Kill);
        }
        let _ = wait_foreground_group(foreground_group, &mut pids, &mut statuses);
        let program = stages[stage_index].argv[0];
        if matches!(error, librustix::Error::NoSuchFileOrDirectory) {
            let _ = librustix::println!("rustix-shell: command not found: {program}");
        } else {
            let _ = librustix::println!("rustix-shell: {program}: {error}");
        }
        return;
    }

    if let Err(error) = wait_foreground_group(foreground_group, &mut pids, &mut statuses) {
        let _ = librustix::println!("rustix-shell: wait failed: {error}");
        return;
    }
    let last = stage_count - 1;
    report_exit_status(stages[last].argv[0], statuses[last]);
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
const MAX_LINE_BYTES: usize = 512;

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
    let _ = librustix::println!(
        "  External commands pipe with | and redirect with <, >, >>, 2>, 2>>; ^C interrupts the foreground command (best-effort while it reads stdin)."
    );
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}
